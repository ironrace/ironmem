//! One replaceable request per canonical workspace and one worker per store.
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::MemoryError;
use crate::ingest::{permission::MiningRoot, root_key, status::store_key};

pub(crate) struct Queue {
    dir: PathBuf,
}

#[derive(Deserialize, Serialize)]
struct Request {
    root: PathBuf,
    mine_hidden: bool,
}

impl Request {
    fn decode(raw: &[u8]) -> Option<Self> {
        // Legacy requests contain only the path. Never grant access to
        // hidden files based on a different hook's worker environment.
        serde_json::from_slice::<Self>(raw)
            .ok()
            .or_else(|| {
                serde_json::from_slice::<PathBuf>(raw)
                    .ok()
                    .map(|root| Self {
                        root,
                        mine_hidden: false,
                    })
            })
            .filter(|request| request.root.is_absolute())
    }
}

/// Dropping without acknowledgement leaves the claim for the next batch.
pub(super) struct Claim {
    path: PathBuf,
    pub root: PathBuf,
    pub mine_hidden: bool,
}

impl Claim {
    pub(super) fn acknowledge(self) -> io::Result<()> {
        fs::remove_file(self.path)
    }
}

impl Queue {
    pub(crate) fn for_store(state_dir: &Path, db_path: &Path) -> Self {
        Self {
            dir: state_dir.join("mine_queue").join(store_key(db_path)),
        }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn last_write(&self) -> PathBuf {
        self.dir.join("last-write")
    }

    pub(crate) fn mark_write(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(self.last_write(), b"1")
    }

    /// Publish before probing the lock so an exiting worker sees our request.
    pub(crate) fn request(&self, root: &MiningRoot) -> Result<(), MemoryError> {
        let raw = serde_json::to_vec(&Request {
            root: root.as_path().to_owned(),
            mine_hidden: super::include_hidden_paths(),
        })?;
        fs::create_dir_all(&self.dir)?;
        let dest = self.dir.join(format!("{}.json", root_key(root.as_path())));
        let temp = dest.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        if let Err(e) = file.write_all(&raw).and_then(|_| fs::rename(&temp, dest)) {
            let _ = fs::remove_file(&temp);
            return Err(e.into());
        }
        Ok(())
    }

    fn requests(&self) -> io::Result<impl Iterator<Item = io::Result<PathBuf>>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => Some(entries),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(entries.into_iter().flatten().filter_map(|entry| {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(e) => return Some(Err(e)),
            };
            matches!(path.extension()?.to_str()?, "json" | "claimed").then_some(Ok(path))
        }))
    }

    pub(crate) fn has_requests(&self) -> Result<bool, MemoryError> {
        Ok(self.requests()?.next().transpose()?.is_some())
    }

    /// Doctor may race a claim. Read the timestamp from the same opened file.
    pub(crate) fn pending(&self) -> Result<Vec<(PathBuf, SystemTime)>, MemoryError> {
        let mut pending = Vec::new();
        for path in self.requests()? {
            let path = path?;
            let mut file = match File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let mut raw = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut raw)?;
            if let Some(request) = Request::decode(&raw) {
                pending.push((request.root, file.metadata()?.modified()?));
            }
        }
        Ok(pending)
    }

    /// Consume a request immediately in tests that stand in for a worker.
    #[cfg(test)]
    pub(crate) fn take_next(&self) -> Result<Option<PathBuf>, MemoryError> {
        let Some(claim) = self.batch()?.next().transpose()? else {
            return Ok(None);
        };
        let root = claim.root.clone();
        claim.acknowledge()?;
        Ok(Some(root))
    }

    /// Snapshot names after the cooldown. When a retry and a newer request
    /// coexist, the new request supersedes the retry exactly once per batch.
    pub(super) fn batch(
        &self,
    ) -> Result<impl Iterator<Item = Result<Claim, MemoryError>>, MemoryError> {
        let mut names = BTreeMap::new();
        for path in self.requests()? {
            let path = path?;
            let claim = path.with_extension("claimed");
            if path == claim {
                names.entry(claim).or_insert(None);
            } else {
                names.insert(claim, Some(path));
            }
        }
        // A leftover claim may be what killed the last worker. Run it last so
        // it cannot keep every newer request waiting.
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort_by_key(|(_, fresh)| fresh.is_none());
        Ok(names
            .into_iter()
            .filter_map(|(claim, path)| Self::claim(claim, path).transpose()))
    }

    fn claim(claim: PathBuf, path: Option<PathBuf>) -> Result<Option<Claim>, MemoryError> {
        if let Some(path) = path {
            fs::rename(path, &claim)?;
        }
        let raw = fs::read(&claim)?;
        if let Some(request) = Request::decode(&raw) {
            Ok(Some(Claim {
                path: claim,
                root: request.root,
                mine_hidden: request.mine_hidden,
            }))
        } else {
            fs::remove_file(&claim)?;
            tracing::warn!(path = %claim.display(), "Discarding malformed mining request");
            Ok(None)
        }
    }

    pub(crate) fn worker_running(&self) -> Result<bool, MemoryError> {
        match File::open(self.dir.join("worker.lock")) {
            Ok(file) => Ok(exclusive_owner(&file)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

// Shared probes can coexist; only an exclusive worker counts as running.
fn exclusive_owner(file: &File) -> io::Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub(crate) struct WorkerLock {
    _file: File,
}

impl WorkerLock {
    pub(crate) fn try_acquire(queue: &Queue) -> Result<Option<Self>, MemoryError> {
        fs::create_dir_all(queue.dir())?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(queue.dir.join("worker.lock"))?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(Self { _file: file })),
                // A doctor probe must never cause the only worker to exit.
                Err(TryLockError::WouldBlock) if !exclusive_owner(&file)? => {
                    std::thread::yield_now()
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }

    pub(crate) fn release_and_recheck(self, queue: &Queue) -> Result<Option<Self>, MemoryError> {
        drop(self);
        if queue.has_requests()? {
            Self::try_acquire(queue)
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ingest::queue::*;
    use std::sync::Barrier;

    fn fixture() -> (tempfile::TempDir, Queue, MiningRoot) {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let dir = tmp.path().join("project");
        fs::create_dir(&state).unwrap();
        fs::create_dir(&dir).unwrap();
        let root = MiningRoot::check(&dir, tmp.path(), &state).unwrap();
        let queue = Queue::for_store(&state, &tmp.path().join("db"));
        (tmp, queue, root)
    }

    #[test]
    fn interrupted_claim_stays_visible_and_recoverable() {
        let (_tmp, queue, root) = fixture();
        queue.request(&root).unwrap();
        let lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        drop(queue.batch().unwrap().next().unwrap().unwrap());
        drop(lock);
        let pending = queue.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, root.as_path());
        let _replacement = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert_eq!(queue.take_next().unwrap().as_deref(), Some(root.as_path()));
        assert!(queue.pending().unwrap().is_empty());
    }

    #[test]
    fn replacement_supersedes_interrupted_claim_only_once() {
        let (_tmp, queue, root) = fixture();
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        queue.request(&root).unwrap();
        let old = queue.batch().unwrap().next().unwrap().unwrap();
        let replacement = Request {
            root: root.as_path().to_owned(),
            mine_hidden: !old.mine_hidden,
        };
        fs::write(
            old.path.with_extension("json"),
            serde_json::to_vec(&replacement).unwrap(),
        )
        .unwrap();
        drop(old);
        let mut batch = queue.batch().unwrap();
        let current = batch.next().unwrap().unwrap();
        assert_eq!(current.mine_hidden, replacement.mine_hidden);
        assert!(batch.next().is_none());
        current.acknowledge().unwrap();
        assert!(!queue.has_requests().unwrap());
    }

    #[test]
    fn new_requests_run_before_interrupted_claims() {
        let (tmp, queue, root) = fixture();
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        let mut roots = vec![root];
        for name in ["b", "c", "d"] {
            let dir = tmp.path().join(name);
            fs::create_dir(&dir).unwrap();
            roots.push(MiningRoot::check(&dir, tmp.path(), &tmp.path().join("state")).unwrap());
        }
        // Whatever the hash order, each root must lose to every newer one.
        for old in &roots {
            queue.request(old).unwrap();
            drop(queue.batch().unwrap().next().unwrap().unwrap());
            for new in roots.iter().filter(|new| new.as_path() != old.as_path()) {
                queue.request(new).unwrap();
            }
            let order: Vec<_> = queue
                .batch()
                .unwrap()
                .map(|claim| {
                    let claim = claim.unwrap();
                    let root = claim.root.clone();
                    claim.acknowledge().unwrap();
                    root
                })
                .collect();
            assert_eq!(order.len(), roots.len());
            assert_eq!(order.last().unwrap(), old.as_path());
        }
    }

    #[test]
    fn private_requests_coalesce_again_during_a_run() {
        let (_tmp, queue, root) = fixture();
        assert!(!queue.worker_running().unwrap());
        assert!(queue.pending().unwrap().is_empty());
        assert!(!queue.dir().exists());
        for _ in 0..10 {
            queue.request(&root).unwrap();
        }
        assert_eq!(fs::read_dir(queue.dir()).unwrap().count(), 1);
        let pending = queue.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, root.as_path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = fs::read_dir(queue.dir()).unwrap().next().unwrap().unwrap();
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert_eq!(queue.take_next().unwrap().as_deref(), Some(root.as_path()));
        assert!(!queue.has_requests().unwrap());
        for _ in 0..10 {
            queue.request(&root).unwrap();
        }
        assert_eq!(queue.take_next().unwrap().as_deref(), Some(root.as_path()));
        assert!(queue.take_next().unwrap().is_none());
    }

    #[test]
    fn batch_claims_one_at_a_time_and_defers_new_arrivals() {
        let (_tmp, queue, root) = fixture();
        queue.request(&root).unwrap();
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        let mut batch = queue.batch().unwrap();
        assert!(queue.has_requests().unwrap());
        let claim = batch.next().unwrap().unwrap();
        assert_eq!(claim.root, root.as_path());
        queue.request(&root).unwrap();
        claim.acknowledge().unwrap();
        assert!(batch.next().is_none());
        assert!(queue.has_requests().unwrap());
    }

    #[test]
    fn request_either_side_of_release_has_a_worker() {
        let (_tmp, queue, root) = fixture();
        let lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert!(queue.take_next().unwrap().is_none());
        queue.request(&root).unwrap();
        assert!(queue.worker_running().unwrap());
        let lock = lock.release_and_recheck(&queue).unwrap().unwrap();
        assert_eq!(queue.take_next().unwrap().as_deref(), Some(root.as_path()));
        assert!(lock.release_and_recheck(&queue).unwrap().is_none());
        queue.request(&root).unwrap();
        assert!(!queue.worker_running().unwrap());
        let _replacement = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert_eq!(queue.take_next().unwrap().as_deref(), Some(root.as_path()));
    }

    #[test]
    fn concurrent_starts_elect_one_per_store() {
        let (tmp, queue, root) = fixture();
        let other = Queue::for_store(&tmp.path().join("state"), &tmp.path().join("other"));
        queue.request(&root).unwrap();
        assert!(!other.has_requests().unwrap());
        let _other = WorkerLock::try_acquire(&other).unwrap().unwrap();
        let start = Barrier::new(2);
        std::thread::scope(|s| {
            let compete = || {
                start.wait();
                WorkerLock::try_acquire(&queue).unwrap()
            };
            let first = s.spawn(compete);
            let second = compete();
            let first = first.join().unwrap();
            assert_ne!(first.is_some(), second.is_some());
            assert!(queue.worker_running().unwrap());
        });
        assert!(!queue.worker_running().unwrap());
        assert!(other.worker_running().unwrap());
    }

    #[test]
    fn malformed_request_is_removed_only_by_worker() {
        let (_tmp, queue, root) = fixture();
        queue.request(&root).unwrap();
        let path = fs::read_dir(queue.dir())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(&path, b"{").unwrap();
        assert!(queue.pending().unwrap().is_empty());
        assert!(path.exists());
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert!(queue.take_next().unwrap().is_none());
        assert!(!path.exists());
    }
}
