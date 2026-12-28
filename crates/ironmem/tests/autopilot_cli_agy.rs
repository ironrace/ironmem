//! Public CLI coverage with isolated, offline Antigravity fixtures.
#![cfg(unix)]

mod autopilot_support;

use std::fs;

use crate::autopilot_support::{approve, executable, ironmem, isolated_path, make_repo, REPO};

#[test]
fn agy_requires_explicit_gemini_and_rejects_unsupported_caps() {
    for command in [
        vec!["run", REPO, "9", "--title", "t"],
        vec!["lead", "--repo", "owner/repo=/tmp/repo"],
    ] {
        for (extra, reason) in [
            (vec![], "--model is required"),
            (vec!["--model", "claude-opus-5-5-low"], "gemini-"),
            (vec!["--model", "gemini-4-neon-high --x"], "gemini-"),
            (vec!["--max-turns", "4"], "does not support --max-turns"),
            (
                vec!["--max-budget-usd", "1"],
                "does not support --max-budget-usd",
            ),
        ] {
            let output = ironmem()
                .arg("autopilot")
                .args(&command)
                .args(["--implementer", "agy"])
                .args(extra)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success() && text.contains(reason), "{text}");
        }
    }
}

const STUB: &str = r#"#!/bin/bash
printf '%s\n' "$PWD|$*" >> "$CALLS"
cat > "$PROMPTS.$(wc -l < "$CALLS" | tr -d ' ')"
sid=11111111-2222-3333-4444-555555555555
if [ "$MODE" = switched ] && [[ "$*" == *--conversation* ]]; then
  sid=11111111-2222-3333-4444-666666666666
fi
model=gemini-4-neon-low
[ "$MODE" = wrongmodel ] && model=gemini-4-carbon-low
printf '{"event":"init","conversation_id":"%s","init":{"model":"%s"}}\n' "$sid" "$model"
verdict=met
if [[ "$MODE" = resume || "$MODE" = switched ]] && [[ "$*" != *--conversation* ]]; then
  verdict=not_met
else
  echo 42 > answer.txt
fi
[ "$MODE" = wrongsession ] && sid=11111111-2222-3333-4444-666666666666
extra=''
[ "$MODE" = partial ] && extra=',"finished_reason":"print_timeout"'
printf '{"event":"result","result":{"conversation_id":"%s","status":"SUCCESS","num_turns":1,"structured_output":{"verdict":"%s","reason":"ok"}%s}}\n' "$sid" "$verdict" "$extra"
# A real invocation outlives the supervisor’s first bounded ps sample.
/bin/sleep 2.1
"#;

#[test]
fn lead_dispatches_a_ready_issue_with_agy() {
    run_fixture(9906, "lead");
}

#[test]
fn agy_rejects_a_resume_that_silently_switches_conversations() {
    run_fixture(9905, "switched");
}

#[test]
fn agy_resumes_only_the_verified_conversation_and_books_every_launch() {
    for (number, mode) in ["resume", "wrongmodel", "wrongsession", "partial"]
        .into_iter()
        .enumerate()
    {
        run_fixture(9901 + number, mode);
    }
}

fn run_fixture(number: usize, mode: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    let worktrees = root.join("worktrees");
    let db = root.join("db");
    let calls = root.join("calls");
    let prompts = root.join("prompts");
    let stubs = root.join("stubs");
    fs::create_dir(&stubs).unwrap();
    executable(&stubs.join("agy"), STUB);
    make_repo(&checkout);
    approve(&db);
    let issue = number.to_string();
    let success = matches!(mode, "resume" | "lead");
    let retries = matches!(mode, "resume" | "switched");
    let launches = if retries { 2 } else { 1 };
    let mut command = ironmem();
    command.arg("autopilot");
    if mode == "lead" {
        executable(
            &stubs.join("gh"),
            r#"#!/bin/sh
case "$*" in
  *"--label agent:ready"*) printf '[{"number":%s,"title":"private-title","body":"body","labels":[{"name":"agent:ready"}],"updatedAt":"2026-10-23T00:00:00Z"}]\n' "$ISSUE" ;;
  *) echo '[]' ;;
esac
"#,
        );
        command
            .args(["lead", "--repo", &format!("{REPO}={}", checkout.display())])
            .env("ISSUE", &issue);
    } else {
        command
            .args(["run", REPO, &issue, "--title", "private-title", "--path"])
            .arg(&checkout);
    }
    let output = command
        .args([
            "--implementer",
            "agy",
            "--model",
            "gemini-4-neon-low",
            "--attempt-cap",
            "2",
            "--max-unpriced-dispatches-per-day",
            &launches.to_string(),
            "--json",
            "--db",
        ])
        .arg(db)
        .arg("--worktree-root")
        .arg(&worktrees)
        .env("PATH", isolated_path(&stubs))
        .env("CALLS", &calls)
        .env("PROMPTS", &prompts)
        .env("MODE", mode)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let report = if mode == "lead" {
        assert_eq!(report["runs"].as_array().unwrap().len(), 1, "{report}");
        assert_eq!(report["dry_run"], false);
        &report["runs"][0]
    } else {
        &report
    };
    assert_eq!(report["unpriced_dispatches"], launches, "{report}");
    assert_eq!(report["terminal"]["terminal"] == "met", success, "{report}");
    let calls = fs::read_to_string(calls).unwrap();
    let lines: Vec<_> = calls.lines().collect();
    assert_eq!(lines.len(), launches, "{calls}");
    assert!(!lines[0].contains("--conversation"));
    for line in lines {
        assert!(
            line.starts_with(&format!("{}/owner-repo-{issue}|", worktrees.display())),
            "{line}"
        );
        assert!(!line.contains("private-title"), "{line}");
        for flag in [
            "--no-server",
            "--disable-slash-commands",
            "--model gemini-4-neon-low",
            "--input-format stream-json",
            "--output-format stream-json",
            "--json-schema ",
        ] {
            assert!(line.contains(flag), "{line}");
        }
    }
    for launch in 1..=launches {
        let prompt = fs::read_to_string(prompts.with_extension(launch.to_string())).unwrap();
        assert_eq!(prompt.lines().count(), 1, "launch {launch}: {prompt}");
        let line = prompt.lines().next().unwrap();
        let user: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(user["event"], "user");
        assert!(user["message"]["content"]
            .as_str()
            .unwrap()
            .contains("private-title"));
    }
    if retries {
        assert_eq!(report["dispatches"][0]["verdict"], "not_met", "{report}");
        assert!(calls
            .lines()
            .nth(1)
            .unwrap()
            .contains("--conversation 11111111-2222-3333-4444-555555555555"));
    }
    if mode == "switched" {
        assert!(
            report["dispatches"][1]["reason"]
                .as_str()
                .unwrap()
                .contains("native session ID did not match"),
            "{report}"
        );
    }
    if !success {
        assert_eq!(
            report["dispatches"][launches - 1]["classification"],
            "infrastructure_failure",
            "{report}"
        );
    }
}
