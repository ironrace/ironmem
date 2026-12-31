#![cfg(unix)]

mod autopilot_support;

use std::fs;
use std::path::PathBuf;

use crate::autopilot_support::*;
use ironmem::autopilot::{
    assessment,
    lineage::{self, AttemptOutcome, IssueStatus},
    remediate, review,
    tier::Tier,
    worktree, IssueRef,
};
use ironmem::db::schema::Database;
use serde_json::{json, Value};

struct Fixture {
    _root: tempfile::TempDir,
    repo: PathBuf,
    db: PathBuf,
    bin: PathBuf,
    trees: PathBuf,
    base: String,
}

impl Fixture {
    fn new(file: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let db = root.path().join("db");
        let bin = root.path().join("bin");
        let trees = root.path().join("trees");
        make_repo(&repo);
        approve(&db);
        fs::create_dir(&bin).unwrap();
        fs::create_dir(&trees).unwrap();
        let base = worktree::resolve_commit(&repo, "HEAD").unwrap();
        worktree::ensure_worktree(&repo, &trees, &IssueRef::new(REPO, 17), "HEAD").unwrap();
        let f = Self {
            _root: root,
            repo,
            db,
            bin,
            trees,
            base,
        };
        executable(
            &f.bin.join("gh"),
            r#"#!/bin/sh
echo "$*" >> "$FIX/gh.log"
case "$1 $2" in
  "api "*/protection) echo '{}';;
  "api graphql") cat "$FIX/snapshot";;
  "issue edit") case "$*" in *"--add-label agent:blocked"*) touch "$FIX/blocked";; *"--remove-label agent:blocked"*)
    if [ -e "$FIX/fail-clear" ]; then rm "$FIX/fail-clear"; echo 'label clear failed' >&2; exit 1; fi
    rm -f "$FIX/blocked";; esac;;
  "issue list") case "$*" in *"--state closed"*) echo '[]'; exit 0 ;; esac; if [ -e "$FIX/blocked" ] || [ -e "$FIX/closed" ]; then echo '[]'; exit 0; fi; echo '[{"number":17,"title":"edit","body":"text","labels":[{"name":"agent:ready"},{"name":"risk:documentation"}],"updatedAt":"2026-09-03T00:00:00Z"}]';;
  "pr list") case "$*" in *"--state all"*) echo "[$(cat "$FIX/view")]" ;; *) cat "$FIX/pr";; esac;;
  "pr view") cat "$FIX/view";;
  "repo view") echo '{"defaultBranchRef":{"name":"main"}}';;
  "issue view") if [ -e "$FIX/blocked" ]; then echo '{"state":"OPEN","labels":[{"name":"agent:blocked"}]}';exit 0;fi;state=OPEN;[ ! -e "$FIX/closed_late" ]||state=CLOSED;echo '{"state":"'$state'","labels":[{"name":"agent:ready"}]}';;
  *) echo '[[]]';;
esac
"#,
        );
        for name in ["muse", "codex", "claude"] {
            f.reviewer(name, "documentation", "pass");
        }
        f.push(file, "main");
        f
    }

    fn push(&self, file: &str, base: &str) {
        let issue = IssueRef::new(REPO, 17);
        let path = worktree::worktree_path(&self.trees, &issue);
        fs::write(path.join(file), "updated text\n").unwrap();
        git(&path, &["add", file]);
        git(&path, &["commit", "-qm", "update"]);
        self.publish(base);
    }

    fn publish(&self, base: &str) {
        let issue = IssueRef::new(REPO, 17);
        let path = worktree::worktree_path(&self.trees, &issue);
        let head = worktree::resolve_commit(&path, "HEAD").unwrap();
        let pr = json!({"number":42,"state":"OPEN","isDraft":false,"isCrossRepository":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","baseRefName":base,"headRefName":worktree::branch_name(&issue),"headRefOid":head,"reviewDecision":"APPROVED","url":"u","baseRef":{"target":{"oid":self.base}}});
        fs::write(self.bin.join("snapshot"), json!({"data":{"repository":{"pullRequest":pr,"issue":{"title":"edit","body":"text"}}}}).to_string()).unwrap();
        fs::write(self.bin.join("pr"), json!([pr]).to_string()).unwrap();
        fs::write(self.bin.join("view"), pr.to_string()).unwrap();
        lineage::upsert_issue_status(
            &self.database(),
            &IssueStatus {
                issue,
                best_verdict: Some(AttemptOutcome::Success),
                best_commit_sha: Some(head),
                cumulative_attempt_n: 1,
            },
        )
        .unwrap();
    }

    fn database(&self) -> Database {
        Database::open(&self.db).unwrap()
    }

    fn reviewer(&self, name: &str, risk: &str, verdict: &str) {
        let reply = json!({"verdict":verdict,"risk_class":risk,"reason":format!("{name} independent"),"findings":[]}).to_string();
        let body = match name {
           "claude" => format!("cat > \"$dir/claude.prompt\"\necho '{}'\nprintf '%s\\n' '{}'",json!({"type":"assistant","message":{"model":"claude-opus-5"}}),json!({"type":"result","subtype":"success","is_error":false,"result":reply,"total_cost_usd":0.05})),
           "muse" => format!("printf '%s\\n' '{}'",json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply}})),
           _=>format!("while [ $# -gt 0 ] && [ \"$1\" != --output-last-message ]; do shift; done\nprintf '%s' '{reply}' > \"$2\"\necho '{{\"type\":\"turn.completed\"}}'")
        };
        executable(
            &self.bin.join(name),
            &format!("#!/bin/sh\ndir=$(dirname \"$0\")\necho {name} >> \"$dir/log\"\n{body}\n"),
        );
    }

    fn command(&self, advance: bool, args: &[&str]) -> std::process::Command {
        let mut cmd = ironmem();
        cmd.arg("autopilot");
        if advance {
            cmd.args([
                "advance",
                "--repo",
                &format!("{REPO}={}", self.repo.display()),
                "--worktree-root",
            ])
            .arg(&self.trees);
        } else {
            cmd.args([
                "review",
                REPO,
                "17",
                "--pr",
                "42",
                "--class",
                "documentation",
                "--path",
            ])
            .arg(&self.repo);
        }
        cmd.arg("--db")
            .arg(&self.db)
            .args(args)
            .env("PATH", isolated_path(&self.bin))
            .env("FIX", &self.bin)
            .env("ANTHROPIC_API_KEY", "dummy")
            .env("MUSE_API_KEY", "dummy")
            .env("CODEX_API_KEY", "dummy");
        cmd
    }

    fn run(&self, advance: bool, args: &[&str]) -> Value {
        self.full(advance, args)["review"].clone()
    }

    fn full(&self, advance: bool, args: &[&str]) -> Value {
        let o = self.command(advance, args).arg("--json").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        if advance {
            assert_eq!(v["problems"], json!([]), "{v}");
            v["advanced"][0].clone()
        } else {
            json!({"review":v})
        }
    }

    fn latest(&self) -> assessment::Assessment {
        assessment::latest(&self.database(), REPO, 17, 42)
            .unwrap()
            .expect("coordinator must persist the assessment")
    }
    fn log(&self) -> String {
        fs::read_to_string(self.bin.join("log")).unwrap_or_default()
    }
}

#[test]
fn both_paths_select_full_diff_and_recover_without_rebilling() {
    for advance in [false, true] {
        let f = Fixture::new("README.md");
        let r = f.run(advance, &[]);
        assert_eq!(f.latest().state, assessment::State::Complete);
        assert_eq!(r["outcome"]["verdict"], "pass");
        assert_eq!(f.log(), "muse\n");
        f.run(!advance, &[]);
        assert_eq!(f.log(), "muse\n");
        assert_eq!(
            review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17))
                .unwrap()
                .len(),
            1
        );
        f.push("billing.rs", "main");
        f.run(advance, &[]);
        assert_eq!(f.latest().state, assessment::State::Held);
        assert_eq!(f.log(), "muse\nclaude\nmuse\n");
        f.run(!advance, &[]);
        assert_eq!(f.log(), "muse\nclaude\nmuse\n");
        f.push("more.md", "main");
        f.run(advance, &[]);
        assert_eq!(f.latest().round, 3);
        f.publish("release");
        f.run(advance, &[]);
        assert_eq!(f.latest().round, 4);
        assert_eq!(f.log(), "muse\nclaude\nmuse\nclaude\nmuse\nclaude\nmuse\n");
    }
}

#[test]
fn escalation_retries_only_missing_opus_and_preserves_codex() {
    let f = Fixture::new("README.md");
    f.reviewer("codex", "logic", "pass");
    fs::remove_file(f.bin.join("claude")).unwrap();
    f.run(false, &["--reviewer", "codex"]);
    let a = f.latest();
    assert_eq!(a.state, assessment::State::Incomplete);
    assert!(a.missing_or_skipped.join(" ").contains("Opus"));
    assert_eq!(a.reviews.len(), 1);
    f.reviewer("claude", "logic", "pass");
    f.run(true, &["--reviewer", "codex"]);
    assert_eq!(f.latest().reviews.len(), 2);
    assert_eq!(f.log(), "codex\nclaude\n");
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("+updated text") && !prompt.contains("codex independent"));
    assert!(
        prompt.contains("must not change the verdict")
            && prompt.contains("other sites")
            && prompt.contains("unless it remains unresolved")
    );
}

#[test]
fn budget_dry_run_and_missing_opus_never_fall_back() {
    let f = Fixture::new("billing.rs");
    f.run(true, &["--dry-run"]);
    assert!(assessment::latest(&f.database(), REPO, 17, 42)
        .unwrap()
        .is_none());
    f.run(
        false,
        &["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"],
    );
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    fs::remove_file(f.bin.join("claude")).unwrap();
    for _ in 0..4 {
        f.run(false, &[]);
    }
    assert_eq!(f.latest().state, assessment::State::Held);
    assert!(f.latest().missing_or_skipped.join(" ").contains("Opus"));
    assert!(f.log().is_empty());
}

#[test]
fn deep_disagreement_holds_and_claude_gets_two_sessions() {
    let f = Fixture::new("billing.rs");
    f.reviewer("muse", "documentation", "needs_changes");
    f.run(true, &[]);
    assert_eq!(f.latest().state, assessment::State::Held);
    assert_eq!(f.latest().reviews.len(), 2);
    assert_eq!(f.log(), "claude\nmuse\n");
    let f = Fixture::new("README.md");
    f.run(
        false,
        &["--reviewer", "claude", "--sensitive-path", "README.md"],
    );
    assert_eq!(f.latest().state, assessment::State::Held);
    assert_eq!(f.log(), "claude\nclaude\n");
}

#[test]
fn reviewer_timeout_is_not_a_pass() {
    let f = Fixture::new("README.md");
    executable(&f.bin.join("claude"), "#!/bin/sh\nsleep 5\n");
    let v = f.run(
        false,
        &["--reviewer", "claude", "--review-timeout-secs", "1"],
    );
    assert_eq!(v["outcome"]["timed_out"], true);
    for _ in 1..3 {
        assert_eq!(f.latest().state, assessment::State::Incomplete);
        let retry = f.run(
            false,
            &["--reviewer", "claude", "--review-timeout-secs", "1"],
        );
        assert_eq!(retry["outcome"]["timed_out"], true);
    }
    let cached = f.run(
        false,
        &["--reviewer", "claude", "--review-timeout-secs", "1"],
    );
    assert_eq!(cached["outcome"]["timed_out"], true);
    assert_eq!(cached["dispatched"], false);
    assert_eq!(cached["evidence"]["failures"][0]["timed_out"], true);
    assert_eq!(v["dispatched"], true);
    let stored = serde_json::to_value(f.latest()).unwrap();
    assert_eq!(stored["failures"][0]["launched"], true);
    assert_eq!(stored["failures"][0]["timed_out"], true);
    assert_eq!(f.latest().state, assessment::State::Held);
}

#[test]
fn thorough_verification_uses_operator_toolchain_and_timeout() {
    use ironmem::autopilot::gate_config;
    for timed_out in [false, true] {
        let f = Fixture::new("runtime.rs");
        gate_config::propose_gate_config(&f.database(), REPO, vec!["cargo test".into()], vec![])
            .unwrap();
        gate_config::approve_gate_config(&f.database(), REPO).unwrap();
        executable(
            &f.bin.join("cargo"),
            if timed_out {
                "#!/bin/sh\nsleep 5\n"
            } else {
                r#"#!/bin/sh
[ "$*" = "test --no-fail-fast checks::smoke -- --exact" ] || exit 3
echo 'test checks::smoke ... ok'
echo 'test result: ok. 1 passed; 0 failed;'
"#
            },
        );
        let r = f.run(
            false,
            &[
                "--focused-check",
                "checks::smoke",
                "--toolchain-bin",
                f.bin.to_str().unwrap(),
                "--verification-timeout-secs",
                // Only the case that must time out gets a short deadline.
                if timed_out { "1" } else { "60" },
            ],
        );
        assert_eq!(f.log(), "claude\n");
        assert_eq!(f.latest().checks.len(), 1);
        // Its empty output would hold too, so the reason has to say which.
        let reason = r["evidence"]["checks"][0]["reason"].as_str().unwrap_or("");
        assert_eq!(reason == "timeout", timed_out, "{r}");
        assert_eq!(
            f.latest().state,
            if timed_out {
                assessment::State::Held
            } else {
                assessment::State::Complete
            },
            "{r}"
        );
    }
}

#[test]
fn passing_finding_requires_exact_generated_test_replay_before_clearance() {
    use ironmem::autopilot::gate_config;
    let f = Fixture::new("README.md");
    gate_config::propose_gate_config(&f.database(), REPO, vec!["cargo test".into()], vec![])
        .unwrap();
    gate_config::approve_gate_config(&f.database(), REPO).unwrap();
    let reply = json!({"verdict":"pass","risk_class":"documentation","reason":"check discrepancy","findings":[{"location":"README.md","category":"correctness","expected":"one","observed":"zero","reproduction_steps":["run regression"],"proposed_checks":["regression"]}]});
    executable(
        &f.bin.join("muse"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' '{}'\n",
            json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}})
        ),
    );
    let check = json!({"name":"regression","file":{"path":"tests/repro.rs","source":"#[test] fn regression() {}"}});
    executable(
        &f.bin.join("cargo"),
        r#"#!/bin/sh
[ "$*" = "test --test repro --message-format=json --no-fail-fast regression -- --exact" ] || exit 4
[ "$(cat tests/repro.rs)" = '#[test] fn regression() {}' ] || exit 7
printf '{"reason":"compiler-artifact","profile":{"test":true},"executable":"runner","target":{"src_path":"%s/tests/repro.rs"}}\n' "$(pwd -P)"
echo '{"reason":"build-finished","success":true}'
if [ -e fixed.md ]; then
 echo 'test regression ... ok'
 echo 'test result: ok. 1 passed; 0 failed;'
else
 echo 'test regression ... FAILED'
 echo 'test result: FAILED. 0 passed; 1 failed;'
 echo 'error: test failed, to rerun pass --test repro' >&2
 echo 'error: 1 target failed:' >&2
 exit 101
fi
"#,
    );
    let toolchain = f.bin.to_str().unwrap();
    let r = f.run(
        false,
        &[
            "--focused-check",
            &check.to_string(),
            "--toolchain-bin",
            toolchain,
            "--gate-green",
        ],
    );
    assert_eq!(r["outcome"]["verdict"], "needs_changes", "{r:?}");
    let prior = f.latest();
    let before = assessment::check_results(&f.database(), &prior.key, prior.round).unwrap();
    assert_eq!(before.len(), 1);
    assert!(before[0].verification.artifact.is_some());
    f.push("fixed.md", "main");
    f.reviewer("muse", "documentation", "pass");
    // A changed approved gate cannot substitute a different argv on replay.
    gate_config::propose_gate_config(
        &f.database(),
        REPO,
        vec!["cargo test --workspace".into()],
        vec![],
    )
    .unwrap();
    gate_config::approve_gate_config(&f.database(), REPO).unwrap();
    // `regate` has run it.
    name_gate(&f, "cargo test --workspace");
    f.run(true, &["--toolchain-bin", toolchain]);
    let held = f.latest();
    let skipped = assessment::check_results(&f.database(), &held.key, held.round).unwrap();
    assert_eq!(held.state, assessment::State::Held);
    assert_eq!(
        skipped[0].verification.outcome,
        ironmem::autopilot::focused::Outcome::Skipped
    );
    assert_eq!(skipped[0].verification.reason, "replay command changed");
    gate_config::propose_gate_config(&f.database(), REPO, vec!["cargo test".into()], vec![])
        .unwrap();
    gate_config::approve_gate_config(&f.database(), REPO).unwrap();
    f.push("recheck.md", "main");
    let fixed = f.run(true, &["--toolchain-bin", toolchain]);
    assert_eq!(fixed["outcome"]["verdict"], "pass", "{fixed:?}");
    assert_eq!(fixed["round"]["kind"], "later");
    let a = f.latest();
    let after = assessment::check_results(&f.database(), &a.key, a.round).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(
        before[0].verification.artifact,
        after[0].verification.artifact
    );
    assert!(!worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17))
        .join("tests/repro.rs")
        .exists());
}

#[test]
fn thorough_review_sees_unchanged_callers_and_tests_from_the_reviewed_head() {
    let f = Fixture::new("README.md");
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    fs::write(
        path.join("lib.rs"),
        "pub fn calculate_total() -> u32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        path.join("caller.rs"),
        "pub fn display() -> u32 { calculate_total() }\n",
    )
    .unwrap();
    fs::write(
        path.join("tests.rs"),
        "#[test] fn check_sum(){ assert_eq!(calculate_total(), 1); }\n",
    )
    .unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "-qm", "seed callers"]);
    let mut f = f;
    f.base = worktree::resolve_commit(&path, "HEAD").unwrap();
    fs::write(
        path.join("lib.rs"),
        "pub fn calculate_total() -> u32 { 2 }\n",
    )
    .unwrap();
    git(&path, &["commit", "-qam", "change"]);
    f.publish("main");
    fs::write(path.join("caller.rs"), "dirty worktree content").unwrap();
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(
        prompt.contains("fn display()") && prompt.contains("fn check_sum()"),
        "missing caller or test"
    );
    assert!(!prompt.contains("dirty worktree content"));
}

#[test]
fn gate_is_opt_in_and_a_raised_floor_invalidates_same_head() {
    let f = Fixture::new("README.md");
    let r = f.run(false, &[]);
    assert_eq!(r["decision"]["reason"], "gate_not_green");
    let r = f.run(false, &["--gate-green"]);
    assert_eq!(r["decision"]["decision"], "eligible_for_merge");
    assert_eq!(f.log(), "muse\n");
    let r = f.run(true, &["--minimum-tier", "thorough"]);
    assert!(r["outcome"]["verdict"].is_null());
    assert_eq!(f.latest().tier, ironmem::autopilot::tier::Tier::Thorough);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.log(), "muse\nclaude\n");
}

#[test]
fn policy_rejects_unverified_opus_and_zero_timeouts_even_during_dry_run() {
    for pair in [
        ["--opus-model", "sonnet"],
        ["--verification-timeout-secs", "0"],
        ["--review-timeout-secs", "0"],
        ["--max-review-budget-usd", "NaN"],
    ] {
        let o = ironmem()
            .args([
                "autopilot",
                "advance",
                "--repo",
                "owner/repo=.",
                "--dry-run",
            ])
            .args(pair)
            .output()
            .unwrap();
        assert!(!o.status.success());
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            stderr.contains("unverified Opus") || stderr.contains("finite and positive"),
            "{stderr}"
        );
    }
}

#[test]
fn preflight_failure_names_opus_without_claiming_billed_work() {
    let f = Fixture::new("billing.rs");
    fs::remove_file(f.bin.join("claude")).unwrap();
    let o = f.command(true, &[]).output().unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success()
            && stdout.contains("Opus unavailable")
            && stdout.contains("not launched"),
        "{stdout}"
    );
    let r = f.run(false, &[]);
    assert_eq!(r["dispatched"], false);
    let stored = serde_json::to_value(f.latest()).unwrap();
    assert_eq!(stored["failures"][0]["launched"], false);
    assert_eq!(stored["failures"][0]["timed_out"], false);
    assert!(f.log().is_empty());
}

#[test]
fn interrupted_deep_recovery_releases_only_the_unused_slot() {
    use ironmem::autopilot::budget;
    use std::time::{Duration, Instant};
    let f = Fixture::new("billing.rs");
    executable(
        &f.bin.join("claude"),
        r#"#!/bin/sh
echo claude >> "$(dirname "$0")/log"
exec sleep 4
"#,
    );
    let mut controller = f.command(false, &[]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while f.log().is_empty() {
        assert!(Instant::now() < deadline && controller.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    controller.kill().unwrap();
    controller.wait().unwrap();
    let stored = serde_json::to_value(f.latest()).unwrap();
    let date = stored["active_batch"]["date"]
        .as_str()
        .expect("interrupted review must retain the original UTC date");
    assert!(stored["active_batch"]["id"].is_string());
    let ledger = || {
        budget::get_daily_spend(&f.database(), date)
            .unwrap()
            .unwrap()
    };
    assert_eq!(ledger().unpriced_review_count, 1);
    assert_eq!(ledger().total_cost_usd, 2.0);
    let recovered = f.run(true, &[]);
    assert_eq!(recovered["dispatched"], false);
    assert_eq!(f.latest().state, assessment::State::Held);
    assert_eq!(ledger().unpriced_review_count, 0);
    assert_eq!(ledger().total_cost_usd, 2.0);
    assert_eq!(f.log(), "claude\n");
}

#[test]
fn later_round_quotes_the_five_newest_reasons_and_followups_per_kind() {
    use ironmem::autopilot::remediate::MAX_FINDINGS_CHARS;
    let f = Fixture::new("README.md");
    for i in 0..6 {
        let outcome = review::ReviewOutcome {
            process_success: true,
            verdict: Some(review::ReviewVerdict::NeedsChanges),
            risk_class: Some(review::RiskClass::Documentation),
            reason: Some(format!(
                "finding-{i} {}",
                "x".repeat(MAX_FINDINGS_CHARS + 20)
            )),
            follow_up: Some(format!(
                "follow-{i} {}",
                "y".repeat(MAX_FINDINGS_CHARS + 20)
            )),
            ..review::ReviewOutcome::did_not_run()
        };
        review::record_review(
            &f.database(),
            &review::ReviewRecord {
                issue: IssueRef::new(REPO, 17),
                pr_number: 42,
                dispatch_class: "documentation".into(),
                head_sha: Some(f.base.clone()),
                base_branch: Some("main".into()),
                decision: review::decide_merge(false, "documentation", outcome.judgment()),
                outcome,
                round: None,
            },
        )
        .unwrap();
    }
    let r = f.run(false, &["--reviewer", "claude"]);
    assert_eq!(r["round"]["kind"], "later");
    let p = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(!p.contains("finding-0") && !p.contains("follow-0"));
    for i in 1..6 {
        assert!(p.contains(&format!("finding-{i}")) && p.contains(&format!("follow-{i}")));
    }
    assert!(
        !p.contains(&"x".repeat(MAX_FINDINGS_CHARS))
            && !p.contains(&"y".repeat(MAX_FINDINGS_CHARS))
    );
    assert_eq!(p.matches("[cut at 1200 characters").count(), 10);
}

#[test]
fn a_missing_selected_reviewer_recovers_without_rerunning_opus() {
    let f = Fixture::new("billing.rs");
    executable(&f.bin.join("muse"), "#!/bin/sh\nexit 1\n");
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Incomplete);
    assert_eq!(f.latest().reviews.len(), 1);
    f.reviewer("muse", "documentation", "pass");
    f.run(true, &[]);
    assert_eq!(f.latest().reviews.len(), 2);
    assert_eq!(f.log(), "claude\nmuse\n");
}

#[test]
fn dot_relative_sensitive_paths_still_escalate() {
    let f = Fixture::new("README.md");
    f.run(false, &["--sensitive-path", "./README.md"]);
    assert_eq!(f.latest().tier, ironmem::autopilot::tier::Tier::Deep);
}

#[test]
fn too_many_proposed_checks_stop_before_any_test_runs() {
    let f = Fixture::new("README.md");
    let names = (0..20).map(|i| format!("test_{i}")).collect::<Vec<_>>();
    let reply = json!({"verdict":"pass","risk_class":"documentation","reason":"test","findings":[{"location":"x","category":"correctness","expected":"one","observed":"zero","reproduction_steps":["run regression"],"proposed_checks":names}]});
    executable(
        &f.bin.join("muse"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' '{}'\n",
            json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}})
        ),
    );
    f.run(false, &[]);
    let a = f.latest();
    assert_eq!(a.state, assessment::State::Held);
    assert!(a.checks.is_empty() && a.missing_or_skipped.join(" ").contains("check limit"));
}

#[test]
fn missing_objects_explain_how_to_fetch_exact_shas_without_dispatch() {
    let f = Fixture::new("README.md");
    let file = f.bin.join("snapshot");
    let mut pr: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let pr_meta = &mut pr["data"]["repository"]["pullRequest"];
    let head = pr_meta["headRefOid"].as_str().unwrap().to_owned();
    let missing = "a".repeat(40);
    pr_meta["baseRef"]["target"]["oid"] = json!(missing);
    fs::write(file, pr.to_string()).unwrap();
    let out = f.command(false, &[]).output().unwrap();
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && message.contains("git fetch --no-tags REMOTE")
            && message.contains(&missing)
            && message.contains(&head),
        "{message}"
    );
    let out = f.command(true, &["--merge", "--json"]).output().unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let problems = result["problems"].to_string();
    assert!(
        problems.contains("git fetch --no-tags REMOTE")
            && problems.contains(&missing)
            && problems.contains(&head),
        "{problems}"
    );
    assert!(!f.bin.join("blocked").exists());
    assert!(f.log().is_empty());
}

#[test]
fn prose_does_not_select_unrelated_private_source_excerpts() {
    let mut f = Fixture::new("README.md");
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    fs::write(path.join("unrelated.txt"), "that IS_UNRELATED_TO_CHANGE").unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "-qm", "seed"]);
    f.base = worktree::resolve_commit(&path, "HEAD").unwrap();
    fs::write(path.join("README.md"), "A function that computes a total.").unwrap();
    git(&path, &["commit", "-qam", "update"]);
    f.publish("main");
    f.run(false, &["--reviewer", "claude"]);
    let p = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(!p.contains("IS_UNRELATED_TO_CHANGE"));
}

#[test]
fn long_single_line_objection_survives_for_isolated_later_reviewer() {
    let f = Fixture::new("README.md");
    let reason = format!(
        "Check the closing date. {}",
        "Missing rollover. ".repeat(260)
    );
    let reply = json!({"verdict":"needs_changes","risk_class":"documentation","reason":reason,"findings":[]});
    executable(
        &f.bin.join("muse"),
        &format!(
            "#!/bin/sh\necho '{}'\n",
            json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}})
        ),
    );
    let a = f.full(true, &["--remediate", "--merge"]);
    let issue = IssueRef::new(REPO, 17);
    let reviews = review::reviews_for_issue(&f.database(), &issue).unwrap();
    let stored = reviews.last().unwrap().reason.as_deref().unwrap();
    assert!(stored.starts_with("Check the closing date."));
    assert!((1201..=4000).contains(&stored.chars().count()));
    assert!(stored.contains("truncated"));
    let brief = ironmem::autopilot::remediate::get_remediation(&f.database(), &issue)
        .unwrap()
        .unwrap()
        .findings
        .unwrap();
    assert!(brief.chars().count() <= 1200);
    assert!(
        brief.contains("get_drawer")
            && brief.contains(a["merge"]["evidence"]["drawer_id"].as_str().unwrap())
    );
    assert!(!brief.contains("Full evidence"));
    f.push("fix.md", "main");
    f.run(false, &["--reviewer", "claude"]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(
        prompt.contains("Check the closing date.") && prompt.contains("[cut at 1200 characters")
    );
}

fn install_hosted_findings(f: &Fixture) -> String {
    let head = worktree::resolve_commit(
        &worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)),
        "HEAD",
    )
    .unwrap();
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let receipt = json!({"code_review":{"commit_sha":head,"status":"completed","has_any_findings":true,"has_unresolved_findings":true},"security_review":{}});
    let user = json!({"login":"chatgpt-codex-connector[bot]","type":"Bot"});
    let summary =
        json!([[{"user":user,"body":format!("<!-- codex-review-state:v1 {receipt} -->")}]]);
    let comment = |line: u64, body: &str| json!({"user":user,"commit_id":head,"path":"README.md","line":line,"body":body});
    let inline = json!([[
        comment(2, "Incorrect count"),
        comment(
            3,
            &format!("{}end of long objection", "Counted twice. ".repeat(100))
        ),
        comment(
            4,
            &format!(
                "Do not split this title\n\n{}",
                "Missing detail. ".repeat(320)
            )
        ),
        comment(5, "Another short objection")
    ]]);
    let stub = format!(
        r#"case "$*" in
    "api repos/owner/repo/pulls/42") echo gh >> "$FIX/log"; echo '{{"head":{{"sha":"{head}"}}}}'; exit 0;;
    *issues*comments*) printf '%s\n' '{summary}'; exit 0;;
    *pulls*comments*) printf '%s\n' '{inline}'; exit 0;;
esac
"#
    );
    executable(
        &f.bin.join("gh"),
        &gh.replace("case \"$1 $2\"", &format!("{stub}case \"$1 $2\"")),
    );
    head
}

#[test]
fn hosted_findings_survive_settlement_and_cache_without_authorizing_merge() {
    let f = Fixture::new("README.md");
    let head = install_hosted_findings(&f);
    for _ in 0..2 {
        let r = f.run(false, &["--reviewer", "codex-github", "--gate-green"]);
        assert_eq!(r["outcome"]["verdict"], "needs_changes", "{r}");
        assert_eq!(r["decision"]["decision"], "hold_for_human");
        assert!(
            r["outcome"]["reason"]
                .as_str()
                .unwrap()
                .contains("README.md:2: Incorrect count"),
            "{r}"
        );
    }
    let records = review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17)).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].verdict,
        Some(review::ReviewVerdict::NeedsChanges)
    );
    assert!(records[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("README.md:2: Incorrect count"));
    assert_eq!(f.log(), "gh\ngh\n");
    let a = f.full(
        true,
        &["--reviewer", "codex-github", "--merge", "--remediate"],
    );
    assert_eq!(a["merge"]["outcome"], "held");
    assert!(a["remediation"].is_object());
    assert_eq!(a["merge"]["evidence"]["hosted"]["head"], head);
    assert!(a["merge"]["evidence"]["hosted"]["reason"]
        .to_string()
        .contains("Incorrect count"));
    let id = a["merge"]["evidence"]["drawer_id"].as_str().unwrap();
    let brief =
        ironmem::autopilot::remediate::get_remediation(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap()
            .unwrap()
            .findings
            .unwrap();
    assert!(brief.contains("README.md:2: Incorrect count"));
    assert!(brief.contains("get_drawer") && brief.contains(id));
    assert!(!brief.contains("Counted twice."));
    assert!(!brief.contains("Do not split this title"));
    assert!(brief.contains("Another short objection"));
    assert!(brief.contains("PR #42") && brief.contains("review comments"));
    assert!(!brief.contains("Full evidence"));
    let reason = a["merge"]["evidence"]["hosted"]["reason"].as_str().unwrap();
    assert!(reason.chars().count() <= 4000);
    assert!(reason.contains("truncated") && reason.contains("review comments"));

    assert!(f
        .database()
        .get_drawer(id)
        .unwrap()
        .unwrap()
        .content
        .contains("end of long objection"));
}

impl Fixture {
    fn merge(&self, args: &[&str]) -> Value {
        let o = self.merge_output(args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn merge_output(&self, args: &[&str]) -> std::process::Output {
        ironmem()
            .args([
                "autopilot",
                "merge",
                REPO,
                "17",
                "--pr",
                "42",
                "--gate-green",
                "--json",
                "--path",
            ])
            .arg(&self.repo)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .env("PATH", isolated_path(&self.bin))
            .env("FIX", &self.bin)
            .output()
            .unwrap()
    }
    fn check(&self) -> [&str; 4] {
        use ironmem::autopilot::gate_config;
        gate_config::propose_gate_config(&self.database(), REPO, vec!["cargo test".into()], vec![])
            .unwrap();
        gate_config::approve_gate_config(&self.database(), REPO).unwrap();
        // The green commit passed this gate.
        name_gate(self, "cargo test");
        executable(
            &self.bin.join("cargo"),
            r#"#!/bin/sh
if [ -e bad.md ]; then
[ "$*" = "test --test repro --message-format=json --no-fail-fast checks::smoke -- --exact" ] || exit 3
[ -f tests/repro.rs ] || exit 4
printf '{"reason":"compiler-artifact","profile":{"test":true},"executable":"runner","target":{"src_path":"%s/tests/repro.rs"}}\n' "$(pwd -P)"
echo '{"reason":"build-finished","success":true}'
else
[ "$*" = "test --no-fail-fast checks::smoke -- --exact" ] || exit 3
fi
if [ -e bad.md ] && [ ! -e fix.md ]; then
echo 'test checks::smoke ... FAILED'
echo 'test result: FAILED. 0 passed; 1 failed;'
echo 'error: test failed, to rerun pass --lib' >&2
echo 'error: 1 target failed:' >&2
exit 101
fi
echo 'test checks::smoke ... ok'
echo 'test result: ok. 1 passed; 0 failed;'
"#,
        );
        [
            "--focused-check",
            "checks::smoke",
            "--toolchain-bin",
            self.bin.to_str().unwrap(),
        ]
    }
}

#[test]
fn enforce_standalone_reloads_requirements_and_head() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let p = f.bin.join("snapshot");
    let mut v: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    v["data"]["repository"]["issue"]["body"] = json!("billing");
    fs::write(p, v.to_string()).unwrap();
    assert_eq!(f.merge(&[])["hold"], "missing_evidence");
    f.push("more.md", "main");
    assert_eq!(f.merge(&[])["hold"], "review_is_stale");
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

#[test]
fn enforce_deep_waits_for_human_even_with_approval() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.extend(["--merge", "--remediate"]);
    let a = f.full(true, &args);
    assert_eq!(a["merge"]["hold"], "deep_human_required");
    assert!(a["remediation"].is_null());
    assert_eq!(
        a["merge"]["evidence"]["reviewers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // The operator requeues once. Autopilot should restore the hold.
    assert!(f.bin.join("blocked").is_file());
    fs::remove_file(f.bin.join("blocked")).unwrap();
    let b = f.full(true, &args);
    assert!(f.bin.join("blocked").is_file());
    assert_eq!(b["merge"]["commented"], false);
    let log = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    for key in [
        "agent:blocked",
        "Deep",
        "cargo test --no-fail-fast checks::smoke -- --exact",
        "claude-opus-5",
        "checks::smoke",
        "pass",
        "0.05",
    ] {
        assert!(log.contains(key), "{key}");
    }
    assert!(!log.contains("pr merge"));
    assert_eq!(f.log(), "claude\nmuse\n");
    let path = f.bin.join("view");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace("OPEN", "MERGED"),
    )
    .unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    assert_eq!(f.full(true, &args)["merge"]["outcome"], "already_merged");
    assert!(!f.bin.join("blocked").exists());
}

#[test]
fn enforce_deep_standalone_landing_retry_uses_watched_head() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    let retry = retry_standalone_landing(&f, &args);
    let tree = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    assert!(!retry["cleanup"].is_null(), "{retry}");
    assert_eq!(retry["merge"]["commented"], false);
    assert_eq!(retry["merge"]["record_appended"], true);
    let records =
        ironmem::autopilot::merge::merges_for_issue(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap();
    let saved = records.last().unwrap();
    assert_eq!(retry["merge"]["record_drawer_id"], saved.drawer_id);
    assert!(saved.gate_green);
    assert!(saved.evidence.is_some());
    assert_eq!(
        retry["merge"]["evidence"],
        serde_json::to_value(&saved.evidence).unwrap()
    );
    // Re-observing the same landing after the watch retired adds no information.
    for again in [standalone_landing(&f), f.merge(&[])] {
        assert_eq!(again["outcome"], "already_merged");
        assert_eq!(again["commented"], false);
        assert_eq!(again["record_appended"], false);
        assert_eq!(again["record_drawer_id"], saved.drawer_id);
        assert_eq!(again["evidence"], retry["merge"]["evidence"]);
    }
    assert!(!tree.exists());
}

#[test]
fn enforce_deep_unreadable_assessment_cannot_move_a_watch_to_another_head() {
    use ironmem::autopilot::merge::{record_merge, MergeHold, MergeOutcome, MergeRecord};

    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    f.push("replacement.md", "main");
    let issue = IssueRef::new(REPO, 17);
    let tree = worktree::worktree_path(&f.trees, &issue);
    record_merge(
        &f.database(),
        &MergeRecord {
            issue,
            pr_number: 42,
            gate_green: true,
            dry_run: false,
            outcome: MergeOutcome::Held(MergeHold::MissingEvidence),
            evidence: None,
            base_branch: Some("main".into()),
            head_sha: Some(worktree::resolve_commit(&tree, "HEAD").unwrap()),
        },
    )
    .unwrap();
    let retry = retry_standalone_landing(&f, &args);
    assert!(retry["cleanup"].is_null(), "{retry}");
    assert!(tree.is_dir());
}

fn standalone_landing(f: &Fixture) -> Value {
    // The standalone caller has no --gate-green assertion.
    let output = ironmem()
        .args([
            "autopilot",
            "merge",
            REPO,
            "17",
            "--pr",
            "42",
            "--json",
            "--path",
        ])
        .arg(&f.repo)
        .arg("--db")
        .arg(&f.db)
        .env("PATH", isolated_path(&f.bin))
        .env("FIX", &f.bin)
        .output()
        .unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}

fn retry_standalone_landing(f: &Fixture, args: &[&str]) -> Value {
    fs::write(f.bin.join("pr"), "[]").unwrap();
    let view = f.bin.join("view");
    fs::write(
        &view,
        fs::read_to_string(&view).unwrap().replace("OPEN", "MERGED"),
    )
    .unwrap();
    fs::write(f.bin.join("fail-clear"), "").unwrap();
    let first = standalone_landing(f);
    assert_eq!(first["outcome"], "already_merged");
    assert!(first["label_error"]
        .as_str()
        .unwrap()
        .contains("label clear failed"));
    let tree = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    assert!(tree.is_dir());
    let retry = f.full(true, args);
    assert_eq!(retry["merge"]["outcome"], "already_merged");
    assert!(retry["merge"]["label_error"].is_null());
    assert!(!f.bin.join("blocked").exists());
    retry
}

#[test]
fn enforce_deep_label_clear_retries_only_for_confirmed_landing() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    fs::write(f.bin.join("pr"), "[]").unwrap();
    let view = f.bin.join("view");
    let open = fs::read_to_string(&view).unwrap();
    let merged = open.replace("OPEN", "MERGED");
    fs::write(&view, &merged).unwrap();
    fs::write(f.bin.join("fail-clear"), "").unwrap();
    let first = f.full(true, &args);
    assert_eq!(first["merge"]["outcome"], "already_merged");
    assert!(first["merge"]["label_error"]
        .as_str()
        .unwrap()
        .contains("label clear failed"));
    assert!(f.bin.join("blocked").is_file());
    fs::write(&view, &open).unwrap();
    assert!(f.full(true, &args).is_null());
    assert!(f.bin.join("blocked").is_file());
    fs::write(&view, &merged).unwrap();
    let retry = f.full(true, &args);
    assert_eq!(retry["merge"]["outcome"], "already_merged");
    assert!(retry["merge"]["label_error"].is_null());
    assert_eq!(retry["merge"]["commented"], false);
    assert_eq!(retry["merge"]["record_appended"], false);
    assert!(!f.bin.join("blocked").exists());
    assert!(first["cleanup"].is_null());
    assert!(!retry["cleanup"].is_null());
    fs::write(f.bin.join("closed"), "").unwrap();
    let before = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(f.full(true, &args).is_null());
    let after = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(!after[before.len()..].contains("pr view"));
    assert_eq!(f.log(), "claude\nmuse\n");
    let log = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert_eq!(log.matches("issue comment ").count(), 2);
    assert_eq!(log.matches("--remove-label agent:blocked").count(), 2);
    assert!(!log.contains("pr merge"));
}

#[test]
fn enforce_unavailable_opus_holds_without_remediation() {
    let f = Fixture::new("runtime.rs");
    fs::remove_file(f.bin.join("claude")).unwrap();
    for _ in 0..3 {
        f.run(true, &["--remediate"]);
    }
    let a = f.full(true, &["--merge", "--remediate"]);
    assert_eq!(a["merge"]["hold"], "missing_evidence");
    assert!(a["remediation"].is_null());
    assert!(a["merge"]["evidence"]["skipped"]
        .to_string()
        .contains("Opus"));
    assert!(f.log().is_empty());
}

#[test]
fn enforce_clean_standard_pins_head_and_reports() {
    let f = Fixture::new("README.md");
    let r = f.run(false, &[]);
    let m = f.merge(&[]);
    assert_eq!(m["outcome"], "merged");
    assert!(fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains(&format!("--match-head-commit {}", f.latest().key.head)));
    assert_eq!(r["evidence"]["tier"], "standard");
    assert_eq!(m["evidence"], r["evidence"]);
    let saved =
        ironmem::autopilot::merge::merges_for_issue(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap();
    assert_eq!(
        serde_json::to_value(&saved.last().unwrap().evidence).unwrap(),
        m["evidence"]
    );
}

#[test]
fn enforce_reproduced_pass_arms_and_replays_after_fix() {
    let f = Fixture::new("bad.md");
    let mut args = f.check().to_vec();
    args.extend(["--merge", "--remediate"]);
    args[1] = r##"{"name":"checks::smoke","file":{"path":"tests/repro.rs","source":"mod checks { #[test] fn smoke() {assert!(std::path::Path::new(\"fix.md\").exists());} }"}}"##;
    let reply = json!({
        "verdict": "pass",
        "risk_class": "documentation",
        "reason": "approved",
        "findings": [{
            "category": "correctness",
            "location": "bad.md:1",
            "expected": "one day",
            "observed": "zero days",
            "proposed_checks": ["checks::smoke"],
            "reproduction_steps": ["run smoke"]
        }]
    })
    .to_string();
    executable(
        &f.bin.join("muse"),
        &format!(
            "#!/bin/sh\necho '{}'\n",
            json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply}})
        ),
    );
    let a = f.full(true, &args);
    assert_eq!(a["merge"]["outcome"], "held");
    let r = ironmem::autopilot::remediate::get_remediation(&f.database(), &IssueRef::new(REPO, 17))
        .unwrap()
        .unwrap();
    let findings = r.findings.unwrap();
    let stored = review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17)).unwrap();
    assert_eq!(
        stored.last().unwrap().reason.as_deref(),
        Some(findings.as_str())
    );
    assert!(findings.contains("run smoke"));
    let ref_id = a["merge"]["evidence"]["drawer_id"].as_str().unwrap();
    assert!(findings.contains("get_drawer") && findings.contains(ref_id));
    let stored = f.database().get_drawer(ref_id).unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored.content).unwrap(),
        a["merge"]["evidence"]
    );
    assert!(!stored.content.contains("fn smoke()"));
    for key in [
        "bad.md:1",
        "one day",
        "zero days",
        "cargo test",
        "checks::smoke",
        "Reproduced",
        "101",
    ] {
        assert!(findings.contains(key), "{key}");
    }
    f.push("partial.md", "main");
    f.reviewer("muse", "documentation", "pass");
    let retry = f.full(true, &args[2..]);
    assert_eq!(retry["merge"]["outcome"], "held");
    let retry =
        ironmem::autopilot::remediate::get_remediation(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap()
            .unwrap();
    let retry = retry.findings.unwrap();
    for key in [
        "bad.md:1",
        "one day",
        "zero days",
        "run smoke",
        "Reproduced",
    ] {
        assert!(retry.contains(key), "{key}");
    }
    f.push("fix.md", "main");
    let a = f.full(true, &args[2..]);
    assert_eq!(a["merge"]["outcome"], "merged");
    assert_eq!(
        a["merge"]["evidence"]["checks"][0]["outcome"],
        "not_reproduced"
    );
}

#[test]
fn enforce_disagreement_and_inconclusive_are_holds() {
    for (case, expected) in [
        ("disagreement", "reviewers_disagree"),
        ("inconclusive", "verification_inconclusive"),
        ("missing", "missing_evidence"),
    ] {
        let f = Fixture::new("billing.rs");
        let mut args = f.check().to_vec();
        args.extend(["--merge", "--remediate"]);
        if case == "disagreement" {
            f.reviewer("muse", "documentation", "needs_changes");
        } else if case == "inconclusive" {
            executable(&f.bin.join("cargo"), "#!/bin/sh\nexit 2\n");
        } else {
            args.drain(..2);
        }
        let a = f.full(true, &args);
        assert_eq!(a["merge"]["hold"], expected);
        let view = f.bin.join("view");
        fs::write(
            &view,
            fs::read_to_string(&view).unwrap().replace("OPEN", "MERGED"),
        )
        .unwrap();
        fs::write(f.bin.join("pr"), "[]").unwrap();
        let landed = f.full(true, &args);
        assert_eq!(landed["merge"]["outcome"], "already_merged", "{case}");
        assert!(!f.bin.join("blocked").exists());
        assert!(a["remediation"].is_null());
        assert!(!fs::read_to_string(f.bin.join("gh.log"))
            .unwrap()
            .contains("pr merge"));
    }
}

#[test]
fn enforce_round_limit_still_reports_assessment() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let a = f.full(true, &["--remediate", "--max-review-rounds", "1"]);
    assert_eq!(a["merge"]["outcome"], "held");
    assert_eq!(a["merge"]["commented"], true);
    assert_eq!(a["merge"]["evidence"]["tier"], "standard");
    let log = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(log.contains("pr comment") && log.contains("Review evidence"));
}

#[test]
fn enforce_superseded_pass_and_unreadable_snapshot_never_authorize_merge() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    f.run(false, &["--minimum-tier", "deep"]);
    assert_eq!(f.merge(&[])["hold"], "missing_evidence");
    assert_eq!(
        f.merge(&["--minimum-tier", "deep"])["hold"],
        "missing_evidence"
    );
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    fs::remove_file(f.bin.join("snapshot")).unwrap();
    let failed = f.merge_output(&[]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("GitHub snapshot"));
    assert!(!f.bin.join("blocked").exists());
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

#[test]
fn corrupt_review_logs_json_location_without_quoting_the_record() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let source = format!("logical:{}", f.latest().reviews[0]);
    let changed = f
        .database()
        .with_connection(|conn| {
            Ok(conn.execute(
                "UPDATE drawers SET content = ?1 WHERE source_file = ?2 AND superseded_by IS NULL",
                [r#""private-review-payload""#, &source],
            )?)
        })
        .unwrap();
    assert_eq!(changed, 1);
    let output = f.merge_output(&[]);
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid Autopilot review evidence JSON") && stderr.contains("column"),
        "{stderr}"
    );
    assert!(!stderr.contains("private-review-payload"));
    let m: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(m["hold"], "missing_evidence");
    assert!(!m.to_string().contains("private-review-payload"));
    let review = f.command(false, &[]).output().unwrap();
    assert!(!review.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&review.stdout),
        String::from_utf8_lossy(&review.stderr)
    );
    assert!(text.contains("invalid stored record JSON"), "{text}");
    assert!(!text.contains("private-review-payload"), "{text}");
}

#[test]
fn enforce_dangling_review_evidence_is_a_real_hold() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let key = &f.latest().reviews[0];
    let db = f.database();
    let records = db
        .get_drawers_by_source_prefix("autopilot", "backlog-lineage", &format!("logical:{key}"), 2)
        .unwrap();
    assert_eq!(records.len(), 1);
    db.delete_drawer(&records[0].id).unwrap();
    drop(db);
    let a = f.full(true, &["--remediate"]);
    assert_eq!(a["merge"]["hold"], "missing_evidence");
    assert!(a["remediation"].is_null());
    assert_eq!(f.log(), "muse\n");
    let output = f.merge_output(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("missing review evidence"), "{stderr}");
    assert!(
        stderr.contains("owner/repo#17")
            && stderr
                .split_whitespace()
                .any(|word| word.contains("pr") && word.ends_with("42")),
        "{stderr}"
    );
    assert!(output.status.success());
    let m: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(m["hold"], "missing_evidence");
    assert_eq!(m["commented"], true);
    let log = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(log.contains("restore") && log.contains("backup"));
    assert!(f.bin.join("blocked").is_file());
}

#[test]
fn enforce_deep_reports_unreplayable_named_reproduction() {
    let f = Fixture::new("billing.rs");
    let args = f.check();
    executable(
        &f.bin.join("cargo"),
        r#"#!/bin/sh
echo 'test checks::smoke ... FAILED'
echo 'test result: FAILED. 0 passed; 1 failed;'
echo 'error: test failed, to rerun pass --lib' >&2
echo 'error: 1 target failed:' >&2
exit 101
"#,
    );
    let bad = f.run(false, &args);
    assert_eq!(bad["outcome"]["verdict"], "needs_changes");
    f.push("partial.md", "main");
    let args = f.check();
    let a = f.full(true, &args);
    assert_eq!(a["merge"]["hold"], "missing_evidence");
    let missing = a["merge"]["evidence"]["skipped"].to_string();
    assert!(missing.contains("checks::smoke") && missing.contains("replay"));
}

#[test]
fn canonical_assessment_uses_gate_approved_for_original_repo_spelling() {
    use ironmem::autopilot::gate_config;
    let f = Fixture::new("README.md");
    let db_path = f.bin.join("mixed.sqlite");
    let db = Database::open(&db_path).unwrap();
    db.migrate().unwrap();
    gate_config::propose_gate_config(&db, "Owner/Repo", vec!["true".into()], vec![]).unwrap();
    gate_config::approve_gate_config(&db, "Owner/Repo").unwrap();
    let o = ironmem()
        .args([
            "autopilot",
            "review",
            "Owner/Repo",
            "17",
            "--pr",
            "42",
            "--class",
            "documentation",
            "--path",
        ])
        .arg(&f.repo)
        .arg("--db")
        .arg(&db_path)
        .arg("--json")
        .env("PATH", isolated_path(&f.bin))
        .env("FIX", &f.bin)
        .env("MUSE_API_KEY", "dummy")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let a = assessment::latest(&db, "owner/repo", 17, 42)
        .unwrap()
        .unwrap();
    assert_eq!(a.state, assessment::State::Complete);
}

#[test]
fn opus_escalation_to_deep_excludes_hosted_codex_before_billing() {
    use ironmem::autopilot::{budget, tier::Tier};

    let f = Fixture::new("README.md");
    f.reviewer("claude", "security", "pass");
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    executable(
        &f.bin.join("gh"),
        &gh.replace(
            "case \"$1 $2\"",
            r#"case "$*" in
  "api repos/owner/repo/pulls/42") echo hosted >> "$FIX/log"; exit 1;;
esac
case "$1 $2""#,
        ),
    );
    let today = || chrono::Utc::now().format("%Y-%m-%d").to_string();
    let start = today();
    f.run(
        false,
        &["--minimum-tier", "thorough", "--reviewer", "codex-github"],
    );
    let a = f.latest();
    assert_eq!(a.tier, Tier::Deep);
    assert_eq!(f.log(), "claude\n");
    assert_eq!(a.state, assessment::State::Held);
    assert!(a.missing_or_skipped.join(" ").contains("Deep requires"));
    assert_eq!(a.reviews.len(), 1);
    for date in [start, today()] {
        if let Some(entry) = budget::get_daily_spend(&f.database(), &date).unwrap() {
            assert_eq!(entry.unpriced_review_count, 0);
        }
    }
}

#[test]
fn held_votes_carry_prior_context_and_retry_follow_ups_without_a_verdict() {
    let f = Fixture::new("billing.rs");
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    executable(
        &f.bin.join("gh"),
        &gh.replace(
            "case \"$1 $2\" in",
            r#"case "$1 $2" in
  "pr comment") case "$*" in
    *spelling*) echo posted >> "$FIX/comments"; test -f "$FIX/retry"; exit $?;;
    *) exit 0;;
  esac;;"#,
        ),
    );
    let reply = json!({"verdict":"needs_changes","risk_class":"documentation","reason":"incorrect count","findings":[{"location":"billing.rs","category":"other","expected":"typo fixed","observed":"spelling suggestion","reproduction_steps":["read line 1"],"proposed_checks":[]},{"location":"billing.rs:12","category":"correctness","expected":"round once","observed":"round twice","reproduction_steps":["charge one cent"],"proposed_checks":[]}]});
    executable(
        &f.bin.join("muse"),
        &format!(
            "#!/bin/sh\necho '{}'\n",
            json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}})
        ),
    );
    f.run(true, &[]);
    let a = f.latest();
    assert_eq!(a.state, assessment::State::Held);
    assert_eq!(a.reviews.len(), 2);
    assert_eq!(
        fs::read_to_string(f.bin.join("comments")).unwrap(),
        "posted\n"
    );
    fs::write(f.bin.join("retry"), "").unwrap();
    f.run(true, &[]);
    f.run(true, &[]);
    assert_eq!(
        fs::read_to_string(f.bin.join("comments")).unwrap(),
        "posted\nposted\n"
    );
    let records = review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17)).unwrap();
    assert_eq!(records.len(), 1);
    assert!(!records[0].judged());
    assert!(records[0].verdict.is_none());
    f.push("fix.md", "main");
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    for text in [
        "Fix diff",
        "incorrect count",
        "spelling suggestion",
        "billing.rs:12",
        "round once",
        "round twice",
        "charge one cent",
    ] {
        assert!(prompt.contains(text), "missing {text}");
    }
}

#[test]
fn restart_after_final_opus_failure_settles_without_a_fourth_launch() {
    let f = Fixture::new("README.md");
    executable(
        &f.bin.join("claude"),
        "#!/bin/sh\necho claude >> \"$(dirname \"$0\")/log\"\nexit 1\n",
    );
    let args = ["--minimum-tier", "thorough"];
    for _ in 0..2 {
        f.run(false, &args);
    }
    // Interrupt only the settlement transaction, leaving failed_review committed.
    let sql = |statement| {
        f.database()
            .with_connection(|conn| {
                conn.execute_batch(statement)?;
                Ok(())
            })
            .unwrap()
    };
    sql(
        "CREATE TRIGGER interrupt_settlement BEFORE INSERT ON drawers
        WHEN NEW.source_file LIKE 'logical:assessment:v1:round:%'
          AND json_extract(NEW.content, '$.state') = 'held'
        BEGIN SELECT RAISE(ABORT, 'interrupted settlement'); END;",
    );
    let interrupted = f.command(false, &args).output().unwrap();
    assert!(!interrupted.status.success());
    assert!(String::from_utf8_lossy(&interrupted.stderr).contains("interrupted settlement"));
    sql("DROP TRIGGER interrupt_settlement");
    let pending = f.latest();
    assert_eq!(pending.state, assessment::State::Incomplete);
    assert_eq!(pending.failures.len(), 3);
    assert!(pending.failures.iter().all(|failure| failure.launched));
    let result = f.run(false, &args);
    assert_eq!(f.log(), "claude\nclaude\nclaude\n");
    assert_eq!(result["dispatched"], false);
    let settled = f.latest();
    assert_eq!(settled.state, assessment::State::Held);
    assert_eq!(settled.failures, pending.failures);
    assert!(settled.missing_or_skipped.join(" ").contains("attempt 3/3"));
}

#[test]
fn enforce_reproduced_defect_outweighs_an_inconclusive_check_even_when_held() {
    let f = Fixture::new("bad.md");
    let mut args = f.check().to_vec();
    args[1] = r##"{"name":"checks::smoke","file":{"path":"tests/repro.rs","source":"mod checks { #[test] fn smoke() {assert!(std::path::Path::new(\"fix.md\").exists());} }"}}"##;
    args.extend([
        "--focused-check",
        "checks::unknown",
        "--merge",
        "--remediate",
    ]);
    let a = f.full(true, &args);
    assert_eq!(f.latest().state, assessment::State::Held);
    let outcomes = a["merge"]["evidence"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["outcome"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(
        outcomes.contains(&"reproduced") && outcomes.contains(&"inconclusive"),
        "{outcomes:?}"
    );
    let brief =
        ironmem::autopilot::remediate::get_remediation(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap()
            .unwrap()
            .findings
            .unwrap();
    assert!(brief.contains("checks::smoke") && brief.contains("Reproduced"));
    assert!(!f.bin.join("blocked").exists());
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

#[test]
fn enforce_revalidates_before_arming_after_review() {
    for change in [
        "push",
        "merged",
        "closed",
        "merged_moved",
        "closed_moved",
        "merged_deleted",
        "requirements",
        "unreadable",
    ] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        let path = f.bin.join("muse");
        let mut reviewer = fs::read_to_string(&path).unwrap();
        let view = fs::read_to_string(f.bin.join("view")).unwrap();
        let body = fs::read_to_string(f.bin.join("snapshot")).unwrap();
        let new_view = match change {
            "push" => view.replace(
                &worktree::resolve_commit(
                    &worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)),
                    "HEAD",
                )
                .unwrap(),
                &"a".repeat(40),
            ),
            "merged_deleted" => view.replace("OPEN", "MERGED"),
            "merged" | "closed" | "merged_moved" | "closed_moved" => {
                view.replace("OPEN", &change.trim_end_matches("_moved").to_uppercase())
            }
            _ => view,
        };
        fs::write(f.bin.join("changed"), new_view).unwrap();
        fs::write(
            f.bin.join("changed_snapshot"),
            match change {
                "merged_deleted" => {
                    let mut response: Value = serde_json::from_str(&body).unwrap();
                    let pr = &mut response["data"]["repository"]["pullRequest"];
                    pr["state"] = json!("MERGED");
                    pr["baseRef"] = Value::Null;
                    response.to_string()
                }
                "merged_moved" | "closed_moved" => body
                    .replace("OPEN", &change.trim_end_matches("_moved").to_uppercase())
                    .replace(&f.base, &"b".repeat(40)),
                "unreadable" => String::new(),
                "requirements" => body.replace("text", "billing"),
                _ => body.clone(),
            },
        )
        .unwrap();
        reviewer.push_str("cat \"$dir/changed\" > \"$dir/view\"\ncat \"$dir/changed_snapshot\" > \"$dir/snapshot\"\n");
        executable(&path, &reviewer);
        let out = f
            .command(true, &["--merge", "--remediate"])
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            ironmem::autopilot::remediate::get_remediation(&f.database(), &IssueRef::new(REPO, 17))
                .unwrap()
                .is_none(),
            "{change} {result}"
        );
        assert_eq!(f.log(), "muse\n");
        if change == "unreadable" {
            assert!(!result["problems"].as_array().unwrap().is_empty());
            assert!(!f.bin.join("blocked").exists());
            assert!(result["problems"]
                .to_string()
                .contains("Cannot recheck the PR base"));
            assert!(result["advanced"][0]["review"]["evidence"]["decision"]
                .as_str()
                .unwrap()
                .contains("votes saved"));
            assert_eq!(f.latest().state, assessment::State::Incomplete);
            assert!(
                review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17))
                    .unwrap()
                    .is_empty()
            );
            assert!(result["advanced"][0]["merge"].is_null());
            assert_eq!(f.latest().reviews.len(), 1);
            fs::write(f.bin.join("snapshot"), body).unwrap();
            let retry = f.full(true, &["--merge", "--remediate"]);
            assert!(!retry["remediation"].is_null(), "{retry}");
            assert_eq!(
                f.log(),
                "muse\n",
                "a read failure must not rebill the reviewer"
            );
        } else {
            assert_eq!(result["problems"], json!([]));
            assert_eq!(
                result["advanced"][0]["merge"]["outcome"],
                if matches!(change, "merged" | "merged_moved" | "merged_deleted") {
                    "already_merged"
                } else {
                    "held"
                }
            );
        }
    }
}

#[test]
fn enforce_deep_reconciles_different_landed_head_without_touching_checkout() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    let view = f.bin.join("view");
    let mut merged: Value = serde_json::from_slice(&fs::read(&view).unwrap()).unwrap();
    merged["state"] = json!("MERGED");
    merged["headRefOid"] = json!("c".repeat(40));
    fs::write(&view, merged.to_string()).unwrap();
    // Another open PR for this branch must keep its issue labels.
    assert!(f.full(true, &args).is_null());
    assert!(f.bin.join("blocked").exists());
    fs::write(f.bin.join("pr"), "[]").unwrap();
    let a = f.full(true, &args);
    assert_eq!(a["merge"]["outcome"], "already_merged");
    assert!(a["cleanup"].is_null());
    assert!(!f.bin.join("blocked").exists());
    let issue = IssueRef::new(REPO, 17);
    let records = ironmem::autopilot::merge::merges_for_issue(&f.database(), &issue).unwrap();
    let record = records.last().unwrap();
    assert!(!record.gate_green);
    assert_eq!(record.head_sha.as_deref(), merged["headRefOid"].as_str());
    assert!(worktree::worktree_path(&f.trees, &issue).is_dir());
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

#[test]
fn enforce_deep_retires_closed_marker() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    let view = f.bin.join("view");
    let open = fs::read_to_string(&view).unwrap();
    let listing = fs::read_to_string(f.bin.join("pr")).unwrap();
    fs::write(&view, open.replace("OPEN", "CLOSED")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    assert!(f.full(true, &args).is_null());
    let before = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(f.full(true, &args).is_null());
    let after = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(!after[before.len()..].contains("pr view"));
    assert!(f.bin.join("blocked").exists());

    // Reopening the same PR reuses the assessment and hold, but it must
    // restore the watch so the subsequent human landing is observed.
    fs::write(&view, &open).unwrap();
    fs::write(f.bin.join("pr"), listing).unwrap();
    fs::remove_file(f.bin.join("blocked")).unwrap();
    let reopened = f.full(true, &args);
    assert_eq!(reopened["merge"]["hold"], "deep_human_required");
    assert_eq!(reopened["merge"]["commented"], false);
    assert_eq!(reopened["merge"]["record_appended"], false);
    assert!(f.bin.join("blocked").exists());
    fs::write(&view, open.replace("OPEN", "MERGED")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    assert_eq!(f.full(true, &args)["merge"]["outcome"], "already_merged");
    assert!(!f.bin.join("blocked").exists());
    assert_eq!(f.log(), "claude\nmuse\n");
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

fn move_base_during_review(f: &Fixture) {
    git(&f.repo, &["commit", "--allow-empty", "-qm", "advance main"]);
    let base = worktree::resolve_commit(&f.repo, "HEAD").unwrap();
    let mut body: Value =
        serde_json::from_str(&fs::read_to_string(f.bin.join("snapshot")).unwrap()).unwrap();
    body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] = json!(base);
    fs::write(f.bin.join("new_snapshot"), body.to_string()).unwrap();
    let path = f.bin.join("muse");
    let mut reviewer = fs::read_to_string(&path).unwrap();
    reviewer.push_str("cat \"$dir/new_snapshot\" > \"$dir/snapshot\"\n");
    executable(&path, &reviewer);
}

#[test]
fn enforce_moving_base_leaves_issue_ready_to_review_again() {
    let f = Fixture::new("README.md");
    move_base_during_review(&f);
    let out = f
        .command(true, &["--merge"])
        .arg("--json")
        .output()
        .unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!f.bin.join("blocked").exists(), "{result}");
    assert!(result["problems"]
        .to_string()
        .contains("PR base changed during review"));
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
    assert_eq!(f.full(true, &["--merge"])["merge"]["outcome"], "merged");
    assert_eq!(f.log(), "muse\nmuse\n");
}

#[test]
fn later_review_quotes_both_structured_finding_and_long_objection() {
    let f = Fixture::new("README.md");
    let reason = format!(
        "Check the closing date. {}",
        "Missing rollover. ".repeat(60)
    );
    let reply = json!({"verdict":"needs_changes","risk_class":"documentation","reason":reason,"findings":[{"location":"README.md:7","category":"correctness","expected":"round once","observed":"round twice","reproduction_steps":["charge one cent"],"proposed_checks":[]}]});
    executable(
        &f.bin.join("muse"),
        &format!(
            "#!/bin/sh\necho '{}'\n",
            json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}})
        ),
    );
    let a = f.full(true, &["--remediate", "--merge"]);
    let issue = IssueRef::new(REPO, 17);
    let brief = ironmem::autopilot::remediate::get_remediation(&f.database(), &issue)
        .unwrap()
        .unwrap()
        .findings
        .unwrap();
    assert!(brief.starts_with("README.md:7") && brief.contains("round twice"));
    assert!(
        brief.chars().count() <= 1200
            && brief.contains(a["merge"]["evidence"]["drawer_id"].as_str().unwrap())
    );
    f.push("fix.md", "main");
    f.run(false, &["--reviewer", "claude"]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("README.md:7") && prompt.contains("round twice"));
    assert!(prompt.contains("Check the closing date."));
}

#[test]
fn later_review_quotes_objection_ahead_of_long_deep_pass() {
    let f = Fixture::new("billing.rs");
    let path = f.bin.join("claude");
    let script = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &script.replace("claude independent", &"All checks approved. ".repeat(210)),
    );
    f.reviewer("muse", "documentation", "needs_changes");
    let first = f.run(false, &[]);
    let votes = first["evidence"]["reviewers"].as_array().unwrap();
    assert_eq!(votes.len(), 2);
    assert!(votes[0]["reason"].as_str().unwrap().len() > 1200);
    assert_eq!(votes[0]["verdict"], "pass");
    assert_eq!(votes[1]["verdict"], "needs_changes");
    f.push("fix.md", "main");
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("muse independent"));
    assert!(!prompt.contains("All checks approved."));
}

#[test]
fn deep_remediation_uses_whole_objections_and_links_omitted_ones() {
    for repeats in [30, 60] {
        let f = Fixture::new("billing.rs");
        for name in ["claude", "muse"] {
            f.reviewer(name, "documentation", "needs_changes");
            let path = f.bin.join(name);
            let script = fs::read_to_string(&path).unwrap();
            let objection = format!(
                "{}End of {name} objection.",
                "Double charge. ".repeat(repeats)
            );
            executable(
                &path,
                &script.replace(&format!("{name} independent"), &objection),
            );
        }
        let mut args = f.check().to_vec();
        args.extend(["--remediate", "--merge"]);
        let a = f.full(true, &args);
        let brief =
            ironmem::autopilot::remediate::get_remediation(&f.database(), &IssueRef::new(REPO, 17))
                .unwrap()
                .unwrap()
                .findings
                .unwrap();
        assert!(
            brief.chars().count() <= 1200 && !brief.contains("reason truncated"),
            "too long or truncated"
        );
        assert!(brief.contains("End of claude objection."));
        if repeats == 30 {
            assert!(brief.contains("End of muse objection."));
        } else {
            let id = a["merge"]["evidence"]["drawer_id"].as_str().unwrap();
            assert!(brief.contains("get_drawer") && brief.contains(id));
            assert!(f
                .database()
                .get_drawer(id)
                .unwrap()
                .unwrap()
                .content
                .contains("End of muse objection."));
        }
    }
}

#[test]
fn hosted_timeout_honors_one_second_review_limit_and_persists_failure() {
    let f = Fixture::new("README.md");
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    executable(
        &f.bin.join("gh"),
        &gh.replace(
            "case \"$1 $2\" in",
            r#"case "$*" in
  "api repos/owner/repo/pulls/42") echo hosted >> "$FIX/log"; exec sleep 4;;
esac
case "$1 $2" in"#,
        ),
    );
    let args = ["--reviewer", "codex-github", "--review-timeout-secs", "1"];
    for attempt in 1..=3 {
        let result = f.run(false, &args);
        assert_eq!(result["outcome"]["timed_out"], true, "{result}");
        assert_eq!(result["dispatched"], true);
        let a = f.latest();
        assert_eq!(a.failures.len(), attempt);
        assert!(a
            .failures
            .iter()
            .all(|failure| failure.launched && failure.timed_out));
    }
    assert_eq!(f.latest().state, assessment::State::Held);
    let cached = f.run(false, &args);
    assert_eq!(cached["outcome"]["timed_out"], true);
    assert_eq!(cached["dispatched"], false);
    assert_eq!(f.log(), "hosted\nhosted\nhosted\n");
}

#[test]
fn moving_base_does_not_spend_a_fix_round_before_remediation() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    move_base_during_review(&f);
    let args = ["--merge", "--remediate", "--max-review-rounds", "2"];
    let out = f.command(true, &args).arg("--json").output().unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        result["problems"]
            .to_string()
            .contains("PR base changed during review"),
        "{result}"
    );
    assert_eq!(
        result["advanced"][0]["review"]["evidence"]["reviewers"][0]["verdict"], "needs_changes",
        "{result}"
    );
    assert_eq!(
        result["advanced"][0]["review"]["decision"]["reason"],
        "no_verdict"
    );
    assert!(result["advanced"][0]["review"]["evidence"]["decision"]
        .as_str()
        .unwrap()
        .contains("Retry"));
    assert_eq!(f.latest().reviews.len(), 1);
    assert!(
        review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap()
            .is_empty()
    );
    let issue = IssueRef::new(REPO, 17);
    assert!(
        ironmem::autopilot::remediate::get_remediation(&f.database(), &issue)
            .unwrap()
            .is_none()
    );
    capture_muse_prompt(&f);
    let next = f.full(true, &args);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(
        prompt.contains("muse independent") && prompt.contains("superseded base"),
        "{prompt}"
    );
    assert!(
        ironmem::autopilot::remediate::get_remediation(&f.database(), &issue)
            .unwrap()
            .is_some(),
        "{next}"
    );
    assert_eq!(
        ironmem::autopilot::remediate::review_rounds(&f.database(), &issue, 42)
            .unwrap()
            .len(),
        1
    );
    assert!(!f.bin.join("blocked").exists());
    assert_eq!(f.log(), "muse\nmuse\n");
}

#[test]
fn standalone_base_retry_keeps_the_vote_without_projecting_it() {
    let f = Fixture::new("README.md");
    move_base_during_review(&f);
    let out = f.command(false, &["--json"]).output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Review round 1") && stderr.contains("unpriced") && stderr.contains("pass"),
        "{stderr}"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("PR base changed during review"));
    let pending: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(pending["evidence"]["decision"]
        .as_str()
        .unwrap()
        .contains("fresh assessment"));
    assert_eq!(
        pending["evidence"]["reviewers"][0]["reason"],
        "muse independent"
    );
    assert_eq!(f.latest().reviews.len(), 1);
    let issue = IssueRef::new(REPO, 17);
    assert!(review::reviews_for_issue(&f.database(), &issue)
        .unwrap()
        .is_empty());
    let fresh = f.run(false, &[]);
    assert_eq!(fresh["outcome"]["verdict"], "pass");
    assert_eq!(f.log(), "muse\nmuse\n");
    assert_eq!(
        review::reviews_for_issue(&f.database(), &issue)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn deferred_objection_survives_base_refresh_and_resume() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "needs_changes");
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    f.run(false, &low);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    assert_eq!(f.latest().reviews.len(), 1);
    git(&f.repo, &["commit", "--allow-empty", "-qm", "new base"]);
    let base = worktree::resolve_commit(&f.repo, "HEAD").unwrap();
    let path = f.bin.join("snapshot");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace(&f.base, &base),
    )
    .unwrap();
    f.run(false, &low);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    // The first round asked for Opus alone, which the budget cannot cover.
    assert_eq!(f.latest().reviews.len(), 0);
    f.run(false, &[]);
    assert_eq!(
        f.log(),
        "muse\nclaude\n",
        "{:?}",
        f.latest().missing_or_skipped
    );
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(
        prompt.contains("superseded base") && prompt.contains("muse independent"),
        "{prompt}"
    );
}

#[test]
fn hosted_review_flags_head_based_reuse_when_the_base_advances() {
    let f = Fixture::new("README.md");
    install_hosted_findings(&f);
    move_base_during_review(&f);
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap().replace(
        "echo gh >>",
        r#"cat "$FIX/new_snapshot" > "$FIX/snapshot"; echo gh >>"#,
    );
    executable(&path, &gh);
    let out = f
        .command(false, &["--reviewer", "codex-github", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Hosted feedback is keyed to the head"),
        "{stderr}"
    );
    assert!(f.latest().hosted.is_some());
    assert!(
        review::reviews_for_issue(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap()
            .is_empty()
    );
    let retried = f.run(false, &["--reviewer", "codex-github"]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(retried["outcome"]["verdict"], "needs_changes", "{retried}");
}

#[test]
fn base_move_after_settlement_still_stops_the_live_merge() {
    let f = Fixture::new("README.md");
    move_base_during_review(&f);
    f.reviewer("muse", "documentation", "pass");
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap().replace(
        r#""pr view") cat"#,
        r#""pr view") cat "$FIX/new_snapshot" > "$FIX/snapshot"; cat"#,
    );
    executable(&path, &gh);
    let out = f.command(true, &["--merge", "--json"]).output().unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        result["problems"]
            .to_string()
            .contains("Retry advance for a fresh assessment"),
        "{result}"
    );
    assert_eq!(
        result["advanced"][0]["review"]["dispatched"], true,
        "{result}"
    );
    assert_eq!(
        result["advanced"][0]["review"]["evidence"]["reviewers"][0]["verdict"],
        "pass"
    );
    assert_eq!(f.latest().state, assessment::State::Complete);
    assert!(!f.bin.join("blocked").exists());
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

fn capture_muse_prompt(f: &Fixture) {
    let path = f.bin.join("muse");
    let script = fs::read_to_string(&path).unwrap().replace(
        "echo muse",
        r#"while [ "$#" -gt 0 ] && [ "$1" != --prompt-file ]; do shift; done
cat "$2" > "$dir/retry.prompt"
echo muse"#,
    );
    executable(&path, &script);
}

#[test]
fn base_retry_preserves_structured_objections_across_a_voteless_round() {
    for exhausted in [false, true] {
        let f = Fixture::new("README.md");
        let finding = json!({"category":"correctness", "location":"README.md:7",
            "expected":"original expectation", "observed":"observed regression",
            "reproduction_steps":["run example"], "proposed_checks":[]});
        let reply = json!({"verdict":"needs_changes","risk_class":"documentation","reason":"check the example","findings":[finding]});
        let event = json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}});
        let path = f.bin.join("muse");
        executable(
            &path,
            &format!("#!/bin/sh\ndir=$(dirname \"$0\")\necho '{event}'\n"),
        );
        move_base_during_review(&f);
        let out = f.command(false, &[]).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stderr).contains("PR base changed"));
        fs::remove_file(&path).unwrap();
        for _ in 0..if exhausted { 3 } else { 1 } {
            f.run(false, &[]);
        }
        assert!(f.latest().reviews.is_empty());
        assert_eq!(
            f.latest().state,
            if exhausted {
                assessment::State::Held
            } else {
                assessment::State::Incomplete
            }
        );
        f.reviewer("muse", "documentation", "pass");
        move_base_during_review(&f);
        fs::copy(f.bin.join("new_snapshot"), f.bin.join("snapshot")).unwrap();
        capture_muse_prompt(&f);
        f.run(false, &[]);
        let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
        for item in [
            "check the example",
            "README.md:7",
            "original expectation",
            "observed regression",
        ] {
            assert!(
                prompt.contains(item),
                "exhausted={exhausted} missing {item}"
            );
        }
    }
}

/// Leave a Deep round where Opus voted `pass` and Muse kept failing, after one
/// where both objected and the base moved.
fn deep_round_missing_muse(attempts: usize) -> (Fixture, std::process::Output) {
    let f = Fixture::new("billing.rs");
    for name in ["muse", "claude"] {
        f.reviewer(name, "logic", "needs_changes");
    }
    move_base_during_review(&f);
    let first = f.command(false, &[]).output().unwrap();
    assert!(!first.status.success());
    assert!(String::from_utf8_lossy(&first.stderr).contains("PR base changed"));
    assert_eq!(f.latest().reviews.len(), 2);
    f.reviewer("claude", "logic", "pass");
    executable(&f.bin.join("muse"), "#!/bin/sh\nexit 1\n");
    for _ in 0..attempts {
        f.run(false, &[]);
    }
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().reviews.len(), 1);
    assert_eq!(f.latest().required_roles.len(), 2);
    f.reviewer("muse", "documentation", "pass");
    snapshot_with_new_base(&f);
    capture_muse_prompt(&f);
    (f, first)
}

#[test]
fn a_partial_pass_does_not_erase_another_roles_objection() {
    let (f, _) = deep_round_missing_muse(1);
    assert_eq!(f.latest().state, assessment::State::Incomplete);
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(prompt.contains("muse independent"));
    assert!(!prompt.contains("claude independent"));
}

#[test]
fn exhausted_partial_round_keeps_only_the_unanswered_objection() {
    let (f, first) = deep_round_missing_muse(3);
    assert_eq!(f.latest().state, assessment::State::Held);
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(prompt.contains("muse independent"));
    assert!(!prompt.contains("claude independent"));
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        output.contains("claude independent") && output.contains("muse independent"),
        "{output}"
    );
}

#[test]
fn plain_advance_reports_the_objection_on_base_retry() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    move_base_during_review(&f);
    let out = f
        .command(true, &["--merge", "--remediate"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success());
    assert!(text.contains("muse independent"), "{text}");
}

#[test]
fn returning_to_an_earlier_base_preserves_the_unanswered_vote() {
    let f = Fixture::new("README.md");
    let original = fs::read(f.bin.join("snapshot")).unwrap();
    f.reviewer("muse", "documentation", "needs_changes");
    move_base_during_review(&f);
    let out = f.command(false, &[]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("PR base changed"));
    fs::remove_file(f.bin.join("muse")).unwrap();
    f.run(false, &[]);
    assert!(f.latest().reviews.is_empty());
    fs::write(f.bin.join("snapshot"), original).unwrap();
    f.reviewer("muse", "documentation", "pass");
    capture_muse_prompt(&f);
    f.run(false, &[]);
    assert!(fs::read_to_string(f.bin.join("retry.prompt"))
        .unwrap()
        .contains("muse independent"));
}

#[test]
fn reused_votes_are_reported_when_the_remediation_recheck_fails() {
    let f = Fixture::new("README.md");
    let original = fs::read(f.bin.join("snapshot")).unwrap();
    f.reviewer("muse", "documentation", "needs_changes");
    move_base_during_review(&f);
    let args = ["--merge", "--remediate", "--json"];
    let first = f.command(true, &args).output().unwrap();
    assert!(String::from_utf8_lossy(&first.stdout).contains("PR base changed"));
    fs::write(f.bin.join("snapshot"), original).unwrap();
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap().replace(
        r#""pr view") cat"#,
        r#""pr view") echo "recheck failed" >&2; exit 1; cat"#,
    );
    executable(&path, &gh);
    let out = f.command(true, &args).output().unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        !result["problems"].as_array().unwrap().is_empty(),
        "{result}"
    );
    assert_eq!(f.log(), "muse\n");
    let step = &result["advanced"][0];
    assert_eq!(step["review"]["dispatched"], false, "{result}");
    assert_eq!(step["review"]["outcome"]["verdict"], "needs_changes");
    assert!(step["remediation"].is_null() && step["merge"].is_null());
}

/// Replace what the stub `gh pr view` does.
fn stub_pr_view(f: &Fixture, action: &str) {
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap();
    let stubbed = gh.replace(r#""pr view") cat"#, &format!(r#""pr view") {action}; cat"#));
    assert_ne!(gh, stubbed);
    executable(&path, &stubbed);
}

fn snapshot_with_new_base(f: &Fixture) {
    git(&f.repo, &["commit", "--allow-empty", "-qm", "advance main"]);
    let base = worktree::resolve_commit(&f.repo, "HEAD").unwrap();
    let path = f.bin.join("snapshot");
    let mut body: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] = json!(base);
    fs::write(&path, body.to_string()).unwrap();
}

fn advance_with_problems(f: &Fixture, args: &[&str]) -> Value {
    let out = f.command(true, args).arg("--json").output().unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        !result["problems"].as_array().unwrap().is_empty(),
        "{result}"
    );
    result
}

fn armed(f: &Fixture) -> bool {
    remediate::active_remediation(&f.database(), &IssueRef::new(REPO, 17))
        .unwrap()
        .is_some()
}

#[test]
fn a_fix_is_disarmed_when_the_merge_guard_cannot_confirm_its_snapshot() {
    // The PR is read once before arming and once by the merge guard.
    for (second_read, problem) in [
        (
            r#"echo "merge read failed" >&2; exit 1"#,
            "merge read failed",
        ),
        (
            r#"cat "$FIX/new_snapshot" > "$FIX/snapshot""#,
            "PR base changed during review",
        ),
    ] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        f.run(false, &[]);
        let original = fs::read(f.bin.join("snapshot")).unwrap();
        let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
        move_base_during_review(&f);
        stub_pr_view(
            &f,
            &format!(r#"if [ -e "$FIX/viewed" ]; then {second_read}; fi; touch "$FIX/viewed""#),
        );
        let result = advance_with_problems(&f, &["--merge", "--remediate"]);
        assert!(result["problems"].to_string().contains(problem), "{result}");
        assert!(!armed(&f), "{result}");
        // The stored review still applies on the original base.
        fs::write(f.bin.join("snapshot"), original).unwrap();
        executable(&f.bin.join("gh"), &gh);
        let step = f.full(true, &["--merge", "--remediate"]);
        assert_eq!(step["remediation"]["arm"], "armed", "{step}");
        assert!(armed(&f));
        assert_eq!(f.log(), "muse\n");
    }
}

#[test]
fn a_pr_closed_during_the_remediation_recheck_is_not_armed() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.run(false, &[]);
    // Close the PR just before the recheck's snapshot read, the second one of
    // the pass. Its head and base stay the same.
    for name in ["view", "snapshot"] {
        let open = fs::read_to_string(f.bin.join(name)).unwrap();
        let closed = open.replace(r#""state":"OPEN""#, r#""state":"CLOSED""#);
        assert_ne!(open, closed);
        fs::write(f.bin.join(format!("closed_{name}")), closed).unwrap();
    }
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap();
    let closing = gh.replace(
        r#""api graphql") cat"#,
        r#""api graphql") if [ -e "$FIX/resolved" ]; then cat "$FIX/closed_view" > "$FIX/view"; cat "$FIX/closed_snapshot" > "$FIX/snapshot"; fi; touch "$FIX/resolved"; cat"#,
    );
    assert_ne!(gh, closing);
    executable(&path, &closing);
    // The merge guard would clear a wrongly armed fix, so catch the write.
    drop(f.database());
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_arming BEFORE INSERT ON drawers
             WHEN NEW.content LIKE '%armed_after_attempts%'
             BEGIN SELECT RAISE(ABORT, 'a fix was armed'); END;",
        )
        .unwrap();
    let out = f
        .command(true, &["--merge", "--remediate", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("a fix was armed") && !armed(&f), "{text}");
}

/// Muse passes but reports a defect without proposing a check for it.
fn pass_with_unverified_finding(f: &Fixture, risk: &str, checks: &[&str]) {
    let reply = json!({"verdict":"pass","risk_class":risk,"reason":"fine","findings":[
        {"category":"correctness","location":"README.md:7","expected":"one day",
         "observed":"zero days","reproduction_steps":["cross midnight"],"proposed_checks":checks}]});
    let event =
        json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}});
    executable(
        &f.bin.join("muse"),
        &format!("#!/bin/sh\ndir=$(dirname \"$0\")\necho muse >> \"$dir/log\"\necho '{event}'\n"),
    );
}

#[test]
fn an_unverified_finding_holds_for_a_human_even_when_the_base_moves() {
    let too_many = ["a", "b", "c", "d", "e", "f"];
    for (after_settlement, fetched, checks) in [
        (false, true, &[][..]),
        (false, true, &too_many[..]),
        (true, true, &[][..]),
        (true, false, &[][..]),
    ] {
        let f = Fixture::new("README.md");
        pass_with_unverified_finding(&f, "documentation", checks);
        let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
        move_base_during_review(&f);
        if !fetched {
            let path = f.bin.join("new_snapshot");
            let mut body: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] =
                json!("a".repeat(40));
            fs::write(&path, body.to_string()).unwrap();
        }
        if after_settlement {
            executable(&f.bin.join("muse"), &muse);
            stub_pr_view(&f, r#"cat "$FIX/new_snapshot" > "$FIX/snapshot""#);
        }
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.latest().state, assessment::State::Held, "{step}");
        assert!(step["merge"]["hold"].is_string(), "{step}");
        assert!(f.bin.join("blocked").exists(), "{step}");
        assert_eq!(f.log(), "muse\n");
        assert!(!fs::read_to_string(f.bin.join("gh.log"))
            .unwrap()
            .contains("pr merge"));
    }
}

#[test]
fn a_finding_on_a_passing_vote_reaches_the_next_reviewer_after_a_base_move() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "logic", &[]);
    // Opus is still owed when the base moves, so the round is not judged.
    f.run(
        false,
        &["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"],
    );
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    snapshot_with_new_base(&f);
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    for item in ["README.md:7", "one day", "zero days", "cross midnight"] {
        assert!(prompt.contains(item), "missing {item}: {prompt}");
    }
    // Opus's clean vote does not settle what Muse reported.
    assert_eq!(f.latest().state, assessment::State::Held);
}

#[test]
fn a_fix_is_withdrawn_when_the_pr_changes_before_the_merge_guard() {
    for (field, value) in [
        ("state", "CLOSED"),
        ("state", "MERGED"),
        ("headRefOid", "dddddddddddddddddddddddddddddddddddddddd"),
        ("baseRefName", "release"),
    ] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        f.run(false, &[]);
        let mut view: Value =
            serde_json::from_str(&fs::read_to_string(f.bin.join("view")).unwrap()).unwrap();
        view[field] = json!(value);
        fs::write(f.bin.join("later_view"), view.to_string()).unwrap();
        stub_pr_view(
            &f,
            r#"if [ -e "$FIX/viewed" ]; then cat "$FIX/later_view" > "$FIX/view"; fi; touch "$FIX/viewed""#,
        );
        let step = f.full(true, &["--merge", "--remediate"]);
        assert!(!armed(&f), "{field}={value}: {step}");
        assert_eq!(
            step["remediation"]["arm"], "withdrawn",
            "{field}={value}: {step}"
        );
        // A human merged it, so the pass also finishes the clean-up.
        assert_eq!(step["cleanup"].is_object(), value == "MERGED", "{step}");
        if value == "MERGED" {
            assert_eq!(step["merge"]["rehearsed"], false, "{step}");
            assert_eq!(step["cleanup"]["worktree"]["outcome"], "removed", "{step}");
        }
    }
}

#[test]
fn a_paid_review_is_reported_when_settling_it_fails() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let conn = |sql: &str| {
        drop(f.database());
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    };
    conn(
        "CREATE TRIGGER reject_settlement BEFORE INSERT ON drawers
         WHEN NEW.source_file LIKE 'logical:assessment:v1:round:%'
           AND json_extract(NEW.content, '$.state') IN ('held', 'complete')
         BEGIN SELECT RAISE(ABORT, 'settlement failed'); END;",
    );
    let result = advance_with_problems(&f, &["--merge", "--remediate"]);
    assert!(
        result["problems"].to_string().contains("settlement failed"),
        "{result}"
    );
    let review = &result["advanced"][0]["review"];
    assert_eq!(review["dispatched"], true, "{result}");
    assert_eq!(
        review["evidence"]["reviewers"][0]["reason"],
        "muse independent"
    );
    assert!(!armed(&f));
    conn("DROP TRIGGER reject_settlement");
    f.full(true, &["--merge", "--remediate"]);
    assert_eq!(f.log(), "muse\n");
    assert!(armed(&f));
}

#[test]
fn advance_does_not_print_the_contents_of_a_corrupt_review_record() {
    let f = Fixture::new("README.md");
    let review = f.run(false, &[]);
    let id = review["record_drawer_id"].as_str().unwrap().to_owned();
    let changed = f
        .database()
        .with_connection(|conn| {
            Ok(conn.execute(
                "UPDATE drawers SET content = json_replace(content, '$.verdict', 'private-review-payload') WHERE id = ?1",
                [&id],
            )?)
        })
        .unwrap();
    assert_eq!(changed, 1);
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"]
            .to_string()
            .contains("invalid stored record JSON"),
        "{result}"
    );
    assert!(!result.to_string().contains("private-review-payload"));
}

#[test]
fn a_deferred_round_still_prints_the_completed_objection() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "needs_changes");
    let out = f
        .command(
            true,
            &["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"],
        )
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("the next reviewer was NOT dispatched"),
        "{text}"
    );
    assert!(
        text.contains("review reason (Muse): muse independent"),
        "{text}"
    );
}

#[test]
fn a_mismatched_merge_reviewer_does_not_claim_opus_replaced_it() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let out = f.merge_output(&["--reviewer", "codex", "--dry-run"]);
    let merge: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(merge["evidence"].is_object(), "{merge}");
    assert!(merge["evidence"].get("replaced").is_none(), "{merge}");
    // Muse was the selected reviewer here, so Codex was not replaced.
    let f = Fixture::new("runtime.rs");
    f.run(false, &[]);
    let replaced = |args: &[&str]| {
        let out = f.merge_output(args);
        let merge: Value = serde_json::from_slice(&out.stdout).unwrap();
        merge["evidence"]["replaced"].clone()
    };
    assert!(replaced(&["--reviewer", "codex", "--dry-run"]).is_null());
    assert_eq!(replaced(&["--dry-run"]), "muse");
}

#[test]
fn thorough_reports_the_reviewer_opus_replaced() {
    let f = Fixture::new("runtime.rs");
    let out = f.command(false, &[]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(f.latest().tier, Tier::Thorough, "{text}");
    assert!(
        text.contains("Opus replaces the selected Muse reviewer"),
        "{text}"
    );
    let f = Fixture::new("README.md");
    let review = f.run(false, &[]);
    assert!(review["evidence"].get("replaced").is_none(), "{review}");
}

#[test]
fn a_paid_review_is_reported_when_arming_the_fix_fails() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    // Arming writes a record. Reject only that write.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_arm BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%armed_after_attempts%'
         BEGIN SELECT RAISE(ABORT, 'arm write failed'); END;",
    )
    .unwrap();
    drop(conn);
    let result = advance_with_problems(&f, &["--merge", "--remediate"]);
    assert!(
        result["problems"].to_string().contains("arm write failed"),
        "{result}"
    );
    let step = &result["advanced"][0];
    assert_eq!(step["review"]["dispatched"], true, "{result}");
    assert_eq!(step["review"]["outcome"]["verdict"], "needs_changes");
    assert!(step["remediation"].is_null() && step["merge"].is_null());
}

#[test]
fn an_answered_objection_is_not_asked_again() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    move_base_during_review(&f);
    f.command(false, &[]).output().unwrap();
    // A full review on the new base answers it.
    f.reviewer("muse", "documentation", "pass");
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Complete);
    snapshot_with_new_base(&f);
    capture_muse_prompt(&f);
    f.run(false, &[]);
    assert_eq!(f.latest().round, 3);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(!prompt.contains("superseded base"), "{prompt}");
}

#[test]
fn a_superseded_round_left_by_a_crash_is_reviewed_again() {
    let f = Fixture::new("README.md");
    fs::remove_file(f.bin.join("muse")).unwrap();
    f.run(false, &[]);
    let stale = f.latest();
    assert_eq!(stale.state, assessment::State::Incomplete);
    // The controller retired the round and died before creating the next.
    // Then the base went back to where it was.
    assessment::settle(
        &f.database(),
        &stale,
        assessment::State::Held,
        "superseded snapshot".into(),
    )
    .unwrap();
    f.reviewer("muse", "documentation", "pass");
    let review = f.run(true, &[]);
    assert_eq!(review["outcome"]["verdict"], "pass", "{review}");
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().state, assessment::State::Complete);
    assert_eq!(f.log(), "muse\n");
}

#[test]
fn plain_advance_names_each_reviewers_objection() {
    let f = Fixture::new("README.md");
    for name in ["muse", "claude"] {
        f.reviewer(name, "logic", "needs_changes");
    }
    let out = f.command(true, &[]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let reasons = text
        .lines()
        .filter(|l| l.contains("review reason ("))
        .collect::<Vec<_>>();
    assert_eq!(reasons.len(), 2, "{text}");
    assert!(reasons.iter().any(|l| l.contains("muse independent")));
    assert!(reasons.iter().any(|l| l.contains("claude independent")));
}

#[test]
fn the_merge_recovery_options_exist() {
    let help = |command: &str| {
        let out = ironmem()
            .args(["autopilot", command, "--help"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    // The options named by assert_merge_recovery in merge.rs.
    let (merge, advance) = (help("merge"), help("advance"));
    for option in [
        "--db",
        "--path",
        "--dry-run",
        "--strategy",
        "--delete-branch",
        "--sensitive-path",
        "--opus-model",
        "--toolchain-bin",
        "--verification-timeout-secs",
        "--reviewer",
        "--model",
        "--minimum-tier",
        "--focused-check",
        "--gate-green",
    ] {
        assert!(
            merge.contains(&format!("{option} ")) || merge.contains(&format!("{option}\n")),
            "{option}"
        );
    }
    assert!(advance.contains("--repo "));
}

#[test]
fn an_interrupted_objection_and_its_risk_survive_a_new_head() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "security", "needs_changes");
    // Leave the round without Opus's vote when the base moves.
    f.run(
        false,
        &["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"],
    );
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    assert_eq!(f.latest().tier, Tier::Deep);
    snapshot_with_new_base(&f);
    for name in ["muse", "claude"] {
        f.reviewer(name, "documentation", "pass");
    }
    f.push("more.md", "main");
    let step = f.full(true, &["--merge"]);
    assert_eq!(f.latest().tier, Tier::Deep, "{step}");
    assert_eq!(f.latest().reviews.len(), 2, "{step}");
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("muse independent"), "{prompt}");
    assert!(step["merge"]["hold"].is_string(), "{step}");
    // That round is judged, but the reported risk still counts.
    f.push("again.md", "main");
    f.run(false, &[]);
    assert_eq!(f.latest().tier, Tier::Deep);
}

#[test]
fn a_lower_risk_vote_on_a_retry_does_not_drop_the_tier() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "pass");
    f.run(
        false,
        &["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"],
    );
    snapshot_with_new_base(&f);
    f.run(false, &[]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().tier, Tier::Thorough);
    assert_eq!(f.log(), "muse\nclaude\n");
}

#[test]
fn a_hosted_objection_reaches_opus_after_a_riskier_push() {
    let f = Fixture::new("README.md");
    install_hosted_findings(&f);
    move_base_during_review(&f);
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap();
    let moving = gh.replace(
        "echo gh >>",
        r#"cat "$FIX/new_snapshot" > "$FIX/snapshot"; echo gh >>"#,
    );
    assert_ne!(gh, moving);
    executable(&path, &moving);
    let args = ["--reviewer", "codex-github"];
    let out = f.command(false, &args).output().unwrap();
    assert!(!out.status.success());
    f.push("runtime.rs", "main");
    f.run(false, &args);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(
        prompt.contains("Recheck hosted Codex objection") && prompt.contains("Incorrect count"),
        "{prompt}"
    );
}

#[test]
fn a_base_retry_posts_no_follow_up() {
    let f = Fixture::new("README.md");
    let reply = json!({"verdict":"pass","risk_class":"documentation","reason":"fine","findings":[
        {"category":"other","location":"README.md:7","expected":"a clearer name",
         "observed":"rename x","reproduction_steps":["read the line"],"proposed_checks":[]}]});
    let event =
        json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}});
    executable(
        &f.bin.join("muse"),
        &format!("#!/bin/sh\ndir=$(dirname \"$0\")\necho '{event}'\n"),
    );
    move_base_during_review(&f);
    let result = advance_with_problems(&f, &["--merge"]);
    let review = &result["advanced"][0]["review"];
    assert!(
        review["outcome"]["follow_up"]
            .as_str()
            .unwrap()
            .contains("rename x"),
        "{result}"
    );
    assert!(review["follow_up_comment"].is_null());
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr comment"));
}

#[test]
fn a_paid_review_is_reported_when_recording_its_check_fails() {
    let f = Fixture::new("README.md");
    let conn = |sql: &str| {
        drop(f.database());
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    };
    conn(
        "CREATE TRIGGER reject_check BEFORE INSERT ON drawers
         WHEN json_extract(NEW.content, '$.verification') IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'check record failed'); END;",
    );
    let check = f.check();
    let args = [&["--merge"][..], &check[..]].concat();
    let result = advance_with_problems(&f, &args);
    assert!(
        result["problems"]
            .to_string()
            .contains("check record failed"),
        "{result}"
    );
    let review = &result["advanced"][0]["review"];
    assert_eq!(review["dispatched"], true, "{result}");
    assert_eq!(f.latest().state, assessment::State::Incomplete);
    conn("DROP TRIGGER reject_check");
    f.full(true, &args);
    assert_eq!(f.log(), "muse\n");
}

#[test]
fn hosted_codex_starts_at_the_tier_an_interrupted_opus_vote_asked_for() {
    let f = Fixture::new("runtime.rs");
    f.reviewer("claude", "logic", "needs_changes");
    let claude = f.bin.join("claude");
    let script = fs::read_to_string(&claude).unwrap();
    snapshot_with_new_base(&f);
    fs::copy(f.bin.join("snapshot"), f.bin.join("new_snapshot")).unwrap();
    f.publish("main");
    executable(
        &claude,
        &format!("{script}cat \"$dir/new_snapshot\" > \"$dir/snapshot\"\n"),
    );
    let args = ["--reviewer", "codex-github"];
    let out = f.command(false, &args).output().unwrap();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("PR base changed"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The next push leaves only a documentation change.
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    git(&path, &["rm", "-q", "runtime.rs"]);
    f.reviewer("claude", "documentation", "pass");
    f.push("README.md", "main");
    f.run(false, &args);
    assert_eq!(f.latest().tier, Tier::Thorough);
    assert_eq!(f.latest().required_roles.len(), 1);
    assert_eq!(f.latest().reviews.len(), 1, "{:?}", f.latest());
    assert_eq!(f.log(), "claude\nclaude\n");
}

#[test]
fn a_settled_objection_reaches_the_next_reviewer_when_only_the_base_moves() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Complete);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "documentation", "pass");
    capture_muse_prompt(&f);
    f.run(false, &[]);
    assert_eq!(f.latest().round, 2);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(prompt.contains("muse independent"), "{prompt}");
}

#[test]
fn a_fix_from_an_earlier_pass_ends_only_when_the_pr_is_no_longer_open() {
    let other_head = "d".repeat(40);
    // Reads of the PR in the second pass: the recheck, then the merge guard.
    for (state, closes_at, head) in [
        ("CLOSED", 1, None),
        ("CLOSED", 2, None),
        ("MERGED", 2, None),
        ("MERGED", 2, Some(&other_head)),
        ("OPEN", 1, None),
    ] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        let args = ["--merge", "--remediate"];
        f.full(true, &args);
        assert!(armed(&f));
        let mut view: Value =
            serde_json::from_str(&fs::read_to_string(f.bin.join("view")).unwrap()).unwrap();
        view["state"] = json!(state);
        if let Some(head) = head {
            view["headRefOid"] = json!(head);
        }
        fs::write(f.bin.join("later_view"), view.to_string()).unwrap();
        stub_pr_view(
            &f,
            &format!(
                r#"echo x >> "$FIX/reads"; if [ "$(wc -l < "$FIX/reads")" -ge {closes_at} ]; then cat "$FIX/later_view" > "$FIX/view"; fi"#
            ),
        );
        let step = f.full(true, &args);
        assert_eq!(armed(&f), state == "OPEN", "{state} {closes_at}: {step}");
        // Clean up only for the commit this pass read.
        let cleaned = state == "MERGED" && head.is_none();
        assert_eq!(
            step["cleanup"].is_object(),
            cleaned,
            "{state} {head:?}: {step}"
        );
    }
}

#[test]
fn plain_advance_explains_a_missing_reviewer_beside_an_objection() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "needs_changes");
    fs::remove_file(f.bin.join("claude")).unwrap();
    let out = f.command(true, &[]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("review reason (Muse): muse independent"),
        "{text}"
    );
    assert!(
        text.contains("review incomplete: Opus unavailable") && text.contains("attempt 1/3"),
        "{text}"
    );
}

#[test]
fn a_saved_deep_vote_is_reported_when_saving_the_next_one_fails() {
    let f = Fixture::new("billing.rs");
    drop(f.database());
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_muse BEFORE INSERT ON drawers
             WHEN NEW.content LIKE '%muse independent%'
             BEGIN SELECT RAISE(ABORT, 'vote write failed'); END;",
        )
        .unwrap();
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"].to_string().contains("vote write failed"),
        "{result}"
    );
    let review = &result["advanced"][0]["review"];
    assert_eq!(review["dispatched"], true, "{result}");
    assert_eq!(review["retry"]["reason"], "vote_not_saved", "{result}");
    let reviewers = &review["evidence"]["reviewers"];
    assert_eq!(reviewers[1]["reason"], "muse independent", "{result}");
    assert_eq!(reviewers[0]["reason"], "claude independent", "{result}");
}

#[test]
fn advance_does_not_print_the_contents_of_a_corrupt_issue_status() {
    let f = Fixture::new("README.md");
    let changed = f
        .database()
        .with_connection(|conn| {
            Ok(conn.execute(
                "UPDATE drawers SET content = json_replace(content, '$.best_verdict', 'private-review-payload') WHERE json_extract(content, '$.best_verdict') IS NOT NULL",
                [],
            )?)
        })
        .unwrap();
    assert!(changed > 0);
    let out = f.command(true, &["--json"]).output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("invalid stored record JSON"), "{text}");
    assert!(!text.contains("private-review-payload"), "{text}");
}

#[test]
fn a_judged_deep_round_stays_deep_when_only_the_base_moves() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "security", "pass");
    f.run(false, &[]);
    assert_eq!(f.latest().tier, Tier::Deep);
    assert_eq!(f.latest().state, assessment::State::Held);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "documentation", "pass");
    let step = f.full(true, &["--merge"]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().tier, Tier::Deep, "{step}");
    assert!(step["merge"]["hold"].is_string(), "{step}");
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

#[test]
fn a_rebased_head_still_carries_the_last_objection() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.run(false, &[]);
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    git(&path, &["commit", "-q", "--amend", "-m", "rewritten"]);
    f.publish("main");
    f.reviewer("muse", "documentation", "pass");
    capture_muse_prompt(&f);
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(prompt.contains("muse independent"), "{prompt}");
}

#[test]
fn changed_requirements_reset_the_context_only_while_they_differ() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "needs_changes");
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    f.run(false, &low);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    let path = f.bin.join("snapshot");
    let original = fs::read_to_string(&path).unwrap();
    let edited = original.replace(r#""body":"text""#, r#""body":"other""#);
    assert_ne!(original, edited);
    for (snapshot, carried) in [(&edited, false), (&original, true)] {
        fs::write(&path, snapshot).unwrap();
        f.run(false, &[]);
        let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
        assert_eq!(prompt.contains("muse independent"), carried, "{prompt}");
        // Editing the issue cannot lower the tier this head was given.
        assert_eq!(f.latest().tier, Tier::Thorough);
    }
}

#[test]
fn a_landing_found_without_merge_enabled_stays_a_rehearsal() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.run(false, &[]);
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(
        f.bin.join("later_view"),
        view.replace(r#""state":"OPEN""#, r#""state":"MERGED""#),
    )
    .unwrap();
    stub_pr_view(
        &f,
        r#"if [ -e "$FIX/viewed" ]; then cat "$FIX/later_view" > "$FIX/view"; fi; touch "$FIX/viewed""#,
    );
    let step = f.full(true, &["--remediate"]);
    assert_eq!(step["merge"]["rehearsed"], true, "{step}");
    assert!(step["cleanup"].is_null() && !armed(&f), "{step}");
    assert!(worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)).is_dir());
}

#[test]
fn only_a_conclusive_check_lets_a_finding_retry_on_a_new_base() {
    for (name, holds) in [("checks::unknown", true), ("checks::smoke", false)] {
        let f = Fixture::new("README.md");
        pass_with_unverified_finding(&f, "documentation", &[name]);
        move_base_during_review(&f);
        let check = f.check();
        let out = f
            .command(true, &["--merge", "--json"])
            .args(check)
            .output()
            .unwrap();
        assert!(out.status.success());
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        let retried = result["problems"]
            .to_string()
            .contains("PR base changed during review");
        assert_eq!(retried, !holds, "{name}: {result}");
        assert_eq!(f.bin.join("blocked").exists(), holds, "{name}: {result}");
    }
}

fn sql(f: &Fixture, statements: &str) {
    drop(f.database());
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute_batch(statements)
        .unwrap();
}

fn assert_held_unmerged(f: &Fixture, step: &Value) {
    assert!(step["merge"]["hold"].is_string(), "{step}");
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr merge"));
}

#[test]
fn a_carried_tier_survives_any_number_of_base_moves() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "security", "pass");
    f.run(false, &[]);
    f.reviewer("muse", "documentation", "pass");
    for round in 2..=3 {
        snapshot_with_new_base(&f);
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.latest().round, round);
        assert_eq!(f.latest().tier, Tier::Deep, "{step}");
        assert_held_unmerged(&f, &step);
        // A person puts the held issue back in the queue.
        fs::remove_file(f.bin.join("blocked")).unwrap();
    }
}

#[test]
fn an_unverified_finding_still_holds_after_a_later_base_move() {
    for hold_was_saved in [true, false] {
        let f = Fixture::new("README.md");
        pass_with_unverified_finding(&f, "documentation", &[]);
        if hold_was_saved {
            f.run(false, &[]);
            assert_eq!(f.latest().state, assessment::State::Held);
        } else {
            sql(
                &f,
                "CREATE TRIGGER no_report BEFORE INSERT ON drawers
                 WHEN NEW.source_file LIKE '%review-report:%'
                 BEGIN SELECT RAISE(ABORT, 'hold write failed'); END;",
            );
            let out = f.command(false, &["--json"]).output().unwrap();
            assert!(!out.status.success());
            let review: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(review["retry"]["reason"], "interrupted", "{review}");
            assert_eq!(f.latest().state, assessment::State::Incomplete);
            sql(&f, "DROP TRIGGER no_report");
        }
        snapshot_with_new_base(&f);
        f.reviewer("muse", "documentation", "pass");
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.latest().round, 2);
        assert_eq!(f.latest().state, assessment::State::Held, "{step}");
        assert_held_unmerged(&f, &step);
        assert!(
            step["review"]["evidence"]["skipped"]
                .to_string()
                .contains("round 1 reported a defect at README.md:7"),
            "{step}"
        );
    }
}

#[test]
fn a_later_check_settles_an_earlier_reviewers_finding() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "documentation", &["checks::smoke"]);
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Held);
    f.reviewer("muse", "documentation", "pass");
    let check = f.check();
    // Only the toolchain is new, so the reviewer's own proposal must run.
    let review = f.run(false, &check[2..]);
    assert_eq!(f.latest().state, assessment::State::Complete, "{review}");
    assert_eq!(review["outcome"]["verdict"], "pass", "{review}");
    assert!(
        review["evidence"]["checks"]
            .to_string()
            .contains("checks::smoke"),
        "{review}"
    );
}

#[test]
fn a_fix_ends_when_its_pr_closed_between_passes() {
    // In the last case the PR was reopened after the listing.
    for (dry_run, state) in [(false, "CLOSED"), (true, "CLOSED"), (false, "OPEN")] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        f.full(true, &["--remediate"]);
        assert!(armed(&f));
        let view = fs::read_to_string(f.bin.join("view")).unwrap();
        fs::write(
            f.bin.join("view"),
            view.replace(r#""state":"OPEN""#, &format!(r#""state":"{state}""#)),
        )
        .unwrap();
        fs::write(f.bin.join("pr"), "[]").unwrap();
        let args: &[&str] = if dry_run {
            &["--remediate", "--dry-run"]
        } else {
            &["--remediate"]
        };
        let step = f.full(true, args);
        let ended = !dry_run && state == "CLOSED";
        assert_eq!(armed(&f), !ended, "{step}");
        assert_eq!(step["remediation"]["arm"] == "withdrawn", ended, "{step}");
    }
}

#[test]
fn a_pr_that_ends_between_the_guards_two_reads_is_still_recorded() {
    for (state, outcome, base_fetched) in [
        ("CLOSED", "held", true),
        ("MERGED", "already_merged", true),
        ("MERGED", "already_merged", false),
    ] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        f.full(true, &["--remediate"]);
        assert!(armed(&f));
        for name in ["view", "snapshot"] {
            let open = fs::read_to_string(f.bin.join(name)).unwrap();
            fs::write(
                f.bin.join(format!("ended_{name}")),
                open.replace(r#""state":"OPEN""#, &format!(r#""state":"{state}""#)),
            )
            .unwrap();
        }
        if !base_fetched {
            let path = f.bin.join("ended_snapshot");
            let mut body: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] =
                json!("a".repeat(40));
            fs::write(&path, body.to_string()).unwrap();
        }
        // The first read still says OPEN, and everything after it does not.
        stub_pr_view(
            &f,
            r#"cat "$FIX/view"; cat "$FIX/ended_view" > "$FIX/view"; cat "$FIX/ended_snapshot" > "$FIX/snapshot"; exit 0"#,
        );
        let step = f.full(true, &["--merge"]);
        assert_eq!(step["merge"]["outcome"], outcome, "{step}");
        assert!(!armed(&f), "{step}");
        assert_eq!(step["cleanup"].is_object(), state == "MERGED", "{step}");
    }
}

#[test]
fn landing_another_commit_keeps_the_worktree_and_records_no_gate() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let mut view: Value =
        serde_json::from_str(&fs::read_to_string(f.bin.join("view")).unwrap()).unwrap();
    view["state"] = json!("MERGED");
    view["headRefOid"] = json!("d".repeat(40));
    fs::write(f.bin.join("view"), view.to_string()).unwrap();
    let step = f.full(true, &["--merge", "--remediate"]);
    assert_eq!(step["merge"]["outcome"], "already_merged", "{step}");
    assert_eq!(step["merge"]["rehearsed"], false, "{step}");
    assert!(step["cleanup"].is_null(), "{step}");
    assert!(worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)).is_dir());
    let merges =
        ironmem::autopilot::merge::merges_for_issue(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap();
    assert!(!merges.last().unwrap().gate_green, "{merges:?}");
}

#[test]
fn a_newer_review_of_the_same_commit_replaces_or_ends_the_fix() {
    for verdict in ["needs_changes", "pass"] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        f.full(true, &["--remediate"]);
        let fix =
            || remediate::active_remediation(&f.database(), &IssueRef::new(REPO, 17)).unwrap();
        let first = fix().unwrap();
        snapshot_with_new_base(&f);
        f.reviewer("muse", "documentation", verdict);
        let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
        executable(
            &f.bin.join("muse"),
            &muse.replace("muse independent", "a different defect"),
        );
        let step = f.full(true, &["--remediate"]);
        if verdict == "pass" {
            assert_eq!(step["remediation"]["arm"], "withdrawn", "{step}");
            assert!(fix().is_none());
        } else {
            assert_eq!(step["remediation"]["arm"], "refreshed", "{step}");
            let fix = fix().unwrap();
            assert!(fix.findings.unwrap().contains("a different defect"));
            assert_eq!(fix.armed_at, first.armed_at);
        }
    }
}

#[test]
fn a_paid_review_is_reported_when_the_write_after_its_vote_fails() {
    let f = Fixture::new("README.md");
    sql(
        &f,
        "CREATE TRIGGER no_bookkeeping BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%assessment:v1:review:%'
          AND NEW.content LIKE '%required_roles%'
          AND NEW.content NOT LIKE '%active_batch%'
         BEGIN SELECT RAISE(ABORT, 'bookkeeping failed'); END;",
    );
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"]
            .to_string()
            .contains("bookkeeping failed"),
        "{result}"
    );
    let review = &result["advanced"][0]["review"];
    assert_eq!(review["dispatched"], true, "{result}");
    assert_eq!(review["retry"]["reason"], "interrupted", "{result}");
    assert_eq!(
        review["evidence"]["reviewers"][0]["reason"], "muse independent",
        "{result}"
    );
}

#[test]
fn a_base_that_keeps_moving_is_handed_to_a_human() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "pass");
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    for round in 1..=3 {
        executable(&f.bin.join("muse"), &muse);
        move_base_during_review(&f);
        let out = f.command(true, &["--merge", "--json"]).output().unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(f.latest().round, round, "{result}");
        let retried = result["advanced"][0]["review"]["retry"]["reason"] == "base_moved";
        assert_eq!(retried, round < 3, "{result}");
        assert_eq!(f.bin.join("blocked").exists(), round == 3, "{result}");
    }
    assert_eq!(f.latest().state, assessment::State::Held);
    // Once a person requeues it, the count starts again.
    fs::remove_file(f.bin.join("blocked")).unwrap();
    executable(&f.bin.join("muse"), &muse);
    move_base_during_review(&f);
    let result = advance_with_problems(&f, &["--merge"]);
    assert_eq!(
        result["advanced"][0]["review"]["retry"]["reason"], "base_moved",
        "{result}"
    );
}

#[test]
fn no_second_reviewer_is_paid_once_the_pr_has_moved() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "pass");
    move_base_during_review(&f);
    let out = f.command(false, &["--json"]).output().unwrap();
    assert!(!out.status.success());
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "base_moved", "{review}");
    assert_eq!(f.log(), "muse\n");
}

#[test]
fn a_pr_that_changes_just_before_the_merge_stops_it() {
    for change in ["base", "issue", "closed", "unreadable"] {
        let f = Fixture::new("README.md");
        f.run(false, &[]);
        let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
        let after = match change {
            "base" => {
                snapshot_with_new_base(&f);
                let after = fs::read_to_string(f.bin.join("snapshot")).unwrap();
                fs::write(f.bin.join("snapshot"), &before).unwrap();
                after
            }
            "issue" => before.replace(r#""body":"text""#, r#""body":"other""#),
            "closed" => before.replace("OPEN", "CLOSED"),
            _ => String::new(),
        };
        assert_ne!(before, after);
        fs::write(f.bin.join("new_snapshot"), after).unwrap();
        // Branch protection is the last read before the merge.
        let path = f.bin.join("gh");
        let gh = fs::read_to_string(&path).unwrap();
        let moving = gh.replace(
            r#"*/protection) echo"#,
            r#"*/protection) cat "$FIX/new_snapshot" > "$FIX/snapshot"; echo"#,
        );
        assert_ne!(gh, moving);
        executable(&path, &moving);
        let result = advance_with_problems(&f, &["--merge"]);
        let problems = result["problems"].to_string();
        let expected = match change {
            "base" | "issue" => "changed just before the merge",
            "closed" => "no longer open",
            _ => "GitHub snapshot",
        };
        assert!(problems.contains(expected), "{change}: {result}");
        assert!(!fs::read_to_string(f.bin.join("gh.log"))
            .unwrap()
            .contains("pr merge"));
        assert!(!f.bin.join("blocked").exists(), "{change}");
    }
}

#[test]
fn a_review_repeated_only_for_a_new_base_is_one_round() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let args = ["--remediate", "--max-review-rounds", "2"];
    f.full(true, &args);
    snapshot_with_new_base(&f);
    let step = f.full(true, &args);
    assert_eq!(f.latest().round, 2);
    assert_eq!(step["remediation"]["arm"], "already_armed", "{step}");
    // A new commit is a new round.
    f.reviewer("claude", "documentation", "needs_changes");
    f.push("more.md", "main");
    let check = f.check();
    let mut args = args.to_vec();
    args.extend(check);
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "round_limit_reached", "{step}");
}

#[test]
fn a_fix_is_withdrawn_when_the_issue_changes_before_the_merge_guard() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let edited = fs::read_to_string(f.bin.join("snapshot"))
        .unwrap()
        .replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    stub_pr_view(
        &f,
        r#"if [ -e "$FIX/viewed" ]; then cat "$FIX/edited" > "$FIX/snapshot"; fi; touch "$FIX/viewed""#,
    );
    let step = f.full(true, &["--merge", "--remediate"]);
    assert_eq!(step["merge"]["hold"], "missing_evidence", "{step}");
    assert_eq!(step["remediation"]["arm"], "withdrawn", "{step}");
    assert!(!armed(&f));
}

#[test]
fn an_earlier_fix_survives_when_an_open_pr_changes() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let args = ["--merge", "--remediate"];
    f.full(true, &args);
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    let mut changed: Value = serde_json::from_str(&view).unwrap();
    changed["headRefOid"] = json!("d".repeat(40));
    fs::write(f.bin.join("later_view"), changed.to_string()).unwrap();
    stub_pr_view(
        &f,
        r#"if [ -e "$FIX/viewed" ]; then cat "$FIX/later_view" > "$FIX/view"; fi; touch "$FIX/viewed""#,
    );
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "already_armed", "{step}");
    assert!(armed(&f), "{step}");
}

#[test]
fn a_retired_round_with_a_vote_is_quoted_and_never_merged_on() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    move_base_during_review(&f);
    f.command(false, &[]).output().unwrap();
    let stale = f.latest();
    assert_eq!(stale.state, assessment::State::Incomplete);
    assessment::settle(
        &f.database(),
        &stale,
        assessment::State::Held,
        "superseded snapshot".into(),
    )
    .unwrap();
    let out = f.merge_output(&[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("set aside before it finished"));
    assert!(!f.bin.join("blocked").exists());
    f.reviewer("muse", "documentation", "pass");
    capture_muse_prompt(&f);
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("retry.prompt")).unwrap();
    assert!(prompt.contains("muse independent"), "{prompt}");
}

#[test]
fn a_hosted_objection_prints_one_reason_line() {
    let f = Fixture::new("README.md");
    install_hosted_findings(&f);
    let out = f
        .command(true, &["--reviewer", "codex-github"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.matches("review reason: ").count(), 1, "{text}");
}

#[test]
fn reported_risk_outlives_a_change_of_review_settings() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "security", "pass");
    f.run(false, &[]);
    f.reviewer("muse", "documentation", "pass");
    for timeout in ["1100", "1000"] {
        f.run(false, &["--verification-timeout-secs", timeout]);
        assert_eq!(f.latest().tier, Tier::Deep);
    }
    // A deeper floor the operator set is theirs to lower again.
    let f = Fixture::new("README.md");
    f.run(false, &["--minimum-tier", "deep"]);
    f.run(false, &[]);
    assert_eq!(f.latest().tier, Tier::Standard);
}

#[test]
fn a_verdict_never_counts_once_the_pr_has_changed() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let edited = fs::read_to_string(f.bin.join("snapshot"))
        .unwrap()
        .replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &format!("{muse}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    let review = f.run(false, &["--gate-green"]);
    assert!(review["outcome"]["verdict"].is_null(), "{review}");
    assert_eq!(review["decision"]["decision"], "hold_for_human", "{review}");
    assert_eq!(
        review["evidence"]["reviewers"][0]["reason"], "muse independent",
        "{review}"
    );
    assert_eq!(f.latest().state, assessment::State::Held);
    assert!(
        remediate::review_rounds(&f.database(), &IssueRef::new(REPO, 17), 42)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_refreshed_fix_is_withdrawn_when_the_guard_cannot_confirm_it() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.full(true, &["--remediate"]);
    snapshot_with_new_base(&f);
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &muse.replace("muse independent", "a different defect"),
    );
    let current = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    snapshot_with_new_base(&f);
    fs::rename(f.bin.join("snapshot"), f.bin.join("moved")).unwrap();
    fs::write(f.bin.join("snapshot"), current).unwrap();
    // Arming reads the PR first, then the guard does.
    stub_pr_view(
        &f,
        r#"if [ -e "$FIX/viewed" ]; then cat "$FIX/moved" > "$FIX/snapshot"; fi; touch "$FIX/viewed""#,
    );
    let result = advance_with_problems(&f, &["--merge", "--remediate"]);
    assert_eq!(
        result["advanced"][0]["remediation"]["arm"], "withdrawn",
        "{result}"
    );
    assert!(!armed(&f));
}

#[test]
fn a_deep_batch_stops_when_the_pr_moves_under_its_first_reviewer() {
    let f = Fixture::new("billing.rs");
    let current = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    snapshot_with_new_base(&f);
    fs::rename(f.bin.join("snapshot"), f.bin.join("moved")).unwrap();
    fs::write(f.bin.join("snapshot"), current).unwrap();
    let path = f.bin.join("claude");
    let claude = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &format!("{claude}cat \"$dir/moved\" > \"$dir/snapshot\"\n"),
    );
    let out = f.command(false, &["--json"]).output().unwrap();
    assert!(!out.status.success());
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "base_moved", "{review}");
    assert_eq!(
        review["evidence"]["reviewers"][0]["reason"], "claude independent",
        "{review}"
    );
    assert_eq!(f.log(), "claude\n");
}

#[test]
fn a_paid_vote_is_reported_when_its_charge_cannot_be_settled() {
    let f = Fixture::new("README.md");
    sql(
        &f,
        "CREATE TRIGGER no_charge BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%review_debits%' AND NEW.content LIKE '%\"settled\"%'
         BEGIN SELECT RAISE(ABORT, 'charge write failed'); END;",
    );
    let out = f.command(false, &["--json"]).output().unwrap();
    assert!(!out.status.success());
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "vote_not_saved", "{review}");
    assert_eq!(
        review["evidence"]["reviewers"][0]["reason"], "muse independent",
        "{review}"
    );
}

#[test]
fn a_standalone_merge_records_no_gate_for_another_commit() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let mut landed: Value =
        serde_json::from_str(&fs::read_to_string(f.bin.join("view")).unwrap()).unwrap();
    landed["state"] = json!("MERGED");
    landed["headRefOid"] = json!("d".repeat(40));
    fs::write(f.bin.join("landed"), landed.to_string()).unwrap();
    let path = f.bin.join("gh");
    let gh = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &gh.replace(
            r#""pr view") cat"#,
            "\"pr merge\") cat \"$FIX/landed\" > \"$FIX/view\"; exit 1;;\n  \"pr view\") cat",
        ),
    );
    let merge = f.merge(&[]);
    assert_eq!(merge["outcome"], "already_merged", "{merge}");
    let merges =
        ironmem::autopilot::merge::merges_for_issue(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap();
    assert!(!merges.last().unwrap().gate_green, "{merges:?}");
    assert!(merge["evidence"].is_null(), "{merge}");
}

#[test]
fn an_old_base_repeat_does_not_hide_a_newer_round() {
    let f = Fixture::new("README.md");
    let args = ["--remediate", "--max-review-rounds", "2"];
    let edit = |body: &str| {
        let path = f.bin.join("snapshot");
        let mut v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        v["data"]["repository"]["issue"]["body"] = json!(body);
        fs::write(path, v.to_string()).unwrap();
    };
    f.reviewer("muse", "documentation", "needs_changes");
    f.full(true, &args);
    snapshot_with_new_base(&f);
    f.full(true, &args);
    edit("second");
    f.reviewer("muse", "documentation", "pass");
    f.full(true, &args);
    f.reviewer("muse", "documentation", "needs_changes");
    edit("third");
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "armed", "{step}");
    edit("fourth");
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "round_limit_reached", "{step}");
}

#[test]
fn resumed_verification_stays_within_the_check_limit() {
    let f = Fixture::new("README.md");
    let names = ["a", "b", "c", "d", "e", "f", "g"].map(|n| format!("checks::{n}"));
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    pass_with_unverified_finding(&f, "documentation", &names);
    f.run(false, &[]);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "documentation", "pass");
    let check = f.check();
    sql(
        &f,
        "CREATE TRIGGER no_check BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%\"verification\"%'
         BEGIN SELECT RAISE(ABORT, 'check write failed'); END;",
    );
    let out = f.command(false, &check[2..]).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(f.latest().required_checks.len(), 5);
    sql(&f, "DROP TRIGGER no_check");
    f.run(false, &check[2..]);
    assert_eq!(f.latest().required_checks.len(), 5);
    assert_eq!(f.latest().state, assessment::State::Held);
}

#[test]
fn a_moving_base_holds_even_with_a_reproduced_defect() {
    let f = Fixture::new("bad.md");
    let mut args = f.check().to_vec();
    args.extend(["--remediate", "--json"]);
    args[1] = r##"{"name":"checks::smoke","file":{"path":"tests/repro.rs","source":"mod checks { #[test] fn smoke() {assert!(std::path::Path::new(\"fix.md\").exists());} }"}}"##;
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    for _ in 1..=3 {
        executable(&f.bin.join("muse"), &muse);
        move_base_during_review(&f);
        // Move it after the check instead, just before the verdict counts.
        let moved = fs::read_to_string(f.bin.join("muse"))
            .unwrap()
            .replace("> \"$dir/snapshot\"", "> \"$dir/next\"");
        executable(&f.bin.join("muse"), &moved);
        let path = f.bin.join("cargo");
        let cargo = fs::read_to_string(&path).unwrap();
        if !cargo.contains("next") {
            let dir = f.bin.display();
            executable(
                &path,
                &cargo.replacen(
                    "#!/bin/sh\n",
                    &format!("#!/bin/sh\ncat \"{dir}/next\" > \"{dir}/snapshot\"\n"),
                    1,
                ),
            );
        }
        f.command(true, &args).output().unwrap();
    }
    let a = f.latest();
    assert_eq!(a.round, 3);
    assert_eq!(a.state, assessment::State::Held);
    assert_eq!(a.decision.as_deref(), Some("Hold"));
    assert!(assessment::check_results(&f.database(), &a.key, 3)
        .unwrap()
        .iter()
        .any(|c| c.verification.outcome == ironmem::autopilot::focused::Outcome::Reproduced));
    assert!(!armed(&f));
}

#[test]
fn an_issue_edited_between_reviewers_three_times_is_handed_to_a_human() {
    let f = Fixture::new("billing.rs");
    for round in 1..=3 {
        let snapshot = fs::read_to_string(f.bin.join("snapshot")).unwrap();
        let mut v: Value = serde_json::from_str(&snapshot).unwrap();
        v["data"]["repository"]["issue"]["body"] = json!(format!("edit {round}"));
        fs::write(f.bin.join("edited"), v.to_string()).unwrap();
        // Deep needs both, so one is still pending after the edit.
        for name in ["muse", "claude"] {
            f.reviewer(name, "security", "pass");
            let path = f.bin.join(name);
            let script = fs::read_to_string(&path).unwrap();
            executable(
                &path,
                &format!("{script}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
            );
        }
        let out = f.command(true, &["--merge", "--json"]).output().unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(f.latest().round, round, "{result}");
        let retried = result["advanced"][0]["review"]["retry"]["reason"] == "pr_changed";
        assert_eq!(retried, round < 3, "{result}");
        assert_eq!(f.latest().reviews.len(), 1, "{result}");
    }
    assert_eq!(f.latest().state, assessment::State::Held);
}

#[test]
fn a_review_without_votes_does_not_end_an_earlier_fix() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.full(true, &["--remediate"]);
    snapshot_with_new_base(&f);
    executable(&f.bin.join("muse"), "#!/bin/sh\nexit 1\n");
    for _ in 0..3 {
        f.full(true, &["--remediate"]);
    }
    assert_eq!(f.latest().state, assessment::State::Held);
    assert!(armed(&f));
}

fn arm_for(f: &Fixture, pr_number: u64) {
    let head = worktree::resolve_commit(
        &worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)),
        "HEAD",
    )
    .unwrap();
    remediate::arm_remediation(
        &f.database(),
        &remediate::ArmRequest {
            issue: &IssueRef::new(REPO, 17),
            pr_number,
            head_sha: &head,
            findings: Some("old finding"),
            attempt_cap: 5,
            max_review_rounds: 3,
        },
    )
    .unwrap();
    assert!(armed(f));
}

#[test]
fn a_fix_for_a_replaced_pr_ends_once_another_is_open() {
    let f = Fixture::new("README.md");
    arm_for(&f, 41);
    let out = f.command(true, &[]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("remediation WITHDRAWN on PR #41"),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!armed(&f));
}

#[test]
fn a_dry_run_leaves_the_fix_of_a_closed_pr_alone() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.full(true, &["--remediate"]);
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "CLOSED")).unwrap();
    let step = f.full(true, &["--merge", "--dry-run"]);
    assert_eq!(step["merge"]["hold"], "pr_not_open", "{step}");
    assert!(armed(&f));
}

#[test]
fn a_landed_deep_pr_ends_its_fix() {
    for write_fails in [false, true] {
        let f = Fixture::new("billing.rs");
        let mut args = f.check().to_vec();
        args.push("--merge");
        assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
        arm_for(&f, 42);
        if write_fails {
            sql(
                &f,
                "CREATE TRIGGER keep_fix BEFORE DELETE ON drawers
                 WHEN OLD.content LIKE '%old finding%'
                 BEGIN SELECT RAISE(ABORT, 'fix delete failed'); END;",
            );
        }
        let view = fs::read_to_string(f.bin.join("view")).unwrap();
        fs::write(f.bin.join("view"), view.replace("OPEN", "MERGED")).unwrap();
        fs::write(f.bin.join("pr"), "[]").unwrap();
        args.push("--json");
        let out = f.command(true, &args).output().unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        let step = &result["advanced"][0];
        assert_eq!(step["merge"]["outcome"], "already_merged", "{result}");
        // Nothing revisits a landed PR, so its clean-up cannot wait.
        assert!(step["cleanup"].is_object(), "{result}");
        assert_eq!(armed(&f), write_fails, "{result}");
        let problems = result["problems"].to_string();
        assert_eq!(problems.contains("still armed"), write_fails, "{result}");
    }
}

#[test]
fn a_finding_that_names_two_checks_needs_both() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "documentation", &["checks::smoke", "checks::other"]);
    let check = f.check();
    // The stub toolchain only knows checks::smoke.
    f.run(false, &check[2..]);
    assert_eq!(f.latest().checks.len(), 2);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "documentation", "pass");
    let step = f.full(true, &["--merge"]);
    assert_held_unmerged(&f, &step);
    assert!(
        step["review"]["evidence"]["skipped"]
            .to_string()
            .contains("round 1 reported a defect at README.md:7"),
        "{step}"
    );
}

#[test]
fn an_old_finding_does_not_turn_a_unanimous_objection_into_a_hold() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "documentation", &["checks::other"]);
    let check = f.check();
    f.run(false, &check[2..]);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "documentation", "needs_changes");
    let review = f.run(false, &check[2..]);
    assert_eq!(review["evidence"]["decision"], "Remediate", "{review}");
}

#[test]
fn a_standalone_merge_asks_to_finish_an_unfinished_review() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "pass");
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    f.run(false, &low);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    let out = f.merge_output(&[]);
    assert!(!out.status.success());
    assert!(!f.bin.join("blocked").exists());
}

#[test]
fn nothing_acts_on_a_review_that_must_run_again() {
    let f = Fixture::new("README.md");
    // The round settles, and then its stored vote cannot be read back.
    sql(
        &f,
        "CREATE TRIGGER lose_vote AFTER INSERT ON drawers
         WHEN NEW.source_file LIKE '%review-report:%'
         BEGIN UPDATE drawers SET content = '{' WHERE content LIKE '%muse independent%'
          AND content LIKE '%\"judgment\"%' AND id <> NEW.id; END;",
    );
    let result = advance_with_problems(&f, &["--merge"]);
    let step = &result["advanced"][0];
    assert_eq!(step["review"]["retry"]["reason"], "interrupted", "{result}");
    assert!(step["merge"].is_null(), "{result}");
    assert!(!f.bin.join("blocked").exists());
}

#[test]
fn a_replaced_prs_fix_ends_even_when_the_new_review_is_deferred() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "pass");
    arm_for(&f, 41);
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    let step = f.full(true, &low);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    assert_eq!(step["remediation"]["arm"], "withdrawn", "{step}");
    assert!(!armed(&f));
}

#[test]
fn a_failed_read_before_arming_does_not_block_the_issue() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    fs::copy(f.bin.join("snapshot"), f.bin.join("saved")).unwrap();
    // Only the snapshot read between the first two PR reads fails.
    stub_pr_view(
        &f,
        r#"if [ -e "$FIX/viewed" ]; then cat "$FIX/saved" > "$FIX/snapshot"; else : > "$FIX/snapshot"; fi; touch "$FIX/viewed""#,
    );
    let args = ["--merge", "--remediate"];
    let result = advance_with_problems(&f, &args);
    assert!(
        result["problems"].to_string().contains("GitHub snapshot"),
        "{result}"
    );
    assert!(result["advanced"][0]["merge"].is_null(), "{result}");
    assert!(!f.bin.join("blocked").exists());
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "armed", "{step}");
}

#[test]
fn a_partial_deep_review_does_not_end_an_earlier_fix() {
    let f = Fixture::new("billing.rs");
    arm_for(&f, 42);
    executable(&f.bin.join("muse"), "#!/bin/sh\nexit 1\n");
    for _ in 0..3 {
        f.full(true, &["--remediate"]);
    }
    assert_eq!(f.latest().state, assessment::State::Held);
    assert_eq!(f.latest().reviews.len(), 1);
    assert!(armed(&f));
}

#[test]
fn a_pr_that_ends_during_its_last_review_gets_no_verdict() {
    let f = Fixture::new("README.md");
    let ended = fs::read_to_string(f.bin.join("snapshot"))
        .unwrap()
        .replace("OPEN", "MERGED");
    fs::write(f.bin.join("ended"), ended).unwrap();
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &format!("{muse}cat \"$dir/ended\" > \"$dir/snapshot\"\n"),
    );
    let out = f
        .command(false, &["--gate-green", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "pr_not_open", "{review}");
    assert_eq!(review["decision"]["decision"], "hold_for_human", "{review}");
}

#[test]
fn a_saved_pass_does_not_make_a_closed_pr_eligible() {
    let f = Fixture::new("README.md");
    f.run(false, &["--gate-green"]);
    let path = f.bin.join("snapshot");
    let closed = fs::read_to_string(&path).unwrap().replace("OPEN", "CLOSED");
    fs::write(&path, closed).unwrap();
    let out = f
        .command(false, &["--gate-green", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "pr_not_open", "{review}");
    assert_eq!(review["decision"]["decision"], "hold_for_human", "{review}");
    assert_eq!(f.latest().state, assessment::State::Complete);
}

#[test]
fn a_defect_reproduced_later_keeps_its_first_description() {
    // The first vote passed the PR or asked for changes.
    for objects in [false, true] {
        let f = Fixture::new("bad.md");
        pass_with_unverified_finding(&f, "documentation", &["checks::smoke"]);
        if objects {
            let path = f.bin.join("muse");
            let muse = fs::read_to_string(&path).unwrap();
            let objection = muse.replace(
                r#"\"verdict\":\"pass\""#,
                r#"\"verdict\":\"needs_changes\""#,
            );
            assert_ne!(muse, objection);
            executable(&path, &objection);
        }
        f.run(false, &[]);
        if objects {
            snapshot_with_new_base(&f);
        } else {
            assert_eq!(f.latest().state, assessment::State::Held);
        }
        f.reviewer("muse", "documentation", "pass");
        let mut args = f.check().to_vec();
        args.push("--remediate");
        args[1] = r##"{"name":"checks::smoke","file":{"path":"tests/repro.rs","source":"mod checks { #[test] fn smoke() {assert!(std::path::Path::new(\"fix.md\").exists());} }"}}"##;
        let step = f.full(true, &args);
        assert_eq!(step["remediation"]["arm"], "armed", "{step}");
        let fix = remediate::active_remediation(&f.database(), &IssueRef::new(REPO, 17))
            .unwrap()
            .unwrap();
        let findings = fix.findings.unwrap();
        for item in ["README.md:7", "one day", "zero days"] {
            assert!(findings.contains(item), "missing {item}");
        }
    }
}

#[test]
fn lead_does_not_print_stored_record_contents() {
    let f = Fixture::new("README.md");
    f.check();
    sql(
        &f,
        "UPDATE drawers SET content = replace(content, '\"success\"', '\"private-text\"')
         WHERE content LIKE '%best_verdict%';",
    );
    let out = ironmem()
        .args(["autopilot", "lead", "--dry-run", "--repo"])
        .arg(format!("{REPO}={}", f.repo.display()))
        .arg("--worktree-root")
        .arg(&f.trees)
        .arg("--db")
        .arg(&f.db)
        .env("PATH", isolated_path(&f.bin))
        .env("FIX", &f.bin)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("invalid stored record JSON"), "{text}");
    assert!(!text.contains("private-text"), "{text}");
}

#[test]
fn an_outdated_review_still_raises_the_next_tier() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "security", "needs_changes");
    let edited = fs::read_to_string(f.bin.join("snapshot"))
        .unwrap()
        .replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    let path = f.bin.join("claude");
    let claude = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &format!("{claude}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    let review = f.run(false, &[]);
    assert!(review["outcome"]["verdict"].is_null(), "{review}");
    assert_eq!(f.latest().state, assessment::State::Held);
    // The push also restores the first issue text.
    f.push("more.md", "main");
    f.reviewer("claude", "documentation", "pass");
    f.reviewer("muse", "documentation", "pass");
    f.run(false, &[]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().tier, Tier::Deep);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("muse independent"), "{prompt}");
}

#[test]
fn a_change_that_is_undone_gets_a_fresh_review() {
    let f = Fixture::new("README.md");
    let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    let edited = before.replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &format!("{muse}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Held);
    fs::write(f.bin.join("snapshot"), before).unwrap();
    executable(&path, &muse);
    let review = f.run(false, &[]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(review["outcome"]["verdict"], "pass", "{review}");
}

#[test]
fn an_unavailable_reviewer_is_not_a_changed_pr() {
    let f = Fixture::new("billing.rs");
    // One vote, and a second reviewer that never answers.
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    for _ in 0..2 {
        executable(&f.bin.join("muse"), "#!/bin/sh\nexit 1\n");
        for _ in 0..3 {
            f.run(false, &[]);
        }
        assert_eq!(f.latest().state, assessment::State::Held);
        snapshot_with_new_base(&f);
    }
    executable(&f.bin.join("muse"), &muse);
    move_base_during_review(&f);
    let out = f.command(false, &["--json"]).output().unwrap();
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "base_moved", "{review}");
}

#[test]
fn a_refreshed_fix_keeps_the_issue_in_the_queue() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let args = ["--merge", "--remediate"];
    f.full(true, &args);
    snapshot_with_new_base(&f);
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &muse.replace("muse independent", "a different defect"),
    );
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "refreshed", "{step}");
    assert_eq!(step["merge"]["rehearsed"], true, "{step}");
    assert!(!f.bin.join("blocked").exists());
    assert!(armed(&f));
}

#[test]
fn a_split_vote_does_not_end_an_earlier_fix() {
    let f = Fixture::new("billing.rs");
    arm_for(&f, 42);
    f.reviewer("muse", "logic", "needs_changes");
    let step = f.full(true, &f.check());
    assert_eq!(step["merge"]["hold"], "reviewers_disagree", "{step}");
    assert!(armed(&f));
}

#[test]
fn a_pr_that_ends_between_reviewers_is_recorded_without_paying_for_another() {
    for (state, outcome) in [("MERGED", "already_merged"), ("CLOSED", "held")] {
        let f = Fixture::new("billing.rs");
        for name in ["view", "snapshot"] {
            let open = fs::read_to_string(f.bin.join(name)).unwrap();
            fs::write(
                f.bin.join(format!("ended_{name}")),
                open.replace("OPEN", state),
            )
            .unwrap();
        }
        let path = f.bin.join("claude");
        let claude = fs::read_to_string(&path).unwrap();
        executable(
            &path,
            &format!(
                "{claude}for n in view snapshot; do cat \"$dir/ended_$n\" > \"$dir/$n\"; done\n"
            ),
        );
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.log(), "claude\n");
        assert_eq!(step["review"]["retry"]["reason"], "pr_not_open", "{step}");
        assert_eq!(step["merge"]["outcome"], outcome, "{step}");
    }
}

#[test]
fn the_text_output_has_the_reason_of_a_vote_that_was_not_saved() {
    let f = Fixture::new("billing.rs");
    f.reviewer("muse", "documentation", "needs_changes");
    sql(
        &f,
        "CREATE TRIGGER reject_muse BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%muse independent%'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    );
    let out = f.command(false, &[]).output().unwrap();
    assert!(!out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("muse independent"), "{text}");
}

#[test]
fn an_unsaved_hosted_vote_is_reported_with_its_verdict() {
    let f = Fixture::new("README.md");
    install_hosted_findings(&f);
    sql(
        &f,
        "CREATE TRIGGER no_hosted BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%\"hosted\":{%'
         BEGIN SELECT RAISE(ABORT, 'hosted write failed'); END;",
    );
    let out = f
        .command(false, &["--reviewer", "codex-github", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let review: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["retry"]["reason"], "vote_not_saved", "{review}");
    assert_eq!(review["dispatched"], true);
    let text = review.to_string();
    assert!(
        text.contains("hosted Codex vote (NeedsChanges) was not saved")
            && text.contains("Incorrect count"),
        "{text}"
    );
}

#[test]
fn hidden_characters_never_reach_storage_or_split_a_secret() {
    let f = Fixture::new("README.md");
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    // Assembled here so that no scanner mistakes it for a real key.
    let secret = format!(
        "ghp_{}\u{200b}{}",
        "a1B2c3D4e5F6g7H8i9", "J0k1L2m3N4o5P6q7R8"
    );
    executable(
        &path,
        &muse.replace(
            "muse independent",
            &format!("key {secret}\u{e0041} x\u{200b}Bearer abcdefgh1234 end"),
        ),
    );
    let review = f.run(false, &[]).to_string();
    assert!(
        review.contains("key ") && review.contains(" end"),
        "{review}"
    );
    assert!(!review.contains("J0k1L2m3N4o5P6q7R8"), "{review}");
    assert!(!review.contains('\u{e0041}') && !review.contains('\u{200b}'));
    assert!(!review.contains("abcdefgh1234"), "{review}");
    // What is stored too, not only what is printed.
    for hidden in [
        "J0k1L2m3N4o5P6q7R8",
        "abcdefgh1234",
        "\u{e0041}",
        "\u{200b}",
    ] {
        assert_eq!(drawers_with(&f, hidden), 0);
    }
    assert_ne!(drawers_with(&f, " end"), 0);
}

fn drawers_with(f: &Fixture, text: &str) -> i64 {
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM drawers WHERE instr(content, ?1)",
            [text],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_finding_stored_with_a_credential_is_scrubbed_before_it_is_reported() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "documentation", &[]);
    f.run(false, &[]);
    // An earlier version did not know a quoted key.
    let stored = ["{\\\"pass", "word\\\":\\\"abcdefgh\\\"}"].concat();
    sql(
        &f,
        &format!("UPDATE drawers SET content = replace(content, 'zero days', '{stored}');"),
    );
    assert_ne!(drawers_with(&f, "abcdefgh"), 0);
    let step = f.full(true, &["--merge"]).to_string();
    assert!(step.contains("one day"), "{step}");
    assert!(!step.contains("abcdefgh"), "{step}");
}

#[test]
fn an_old_hold_with_a_credential_is_scrubbed_when_the_pr_lands() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    let held = f.full(true, &args);
    assert_eq!(held["merge"]["hold"], "deep_human_required", "{held}");
    // An earlier version did not know a quoted key.
    let stored = ["{\\\"pass", "word\\\":\\\"abcdefgh\\\"}"].concat();
    sql(
        &f,
        &format!("UPDATE drawers SET content = replace(content, 'muse independent', '{stored}');"),
    );
    let before = drawers_with(&f, "abcdefgh");
    assert_ne!(before, 0);
    let path = f.bin.join("view");
    let merged = fs::read_to_string(&path).unwrap().replace("OPEN", "MERGED");
    fs::write(&path, merged).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    let landed = f.full(true, &args);
    assert_eq!(landed["merge"]["outcome"], "already_merged");
    // Case names only, because a failure must not print the credential.
    assert!(!landed.to_string().contains("abcdefgh"), "report");
    assert_eq!(drawers_with(&f, "abcdefgh"), before, "new record");
}

#[test]
fn no_pr_is_opened_for_an_issue_taken_back_during_the_pass() {
    let f = Fixture::new("README.md");
    fs::write(f.bin.join("pr"), "[]").unwrap();
    fs::write(f.bin.join("view"), "").unwrap();
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let raced = gh.replace(
        r#"*) cat "$FIX/pr";; esac;;"#,
        r#"*) cat "$FIX/pr"; touch "$FIX/blocked";; esac;;"#,
    );
    assert_ne!(gh, raced);
    executable(&f.bin.join("gh"), &raced);
    let result = advance_with_problems(&f, &[]);
    assert!(
        result["problems"].to_string().contains("no longer queued"),
        "{result}"
    );
    let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(!calls.contains("pr create"), "{calls}");
}

#[test]
fn a_check_name_that_mentions_a_token_does_not_break_the_hold() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "documentation", &["auth::refresh_token::expires"]);
    let step = f.full(true, &["--merge"]);
    assert_held_unmerged(&f, &step);
}

const REPRO: &str = r##"{"name":"checks::smoke","file":{"path":"tests/repro.rs","source":"mod checks { #[test] fn smoke() {assert!(std::path::Path::new(\"fix.md\").exists());} }"}}"##;

/// The check arguments of `Fixture::check`, with a test that fails on bad.md.
fn repro_args(f: &Fixture) -> Vec<&'static str> {
    let toolchain = f.check()[3].to_owned();
    vec![
        "--focused-check",
        REPRO,
        "--toolchain-bin",
        Box::leak(toolchain.into_boxed_str()),
    ]
}

#[test]
fn a_reproduction_that_could_not_be_saved_still_holds() {
    for base_moves in [false, true] {
        let f = Fixture::new("bad.md");
        let mut args = repro_args(&f);
        args.push("--merge");
        arm_for(&f, 42);
        sql(
            &f,
            "CREATE TRIGGER reject_check BEFORE INSERT ON drawers
             WHEN json_extract(NEW.content, '$.verification') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'check record failed'); END;",
        );
        let first = advance_with_problems(&f, &args);
        assert!(
            first["problems"]
                .to_string()
                .contains("could not save a reproduction by checks::smoke"),
            "{first}"
        );
        assert!(!f.bin.join("blocked").exists());
        sql(&f, "DROP TRIGGER reject_check");
        // An intermittent defect: from now on the check passes.
        let cargo = fs::read_to_string(f.bin.join("cargo")).unwrap();
        executable(
            &f.bin.join("cargo"),
            &cargo.replace("[ ! -e fix.md ]", "false"),
        );
        if base_moves {
            snapshot_with_new_base(&f);
        }
        let step = f.full(true, &args);
        assert_held_unmerged(&f, &step);
        assert!(
            step["review"]["evidence"]["skipped"]
                .to_string()
                .contains("no saved result from a run of checks::smoke"),
            "{step}"
        );
        assert_eq!(f.log(), "muse\n");
        assert!(armed(&f));
    }
}

#[test]
fn a_vote_that_could_not_be_saved_holds_after_the_base_moves() {
    for settled_first in [false, true] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        sql(
            &f,
            "CREATE TRIGGER no_vote BEFORE INSERT ON drawers
         WHEN NEW.content LIKE '%muse independent%'
         BEGIN SELECT RAISE(ABORT, 'vote write failed'); END;",
        );
        let first = advance_with_problems(&f, &["--merge"]);
        assert_eq!(
            first["advanced"][0]["review"]["retry"]["reason"], "vote_not_saved",
            "{first}"
        );
        sql(&f, "DROP TRIGGER no_vote");
        f.reviewer("muse", "documentation", "pass");
        if settled_first {
            // Only a rehearsed hold, so nobody was told.
            f.full(true, &[]);
            assert_eq!(f.latest().state, assessment::State::Held);
        }
        snapshot_with_new_base(&f);
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.latest().round, 2);
        assert_held_unmerged(&f, &step);
    }
}

#[test]
fn a_hidden_character_cannot_split_a_secret_in_a_hosted_comment() {
    let f = Fixture::new("README.md");
    install_hosted_findings(&f);
    for entry in fs::read_dir(&f.bin).unwrap() {
        let path = entry.unwrap().path();
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if text.contains("Incorrect count") {
            // Written in place, which keeps the stub executable.
            fs::write(
                &path,
                text.replace(
                    "Incorrect count",
                    "Incorrect count Bea\u{200b}rer abcdefgh1234",
                ),
            )
            .unwrap();
        }
    }
    let review = f.run(false, &["--reviewer", "codex-github"]).to_string();
    assert!(review.contains("Incorrect count"), "{review}");
    assert!(!review.contains("abcdefgh1234"), "{review}");
}

#[test]
fn an_outdated_follow_up_is_never_posted() {
    let f = Fixture::new("README.md");
    let reply = json!({"verdict":"pass","risk_class":"documentation","reason":"fine","findings":[
        {"category":"other","location":"README.md:7","expected":"a clearer name",
         "observed":"rename x","reproduction_steps":["read the line"],"proposed_checks":[]}]});
    let event =
        json!({"payload":{"kind":"run_terminal","terminal":"completed","text":reply.to_string()}});
    let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    fs::write(
        f.bin.join("edited"),
        before.replace(r#""body":"text""#, r#""body":"other""#),
    )
    .unwrap();
    executable(
        &f.bin.join("muse"),
        &format!("#!/bin/sh\ndir=$(dirname \"$0\")\necho '{event}'\ncat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    f.full(true, &[]);
    assert_eq!(f.latest().state, assessment::State::Held);
    f.reviewer("muse", "documentation", "pass");
    f.full(true, &[]);
    assert_eq!(f.latest().round, 2);
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr comment"));
}

#[test]
fn a_closed_deep_pr_ends_its_fix() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    arm_for(&f, 42);
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "CLOSED")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    f.full(true, &args);
    assert!(!armed(&f));
}

#[test]
fn a_review_that_must_run_again_does_not_end_a_fix() {
    let f = Fixture::new("README.md");
    arm_for(&f, 42);
    // The round settles, and then its report cannot be read back.
    sql(
        &f,
        "CREATE TRIGGER lose_vote AFTER INSERT ON drawers
         WHEN NEW.source_file LIKE '%review-report:%'
         BEGIN UPDATE drawers SET content = '{' WHERE content LIKE '%muse independent%'
          AND content LIKE '%\"judgment\"%' AND id <> NEW.id; END;",
    );
    let result = advance_with_problems(&f, &["--merge"]);
    assert_eq!(
        result["advanced"][0]["review"]["retry"]["reason"], "interrupted",
        "{result}"
    );
    assert!(armed(&f));
}

#[test]
fn a_fix_for_a_reproduced_defect_survives_a_later_clean_vote() {
    let f = Fixture::new("bad.md");
    let mut args = repro_args(&f);
    args.push("--remediate");
    assert_eq!(f.full(true, &args)["remediation"]["arm"], "armed");
    // The base moves and the replay can no longer decide.
    snapshot_with_new_base(&f);
    executable(&f.bin.join("cargo"), "#!/bin/sh\nexit 1\n");
    let step = f.full(true, &args);
    assert_eq!(f.latest().round, 2, "{step}");
    assert!(armed(&f), "{step}");
}

#[test]
fn a_defect_that_survives_its_fix_keeps_its_first_description() {
    let f = Fixture::new("bad.md");
    pass_with_unverified_finding(&f, "documentation", &["checks::smoke"]);
    f.run(false, &[]);
    f.reviewer("muse", "documentation", "pass");
    let mut args = repro_args(&f);
    args.push("--remediate");
    assert_eq!(f.full(true, &args)["remediation"]["arm"], "armed");
    f.push("more.md", "main");
    let step = f.full(true, &args);
    assert_eq!(step["remediation"]["arm"], "armed", "{step}");
    let fix = remediate::active_remediation(&f.database(), &IssueRef::new(REPO, 17))
        .unwrap()
        .unwrap();
    let findings = fix.findings.unwrap();
    for item in ["README.md:7", "one day", "zero days", "cross midnight"] {
        assert!(findings.contains(item), "missing {item}");
    }
}

#[test]
fn an_unreadable_fix_does_not_stop_a_review() {
    let f = Fixture::new("README.md");
    arm_for(&f, 42);
    sql(
        &f,
        "UPDATE drawers SET content = '{' WHERE content LIKE '%old finding%'",
    );
    let result = advance_with_problems(&f, &["--merge", "--remediate"]);
    let step = &result["advanced"][0];
    assert_eq!(step["review"]["outcome"]["verdict"], "pass", "{result}");
    assert_eq!(step["merge"]["outcome"], "merged", "{result}");
    assert!(result["problems"].to_string().contains("read the fix"));
}

#[test]
fn an_unverified_objection_holds_a_later_pass_of_the_same_commit() {
    for pushed in [false, true] {
        let f = Fixture::new("README.md");
        pass_with_unverified_finding(&f, "documentation", &[]);
        let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
        let objection = muse.replace(
            r#"\"verdict\":\"pass\""#,
            r#"\"verdict\":\"needs_changes\""#,
        );
        assert_ne!(muse, objection);
        executable(&f.bin.join("muse"), &objection);
        let step = f.full(true, &["--merge", "--remediate"]);
        assert_eq!(step["remediation"]["arm"], "armed", "{step}");
        // Then the base moves or the head does, and the next reviewer passes.
        if pushed {
            let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
            fs::write(path.join("README.md"), "another text\n").unwrap();
            git(&path, &["commit", "-qam", "update"]);
            f.publish("main");
        } else {
            move_base_during_review(&f);
            fs::copy(f.bin.join("new_snapshot"), f.bin.join("snapshot")).unwrap();
        }
        f.reviewer("muse", "documentation", "pass");
        f.full(true, &["--merge", "--remediate"]);
        let held = f.latest().state == assessment::State::Held;
        assert_eq!(held, !pushed, "{:?}", f.latest());
    }
}

#[test]
fn a_pr_reopened_during_the_merge_guard_is_not_held_as_closed() {
    let f = Fixture::new("README.md");
    f.full(true, &[]);
    let open = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("reopened"), &open).unwrap();
    fs::write(f.bin.join("view"), open.replace("OPEN", "CLOSED")).unwrap();
    // The guard reads it as closed. Then a person reopens it.
    stub_pr_view(
        &f,
        r#"cat "$FIX/view"; cp "$FIX/reopened" "$FIX/view"; exit 0"#,
    );
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"].to_string().contains("was reopened"),
        "{result}"
    );
    assert!(!f.bin.join("blocked").exists());
}

#[test]
fn a_pr_reopened_during_its_review_is_reviewed_again() {
    let f = Fixture::new("billing.rs");
    let open = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    fs::write(f.bin.join("snap_open"), &open).unwrap();
    fs::write(f.bin.join("snap_closed"), open.replace("OPEN", "CLOSED")).unwrap();
    let path = f.bin.join("claude");
    let claude = fs::read_to_string(&path).unwrap();
    executable(
        &path,
        &format!("{claude}cat \"$dir/snap_closed\" > \"$dir/snapshot\"\n"),
    );
    // Reopened before the merge guard reads it.
    stub_pr_view(&f, r#"cat "$FIX/snap_open" > "$FIX/snapshot""#);
    let result = advance_with_problems(&f, &["--merge"]);
    assert_eq!(
        result["advanced"][0]["review"]["retry"]["reason"], "pr_not_open",
        "{result}"
    );
    assert!(!f.bin.join("blocked").exists(), "{result}");
    executable(&path, &claude);
    let step = f.full(true, &["--merge"]);
    assert_eq!(f.log(), "claude\nmuse\n");
    assert_eq!(f.latest().state, assessment::State::Held, "{step}");
    assert_eq!(f.latest().round, 1);
}

#[test]
fn a_landing_without_an_assessment_records_no_green_gate() {
    let f = Fixture::new("README.md");
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "MERGED")).unwrap();
    assert_eq!(f.merge(&[])["outcome"], "already_merged");
    let issue = IssueRef::new(REPO, 17);
    let records = ironmem::autopilot::merge::merges_for_issue(&f.database(), &issue).unwrap();
    assert!(!records.last().unwrap().gate_green);
}

#[test]
fn a_review_that_was_set_aside_does_not_clear_a_reproduction() {
    let f = Fixture::new("bad.md");
    let args = repro_args(&f);
    f.run(false, &args);
    assert_eq!(f.latest().checks.len(), 1);
    // The next head fixes it, but the issue is edited during that review.
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    f.push("fix.md", "main");
    let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    let edited = before.replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    // Two files are over the Standard size limit, so Opus reviews them.
    let claude = fs::read_to_string(f.bin.join("claude")).unwrap();
    executable(
        &f.bin.join("claude"),
        &format!("{claude}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    let review = f.run(false, &args[2..]);
    assert_eq!(
        f.latest().state,
        assessment::State::Held,
        "{} {review}",
        f.log()
    );
    let checks = assessment::check_results(&f.database(), &f.latest().key, 2).unwrap();
    assert_eq!(
        checks[0].verification.outcome,
        ironmem::autopilot::focused::Outcome::NotReproduced
    );
    // The head after that brings the defect back.
    executable(&f.bin.join("claude"), &claude);
    git(&path, &["rm", "-q", "fix.md"]);
    f.push("more.md", "main");
    let review = f.run(false, &args[2..]);
    assert_eq!(f.latest().round, 3);
    assert_eq!(
        review["evidence"]["checks"][0]["outcome"], "reproduced",
        "{review}"
    );
    assert_ne!(review["outcome"]["verdict"], "pass");
}

#[test]
fn an_interrupted_check_holds_its_commit_even_after_another_push() {
    let f = Fixture::new("bad.md");
    let mut args = repro_args(&f);
    args.push("--merge");
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    let first = worktree::resolve_commit(&path, "HEAD").unwrap();
    // Every write fails from the moment the check starts, as in an outage.
    let cargo = fs::read_to_string(f.bin.join("cargo")).unwrap();
    sql(
        &f,
        "CREATE TABLE outage (down INTEGER);
         CREATE TRIGGER no_update BEFORE UPDATE ON drawers WHEN EXISTS (SELECT 1 FROM outage)
         BEGIN SELECT RAISE(ABORT, 'storage down'); END;
         CREATE TRIGGER no_insert BEFORE INSERT ON drawers WHEN EXISTS (SELECT 1 FROM outage)
         BEGIN SELECT RAISE(ABORT, 'storage down'); END;",
    );
    let down = format!(
        "sqlite3 '{}' 'INSERT INTO outage VALUES (1);'",
        f.db.display()
    );
    executable(
        &f.bin.join("cargo"),
        &cargo.replacen(
            "#!/bin/sh\n",
            &format!("#!/bin/sh\nPATH=/usr/bin:/bin {down}\n"),
            1,
        ),
    );
    let result = advance_with_problems(&f, &args);
    assert!(
        result["problems"].to_string().contains("storage down"),
        "{result}"
    );
    sql(&f, "DROP TRIGGER no_update; DROP TRIGGER no_insert;");
    // From now on the check passes. A push goes by, and is then undone.
    executable(
        &f.bin.join("cargo"),
        &cargo.replace("[ ! -e fix.md ]", "false"),
    );
    f.push("more.md", "main");
    f.full(true, &args[..4]);
    git(&path, &["reset", "-q", "--hard", &first]);
    f.publish("main");
    let step = f.full(true, &args);
    assert_eq!(f.latest().key.head, first);
    assert_held_unmerged(&f, &step);
}

#[test]
fn a_fix_for_a_reproduced_defect_keeps_the_issue_in_the_queue() {
    let f = Fixture::new("bad.md");
    let mut args = repro_args(&f);
    args.extend(["--remediate", "--merge"]);
    assert_eq!(f.full(true, &args)["remediation"]["arm"], "armed");
    // The base moves and the replay can no longer decide.
    snapshot_with_new_base(&f);
    executable(&f.bin.join("cargo"), "#!/bin/sh\nexit 1\n");
    let step = f.full(true, &args);
    assert_eq!(f.latest().round, 2, "{step}");
    assert_eq!(step["merge"]["rehearsed"], true, "{step}");
    assert!(armed(&f) && !f.bin.join("blocked").exists(), "{step}");
}

#[test]
fn an_unreadable_fix_of_a_closed_pr_is_deleted() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    f.full(true, &args);
    arm_for(&f, 42);
    sql(
        &f,
        "UPDATE drawers SET content = '{' WHERE content LIKE '%old finding%'",
    );
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "CLOSED")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    f.full(true, &args);
    assert!(!armed(&f));
}

#[test]
fn a_saved_check_result_never_looks_lost() {
    let f = Fixture::new("README.md");
    let mut args = f.check().to_vec();
    args.push("--merge");
    // Once the result is saved, one more write to the round fails.
    sql(
        &f,
        "CREATE TABLE saved (n INTEGER);
         CREATE TRIGGER count_saved AFTER INSERT ON drawers
         WHEN json_extract(NEW.content, '$.verification') IS NOT NULL
         BEGIN INSERT INTO saved VALUES (1); END;
         CREATE TRIGGER fail_after BEFORE INSERT ON drawers
         WHEN EXISTS (SELECT 1 FROM saved)
          AND json_extract(NEW.content, '$.required_checks') IS NOT NULL
          AND json_array_length(NEW.content, '$.checks') = 1
          AND EXISTS (SELECT 1 FROM drawers
           WHERE json_extract(content, '$.required_checks') IS NOT NULL
            AND json_array_length(content, '$.checks') = 1)
         BEGIN SELECT RAISE(ABORT, 'round write failed'); END;",
    );
    let first = advance_with_problems(&f, &args);
    assert!(
        first["problems"].to_string().contains("round write failed"),
        "{first}"
    );
    sql(&f, "DROP TRIGGER fail_after; DROP TRIGGER count_saved;");
    f.full(true, &args[..4]);
    let round = f.latest();
    assert_eq!(round.state, assessment::State::Complete, "{round:?}");
    assert_eq!(round.checks.len(), 1);
}

#[test]
fn a_review_that_was_set_aside_does_not_settle_a_finding() {
    let f = Fixture::new("README.md");
    pass_with_unverified_finding(&f, "documentation", &["checks::smoke"]);
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Held);
    // The check passes in the next review, but the issue is edited meanwhile.
    let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    let edited = before.replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    f.reviewer("muse", "documentation", "pass");
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    executable(
        &f.bin.join("muse"),
        &format!("{muse}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    snapshot_with_new_base(&f);
    let check = f.check();
    f.run(false, &check[2..]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().checks.len(), 1);
    // Without a toolchain the check cannot run again.
    executable(&f.bin.join("muse"), &muse);
    let step = f.full(true, &["--merge"]);
    assert_eq!(f.latest().round, 3);
    assert_held_unmerged(&f, &step);
}

#[test]
fn an_outdated_review_is_no_baseline_for_the_next() {
    let f = Fixture::new("README.md");
    let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    let edited = before.replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), edited).unwrap();
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    executable(
        &f.bin.join("muse"),
        &format!("{muse}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    f.run(false, &[]);
    assert_eq!(f.latest().state, assessment::State::Held);
    executable(&f.bin.join("muse"), &muse);
    f.push("more.md", "main");
    let review = f.run(false, &[]);
    assert_eq!(review["round"]["kind"], "whole", "{review}");
}

#[test]
fn an_unreadable_fix_is_deleted_once_its_pr_closed_between_passes() {
    let f = Fixture::new("README.md");
    arm_for(&f, 42);
    sql(
        &f,
        "UPDATE drawers SET content = '{' WHERE content LIKE '%old finding%'",
    );
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "CLOSED")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    f.full(true, &[]);
    assert!(!armed(&f));
}

#[test]
fn a_stop_after_every_started_reviewer_voted_loses_nothing() {
    let f = Fixture::new("billing.rs");
    // The issue is edited after the first vote, so the second reviewer never
    // starts, and the write that closes the batch fails.
    let before = fs::read_to_string(f.bin.join("snapshot")).unwrap();
    let edited = before.replace(r#""body":"text""#, r#""body":"other""#);
    fs::write(f.bin.join("edited"), &edited).unwrap();
    let claude = fs::read_to_string(f.bin.join("claude")).unwrap();
    executable(
        &f.bin.join("claude"),
        &format!("{claude}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
    );
    sql(
        &f,
        "CREATE TRIGGER keep_batch BEFORE INSERT ON drawers
         WHEN json_extract(NEW.content, '$.required_roles') IS NOT NULL
          AND json_array_length(NEW.content, '$.reviews') = 1
          AND json_extract(NEW.content, '$.active_batch') IS NULL
         BEGIN SELECT RAISE(ABORT, 'batch close failed'); END;",
    );
    let first = advance_with_problems(&f, &[]);
    assert!(
        first["problems"].to_string().contains("batch close failed"),
        "{first}"
    );
    assert_eq!(f.log(), "claude\n");
    sql(&f, "DROP TRIGGER keep_batch");
    executable(&f.bin.join("claude"), &claude);
    f.full(true, &f.check());
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().missing_or_skipped, Vec::<String>::new());
    assert_eq!(f.log(), "claude\nclaude\nmuse\n");
}

#[test]
fn a_defect_that_a_set_aside_review_cleared_keeps_its_description() {
    let f = Fixture::new("bad.md");
    pass_with_unverified_finding(&f, "documentation", &["checks::smoke"]);
    let mut args = repro_args(&f);
    args.push("--remediate");
    // The check passes, but the base moves before the review settles.
    let cargo = fs::read_to_string(f.bin.join("cargo")).unwrap();
    executable(
        &f.bin.join("cargo"),
        &cargo.replace("[ ! -e fix.md ]", "false"),
    );
    move_base_during_review(&f);
    advance_with_problems(&f, &args);
    f.reviewer("muse", "documentation", "pass");
    executable(&f.bin.join("cargo"), &cargo);
    let step = f.full(true, &args);
    assert_eq!(f.latest().round, 2);
    assert_eq!(step["remediation"]["arm"], "armed", "{step}");
    let fix = remediate::active_remediation(&f.database(), &IssueRef::new(REPO, 17))
        .unwrap()
        .unwrap();
    let findings = fix.findings.unwrap();
    assert!(findings.contains("README.md:7"));
}

#[test]
fn a_hold_on_an_old_base_does_not_clear_a_reproduction() {
    let f = Fixture::new("bad.md");
    let args = repro_args(&f);
    f.run(false, &args);
    // The next head passes the replay, reports something nobody can check, and
    // its base moves before the review settles.
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    f.push("fix.md", "main");
    git(&f.repo, &["commit", "--allow-empty", "-qm", "advance main"]);
    let base = worktree::resolve_commit(&f.repo, "HEAD").unwrap();
    let mut body: Value =
        serde_json::from_str(&fs::read_to_string(f.bin.join("snapshot")).unwrap()).unwrap();
    body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] = json!(base);
    fs::write(f.bin.join("moved"), body.to_string()).unwrap();
    // Two files are over the Standard size limit, so Opus reviews them.
    let claude = fs::read_to_string(f.bin.join("claude")).unwrap();
    let finding = r#"\"findings\":[{\"category\":\"correctness\",\"location\":\"a:1\",\"expected\":\"b\",\"observed\":\"c\",\"reproduction_steps\":[\"d\"],\"proposed_checks\":[]},{\"category\":\"other\",\"location\":\"a:2\",\"expected\":\"b\",\"observed\":\"rename x\",\"reproduction_steps\":[\"d\"],\"proposed_checks\":[]}]"#;
    let with_finding = claude.replace(r#"\"findings\":[]"#, finding);
    assert_ne!(claude, with_finding);
    executable(
        &f.bin.join("claude"),
        &format!("{with_finding}cat \"$dir/moved\" > \"$dir/snapshot\"\n"),
    );
    f.full(true, &args[2..]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().state, assessment::State::Held);
    assert_eq!(f.latest().checks.len(), 1);
    assert!(!fs::read_to_string(f.bin.join("gh.log"))
        .unwrap()
        .contains("pr comment"));
    // The head after that brings the defect back.
    executable(&f.bin.join("claude"), &claude);
    git(&path, &["rm", "-q", "fix.md"]);
    f.push("more.md", "main");
    let review = f.run(false, &args[2..]);
    assert_eq!(f.latest().round, 3);
    assert_eq!(
        review["evidence"]["checks"][0]["outcome"], "reproduced",
        "{review}"
    );
}

#[test]
fn a_replaced_prs_fix_ends_even_when_the_new_pr_cannot_be_resolved() {
    let f = Fixture::new("README.md");
    arm_for(&f, 41);
    let path = f.bin.join("snapshot");
    let mut body: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] = json!("e".repeat(40));
    fs::write(&path, body.to_string()).unwrap();
    let result = advance_with_problems(&f, &[]);
    assert_eq!(result["advanced"], json!([]), "{result}");
    assert!(!armed(&f));
}

#[test]
fn a_deep_landing_never_carries_another_commits_evidence() {
    let f = Fixture::new("billing.rs");
    let args = f.check().to_vec();
    f.full(true, &args);
    // The next commit is green but was never reviewed.
    f.push("more.md", "main");
    assert_eq!(f.merge(&[])["hold"], "review_is_stale");
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "MERGED")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["merge"]["outcome"], "already_merged", "{step}");
    assert!(step["merge"]["evidence"].is_null(), "{step}");
}

#[test]
fn a_stale_listing_does_not_end_the_fix_of_the_pr_that_replaced_it() {
    for resolves in [true, false] {
        let f = Fixture::new("README.md");
        // Another controller armed this for the PR that replaced #42 after
        // this pass had listed the branch.
        arm_for(&f, 43);
        let replaced = fs::read_to_string(f.bin.join("pr"))
            .unwrap()
            .replace("42", "43");
        fs::write(f.bin.join("pr_after"), replaced).unwrap();
        let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
        let once = gh.replace(
            r#"*) cat "$FIX/pr";; esac;;"#,
            r#"*) cat "$FIX/pr"; cp "$FIX/pr_after" "$FIX/pr";; esac;;"#,
        );
        assert_ne!(gh, once);
        executable(&f.bin.join("gh"), &once);
        if !resolves {
            let path = f.bin.join("snapshot");
            let mut body: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            body["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] =
                json!("e".repeat(40));
            fs::write(&path, body.to_string()).unwrap();
        }
        let result = advance_with_problems(&f, &["--remediate"]);
        let fix = remediate::active_remediation(&f.database(), &IssueRef::new(REPO, 17)).unwrap();
        assert_eq!(fix.map(|fix| fix.pr_number), Some(43), "{result}");
        assert!(!f.bin.join("log").exists(), "{result}");
    }
}

#[test]
fn an_unconfirmed_review_does_not_end_a_fix() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    f.full(true, &["--remediate"]);
    assert!(armed(&f));
    // The same commit is reviewed again. Everyone passes it, but with a
    // finding nobody could check, and the base moves.
    pass_with_unverified_finding(&f, "documentation", &[]);
    move_base_during_review(&f);
    f.full(true, &["--remediate", "--verification-timeout-secs", "61"]);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().state, assessment::State::Held);
    assert!(armed(&f));
}

#[test]
fn a_pr_that_keeps_changing_reaches_a_human_even_with_a_fix_armed() {
    let f = Fixture::new("bad.md");
    let mut args = repro_args(&f);
    args.extend(["--merge", "--remediate"]);
    f.full(true, &args);
    assert!(armed(&f));
    f.reviewer("muse", "documentation", "pass");
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    for changes in 1..=3 {
        // A new base starts a new review, and the base moves again during it.
        snapshot_with_new_base(&f);
        executable(&f.bin.join("muse"), &muse);
        move_base_during_review(&f);
        let out = f.command(true, &args).arg("--json").output().unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(armed(&f), "{result}");
        assert_eq!(f.bin.join("blocked").exists(), changes == 3, "{result}");
    }
}

#[test]
fn an_issue_edited_after_the_last_vote_reaches_a_human_even_with_a_fix_armed() {
    let f = Fixture::new("bad.md");
    let mut args = repro_args(&f);
    args.extend(["--merge", "--remediate"]);
    f.full(true, &args);
    assert!(armed(&f));
    f.reviewer("muse", "documentation", "pass");
    let reviewers: Vec<_> = ["muse", "claude"]
        .map(|name| f.bin.join(name))
        .into_iter()
        .map(|path| (fs::read_to_string(&path).unwrap(), path))
        .collect();
    for edit in 0..=3 {
        // The first edit is only there to start a new review.
        let snapshot = fs::read_to_string(f.bin.join("snapshot")).unwrap();
        let mut v: Value = serde_json::from_str(&snapshot).unwrap();
        v["data"]["repository"]["issue"]["body"] = json!(format!("edit {edit}"));
        if edit == 0 {
            fs::write(f.bin.join("snapshot"), v.to_string()).unwrap();
            continue;
        }
        fs::write(f.bin.join("edited"), v.to_string()).unwrap();
        for (script, path) in &reviewers {
            executable(
                path,
                &format!("{script}cat \"$dir/edited\" > \"$dir/snapshot\"\n"),
            );
        }
        let out = f.command(true, &args).arg("--json").output().unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(f.latest().round, 1 + edit, "{result}");
        assert_eq!(f.latest().state, assessment::State::Held, "{result}");
        assert_eq!(f.bin.join("blocked").exists(), edit == 3, "{result}");
    }
}

#[test]
fn risk_from_a_finished_review_survives_a_push() {
    let f = Fixture::new("README.md");
    for name in ["muse", "claude"] {
        f.reviewer(name, "security", "pass");
    }
    f.run(false, &[]);
    assert_eq!(f.latest().tier, Tier::Deep);
    for name in ["muse", "claude"] {
        f.reviewer(name, "documentation", "pass");
    }
    for file in ["more.md", "again.md"] {
        f.push(file, "main");
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.latest().tier, Tier::Deep, "{step}");
        assert!(step["merge"]["hold"].is_string(), "{step}");
        let _ = fs::remove_file(f.bin.join("blocked"));
    }
}

#[test]
fn an_unverified_finding_survives_a_push_until_its_check_settles_it() {
    for checks in [&[][..], &["checks::smoke"][..]] {
        let f = Fixture::new("README.md");
        pass_with_unverified_finding(&f, "documentation", checks);
        f.run(false, &[]);
        assert_eq!(f.latest().state, assessment::State::Held);
        f.reviewer("muse", "documentation", "pass");
        f.push("more.md", "main");
        let step = f.full(true, &["--merge"]);
        assert_eq!(f.latest().round, 2);
        assert_held_unmerged(&f, &step);
        let toolchain = &f.check()[2..];
        f.push("again.md", "main");
        let _ = fs::remove_file(f.bin.join("blocked"));
        f.run(false, toolchain);
        assert_eq!(f.latest().round, 3);
        let settled = f.latest().state == assessment::State::Complete;
        assert_eq!(settled, !checks.is_empty(), "{checks:?}");
    }
}

#[test]
fn a_missing_round_reaches_a_human_even_with_a_fix_armed() {
    let f = Fixture::new("bad.md");
    let mut args = repro_args(&f);
    args.extend(["--merge", "--remediate"]);
    f.full(true, &args);
    f.reviewer("muse", "documentation", "pass");
    // The check passes now, but this commit still needs its fix.
    let cargo = fs::read_to_string(f.bin.join("cargo")).unwrap();
    executable(
        &f.bin.join("cargo"),
        &cargo.replace("[ ! -e fix.md ]", "false"),
    );
    snapshot_with_new_base(&f);
    f.full(true, &args);
    assert_eq!(f.latest().round, 2);
    assert!(armed(&f) && !f.bin.join("blocked").exists());
    sql(
        &f,
        "DELETE FROM drawers WHERE json_valid(content)
         AND json_extract(content, '$.round') = 1
         AND json_extract(content, '$.required_roles') IS NOT NULL;",
    );
    let step = f.full(true, &args);
    assert_eq!(step["merge"]["hold"], "missing_evidence", "{step}");
    assert!(f.bin.join("blocked").exists(), "{step}");
}

#[test]
fn an_old_landing_leaves_the_pr_that_replaced_it_alone() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let replaced = fs::read_to_string(f.bin.join("pr"))
        .unwrap()
        .replace("42", "43");
    fs::write(f.bin.join("pr_after"), replaced).unwrap();
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "MERGED")).unwrap();
    // The branch is listed once with #42, which then lands, and #43 opens.
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let once = gh.replace(
        r#"*) cat "$FIX/pr";; esac;;"#,
        r#"*) cat "$FIX/pr"; cp "$FIX/pr_after" "$FIX/pr";; esac;;"#,
    );
    assert_ne!(gh, once);
    executable(&f.bin.join("gh"), &once);
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["merge"]["outcome"], "already_merged", "{step}");
    assert!(step["cleanup"].is_null(), "{step}");
    assert!(worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)).exists());
    let log = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    assert!(!log.contains("--remove-label"), "{log}");
}

#[test]
fn a_pass_that_waited_does_not_retire_a_newer_review() {
    let f = Fixture::new("README.md");
    let names = ["snapshot", "pr", "view"];
    let old = names.map(|name| fs::read_to_string(f.bin.join(name)).unwrap());
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    let first = worktree::resolve_commit(&path, "HEAD").unwrap();
    f.push("more.md", "main");
    fs::copy(f.bin.join("snapshot"), f.bin.join("newer")).unwrap();
    for (name, text) in names.iter().zip(&old) {
        fs::write(f.bin.join(name), text).unwrap();
    }
    lineage::upsert_issue_status(
        &f.database(),
        &IssueStatus {
            issue: IssueRef::new(REPO, 17),
            best_verdict: Some(AttemptOutcome::Success),
            best_commit_sha: Some(first),
            cumulative_attempt_n: 1,
        },
    )
    .unwrap();
    // Another controller reviews the push after this pass read the PR.
    let review = f.command(false, &["--json"]);
    let review: Vec<_> = std::iter::once(review.get_program())
        .chain(review.get_args())
        .map(|arg| format!("'{}'", arg.to_str().unwrap()))
        .collect();
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let raced = gh.replace(
        r#""api graphql") cat "$FIX/snapshot";;"#,
        &format!(
            r#""api graphql") cat "$FIX/snapshot"
    if [ -e "$FIX/newer" ]; then mv "$FIX/newer" "$FIX/snapshot"
      MUSE_API_KEY=dummy {} > "$FIX/other.log" 2>&1; fi;;"#,
            review.join(" ")
        ),
    );
    assert_ne!(gh, raced);
    executable(&f.bin.join("gh"), &raced);
    let result = advance_with_problems(&f, &[]);
    let other = fs::read_to_string(f.bin.join("other.log")).unwrap();
    let problems = result["problems"].to_string();
    assert!(problems.contains("was reviewed while"), "{result} {other}");
    assert_eq!(f.latest().round, 1, "{other}");
    assert_eq!(f.log(), "claude\n", "only the other controller paid");
}

#[test]
fn a_successful_merge_leaves_the_pr_that_replaced_it_alone() {
    for replaced in [false, true] {
        let f = Fixture::new("README.md");
        f.run(false, &[]);
        let pr = fs::read_to_string(f.bin.join("pr")).unwrap();
        let after = if replaced {
            pr.replace("42", "43")
        } else {
            "[]".into()
        };
        fs::write(f.bin.join("pr_after"), after).unwrap();
        // #43 opens on the same branch while #42 is merged.
        let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
        let raced = gh.replace(
            r#"  "pr view")"#,
            r#"  "pr merge") cp "$FIX/pr_after" "$FIX/pr"
    sed 's/"OPEN"/"MERGED"/' "$FIX/view" > "$FIX/landed"; mv "$FIX/landed" "$FIX/view";;
  "pr view")"#,
        );
        assert_ne!(gh, raced);
        executable(&f.bin.join("gh"), &raced);
        let step = f.full(true, &["--merge"]);
        assert_eq!(step["merge"]["outcome"], "merged", "{step}");
        assert_eq!(step["cleanup"].is_null(), replaced, "{step}");
        let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
        assert_eq!(path.exists(), replaced, "{step}");
        let log = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        assert_eq!(log.contains("--remove-label"), !replaced, "{log}");
    }
}

#[test]
fn a_missing_round_reaches_a_human_after_the_base_moves() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    snapshot_with_new_base(&f);
    f.run(false, &[]);
    assert_eq!(f.latest().round, 2);
    sql(
        &f,
        "DELETE FROM drawers WHERE json_valid(content)
         AND json_extract(content, '$.round') = 1
         AND json_extract(content, '$.required_roles') IS NOT NULL;",
    );
    snapshot_with_new_base(&f);
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["merge"]["hold"], "missing_evidence", "{step}");
    assert!(f.bin.join("blocked").exists(), "{step}");
    assert_eq!(f.latest().round, 2);
}

#[test]
fn a_review_from_an_earlier_policy_is_done_again_with_its_reported_risk() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "security", "pass");
    f.reviewer("claude", "documentation", "pass");
    f.run(false, &[]);
    assert_eq!(f.latest().tier, Tier::Deep);
    f.reviewer("muse", "documentation", "pass");
    snapshot_with_new_base(&f);
    f.run(false, &[]);
    assert_eq!(f.latest().round, 2);
    // As the earlier policy left them: round 2 did not carry the risk over.
    sql(
        &f,
        "UPDATE drawers SET content = replace(content, '\"policy_version\":2', '\"policy_version\":1');
         UPDATE drawers SET content = json_set(content, '$.tier', 'standard')
         WHERE json_valid(content) AND json_extract(content, '$.round') = 2
         AND json_extract(content, '$.required_roles') IS NOT NULL;",
    );
    assert_eq!(f.latest().tier, Tier::Standard);
    let step = f.full(true, &["--merge"]);
    assert_eq!(f.latest().round, 3, "{step}");
    assert_eq!(f.latest().tier, Tier::Deep, "{step}");
    assert!(step["merge"]["hold"].is_string(), "{step}");
}

#[test]
fn a_human_landing_leaves_the_pr_that_replaced_it_alone() {
    let f = Fixture::new("billing.rs");
    let mut args = f.check().to_vec();
    args.push("--merge");
    assert_eq!(f.full(true, &args)["merge"]["hold"], "deep_human_required");
    let pr = fs::read_to_string(f.bin.join("pr")).unwrap();
    fs::write(f.bin.join("pr_after"), pr.replace("42", "43")).unwrap();
    fs::write(f.bin.join("pr"), "[]").unwrap();
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "MERGED")).unwrap();
    // The branch has no open PR when first listed, and #43 right after.
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let once = gh.replace(
        r#"*) cat "$FIX/pr";; esac;;"#,
        r#"*) cat "$FIX/pr"; cp "$FIX/pr_after" "$FIX/pr";; esac;;"#,
    );
    assert_ne!(gh, once);
    executable(&f.bin.join("gh"), &once);
    let step = f.full(true, &args);
    assert_eq!(step["merge"]["outcome"], "already_merged", "{step}");
    assert!(step["cleanup"].is_null(), "{step}");
    assert!(worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17)).exists());
    assert!(f.bin.join("blocked").exists());
}

#[test]
fn a_passing_review_of_a_push_ends_the_fix_for_the_commit_before() {
    // A person pushed it, or the Lead tried the fix and is not done with it.
    // A timeout records no attempt, but leaves a dispatch state. So does a run
    // that launched nothing.
    for (tried, turns, cap) in [
        (false, None, "5"),
        (true, None, "5"),
        (true, Some(1), "5"),
        (false, Some(0), "5"),
        // No attempt is left, so a human has to go on with it.
        (true, None, "1"),
    ] {
        let f = Fixture::new("README.md");
        f.reviewer("muse", "documentation", "needs_changes");
        f.full(true, &["--remediate"]);
        assert!(armed(&f));
        let issue = IssueRef::new(REPO, 17);
        let status = lineage::get_issue_status(&f.database(), &issue).unwrap();
        f.push("more.md", "main");
        // The Lead's own last success is still the commit before.
        let mut status = status.unwrap();
        status.cumulative_attempt_n += u32::from(tried && turns.is_none());
        lineage::upsert_issue_status(&f.database(), &status).unwrap();
        if let Some(turns) = turns {
            leave_dispatch_state(&f, turns);
        }
        let mut args = f.check().to_vec();
        args.extend(["--remediate", "--merge", "--attempt-cap", cap]);
        let step = f.full(true, &args);
        assert_eq!(step["review"]["outcome"]["verdict"], "pass", "{step}");
        assert_eq!(armed(&f), tried, "{step}");
        // The Lead needs the issue to stay ready to go on with it.
        assert_eq!(
            f.bin.join("blocked").exists(),
            !tried || cap == "1",
            "{step}"
        );
    }
}

#[test]
fn a_missing_round_reaches_a_human_while_the_next_is_unfinished() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "logic", "pass");
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    f.run(false, &low);
    assert_eq!(f.latest().round, 2);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    sql(
        &f,
        "DELETE FROM drawers WHERE json_valid(content)
         AND json_extract(content, '$.round') = 1
         AND json_extract(content, '$.required_roles') IS NOT NULL;",
    );
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["merge"]["hold"], "missing_evidence", "{step}");
    assert!(f.bin.join("blocked").exists(), "{step}");
}

#[test]
fn a_closed_pr_does_not_block_the_one_that_replaced_it() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let pr = fs::read_to_string(f.bin.join("pr")).unwrap();
    fs::write(f.bin.join("pr_after"), pr.replace("42", "43")).unwrap();
    let view = fs::read_to_string(f.bin.join("view")).unwrap();
    fs::write(f.bin.join("view"), view.replace("OPEN", "CLOSED")).unwrap();
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let once = gh.replace(
        r#"*) cat "$FIX/pr";; esac;;"#,
        r#"*) cat "$FIX/pr"; cp "$FIX/pr_after" "$FIX/pr";; esac;;"#,
    );
    assert_ne!(gh, once);
    executable(&f.bin.join("gh"), &once);
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["merge"]["hold"], "pr_not_open", "{step}");
    assert_eq!(step["merge"]["commented"], false, "{step}");
    assert!(!f.bin.join("blocked").exists(), "{step}");
}

/// Leave every stored round as the policy before this one wrote it.
fn under_the_earlier_policy(f: &Fixture) {
    sql(
        f,
        "UPDATE drawers SET content = replace(content, '\"policy_version\":2', '\"policy_version\":1');",
    );
    assert_eq!(f.latest().key.policy_version, 1);
}

#[test]
fn an_unanswered_objection_survives_a_policy_upgrade() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "needs_changes");
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    f.run(false, &low);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    under_the_earlier_policy(&f);
    for name in ["muse", "claude"] {
        f.reviewer(name, "documentation", "pass");
    }
    f.run(false, &[]);
    assert_eq!((f.latest().round, f.latest().tier), (2, Tier::Thorough));
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("muse independent"), "{prompt}");
}

#[test]
fn a_review_repeated_for_a_policy_upgrade_is_not_another_fix_round() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "documentation", "needs_changes");
    let args = ["--remediate", "--max-review-rounds", "2"];
    f.full(true, &args);
    assert!(armed(&f));
    under_the_earlier_policy(&f);
    let step = f.full(true, &args);
    assert_eq!(f.latest().round, 2, "{step}");
    assert!(armed(&f), "{step}");
    assert!(!f.bin.join("blocked").exists(), "{step}");
}

#[test]
fn an_objection_stored_with_a_split_secret_is_scrubbed_before_it_is_quoted() {
    let f = Fixture::new("README.md");
    f.reviewer("muse", "logic", "needs_changes");
    let low = ["--daily-budget-usd", "0.01", "--max-review-budget-usd", "1"];
    f.run(false, &low);
    assert_eq!(f.latest().state, assessment::State::DeferredBudget);
    under_the_earlier_policy(&f);
    // That version kept a credential that a hidden character split.
    let split = ["Bea", "rer abcdefgh1234"].join("\u{200b}");
    sql(
        &f,
        &format!(
            "UPDATE drawers SET content = replace(content, 'muse independent', 'see {split}');"
        ),
    );
    for name in ["muse", "claude"] {
        f.reviewer(name, "documentation", "pass");
    }
    f.run(false, &[]);
    let prompt = fs::read_to_string(f.bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("Recheck objections"), "{prompt}");
    assert!(prompt.contains("see [REDACTED]"), "the reason is quoted");
    assert!(!prompt.contains("abcdefgh1234"));
}

#[test]
fn a_failed_handoff_of_a_pr_that_keeps_changing_is_tried_again() {
    let f = Fixture::new("README.md");
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let failing = gh.replace(
        r#"touch "$FIX/blocked";;"#,
        r#"if [ -e "$FIX/fail-block" ]; then rm "$FIX/fail-block"; echo 'label failed' >&2; exit 1; fi; touch "$FIX/blocked";;"#,
    );
    assert_ne!(gh, failing);
    executable(&f.bin.join("gh"), &failing);
    fs::write(f.bin.join("fail-block"), "").unwrap();
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    for _ in 1..=3 {
        snapshot_with_new_base(&f);
        executable(&f.bin.join("muse"), &muse);
        move_base_during_review(&f);
        advance_with_problems(&f, &["--merge"]);
    }
    assert!(
        !f.bin.join("fail-block").exists(),
        "the third one is a hold"
    );
    assert!(!f.bin.join("blocked").exists());
    let paid = f.log();
    let step = f.full(true, &["--merge"]);
    assert_eq!(f.log(), paid, "no review is paid for before a human knows");
    assert!(f.bin.join("blocked").exists(), "{step}");
    // Once a human requeues it, it gets a new review.
    fs::remove_file(f.bin.join("blocked")).unwrap();
    executable(&f.bin.join("muse"), &muse);
    f.full(true, &["--merge"]);
    assert_ne!(f.log(), paid);
}

#[test]
fn a_hold_between_two_base_repeats_does_not_make_them_two_rounds() {
    let f = Fixture::new("README.md");
    let args = ["--remediate", "--max-review-rounds", "2"];
    f.reviewer("muse", "documentation", "needs_changes");
    f.full(true, &args);
    assert!(armed(&f));
    snapshot_with_new_base(&f);
    pass_with_unverified_finding(&f, "documentation", &[]);
    f.full(true, &args);
    assert_eq!(f.latest().state, assessment::State::Held);
    snapshot_with_new_base(&f);
    f.reviewer("muse", "documentation", "needs_changes");
    let step = f.full(true, &args);
    assert_eq!(f.latest().round, 3, "{step}");
    assert!(armed(&f), "{step}");
    assert!(!f.bin.join("blocked").exists(), "{step}");
}

/// A dispatch of the issue that stopped at attempt 1 after `turn_n` turns.
fn leave_dispatch_state(f: &Fixture, turn_n: u32) {
    use ironmem::autopilot::implementer::Implementer;
    ironmem::autopilot::dispatch_state::upsert_dispatch_state(
        &f.database(),
        &ironmem::autopilot::DispatchState {
            implementer: Implementer::Codex,
            native_session_id: None,
            invocation_artifacts: None,
            issue: IssueRef::new(REPO, 17),
            worktree_path: "/nowhere".into(),
            ic_session_name: "ic".into(),
            dispatch_class: "documentation".into(),
            attempt_n: 1,
            state: "paused-infrastructure-failure".into(),
            started_at: "2026-12-30T00:00:00Z".into(),
            session_uuid: String::new(),
            turn_n,
            session_claimed: false,
            session_model: None,
            resume_refusals: 0,
            signing_held: false,
        },
    )
    .unwrap();
}

#[test]
fn a_commit_that_went_green_while_the_pass_waited_is_judged_green() {
    let f = Fixture::new("README.md");
    let issue = IssueRef::new(REPO, 17);
    let path = worktree::worktree_path(&f.trees, &issue);
    let before = worktree::resolve_commit(&path, "HEAD~1").unwrap();
    let head = worktree::resolve_commit(&path, "HEAD").unwrap();
    f.run(false, &[]);
    let mut status = lineage::get_issue_status(&f.database(), &issue)
        .unwrap()
        .unwrap();
    status.best_commit_sha = Some(before.clone());
    lineage::upsert_issue_status(&f.database(), &status).unwrap();
    // The Lead records the head as green after this pass chose its issues.
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let raced = gh.replace(
        r#""api graphql") cat "$FIX/snapshot";;"#,
        &format!(
            r#""api graphql") cat "$FIX/snapshot"
    PATH=/usr/bin:/bin sqlite3 '{}' "UPDATE drawers SET content = replace(content, '{before}', '{head}') WHERE content LIKE '%best_commit_sha%';";;"#,
            f.db.display()
        ),
    );
    assert_ne!(gh, raced);
    executable(&f.bin.join("gh"), &raced);
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["step"]["gate_green"], true, "{step}");
    assert!(!f.bin.join("blocked").exists(), "{step}");
}

/// Run some SQL whenever the PR's snapshot is read, which is after the pass
/// listed its issues.
fn race(f: &Fixture, query: &str) {
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    let raced = gh.replace(
        r#""api graphql") cat "$FIX/snapshot";;"#,
        &format!(
            r#""api graphql") cat "$FIX/snapshot"
    PATH=/usr/bin:/bin sqlite3 '{}' "{query}";;"#,
            f.db.display()
        ),
    );
    assert_ne!(gh, raced);
    executable(&f.bin.join("gh"), &raced);
}

#[test]
fn a_pr_waits_if_the_lead_finished_another_commit_meanwhile() {
    let f = Fixture::new("README.md");
    let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
    let head = worktree::resolve_commit(&path, "HEAD").unwrap();
    let other = "b".repeat(40);
    race(
        &f,
        &format!("UPDATE drawers SET content = replace(content, '{head}', '{other}') WHERE content LIKE '%best_commit_sha%';"),
    );
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"].to_string().contains("another commit"),
        "{result}"
    );
    assert_eq!(f.log(), "");
    assert!(!f.bin.join("blocked").exists(), "{result}");
}

#[test]
fn an_issue_taken_back_during_the_pass_is_left_alone() {
    // After the pass listed it, or while its review ran.
    for during_review in [false, true] {
        let f = Fixture::new("README.md");
        if during_review {
            let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
            executable(
                &f.bin.join("muse"),
                &format!("{muse}touch \"$dir/blocked\"\n"),
            );
        } else {
            let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
            let raced = gh.replace(
                r#""api graphql") cat"#,
                r#""api graphql") touch "$FIX/blocked"; cat"#,
            );
            assert_ne!(gh, raced);
            executable(&f.bin.join("gh"), &raced);
        }
        let result = advance_with_problems(&f, &["--merge"]);
        let problems = result["problems"].to_string();
        assert!(problems.contains("no longer queued"), "{result}");
        assert_eq!(f.log().is_empty(), !during_review);
        let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        assert!(!calls.contains("pr merge"), "{calls}");
    }
}

#[test]
fn a_pr_that_a_person_merges_during_the_pass_is_recorded() {
    // After the pass listed it, or while its review ran. The merge closes the
    // issue too.
    for during_review in [false, true] {
        let f = Fixture::new("README.md");
        let merge = r#"for f in snapshot view; do sed 's/"state":"OPEN"/"state":"MERGED"/' "$D/$f" > "$D/$f.new"; mv "$D/$f.new" "$D/$f"; done; touch "$D/closed_late""#;
        if during_review {
            let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
            let merge = merge.replace("$D", "$dir");
            executable(&f.bin.join("muse"), &format!("{muse}{merge}\n"));
        } else {
            let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
            let merge = merge.replace("$D", "$FIX");
            let raced = gh.replace(
                r#""api graphql") cat "$FIX/snapshot";;"#,
                &format!(r#""api graphql") cat "$FIX/snapshot"; {merge};;"#),
            );
            assert_ne!(gh, raced);
            executable(&f.bin.join("gh"), &raced);
        }
        let out = f.command(true, &["--merge", "--json"]).output().unwrap();
        assert!(out.status.success());
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["problems"], json!([]), "{result}");
        assert_eq!(
            result["advanced"][0]["merge"]["outcome"], "already_merged",
            "{during_review}: {result}"
        );
        assert_eq!(f.log().is_empty(), !during_review);
        let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        assert!(!calls.contains("pr merge"), "{calls}");
    }
}

/// Record that the green commit passed the gate `command`.
fn name_gate(f: &Fixture, command: &str) {
    let gate = ironmem::autopilot::gate_config::commands_sha256(&[command.to_string()]);
    sql(
        f,
        &format!("UPDATE drawers SET content = json_set(content, '$.best_gate', '{gate}') WHERE json_extract(content, '$.best_verdict') IS NOT NULL;"),
    );
}

/// Shell that blocks or closes the issue, or replaces the gate or revokes its
/// approval.
fn withdraw(f: &Fixture, cause: &str) -> String {
    if cause == "replaced" {
        name_gate(f, "cargo test");
        return format!(
            "PATH=/usr/bin:/bin sqlite3 '{}' \"UPDATE drawers SET content = json_replace(content, '\\$.gate_commands[0]', 'cargo test --workspace') WHERE json_extract(content, '\\$.gate_commands') IS NOT NULL;\"",
            f.db.display()
        );
    }
    if cause != "gate" {
        return format!("touch '{}'", f.bin.join(cause).display());
    }
    format!(
        "PATH=/usr/bin:/bin sqlite3 '{}' \"UPDATE drawers SET content = json_replace(content, '\\$.state', 'pending', '\\$.approved_at', NULL) WHERE json_extract(content, '\\$.state') = 'approved';\"",
        f.db.display()
    )
}

#[test]
fn an_issue_or_gate_withdrawn_just_before_the_merge_stops_it() {
    for cause in ["blocked", "closed_late", "gate", "replaced"] {
        let f = Fixture::new("README.md");
        f.check();
        let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
        // The last thing that is read before the merge is confirmed.
        let raced = gh.replace(
            r#"/protection) echo '{}';;"#,
            &format!("/protection) echo '{{}}'; {};;", withdraw(&f, cause)),
        );
        assert_ne!(gh, raced);
        executable(&f.bin.join("gh"), &raced);
        let result = advance_with_problems(&f, &["--merge"]);
        let problems = result["problems"].to_string();
        let why = if cause == "replaced" {
            "regate"
        } else {
            "no longer"
        };
        assert!(problems.contains(why), "{cause}: {result}");
        let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        assert!(calls.contains("/protection"), "{cause}: {calls}");
        for write in ["pr merge", "issue edit", "issue comment"] {
            assert!(!calls.contains(write), "{cause}: {calls}");
        }
    }
}

#[test]
fn no_second_reviewer_is_paid_once_the_issue_is_withdrawn() {
    for cause in ["blocked", "closed_late", "gate", "replaced"] {
        let f = Fixture::new("billing.rs");
        f.check();
        let claude = fs::read_to_string(f.bin.join("claude")).unwrap();
        let withdraw = withdraw(&f, cause);
        executable(&f.bin.join("claude"), &format!("{claude}{withdraw}\n"));
        let result = advance_with_problems(&f, &["--merge"]);
        let problems = result["problems"].to_string();
        let why = if cause == "replaced" {
            "regate"
        } else {
            "no longer"
        };
        assert!(problems.contains(why), "{cause}: {result}");
        assert_eq!(f.log(), "claude\n", "{cause}");
        // The vote is still there when the issue comes back.
        executable(&f.bin.join("claude"), &claude);
        for mark in ["blocked", "closed_late"] {
            let _ = fs::remove_file(f.bin.join(mark));
        }
        f.check();
        f.run(true, &[]);
        assert_eq!(f.log(), "claude\nmuse\n", "{cause}");
    }
}

#[test]
fn a_hold_is_not_posted_on_an_issue_taken_back_meanwhile() {
    let f = Fixture::new("billing.rs");
    let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
    // The merge guard reads the PR after the last check of the issue.
    let raced = gh.replace(
        r#""pr view") cat "$FIX/view";;"#,
        r#""pr view") cat "$FIX/view"; touch "$FIX/blocked";;"#,
    );
    assert_ne!(gh, raced);
    executable(&f.bin.join("gh"), &raced);
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"]
            .to_string()
            .contains("hold is not posted"),
        "{result}"
    );
    assert_eq!(f.log(), "claude\nmuse\n");
    let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    for write in ["issue edit", "issue comment", "pr comment"] {
        assert!(!calls.contains(write), "{calls}");
    }
}

#[test]
fn a_success_of_an_older_version_does_not_count_for_a_later_gate() {
    use ironmem::autopilot::gate_config;
    for approved_later in [false, true] {
        // Its success does not name a gate.
        let f = Fixture::new("README.md");
        if approved_later {
            let gate = vec!["cargo test --workspace".into()];
            gate_config::propose_gate_config(&f.database(), REPO, gate, vec![]).unwrap();
            gate_config::approve_gate_config(&f.database(), REPO).unwrap();
            let result = advance_with_problems(&f, &["--merge"]);
            assert!(
                result["problems"].to_string().contains("regate"),
                "{result}"
            );
        } else {
            f.full(true, &["--merge"]);
        }
        let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        assert_eq!(calls.contains("pr merge"), !approved_later, "{calls}");
    }
}

#[test]
fn a_pr_closed_with_its_issue_taken_back_writes_nothing_on_the_issue() {
    let f = Fixture::new("README.md");
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    let close = r#"for f in snapshot view; do sed 's/"state":"OPEN"/"state":"CLOSED"/' "$dir/$f" > "$dir/$f.new"; mv "$dir/$f.new" "$dir/$f"; done; touch "$dir/blocked""#;
    executable(&f.bin.join("muse"), &format!("{muse}{close}\n"));
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"].to_string().contains("no longer"),
        "{result}"
    );
    let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
    for write in ["issue edit", "issue comment"] {
        assert!(!calls.contains(write), "{calls}");
    }
}

#[test]
fn a_hold_with_a_multiline_reason_is_recorded_once() {
    let f = Fixture::new("billing.rs");
    let path = f.bin.join("muse");
    let muse = fs::read_to_string(&path).unwrap();
    let multiline = muse.replace("muse independent", r"muse\\n  independent");
    assert_ne!(muse, multiline);
    executable(&path, &multiline);
    let first = f.full(true, &[]);
    assert_eq!(first["merge"]["record_appended"], true, "{first}");
    assert_eq!(
        first["merge"]["evidence"]["reviewers"][1]["reason"], "muse\n  independent",
        "{first}"
    );
    let again = f.full(true, &[]);
    assert_eq!(again["merge"]["record_appended"], false, "{again}");
}

#[test]
fn a_pr_that_passed_a_replaced_gate_waits_for_the_new_one() {
    use ironmem::autopilot::gate_config;
    for during_review in [false, true] {
        let f = Fixture::new("README.md");
        f.check();
        name_gate(&f, "cargo test");
        let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
        if during_review {
            let replace = withdraw(&f, "replaced");
            executable(&f.bin.join("muse"), &format!("{muse}{replace}\n"));
        } else {
            gate_config::propose_gate_config(
                &f.database(),
                REPO,
                vec!["cargo test --workspace".into()],
                vec![],
            )
            .unwrap();
            gate_config::approve_gate_config(&f.database(), REPO).unwrap();
        }
        let result = advance_with_problems(&f, &["--merge", "--remediate"]);
        let problems = result["problems"].to_string();
        assert!(problems.contains("autopilot regate"), "{result}");
        assert_eq!(f.log().is_empty(), !during_review, "{result}");
        let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        for write in ["pr merge", "issue edit", "issue comment"] {
            assert!(!calls.contains(write), "{calls}");
        }
        // The saved review is used once the new gate has passed.
        executable(&f.bin.join("muse"), &muse);
        executable(
            &f.bin.join("cargo"),
            "#!/bin/sh\n[ \"$*\" = 'test --workspace' ]\n",
        );
        let out = ironmem()
            .args(["autopilot", "regate", REPO, "17", "--path"])
            .arg(&f.repo)
            .arg("--worktree-root")
            .arg(&f.trees)
            .arg("--db")
            .arg(&f.db)
            .env("PATH", isolated_path(&f.bin))
            .env("FIX", &f.bin)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        f.full(true, &["--merge"]);
        let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
        assert!(calls.contains("pr merge"), "{calls}");
        assert_eq!(f.log(), "muse\n");
    }
}

#[test]
fn a_replaced_gate_does_not_keep_the_fix_of_a_replaced_pr() {
    let f = Fixture::new("README.md");
    f.check();
    arm_for(&f, 41);
    let replace = withdraw(&f, "replaced");
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", &replace])
        .status()
        .unwrap();
    assert!(out.success());
    let result = advance_with_problems(&f, &["--merge"]);
    assert!(
        result["problems"].to_string().contains("regate"),
        "{result}"
    );
    assert!(!armed(&f));
}

#[test]
fn a_gate_revoked_during_a_review_does_not_cost_the_review() {
    let f = Fixture::new("README.md");
    let args = f.check();
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    let revoke = withdraw(&f, "gate");
    executable(&f.bin.join("muse"), &format!("{muse}{revoke}\n"));
    let result = advance_with_problems(&f, &args);
    assert!(
        result["problems"].to_string().contains("votes are saved"),
        "{result}"
    );
    f.check();
    let review = f.run(true, &args);
    assert_eq!(
        review["evidence"]["checks"][0]["outcome"], "not_reproduced",
        "{review}"
    );
    assert_eq!(review["decision"]["decision"], "eligible_for_merge");
    assert_eq!(f.log(), "muse\n");
}

#[test]
fn a_review_acts_on_nothing_once_its_issue_or_gate_is_withdrawn() {
    for verdict in ["pass", "needs_changes"] {
        for cause in ["blocked", "closed_late", "gate"] {
            let f = Fixture::new("README.md");
            f.reviewer("muse", "documentation", verdict);
            let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
            let withdraw = withdraw(&f, cause);
            // With a finding that is posted on the PR.
            let typo = json!([{"category":"other","location":"README.md:1","expected":"b","observed":"a typo","reproduction_steps":["d"],"proposed_checks":[]}]);
            let typo = typo.to_string().replace('"', "\\\"");
            let muse = muse.replace(r#"\"findings\":[]"#, &format!(r#"\"findings\":{typo}"#));
            assert!(muse.contains("a typo"), "{muse}");
            executable(&f.bin.join("muse"), &format!("{muse}{withdraw}\n"));
            let result = advance_with_problems(&f, &["--merge", "--remediate"]);
            let problems = result["problems"].to_string();
            assert!(problems.contains("no longer"), "{cause}: {result}");
            assert_eq!(f.log(), "muse\n");
            assert!(!armed(&f), "{cause}: {result}");
            let calls = fs::read_to_string(f.bin.join("gh.log")).unwrap();
            for write in ["pr merge", "pr comment", "issue edit", "issue comment"] {
                assert!(!calls.contains(write), "{cause}: {calls}");
            }
        }
    }
}

#[test]
fn a_failed_landing_comment_does_not_leave_a_fix_armed() {
    let refuse = [
        "echo 'refused Authorization: Bea",
        "rer abcdefgh12345678' >&2",
    ]
    .concat();
    for edit in ["", "exit 1;"] {
        let f = Fixture::new("README.md");
        arm_for(&f, 42);
        let view = fs::read_to_string(f.bin.join("view")).unwrap();
        fs::write(f.bin.join("view"), view.replace("OPEN", "MERGED")).unwrap();
        let gh = fs::read_to_string(f.bin.join("gh")).unwrap();
        // GitHub can refuse the label change too, and quote the request.
        let failing = gh.replace(
            r#"  "issue edit")"#,
            &format!("  \"issue comment\") {refuse}; exit 1;;\n  \"issue edit\") {edit}"),
        );
        assert_ne!(gh, failing);
        executable(&f.bin.join("gh"), &failing);
        assert_eq!(drawers_with(&f, "already_merged"), 0);
        let out = f.merge_output(&[]);
        assert!(!out.status.success());
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(
            text.contains("refused") && !text.contains("abcdefgh"),
            "case {edit}"
        );
        assert!(!armed(&f));
        assert_ne!(drawers_with(&f, "already_merged"), 0);
    }
}

#[test]
fn a_finished_hold_over_lost_review_evidence_is_reported() {
    let f = Fixture::new("README.md");
    f.run(false, &[]);
    let key = f.latest().reviews[0].clone();
    sql(
        &f,
        &format!("DELETE FROM drawers WHERE source_file = 'logical:{key}';"),
    );
    let step = f.full(true, &["--merge"]);
    assert_eq!(step["merge"]["hold"], "missing_evidence", "{step}");
    assert!(f.bin.join("blocked").exists(), "{step}");
}

#[test]
fn a_human_told_by_the_merge_command_gets_a_new_review_after_a_requeue() {
    let f = Fixture::new("README.md");
    let muse = fs::read_to_string(f.bin.join("muse")).unwrap();
    for _ in 1..=3 {
        snapshot_with_new_base(&f);
        executable(&f.bin.join("muse"), &muse);
        move_base_during_review(&f);
        f.command(true, &[]).arg("--json").output().unwrap();
    }
    let output = f.merge_output(&[]);
    assert!(f.bin.join("blocked").exists(), "{output:?}");
    fs::remove_file(f.bin.join("blocked")).unwrap();
    executable(&f.bin.join("muse"), &muse);
    let paid = f.log();
    f.full(true, &["--merge"]);
    assert_ne!(f.log(), paid);
}

#[test]
fn a_check_of_a_later_commit_does_not_clear_a_finding_when_the_push_is_undone() {
    // The setup that let the check run can stay when the push is undone.
    for keep_setup in [false, true] {
        let f = Fixture::new("README.md");
        let path = worktree::worktree_path(&f.trees, &IssueRef::new(REPO, 17));
        let first = worktree::resolve_commit(&path, "HEAD").unwrap();
        pass_with_unverified_finding(&f, "documentation", &["checks::smoke"]);
        f.run(false, &[]);
        assert_eq!(f.latest().state, assessment::State::Held);
        f.reviewer("muse", "documentation", "pass");
        f.push("more.md", "main");
        f.run(false, &f.check()[2..]);
        assert_eq!(f.latest().state, assessment::State::Complete);
        git(&path, &["reset", "-q", "--hard", &first]);
        f.publish("main");
        let setup = f.check();
        let mut args = vec!["--merge"];
        if keep_setup {
            args.extend(&setup[2..]);
        }
        let step = f.full(true, &args);
        if keep_setup {
            // Then the check runs again, on this commit.
            assert_eq!(f.latest().key.head, first, "{step}");
            let checks = &step["merge"]["evidence"]["checks"];
            assert_eq!(checks[0]["outcome"], "not_reproduced", "{step}");
        } else {
            assert_held_unmerged(&f, &step);
        }
    }
}

#[test]
fn the_merge_command_ends_the_fix_of_a_pr_that_is_no_longer_open() {
    for state in ["MERGED", "CLOSED"] {
        let f = Fixture::new("README.md");
        f.run(false, &[]);
        arm_for(&f, 42);
        let view = fs::read_to_string(f.bin.join("view")).unwrap();
        fs::write(f.bin.join("view"), view.replace("OPEN", state)).unwrap();
        fs::write(f.bin.join("pr"), "[]").unwrap();
        assert!(f.merge_output(&["--dry-run"]).status.success());
        assert!(armed(&f), "a rehearsal changes nothing");
        assert!(f.merge_output(&[]).status.success());
        assert!(!armed(&f), "{state}");
    }
}
