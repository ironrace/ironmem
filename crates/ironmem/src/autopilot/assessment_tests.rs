use super::assessment::{self, Assessment, State};
use super::snapshot::SnapshotKey;
use super::tier::Tier;
use crate::db::schema::Database;
use sha2::Digest;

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
        policy_sha256: String::new(),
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
    assessment::settle(
        &db,
        &assessment::latest(&db, &first.key.repo, first.key.issue, first.key.pr)
            .unwrap()
            .unwrap(),
        State::Complete,
        "pass".into(),
    )
    .unwrap();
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
    assessment::ReviewRequest::new(
        "independent",
        super::review::structured::Slot::Codex,
        "prompt hash",
        "model",
        "config hash",
    )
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
    let changed = assessment::ReviewRequest::new(
        "independent",
        super::review::structured::Slot::Codex,
        "prompt hash",
        "model",
        "changed",
    );
    assert!(assessment::reusable_review(&db, &k, 1, &changed)
        .unwrap()
        .is_none());
    assert!(assessment::record_review(&db, &k, 1, &e).is_err());
    assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Held,
        "human review".into(),
    )
    .unwrap();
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
    assert!(assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Complete,
        "pass".into()
    )
    .is_err());
    assessment::defer(&db, &k, 1, vec!["budget exhausted".into()]).unwrap();
    let current = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    assert_eq!(current.state, State::DeferredBudget);
    assert_eq!(current.missing_or_skipped, vec!["budget exhausted"]);
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    assessment::mark_incomplete(&db, &k, 1, vec![]).unwrap();
    assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Complete,
        "pass".into(),
    )
    .unwrap();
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
        check: check.clone(),
        verification: Verification {
            command: None,
            check_digest: Some(check.fingerprint()),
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
    assert!(assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Complete,
        "pass".into()
    )
    .is_err());
    assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Held,
        "check skipped".into(),
    )
    .unwrap();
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
        check: check.clone(),
        verification: Verification {
            command: None,
            check_digest: Some(check.fingerprint()),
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
    opus.model = super::review::structured::OPUS_MODEL.into();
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
    assert!(assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Complete,
        "pass".into()
    )
    .is_err());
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
        check: check.clone(),
        verification: Verification {
            command: None,
            check_digest: Some(check.fingerprint()),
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
    assessment::settle(
        &db,
        &assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap(),
        State::Complete,
        "pass".into(),
    )
    .unwrap();
}

#[test]
fn stale_settlement_after_escalation_and_new_review_is_rejected() {
    use super::review::structured::{Slot, OPUS_MODEL};
    use super::review::ReviewVerdict;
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
    let stale = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    let mut opus = request();
    opus.role = "opus".into();
    opus.slot = Slot::Opus;
    opus.model = OPUS_MODEL.into();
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
    let mut additional = evidence(&k);
    additional.request = opus;
    additional.source.review_id = "second".into();
    additional.result.slot = Slot::Opus;
    additional.result.requested_model = OPUS_MODEL.into();
    additional.result.actual_model = OPUS_MODEL.into();
    additional.result.judgment.verdict = ReviewVerdict::NeedsChanges;
    assessment::record_review(&db, &k, 1, &additional).unwrap();
    assert!(assessment::settle(&db, &stale, State::Complete, "pass".into()).is_err());
    assert_eq!(
        assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap()
            .state,
        State::Incomplete
    );
}

#[test]
fn secret_bearing_checks_and_artifacts_are_rejected_before_storage() {
    use super::focused::{Artifact, Check, Outcome, TestFile, Verification};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let fixture = format!("{}{}", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz");
    let unsafe_check = Check {
        name: "test".into(),
        file: Some(TestFile {
            path: "tests/fixture.rs".into(),
            source: fixture.clone(),
        }),
    };
    let invalid = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![unsafe_check.clone()],
    );
    assert!(assessment::create(&db, &invalid).is_err());
    let safe = Check {
        name: "test".into(),
        file: Some(TestFile {
            path: "tests/fixture.rs".into(),
            source: "#[test] fn test() {}".into(),
        }),
    };
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![safe.clone()],
    );
    assessment::create(&db, &a).unwrap();
    assert!(assessment::extend_requirements(
        &db,
        &k,
        1,
        Tier::Standard,
        vec![],
        vec![],
        vec![unsafe_check]
    )
    .is_err());
    let ev = assessment::CheckEvidence {
        check: safe.clone(),
        verification: Verification {
            command: None,
            check_digest: Some(safe.fingerprint()),
            key: k.clone(),
            outcome: Outcome::NotReproduced,
            reason: "ok".into(),
            exit_code: Some(0),
            artifact: Some(Artifact {
                check: safe,
                argv: vec![fixture.clone()],
            }),
        },
    };
    assert!(assessment::record_check(&db, &k, 1, &ev).is_err());
    let mut safe_ev = ev.clone();
    safe_ev.verification.artifact.as_mut().unwrap().argv = vec!["cargo".into(), "test".into()];
    assessment::record_check(&db, &k, 1, &safe_ev).unwrap();
    assert_eq!(
        assessment::check_results(&db, &k, 1).unwrap(),
        vec![safe_ev]
    );
    let rows = db
        .get_drawers(Some(super::WING), Some(super::ROOM), usize::MAX)
        .unwrap();
    assert!(rows.iter().all(|row| !row.content.contains(&fixture)));
}

#[test]
fn opus_requires_both_requested_and_attested_pinned_model() {
    use super::review::structured::{Slot, OPUS_MODEL, UNREPORTED_MODEL};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let mut req = request();
    req.slot = Slot::Opus;
    let bad = Assessment::new(
        1,
        k.clone(),
        Tier::Thorough,
        vec![],
        vec![req.clone()],
        vec![],
    );
    assert!(assessment::create(&db, &bad).is_err());
    req.model = OPUS_MODEL.into();
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Thorough,
        vec![],
        vec![req.clone()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    let mut bad_extra = req.clone();
    bad_extra.role = "other".into();
    bad_extra.model = "wrong".into();
    assert!(assessment::extend_requirements(
        &db,
        &k,
        1,
        Tier::Thorough,
        vec![],
        vec![bad_extra],
        vec![]
    )
    .is_err());
    let mut e = evidence(&k);
    e.request = req;
    e.result.slot = Slot::Opus;
    e.result.requested_model = OPUS_MODEL.into();
    e.result.actual_model = UNREPORTED_MODEL.into();
    assert!(assessment::record_review(&db, &k, 1, &e).is_err());
    e.result.actual_model = OPUS_MODEL.into();
    assessment::record_review(&db, &k, 1, &e).unwrap();
}

#[test]
fn prompt_and_config_are_stored_as_fingerprints() {
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let prompt = "private prompt content";
    let config = "private config content";
    let req = assessment::ReviewRequest::new(
        "role",
        super::review::structured::Slot::Codex,
        prompt,
        "model",
        config,
    );
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![req.clone()],
        vec![],
    );
    assessment::create(&db, &a).unwrap();
    let rows = db
        .get_drawers(Some(super::WING), Some(super::ROOM), usize::MAX)
        .unwrap();
    assert!(rows
        .iter()
        .all(|row| !row.content.contains(prompt) && !row.content.contains(config)));
    assert_ne!(
        req,
        assessment::ReviewRequest::new(
            "role",
            super::review::structured::Slot::Codex,
            "changed",
            "model",
            config
        )
    );
}

#[test]
fn unreported_non_opus_model_is_accepted() {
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
    e.result.actual_model = super::review::structured::UNREPORTED_MODEL.into();
    assessment::record_review(&db, &k, 1, &e).unwrap();
    assert_eq!(
        assessment::review_results(&db, &k, 1).unwrap()[0]
            .result
            .actual_model,
        super::review::structured::UNREPORTED_MODEL
    );
}

#[test]
fn every_mutation_advances_revision_including_check_retry() {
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
    let current = || {
        assessment::latest(&db, &k.repo, k.issue, k.pr)
            .unwrap()
            .unwrap()
    };
    let mut rev = current().revision;
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    assert_eq!(current().revision, rev + 1);
    rev += 1;
    assessment::defer(&db, &k, 1, vec!["budget".into()]).unwrap();
    assert_eq!(current().revision, rev + 1);
    rev += 1;
    assessment::mark_incomplete(&db, &k, 1, vec![]).unwrap();
    assert_eq!(current().revision, rev + 1);
    rev += 1;
    let mut e = assessment::CheckEvidence {
        check: check.clone(),
        verification: Verification {
            command: None,
            check_digest: Some(check.fingerprint()),
            key: k.clone(),
            outcome: Outcome::Skipped,
            reason: "not run".into(),
            exit_code: None,
            artifact: None,
        },
    };
    assessment::record_check(&db, &k, 1, &e).unwrap();
    assert_eq!(current().revision, rev + 1);
    rev += 1;
    e.verification.outcome = Outcome::NotReproduced;
    assessment::record_check(&db, &k, 1, &e).unwrap();
    assert_eq!(current().revision, rev + 1);
    rev += 1;
    assessment::extend_requirements(&db, &k, 1, Tier::Thorough, vec![], vec![], vec![]).unwrap();
    assert_eq!(current().revision, rev + 1);
    rev += 1;
    assessment::settle(&db, &current(), State::Held, "hold".into()).unwrap();
    assert_eq!(current().revision, rev + 1);
}

#[test]
fn deleted_and_substituted_reviews_fail_closed_on_read_reuse_and_settle() {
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
    let e = evidence(&k);
    assessment::record_review(&db, &k, 1, &e).unwrap();
    let observed = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    let id = observed.reviews[0].clone();
    let mut substituted = e.clone();
    substituted.result.reviewed_sha = "other".into();
    super::write_current(&db, &id, &serde_json::to_string(&substituted).unwrap()).unwrap();
    assert!(assessment::latest(&db, &k.repo, k.issue, k.pr).is_err());
    assert!(assessment::review_results(&db, &k, 1).is_err());
    assert!(assessment::reusable_review(&db, &k, 1, &request()).is_err());
    assert!(assessment::settle(&db, &observed, State::Complete, "pass".into()).is_err());
    super::write_current(&db, &id, &serde_json::to_string(&e).unwrap()).unwrap();
    db.delete_drawer(&super::logical_drawer_id(&id)).unwrap();
    assert!(assessment::latest(&db, &k.repo, k.issue, k.pr).is_err());
    assert!(assessment::settle(&db, &observed, State::Complete, "pass".into()).is_err());
}

#[test]
fn missing_source_claim_cannot_reuse_or_complete_review() {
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
    let e = evidence(&k);
    assessment::record_review(&db, &k, 1, &e).unwrap();
    let observed = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    let source_key = format!(
        "assessment:v1:source:{:x}",
        sha2::Sha256::digest(serde_json::to_vec(&e.source).unwrap())
    );
    db.delete_drawer(&super::logical_drawer_id(&source_key))
        .unwrap();
    assert!(assessment::reusable_review(&db, &k, 1, &request()).is_err());
    assert!(assessment::settle(&db, &observed, State::Complete, "pass".into()).is_err());
}

#[test]
fn previous_round_and_check_are_readable_after_restart_and_new_head() {
    use super::focused::{Check, Outcome, Verification};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let k = key("head1");
    let check = Check {
        name: "old_test".into(),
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
    let e = assessment::CheckEvidence {
        check: check.clone(),
        verification: Verification {
            command: None,
            key: k.clone(),
            check_digest: Some(check.fingerprint()),
            outcome: Outcome::NotReproduced,
            reason: "ok".into(),
            exit_code: Some(0),
            artifact: None,
        },
    };
    assessment::record_check(&db, &k, 1, &e).unwrap();
    let current = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    assessment::settle(&db, &current, State::Held, "human".into()).unwrap();
    let next = Assessment::new(
        2,
        key("head2"),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![],
    );
    assessment::create(&db, &next).unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    let old = assessment::by_round(&db, &k.repo, k.issue, k.pr, 1)
        .unwrap()
        .unwrap();
    assert_eq!(old.key, k);
    assert_eq!(old.decision.as_deref(), Some("human"));
    assert_eq!(
        assessment::check_results(&db, &old.key, 1).unwrap(),
        vec![e]
    );
}

#[test]
fn named_check_result_cannot_be_assigned_to_a_different_check() {
    use super::focused::{Check, Outcome, Verification};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let first = Check {
        name: "first".into(),
        file: None,
    };
    let second = Check {
        name: "second".into(),
        file: None,
    };
    let a = Assessment::new(
        1,
        k.clone(),
        Tier::Standard,
        vec![],
        vec![request()],
        vec![first.clone(), second.clone()],
    );
    assessment::create(&db, &a).unwrap();
    let ev = assessment::CheckEvidence {
        check: second,
        verification: Verification {
            command: None,
            key: k.clone(),
            check_digest: Some(first.fingerprint()),
            outcome: Outcome::NotReproduced,
            reason: "passed first".into(),
            exit_code: Some(0),
            artifact: None,
        },
    };
    assert!(assessment::record_check(&db, &k, 1, &ev).is_err());
}

#[test]
fn substituted_check_result_cannot_be_read_or_settled() {
    use super::focused::{Check, Outcome, Verification};
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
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
    assessment::record_review(&db, &k, 1, &evidence(&k)).unwrap();
    let mut e = assessment::CheckEvidence {
        check: check.clone(),
        verification: Verification {
            command: None,
            key: k.clone(),
            check_digest: Some(check.fingerprint()),
            outcome: Outcome::NotReproduced,
            reason: "ok".into(),
            exit_code: Some(0),
            artifact: None,
        },
    };
    assessment::record_check(&db, &k, 1, &e).unwrap();
    let observed = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    e.check.name = "different".into();
    super::write_current(
        &db,
        &observed.checks[0],
        &serde_json::to_string(&e).unwrap(),
    )
    .unwrap();
    assert!(assessment::check_results(&db, &k, 1).is_err());
    assert!(assessment::latest(&db, &k.repo, k.issue, k.pr).is_err());
    assert!(assessment::settle(&db, &observed, State::Complete, "pass".into()).is_err());
}

#[test]
fn completed_assessment_missing_a_reference_fails_closed() {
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
    let current = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    assessment::settle(&db, &current, State::Complete, "pass".into()).unwrap();
    let mut damaged = assessment::latest(&db, &k.repo, k.issue, k.pr)
        .unwrap()
        .unwrap();
    damaged.reviews.clear();
    let id = format!(
        "assessment:v1:round:{:x}",
        sha2::Sha256::digest(serde_json::to_vec(&(&k.repo, k.issue, k.pr, 1_u64)).unwrap())
    );
    super::write_current(&db, &id, &serde_json::to_string(&damaged).unwrap()).unwrap();
    assert!(assessment::latest(&db, &k.repo, k.issue, k.pr).is_err());
}

#[test]
fn initial_missing_steps_cannot_persist_unscrubbed_text() {
    let db = Database::open_in_memory().unwrap();
    let k = key("head");
    let mut a = Assessment::new(1, k, Tier::Standard, vec![], vec![request()], vec![]);
    let fixture = format!("{}{}", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz");
    a.missing_or_skipped.push(fixture.clone());
    assert!(assessment::create(&db, &a).is_err());
    let rows = db
        .get_drawers(Some(super::WING), Some(super::ROOM), usize::MAX)
        .unwrap();
    assert!(rows.iter().all(|row| !row.content.contains(&fixture)));
}
