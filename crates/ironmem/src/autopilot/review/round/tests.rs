use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use crate::autopilot::budget::get_daily_spend;
use crate::autopilot::review::structured::OPUS_MODEL;

const LIMITS: ReviewLimits = ReviewLimits {
    daily_budget_usd: 2.0,
    max_budget_usd: 1.0,
    max_unpriced_reviews_per_day: 1,
};
const OPUS: &str = r#"echo '{"type":"assistant","message":{"model":"claude-opus-5"}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"{\"verdict\":\"pass\",\"risk_class\":\"logic\",\"reason\":\"ok\",\"findings\":[]}","total_cost_usd":0.25}'"#;
const MUSE: &str = r#"echo '{"payload":{"kind":"run_terminal","terminal":"completed","text":"{\"verdict\":\"pass\",\"risk_class\":\"logic\",\"reason\":\"ok\",\"findings\":[]}"}}'"#;

struct Fixture {
    bin: tempfile::TempDir,
    repo: PathBuf,
    head: String,
    db: Database,
}

impl Fixture {
    fn new() -> Self {
        let bin = tempfile::tempdir().unwrap();
        let repo = bin.path().join("repo");
        fs::create_dir(&repo).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["commit", "-qm", "fixture", "--allow-empty"],
        ] {
            assert!(crate::git_env::scrubbed_git(&[])
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success());
        }
        let head = crate::autopilot::review::checkout_snapshot(&repo)
            .unwrap()
            .head
            .unwrap();
        Self {
            bin,
            repo,
            head,
            db: Database::open_in_memory().unwrap(),
        }
    }

    fn stub(&self, name: &str, body: &str) {
        let bin = self.bin.path().join(name);
        fs::write(
            &bin,
            format!(
                "#!/bin/sh\nset -eu\necho \"{name} $HOME $*\" >> '{}'/log\n{body}\n",
                self.bin.path().display()
            ),
        )
        .unwrap();
        fs::set_permissions(bin, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn req(&self, slot: Slot) -> Request<'_> {
        Request {
            slot,
            model: if slot == Slot::Opus {
                OPUS_MODEL
            } else {
                "selected"
            },
            head: &self.head,
            checkout: &self.repo,
            requirements: "issue",
            evidence: "diff",
            timeout: Duration::from_secs(5),
            api_key: "fixture",
        }
    }

    fn run(&self, id: &str, plan: Plan<'_>, reqs: &[Request<'_>]) -> Result<Outcome, MemoryError> {
        run_in(
            &self.db,
            id,
            plan,
            reqs,
            LIMITS,
            self.bin.path().as_os_str(),
            today_utc,
        )
    }

    fn ledger(&self) -> (f64, u32, u32) {
        let e = get_daily_spend(&self.db, &today_utc()).unwrap().unwrap();
        (e.total_cost_usd, e.dispatch_count, e.unpriced_review_count)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.bin.path().join("log")).unwrap()
    }
}

#[test]
fn both_claude_sessions_are_capped_fresh_and_cannot_be_replayed() {
    let f = Fixture::new();
    f.stub("claude", OPUS);
    let plan = Plan::Initial(Tier::Deep, Slot::Claude);
    let reqs = [f.req(Slot::Opus), f.req(Slot::Claude)];
    let out = f.run("deep", plan, &reqs).unwrap();
    assert!(out.failure.is_none(), "{out:?}");
    assert_eq!(out.evidence.len(), 2);
    assert!(f.run("deep", plan, &reqs).is_err());
    let log = f.log();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_ne!(
        lines[0].split_whitespace().nth(1),
        lines[1].split_whitespace().nth(1)
    );
    for line in lines {
        assert!(line.ends_with("--max-budget-usd 1 --tools "), "{line}");
    }
    assert_eq!(f.ledger(), (0.5, 2, 0));
}

#[test]
fn preflight_never_starts_the_first_role_when_the_second_cannot_run() {
    let f = Fixture::new();
    f.stub("claude", OPUS);
    let plan = Plan::Initial(Tier::Deep, Slot::Muse);
    let reqs = [f.req(Slot::Opus), f.req(Slot::Muse)];
    let out = f.run("missing", plan, &reqs).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Unavailable(Slot::Muse, _))
    ));
    f.stub("muse", MUSE);
    let invalid = [
        f.req(Slot::Opus),
        Request {
            api_key: "",
            ..f.req(Slot::Muse)
        },
    ];
    let out = f.run("invalid", plan, &invalid).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Unavailable(
            Slot::Muse,
            ReviewError::InvalidRequest
        ))
    ));
    assert!(get_daily_spend(&f.db, &today_utc()).unwrap().is_none());
    crate::autopilot::budget::record_unpriced_review(&f.db, &today_utc()).unwrap();
    let out = f.run("defer", plan, &reqs).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Deferred(ReviewRefusal::UnpricedReviewCapReached))
    ));
    assert_eq!(f.ledger(), (0.0, 0, 1));
    assert!(!f.bin.path().join("log").exists());
}

#[test]
fn escalation_keeps_standard_evidence_and_reserves_only_opus() {
    let f = Fixture::new();
    f.stub("muse", MUSE);
    f.stub("claude", OPUS);
    let first = f
        .run(
            "standard",
            Plan::Initial(Tier::Standard, Slot::Muse),
            &[f.req(Slot::Muse)],
        )
        .unwrap();
    let plan = Plan::Escalation(&first.evidence[0]);
    let out = f.run("upgrade", plan, &[f.req(Slot::Opus)]).unwrap();
    assert!(out.failure.is_none(), "{out:?}");
    assert_eq!(out.evidence[0], first.evidence[0]);
    assert_eq!(out.evidence[1].slot, Slot::Opus);
    assert_eq!(f.ledger(), (0.25, 1, 1));
    crate::autopilot::budget::accumulate_daily_spend(&f.db, &today_utc(), 1.0).unwrap();
    let out = f.run("no-funds", plan, &[f.req(Slot::Opus)]).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Deferred(ReviewRefusal::DailyBudgetExhausted))
    ));
    assert_eq!(out.evidence, first.evidence);
    assert_eq!(f.log().lines().count(), 2);
}

#[test]
fn unknown_charge_survives_timeout_and_crash_then_retry_is_a_new_attempt() {
    let f = Fixture::new();
    let plan = Plan::Initial(Tier::Deep, Slot::Muse);
    let reqs = [
        Request {
            timeout: Duration::from_millis(150),
            ..f.req(Slot::Opus)
        },
        f.req(Slot::Muse),
    ];
    f.stub("muse", MUSE);
    f.stub("claude", "sleep 10");
    let out = f.run("timeout", plan, &reqs).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Launched(Slot::Opus, ReviewError::Timeout))
    ));
    assert_eq!(f.ledger(), (1.0, 1, 0));
    f.stub("claude", "exit 7");
    assert!(f.run("timeout", plan, &reqs).is_err());
    let out = f.run("retry", plan, &reqs).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Launched(Slot::Opus, ReviewError::Exit(_)))
    ));
    assert_eq!(f.ledger(), (2.0, 2, 0));
    assert_eq!(f.log().lines().count(), 2);
}

#[test]
fn failure_to_spawn_releases_both_roles_and_a_failed_turn_with_a_meter_is_charged_once() {
    let f = Fixture::new();
    let plan = Plan::Initial(Tier::Deep, Slot::Muse);
    let reqs = [f.req(Slot::Opus), f.req(Slot::Muse)];
    f.stub("muse", MUSE);
    f.stub("claude", OPUS);
    fs::write(f.bin.path().join("claude"), "#!/missing/ironmem-458\n").unwrap();
    let out = f.run("noexec", plan, &reqs).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Unavailable(Slot::Opus, ReviewError::Launch(_)))
    ));
    assert_eq!(f.ledger(), (0.0, 0, 0));
    f.stub(
        "claude",
        r#"echo '{"type":"result","subtype":"error","is_error":true,"total_cost_usd":0.75}'
exit 1"#,
    );
    let out = f.run("meter", plan, &reqs).unwrap();
    assert!(matches!(
        out.failure,
        Some(Failure::Launched(Slot::Opus, ReviewError::Exit(_)))
    ));
    assert_eq!(f.ledger(), (0.75, 1, 0));
    assert_eq!(f.log().lines().count(), 1);
}

#[test]
fn deep_review_crossing_midnight_releases_the_second_hold_without_launching() {
    let f = Fixture::new();
    f.stub("claude", OPUS);
    f.stub("muse", MUSE);
    const OLD: &str = "2026-09-03";
    const NEW: &str = "2026-09-04";
    let full = budget::record_unpriced_review(&f.db, NEW).unwrap();
    // The first reviewer creates the log when it starts. Its charge must
    // settle on the previous day even though the date has now changed.
    let today = || {
        if f.bin.path().join("log").exists() {
            NEW.into()
        } else {
            OLD.into()
        }
    };
    let out = run_in(
        &f.db,
        "midnight",
        Plan::Initial(Tier::Deep, Slot::Muse),
        &[f.req(Slot::Opus), f.req(Slot::Muse)],
        LIMITS,
        f.bin.path().as_os_str(),
        today,
    )
    .unwrap();
    assert_eq!(f.log().lines().count(), 1);
    assert!(matches!(
        out.failure,
        Some(Failure::Deferred(ReviewRefusal::ReservationExpired))
    ));
    assert_eq!(out.evidence.len(), 1);
    assert_eq!(out.evidence[0].slot, Slot::Opus);
    let old = get_daily_spend(&f.db, OLD).unwrap().unwrap();
    assert_eq!(
        (
            old.total_cost_usd,
            old.dispatch_count,
            old.unpriced_review_count
        ),
        (0.25, 1, 0)
    );
    assert_eq!(get_daily_spend(&f.db, NEW).unwrap().unwrap(), full);
}

#[test]
fn opus_overrun_defers_the_second_claude_and_releases_its_ceiling() {
    let f = Fixture::new();
    f.stub("claude", &OPUS.replace("0.25", "1.50"));
    let out = f
        .run(
            "overrun",
            Plan::Initial(Tier::Deep, Slot::Claude),
            &[f.req(Slot::Opus), f.req(Slot::Claude)],
        )
        .unwrap();

    assert_eq!(f.log().lines().count(), 1);
    assert!(matches!(
        out.failure,
        Some(Failure::Deferred(ReviewRefusal::DailyBudgetExhausted))
    ));
    assert_eq!(out.evidence.len(), 1);
    assert_eq!(out.evidence[0].slot, Slot::Opus);
    assert_eq!(out.evidence[0].total_cost_usd, Some(1.5));
    assert_eq!(f.ledger(), (1.5, 1, 0));
}

#[test]
fn ambiguous_stream_has_one_unknown_price_for_evidence_and_debit() {
    let f = Fixture::new();
    f.stub(
        "claude",
        &format!(
            r#"echo '{{"type":"system","subtype":42}}'
{OPUS}"#
        ),
    );
    let out = f
        .run(
            "ambiguous",
            Plan::Initial(Tier::Thorough, Slot::Muse),
            &[f.req(Slot::Opus)],
        )
        .unwrap();
    assert!(out.failure.is_none(), "{out:?}");
    assert_eq!(out.evidence[0].total_cost_usd, None);
    assert_eq!(f.ledger(), (1.0, 1, 0));
}
