//! Private, per-store snapshots. Never persist raw embedder or database errors:
//! they can include the text of the document being indexed.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::MemoryError;
use crate::ingest::root_key;

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Complete,
    Partial,
    Busy,
    Refused,
    #[default]
    Failed,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct RunResult {
    pub root: PathBuf,
    pub time: DateTime<Utc>,
    pub outcome: Outcome,
    pub files: usize,
    pub chunks: usize,
    pub removed: usize,
    pub files_left: usize,
    pub walk_incomplete: bool,
    pub oversized_count: usize,
    pub oversized: Vec<(String, u64)>,
    pub given_up: Vec<String>,
    pub error: Option<String>,
    /// Resume after this path so deferred removals cannot block later files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) removal_cursor: Option<String>,
    #[serde(default)]
    pub(super) failures: BTreeMap<String, Failure>,
    /// Sources whose database transaction might be newer than the manifest.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) unconfirmed: BTreeSet<String>,
    /// A malformed file held the previous `unconfirmed` set. Until a miner
    /// rechecks the manifest against the database, trust none of its entries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) intent_lost: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Failure {
    pub hash: String,
    pub attempts: u8,
}

pub(crate) fn store_key(db_path: &Path) -> String {
    if let Ok(path) = db_path.canonicalize() {
        return root_key(&path);
    }
    // SQLite may create a missing target through a chain of symlinks.
    // Resolve relative links from their parent and bound cycles.
    let mut path = std::path::absolute(db_path).unwrap_or_else(|_| db_path.to_owned());
    for _ in 0..40 {
        let Ok(target) = path.read_link() else {
            break;
        };
        path.pop();
        path.push(target);
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(dir) = parent.canonicalize() {
            return root_key(&dir.join(name));
        }
    }
    root_key(&path)
}

/// The original state paths belong to the default store. A custom database
/// must never use those files as proof that its own rows were written.
pub(crate) fn store_dir(state_dir: &Path, db_path: &Path, folder: &str) -> PathBuf {
    let dir = state_dir.join(folder);
    let key = store_key(db_path);
    if state_dir
        .parent()
        .is_some_and(|base| store_key(&base.join("memory.sqlite3")) == key)
    {
        dir
    } else {
        dir.join(key)
    }
}

pub(crate) fn dir(config: &Config) -> PathBuf {
    config
        .state_dir
        .join("mine_status")
        .join(store_key(&config.db_path))
}

fn path(config: &Config, root: &Path) -> PathBuf {
    dir(config).join(format!("{}.json", root_key(root)))
}

pub(crate) fn load(config: &Config, root: &Path) -> Result<Option<RunResult>, MemoryError> {
    match fs::read(path(config, root)) {
        Ok(raw) => Ok(Some(serde_json::from_slice(&raw)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl RunResult {
    pub(super) fn start(config: &Config, root: &Path) -> Result<Self, MemoryError> {
        let last = match load(config, root) {
            Ok(last) => last.unwrap_or_default(),
            Err(err @ MemoryError::Json(_)) => {
                // Publish a valid failure now and leave the next request
                // free to retry.
                Self::replace_malformed(config, root)?;
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        Ok(Self {
            root: root.to_owned(),
            failures: last.failures,
            removal_cursor: last.removal_cursor,
            unconfirmed: last.unconfirmed,
            intent_lost: last.intent_lost,
            ..Self::default()
        })
    }

    fn replace_malformed(config: &Config, root: &Path) -> Result<(), MemoryError> {
        set_aside(&path(config, root))?;
        Self {
            root: root.to_owned(),
            outcome: Outcome::Failed,
            error: Some("malformed mining status, previous snapshot preserved".into()),
            intent_lost: true,
            ..Self::default()
        }
        .save(config)
    }

    pub(super) fn save(&mut self, config: &Config) -> Result<(), MemoryError> {
        self.time = Utc::now();
        write_private(&path(config, &self.root), self)
    }
}

/// Keep an unreadable file for diagnosis without letting it block a miner.
fn set_aside(file: &Path) -> Result<(), MemoryError> {
    let backup = file.with_extension(format!("corrupt-{}", uuid::Uuid::new_v4()));
    fs::rename(file, &backup)?;
    tracing::warn!(path = %backup.display(), "Set aside a malformed mining state file");
    Ok(())
}

/// Add the worker's unconfirmed sources to a manual run's `pending`. True if
/// they were lost. A broken worker snapshot must not fail the manual run.
pub(super) fn worker_intent(
    config: &Config,
    root: &Path,
    pending: &mut BTreeSet<String>,
) -> Result<bool, MemoryError> {
    match load(config, root) {
        Ok(None) => Ok(false),
        Ok(Some(last)) => {
            pending.extend(last.unconfirmed);
            Ok(last.intent_lost)
        }
        Err(MemoryError::Json(_)) => {
            RunResult::replace_malformed(config, root)?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

/// A manual run publishes intent separately so it never looks like a
/// successful background run to doctor. Both miners reconcile both journals
/// while holding the same root lock.
pub(super) struct ManualJournal(PathBuf);

impl ManualJournal {
    /// Also returns true if a malformed journal lost the interrupted run's
    /// intent. The caller must then recheck the whole manifest.
    pub(super) fn open(
        config: &Config,
        root: &Path,
        pending: &mut BTreeSet<String>,
    ) -> Result<(Self, bool), MemoryError> {
        let file = path(config, root).with_extension("pending");
        let mut lost = false;
        match fs::read(&file) {
            Ok(raw) => match serde_json::from_slice::<BTreeSet<String>>(&raw) {
                Ok(sources) => pending.extend(sources),
                Err(_) => {
                    set_aside(&file)?;
                    lost = true;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok((Self(file), lost))
    }

    pub(super) fn save(&self, pending: &BTreeSet<String>) -> Result<(), MemoryError> {
        if !pending.is_empty() {
            write_private(&self.0, pending)?;
        }
        Ok(())
    }

    pub(super) fn clear(self) -> Result<(), MemoryError> {
        match fs::remove_file(self.0) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }
}

pub(super) fn clear_worker_intent(config: &Config, root: &Path) -> Result<(), MemoryError> {
    if let Some(mut last) = load(config, root)? {
        if !last.unconfirmed.is_empty() || last.intent_lost {
            last.unconfirmed.clear();
            last.intent_lost = false;
            // Preserve the worker's original timestamp and outcome.
            write_private(&path(config, root), &last)?;
        }
    }
    Ok(())
}

fn write_private(dest: &Path, value: &impl Serialize) -> Result<(), MemoryError> {
    fs::create_dir_all(dest.parent().expect("status file has a parent"))?;
    let temp = dest.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let raw = serde_json::to_vec(value)?;
    let mut file = options.open(&temp)?;
    // Sync before the rename, or a power loss can leave an empty journal
    // beside transactions which did reach the disk.
    if let Err(e) = file
        .write_all(&raw)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, dest))
    {
        let _ = fs::remove_file(&temp);
        return Err(e.into());
    }
    Ok(())
}

/// For worker failures and refusals before a scan. Pass only a safe diagnostic.
pub(crate) fn record(
    config: &Config,
    root: &Path,
    outcome: Outcome,
    error: &str,
) -> Result<(), MemoryError> {
    let mut result = RunResult::start(config, root)?;
    result.outcome = outcome;
    result.error = Some(error.to_owned());
    result.save(config)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use crate::ingest::queue::{Queue, WorkerLock};
    use crate::ingest::status::*;

    #[test]
    fn relative_store_is_scoped_to_working_directory() {
        // Run in child processes to avoid changing cwd under parallel tests.
        const CHILD: &str = "IRONMEM_TEST_STORE_KEY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let cwd = std::env::current_dir().unwrap();
            let key = store_key(Path::new("memory.db"));
            assert_eq!(key, root_key(&cwd.join("memory.db")));
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        for name in ["first", "second"] {
            let cwd = tmp.path().join(name);
            fs::create_dir(&cwd).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(cwd)
                .env(CHILD, "1")
                .args([
                    "--exact",
                    "ingest::status::tests::relative_store_is_scoped_to_working_directory",
                ])
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[cfg(unix)]
    #[test]
    fn aliases_share_worker_before_and_after_store_creation() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.db");
        let alias = tmp.path().join("alias");
        symlink(tmp.path(), &alias).unwrap();
        let queue = Queue::for_store(tmp.path(), &db);
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert!(Queue::for_store(tmp.path(), &alias.join("memory.db"))
            .worker_running()
            .unwrap());
        fs::write(&db, []).unwrap();
        let link = tmp.path().join("link.db");
        symlink(&db, &link).unwrap();
        assert!(Queue::for_store(tmp.path(), &link)
            .worker_running()
            .unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_database_link_keeps_worker_when_target_is_created() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("link.db");
        let alias = tmp.path().join("alias.db");
        let db = tmp.path().join("memory.db");
        symlink("memory.db", &link).unwrap();
        symlink(&link, &alias).unwrap();
        let queue = Queue::for_store(tmp.path(), &alias);
        let _lock = WorkerLock::try_acquire(&queue).unwrap().unwrap();
        assert!(Queue::for_store(tmp.path(), &db).worker_running().unwrap());
        fs::write(&db, []).unwrap();
        assert!(Queue::for_store(tmp.path(), &alias)
            .worker_running()
            .unwrap());
    }
}
