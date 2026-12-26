//! Bounded workspace inventory. Only hashes and file details survive each read.
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::ingest::{
    candidate_from_bytes, candidate_walk, has_candidate_name, include_hidden_paths,
    permission::MiningRoot, CandidateFile, MineManifest, MAX_FILE_BYTES,
};

pub(crate) struct Limits {
    pub max_entries: usize,
    pub max_files: usize,
    pub max_chunks: usize,
    pub max_removals: usize,
    pub max_time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 50_000,
            max_files: 64,
            max_chunks: 128,
            max_removals: 256,
            max_time: Duration::from_secs(20),
        }
    }
}

pub(super) struct Change {
    pub path: PathBuf,
    pub content_hash: String,
    pub size: u64,
    pub mtime_ns: Option<u64>,
    modified: SystemTime,
}

#[derive(Default)]
pub(crate) struct Oversized {
    pub count: usize,
    pub samples: Vec<(String, u64)>,
}

#[derive(Default)]
pub(super) struct Scan {
    pub changed: Vec<Change>,
    pub listed: HashSet<String>,
    pub complete: bool,
    pub oversized: Oversized,
    /// Hash matched after a read. Safe to backfill without embedding again.
    pub refreshed: Vec<Change>,
}

pub(super) fn scan(root: &MiningRoot, manifest: &MineManifest, limits: &Limits) -> Scan {
    scan_with_hidden(root, manifest, limits, include_hidden_paths())
}

fn scan_with_hidden(
    root: &MiningRoot,
    manifest: &MineManifest,
    limits: &Limits,
    hidden: bool,
) -> Scan {
    let start = Instant::now();
    let now = SystemTime::now();
    let mut result = Scan::default();
    if !root.as_path().is_dir() || !root.contains_target(root.as_path()) {
        return result;
    }
    let mut walker = candidate_walk(root.as_path(), hidden);
    let mut clean = true;
    for _ in 0..limits.max_entries {
        if start.elapsed() >= limits.max_time {
            break;
        }
        let Some(entry) = walker.next() else {
            result.complete = clean && start.elapsed() < limits.max_time;
            break;
        };
        if start.elapsed() >= limits.max_time {
            break;
        }
        let Ok(entry) = entry else {
            clean = false;
            continue;
        };
        if entry.error().is_some() {
            clean = false;
        }
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            continue;
        }
        if result.inspect(root, entry.path(), manifest, now).is_err() {
            clean = false;
        }
    }
    result.changed.sort_unstable_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    result
}

impl Scan {
    fn inspect(
        &mut self,
        root: &MiningRoot,
        path: &Path,
        manifest: &MineManifest,
        now: SystemTime,
    ) -> io::Result<()> {
        if !has_candidate_name(path) {
            return Ok(());
        }
        let key = path.display().to_string();
        let target = path.canonicalize()?;
        if !target.starts_with(root.as_path()) {
            self.listed.insert(key);
            return Ok(());
        }
        let metadata = target.metadata()?;
        let size = metadata.len();
        if !metadata.is_file() || size == 0 {
            return Ok(());
        }
        if size > MAX_FILE_BYTES {
            self.oversized.count += 1;
            if self.oversized.samples.len() < 5 {
                self.oversized.samples.push((key, size));
            }
            return Ok(());
        }
        // Only cache a timestamp old enough to be outside the filesystem's
        // rounding window. Future timestamps also require a fresh hash.
        let modified = metadata.modified()?;
        let mtime_ns = now
            .duration_since(modified)
            .ok()
            .filter(|age| *age >= Duration::from_secs(2))
            .and_then(|_| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
            .and_then(|time| u64::try_from(time.as_nanos()).ok());
        let prior = manifest.files.get(&key);
        if mtime_ns.is_some()
            && prior.is_some_and(|entry| entry.size == Some(size) && entry.mtime_ns == mtime_ns)
        {
            self.listed.insert(key);
            return Ok(());
        }
        let Some(file) = read_candidate(root, path)? else {
            return Ok(());
        };
        self.listed.insert(key);
        let change = Change {
            path: file.absolute_path,
            content_hash: file.content_hash,
            size,
            mtime_ns,
            modified,
        };
        if prior.is_some_and(|entry| entry.content_hash == change.content_hash) {
            self.refreshed.push(change);
        } else {
            self.changed.push(change);
        }
        Ok(())
    }
}

/// Resolve again for each read, including after the inventory is finished.
pub(super) fn read_candidate(root: &MiningRoot, path: &Path) -> io::Result<Option<CandidateFile>> {
    let target = path.canonicalize()?;
    if !target.starts_with(root.as_path()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "outside mining root",
        ));
    }
    if !target.metadata()?.is_file() {
        return Err(io::Error::other("candidate is no longer a file"));
    }
    let mut bytes = Vec::new();
    File::open(target)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::other("candidate grew during scan"));
    }
    Ok(candidate_from_bytes(path, bytes))
}
#[cfg(test)]
mod tests {
    use crate::ingest::{load_manifest, save_manifest};
    use std::fs;

    #[test]
    fn manual_manifest_roundtrip_preserves_optional_fingerprints() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("manifest.json");
        fs::write(
            &path,
            r#"{"version":1,"root":"","files":{
            "old":{"content_hash":"a","chunk_count":1,"updated_at":""},
            "new":{"content_hash":"b","chunk_count":1,"updated_at":"","size":8,"mtime_ns":123}
        }}"#,
        )
        .unwrap();
        let manifest = load_manifest(&path, tmp.path()).unwrap();
        save_manifest(&path, &manifest).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["files"]["new"]["size"], 8);
        assert_eq!(saved["files"]["new"]["mtime_ns"], 123);
        assert!(saved["files"]["old"].get("size").is_none());
    }
    use super::*;
    use crate::ingest::{collect_candidate_files, MineManifestEntry};

    fn fixture() -> (tempfile::TempDir, MiningRoot) {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir(&ws).unwrap();
        let state = tmp.path().join("state");
        fs::create_dir(&state).unwrap();
        let root = MiningRoot::check(&ws, tmp.path(), &state).unwrap();
        (tmp, root)
    }

    #[test]
    fn limits_and_missing_root_prohibit_removal() {
        let (_tmp, root) = fixture();
        fs::write(root.as_path().join("text.md"), "text").unwrap();
        let run = |limits| scan(&root, &MineManifest::default(), &limits);
        assert!(run(Limits::default()).complete);
        for limits in [
            Limits {
                max_entries: 1,
                ..Default::default()
            },
            Limits {
                max_time: Duration::ZERO,
                ..Default::default()
            },
        ] {
            let result = run(limits);
            assert!(!result.complete);
            assert!(result.listed.is_empty());
        }
        fs::remove_dir_all(root.as_path()).unwrap();
        assert!(!run(Limits::default()).complete);
    }

    #[test]
    fn candidate_parity_and_oversized_samples() {
        let (_tmp, root) = fixture();
        let dir = root.as_path();
        for name in [".git", "node_modules", "src"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        for name in [
            "node_modules/test.rs",
            "src/lib.rs",
            "README",
            ".hidden.md",
            "exclude.md",
            "wrong.csv",
        ] {
            fs::write(dir.join(name), "hello").unwrap();
        }
        fs::write(dir.join(".gitignore"), "exclude.md\n").unwrap();
        fs::write(dir.join("binary.rs"), [0, 1]).unwrap();
        fs::write(dir.join("invalid.rs"), [255]).unwrap();
        fs::write(dir.join("empty.rs"), " ").unwrap();
        for i in 0..7 {
            fs::File::create(dir.join(format!("{i}.rs")))
                .unwrap()
                .set_len(MAX_FILE_BYTES + 1)
                .unwrap();
        }
        for hidden in [false, true] {
            let expected: HashSet<_> = collect_candidate_files(dir, hidden)
                .unwrap()
                .into_iter()
                .map(|f| f.absolute_path.display().to_string())
                .collect();
            let result =
                scan_with_hidden(&root, &MineManifest::default(), &Limits::default(), hidden);
            assert!(result.complete);
            assert_eq!(result.listed, expected);
            assert_eq!(result.changed.len(), expected.len());
            assert_eq!(result.oversized.count, 7);
            assert_eq!(result.oversized.samples.len(), 5);
            assert!(result
                .oversized
                .samples
                .iter()
                .all(|(path, size)| path.ends_with(".rs") && *size == MAX_FILE_BYTES + 1));
        }
    }

    #[cfg(unix)]
    #[test]
    fn outside_link_preserves_rows_and_broken_link_blocks_deletion() {
        use std::os::unix::fs::symlink;
        let (tmp, root) = fixture();
        let outside = tmp.path().join("outside");
        fs::write(&outside, "private").unwrap();
        let link = root.as_path().join("link.md");
        symlink(&outside, &link).unwrap();
        let run = || scan(&root, &MineManifest::default(), &Limits::default());
        let result = run();
        assert!(result.complete);
        assert!(result.changed.is_empty());
        assert!(result.listed.contains(&link.display().to_string()));
        assert!(read_candidate(&root, &link).is_err());
        fs::remove_file(outside).unwrap();
        assert!(!run().complete);
    }

    #[test]
    fn stable_metadata_skips_read_and_recent_same_size_edits_are_rechecked() {
        let (_tmp, root) = fixture();
        let path = root.as_path().join("file.md");
        let key = path.display().to_string();
        let old = SystemTime::now() - Duration::from_secs(60);
        let write = |data, mtime| {
            fs::write(&path, data).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        };
        let mut manifest = MineManifest::default();
        let run = |manifest: &MineManifest| scan(&root, manifest, &Limits::default());
        write("aaa", old);
        let change = run(&manifest).changed.pop().unwrap();
        assert!(change.mtime_ns.is_some());
        manifest.files.insert(
            key.clone(),
            MineManifestEntry {
                content_hash: change.content_hash,
                chunk_count: 1,
                updated_at: String::new(),
                size: None,
                mtime_ns: None,
            },
        );
        let refresh = run(&manifest).refreshed.pop().unwrap();
        let entry = manifest.files.get_mut(&key).unwrap();
        entry.size = Some(refresh.size);
        entry.mtime_ns = refresh.mtime_ns;
        write("bbb", old);
        assert!(run(&manifest).changed.is_empty());
        let recent = SystemTime::now();
        write("bbb", recent);
        let change = run(&manifest).changed.pop().unwrap();
        assert!(change.mtime_ns.is_none());
        let entry = manifest.files.get_mut(&key).unwrap();
        entry.content_hash = change.content_hash;
        entry.mtime_ns = change.mtime_ns;
        write("ccc", recent);
        assert_eq!(run(&manifest).changed.len(), 1);
    }
}
