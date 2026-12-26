use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

fn key(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.to_str().unwrap()))[..16].to_owned()
}

#[test]
fn hidden_worker_requires_permission_and_checks_each_request() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    let root = base.join("repo");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&root).unwrap();
    let mut cli = Command::new(env!("CARGO_BIN_EXE_ironmem"));
    cli.current_dir(&base)
        .env("HOME", &home)
        .env("IRONMEM_DB_PATH", "store.sqlite")
        .env("IRONMEM_MODEL_DIR", "missing")
        .env("IRONMEM_EMBED_MODE", "noop")
        .env("IRONMEM_HOOK_MINING_INTERVAL_SECS", "0")
        .env("IRONMEM_HOOK_MINING", "1")
        .env("IRONMEM_MCP_MODE", "restricted");
    assert!(!String::from_utf8(cli.output().unwrap().stderr)
        .unwrap()
        .contains("mine-worker"));
    cli.arg("mine-worker");
    assert!(cli.status().unwrap().success());
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    let db = base.join("store.sqlite");
    assert!(!db.exists());
    let state = home.join(".ironrace-memory/hook_state");
    let queue = state.join("mine_queue").join(key(&db));
    let status = state.join("mine_status").join(key(&db));
    fs::create_dir_all(&queue).unwrap();
    let enqueue = |path: &Path| {
        fs::write(
            queue.join(format!("{}.json", key(path))),
            serde_json::to_vec(path).unwrap(),
        )
        .unwrap();
    };
    let result = |path: &Path| {
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(status.join(format!("{}.json", key(path)))).unwrap(),
        )
        .unwrap()
    };
    enqueue(&home);
    enqueue(&root);
    fs::write(root.join("note.md"), "hello worker").unwrap();
    cli.env_remove("IRONMEM_MCP_MODE");
    assert!(cli.status().unwrap().success());
    if !cfg!(unix) {
        assert!(!db.exists());
        assert!(queue.join(format!("{}.json", key(&root))).is_file());
        assert!(!status.exists());
        return;
    }
    assert!(db.is_file());
    assert_eq!(result(&home)["outcome"], "refused");
    assert_eq!(result(&root)["files"], 1);
    enqueue(&root);
    cli.env("IRONMEM_EMBED_MODE", "real")
        .env("IRONMEM_HOOK_MINING_INTERVAL_SECS", "1");
    let written = fs::metadata(queue.join("last-write"))
        .unwrap()
        .modified()
        .unwrap();
    assert!(cli.status().unwrap().success());
    assert!(written.elapsed().unwrap() >= Duration::from_secs(1));
    assert_eq!(
        fs::metadata(queue.join("last-write"))
            .unwrap()
            .modified()
            .unwrap(),
        written
    );
    assert_eq!(result(&root)["files"], 0);
    assert_eq!(result(&root)["outcome"], "complete");
    // A missing model affects the whole workspace. It must not consume
    // three per-file attempts and leave this content permanently skipped.
    cli.env("IRONMEM_HOOK_MINING_INTERVAL_SECS", "0");
    fs::write(root.join("note.md"), "changed once").unwrap();
    for _ in 0..3 {
        enqueue(&root);
        assert!(cli.status().unwrap().success());
        assert_eq!(result(&root)["outcome"], "failed");
    }
    let failure = result(&root);
    enqueue(&root);
    cli.env("IRONMEM_EMBED_MODE", "noop");
    assert!(cli.status().unwrap().success());
    assert_eq!(result(&root)["files"], 1);
    assert_eq!(result(&root)["outcome"], "complete");
    assert!(failure["error"].as_str().unwrap().contains("model"));
    assert_eq!(failure["failures"], serde_json::json!({}));
    assert_eq!(failure["given_up"], serde_json::json!([]));
    assert_eq!(cli.arg(&root).output().unwrap().status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn busy_worker_keeps_claim_and_uses_each_requests_hidden_policy() {
    use ironmem::ingest::lock::RootLock;
    use std::io::Write;
    use std::process::Stdio;
    use std::time::Instant;

    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    let db = base.join("store.sqlite");
    let state = home.join(".ironrace-memory/hook_state");
    let queue = state.join("mine_queue").join(key(&db));
    let status = state.join("mine_status").join(key(&db));
    fs::create_dir_all(&queue).unwrap();
    let busy = base.join("busy");
    let other = base.join("other");
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ironmem"));
        cmd.current_dir(&base)
            .env_clear()
            .env("HOME", &home)
            .env("IRONMEM_DB_PATH", &db)
            .env("IRONMEM_MODEL_DIR", base.join("missing"))
            .env("IRONMEM_DISABLE_MIGRATION", "1")
            .env("IRONMEM_EMBED_MODE", "noop")
            .env("IRONMEM_HOOK_MINING_INTERVAL_SECS", "0")
            .env("IRONMEM_HOOK_MINING", "1");
        cmd
    };
    // Hold the worker lock so both real hooks queue for the same worker.
    let lock = fs::File::create(queue.join("worker.lock")).unwrap();
    lock.lock().unwrap();
    for (root, mine_hidden) in [(&busy, "true"), (&other, "0")] {
        fs::create_dir(root).unwrap();
        fs::write(root.join("note.md"), "visible note").unwrap();
        fs::write(root.join(".hidden.md"), "hidden note").unwrap();
        let mut hook = command()
            .current_dir(root)
            .env("IRONMEM_MINE_HIDDEN", mine_hidden)
            .env("IRONMEM_NO_DAEMON", "1")
            .args(["hook", "stop", "--harness", "claude-code"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({"cwd":root,"session_id":"test","hook_event_name":"Stop"});
        writeln!(hook.stdin.take().unwrap(), "{payload}").unwrap();
        assert!(hook.wait().unwrap().success());
        assert!(queue.join(format!("{}.json", key(root))).is_file());
    }
    drop(lock);
    let held = RootLock::try_acquire(&state, &busy).unwrap();
    let mut child = command()
        .env("IRONMEM_MINE_HIDDEN", "yes")
        .arg("mine-worker")
        .spawn()
        .unwrap();
    let claim = queue.join(format!("{}.claimed", key(&busy)));
    let done = |root: &Path| status.join(format!("{}.json", key(root)));
    let start = Instant::now();
    while !claim.exists() || !done(&other).exists() {
        assert!(child.try_wait().unwrap().is_none(), "busy request lost");
        assert!(start.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(150));
    assert!(claim.exists());
    assert!(!done(&busy).exists());
    drop(held);
    assert!(child.wait().unwrap().success());
    assert!(!claim.exists());
    for (root, files) in [(&busy, 2), (&other, 1)] {
        let result: serde_json::Value =
            serde_json::from_slice(&fs::read(done(root)).unwrap()).unwrap();
        assert_eq!(result["outcome"], "complete");
        assert_eq!(result["files"], files);
    }
}
