use super::assessment::{self, Assessment, State};
use super::snapshot::SnapshotKey;
use super::tier::Tier;
use crate::db::schema::Database;

fn key(head: &str) -> SnapshotKey {
    SnapshotKey {
        repo: "owner/repo".into(),
        issue: 1,
        pr: 2,
        base_branch: "main".into(),
        base: "base".into(),
        head: head.into(),
        merge_base: "base".into(),
        requirements_sha256: "requirements".into(),
        policy_version: 1,
        minimum: Tier::Standard,
    }
}

#[test]
fn latest_incomplete_round_hides_older_complete_round_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let first = Assessment::new(
        1,
        key("head1"),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &first).unwrap();
    assessment::record_review(&db, &first.key, 1, &evidence(&first.key)).unwrap();
    assessment::settle(&db, &first, State::Complete, "pass".into()).unwrap();
    let second = Assessment::new(
        2,
        key("head2"),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &second).unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    let current = assessment::latest(&db, "owner/repo", 1, 2)
        .unwrap()
        .unwrap();
    assert_eq!(current.round, 2);
    assert_eq!(current.state, State::Incomplete);
    assert!(current.decision.is_none());
}

fn request() -> assessment::ReviewRequest {
    assessment::ReviewRequest {
        role: "independent".into(),
        slot: super::review::structured::Slot::Codex,
        prompt: "prompt hash".into(),
        model: "model".into(),
        config: "config hash".into(),
    }
}

fn evidence(key: &SnapshotKey) -> assessment::ReviewEvidence {
    use super::review::structured::{Judgment, ReviewerResult};
    use super::review::{ReviewVerdict, RiskClass};
    let req = request();
    assessment::ReviewEvidence {
        key: key.clone(),
        request: req.clone(),
        source: assessment::SourceIdentity {
            provider: "provider".into(),
            repo: key.repo.clone(),
            pr: key.pr,
            review_id: "review-1".into(),
            commit: key.head.clone(),
        },
        result: ReviewerResult {
            slot: req.slot,
            requested_model: req.model,
            actual_model: "actual".into(),
            reviewed_sha: key.head.clone(),
            judgment: Judgment {
                verdict: ReviewVerdict::Pass,
                risk_class: RiskClass::Logic,
                reason: "ok".into(),
                findings: vec![],
            },
            total_cost_usd: None,
        },
    }
}

#[test]
fn review_identity_and_snapshot_are_bound_across_rounds_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let k = key("head");
    let first = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &first).unwrap();
    let e = evidence(&k);
    let mut mixed = e.clone();
    mixed.key.base = "different".into();
    assert!(assessment::record_review(&db, &k, 1, &mixed).is_err());
    assert!(assessment::reusable_review(&db, &k, 1, &request())
        .unwrap()
        .is_none());
    assessment::record_review(&db, &k, 1, &e).unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(
        assessment::reusable_review(&db, &k, 1, &request()).unwrap(),
        Some(e.clone())
    );
    let mut changed = request();
    changed.config = "changed".into();
    assert!(assessment::reusable_review(&db, &k, 1, &changed)
        .unwrap()
        .is_none());
    assert!(assessment::record_review(&db, &k, 1, &e).is_err());
    assessment::settle(&db, &first, State::Held, "human review".into()).unwrap();
    assert!(assessment::reusable_review(&db, &k, 1, &request())
        .unwrap()
        .is_none());
    let second = Assessment::new(
        2,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &second).unwrap();
    assert!(assessment::record_review(&db, &k, 2, &e).is_err());
    assert!(assessment::reusable_review(&db, &k, 2, &request())
        .unwrap()
        .is_none());
}

#[test]
fn budget_deferral_and_missing_evidence_are_durable_and_cannot_pass() {
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    assert!(assessment::settle(&db, &a, State::Complete, "pass".into()).is_err());
    assessment::defer(&db, &k, 1, vec!["budget exhausted".into()]).unwrap();
    let current = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    assert_eq!(current.state, State::DeferredBudget);
    assert_eq!(current.missing_or_skipped, vec!["budget exhausted"]);
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    assessment::mark_incomplete(&db, &k, 1, vec![]).unwrap();
    assessment::settle(&db, &a, State::Complete, "pass".into()).unwrap();
}

#[test]
fn skipped_check_cannot_be_settled_as_complete() {
    use super::focused::{Check, Outcome, Verification};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let check = Check {
        name: "regression".into(),
        file: None,
    };
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![check.clone()],
    );
    assessment::create(&db, &a).unwrap();
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    let mut bad_key = k.clone();
    bad_key.base = "different".into();
    let mut ev = assessment::CheckEvidence {
        check,
        verification: Verification {
            key: bad_key,
            outcome: Outcome::Skipped,
            reason: "not run".into(),
            exit_code: None,
            artifact: None,
        },
    };
    assert!(assessment::record_check(&db, &k, 1, &ev).is_err());
    ev.verification.key = k.clone();
    assessment::record_check(&db, &k, 1, &ev).unwrap();
    assert_eq!(assessment::check_results(&db, &k, 1).unwrap(), vec![ev]);
    assert!(assessment::settle(&db, &a, State::Complete, "pass".into()).is_err());
    assessment::settle(&db, &a, State::Held, "check skipped".into()).unwrap();
}

#[test]
fn concurrent_writers_preserve_distinct_results_and_deduplicate_identity() {
    use std::sync::{Arc, Barrier};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let k = key("head");
    let one = request();
    let mut two = request();
    two.role = "second".into();
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Deep,
        vec![],
        vec![one, two.clone()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    let start = Arc::new(Barrier::new(2));
    let mut handles = vec![];
    for n in 0..2 {
        let path = path.clone();
        let k = k.clone();
        let start = Arc::clone(&start);
        let two = two.clone();
        handles.push(std::thread::spawn(move || {
            let db = Database::open(&path).unwrap();
            let mut e = evidence(&k);
            if n == 1 {
                e.request = two;
            }
            start.wait();
            assessment::record_review(&db, &k, 1, &e)
        }));
    }
    let outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(assessment::review_results(&db, &k, 1).unwrap().len(), 1);
    let stored = assessment::review_results(&db, &k, 1)
        .unwrap()
        .pop()
        .unwrap();
    let mut remaining = evidence(&k);
    remaining.source.review_id = "review-2".into();
    if stored.request.role == "independent" {
        remaining.request = two;
    }
    assessment::record_review(&db, &k, 1, &remaining).unwrap();
    assert_eq!(assessment::review_results(&db, &k, 1).unwrap().len(), 2);
}

#[test]
fn failed_evidence_write_leaves_no_claim_or_partial_record() {
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    db.exec_raw("CREATE TRIGGER fail_evidence BEFORE INSERT ON drawers WHEN NEW.content LIKE '%reviewed_sha%' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
    let e = evidence(&k);
    assert!(assessment::record_review(&db, &k, 1, &e).is_err());
    assert!(assessment::review_results(&db, &k, 1).unwrap().is_empty());
    db.exec_raw("DROP TRIGGER fail_evidence").unwrap();
    assessment::record_review(&db, &k, 1, &e).unwrap();
    assert_eq!(assessment::review_results(&db, &k, 1).unwrap(), vec![e]);
}

#[test]
fn empty_round_and_mismatched_check_artifact_are_rejected() {
    use super::focused::{Artifact, Check, Outcome, Verification};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let empty = Assessment::new(1, k.clone(), Tier::Standard, vec![], vec![], vec![]);
    assert!(assessment::create(&db, &empty).is_err());
    let check = Check {
        name: "first".into(),
        file: None,
    };
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![check.clone()],
    );
    assessment::create(&db, &a).unwrap();
    let wrong = Check {
        name: "other".into(),
        file: None,
    };
    let e = assessment::CheckEvidence {
        check,
        verification: Verification {
            key: k.clone(),
            outcome: Outcome::NotReproduced,
            reason: "ok".into(),
            exit_code: Some(0),
            artifact: Some(Artifact {
                check: wrong,
                argv: vec![],
            }),
        },
    };
    assert!(assessment::record_check(&db, &k, 1, &e).is_err());
}

#[test]
fn legacy_review_remains_readable_but_is_not_an_assessment() {
    use super::review::{
        self, MergeDecision, ReviewOutcome, ReviewRecord, ReviewVerdict, RiskClass,
    };
    use super::IssueRef;
    let db = Database::open_in_memory().unwrap();
    let issue = IssueRef::new("owner/repo", 1);
    let old = ReviewRecord {
        issue: issue.clone(),
        pr_number: 2,
        dispatch_class: "documentation".into(),
        head_sha: Some("head".into()),
        base_branch: Some("main".into()),
        outcome: ReviewOutcome {
            verdict: Some(ReviewVerdict::Pass),
            risk_class: Some(RiskClass::Documentation),
            reason: Some("pass".into()),
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: true,
        },
        decision: MergeDecision::EligibleForMerge {
            class: RiskClass::Documentation,
        },
        round: None,
    };
    review::record_review(&db, &old).unwrap();
    assert_eq!(review::reviews_for_issue(&db, &issue).unwrap().len(), 1);
    assert!(assessment::latest(&db, &issue.repo, issue.number, 2)
        .unwrap()
        .is_none());
}

#[test]
fn reviewer_text_is_scrubbed_before_storage() {
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    let mut e = evidence(&k);
    let secret = format!("{}{}", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz");
    e.result.judgment.reason = format!("reported {secret}");
    assessment::record_review(&db, &k, 1, &e).unwrap();
    let stored = assessment::review_results(&db, &k, 1).unwrap();
    assert!(!stored[0].result.judgment.reason.contains(&secret));
}

#[test]
fn escalation_preserves_finished_evidence_and_adds_required_role() {
    use super::review::structured::Slot;
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    let mut opus = request();
    opus.role = "opus".into();
    opus.slot = Slot::Opus;
    assessment::extend_requirements(
        &db,
        &k,
        1,
        Tier::Thorough,
        vec![],
        vec![opus.clone()],
        vec![],
    )
    .unwrap();
    assert!(assessment::reusable_review(&db, &k, 1, &request())
        .unwrap()
        .is_some());
    let current = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    assert_eq!(current.tier, Tier::Thorough);
    assert!(current.required_roles.contains(&opus));
    assert!(assessment::settle(&db, &a, State::Complete, "pass".into()).is_err());
}

#[test]
fn unfinished_round_can_retry_skipped_check() {
    use super::focused::{Check, Outcome, Verification};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let check = Check {
        name: "regression".into(),
        file: None,
    };
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![check.clone()],
    );
    assessment::create(&db, &a).unwrap();
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    let mut e = assessment::CheckEvidence {
        check,
        verification: Verification {
            key: k.clone(),
            outcome: Outcome::Skipped,
            reason: "offline".into(),
            exit_code: None,
            artifact: None,
        },
    };
    assessment::record_check(&db, &k, 1, &e).unwrap();
    e.verification.outcome = Outcome::NotReproduced;
    e.verification.reason = "passed".into();
    assessment::record_check(&db, &k, 1, &e).unwrap();
    assert_eq!(assessment::check_results(&db, &k, 1).unwrap(), vec![e]);
    assessment::settle(&db, &a, State::Complete, "pass".into()).unwrap();
}
