//! Stage embeddings outside SQLite, then replace one source per transaction.
use std::time::Instant;

use crate::bootstrap::record_workspace_mine;
use crate::config::Config;
use crate::db::schema::Database;
use crate::error::MemoryError;
use crate::ingest::lock::RootLock;
use crate::ingest::permission::MiningRoot;
use crate::ingest::scan;
pub(crate) use crate::ingest::scan::Limits;
use crate::ingest::{
    load_manifest, manifest_path_for_root, save_manifest, EmbedBatch, MineManifestEntry,
    PreparedFile,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Complete,
    Partial,
    Busy,
    Refused,
    Failed,
}

pub(crate) struct RunResult {
    pub outcome: Outcome,
    pub files: usize,
    pub chunks: usize,
    pub files_left: usize,
}

pub(crate) fn run(
    db: &Database,
    config: &Config,
    root: &MiningRoot,
    limits: &Limits,
    embed: &mut EmbedBatch<'_>,
) -> Result<RunResult, MemoryError> {
    let start = Instant::now();
    let dir = root.as_path();
    let _lock = match RootLock::try_acquire(&config.state_dir, dir) {
        Ok(lock) => lock,
        Err(MemoryError::MiningBusy(_)) => {
            return Ok(RunResult {
                outcome: Outcome::Busy,
                files: 0,
                chunks: 0,
                files_left: 0,
            })
        }
        Err(err) => return Err(err),
    };
    let path = manifest_path_for_root(&config.state_dir, dir);
    let mut manifest = load_manifest(&path, dir)?;
    let scan = scan::scan(root, &manifest, limits);
    let mut dirty = false;
    for change in scan.refreshed {
        if let Some(entry) = manifest.files.get_mut(&change.path.display().to_string()) {
            dirty |= entry.size != Some(change.size) || entry.mtime_ns != change.mtime_ns;
            entry.size = Some(change.size);
            entry.mtime_ns = change.mtime_ns;
        }
    }

    let root_has_git = dir.join(".git").exists();
    let mut pending = Vec::new();
    let mut chunks = 0;
    let mut files_left = scan.changed.len();
    for (attempt, change) in scan.changed.into_iter().enumerate() {
        if attempt > 0
            && (pending.len() >= limits.max_files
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
        let prepared = PreparedFile::new(dir, root_has_git, &file)?;
        if !pending.is_empty() && chunks + prepared.chunks.len() > limits.max_chunks {
            break;
        }
        let embeddings = prepared.embed(embed)?;
        chunks += prepared.chunks.len();
        pending.push((prepared, embeddings, change));
    }

    let files = pending.len();
    for (prepared, embeddings, change) in pending {
        prepared.write(db, &embeddings)?;
        manifest.files.insert(
            prepared.source_file,
            MineManifestEntry {
                content_hash: change.content_hash,
                chunk_count: prepared.chunks.len(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                size: Some(change.size),
                mtime_ns: change.mtime_ns,
            },
        );
        files_left -= 1;
        dirty = true;
    }
    if dirty {
        save_manifest(&path, &manifest)?;
    }
    let outcome = if scan.complete && files_left == 0 {
        record_workspace_mine(config, dir)?;
        Outcome::Complete
    } else {
        Outcome::Partial
    };
    Ok(RunResult {
        outcome,
        files,
        chunks,
        files_left,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap::mined_workspace_roots;
    use crate::config::McpAccessMode;
    use crate::ingest::mine_directory;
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
        assert!(!manifest_path_for_root(state, root.as_path()).exists());
        drop(lock);
        for expected in [64, 64, 64, 8] {
            assert!(mined_workspace_roots(state).is_empty());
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
        assert_eq!(mined_workspace_roots(state), [root.as_path()]);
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
            &manifest_path_for_root(&app.config.state_dir, root.as_path()),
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
}
