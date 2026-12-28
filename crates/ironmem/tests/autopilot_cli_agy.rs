//! Public CLI coverage with isolated, offline Antigravity fixtures.
#![cfg(unix)]

mod autopilot_support;

use std::fs;

use autopilot_support::{approve, executable, ironmem, isolated_path, make_repo, REPO};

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
cat >> "$PROMPTS"
sid=11111111-2222-3333-4444-555555555555
model=gemini-4-neon-low
[ "$MODE" = wrongmodel ] && model=gemini-4-carbon-low
printf '{"event":"init","conversation_id":"%s","init":{"model":"%s"}}\n' "$sid" "$model"
verdict=met
if [ "$MODE" = resume ] && [[ "$*" != *--conversation* ]]; then
  verdict=not_met
else
  echo 42 > answer.txt
fi
[ "$MODE" = wrongsession ] && sid=11111111-2222-3333-4444-666666666666
extra=''
[ "$MODE" = partial ] && extra=',"finished_reason":"print_timeout"'
printf '{"event":"result","result":{"conversation_id":"%s","status":"SUCCESS","num_turns":1,"structured_output":{"verdict":"%s","reason":"ok"}%s}}\n' "$sid" "$verdict" "$extra"
/bin/sleep 0.5
"#;

#[test]
fn agy_resumes_only_the_verified_conversation_and_books_every_launch() {
    for (number, mode) in ["resume", "wrongmodel", "wrongsession", "partial"]
        .into_iter()
        .enumerate()
    {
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
        let issue = (9901 + number).to_string();
        let success = mode == "resume";
        let launches = if success { 2 } else { 1 };
        let output = ironmem()
            .args([
                "autopilot",
                "run",
                REPO,
                &issue,
                "--title",
                "private-title",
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
            .arg("--path")
            .arg(checkout)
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
        for line in fs::read_to_string(prompts).unwrap().lines() {
            let user: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(user["event"], "user");
            assert!(user["message"]["content"]
                .as_str()
                .unwrap()
                .contains("private-title"));
        }
        if success {
            assert_eq!(report["dispatches"][0]["verdict"], "not_met");
            assert!(calls
                .lines()
                .nth(1)
                .unwrap()
                .contains("--conversation 11111111-2222-3333-4444-555555555555"));
        } else {
            assert_eq!(
                report["dispatches"][0]["classification"], "infrastructure_failure",
                "{report}"
            );
        }
    }
}
