//! Focused verification for tiered reviews. See docs/focused-checks.md.
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::gate_config::{GateConfig, GateConfigState};
use super::snapshot::{Snapshot, SnapshotKey};
use super::{
    dispatch,
    process_tree::{self, ProcessTracker},
    scrub,
};

#[cfg(all(test, unix))]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub file: Option<TestFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestFile {
    pub path: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Reproduced,
    NotReproduced,
    Inconclusive,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    /// Display only. Named checks can have a command without a replayable artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub key: SnapshotKey,
    /// Identity of the exact check passed to verify. Absent on legacy evidence.
    #[serde(default)]
    pub check_digest: Option<String>,
    pub outcome: Outcome,
    pub reason: String,
    pub exit_code: Option<i32>,
    /// None means unreplayable. Never execute stored argv directly.
    pub artifact: Option<Artifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub check: Check,
    pub argv: Vec<String>,
}

fn ident(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Check {
    /// Stable identity, including a generated test's path and exact source.
    pub fn fingerprint(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("check serialization cannot fail");
        format!("{:x}", Sha256::digest(bytes))
    }

    pub(super) fn target(&self) -> Result<Option<&str>, ()> {
        if self.name.len() > 256 || !self.name.split("::").all(ident) {
            return Err(());
        }
        self.file
            .as_ref()
            .map(|file| {
                let stem = file
                    .path
                    .strip_prefix("tests/")
                    .and_then(|p| p.strip_suffix(".rs"))
                    .ok_or(())?;
                if stem.len() > 100 || !ident(stem) || file.source.len() > 65536 {
                    return Err(());
                }
                Ok(stem)
            })
            .transpose()
    }
}

impl TestFile {
    // Only called after validating the literal path, before starting any repo code.
    fn write(&self, root: &Path) -> std::io::Result<()> {
        let tests = root.join("tests");
        if let Err(e) = fs::create_dir(&tests) {
            if e.kind() != std::io::ErrorKind::AlreadyExists
                || !fs::symlink_metadata(tests)?.is_dir()
            {
                return Err(e);
            }
        }
        fs::File::create_new(root.join(&self.path))?.write_all(self.source.as_bytes())
    }
}

/// bin is the operator's absolute Rust toolchain bin directory, never reviewer input.
pub fn verify(snapshot: &Snapshot, gate: &GateConfig, check: &Check, bin: &Path) -> Verification {
    verify_replay(snapshot, gate, check, bin, None, Duration::from_secs(1200))
}

/// Rebuild argv from the current approved gate. Reject command drift before
/// creating files or launching Cargo, including a workspace scope change.
pub(super) fn verify_replay(
    snapshot: &Snapshot,
    gate: &GateConfig,
    check: &Check,
    bin: &Path,
    expected: Option<&Artifact>,
    remaining: Duration,
) -> Verification {
    let started = Instant::now();
    let mut result = Verification {
        command: None,
        key: snapshot.key().clone(),
        check_digest: Some(check.fingerprint()),
        outcome: Outcome::Skipped,
        reason: "unsupported or unapproved gate".into(),
        exit_code: None,
        artifact: None,
    };
    if !cfg!(unix)
        || !gate.repo.eq_ignore_ascii_case(&result.key.repo)
        || gate.state != GateConfigState::Approved
    {
        return result;
    }
    let workspace = gate
        .gate_commands()
        .iter()
        .any(|s| s == "cargo test --workspace");
    if !workspace && !gate.gate_commands().iter().any(|s| s == "cargo test") {
        return result;
    }
    let Ok(target) = check.target() else {
        result.reason = "invalid selector or test file".into();
        return result;
    };
    let mut args = vec!["test"];
    if workspace {
        args.push("--workspace")
    }
    if let Some(target) = target {
        args.extend(["--test", target, "--message-format=json"])
    }
    args.extend(["--no-fail-fast", &check.name, "--", "--exact"]);
    let cargo = "cargo";
    let prepared = artifact(check, std::iter::once(cargo).chain(args.iter().copied()));
    if expected.is_some() && expected != prepared.as_ref() {
        result.reason = "replay command changed".into();
        return result;
    }
    result.outcome = Outcome::Inconclusive;
    let Ok(checkout) = snapshot.checkout() else {
        result.reason = "checkout failed".into();
        return result;
    };
    let root = checkout.path();
    if check.file.as_ref().is_some_and(|f| f.write(root).is_err()) {
        result.reason = "cannot create new test safely".into();
        return result;
    }
    let home = root.join(format!(".focused-{}", Uuid::new_v4()));
    let Ok(path) = std::env::join_paths([bin, Path::new("/usr/bin"), Path::new("/bin")]) else {
        result.reason = "invalid toolchain".into();
        return result;
    };
    if !bin.is_absolute() || !bin.join("cargo").is_file() || fs::create_dir(&home).is_err() {
        result.reason = "provisioning failed".into();
        return result;
    }
    let mut cmd = Command::new(cargo);
    cmd.args(&args)
        .current_dir(root)
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("CARGO_HOME", home.join("cargo"))
        .env("CARGO_TARGET_DIR", home.join("target"))
        .env("RUSTC", bin.join("rustc"))
        .env("RUSTDOC", bin.join("rustdoc"));
    result.command =
        Some(scrub::scrub_and_bound(&format!("{cargo} {}", args.join(" ")), 1024).text);
    result.artifact = prepared;
    let timeout = Duration::from_secs(gate.wall_clock_timeout_secs.unwrap_or(1200).min(1200));
    let remaining = remaining.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        result.reason = "verification deadline exhausted".into();
        return result;
    }
    match run(&mut cmd, timeout.min(remaining)) {
        Err(reason) => result.reason = reason.into(),
        Ok((code, stdout, stderr)) => {
            result.exit_code = code;
            if let Some(file) = &check.file {
                if !compiled_test(&stdout, &root.join(&file.path)) {
                    result.reason = "generated test target unconfirmed".into();
                    return result;
                }
            }
            result.outcome = classify(&check.name, code, &stdout, &stderr);
            result.reason = match result.outcome {
                Outcome::Reproduced => "selected test failed",
                Outcome::NotReproduced => "selected test passed",
                _ => "no unique conclusive test result",
            }
            .into();
        }
    }
    result
}

fn artifact<'a>(check: &Check, command: impl Iterator<Item = &'a str>) -> Option<Artifact> {
    // A name alone cannot identify an unchanged test across commits. Another
    // package or target could provide the only match on the next head.
    let file = check.file.as_ref()?;
    let argv: Vec<_> = command.map(str::to_owned).collect();
    if argv.iter().any(|s| scrub::scrub_secrets(s).1)
        || scrub::scrub_secrets(&file.path).1
        || scrub::scrub_secrets(&file.source).1
    {
        return None;
    }
    Some(Artifact {
        check: check.clone(),
        argv,
    })
}

// Cargo reports member-relative paths on stderr, even for a virtual
// workspace. Require one test executable built from our actual new file.
fn compiled_test(stdout: &str, expected: &Path) -> bool {
    let Ok(expected) = expected.canonicalize() else {
        return false;
    };
    let mut found = false;
    for line in stdout.lines() {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) else {
            return false;
        };
        if msg["reason"] == "build-finished" {
            return found && msg["success"] == true;
        }
        if msg["reason"] == "compiler-artifact"
            && msg["profile"]["test"] == true
            && msg["executable"].is_string()
        {
            if found
                || msg["target"]["src_path"].as_str().map(Path::new) != Some(expected.as_path())
            {
                return false;
            }
            found = true;
        }
    }
    false
}

fn classify(name: &str, code: Option<i32>, stdout: &str, stderr: &str) -> Outcome {
    let rows: Vec<_> = stdout.lines().filter(|s| s.starts_with("test ")).collect();
    let cases: Vec<_> = rows
        .iter()
        .filter(|s| !s.starts_with("test result:"))
        .collect();
    let failures = rows
        .iter()
        .filter(|s| s.starts_with("test result: FAILED."))
        .count();
    let mut errors = stderr.lines().filter(|s| s.starts_with("error:"));
    if cases.len() == 1 {
        if code == Some(0)
            && errors.clone().next().is_none()
            && failures == 0
            && *cases[0] == format!("test {name} ... ok")
            && rows
                .iter()
                .any(|s| s.starts_with("test result: ok. 1 passed; 0 failed;"))
        {
            return Outcome::NotReproduced;
        }
        if code == Some(101)
            && failures == 1
            && *cases[0] == format!("test {name} ... FAILED")
            && rows
                .iter()
                .any(|s| s.starts_with("test result: FAILED. 0 passed; 1 failed;"))
            && errors
                .next()
                .is_some_and(|s| s.starts_with("error: test failed,"))
            && errors.eq(["error: 1 target failed:"])
        {
            return Outcome::Reproduced;
        }
    }
    Outcome::Inconclusive
}

type Capture = (Option<i32>, String, String);
fn run(cmd: &mut Command, timeout: Duration) -> Result<Capture, &'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    const LIMIT: u64 = 1024 * 1024;
    let root = cmd.get_current_dir().ok_or("missing checkout")?.to_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "launch failed")?;
    let start = Instant::now();
    let mut tracker = ProcessTracker::owning_every_descendant(child.id());
    tracker.adopt_root();
    let stdout = dispatch::drain(child.stdout.take().map(|r| r.take(LIMIT + 1)));
    let stderr = dispatch::drain(child.stderr.take().map(|r| r.take(LIMIT + 1)));
    let status = loop {
        if start.elapsed() >= timeout {
            break Err("timeout");
        }
        match dispatch::exited_unreaped(&mut child) {
            Ok(true) => break Ok(()),
            Err(_) => break Err("wait failed"),
            Ok(false) => {}
        }
        if tracker.observe().is_err() {
            break Err("process tracking failed");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // Keep the leader unreaped until signalling its group is safe.
    let cleanup = tracker.cleanup(false);
    dispatch::kill_process_group(&mut child);
    let code = child.wait().map_err(|_| "reap failed")?.code();
    cleanup
        .and_then(|_| tracker.verify_gone())
        .and_then(|_| tracker.verify_group_drained())
        .map_err(|_| "cleanup failed")?;
    let quiet = tracker
        .verify_worktree_quiet(&root, process_tree::QUIET_GRACE, &process_tree::user_pids)
        .and_then(|q| tracker.hold_unsignalable(&root, q))
        .map_err(|_| "cleanup unconfirmed")?;
    if !matches!(quiet, process_tree::Quiet::Yes) {
        return Err("cleanup unconfirmed");
    }
    status?;
    let read = |pipe| {
        let bytes = dispatch::drained(pipe).map_err(|_| "read failed")?;
        if bytes.len() > LIMIT as usize {
            return Err("output limit");
        }
        String::from_utf8(bytes).map_err(|_| "invalid output")
    };
    Ok((code, read(stdout)?, read(stderr)?))
}
