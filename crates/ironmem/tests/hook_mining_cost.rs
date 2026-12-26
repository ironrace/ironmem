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

    fn run(&self, hook: &str, mode: &str, embed: &str, model: &Path) -> f64 {
        let home = self.root.join("home");
        let socket = self.root.join("daemon.sock");
        for path in [&home, &self.db, &socket, &self.workspace] {
            assert!(inside(&self.root, path), "outside fixture: {path:?}");
        }
        let payload = serde_json::json!({"cwd": self.workspace, "session_id": "cost"}).to_string();
        let mut command = Command::new(env!("CARGO_BIN_EXE_ironmem"));
        command
            .env_clear()
            .current_dir(&self.workspace)
            .args(["hook", hook, "--harness", "claude-code"])
            .env("HOME", home)
            .env("IRONMEM_DB_PATH", &self.db)
            .env("IRONMEM_DAEMON_SOCKET", socket)
            .env("IRONMEM_DISABLE_MIGRATION", "1")
            .env("IRONMEM_MODEL_DIR", model)
            .env("IRONMEM_MCP_MODE", mode)
            .env("IRONMEM_EMBED_MODE", embed)
            .env("IRONMEM_METRICS", "0")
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
