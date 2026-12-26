//! Non-plugin Claude hooks, through the shell, detached worker and doctor.
#![cfg(unix)]

use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_ironmem");
const OPT_IN: &str = "IRONMEM_HOOK_MINING=1 ";

fn key(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.to_str().unwrap()))[..16].to_owned()
}

fn until(label: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "waiting for {label}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

struct Install {
    _temp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    db: PathBuf,
    queue: PathBuf,
    settings: Value,
}

impl Install {
    fn new(prefix: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let repo = base.join("project");
        let home = base.join("home");
        let db = base.join("store.sqlite");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir(&repo).unwrap();
        let queue = home
            .join(".ironrace-memory/hook_state/mine_queue")
            .join(key(&db));
        // Match _claude_hook_command in scripts/install-ironmem.sh.
        // A space in the install path exercises the installer's shell quoting.
        let installed = base.join("local bin/ironmem");
        fs::create_dir(installed.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(BIN, &installed).unwrap();
        let program = installed.to_str().unwrap().replace('\'', "'\\''");
        let entry = |name: &str| {
            let command = format!("{prefix}'{program}' hook {name} --harness claude-code");
            json!([{"hooks":[{"type":"command","command":command}]}])
        };
        let settings = json!({"hooks":{"Stop":entry("stop"), "PreCompact":entry("precompact")}});
        fs::write(home.join(".claude/settings.json"), settings.to_string()).unwrap();
        let install = Self {
            _temp: temp,
            home,
            repo,
            db,
            queue,
            settings,
        };
        let out = install.command(BIN).arg("report").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        install
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("IRONMEM_DB_PATH", &self.db)
            .env("IRONMEM_MODEL_DIR", self.home.join("models"))
            .env("IRONMEM_NO_DAEMON", "1")
            .env("IRONMEM_EMBED_MODE", "noop")
            .env("IRONMEM_HOOK_MINING_INTERVAL_SECS", "0");
        cmd
    }

    fn hook(&self, event: &str, cwd: &Path) -> Child {
        let line = self.settings["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let mut child = self
            .command("/bin/sh")
            .current_dir(cwd)
            .args(["-c", line])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = json!({"cwd":cwd, "session_id":"test", "hook_event_name":event});
        writeln!(child.stdin.take().unwrap(), "{payload}").unwrap();
        child
    }

    fn snapshot(&self) -> Option<Value> {
        let path = self
            .home
            .join(".ironrace-memory/hook_state/mine_status")
            .join(key(&self.db))
            .join(format!("{}.json", key(&self.repo)));
        fs::read(path)
            .ok()
            .map(|data| serde_json::from_slice(&data).unwrap())
    }

    fn run(&self, event: &str) -> Value {
        let previous = self.snapshot();
        success(self.hook(event, &self.repo));
        assert!(self.queue.exists(), "no mining request from {event}");
        until("new worker result", || {
            self.snapshot()
                .is_some_and(|s| Some(&s) != previous.as_ref() && s.get("unconfirmed").is_none())
                && File::open(self.queue.join("worker.lock"))
                    .is_ok_and(|file| file.try_lock_shared().is_ok())
        });
        self.snapshot().unwrap()
    }

    fn rows(&self) -> Vec<(String, String)> {
        let db = Connection::open(&self.db).unwrap();
        let mut query = db
            .prepare(
                "SELECT source_file,content FROM drawers
                    WHERE added_by='mine' ORDER BY source_file",
            )
            .unwrap();
        query
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn assert_tree(&self) {
        let mut tree: Vec<_> = fs::read_dir(&self.repo)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.display().to_string(),
                    fs::read_to_string(path).unwrap(),
                )
            })
            .collect();
        tree.sort();
        assert_eq!(self.rows(), tree);
    }

    fn doctor(&self, mining: &str, rows: &str) -> String {
        let out = self
            .command(BIN)
            .args(["doctor", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        let check = |name: &str| {
            doc["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == name)
                .unwrap()
        };
        let line = check("hook_mining");
        assert_eq!(line["status"], mining, "{line}");
        assert_eq!(check("mined_rows")["status"], rows);
        line["summary"].as_str().unwrap().to_string()
    }
}

fn success(child: Child) {
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn installer_hooks_track_creates_edits_and_removals() {
    for event in ["Stop", "PreCompact"] {
        let f = Install::new(OPT_IN);
        fs::write(f.repo.join("anchor.md"), "keep").unwrap();
        let note = f.repo.join("note.md");
        fs::write(&note, "first").unwrap();
        assert_eq!(f.run(event)["files"], 2);
        f.assert_tree();
        fs::write(&note, "edited text").unwrap();
        assert_eq!(f.run(event)["files"], 1);
        f.assert_tree();
        fs::remove_file(note).unwrap();
        assert_eq!(f.run(event)["removed"], 1);
        f.assert_tree();
        f.doctor("ok", "ok");
    }
}

#[test]
fn bare_read_only_and_home_stops_never_mine() {
    for (prefix, home, reason) in [
        ("", false, "read-only"),
        (
            "IRONMEM_MCP_MODE=read-only IRONMEM_HOOK_MINING=1 ",
            false,
            "read-only",
        ),
        (OPT_IN, true, "home directory"),
    ] {
        let f = Install::new(prefix);
        let cwd = if home { &f.home } else { &f.repo };
        fs::write(cwd.join("note.md"), "private").unwrap();
        success(f.hook("Stop", cwd));
        if prefix.is_empty() {
            success(f.hook("PreCompact", cwd));
        }
        assert!(!f.queue.exists());
        assert!(f.rows().is_empty());
        let summary = f.doctor("warn", "info");
        assert!(summary.contains(reason), "{summary}");
    }
}

#[test]
fn doctor_reports_an_opted_in_stop_beside_a_bare_precompact() {
    let mut f = Install::new(OPT_IN);
    fs::write(f.repo.join("note.md"), "text").unwrap();
    f.run("Stop");
    let command = &mut f.settings["hooks"]["PreCompact"][0]["hooks"][0]["command"];
    *command = command.as_str().unwrap().replace(OPT_IN, "").into();
    fs::write(f.home.join(".claude/settings.json"), f.settings.to_string()).unwrap();
    let summary = f.doctor("warn", "ok");
    for phrase in ["Stop background mining", "ago", "PreCompact: read-only"] {
        assert!(summary.contains(phrase), "{summary}");
    }
}

#[test]
fn session_start_queues_nothing() {
    let f = Install::new(OPT_IN);
    fs::write(f.repo.join("note.md"), "text").unwrap();
    let mut child = f
        .command(BIN)
        .env("IRONMEM_HOOK_MINING", "1")
        .args(["hook", "session-start", "--harness", "claude-code"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({"cwd":f.repo, "session_id":"test", "hook_event_name":"SessionStart"});
    writeln!(child.stdin.take().unwrap(), "{payload}").unwrap();
    success(child);
    assert!(!f.queue.exists());
    assert!(f.rows().is_empty());
}

fn notes(repo: &Path, count: usize) {
    for i in 0..count {
        fs::write(repo.join(format!("note-{i}.md")), format!("text {i}")).unwrap();
    }
}

#[test]
fn stops_drain_backlog_in_bounded_batches() {
    let f = Install::new(OPT_IN);
    notes(&f.repo, 200);
    let mut remaining = 200;
    while remaining > 0 {
        let result = f.run("Stop");
        let files = result["files"].as_u64().unwrap();
        assert!((1..=64).contains(&files));
        assert_eq!(result["chunks"], files);
        remaining -= files;
        assert_eq!(result["files_left"], remaining);
        assert_eq!(f.rows().len() as u64, 200 - remaining);
        assert_eq!(
            result["outcome"],
            if remaining == 0 {
                "complete"
            } else {
                "partial"
            }
        );
    }
    f.assert_tree();
}

impl Install {
    fn worker(&self) -> Child {
        self.command(BIN)
            .env("IRONMEM_HOOK_MINING", "1")
            .arg("mine-worker")
            .spawn()
            .unwrap()
    }

    fn worker_busy(&self) -> bool {
        File::open(self.queue.join("worker.lock"))
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
    }
}

#[test]
fn ten_concurrent_stops_drain_without_duplicates() {
    let f = Install::new(OPT_IN);
    notes(&f.repo, 10);
    let burst: Vec<_> = (0..10).map(|_| f.hook("Stop", &f.repo)).collect();
    for child in burst {
        success(child);
    }
    until("drained burst", || {
        f.snapshot().is_some_and(|s| s["outcome"] == "complete")
            && !f.worker_busy()
            && fs::read_dir(&f.queue).unwrap().all(|entry| {
                !entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "json" || ext == "claimed")
            })
    });
    f.assert_tree();
}

#[test]
fn competing_worker_cannot_claim_a_pending_stop() {
    let f = Install::new(OPT_IN);
    notes(&f.repo, 10);
    let request = f.queue.join(format!("{}.json", key(&f.repo)));
    // Publish a second real request under a different root, then hold the
    // first worker at migration while its competitor tries to claim it.
    let second = f.home.join("second");
    fs::create_dir(&second).unwrap();
    let second_request = f.queue.join(format!("{}.json", key(&second)));
    fs::create_dir_all(&f.queue).unwrap();
    let lock = File::create(f.queue.join("worker.lock")).unwrap();
    lock.lock().unwrap();
    success(f.hook("Stop", &f.repo));
    success(f.hook("Stop", &second));
    assert!(request.exists() && second_request.exists());
    drop(lock);
    let db = Connection::open(&f.db).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut owner = f.worker();
    until("worker inside migration", || {
        f.worker_busy() && (!request.exists() || !second_request.exists())
    });
    let mut competitor = f.worker();
    until("second worker to exit", || {
        competitor.try_wait().unwrap().is_some()
    });
    assert!(competitor.wait().unwrap().success());
    assert!(f.worker_busy());
    assert_ne!(request.is_file(), second_request.is_file());
    db.execute_batch("COMMIT").unwrap();
    assert!(owner.wait().unwrap().success());
    assert!(!request.exists() && !second_request.exists());
    f.assert_tree();
}

// Keep the second transaction open long enough to observe a committed
// prefix even on a fast filesystem. No content or write results are changed.
fn slow_second_insert(f: &Install, steps: usize) -> Connection {
    notes(&f.repo, 3);
    let db = Connection::open(&f.db).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER slow_insert BEFORE INSERT ON drawers
        WHEN NEW.added_by='mine' AND (SELECT count(*) FROM drawers WHERE added_by='mine')=1
        BEGIN
          SELECT sum(n) FROM (WITH RECURSIVE delay(n) AS (
            VALUES(0) UNION ALL SELECT n+1 FROM delay WHERE n<{steps}
          ) SELECT n FROM delay);
        END;",
    ))
    .unwrap();
    db
}

// A loaded runner can deschedule the test through the entire second
// insert. Retry only missed interleavings, always against a fresh store.
// A timeout, failed command, or wrong recovery result fails immediately.
const INSERT_DELAYS: [usize; 3] = [500_000, 1_000_000, 2_000_000];

#[test]
fn stop_recovers_after_kill_between_file_commits() {
    use std::os::unix::process::ExitStatusExt;

    for steps in INSERT_DELAYS {
        let f = Install::new(OPT_IN);
        let db = slow_second_insert(&f, steps);
        // Let Stop publish the real request but take ownership of its worker
        // ourselves so only a child of this test can ever be killed.
        fs::create_dir_all(&f.queue).unwrap();
        let lock = File::create(f.queue.join("worker.lock")).unwrap();
        lock.lock().unwrap();
        success(f.hook("Stop", &f.repo));
        drop(lock);
        let mut child = f.worker();
        until("first committed file", || !f.rows().is_empty());
        child.kill().unwrap();
        let status = child.wait().unwrap();
        db.execute_batch("DROP TRIGGER slow_insert").unwrap();
        let rows = f.rows();
        if rows.len() > 1 {
            assert!(status.success() || status.signal() == Some(libc::SIGKILL));
            continue;
        }
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert_eq!(rows.len(), 1);
        assert!(f.snapshot().unwrap()["unconfirmed"].is_array());
        fs::remove_file(&rows[0].0).unwrap();
        assert_eq!(f.run("Stop")["removed"], 1);
        f.assert_tree();
        return;
    }
    panic!("worker always committed the second file before the kill");
}

#[test]
fn stop_after_overlapping_manual_mine_matches_disk() {
    for steps in INSERT_DELAYS {
        let f = Install::new(OPT_IN);
        let db = slow_second_insert(&f, steps);
        success(f.hook("Stop", &f.repo));
        until("first committed file", || !f.rows().is_empty());
        let first = f.rows()[0].0.clone();
        fs::write(first, "changed during worker").unwrap();
        let manual = f.command(BIN).arg("mine").arg(&f.repo).spawn().unwrap();
        let overlapped = f.worker_busy();
        success(manual);
        until("worker exit", || !f.worker_busy());
        db.execute_batch("DROP TRIGGER slow_insert").unwrap();
        assert_eq!(f.snapshot().unwrap()["outcome"], "complete");
        if !overlapped {
            continue;
        }
        f.run("Stop");
        f.assert_tree();
        return;
    }
    panic!("worker always exited before manual mine launched");
}
