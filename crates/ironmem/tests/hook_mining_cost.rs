use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use ironmem::db::schema::Database;
use ironrace_embed::embedder::EMBED_DIM;

#[test]
fn rejects_paths_outside_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(!inside(&root, Path::new("/")));
    assert!(!inside(&root, &root.join("../other")));
    assert!(inside(&root, &root.join("daemon.sock")));
}

// All four paths are direct children of the canonical temporary directory.
fn inside(root: &Path, path: &Path) -> bool {
    path.parent() == Some(root) && !path.is_symlink()
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
    db: PathBuf,
    files: usize,
}

impl Fixture {
    fn new(files: usize, rows: usize) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(root.join("home")).unwrap();
        let path = root.join("memory.sqlite3");
        let db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        db.with_connection(|c| Ok(c.execute_batch("BEGIN")?))
            .unwrap();
        let mut seed = 418_u64;
        let mut vector = vec![0.0; EMBED_DIM];
        for i in 0..rows {
            for x in &mut vector {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                *x = (seed >> 32) as i32 as f32 / i32::MAX as f32;
            }
            db.insert_drawer(
                &format!("bench-{i}"),
                &format!("Benchmark context {i}"),
                &vector,
                "bench",
                "general",
                "test",
                "test",
            )
            .unwrap();
        }
        db.with_connection(|c| Ok(c.execute_batch("COMMIT")?))
            .unwrap();
        let fixture = Self {
            _temp: temp,
            root,
            workspace,
            db: path,
            files,
        };
        fixture.write_notes(files, 0);
        fixture
    }

    fn write_notes(&self, count: usize, revision: usize) {
        for i in 0..count {
            fs::write(
                self.workspace.join(format!("note-{i}.md")),
                format!("# Note {i}\nLocal benchmark revision {revision}."),
            )
            .unwrap();
        }
    }

    fn command(&self, mode: &str, embed: &str, model: &Path) -> Command {
        let home = self.root.join("home");
        let socket = self.root.join("daemon.sock");
        for path in [&home, &self.db, &socket, &self.workspace] {
            assert!(inside(&self.root, path), "outside fixture: {path:?}");
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_ironmem"));
        command
            .env_clear()
            .current_dir(&self.workspace)
            .env("HOME", home)
            .env("IRONMEM_DB_PATH", &self.db)
            .env("IRONMEM_DAEMON_SOCKET", socket)
            .env("IRONMEM_DISABLE_MIGRATION", "1")
            .env("IRONMEM_MODEL_DIR", model)
            .env("IRONMEM_MCP_MODE", mode)
            .env("IRONMEM_EMBED_MODE", embed)
            .env("IRONMEM_METRICS", "0");
        if mode == "background" {
            command
                .env_remove("IRONMEM_MCP_MODE")
                .env("IRONMEM_HOOK_MINING", "1")
                .env("IRONMEM_HOOK_MINING_INTERVAL_SECS", "0");
        }
        command
    }

    fn run(&self, hook: &str, mode: &str, embed: &str, model: &Path) -> f64 {
        let payload = serde_json::json!({"cwd": self.workspace, "session_id": "cost"}).to_string();
        let mut command = self.command(mode, embed, model);
        command
            .args(["hook", hook, "--harness", "claude-code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let start = Instant::now();
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["hook"], hook);
        assert_eq!(json["workspace_root"], self.workspace.to_str().unwrap());
        ms
    }

    fn verify(&self, revision: Option<usize>) {
        let db = Database::open(&self.db).unwrap();
        db.with_connection(|c| {
            let mut stmt = c.prepare("SELECT content FROM drawers WHERE added_by='mine'")?;
            let notes = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(notes.len(), if revision.is_some() { self.files } else { 0 });
            if let Some(rev) = revision {
                for i in 0..5 {
                    assert!(notes.contains(&format!("# Note {i}\nLocal benchmark revision {rev}.")));
                }
            }
            Ok(())
        }).unwrap();
    }
}

fn samples(label: &str, once: bool, mut run: impl FnMut(usize) -> f64) {
    let mut times = vec![run(0)];
    let n = if once {
        1
    } else if times[0] < 1000.0 {
        20
    } else {
        5
    };
    for i in 1..n {
        times.push(run(i));
    }
    report(label, times);
}

fn report(label: &str, mut times: Vec<f64>) {
    let n = times.len();
    times.sort_by(f64::total_cmp);
    let median = (times[(n - 1) / 2] + times[n / 2]) / 2.0;
    let max = times[n - 1];
    if n == 20 {
        eprintln!(
            "{label} n=20 p50={median:.2} p95={:.2} max={max:.2} ms",
            times[18]
        );
    } else {
        eprintln!("{label} n={n} median={median:.2} max={max:.2} ms");
    }
}

fn embed_modes(model: &Path) -> &'static [&'static str] {
    if model.join("model.onnx").is_file() && model.join("tokenizer.json").is_file() {
        &["real", "noop"]
    } else {
        eprintln!(
            "Skipping real rows, missing model or tokenizer in {}",
            model.display()
        );
        &["noop"]
    }
}

#[test]
#[ignore = "release benchmark, see docs/BENCHMARKS.md"]
fn hook_mining_cost() {
    let model = PathBuf::from(std::env::var_os("HOME").expect("HOME"))
        .join(".ironrace/models/bge-base-en-v1.5");
    let modes = embed_modes(&model);
    for (files, rows) in [(100, 1000), (2000, 40000)] {
        for &embed in modes {
            let mut fixture = Fixture::new(files, rows);
            let run = |f: &Fixture, mode| f.run("stop", mode, embed, &model);
            let label = format!("stop {files}/{rows} {embed}");
            samples(&format!("{label} read-only never"), files == 2000, |_| {
                let ms = run(&fixture, "read-only");
                fixture.verify(None);
                ms
            });
            samples(&format!("{label} trusted never"), files == 2000, |i| {
                if i > 0 {
                    fixture = Fixture::new(files, rows);
                }
                let ms = run(&fixture, "trusted");
                fixture.verify(Some(0));
                ms
            });
            for mode in ["read-only", "trusted"] {
                samples(&format!("{label} {mode} unchanged"), false, |_| {
                    let ms = run(&fixture, mode);
                    fixture.verify(Some(0));
                    ms
                });
                if files == 100 {
                    let ms = fixture.run("precompact", mode, embed, &model);
                    fixture.verify(Some(0));
                    eprintln!("precompact {files}/{rows} {embed} {mode} unchanged n=1 {ms:.2} ms");
                }
            }
            for mode in ["read-only", "trusted"] {
                samples(&format!("{label} {mode} changed"), false, |i| {
                    fixture.write_notes(5, i + 1);
                    let ms = run(&fixture, mode);
                    fixture.verify(Some(if mode == "trusted" { i + 1 } else { 0 }));
                    ms
                });
            }
        }
    }
}

#[test]
fn absent_model_keeps_noop() {
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(embed_modes(temp.path()), ["noop"]);
}

#[cfg(unix)]
mod stages {
    use super::*;
    use ironrace_embed::{embedder::ensure_model_in_dir, Embedder};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader};
    use std::os::unix::{net::UnixStream, process::CommandExt};
    use std::time::Duration;

    #[test]
    #[ignore = "release benchmark, see docs/BENCHMARKS.md"]
    fn hook_stage_cost() {
        let model = PathBuf::from(std::env::var_os("HOME").expect("HOME"))
            .join(".ironrace/models/bge-base-en-v1.5");
        let small = Fixture::new(5, 0);
        measure_spawn(&small, &model);
        for (files, rows, count) in [(100, 1000, 20), (2000, 40000, 5)] {
            let fixture = Fixture::new(files, rows);
            if embed_modes(&model).contains(&"real") {
                measure_daemon(&fixture, &model, count);
            }
            measure_stages(&Fixture::new(files, rows), &model, rows);
        }
    }

    fn timed<T>(action: impl FnOnce() -> T) -> (T, f64) {
        let start = Instant::now();
        let result = action();
        (result, start.elapsed().as_secs_f64() * 1000.)
    }

    fn measure_spawn(f: &Fixture, model: &Path) {
        samples("detached spawn", false, |_| {
            let (mut child, ms) = timed(|| {
                f.command("trusted", "real", model)
                    .arg("--version")
                    .process_group(0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            });
            assert!(child.wait().unwrap().success());
            ms
        });
    }

    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn request(socket: &Path, method: &str, params: Value) -> Value {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 1);
        assert!(
            response["result"].is_object() && response["result"]["isError"] != true,
            "{response}"
        );
        response
    }

    fn fresh_client(f: &Fixture, model: &Path, socket: &Path) -> Value {
        let mut proxy = KillOnDrop(
            f.command("trusted", "real", model)
                .env("IRONMEM_AUTO_BOOTSTRAP", "0")
                .args(["serve", "--no-autospawn", "--connect"])
                .arg(socket)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut input = proxy.0.stdin.take().unwrap();
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
        )
        .unwrap();
        // Keep stdin open until the proxy has delivered its reply.
        let mut line = String::new();
        BufReader::new(proxy.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        drop(input);
        assert!(proxy.0.wait().unwrap().success());
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 1);
        response
    }

    fn walk_files(f: &Fixture) -> Vec<PathBuf> {
        ignore::WalkBuilder::new(&f.workspace)
            .git_global(false)
            .parents(false)
            .build()
            .map(|entry| entry.unwrap().into_path())
            .filter(|path| path.is_file())
            .collect()
    }

    fn read_and_hash(paths: &[PathBuf]) -> usize {
        let mut count = 0;
        for path in paths {
            let content = fs::read_to_string(path).unwrap();
            std::hint::black_box(format!("{:x}", Sha256::digest(content.trim().as_bytes())));
            count += 1;
        }
        count
    }

    fn warm_daemon(f: &Fixture, model: &Path) -> (KillOnDrop, impl Fn() -> bool) {
        let socket = f.root.join("daemon.sock");
        let mut daemon = KillOnDrop(
            f.command("trusted", "real", model)
                .env("IRONMEM_AUTO_BOOTSTRAP", "0")
                .args(["serve", "--listen"])
                .arg(&socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let query_socket = socket.clone();
        let search = move || {
            let response = request(
                &query_socket,
                "tools/call",
                json!({"name":"search","arguments":{"query":"Benchmark context","limit":5}}),
            );
            let body: Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            if body["warming_up"] == true {
                return false;
            }
            assert!(
                body["results"].is_array() || body["results"].is_object(),
                "{body}"
            );
            true
        };
        let start = Instant::now();
        while !socket.exists() || !search() {
            assert!(start.elapsed().as_secs() < 120 && daemon.0.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(100));
        }
        (daemon, search)
    }

    fn measure_daemon(f: &Fixture, model: &Path, n: usize) {
        let (_daemon, search) = warm_daemon(f, model);
        let socket = f.root.join("daemon.sock");
        let ping = || {
            let (reply, ms) = timed(|| fresh_client(f, model, &socket));
            assert!(reply["result"]["protocolVersion"].is_string(), "{reply}");
            ms
        };
        let db = Database::open(&f.db).unwrap();
        let mut first = vec![];
        let mut next = vec![];
        let mut busy = vec![];
        let mut idle = vec![];
        for i in 0..n {
            idle.push(ping());
            let generation = db.vector_generation().unwrap();
            let id = format!("bench-{i}");
            assert!(db.delete_drawer(&id).unwrap());
            db.insert_drawer(
                &id,
                &format!("Benchmark context revised {i}"),
                &[0.01; EMBED_DIM],
                "bench",
                "general",
                "test",
                "test",
            )
            .unwrap();
            assert!(db.vector_generation().unwrap() > generation);
            std::thread::scope(|scope| {
                let rebuilding = scope.spawn(|| timed(&search));
                std::thread::sleep(Duration::from_millis(100));
                assert!(!rebuilding.is_finished(), "search ended before probe");
                busy.push(ping());
                let (ok, ms) = rebuilding.join().unwrap();
                assert!(ok);
                first.push(ms);
            });
            next.push(timed(|| assert!(search())).1);
        }
        for (name, times) in [
            ("idle", idle),
            ("busy", busy),
            ("first", first),
            ("next", next),
        ] {
            report(&format!("{} files daemon {name}", f.files), times);
        }
    }

    fn worker_paths(f: &Fixture) -> (PathBuf, PathBuf) {
        let key =
            |path: &Path| format!("{:x}", Sha256::digest(path.to_str().unwrap()))[..16].to_owned();
        let state = f.root.join("home/.ironrace-memory/hook_state");
        let store = key(&f.db);
        (
            state.join("mine_queue").join(&store).join("worker.lock"),
            state
                .join("mine_status")
                .join(store)
                .join(format!("{}.json", key(&f.workspace))),
        )
    }

    fn wait_for_worker(f: &Fixture) -> Value {
        let (lock, snapshot) = worker_paths(f);
        let start = Instant::now();
        loop {
            if let Ok(bytes) = fs::read(&snapshot) {
                let result: Value = serde_json::from_slice(&bytes).unwrap();
                if result.get("unconfirmed").is_none()
                    && fs::File::open(&lock).is_ok_and(|l| l.try_lock_shared().is_ok())
                {
                    assert!(
                        matches!(result["outcome"].as_str(), Some("partial" | "complete")),
                        "{result}"
                    );
                    return result;
                }
            }
            assert!(start.elapsed().as_secs() < 120, "worker timeout");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    #[test]
    fn benchmark_background_runs_real_worker() {
        let f = Fixture::new(5, 1);
        f.run("stop", "background", "noop", &f.root);
        let start = Instant::now();
        assert_eq!(wait_for_worker(&f)["files"], 5);
        assert!(start.elapsed().as_secs() < 10);
        f.verify(Some(0));
    }

    #[cfg(target_os = "macos")]
    fn worker_usage(f: &Fixture, model: &Path, changed: bool) {
        // Let Stop publish a request, but reserve the worker process for time(1).
        let (lock, snapshot) = worker_paths(f);
        let owner = fs::File::open(lock).unwrap();
        owner.lock().unwrap();
        if changed {
            f.write_notes(5, 100);
        }
        fs::remove_file(snapshot).unwrap();
        f.run("stop", "background", "real", model);
        drop(owner);
        let worker = f.command("background", "real", model);
        let out = Command::new("/usr/bin/time")
            .env_clear()
            .envs(
                worker
                    .get_envs()
                    .filter_map(|(k, v)| v.map(|value| (k, value))),
            )
            .current_dir(&f.workspace)
            .args(["-l"])
            .arg(worker.get_program())
            .arg("mine-worker")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stats = String::from_utf8(out.stderr).unwrap();
        assert!(
            stats.contains(" real ") && stats.contains("maximum resident set size"),
            "{stats}"
        );
        for line in stats
            .lines()
            .filter(|l| l.contains(" real ") || l.contains("maximum resident set size"))
        {
            eprintln!("{} changed={changed} {line}", f.files);
        }
        assert_eq!(wait_for_worker(f)["files"], if changed { 5 } else { 0 });
        f.verify(Some(if changed { 100 } else { 0 }));
    }

    #[test]
    #[ignore = "release benchmark, see docs/BENCHMARKS.md"]
    fn background_cost() {
        let model = PathBuf::from(std::env::var_os("HOME").expect("HOME"))
            .join(".ironrace/models/bge-base-en-v1.5");
        if !embed_modes(&model).contains(&"real") {
            return;
        }
        for (files, rows) in [(100, 1000), (2000, 40000)] {
            let f = Fixture::new(files, rows);
            let (_, snapshot) = worker_paths(&f);
            let start = Instant::now();
            let mut remaining = files;
            while remaining > 0 {
                let ms = f.run("stop", "background", "real", &model);
                let result = wait_for_worker(&f);
                let count = result["files"].as_u64().unwrap() as usize;
                assert!((1..=64).contains(&count));
                if remaining == files {
                    eprintln!(
                        "{files} first stop={ms:.2} first {count} rows by {:.2} ms",
                        start.elapsed().as_secs_f64() * 1000.
                    );
                }
                remaining -= count;
                assert_eq!(result["files_left"], remaining);
                if remaining > 0 {
                    fs::remove_file(&snapshot).unwrap();
                }
            }
            f.verify(Some(0));
            let (_daemon, search) = warm_daemon(&f, &model);
            for changed in [false, true] {
                let mut control = vec![];
                let mut hooks = vec![];
                let mut ready = vec![];
                let mut searches = vec![];
                for i in 1..=20 {
                    let rev = if changed { 100 + i } else { 0 };
                    if changed {
                        f.write_notes(5, rev);
                    }
                    control.push(f.run("stop", "read-only", "real", &model));
                    fs::remove_file(&snapshot).unwrap();
                    let start = Instant::now();
                    hooks.push(f.run("stop", "background", "real", &model));
                    let result = wait_for_worker(&f);
                    ready.push(start.elapsed().as_secs_f64() * 1000.);
                    assert_eq!(result["files"], if changed { 5 } else { 0 });
                    if files == 100 || i <= 5 {
                        searches.push(timed(|| assert!(search())).1);
                    }
                    f.verify(Some(rev));
                }
                for (name, times) in [
                    ("control", control),
                    ("hook", hooks),
                    ("ready", ready),
                    ("search", searches),
                ] {
                    report(&format!("{files} changed={changed} {name}"), times);
                }
                #[cfg(target_os = "macos")]
                worker_usage(&f, &model, changed);
            }
            fs::remove_file(snapshot).unwrap();
            let ro = f.run("precompact", "read-only", "real", &model);
            let bg = f.run("precompact", "background", "real", &model);
            assert_eq!(wait_for_worker(&f)["files"], 0);
            eprintln!("{files} precompact control={ro:.2} background={bg:.2} ms");
        }
    }

    fn measure_stages(f: &Fixture, model: &Path, rows: usize) {
        let (db, open) = timed(|| {
            let db = Database::open(&f.db).unwrap();
            db.migrate().unwrap();
            db.wal_prune(None).unwrap();
            db
        });
        let (mut embedder, checksum, load) = if embed_modes(model).contains(&"real") {
            let (path, checksum) = timed(|| ensure_model_in_dir(model, false).unwrap());
            let (embedder, load) = timed(|| Embedder::new(&path).unwrap());
            (embedder, checksum, load)
        } else {
            (Embedder::new_noop(), 0., 0.)
        };
        let (vectors, read) = timed(|| {
            let pairs = db.load_all_vectors().unwrap();
            pairs.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>()
        });
        let (index, build) = timed(|| ironrace_core::VectorIndex::build(&vectors, 100));
        assert_eq!(index.len(), rows);
        let (paths, walk) = timed(|| walk_files(f));
        assert_eq!(paths.len(), f.files);
        let (count, hash) = timed(|| read_and_hash(&paths));
        assert_eq!(count, f.files);
        eprintln!("{rows} rows open={open:.2} checksum={checksum:.2} load={load:.2} vectors={read:.2} build={build:.2} walk={walk:.2} read_hash={hash:.2} ms");
        let path = f.workspace.join("note-0.md");
        let source = path.to_str().unwrap();
        let mut embeds = vec![];
        let mut writes = vec![];
        for i in 0..=20 {
            f.write_notes(1, i);
            let content = fs::read_to_string(&path).unwrap();
            let (v, embed) = timed(|| embedder.embed_batch(&[&content]).unwrap());
            let (deleted, write) = timed(|| {
                db.with_connection(|c| Ok(c.execute_batch("BEGIN")?))
                    .unwrap();
                let deleted = db.delete_drawers_by_source_file(source).unwrap();
                db.insert_drawer(
                    &format!("changed-{i}"),
                    &content,
                    &v,
                    "workspace",
                    "general",
                    source,
                    "mine",
                )
                .unwrap();
                db.with_connection(|c| Ok(c.execute_batch("COMMIT")?))
                    .unwrap();
                deleted
            });
            if i > 0 {
                assert_eq!(deleted, 1);
                embeds.push(embed);
                writes.push(write);
            }
        }
        report("embed chunk", embeds);
        report("replace file", writes);
    }
}
