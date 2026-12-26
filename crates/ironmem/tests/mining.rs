//! End-to-end integration tests for workspace mining.
//!
//! Uses an in-memory App (noop embedder) + real temp directories to verify
//! the manifest lifecycle, file discovery, chunking, and DB state.

use ironmem::ingest::mine_directory;
use ironmem::mcp::app::App;
use ironrace_embed::Embedder;
use tempfile::TempDir;

fn setup() -> (App, TempDir) {
    let app = App::open_for_test().unwrap();
    let dir = tempfile::tempdir().unwrap();
    (app, dir)
}

#[test]
fn mine_directory_ingests_files() {
    let (app, dir) = setup();

    std::fs::write(dir.path().join("notes.md"), "# Notes\n\nSome content here.").unwrap();
    std::fs::write(
        dir.path().join("README.md"),
        "# Project\n\nThis is a test project.",
    )
    .unwrap();

    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();

    let count = app.db.count_drawers(None).unwrap();
    assert!(count > 0, "mining should insert drawers into the DB");
}

#[test]
fn mine_is_idempotent() {
    let (app, dir) = setup();

    std::fs::write(
        dir.path().join("data.md"),
        "# Data\n\nContent that should not be duplicated.",
    )
    .unwrap();

    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_first = app.db.count_drawers(None).unwrap();
    assert!(count_first > 0);

    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_second = app.db.count_drawers(None).unwrap();

    assert_eq!(
        count_first, count_second,
        "re-mining unchanged files must not create duplicate drawers"
    );
}

#[test]
fn mine_detects_changed_files() {
    let (app, dir) = setup();
    let file = dir.path().join("evolving.md");

    std::fs::write(&file, "# Version 1\n\nOriginal content.").unwrap();
    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_v1 = app.db.count_drawers(None).unwrap();
    assert!(count_v1 > 0);

    // Overwrite with different content
    std::fs::write(
        &file,
        "# Version 2\n\nCompletely different content that changed.",
    )
    .unwrap();
    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_v2 = app.db.count_drawers(None).unwrap();

    // Old drawers deleted, new ones inserted — count should equal a fresh mine
    assert_eq!(
        count_v2, count_v1,
        "changed file should replace its drawers, not accumulate them"
    );
}

#[test]
fn mine_removes_deleted_files() {
    let (app, dir) = setup();
    let persistent = dir.path().join("keep.md");
    let removable = dir.path().join("remove.md");

    std::fs::write(&persistent, "# Keep\n\nThis file stays.").unwrap();
    std::fs::write(&removable, "# Remove\n\nThis file will be deleted.").unwrap();

    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_before = app.db.count_drawers(None).unwrap();
    assert!(count_before >= 2, "both files should be indexed");

    std::fs::remove_file(&removable).unwrap();
    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_after = app.db.count_drawers(None).unwrap();

    assert!(
        count_after < count_before,
        "deleted file's drawers should be removed on next mine"
    );
}

#[test]
fn mine_failure_does_not_delete_existing_drawers_for_changed_file() {
    let (app, dir) = setup();
    let file = dir.path().join("volatile.md");

    std::fs::write(&file, "# Version 1\n\nStable content.").unwrap();
    mine_directory(&app, dir.path().to_str().unwrap()).unwrap();
    let count_before = app.db.count_drawers(None).unwrap();
    assert!(count_before > 0);

    std::fs::write(&file, "# Version 2\n\nThis update should fail to embed.").unwrap();
    *app.embedder.write().unwrap() = Embedder::new_failing_for_test("forced embed failure");

    let err = mine_directory(&app, dir.path().to_str().unwrap()).unwrap_err();
    assert!(
        err.to_string().contains("forced embed failure"),
        "expected injected embed failure, got: {err}"
    );

    let count_after = app.db.count_drawers(None).unwrap();
    assert_eq!(
        count_after, count_before,
        "existing drawers must remain if re-mining a changed file fails"
    );
}

mod locking {
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Output, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use ironmem::config::{Config, EmbedMode, McpAccessMode};
    use ironmem::db::schema::Database;
    use ironmem::error::MemoryError;
    use ironmem::ingest::lock::RootLock;
    use sha2::{Digest, Sha256};
    use tracing_subscriber::prelude::*;

    use super::{mine_directory, App};

    fn key(root: &Path) -> String {
        format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()))[..16].to_owned()
    }

    fn run(home: &Path, root: &Path, command: &str) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ironmem"));
        cmd.env_clear()
            .current_dir(root)
            .env("HOME", home)
            .env("IRONMEM_DB_PATH", home.join("memory.sqlite3"))
            .env("IRONMEM_DAEMON_SOCKET", home.join("daemon.sock"))
            .env("IRONMEM_DISABLE_MIGRATION", "1")
            .env("IRONMEM_MODEL_DIR", home.join("model"))
            .env("IRONMEM_MCP_MODE", "trusted")
            .env("IRONMEM_EMBED_MODE", "noop")
            .env("IRONMEM_METRICS", "0");
        if command == "mine" {
            return cmd.arg("mine").arg(root).output().unwrap();
        }
        let mut child = cmd
            .args(["hook", command, "--harness", "claude-code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({"cwd": root});
        write!(child.stdin.take().unwrap(), "{payload}").unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn busy_folder_skips_trusted_hooks_and_fails_explicit_mine() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("workspace");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("note.md"), "note").unwrap();
        Database::open(&home.join("memory.sqlite3"))
            .unwrap()
            .migrate()
            .unwrap();
        let state = home.join(".ironrace-memory/hook_state");
        let locks = state.join("mine_locks");
        fs::create_dir_all(&locks).unwrap();
        let held = fs::File::create(locks.join(format!("{}.lock", key(&root)))).unwrap();
        held.try_lock().unwrap();
        let (out, mine, start) = thread::scope(|scope| {
            let mine = scope.spawn(|| run(&home, &root, "mine"));
            let start = scope.spawn(|| run(&home, &root, "session-start"));
            (
                run(&home, &root, "stop"),
                mine.join().unwrap(),
                start.join().unwrap(),
            )
        });
        assert!(start.status.success(), "{start:?}");
        assert!(
            String::from_utf8_lossy(&start.stderr).contains("Skipping initial mine"),
            "{start:?}"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Skipping hook mine"),
            "{out:?}"
        );
        assert!(out.status.success(), "{out:?}");
        assert!(!state.join("mine_manifests").exists());
        assert!(!state.join("workspaces").exists());
        assert!(!mine.status.success());
        assert!(String::from_utf8_lossy(&mine.stderr).contains(root.to_str().unwrap()));
        drop(held);
        let retry = run(&home, &root, "stop");
        assert!(retry.status.success(), "{retry:?}");
        assert_eq!(out.stdout, retry.stdout);
        assert!(state.join("workspaces").is_dir());
    }

    #[test]
    fn killed_holder_releases_lock_and_other_folders_are_independent() {
        const CHILD: &str = "IRONMEM_TEST_ROOT_LOCK_CHILD";
        if let Some(dir) = std::env::var_os(CHILD) {
            let root = std::env::current_dir().unwrap();
            assert_eq!(root.as_os_str(), dir);
            assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()));
            let _lock = RootLock::try_acquire(&root, &root).unwrap();
            fs::write(root.join("ready"), "").unwrap();
            thread::sleep(Duration::from_secs(20));
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("locking::killed_holder_releases_lock_and_other_folders_are_independent")
            .current_dir(&root)
            .env(CHILD, &root)
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while !root.join("ready").exists() {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let _other = RootLock::try_acquire(&root, &other).unwrap();
        assert!(matches!(
            RootLock::try_acquire(&root, &root),
            Err(MemoryError::MiningBusy(_))
        ));
        child.kill().unwrap();
        child.wait().unwrap();
        let path = root.join("mine_locks").join(format!("{}.lock", key(&root)));
        assert!(path.is_file());
        drop(RootLock::try_acquire(&root, &root).unwrap());
        assert!(path.is_file());
    }

    // Pause after the first miner has read a secret-looking file but before
    // it evicts rows. Without serialization it can evict the newer version.
    struct PauseAtSkip(mpsc::SyncSender<()>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PauseAtSkip {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "ironmem::ingest"
                && event.fields().any(|f| f.name() == "path")
            {
                self.0.send(()).unwrap();
                thread::park_timeout(Duration::from_secs(5));
            }
        }
    }

    #[test]
    fn overlapping_mines_keep_rows_and_manifest_at_latest_version() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("workspace");
        fs::create_dir(&root).unwrap();
        let note = root.join("note.md");
        fs::write(&note, "api_key=fixture").unwrap();
        let cfg = Config {
            state_dir: home.join("state"),
            db_path: home.join("db.sqlite3"),
            model_dir: home.join("model"),
            model_dir_explicit: true,
            mcp_access_mode: McpAccessMode::Trusted,
            embed_mode: EmbedMode::Noop,
        };
        let first = App::new(cfg.clone()).unwrap();
        let second = App::new(cfg.clone()).unwrap();
        let (tx, rx) = mpsc::sync_channel(0);
        let path = root.to_str().unwrap();
        thread::scope(|scope| {
            let old = scope.spawn(move || {
                let subscriber = tracing_subscriber::registry().with(PauseAtSkip(tx));
                tracing::subscriber::with_default(subscriber, || {
                    mine_directory(&first, path).unwrap();
                });
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            fs::write(&note, "updated").unwrap();
            let held = RootLock::try_acquire(&cfg.state_dir, &root);
            old.thread().unpark();
            assert!(matches!(held, Err(MemoryError::MiningBusy(_))));
            mine_directory(&second, path).unwrap();
            old.join().unwrap();
        });
        let current = fs::read_to_string(&note).unwrap();
        assert_eq!(second.db.count_drawers(None).unwrap(), 1);
        second
            .db
            .with_connection(|c| {
                let content: String =
                    c.query_row("SELECT content FROM drawers", [], |r| r.get(0))?;
                assert_eq!(content, current);
                Ok(())
            })
            .unwrap();
        let manifest = cfg
            .state_dir
            .join("mine_manifests")
            .join(key(&cfg.db_path))
            .join(format!("{}.json", key(&root)));
        let data: serde_json::Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
        assert_eq!(
            data["files"][note.to_str().unwrap()]["content_hash"],
            format!("{:x}", Sha256::digest(current.as_bytes()))
        );
    }
}
