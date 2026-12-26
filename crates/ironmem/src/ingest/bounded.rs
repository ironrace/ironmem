//! Stage embeddings outside SQLite, then replace one source per transaction.
use std::path::Path;
use std::time::Instant;

use crate::bootstrap::record_workspace_mine;
use crate::config::Config;
use crate::db::schema::Database;
use crate::error::MemoryError;
use crate::ingest::lock::RootLock;
use crate::ingest::permission::MiningRoot;
use crate::ingest::queue::Queue;
use crate::ingest::scan;
pub(crate) use crate::ingest::scan::Limits;
use crate::ingest::{
    load_store_manifest, save_manifest, EmbedBatch, MineManifestEntry, PreparedFile,
};

use crate::ingest::status::Failure;
pub(crate) use crate::ingest::status::{Outcome, RunResult};

const MAX_FAILURES: u8 = 3;

impl RunResult {
    fn failed_file(&mut self, change: scan::Change, stage: &str) {
        let key = change.path.display().to_string();
        self.error
            .get_or_insert_with(|| format!("{stage} failed for {key}"));
        let failure = self.failures.entry(key).or_insert(Failure {
            hash: change.content_hash,
            attempts: 0,
        });
        failure.attempts += 1;
    }
}

pub(crate) fn run(
    db: &Database,
    config: &Config,
    root: &MiningRoot,
    limits: &Limits,
    embed: &mut EmbedBatch<'_>,
) -> Result<RunResult, MemoryError> {
    let dir = root.as_path();
    let _lock = match RootLock::try_acquire(&config.state_dir, dir) {
        Ok(lock) => lock,
        Err(MemoryError::MiningBusy(_)) => {
            return Ok(RunResult {
                root: dir.to_owned(),
                outcome: Outcome::Busy,
                ..RunResult::default()
            })
        }
        Err(err) => {
            crate::ingest::status::record(
                config,
                dir,
                Outcome::Failed,
                "could not lock workspace",
            )?;
            return Err(err);
        }
    };
    let mut result = RunResult::start(config, dir)?;
    let (journal, lost) =
        crate::ingest::status::ManualJournal::open(config, dir, &mut result.unconfirmed)?;
    result.intent_lost |= lost;
    let run = mine(db, config, root, limits, embed, &mut result);
    if let Err(error) = &run {
        result.outcome = Outcome::Failed;
        result.error = Some(match error {
            MemoryError::NotReady(_) => "could not load embedding model".into(),
            _ => "could not read or save mining state".into(),
        });
    }
    result.save(config)?;
    // Unresolved manual intent is now durable in the worker snapshot.
    journal.clear()?;
    run?;
    Ok(result)
}

fn mine(
    db: &Database,
    config: &Config,
    root: &MiningRoot,
    limits: &Limits,
    embed: &mut EmbedBatch<'_>,
    result: &mut RunResult,
) -> Result<(), MemoryError> {
    let start = Instant::now();
    let dir = root.as_path();
    let (path, mut manifest) = load_store_manifest(config, dir)?;
    if result.intent_lost {
        manifest.distrust();
        save_manifest(&path, &manifest)?;
        result.intent_lost = false;
    }
    // A previous run may have committed only a prefix. Force rehash and
    // replacement even if the file has reverted to its pre-run contents.
    // Keep the original entries intact if this attempt also fails.
    let uncertain: Vec<_> = result
        .unconfirmed
        .iter()
        .filter_map(|key| manifest.files.remove_entry(key))
        .collect();
    let mut scan = scan::scan(root, &manifest, limits, db);
    manifest.files.extend(uncertain);
    result.walk_incomplete = !scan.complete;
    result.oversized_count = scan.oversized.count;
    result.oversized = scan.oversized.samples;
    let empty = scan.listed.is_empty()
        && result.oversized_count == 0
        && (!manifest.files.is_empty() || !result.unconfirmed.is_empty());
    if empty && scan.complete {
        result.error = Some("workspace unexpectedly empty".into());
    } else if !scan.complete && scan.listed.is_empty() && result.oversized_count == 0 {
        // Partial would read as progress.
        result.error = Some("could not scan workspace".into());
    }
    let mut missing: Vec<_> = manifest
        .files
        .keys()
        // Include first inserts which disappeared before any manifest save.
        .chain(
            result
                .unconfirmed
                .iter()
                .filter(|key| !manifest.files.contains_key(*key)),
        )
        .filter(|key| !scan.listed.contains(*key))
        .cloned()
        .collect();
    missing.sort_unstable();
    result.files_left = scan.changed.len() + missing.len();

    // Retain retry history across incomplete walks for paths not visited.
    let mut previous = std::mem::take(&mut result.failures);
    scan.changed.retain(|change| {
        let key = change.path.display().to_string();
        let Some(failure) = previous
            .remove(&key)
            .filter(|f| f.hash == change.content_hash)
        else {
            return true;
        };
        let retry = failure.attempts < MAX_FAILURES;
        result.failures.insert(key, failure);
        retry
    });
    if !scan.complete || empty {
        result.failures.extend(
            previous
                .into_iter()
                .filter(|(key, _)| !scan.listed.contains(key)),
        );
    }
    if !result.failures.is_empty() {
        scan.changed.sort_by_cached_key(|change| {
            result
                .failures
                .contains_key(&change.path.display().to_string())
        });
    }
    let mut dirty = false;
    for change in scan.refreshed {
        if let Some(entry) = manifest.files.get_mut(&change.path.display().to_string()) {
            dirty |= !entry.verified
                || entry.size != Some(change.size)
                || entry.mtime_ns != change.mtime_ns;
            entry.verified = true;
            entry.size = Some(change.size);
            entry.mtime_ns = change.mtime_ns;
        }
    }

    let root_has_git = dir.join(".git").exists();
    let mut pending = Vec::new();
    let mut chunks = 0;

    for (attempt, change) in scan.changed.into_iter().enumerate() {
        if attempt > 0
            && (attempt >= limits.max_files
                || chunks > limits.max_chunks
                || start.elapsed() >= limits.max_time)
        {
            break;
        }
        // A later read must still describe the content we inventoried.
        let Ok(Some(file)) = scan::read_candidate(root, &change.path) else {
            continue;
        };
        if file.content_hash != change.content_hash {
            continue;
        }
        let Ok(prepared) = PreparedFile::new(dir, root_has_git, &file) else {
            result.failed_file(change, "prepare");
            continue;
        };
        if attempt > 0 && chunks + prepared.chunks.len() > limits.max_chunks {
            break;
        }
        chunks += prepared.chunks.len();
        let embeddings = match prepared.embed(embed) {
            Ok(embeddings) => embeddings,
            // A missing model says nothing about the file's contents.
            Err(error @ MemoryError::NotReady(_)) => return Err(error),
            Err(_) => {
                result.failed_file(change, "embed");
                continue;
            }
        };
        pending.push((prepared, embeddings, change));
    }

    // Only eligible paths consume a slot in the bounded crash journal.
    // Resume after a failed transaction or a long prefix of retained links.
    let can_remove = |key: &str| {
        scan.exclusions
            .can_remove(root, Path::new(key), &scan.listed)
    };
    let mut removals = Vec::new();
    if scan.complete && !empty {
        if let Some(cursor) = result.removal_cursor.take() {
            let next = missing.partition_point(|key| key <= &cursor);
            missing.rotate_left(next);
        }
        for key in missing {
            if removals.len() >= limits.max_removals {
                break;
            }
            if start.elapsed() >= limits.max_time {
                break;
            }
            if can_remove(&key) {
                removals.push(key);
            } else {
                result.removal_cursor = Some(key);
            }
        }
    }
    // Publish intent before the first transaction. Only clear it after
    // save_manifest succeeds. Failed transactions roll back, so only older
    // uncertainty survives a normal failure.
    let mut unresolved = result.unconfirmed.clone();
    if !pending.is_empty() || !removals.is_empty() {
        result
            .unconfirmed
            .extend(pending.iter().map(|(file, _, _)| file.source_file.clone()));
        result.unconfirmed.extend(removals.iter().cloned());
        // Doctor reads this snapshot if the run is still going or was killed.
        let error = result.error.clone();
        result
            .error
            .get_or_insert_with(|| "run has not finished or was interrupted".into());
        let saved = result.save(config);
        result.error = error;
        saved?;
        // A kill after a commit can prevent the worker from refreshing
        // the cooldown. Publish a conservative timestamp before writing.
        Queue::for_store(&config.state_dir, &config.db_path).mark_write()?;
    }
    // Staged work can outlive the deadline. Allow one transaction to
    // guarantee progress, then defer untouched files without charging retries.
    let mut attempted = false;
    let mut store_failed = false;
    for (prepared, embeddings, change) in pending {
        if attempted && start.elapsed() >= limits.max_time {
            break;
        }
        attempted = true;
        match prepared.write(db, &embeddings) {
            Ok(()) => {}
            // A locked, full or read-only store says nothing about this
            // file. Do not spend its retries, or those of the files after it.
            Err(error) if store_fault(&error) => {
                tracing::warn!(%error, "Mining store is unavailable");
                store_failed = true;
                result.error = Some("mining store is unavailable".into());
                break;
            }
            Err(_) => {
                result.failed_file(change, "write");
                continue;
            }
        }
        unresolved.remove(&prepared.source_file);
        result.failures.remove(&prepared.source_file);
        result.files += 1;
        result.chunks += prepared.chunks.len();
        manifest.files.insert(
            prepared.source_file,
            MineManifestEntry {
                verified: true,
                content_hash: change.content_hash,
                chunk_count: prepared.chunks.len(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                size: Some(change.size),
                mtime_ns: change.mtime_ns,
            },
        );
        result.files_left -= 1;
        dirty = true;
    }
    for key in removals {
        if store_failed || (attempted && start.elapsed() >= limits.max_time) {
            break;
        }
        // A source may have reappeared while earlier transactions ran.
        if !can_remove(&key) {
            continue;
        }
        attempted = true;
        if db
            .with_immediate_transaction(|tx| Database::delete_drawers_by_source_file_tx(tx, &key))
            .is_err()
        {
            result
                .error
                .get_or_insert_with(|| format!("removal failed for {key}"));
            result.removal_cursor = Some(key);
            continue;
        }
        unresolved.remove(&key);
        manifest.files.remove(&key);
        result.removed += 1;
        result.files_left -= 1;
        dirty = true;
    }
    result.given_up = result
        .failures
        .iter()
        .filter(|(_, f)| f.attempts >= MAX_FAILURES)
        .map(|(name, _)| name.clone())
        .collect();
    if dirty {
        save_manifest(&path, &manifest)?;
    }
    result.unconfirmed = unresolved;
    result.outcome = if result.error.is_some() {
        Outcome::Failed
    } else if scan.complete && result.files_left == 0 {
        record_workspace_mine(config, dir)?;
        Outcome::Complete
    } else {
        Outcome::Partial
    };
    Ok(())
}

fn store_fault(error: &MemoryError) -> bool {
    use rusqlite::ErrorCode::*;
    matches!(error, MemoryError::Db(error) if matches!(
        error.sqlite_error_code(),
        Some(
            DatabaseBusy
                | DatabaseLocked
                | DiskFull
                | ReadOnly
                | SystemIoFailure
                | CannotOpen
                | DatabaseCorrupt
                | NotADatabase
                | OutOfMemory
                | PermissionDenied
        )
    ))
}

#[cfg(test)]
mod tests {
    use crate::bootstrap::mined_workspace_roots;
    use crate::config::McpAccessMode;
    use crate::ingest::bounded::*;
    use crate::ingest::{load_manifest, manifest_path_for_root, mine_directory, root_key};
    use crate::mcp::app::App;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn fixture() -> (tempfile::TempDir, App, MiningRoot) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        fs::create_dir(&dir).unwrap();
        let mut app = App::open_for_test_at_path_with_mode(
            &tmp.path().join("test.db"),
            McpAccessMode::Trusted,
        )
        .unwrap();
        fs::remove_dir(&app.config.state_dir).unwrap();
        app.config.state_dir = tmp.path().join("state");
        fs::create_dir(&app.config.state_dir).unwrap();
        let root = MiningRoot::check(&dir, tmp.path(), &app.config.state_dir).unwrap();
        (tmp, app, root)
    }

    fn vectors(chunks: &[&str]) -> Result<Vec<f32>, MemoryError> {
        Ok(vec![
            1.0;
            chunks.len() * ironrace_embed::embedder::EMBED_DIM
        ])
    }

    #[test]
    fn no_transaction_before_durable_cooldown_checkpoint() {
        let (_tmp, app, root) = fixture();
        let queue = Queue::for_store(&app.config.state_dir, &app.config.db_path);
        let stamp = queue.dir().join("last-write");
        fs::create_dir_all(&stamp).unwrap();
        fs::write(root.as_path().join("note.md"), "changed").unwrap();
        let before = app.db.vector_generation().unwrap();
        let attempt = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut vectors,
        );
        assert_eq!(app.db.vector_generation().unwrap(), before);
        assert!(attempt.is_err());
        fs::remove_dir(&stamp).unwrap();
        let result = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut vectors,
        )
        .unwrap();
        assert_eq!(result.files, 1);
        assert!(stamp.is_file());
    }

    #[test]
    fn malformed_status_is_preserved_and_following_run_recovers() {
        let (_tmp, app, root) = fixture();
        let dir = crate::ingest::status::dir(&app.config);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}.json", crate::ingest::root_key(root.as_path())));
        fs::write(&path, b"{broken").unwrap();
        fs::write(root.as_path().join("note.md"), "changed").unwrap();
        assert!(run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut vectors
        )
        .is_err());
        let failure = crate::ingest::status::load(&app.config, root.as_path())
            .unwrap()
            .unwrap();
        assert_eq!(failure.outcome, Outcome::Failed);
        assert!(failure.error.unwrap().contains("status"));
        assert!(fs::read_dir(&dir)
            .unwrap()
            .any(|file| fs::read(file.unwrap().path()).unwrap() == b"{broken"));
        let result = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut vectors,
        )
        .unwrap();
        assert_eq!(result.files, 1);
        assert_eq!(result.outcome, Outcome::Complete);
    }

    #[test]
    fn busy_then_bounded_runs_match_manual_rows_and_only_record_completion() {
        let (_tmp, app, root) = fixture();
        let (_tmp2, manual, _) = fixture();
        for i in 0..200 {
            fs::write(
                root.as_path().join(format!("{i}.rs")),
                format!("source {i}"),
            )
            .unwrap();
        }
        let limits = Limits::default();
        let state = &app.config.state_dir;
        let lock = RootLock::try_acquire(state, root.as_path()).unwrap();
        let busy = run(&app.db, &app.config, &root, &limits, &mut |_| panic!()).unwrap();
        assert_eq!(busy.outcome, Outcome::Busy);
        assert!(!state.join("mine_status").exists());
        assert!(!manifest_path_for_root(&app.config, root.as_path()).exists());
        drop(lock);
        for expected in [64, 64, 64, 8] {
            assert!(mined_workspace_roots(state, &app.config.db_path).is_empty());
            let before = app.db.vector_generation().unwrap();
            let result = run(&app.db, &app.config, &root, &limits, &mut |chunks| {
                assert_eq!(app.db.vector_generation().unwrap(), before);
                vectors(chunks)
            })
            .unwrap();
            assert_eq!(result.files, expected);
            assert_eq!(
                result.outcome,
                if expected == 8 {
                    Outcome::Complete
                } else {
                    Outcome::Partial
                }
            );
        }
        assert_eq!(
            mined_workspace_roots(state, &app.config.db_path),
            [root.as_path()]
        );
        mine_directory(&manual, root.as_path().to_str().unwrap()).unwrap();
        let rows = |app: &App| {
            let mut rows: Vec<_> = app
                .db
                .get_drawers(None, None, 500)
                .unwrap()
                .into_iter()
                .map(|r| (r.id, r.content, r.wing, r.room, r.source_file, r.added_by))
                .collect();
            rows.sort();
            assert_eq!(rows.len(), 200);
            rows
        };
        assert_eq!(rows(&app), rows(&manual));
    }

    #[test]
    fn newest_first_chunk_boundary_and_large_file_progress() {
        let (_tmp, app, root) = fixture();
        let old = root.as_path().join("a.txt");
        fs::write(&old, "x".repeat(512 * 1024)).unwrap();
        fs::File::open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        fs::write(root.as_path().join("b.txt"), "recent").unwrap();
        let once = || {
            run(
                &app.db,
                &app.config,
                &root,
                &Limits::default(),
                &mut vectors,
            )
            .unwrap()
        };
        let first = once();
        assert_eq!((first.outcome, first.chunks), (Outcome::Partial, 1));
        assert_eq!(
            app.db.get_drawers(None, None, 1).unwrap()[0].content,
            "recent"
        );
        let second = once();
        assert_eq!((second.outcome, second.chunks), (Outcome::Complete, 243));
    }

    #[test]
    fn open_server_refreshes_after_replacement_and_secret_eviction() {
        let (_tmp, app, root) = fixture();
        let db = Database::open(&app.config.db_path).unwrap();
        let file = root.as_path().join("a.md");
        let ids = || {
            app.ensure_index_fresh().unwrap();
            app.index_state.read().unwrap().id_map.clone()
        };
        assert!(ids().is_empty());
        fs::write(&file, "original").unwrap();
        run(&db, &app.config, &root, &Limits::default(), &mut vectors).unwrap();
        let original = ids();
        assert_eq!(original.len(), 1);
        let generation = db.vector_generation().unwrap();
        fs::File::open(&file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let unchanged = run(
            &db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |_| panic!(),
        )
        .unwrap();
        assert_eq!(unchanged.files, 0);
        assert_eq!(db.vector_generation().unwrap(), generation);
        let manifest = load_manifest(
            &manifest_path_for_root(&app.config, root.as_path()),
            root.as_path(),
        )
        .unwrap();
        assert!(manifest.files[&file.display().to_string()]
            .mtime_ns
            .is_some());
        fs::write(&file, "replacement").unwrap();
        run(&db, &app.config, &root, &Limits::default(), &mut vectors).unwrap();
        assert_eq!(ids().len(), 1);
        assert_ne!(ids(), original);
        fs::write(&file, "api_key=fixture").unwrap();
        run(
            &db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |_| panic!(),
        )
        .unwrap();
        assert!(ids().is_empty());
        assert!(db.get_drawers(None, None, 1).unwrap().is_empty());
    }

    #[test]
    fn defers_file_changed_since_scan() {
        let (_tmp, app, root) = fixture();
        let old = root.as_path().join("old.txt");
        fs::write(&old, "before").unwrap();
        fs::File::open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        fs::write(root.as_path().join("new.txt"), "new").unwrap();
        let result = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |chunks| {
                fs::write(&old, "after").unwrap();
                vectors(chunks)
            },
        )
        .unwrap();
        assert_eq!((result.outcome, result.files), (Outcome::Partial, 1));
        assert_eq!(app.db.get_drawers(None, None, 10).unwrap().len(), 1);
    }

    #[test]
    fn removes_only_after_nonempty_complete_walk_and_within_budget() {
        let (_tmp, app, root) = fixture();
        let once =
            |limits: Limits| run(&app.db, &app.config, &root, &limits, &mut vectors).unwrap();
        let count = || app.db.get_drawers(None, None, 10).unwrap().len();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(root.as_path().join(name), name).unwrap();
        }
        once(Limits::default());
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::remove_file(root.as_path().join(name)).unwrap();
        }
        assert_eq!(once(Limits::default()).files_left, 3);
        assert_eq!(count(), 3);
        fs::write(root.as_path().join("a.txt"), "a.txt").unwrap();
        fs::write(root.as_path().join("b.txt"), "x".repeat(512 * 1024 + 1)).unwrap();
        once(Limits {
            max_entries: 1,
            ..Limits::default()
        });
        assert_eq!(count(), 3);
        assert_eq!(
            once(Limits {
                max_removals: 1,
                ..Limits::default()
            })
            .files_left,
            1
        );
        assert_eq!(count(), 2);
        assert_eq!(once(Limits::default()).outcome, Outcome::Complete);
        assert_eq!(count(), 1);
        let row = &app.db.get_drawers(None, None, 1).unwrap()[0];
        assert_eq!(row.content, "a.txt");
    }

    #[test]
    fn embed_and_transaction_failures_keep_old_rows_defer_then_pause_until_new_hash() {
        let (_tmp, app, root) = fixture();
        let bad = root.as_path().join("bad.txt");
        let once = |embed: &mut EmbedBatch<'_>| {
            run(&app.db, &app.config, &root, &Limits::default(), embed).unwrap()
        };
        fs::write(&bad, "original").unwrap();
        once(&mut vectors);
        let old_hash = || {
            load_manifest(
                &manifest_path_for_root(&app.config, root.as_path()),
                root.as_path(),
            )
            .unwrap()
            .files[&bad.display().to_string()]
                .content_hash
                .clone()
        };
        let before = old_hash();
        fs::write(&bad, "private input").unwrap();
        for i in 0..4 {
            let good = root.as_path().join(format!("good{i}.txt"));
            fs::write(&good, "valid").unwrap();
            fs::File::open(&good)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(60))
                .unwrap();
            let mut seen = Vec::new();
            let result = once(&mut |chunks| {
                seen.push(chunks[0].to_owned());
                if chunks[0] == "valid" {
                    vectors(chunks)
                } else if i == 1 {
                    Ok(vec![])
                }
                // length mismatch after transactional delete
                else {
                    Err(MemoryError::Validation(chunks[0].into()))
                }
            });
            assert_eq!(
                seen,
                match i {
                    0 => vec!["private input", "valid"],
                    3 => vec!["valid"],
                    _ => vec!["valid", "private input"],
                }
            );
            assert_eq!(result.files, 1);
            assert_eq!(before, old_hash());
            let rows = app.db.get_drawers(None, None, 10).unwrap();
            assert_eq!(rows.len(), i + 2);
            assert!(rows.iter().any(|r| r.content == "original"));
        }
        fs::write(&bad, "different").unwrap();
        assert_eq!(once(&mut vectors).outcome, Outcome::Complete);
        assert_ne!(before, old_hash());
    }

    #[test]
    fn private_status_records_latest_result_per_store_and_no_input() {
        let (_tmp, mut app, root) = fixture();
        let big = root.as_path().join("big.md");
        fs::write(&big, "x".repeat(512 * 1024 + 1)).unwrap();
        fs::write(root.as_path().join("input.txt"), "private input").unwrap();
        let once = |config: &Config, embed: &mut EmbedBatch<'_>| {
            run(&app.db, config, &root, &Limits::default(), embed).unwrap()
        };
        once(&app.config, &mut vectors);
        let status_dir = app.config.state_dir.join("mine_status");
        let stores = || {
            fs::read_dir(&status_dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect::<Vec<_>>()
        };
        let first = stores().pop().unwrap();
        let entry = || {
            let files = fs::read_dir(&first)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(files.len(), 1);
            files[0].path()
        };
        let snapshot = fs::File::open(entry()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                snapshot.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::write(root.as_path().join("input.txt"), "new private input").unwrap();
        for _ in 0..3 {
            once(&app.config, &mut |chunks| {
                Err(MemoryError::Validation(chunks[0].into()))
            });
        }
        let original: serde_json::Value = serde_json::from_reader(snapshot).unwrap();
        assert_eq!(original["outcome"], "complete");
        assert_eq!(original["oversized"][0][0], big.display().to_string());
        let raw = fs::read_to_string(entry()).unwrap();
        assert!(!raw.contains("private input"));
        let last: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(last["error"].as_str().unwrap().contains("embed"));
        assert_eq!(
            last["given_up"][0],
            root.as_path().join("input.txt").display().to_string()
        );
        app.config.db_path.set_file_name("another.db");
        once(&app.config, &mut vectors);
        assert_eq!(stores().len(), 2);
        assert_eq!(fs::read_to_string(entry()).unwrap(), raw);
    }

    #[test]
    fn failed_embeds_count_toward_chunk_limit() {
        let (_tmp, app, root) = fixture();
        for name in ["a.txt", "b.txt"] {
            fs::write(root.as_path().join(name), name).unwrap();
        }
        let mut calls = 0;
        run(
            &app.db,
            &app.config,
            &root,
            &Limits {
                max_chunks: 1,
                ..Limits::default()
            },
            &mut |_| {
                calls += 1;
                Err(MemoryError::Validation("failure".into()))
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn replay_after_embeds_or_any_committed_prefix_is_idempotent() {
        for committed in 0..=2 {
            let (_tmp, app, root) = fixture();
            let dir = root.as_path();
            let path = manifest_path_for_root(&app.config, dir);
            let limits = Limits {
                max_files: 2,
                ..Limits::default()
            };
            let once = || run(&app.db, &app.config, &root, &limits, &mut vectors).unwrap();
            for name in ["a.txt", "b.txt"] {
                fs::write(dir.join(name), name).unwrap();
            }
            assert_eq!(once().files, 2);
            let before = fs::read(&path).unwrap();
            let mut staged = Vec::new();
            for name in ["a.txt", "b.txt"] {
                let file_path = dir.join(name);
                fs::write(&file_path, format!("new {name}")).unwrap();
                let file = scan::read_candidate(&root, &file_path).unwrap().unwrap();
                let prepared = PreparedFile::new(dir, false, &file).unwrap();
                let embeddings = prepared.embed(&mut vectors).unwrap();
                staged.push((prepared, embeddings));
            }
            // Reproduce process death by dropping all uncommitted staging data.
            {
                let db = Database::open(&app.config.db_path).unwrap();
                for (file, embeddings) in staged.into_iter().take(committed) {
                    file.write(&db, &embeddings).unwrap();
                }
            }
            assert_eq!(fs::read(&path).unwrap(), before);
            let rows = app.db.get_drawers(None, None, 10).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows.iter()
                    .filter(|r| r.content.starts_with("new "))
                    .count(),
                committed
            );
            assert_eq!(once().files, 2);
            assert_eq!(once().files, 0);
            let mut contents: Vec<_> = app
                .db
                .get_drawers(None, None, 10)
                .unwrap()
                .into_iter()
                .map(|r| r.content)
                .collect();
            contents.sort();
            assert_eq!(contents, ["new a.txt", "new b.txt"]);
        }
    }

    #[test]
    fn reconcile_revert_restore_and_disappeared_insert_after_failed_manifest_save() {
        let (tmp, app, root) = fixture();
        let dir = root.as_path();
        let once = |limits: Limits| run(&app.db, &app.config, &root, &limits, &mut vectors);
        let contents = || {
            let mut rows: Vec<_> = app
                .db
                .get_drawers(None, None, 10)
                .unwrap()
                .into_iter()
                .map(|row| row.content)
                .collect();
            rows.sort();
            rows
        };
        for name in ["edit.txt", "remove.txt", "stable.txt"] {
            fs::write(dir.join(name), name).unwrap();
        }
        once(Limits::default()).unwrap();
        fs::write(dir.join("edit.txt"), "replacement").unwrap();
        fs::remove_file(dir.join("remove.txt")).unwrap();
        fs::write(dir.join("new.txt"), "new").unwrap();

        // Block the final manifest rename after inventory, preserving the old snapshot.
        let parent = manifest_path_for_root(&app.config, dir)
            .parent()
            .unwrap()
            .to_owned();
        let saved = tmp.path().join("saved");
        assert!(run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |chunks| {
                if !saved.exists() {
                    fs::rename(&parent, &saved).unwrap();
                    fs::write(&parent, "blocked").unwrap();
                }
                vectors(chunks)
            }
        )
        .is_err());
        assert_eq!(contents(), ["new", "replacement", "stable.txt"]);
        fs::remove_file(&parent).unwrap();
        fs::rename(saved, parent).unwrap();
        for name in ["new.txt", "edit.txt", "stable.txt"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        once(Limits::default()).unwrap();
        assert_eq!(contents(), ["new", "replacement", "stable.txt"]);
        for name in ["edit.txt", "remove.txt", "stable.txt"] {
            fs::write(dir.join(name), name).unwrap();
        }
        once(Limits {
            max_entries: 1,
            ..Limits::default()
        })
        .unwrap();
        assert_eq!(contents(), ["new", "replacement", "stable.txt"]);
        let recovered = once(Limits::default()).unwrap();
        assert_eq!(contents(), ["edit.txt", "remove.txt", "stable.txt"]);
        assert_eq!((recovered.files, recovered.removed), (2, 1));
        assert_eq!(once(Limits::default()).unwrap().files, 0);
    }

    #[test]
    fn shared_state_separates_manual_and_worker_stores() {
        let (_tmp, app, root) = fixture();
        let (_other, mut second, _) = fixture();
        second.config.state_dir = app.config.state_dir.clone();
        fs::write(root.as_path().join("note.md"), "one").unwrap();
        mine_directory(&app, root.as_path().to_str().unwrap()).unwrap();
        assert!(mined_workspace_roots(&second.config.state_dir, &second.config.db_path).is_empty());
        let result = run(
            &second.db,
            &second.config,
            &root,
            &Limits::default(),
            &mut vectors,
        )
        .unwrap();
        assert_eq!(result.files, 1);
        assert_eq!(second.db.count_drawers(None).unwrap(), 1);
        fs::write(root.as_path().join("note.md"), "two").unwrap();
        run(
            &second.db,
            &second.config,
            &root,
            &Limits::default(),
            &mut vectors,
        )
        .unwrap();
        mine_directory(&app, root.as_path().to_str().unwrap()).unwrap();
        assert_eq!(app.db.get_drawers(None, None, 1).unwrap()[0].content, "two");
    }

    #[test]
    fn manual_recovers_worker_revert_and_vanished_first_insert() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        let note = dir.join("note.md");
        let added = dir.join("new.md");
        fs::write(&note, "original").unwrap();
        let once = || {
            run(
                &app.db,
                &app.config,
                &root,
                &Limits::default(),
                &mut vectors,
            )
            .unwrap()
        };
        let mut interrupted = once();
        for name in [&note, &added] {
            fs::write(name, "replacement").unwrap();
            interrupted.unconfirmed.insert(name.display().to_string());
            interrupted.save(&app.config).unwrap();
            let file = scan::read_candidate(&root, name).unwrap().unwrap();
            let prepared = PreparedFile::new(dir, false, &file).unwrap();
            prepared
                .write(&app.db, &prepared.embed(&mut vectors).unwrap())
                .unwrap();
        }
        fs::write(&note, "original").unwrap();
        fs::remove_file(added).unwrap();
        mine_directory(&app, dir.to_str().unwrap()).unwrap();
        let rows = app.db.get_drawers(None, None, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].content, "original");
        assert_eq!(once().files, 0);
    }

    #[test]
    fn deadline_after_first_embedding_defers_removals() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        let removed = dir.join("old.md");
        fs::write(&removed, "old").unwrap();
        mine_directory(&app, dir.to_str().unwrap()).unwrap();
        fs::remove_file(&removed).unwrap();
        fs::write(dir.join("new.md"), "new").unwrap();
        let limits = Limits {
            max_time: Duration::from_millis(200),
            ..Limits::default()
        };
        let result = run(&app.db, &app.config, &root, &limits, &mut |chunks| {
            std::thread::sleep(limits.max_time);
            vectors(chunks)
        })
        .unwrap();
        assert_eq!(result.files, 1);
        assert_eq!(result.removed, 0);
        assert_eq!(result.files_left, 1);
        assert_eq!(result.outcome, Outcome::Partial);
        assert!(result.failures.is_empty() && result.unconfirmed.is_empty());
        assert_eq!(
            run(
                &app.db,
                &app.config,
                &root,
                &Limits::default(),
                &mut vectors
            )
            .unwrap()
            .removed,
            1
        );
    }

    #[test]
    fn worker_recovers_manual_removal_after_a_later_transaction_fails() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        let path = dir.join("before.md");
        fs::write(&path, "before").unwrap();
        mine_directory(&app, dir.to_str().unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        let other = dir.join("other.md");
        fs::write(&other, "other").unwrap();
        app.db.with_connection(|conn| {
            conn.execute_batch("CREATE TEMP TRIGGER block_write BEFORE INSERT ON drawers BEGIN SELECT RAISE(ABORT, 'test failure'); END;")?;
            Ok(())
        }).unwrap();
        assert!(mine_directory(&app, dir.to_str().unwrap()).is_err());
        assert_eq!(app.db.count_drawers(None).unwrap(), 0);
        app.db
            .with_connection(|conn| {
                conn.execute_batch("DROP TRIGGER block_write")?;
                Ok(())
            })
            .unwrap();
        fs::remove_file(other).unwrap();
        fs::write(path, "before").unwrap();
        let once = || {
            run(
                &app.db,
                &app.config,
                &root,
                &Limits::default(),
                &mut vectors,
            )
            .unwrap()
        };
        assert_eq!(once().files, 1);
        assert_eq!(
            app.db.get_drawers(None, None, 1).unwrap()[0].content,
            "before"
        );
        assert_eq!(once().files, 0);
    }

    #[test]
    fn deadline_after_staging_defers_second_write_without_a_retry_charge() {
        let (_tmp, app, root) = fixture();
        for name in ["a.md", "b.md"] {
            fs::write(root.as_path().join(name), name).unwrap();
        }
        let limits = Limits {
            max_time: Duration::from_millis(200),
            ..Limits::default()
        };
        let mut calls = 0;
        let result = run(&app.db, &app.config, &root, &limits, &mut |chunks| {
            calls += 1;
            if calls == 2 {
                std::thread::sleep(limits.max_time);
            }
            vectors(chunks)
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(result.files, 1);
        assert_eq!(result.files_left, 1);
        assert_eq!(result.outcome, Outcome::Partial);
        assert!(result.failures.is_empty() && result.unconfirmed.is_empty());
        assert_eq!(
            run(
                &app.db,
                &app.config,
                &root,
                &Limits::default(),
                &mut vectors
            )
            .unwrap()
            .files,
            1
        );
        assert_eq!(app.db.count_drawers(None).unwrap(), 2);
    }

    fn once(app: &App, root: &MiningRoot) -> RunResult {
        run(&app.db, &app.config, root, &Limits::default(), &mut vectors).unwrap()
    }

    fn contents(app: &App) -> Vec<String> {
        let rows = app.db.get_drawers(None, None, 50).unwrap();
        let mut contents: Vec<_> = rows.into_iter().map(|row| row.content).collect();
        contents.sort();
        contents
    }

    /// Old versions kept one manifest per root at this path for all stores.
    #[test]
    fn upgraded_stores_start_from_the_shared_manifest() {
        for (db, manual) in [
            ("memory.sqlite3", false),
            ("custom.db", false),
            ("custom.db", true),
        ] {
            let (tmp, _other, root) = fixture();
            let mut app =
                App::open_for_test_at_path_with_mode(&tmp.path().join(db), McpAccessMode::Trusted)
                    .unwrap();
            app.config.state_dir = tmp.path().join("state");
            let dir = root.as_path();
            for name in ["gone.md", "kept.md"] {
                fs::write(dir.join(name), name).unwrap();
            }
            assert_eq!(once(&app, &root).files, 2);
            let current = manifest_path_for_root(&app.config, dir);
            let mut raw: serde_json::Value =
                serde_json::from_slice(&fs::read(&current).unwrap()).unwrap();
            for entry in raw["files"].as_object_mut().unwrap().values_mut() {
                entry.as_object_mut().unwrap().remove("verified");
            }
            fs::remove_file(&current).unwrap();
            let shared = tmp
                .path()
                .join("state/mine_manifests")
                .join(format!("{}.json", root_key(dir)));
            fs::write(shared, raw.to_string()).unwrap();
            fs::remove_file(dir.join("gone.md")).unwrap();
            let generation = app.db.vector_generation().unwrap();
            if manual {
                mine_directory(&app, dir.to_str().unwrap()).unwrap();
            } else {
                let result = once(&app, &root);
                assert_eq!((result.files, result.removed), (0, 1));
                assert_eq!(result.outcome, Outcome::Complete);
            }
            assert_eq!(contents(&app), ["kept.md"], "{db}");
            assert_ne!(app.db.vector_generation().unwrap(), generation);
            assert!(current.is_file());
        }
    }

    #[test]
    fn malformed_journals_are_set_aside_and_rows_are_rechecked() {
        for manual in [false, true] {
            for extension in ["pending", "json"] {
                let (_tmp, app, root) = fixture();
                let dir = root.as_path();
                let note = dir.join("note.md");
                fs::write(&note, "original").unwrap();
                fs::File::open(&note)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(60))
                    .unwrap();
                once(&app, &root);
                // An interrupted run committed other text, and lost its journal.
                let mut file = scan::read_candidate(&root, &note).unwrap().unwrap();
                file.content = "interrupted".into();
                let prepared = PreparedFile::new(dir, false, &file).unwrap();
                prepared
                    .write(&app.db, &prepared.embed(&mut vectors).unwrap())
                    .unwrap();
                let journal = crate::ingest::status::dir(&app.config)
                    .join(format!("{}.{extension}", root_key(dir)));
                fs::write(&journal, b"").unwrap();
                if manual {
                    mine_directory(&app, dir.to_str().unwrap()).unwrap();
                } else {
                    // A broken worker snapshot fails one run, then recovers.
                    let first = run(
                        &app.db,
                        &app.config,
                        &root,
                        &Limits::default(),
                        &mut vectors,
                    );
                    assert_eq!(first.is_err(), extension == "json");
                    if first.is_err() {
                        assert_eq!(once(&app, &root).files, 1);
                    }
                }
                assert_eq!(contents(&app), ["original"], "{manual} {extension}");
                assert_eq!(once(&app, &root).files, 0);
            }
        }
    }

    #[test]
    fn a_locked_store_spends_no_retries_and_a_brief_writer_is_waited_for() {
        let (tmp, app, root) = fixture();
        for name in ["a.md", "b.md"] {
            fs::write(root.as_path().join(name), name).unwrap();
        }
        let other = rusqlite::Connection::open(tmp.path().join("test.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        let result = once(&app, &root);
        writer.join().unwrap();
        assert_eq!((result.files, result.outcome), (2, Outcome::Complete));

        fs::write(root.as_path().join("a.md"), "edited").unwrap();
        app.db
            .with_connection(|conn| Ok(conn.execute_batch("PRAGMA query_only=ON")?))
            .unwrap();
        let blocked = once(&app, &root);
        assert_eq!(blocked.outcome, Outcome::Failed);
        assert_eq!(blocked.files_left, 1);
        assert!(blocked.failures.is_empty() && blocked.given_up.is_empty());
        app.db
            .with_connection(|conn| Ok(conn.execute_batch("PRAGMA query_only=OFF")?))
            .unwrap();
        assert_eq!(once(&app, &root).outcome, Outcome::Complete);
        assert_eq!(contents(&app), ["b.md", "edited"]);
    }

    #[test]
    fn partial_walk_which_lists_files_removes_nothing() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(dir.join("a.md"), "a").unwrap();
        fs::write(sub.join("b.md"), "b").unwrap();
        assert_eq!(once(&app, &root).outcome, Outcome::Complete);
        fs::write(sub.join(".gitignore"), [0xff]).unwrap();
        let result = once(&app, &root);
        assert_eq!((result.removed, result.outcome), (0, Outcome::Partial));
        assert!(result.walk_incomplete);
        assert_eq!(contents(&app), ["a", "b"]);
        // Nothing listed at all is a failure, not partial progress.
        fs::write(dir.join(".gitignore"), [0xff]).unwrap();
        assert_eq!(once(&app, &root).outcome, Outcome::Failed);
        assert_eq!(contents(&app), ["a", "b"]);
    }

    #[test]
    fn removals_use_one_walk_even_when_the_tree_grows_during_embedding() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::create_dir(dir.join("generated")).unwrap();
        for name in ["generated/note.md", "binary.md", "gone.md", "restored.md"] {
            fs::write(dir.join(name), name).unwrap();
        }
        assert_eq!(once(&app, &root).files, 4);
        fs::write(dir.join(".gitignore"), "generated/\n").unwrap();
        fs::write(dir.join("binary.md"), [0]).unwrap();
        fs::write(dir.join("restored.md"), "").unwrap();
        fs::remove_file(dir.join("gone.md")).unwrap();
        fs::write(dir.join("new.md"), "new").unwrap();
        // Root plus six entries fits once. A second walk after the edit would
        // exceed the entry budget and incorrectly defer every removal.
        let limits = Limits {
            max_entries: 8,
            ..Limits::default()
        };
        let result = run(&app.db, &app.config, &root, &limits, &mut |chunks| {
            fs::write(dir.join("restored.md"), "restored.md").unwrap();
            for i in 0..8 {
                fs::write(dir.join(format!("{i}.bin")), "").unwrap();
            }
            vectors(chunks)
        })
        .unwrap();
        assert_eq!((result.removed, result.files_left), (3, 1));
        assert_eq!(contents(&app), ["new", "restored.md"]);
    }

    #[test]
    fn case_only_rename_retires_the_previous_source() {
        let (_tmp, app, root) = fixture();
        let old = root.as_path().join("Note.md");
        let new = root.as_path().join("note.md");
        fs::write(&old, "note").unwrap();
        assert_eq!(once(&app, &root).files, 1);
        fs::rename(&old, &new).unwrap();
        let result = once(&app, &root);
        assert_eq!((result.removed, result.outcome), (1, Outcome::Complete));
        let rows = app.db.get_drawers(None, None, 2).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_file, new.display().to_string());
    }

    #[test]
    fn directory_replaced_by_file_retires_descendants() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path().join("sub");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("note.md"), "old").unwrap();
        fs::write(root.as_path().join("keep.md"), "keep").unwrap();
        assert_eq!(once(&app, &root).files, 2);
        fs::remove_dir_all(&dir).unwrap();
        fs::write(&dir, "file").unwrap();
        let result = once(&app, &root);
        assert_eq!((result.removed, result.outcome), (1, Outcome::Complete));
        assert_eq!(contents(&app), ["keep"]);
    }

    #[cfg(unix)]
    #[test]
    fn directory_link_retires_descendants_only_inside_workspace() {
        let (tmp, app, root) = fixture();
        let dir = root.as_path();
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("note.md"), "note").unwrap();
        fs::write(dir.join("keep.md"), "keep").unwrap();
        assert_eq!(once(&app, &root).files, 2);
        let outside = tmp.path().join("outside");
        fs::rename(&sub, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        assert_eq!(once(&app, &root).removed, 0);
        assert_eq!(contents(&app), ["keep", "note"]);
        fs::remove_file(&sub).unwrap();
        let moved = dir.join("moved");
        fs::rename(&outside, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &sub).unwrap();
        let result = once(&app, &root);
        assert_eq!((result.removed, result.outcome), (1, Outcome::Complete));
        assert_eq!(contents(&app), ["keep", "note"]);
    }

    #[cfg(unix)]
    #[test]
    fn metadata_error_at_removal_keeps_rows() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("note.md"), "old").unwrap();
        assert_eq!(once(&app, &root).files, 1);
        fs::remove_dir_all(&sub).unwrap();
        fs::write(dir.join("new.md"), "new").unwrap();
        let result = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |chunks| {
                std::os::unix::fs::symlink(&sub, &sub).unwrap();
                vectors(chunks)
            },
        )
        .unwrap();
        assert_eq!((result.removed, result.files_left), (0, 1));
        assert_eq!(contents(&app), ["new", "old"]);
    }

    #[test]
    fn file_replaced_during_the_run_keeps_its_rows_but_an_ignored_one_does_not() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        fs::create_dir(dir.join(".git")).unwrap();
        let replaced = dir.join("replaced.md");
        for name in ["replaced.md", "ignored.md"] {
            fs::write(dir.join(name), name).unwrap();
        }
        once(&app, &root);
        fs::remove_file(&replaced).unwrap();
        fs::write(dir.join(".gitignore"), "ignored.md\n").unwrap();
        fs::write(dir.join("new.md"), "new").unwrap();
        let result = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |chunks| {
                fs::write(&replaced, "replaced.md").unwrap();
                vectors(chunks)
            },
        )
        .unwrap();
        assert_eq!((result.removed, result.files_left), (1, 1));
        assert_eq!(result.outcome, Outcome::Partial);
        assert_eq!(contents(&app), ["new", "replaced.md"]);
        assert_eq!(once(&app, &root).outcome, Outcome::Complete);
    }

    #[test]
    fn folder_with_a_one_letter_name_does_not_stop_the_workspace() {
        let (_tmp, app, root) = fixture();
        for name in ["a", "src"] {
            fs::create_dir(root.as_path().join(name)).unwrap();
            fs::write(root.as_path().join(name).join("note.md"), name).unwrap();
        }
        let result = once(&app, &root);
        assert_eq!((result.files, result.outcome), (2, Outcome::Complete));
        assert_eq!(contents(&app), ["a", "src"]);
    }

    #[cfg(unix)]
    #[test]
    fn retained_links_do_not_consume_the_removal_budget() {
        let (tmp, app, root) = fixture();
        let dir = root.as_path();
        let linked = dir.join("aaa");
        fs::create_dir(&linked).unwrap();
        for name in ["aaa/a.md", "aaa/b.md", "gone.md", "keep.md", "last.md"] {
            fs::write(dir.join(name), name).unwrap();
        }
        assert_eq!(once(&app, &root).files, 5);
        let outside = tmp.path().join("outside");
        fs::rename(&linked, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        fs::remove_file(dir.join("gone.md")).unwrap();
        fs::remove_file(dir.join("last.md")).unwrap();
        let limits = Limits {
            max_removals: 1,
            ..Limits::default()
        };
        for left in [3, 2] {
            let result = run(&app.db, &app.config, &root, &limits, &mut vectors).unwrap();
            assert_eq!((result.removed, result.files_left), (1, left));
        }
        assert_eq!(contents(&app), ["aaa/a.md", "aaa/b.md", "keep.md"]);
    }

    #[test]
    fn failed_removal_does_not_starve_later_paths() {
        let (_tmp, app, root) = fixture();
        let dir = root.as_path();
        for name in ["blocked.md", "gone.md", "keep.md"] {
            fs::write(dir.join(name), name).unwrap();
        }
        assert_eq!(once(&app, &root).files, 3);
        fs::remove_file(dir.join("blocked.md")).unwrap();
        fs::remove_file(dir.join("gone.md")).unwrap();
        app.db.with_connection(|conn| Ok(conn.execute_batch(
            "CREATE TEMP TRIGGER block BEFORE DELETE ON drawers WHEN OLD.content = 'blocked.md' BEGIN SELECT RAISE(ABORT, 'test'); END;"
        )?)).unwrap();
        let limits = Limits {
            max_removals: 1,
            ..Limits::default()
        };
        let attempt = || run(&app.db, &app.config, &root, &limits, &mut vectors).unwrap();
        assert_eq!(attempt().outcome, Outcome::Failed);
        assert_eq!(attempt().removed, 1);
        assert_eq!(contents(&app), ["blocked.md", "keep.md"]);
    }

    #[test]
    fn failed_removal_keeps_its_rows_and_is_retried() {
        let (_tmp, app, root) = fixture();
        let gone = root.as_path().join("gone.md");
        fs::write(&gone, "gone").unwrap();
        fs::write(root.as_path().join("kept.md"), "kept").unwrap();
        once(&app, &root);
        fs::remove_file(gone).unwrap();
        let sql = |sql: &str| {
            app.db
                .with_connection(|conn| Ok(conn.execute_batch(sql)?))
                .unwrap()
        };
        sql("CREATE TEMP TRIGGER block BEFORE DELETE ON drawers BEGIN SELECT RAISE(ABORT, 'test'); END;");
        let result = once(&app, &root);
        assert_eq!((result.removed, result.outcome), (0, Outcome::Failed));
        assert_eq!(contents(&app), ["gone", "kept"]);
        sql("DROP TRIGGER block");
        assert_eq!(once(&app, &root).removed, 1);
        assert_eq!(contents(&app), ["kept"]);
    }

    #[test]
    fn legacy_manifest_reuses_valid_rows_repairs_missing_and_tracks_removals() {
        let (tmp, _other, root) = fixture();
        let mut app = App::open_for_test_at_path_with_mode(
            &tmp.path().join("memory.sqlite3"),
            McpAccessMode::Trusted,
        )
        .unwrap();
        fs::remove_dir(&app.config.state_dir).unwrap();
        app.config.state_dir = tmp.path().join("hook_state");
        let dir = root.as_path();
        let note = dir.join("missing.md");
        for name in ["valid.md", "gone.md", "missing.md", "stale.md"] {
            fs::write(dir.join(name), name).unwrap();
        }
        mine_directory(&app, dir.to_str().unwrap()).unwrap();
        app.db
            .delete_drawers_by_source_file(note.to_str().unwrap())
            .unwrap();
        fs::remove_file(dir.join("gone.md")).unwrap();
        let path = manifest_path_for_root(&app.config, dir);
        let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let stale = dir.join("stale.md");
        fs::write(&stale, "replacement").unwrap();
        raw["files"][stale.to_str().unwrap()]["content_hash"] = scan::read_candidate(&root, &stale)
            .unwrap()
            .unwrap()
            .content_hash
            .into();
        for entry in raw["files"].as_object_mut().unwrap().values_mut() {
            entry.as_object_mut().unwrap().remove("verified");
        }
        fs::write(&path, raw.to_string()).unwrap();
        let result = run(
            &app.db,
            &app.config,
            &root,
            &Limits::default(),
            &mut |chunks| {
                assert!(chunks == ["missing.md"] || chunks == ["replacement"]);
                vectors(chunks)
            },
        )
        .unwrap();
        assert_eq!((result.files, result.removed), (2, 1));
        let mut contents = app
            .db
            .get_drawers(None, None, 10)
            .unwrap()
            .into_iter()
            .map(|row| row.content)
            .collect::<Vec<_>>();
        contents.sort();
        assert_eq!(contents, ["missing.md", "replacement", "valid.md"]);
    }
}
