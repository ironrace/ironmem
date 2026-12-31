//! Review and replay policy. Merge separately checks the live snapshot and all execution guards.
use super::assessment::{Assessment, CheckEvidence, ReviewEvidence};
use super::focused::{Artifact, Check, Outcome};
use super::review::structured::{Slot, OPUS_MODEL};
use super::review::ReviewVerdict;
use super::tier::Tier;

#[derive(Debug, PartialEq, Eq)]
pub struct Requirements {
    pub slots: Vec<Slot>,
    pub focused_checks: bool,
    pub human_approval: bool,
}

pub fn required_evidence(tier: Tier, selected: Slot) -> Requirements {
    let slots = super::review::round::slots(tier, selected).unwrap_or_default();
    Requirements {
        slots,
        focused_checks: tier != Tier::Standard,
        human_approval: tier == Tier::Deep,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Remediate,
    Hold,
    Satisfied,
}

fn decide_outcome(
    verdicts: &[ReviewVerdict],
    checks: &[Outcome],
    complete: bool,
    unresolved: bool,
) -> Decision {
    if checks.contains(&Outcome::Reproduced) {
        return Decision::Remediate;
    }
    if !complete
        || unresolved
        || verdicts.is_empty()
        || (verdicts.contains(&ReviewVerdict::Pass)
            && verdicts.contains(&ReviewVerdict::NeedsChanges))
        || checks
            .iter()
            .any(|o| matches!(o, Outcome::Skipped | Outcome::Inconclusive))
    {
        return Decision::Hold;
    }
    if verdicts.contains(&ReviewVerdict::NeedsChanges) {
        Decision::Remediate
    } else {
        Decision::Satisfied
    }
}

/// Decide from supplied evidence, never from the assessment's saved decision.
/// The caller must load validated durable evidence and all earlier rounds.
pub fn decide(
    a: &Assessment,
    selected: Slot,
    reviews: &[ReviewEvidence],
    checks: &[CheckEvidence],
    carried: &[Replay],
) -> Decision {
    decide_inner(a, selected, reviews, checks, carried, true)
}

fn decide_inner(
    a: &Assessment,
    selected: Slot,
    reviews: &[ReviewEvidence],
    checks: &[CheckEvidence],
    carried: &[Replay],
    require_human: bool,
) -> Decision {
    let req = required_evidence(a.tier, selected);
    let valid_check = |e: &CheckEvidence| {
        e.verification.key == a.key
            && a.required_checks.contains(&e.check)
            && e.verification.check_digest.as_deref() == Some(e.check.fingerprint().as_str())
            && e.verification
                .artifact
                .as_ref()
                .is_none_or(|artifact| artifact.check == e.check)
    };
    // A valid reproduced defect wins even if other evidence is incomplete.
    if checks
        .iter()
        .any(|e| valid_check(e) && e.verification.outcome == Outcome::Reproduced)
    {
        return Decision::Remediate;
    }
    let roles_valid = reviews.len() == a.required_roles.len()
        && reviews.iter().all(|r| {
            r.key == a.key
                && a.required_roles
                    .iter()
                    .filter(|req| **req == r.request)
                    .count()
                    == 1
                && reviews
                    .iter()
                    .filter(|other| other.request == r.request)
                    .count()
                    == 1
                && r.source.repo.eq_ignore_ascii_case(&a.key.repo)
                && r.source.pr == a.key.pr
                && r.source.commit == a.key.head
                && !r.source.provider.is_empty()
                && !r.source.review_id.is_empty()
                && reviews
                    .iter()
                    .filter(|other| other.source == r.source)
                    .count()
                    == 1
                && r.result.reviewed_sha == a.key.head
                && r.result.slot == r.request.slot
                && r.result.requested_model == r.request.model
                && (r.result.slot != Slot::Opus || r.result.actual_model == OPUS_MODEL)
        });
    let mut remaining = reviews.iter().map(|r| r.result.slot).collect::<Vec<_>>();
    let slots_valid = req.slots.iter().all(|slot| {
        if let Some(index) = remaining.iter().position(|s| s == slot) {
            remaining.remove(index);
            true
        } else {
            false
        }
    });
    let checks_valid = checks.len() == a.required_checks.len()
        && checks.iter().all(|c| {
            valid_check(c) && checks.iter().filter(|other| other.check == c.check).count() == 1
        });
    let linked = reviews
        .iter()
        .filter(|r| r.result.judgment.verdict == ReviewVerdict::Pass)
        .flat_map(|r| &r.result.judgment.findings)
        .filter(|f| f.category != super::review::structured::Category::Other)
        .all(|finding| {
            finding
                .proposed_checks
                .iter()
                .any(|name| checks.iter().filter(|c| c.check.name == *name).count() == 1)
        });
    let replayed = carried.iter().all(|old| {
        a.key.head != old.reproduced_head
            && (!old.unresolved
                || checks.iter().any(|c| {
                    c.check == old.check
                        && c.verification.key.head != old.reproduced_head
                        && c.verification.outcome == Outcome::NotReproduced
                        && c.verification.artifact.as_ref() == Some(&old.artifact)
                }))
    });
    let complete = selected != Slot::Opus
        && reviews
            .iter()
            .all(|r| a.tier >= super::tier::reviewer_risk_floor(r.result.judgment.risk_class))
        && a.tier >= a.key.minimum
        && a.missing_or_skipped.is_empty()
        && roles_valid
        && slots_valid
        && checks_valid
        && (!req.focused_checks || !checks.is_empty());
    let verdicts = reviews
        .iter()
        .map(|r| r.result.judgment.verdict)
        .collect::<Vec<_>>();
    let outcomes = checks
        .iter()
        .filter(|c| valid_check(c))
        .map(|c| c.verification.outcome.clone())
        .collect::<Vec<_>>();
    let decision = decide_outcome(&verdicts, &outcomes, complete, !linked || !replayed);
    if decision == Decision::Satisfied && req.human_approval && require_human {
        Decision::Hold
    } else {
        decision
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReplayError {
    MissingArtifact,
    InvalidEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    pub check: Check,
    /// Identity of the original replay, including argv; never execute it directly.
    pub artifact: Artifact,
    pub reproduced_head: String,
    /// Still needs a passing replay; resolved heads are retained for rollback protection.
    pub unresolved: bool,
}

/// The checks of an earlier round, as history for [`replay_requirements`]. A
/// pass counts as a fix only if its round still answers for its snapshot. One
/// from a review that was set aside clears nothing, so the replay runs again.
pub(super) fn replay_checks(
    db: &crate::db::schema::Database,
    prior: &Assessment,
) -> Result<Vec<CheckEvidence>, crate::error::MemoryError> {
    let mut checks = crate::autopilot::assessment::check_results(db, &prior.key, prior.round)?;
    if !prior.is_final() || super::coordinator::unconfirmed(prior) {
        checks.retain(|c| c.verification.outcome != Outcome::NotReproduced);
    }
    Ok(checks)
}

/// Scan all prior rounds in chronological order; omitted rounds must be treated
/// as an error by the caller. Never rebuild a check from reviewer text.
pub fn replay_requirements(rounds: &[Vec<CheckEvidence>]) -> Result<Vec<Replay>, ReplayError> {
    let mut pending: Vec<Replay> = vec![];
    for round in rounds {
        for evidence in round {
            if evidence.verification.check_digest.as_deref()
                != Some(evidence.check.fingerprint().as_str())
                || evidence
                    .verification
                    .artifact
                    .as_ref()
                    .is_some_and(|a| a.check != evidence.check)
            {
                return Err(ReplayError::InvalidEvidence);
            }
            match evidence.verification.outcome {
                Outcome::Reproduced => {
                    let artifact = evidence
                        .verification
                        .artifact
                        .as_ref()
                        .ok_or(ReplayError::MissingArtifact)?;
                    for p in pending
                        .iter_mut()
                        .filter(|p| p.check == evidence.check && p.artifact == *artifact)
                    {
                        p.unresolved = true;
                    }
                    if !pending.iter().any(|p| {
                        p.check == evidence.check
                            && p.reproduced_head == evidence.verification.key.head
                            && p.artifact == *artifact
                    }) {
                        pending.push(Replay {
                            check: evidence.check.clone(),
                            artifact: artifact.clone(),
                            reproduced_head: evidence.verification.key.head.clone(),
                            unresolved: true,
                        });
                    }
                }
                Outcome::NotReproduced
                    if pending
                        .iter()
                        .any(|p| p.check == evidence.check && p.unresolved) =>
                {
                    if evidence.verification.artifact.is_none() {
                        return Err(ReplayError::MissingArtifact);
                    }
                    let known_bad = pending.iter().any(|p| {
                        p.check == evidence.check
                            && p.reproduced_head == evidence.verification.key.head
                    });
                    if !known_bad {
                        for p in pending.iter_mut().filter(|p| {
                            p.check == evidence.check
                                && Some(&p.artifact) == evidence.verification.artifact.as_ref()
                        }) {
                            p.unresolved = false;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(pending)
}

/// One aggregate verdict per assessment, not one per reviewer.
pub fn recorded_verdict(decision: Decision) -> Option<ReviewVerdict> {
    match decision {
        Decision::Remediate => Some(ReviewVerdict::NeedsChanges),
        Decision::Satisfied => Some(ReviewVerdict::Pass),
        Decision::Hold => None,
    }
}

/// Evidence is an additional guard; all existing merge guards still apply.
pub fn eligible_to_merge(
    gate: bool,
    class: &str,
    judgment: super::review::ReviewJudgment,
    decision: Decision,
) -> bool {
    decision == Decision::Satisfied
        && super::review::decide_merge(gate, class, judgment).is_eligible()
}

/// Re-read every durable round and derive a fresh decision for the exact current
/// snapshot. Missing history or changed evidence cannot authorize a merge.
pub fn decide_stored(
    db: &crate::db::schema::Database,
    key: &super::snapshot::SnapshotKey,
    selected: Slot,
) -> Result<Decision, crate::error::MemoryError> {
    derive_stored(db, key, selected, true)
}

fn derive_stored(
    db: &crate::db::schema::Database,
    key: &super::snapshot::SnapshotKey,
    selected: Slot,
    require_settled: bool,
) -> Result<Decision, crate::error::MemoryError> {
    use super::assessment::{self, State};
    let Some(current) = assessment::latest(db, &key.repo, key.issue, key.pr)? else {
        return Ok(Decision::Hold);
    };
    if current.key != *key {
        return Ok(Decision::Hold);
    }
    let reviews = assessment::review_results(db, key, current.round)?;
    let checks = assessment::check_results(db, key, current.round)?;
    let mut history = Vec::new();
    let mut history_complete = true;
    for round in 1..current.round {
        let Some(prior) = assessment::by_round(db, &key.repo, key.issue, key.pr, round)? else {
            history_complete = false;
            break;
        };
        if matches!(prior.state, State::Incomplete | State::DeferredBudget) {
            history_complete = false;
        }
        history.push(replay_checks(db, &prior)?);
    }
    let replay = replay_requirements(&history);
    let preliminary = decide(
        &current,
        selected,
        &reviews,
        &checks,
        replay.as_deref().unwrap_or(&[]),
    );
    let latest = assessment::latest(db, &key.repo, key.issue, key.pr)?;
    if latest.as_ref() != Some(&current) {
        return Ok(Decision::Hold);
    }
    // The PR changed under these votes and checks. Nothing they say can arm a
    // fix or allow a merge.
    if super::coordinator::outdated(&current) {
        return Ok(Decision::Hold);
    }
    let current_reproduced = checks.iter().any(|e| {
        e.verification.key == current.key
            && current.required_checks.contains(&e.check)
            && e.verification.check_digest.as_deref() == Some(e.check.fingerprint().as_str())
            && e.verification
                .artifact
                .as_ref()
                .is_none_or(|a| a.check == e.check)
            && e.verification.outcome == Outcome::Reproduced
    });
    if let Some(hosted) = &current.hosted {
        // A pinned objection is sufficient to request remediation. A clean
        // hosted receipt can never establish risk or authorize a merge.
        return Ok(
            if hosted.head == key.head
                && selected == Slot::Codex
                && current.tier == Tier::Standard
                && matches!(&current.required_roles[..],[r] if r.slot==Slot::Codex && r.model=="codex-github")
                && hosted.verdict == ReviewVerdict::NeedsChanges
            {
                Decision::Remediate
            } else {
                Decision::Hold
            },
        );
    }
    if current_reproduced {
        return Ok(Decision::Remediate);
    }
    if (require_settled && current.state != State::Complete) || !history_complete || replay.is_err()
    {
        return Ok(Decision::Hold);
    }
    // A clean vote on a new base says nothing about a defect an earlier
    // reviewer reported in this PR.
    if preliminary == Decision::Satisfied
        && !unverified_findings(db, key, current.round)?.is_empty()
    {
        return Ok(Decision::Hold);
    }
    Ok(preliminary)
}

/// Settle one assessment and append at most one aggregate review in the same
/// transaction. The decision is re-derived from durable evidence; a stale
/// revision or a superseding assessment aborts both writes.
pub fn settle_and_project(
    db: &crate::db::schema::Database,
    supplied: &Assessment,
    selected: Slot,
    dispatch_class: &str,
) -> Result<Decision, crate::error::MemoryError> {
    settle_round(db, supplied, selected, dispatch_class, None, false).map(|r| r.0)
}

/// Avoid quoting an approval as an earlier objection. When several
/// reviewers object, leave room for each in the next prompt's excerpt.
pub(super) fn review_reasons<'a>(
    votes: impl Iterator<Item = (Slot, ReviewVerdict, &'a str)>,
) -> String {
    let mut votes = votes.collect::<Vec<_>>();
    if votes.len() <= 1 {
        return votes.first().map(|v| v.2.to_owned()).unwrap_or_default();
    }
    let objections = votes.iter().any(|v| v.1 == ReviewVerdict::NeedsChanges);
    if objections {
        votes.retain(|v| v.1 == ReviewVerdict::NeedsChanges);
    }
    let allowance = if votes.len() > 1 && objections {
        super::remediate::MAX_FINDINGS_CHARS / 2
    } else {
        super::lineage::MAX_LINEAGE_FIELD_CHARS
    } / votes.len();
    votes
        .into_iter()
        .map(|(slot, _, text)| {
            let label = format!("{slot:?}: ");
            let bounded = reason_excerpt(text, allowance.saturating_sub(label.len() + 1));
            format!("{label}{bounded}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn reason_excerpt(reason: &str, limit: usize) -> String {
    const MARKER: &str = " [review reason truncated]";
    if reason.chars().count() <= limit {
        return reason.to_owned();
    }
    let mut excerpt = reason
        .chars()
        .take(limit.saturating_sub(MARKER.len()))
        .collect::<String>();
    excerpt.push_str(MARKER);
    excerpt
}

pub(super) fn aggregate(
    reviews: &[ReviewEvidence],
    decision: Decision,
) -> super::review::ReviewOutcome {
    let risk_class = reviews
        .first()
        .map(|r| r.result.judgment.risk_class)
        .filter(|risk| {
            reviews
                .iter()
                .all(|r| r.result.judgment.risk_class == *risk)
        });
    let verdict = recorded_verdict(decision);
    let follow_up = reviews
        .iter()
        .flat_map(|r| &r.result.judgment.findings)
        .filter(|f| f.category == super::review::structured::Category::Other)
        .map(|f| f.observed.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let reason = review_reasons(reviews.iter().map(|r| {
        (
            r.result.slot,
            r.result.judgment.verdict,
            r.result.judgment.reason.as_str(),
        )
    }));
    super::review::ReviewOutcome {
        verdict,
        risk_class,
        reason: (!reason.is_empty()).then_some(reason),
        follow_up: (!follow_up.is_empty()).then_some(follow_up),
        total_cost_usd: if reviews.is_empty() {
            None
        } else {
            reviews.iter().map(|r| r.result.total_cost_usd).sum()
        },
        token_usage: None,
        timed_out: false,
        process_success: verdict.is_some(),
    }
}

/// A defect a passing vote reported that no focused check confirmed or ruled
/// out.
pub(super) struct Unverified {
    pub round: u64,
    pub finding: super::review::structured::Finding,
    /// Whether it was reported about the commit asked about.
    at_head: bool,
    /// Whether the vote asked for changes. A fix answers that one.
    objection: bool,
}

/// The defects that votes with this verdict reported in one round and its own
/// checks leave open. A check is matched to a finding by name (#491).
pub(super) fn open_findings<'a>(
    reviews: &'a [ReviewEvidence],
    checks: &'a [CheckEvidence],
    verdict: ReviewVerdict,
) -> impl Iterator<Item = &'a super::review::structured::Finding> {
    reviews
        .iter()
        .filter(move |r| r.result.judgment.verdict == verdict)
        .flat_map(|r| &r.result.judgment.findings)
        .filter(|f| f.category != super::review::structured::Category::Other)
        .filter(|f| !verified(f, checks))
}

/// One reproduction settles a finding. Ruling it out takes every check it
/// names, since each may cover a different part of it.
fn verified(finding: &super::review::structured::Finding, checks: &[CheckEvidence]) -> bool {
    let outcome = |name: &String| {
        let mut named = checks.iter().filter(|c| c.check.name == *name);
        match (named.next(), named.next()) {
            (Some(c), None) => Some(&c.verification.outcome),
            _ => None,
        }
    };
    let names = &finding.proposed_checks;
    names
        .iter()
        .any(|n| outcome(n) == Some(&Outcome::Reproduced))
        || (!names.is_empty()
            && names
                .iter()
                .all(|n| outcome(n) == Some(&Outcome::NotReproduced)))
}

/// Every defect a passing vote reported about this PR, up to and including
/// round `through`, that no check has settled since. It holds the PR for a
/// human until a check settles it. A push, a new base, new issue text or a
/// later clean vote does not clear it, since none shows that it is gone. A check
/// that ran on another commit does not clear it either if the PR is back at the
/// commit it was reported about.
///
/// One from an earlier vote that asked for changes counts too, but only at the
/// same commit: a push is the answer to it, and the next reviewer sees it.
pub(super) fn unverified_findings(
    db: &crate::db::schema::Database,
    key: &super::snapshot::SnapshotKey,
    through: u64,
) -> Result<Vec<Unverified>, crate::error::MemoryError> {
    let mut open = unsettled_findings(db, key, through)?;
    open.retain(|u| !u.objection || (u.at_head && u.round < through));
    Ok(open)
}

/// The same with every finding from a vote that asked for changes. They do not
/// all hold the PR, but they describe what a check reproduces later.
pub(super) fn unsettled_findings(
    db: &crate::db::schema::Database,
    key: &super::snapshot::SnapshotKey,
    through: u64,
) -> Result<Vec<Unverified>, crate::error::MemoryError> {
    use crate::autopilot::assessment;
    let mut open: Vec<Unverified> = vec![];
    for round in 1..=through {
        // A missing round holds the PR on its own. See derive_stored().
        let Some(a) = assessment::by_round(db, &key.repo, key.issue, key.pr, round)? else {
            continue;
        };
        let reviews = assessment::review_results(db, &a.key, round)?;
        // A pass from a review that was set aside settles nothing. One from
        // the review still in progress does.
        let checks = if a.is_settled() || a.is_superseded() {
            replay_checks(db, &a)?
        } else {
            assessment::check_results(db, &a.key, round)?
        };
        let at_head = a.key.same_commit(key);
        open.retain(|u| (u.at_head && !at_head) || !verified(&u.finding, &checks));
        for verdict in [ReviewVerdict::Pass, ReviewVerdict::NeedsChanges] {
            open.extend(
                open_findings(&reviews, &checks, verdict).map(|f| Unverified {
                    round,
                    finding: f.clone(),
                    at_head,
                    objection: verdict == ReviewVerdict::NeedsChanges,
                }),
            );
        }
    }
    Ok(open)
}

/// Whether a check reproduced a defect at this head in any round up to and
/// including `through`, or may have. Only a new commit can fix that.
pub(super) fn reproduced_at_head(
    db: &crate::db::schema::Database,
    key: &super::snapshot::SnapshotKey,
    through: u64,
) -> Result<bool, crate::error::MemoryError> {
    Ok(reproduction_at_head(db, key, through)?.unwrap_or(true))
}

/// The same, but `None` if a missing round or a lost check result leaves it
/// unknown.
pub(super) fn reproduction_at_head(
    db: &crate::db::schema::Database,
    key: &super::snapshot::SnapshotKey,
    through: u64,
) -> Result<Option<bool>, crate::error::MemoryError> {
    use crate::autopilot::assessment;
    let mut reproduced = false;
    for round in 1..=through {
        let Some(a) = assessment::by_round(db, &key.repo, key.issue, key.pr, round)? else {
            return Ok(None);
        };
        if a.key.head != key.head {
            continue;
        }
        if a.missing_or_skipped
            .iter()
            .any(|m| super::coordinator::lost_check(m))
        {
            return Ok(None);
        }
        reproduced |= assessment::check_results(db, &a.key, round)?
            .iter()
            .any(|c| c.verification.outcome == Outcome::Reproduced);
    }
    Ok(Some(reproduced))
}

/// Whether every required vote is in and a reported defect is still
/// unverified. Such a round holds for a human. A reproduced defect still goes
/// to remediation.
pub(super) fn has_unverified_finding(
    db: &crate::db::schema::Database,
    a: &Assessment,
    selected: Slot,
) -> Result<bool, crate::error::MemoryError> {
    use crate::autopilot::assessment;
    if a.reviews.len() != a.required_roles.len()
        || unverified_findings(db, &a.key, a.round)?.is_empty()
    {
        return Ok(false);
    }
    let reviews = assessment::review_results(db, &a.key, a.round)?;
    let checks = assessment::check_results(db, &a.key, a.round)?;
    Ok(decide_detailed(a, selected, &reviews, &checks, &[]) != DecisionDetail::Remediate)
}

pub(super) fn settle_round(
    db: &crate::db::schema::Database,
    supplied: &Assessment,
    selected: Slot,
    dispatch_class: &str,
    round: Option<super::review::ReviewRound>,
    gate_green: bool,
) -> Result<(Decision, Option<String>), crate::error::MemoryError> {
    use crate::autopilot::assessment::{self, State};
    use crate::autopilot::review::{self, ReviewRecord};
    let decision = derive_stored(db, &supplied.key, selected, false)?;
    let reviews = assessment::review_results(db, &supplied.key, supplied.round)?;
    let checks = assessment::check_results(db, &supplied.key, supplied.round)?;
    let mut outcome = aggregate(&reviews, decision);
    // It is about a PR that has since changed, so no pass may post it there.
    if super::coordinator::unconfirmed(supplied) {
        outcome.follow_up = None;
    }
    if let Some(hosted) = &supplied.hosted {
        outcome.reason = Some(hosted.reason.clone());
    }
    let report_key = super::evidence_report::storage_key(supplied);
    let mut report = super::evidence_report::Report::load(db, supplied, selected, decision)?.0;
    report.drawer_id = Some(super::logical_drawer_id(&report_key));
    if decision == Decision::Remediate
        || (decision == Decision::Hold
            && reviews
                .iter()
                .any(|r| r.result.judgment.verdict == ReviewVerdict::NeedsChanges))
    {
        outcome.reason = report.review_context(outcome.reason.as_deref());
    }
    let judgment = outcome.judgment();
    let held_votes: Vec<_> = reviews
        .iter()
        // Votes on a PR that has since changed are no baseline for the next
        // review. The assessment still quotes their objections.
        .filter(|_| outcome.verdict.is_none() && !super::coordinator::outdated(supplied))
        .map(|r| r.result.judgment.verdict)
        .collect();
    let record = (outcome.verdict.is_some() || !held_votes.is_empty()).then(|| ReviewRecord {
        issue: super::IssueRef::new(&supplied.key.repo, supplied.key.issue),
        pr_number: supplied.key.pr,
        dispatch_class: dispatch_class.to_owned(),
        head_sha: Some(supplied.key.head.clone()),
        base_branch: Some(supplied.key.base_branch.clone()),
        outcome,
        decision: review::decide_merge(gate_green, dispatch_class, judgment),
        round,
    });
    let complete = supplied.reviews.len() == supplied.required_roles.len()
        && supplied.checks.len() == supplied.required_checks.len()
        && supplied.missing_or_skipped.is_empty()
        && checks.iter().all(|c| {
            !matches!(
                c.verification.outcome,
                Outcome::Skipped | Outcome::Inconclusive
            )
        });
    let state = if complete && decision != Decision::Hold {
        State::Complete
    } else {
        State::Held
    };
    let drawer = db.with_immediate_transaction(|tx| {
        super::write_current_tx(tx, &report_key, &serde_json::to_string(&report)?)?;
        assessment::settle_project_tx(
            db,
            tx,
            supplied,
            state,
            format!("{:?}", decision),
            record.as_ref().map(|r| (r, held_votes)),
        )
    })?;
    Ok((decision, drawer))
}

/// Machine-readable hold categories for coordinator reports. These are
/// diagnostic; the authoritative eligibility decision remains `decide`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldReason {
    Incomplete,
    Disagreement,
    Inconclusive,
    MissingReplay,
    MissingTierRequirements,
    UnlinkedFinding,
    HumanApproval,
    InvalidEvidence,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionDetail {
    Remediate,
    Hold(HoldReason),
    Satisfied,
}

pub fn decide_detailed(
    a: &Assessment,
    selected: Slot,
    reviews: &[ReviewEvidence],
    checks: &[CheckEvidence],
    carried: &[Replay],
) -> DecisionDetail {
    match decide(a, selected, reviews, checks, carried) {
        Decision::Remediate => DecisionDetail::Remediate,
        Decision::Satisfied => DecisionDetail::Satisfied,
        Decision::Hold => {
            let required = required_evidence(a.tier, selected);
            let mut available = reviews.iter().map(|r| r.result.slot).collect::<Vec<_>>();
            let missing_tier = (required.focused_checks && checks.is_empty())
                || !required.slots.iter().all(|slot| {
                    if let Some(i) = available.iter().position(|s| s == slot) {
                        available.remove(i);
                        true
                    } else {
                        false
                    }
                });
            let reason = if reviews.len() != a.required_roles.len()
                || checks.len() != a.required_checks.len()
                || !a.missing_or_skipped.is_empty()
            {
                HoldReason::Incomplete
            } else if missing_tier {
                HoldReason::MissingTierRequirements
            } else if reviews
                .iter()
                .filter(|r| r.result.judgment.verdict == ReviewVerdict::Pass)
                .flat_map(|r| &r.result.judgment.findings)
                .filter(|f| f.category != super::review::structured::Category::Other)
                .any(|f| {
                    !f.proposed_checks
                        .iter()
                        .any(|name| checks.iter().filter(|c| c.check.name == *name).count() == 1)
                })
            {
                HoldReason::UnlinkedFinding
            } else if checks.iter().any(|e| {
                matches!(
                    e.verification.outcome,
                    Outcome::Skipped | Outcome::Inconclusive
                )
            }) {
                HoldReason::Inconclusive
            } else if reviews
                .iter()
                .any(|r| r.result.judgment.verdict == ReviewVerdict::Pass)
                && reviews
                    .iter()
                    .any(|r| r.result.judgment.verdict == ReviewVerdict::NeedsChanges)
            {
                HoldReason::Disagreement
            } else if carried.iter().any(|old| {
                a.key.head == old.reproduced_head
                    || (old.unresolved
                        && !checks.iter().any(|e| {
                            e.check == old.check
                                && e.verification.key.head != old.reproduced_head
                                && e.verification.outcome == Outcome::NotReproduced
                                && e.verification.artifact.as_ref() == Some(&old.artifact)
                        }))
            }) {
                HoldReason::MissingReplay
            } else if a.tier == Tier::Deep
                && decide_inner(a, selected, reviews, checks, carried, false) == Decision::Satisfied
            {
                HoldReason::HumanApproval
            } else {
                HoldReason::InvalidEvidence
            };
            DecisionDetail::Hold(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autopilot::review::structured::Slot;
    use crate::autopilot::tier::Tier;

    #[test]
    fn tier_requirements_match_role_contract() {
        assert_eq!(
            required_evidence(Tier::Standard, Slot::Codex).slots,
            vec![Slot::Codex]
        );
        assert_eq!(
            required_evidence(Tier::Thorough, Slot::Muse).slots,
            vec![Slot::Opus]
        );
        let deep = required_evidence(Tier::Deep, Slot::Claude);
        assert_eq!(deep.slots, vec![Slot::Opus, Slot::Claude]);
        assert!(deep.human_approval);
        assert!(deep.focused_checks);
    }

    #[test]
    fn outcome_precedence_table() {
        use crate::autopilot::focused::Outcome;
        use crate::autopilot::review::ReviewVerdict::*;
        let rows = [
            (vec![Pass], vec![], true, false, Decision::Satisfied),
            (
                vec![Pass],
                vec![Outcome::Reproduced],
                true,
                false,
                Decision::Remediate,
            ),
            (
                vec![Pass, NeedsChanges],
                vec![Outcome::Reproduced],
                false,
                true,
                Decision::Remediate,
            ),
            (
                vec![Pass, NeedsChanges],
                vec![Outcome::NotReproduced],
                true,
                false,
                Decision::Hold,
            ),
            (
                vec![NeedsChanges],
                vec![Outcome::NotReproduced],
                true,
                false,
                Decision::Remediate,
            ),
            (vec![NeedsChanges], vec![], true, false, Decision::Remediate),
            (
                vec![Pass],
                vec![Outcome::Inconclusive],
                true,
                false,
                Decision::Hold,
            ),
            (
                vec![Pass],
                vec![Outcome::Skipped],
                true,
                false,
                Decision::Hold,
            ),
            (vec![Pass], vec![], false, false, Decision::Hold),
            (vec![Pass], vec![], true, true, Decision::Hold),
        ];
        for (verdicts, checks, complete, unresolved, expected) in rows {
            assert_eq!(
                decide_outcome(&verdicts, &checks, complete, unresolved),
                expected
            );
        }
    }

    fn fixture() -> (
        super::super::assessment::Assessment,
        super::super::assessment::ReviewEvidence,
        super::super::assessment::CheckEvidence,
    ) {
        use crate::autopilot::{
            assessment::{
                Assessment, CheckEvidence, ReviewEvidence, ReviewRequest, SourceIdentity,
            },
            focused::{Artifact, Check, Outcome, TestFile, Verification},
            review::{
                structured::{Category, Finding, Judgment, ReviewerResult},
                ReviewVerdict, RiskClass,
            },
            snapshot::SnapshotKey,
        };
        let key = SnapshotKey {
            repo: "o/r".into(),
            issue: 1,
            pr: 2,
            base_branch: "main".into(),
            base: "b".into(),
            head: "h".into(),
            merge_base: "b".into(),
            requirements_sha256: "x".into(),
            policy_version: 1,
            policy_sha256: String::new(),
            minimum: Tier::Standard,
        };
        let request = ReviewRequest::new("one", Slot::Codex, "prompt", "model", "config");
        let check = Check {
            name: "regression".into(),
            file: Some(TestFile {
                path: "tests/regression.rs".into(),
                source: "#[test] fn regression() {}".into(),
            }),
        };
        let assessment = Assessment::new(
            1,
            key.clone(),
            Tier::Standard,
            vec![],
            vec![request.clone()],
            vec![check.clone()],
        );
        let review = ReviewEvidence {
            key: key.clone(),
            request,
            source: SourceIdentity {
                provider: "local".into(),
                repo: key.repo.clone(),
                pr: key.pr,
                review_id: "1".into(),
                commit: key.head.clone(),
            },
            result: ReviewerResult {
                slot: Slot::Codex,
                requested_model: "model".into(),
                actual_model: "model".into(),
                reviewed_sha: key.head.clone(),
                judgment: Judgment {
                    verdict: ReviewVerdict::Pass,
                    risk_class: RiskClass::Documentation,
                    reason: "ok".into(),
                    findings: vec![Finding {
                        location: "x".into(),
                        expected: "x".into(),
                        observed: "y".into(),
                        reproduction_steps: vec![],
                        category: Category::Correctness,
                        proposed_checks: vec!["regression".into()],
                    }],
                },
                total_cost_usd: None,
            },
        };
        let verification = Verification {
            command: None,
            key,
            check_digest: Some(check.fingerprint()),
            outcome: Outcome::NotReproduced,
            reason: "passed".into(),
            exit_code: Some(0),
            artifact: Some(Artifact {
                check: check.clone(),
                argv: [
                    "/toolchain/bin/cargo",
                    "test",
                    "--test",
                    "regression",
                    "--message-format=json",
                    "--no-fail-fast",
                    "regression",
                    "--",
                    "--exact",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            }),
        };
        (
            assessment,
            review,
            CheckEvidence {
                check,
                verification,
            },
        )
    }

    #[test]
    fn evidence_requires_finding_link_and_snapshot_and_ignores_saved_decision() {
        use crate::autopilot::focused::Outcome;
        let (mut a, mut r, mut c) = fixture();
        a.decision = Some("pass".into());
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &[]
            ),
            Decision::Satisfied
        );
        r.result.judgment.findings[0].proposed_checks.clear();
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &[]
            ),
            Decision::Hold
        );
        c.verification.outcome = Outcome::Reproduced;
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &[]
            ),
            Decision::Remediate
        );
        c.verification.key.head = "old".into();
        assert_eq!(decide(&a, Slot::Codex, &[r], &[c], &[]), Decision::Hold);
    }

    #[test]
    fn carried_reproduction_requires_exact_replay_and_artifact() {
        use crate::autopilot::focused::Outcome;
        let (mut a, r, mut c) = fixture();
        let old = c.clone();
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &[Replay {
                    check: old.check.clone(),
                    artifact: old.verification.artifact.clone().unwrap(),
                    reproduced_head: "old".into(),
                    unresolved: true
                }]
            ),
            Decision::Satisfied
        );
        c.check
            .file
            .as_mut()
            .unwrap()
            .source
            .push_str(" // changed");
        c.verification.check_digest = Some(c.check.fingerprint());
        c.verification.artifact.as_mut().unwrap().check = c.check.clone();
        a.required_checks = vec![c.check.clone()];
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                &[c],
                &[Replay {
                    check: old.check.clone(),
                    artifact: old.verification.artifact.clone().unwrap(),
                    reproduced_head: "old".into(),
                    unresolved: true
                }]
            ),
            Decision::Hold
        );
        let mut missing = old.clone();
        missing.verification.outcome = Outcome::Reproduced;
        missing.verification.artifact = None;
        assert_eq!(
            replay_requirements(&[vec![missing]]),
            Err(ReplayError::MissingArtifact)
        );
        let mut reproduced = old.clone();
        reproduced.verification.outcome = Outcome::Reproduced;
        assert_eq!(
            replay_requirements(&[vec![reproduced.clone()], vec![old.clone()]])
                .unwrap()
                .len(),
            1
        );
        let mut fixed = old;
        fixed.verification.key.head = "fixed".into();
        let history = replay_requirements(&[vec![reproduced], vec![fixed]]).unwrap();
        assert_eq!(history.len(), 1);
        assert!(!history[0].unresolved);
    }

    #[test]
    fn reproduced_rounds_count_toward_limit() {
        use crate::autopilot::{
            remediate,
            review::{RecordedReviewSummary, ReviewVerdict, RiskClass},
        };
        let (a, r, mut c) = fixture();
        c.verification.outcome = Outcome::Reproduced;
        let rows: Vec<_> = (1..=3)
            .map(|i| RecordedReviewSummary {
                issue: "o/r#1".into(),
                pr_number: 2,
                dispatch_class: "documentation".into(),
                head_sha: Some(format!("h{i}")),
                base_branch: Some("main".into()),
                verdict: recorded_verdict(decide(
                    &a,
                    Slot::Codex,
                    std::slice::from_ref(&r),
                    std::slice::from_ref(&c),
                    &[],
                )),
                risk_class: Some(RiskClass::Documentation),
                reason: None,
                follow_up: None,
                round: None,
                timed_out: false,
                process_success: true,
                recorded_at: format!("{i}"),
                write_seq: i,
            })
            .collect();
        assert_eq!(
            remediate::consecutive_needs_changes(&rows, "o/r#1", 2, None).len(),
            remediate::DEFAULT_MAX_REVIEW_ROUNDS as usize
        );
        assert_eq!(
            recorded_verdict(Decision::Satisfied),
            Some(ReviewVerdict::Pass)
        );
        assert_eq!(recorded_verdict(Decision::Hold), None);
    }

    #[test]
    fn eligibility_never_widens_for_any_existing_gate_class_or_verdict() {
        use crate::autopilot::review::{self, ReviewJudgment, ReviewVerdict, RiskClass};
        let classes = [
            RiskClass::Documentation,
            RiskClass::DependencyBump,
            RiskClass::MechanicalRename,
            RiskClass::TestOnly,
            RiskClass::Logic,
            RiskClass::Protocol,
            RiskClass::Security,
            RiskClass::PublicApi,
        ];
        for gate in [false, true] {
            for dispatch in classes
                .iter()
                .map(|class| class.as_str())
                .chain(["invalid", ""])
            {
                for class in classes.into_iter().map(Some).chain([None]) {
                    for verdict in [
                        None,
                        Some(ReviewVerdict::Pass),
                        Some(ReviewVerdict::NeedsChanges),
                    ] {
                        for success in [false, true] {
                            let judgment = ReviewJudgment {
                                process_success: success,
                                verdict,
                                risk_class: class,
                            };
                            let old = review::decide_merge(gate, dispatch, judgment);
                            for evidence in
                                [Decision::Hold, Decision::Remediate, Decision::Satisfied]
                            {
                                assert_eq!(
                                    eligible_to_merge(gate, dispatch, judgment, evidence),
                                    evidence == Decision::Satisfied && old.is_eligible()
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn stored_decision_is_recomputed_from_durable_evidence() {
        use crate::autopilot::{assessment, focused::Outcome};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("evidence.sqlite")).unwrap();
        db.migrate().unwrap();
        let (a, r, mut c) = fixture();
        c.verification.outcome = Outcome::Reproduced;
        assessment::create(&db, &a).unwrap();
        assessment::record_review(&db, &a.key, a.round, &r).unwrap();
        assessment::record_check(&db, &a.key, a.round, &c).unwrap();
        let latest = assessment::latest(&db, &a.key.repo, a.key.issue, a.key.pr)
            .unwrap()
            .unwrap();
        assessment::settle(&db, &latest, assessment::State::Complete, "pass".into()).unwrap();
        assert_eq!(
            decide_stored(&db, &a.key, Slot::Codex).unwrap(),
            Decision::Remediate
        );
        let mut stale = a.key.clone();
        stale.head = "other".into();
        assert_eq!(
            decide_stored(&db, &stale, Slot::Codex).unwrap(),
            Decision::Hold
        );
    }

    #[test]
    fn missing_artifact_holds_and_nonblocking_observation_needs_no_check() {
        use crate::autopilot::review::structured::Category;
        let (mut a, mut r, mut c) = fixture();
        let artifact = c.verification.artifact.take().unwrap();
        let replay = Replay {
            check: c.check.clone(),
            artifact,
            reproduced_head: "old".into(),
            unresolved: true,
        };
        assert_eq!(
            decide(&a, Slot::Codex, std::slice::from_ref(&r), &[c], &[replay]),
            Decision::Hold
        );
        a.required_checks.clear();
        r.result.judgment.findings[0].category = Category::Other;
        r.result.judgment.findings[0].proposed_checks.clear();
        assert_eq!(decide(&a, Slot::Codex, &[r], &[], &[]), Decision::Satisfied);
    }

    #[test]
    fn hold_report_identifies_missing_check_and_human_review() {
        let (a, r, _) = fixture();
        assert_eq!(
            decide_detailed(&a, Slot::Codex, &[r], &[], &[]),
            DecisionDetail::Hold(HoldReason::Incomplete)
        );
    }

    #[test]
    fn stored_unsettled_clean_evidence_cannot_authorize_merge() {
        use crate::autopilot::assessment;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("evidence.sqlite")).unwrap();
        db.migrate().unwrap();
        let (a, r, c) = fixture();
        assessment::create(&db, &a).unwrap();
        assessment::record_review(&db, &a.key, a.round, &r).unwrap();
        assessment::record_check(&db, &a.key, a.round, &c).unwrap();
        assert_eq!(
            decide_stored(&db, &a.key, Slot::Codex).unwrap(),
            Decision::Hold
        );
    }

    #[test]
    fn deep_invalid_evidence_is_not_reported_as_human_approval_only() {
        use crate::autopilot::{assessment::ReviewRequest, review::structured::OPUS_MODEL};
        let (mut a, r, mut c) = fixture();
        a.tier = Tier::Deep;
        let opus_request = ReviewRequest::new("opus", Slot::Opus, "p", OPUS_MODEL, "c");
        a.required_roles.push(opus_request.clone());
        let mut opus = r.clone();
        opus.request = opus_request;
        opus.result.slot = Slot::Opus;
        opus.result.requested_model = OPUS_MODEL.into();
        opus.result.actual_model = OPUS_MODEL.into();
        opus.source.review_id = "2".into();
        c.verification.key.head = "stale".into();
        assert_eq!(
            decide_detailed(&a, Slot::Codex, &[r, opus], &[c], &[]),
            DecisionDetail::Hold(HoldReason::InvalidEvidence)
        );
    }

    #[test]
    fn ordinary_needs_changes_does_not_overrule_missing_history_or_unsettled_state() {
        use crate::autopilot::{assessment, review::ReviewVerdict};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("a.sqlite")).unwrap();
        db.migrate().unwrap();
        let (mut a, mut r, c) = fixture();
        a.round = 2;
        r.result.judgment.verdict = ReviewVerdict::NeedsChanges;
        assessment::create(&db, &a).unwrap();
        assessment::record_review(&db, &a.key, a.round, &r).unwrap();
        assessment::record_check(&db, &a.key, a.round, &c).unwrap();
        assert_eq!(
            decide_stored(&db, &a.key, Slot::Codex).unwrap(),
            Decision::Hold
        );
        let latest = assessment::latest(&db, &a.key.repo, a.key.issue, a.key.pr)
            .unwrap()
            .unwrap();
        assessment::settle(
            &db,
            &latest,
            assessment::State::Complete,
            "needs_changes".into(),
        )
        .unwrap();
        assert_eq!(
            decide_stored(&db, &a.key, Slot::Codex).unwrap(),
            Decision::Hold
        );
    }

    #[test]
    fn deep_complete_clean_evidence_requires_human() {
        use crate::autopilot::{assessment::ReviewRequest, review::structured::OPUS_MODEL};
        let (mut a, r, c) = fixture();
        a.tier = Tier::Deep;
        let req = ReviewRequest::new("opus", Slot::Opus, "p", OPUS_MODEL, "c");
        a.required_roles.push(req.clone());
        let mut opus = r.clone();
        opus.request = req;
        opus.result.slot = Slot::Opus;
        opus.result.requested_model = OPUS_MODEL.into();
        opus.result.actual_model = OPUS_MODEL.into();
        opus.source.review_id = "2".into();
        assert_eq!(
            decide_detailed(&a, Slot::Codex, &[r, opus], &[c], &[]),
            DecisionDetail::Hold(HoldReason::HumanApproval)
        );
    }

    #[test]
    fn durable_projection_records_one_needs_changes_per_round() {
        use crate::autopilot::{assessment, focused::Outcome, remediate, review, IssueRef};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("a.sqlite")).unwrap();
        db.migrate().unwrap();
        for round in 1..=3 {
            let (mut a, mut r, mut c) = fixture();
            a.round = round;
            a.key.head = format!("h{round}");
            r.key = a.key.clone();
            r.source.commit = a.key.head.clone();
            r.source.review_id = format!("{round}");
            r.result.reviewed_sha = a.key.head.clone();
            c.verification.key = a.key.clone();
            c.verification.outcome = Outcome::Reproduced;
            assessment::create(&db, &a).unwrap();
            assessment::record_review(&db, &a.key, round, &r).unwrap();
            assessment::record_check(&db, &a.key, round, &c).unwrap();
            let latest = assessment::latest(&db, &a.key.repo, a.key.issue, a.key.pr)
                .unwrap()
                .unwrap();
            assert_eq!(
                settle_and_project(&db, &latest, Slot::Codex, "logic").unwrap(),
                Decision::Remediate
            );
            assert!(settle_and_project(&db, &latest, Slot::Codex, "logic").is_err());
        }
        let issue = IssueRef::new("o/r", 1);
        let rows = review::reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            remediate::consecutive_needs_changes(&rows, &issue.canonical(), 2, None).len(),
            3
        );
        assert_eq!(
            remediate::arm_remediation(
                &db,
                &remediate::ArmRequest {
                    issue: &issue,
                    pr_number: 2,
                    head_sha: "h3",
                    findings: None,
                    attempt_cap: 5,
                    max_review_rounds: 3,
                }
            )
            .unwrap(),
            remediate::ArmOutcome::RoundLimitReached {
                rounds: 3,
                limit: 3
            }
        );
    }

    #[test]
    fn passing_named_check_requires_no_artifact_on_current_snapshot() {
        let (mut a, r, mut c) = fixture();
        c.check.file = None;
        c.verification.check_digest = Some(c.check.fingerprint());
        c.verification.artifact = None;
        a.required_checks = vec![c.check.clone()];
        assert_eq!(
            decide(&a, Slot::Codex, &[r], &[c], &[]),
            Decision::Satisfied
        );
    }

    #[test]
    fn reverting_to_a_previously_reproduced_head_remains_blocked_after_a_pass() {
        use crate::autopilot::focused::Outcome;
        let (mut a, mut r, mut c) = fixture();
        r.result.judgment.findings.clear();
        c.verification.outcome = Outcome::Reproduced;
        let first = c.clone();
        c.verification.key.head = "fixed".into();
        c.verification.outcome = Outcome::NotReproduced;
        let carried = replay_requirements(&[vec![first], vec![c]]).unwrap();
        a.required_checks.clear();
        assert_eq!(decide(&a, Slot::Codex, &[r], &[], &carried), Decision::Hold);
    }

    #[test]
    fn holds_report_unlinked_findings_and_missing_tier_requirements() {
        let (mut a, mut r, c) = fixture();
        r.result.judgment.findings[0].proposed_checks.clear();
        assert_eq!(
            decide_detailed(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &[]
            ),
            DecisionDetail::Hold(HoldReason::UnlinkedFinding)
        );
        a.tier = Tier::Thorough;
        a.required_checks.clear();
        r.result.judgment.findings.clear();
        assert_eq!(
            decide_detailed(&a, Slot::Codex, &[r], &[], &[]),
            DecisionDetail::Hold(HoldReason::MissingTierRequirements)
        );
    }

    #[test]
    fn stored_replay_survives_retarget_and_prevents_rollback() {
        use crate::autopilot::{assessment, focused::Outcome};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("history.sqlite")).unwrap();
        db.migrate().unwrap();
        for round in 1..=3 {
            let (mut a, mut r, mut c) = fixture();
            a.round = round;
            a.key.head = if round == 2 { "fixed" } else { "h" }.into();
            a.key.base_branch = if round == 1 { "main" } else { "release" }.into();
            r.key = a.key.clone();
            r.source.commit = a.key.head.clone();
            r.source.review_id = format!("{round}");
            r.result.reviewed_sha = a.key.head.clone();
            c.verification.key = a.key.clone();
            if round == 1 {
                c.verification.outcome = Outcome::Reproduced;
            }
            if round == 3 {
                a.required_checks.clear();
                r.result.judgment.findings.clear();
            }
            assessment::create(&db, &a).unwrap();
            assessment::record_review(&db, &a.key, round, &r).unwrap();
            if round != 3 {
                assessment::record_check(&db, &a.key, round, &c).unwrap();
            }
            let latest = assessment::latest(&db, &a.key.repo, a.key.issue, a.key.pr)
                .unwrap()
                .unwrap();
            assessment::settle(
                &db,
                &latest,
                assessment::State::Complete,
                "saved pass".into(),
            )
            .unwrap();
            let expected = match round {
                1 => Decision::Remediate,
                2 => Decision::Satisfied,
                _ => Decision::Hold,
            };
            assert_eq!(decide_stored(&db, &a.key, Slot::Codex).unwrap(), expected);
        }
    }

    #[test]
    fn uncheckable_needs_changes_does_not_waive_thorough_evidence() {
        use crate::autopilot::{
            assessment::ReviewRequest,
            review::{structured::OPUS_MODEL, ReviewVerdict},
        };
        let (mut a, mut r, _) = fixture();
        a.tier = Tier::Thorough;
        a.required_checks.clear();
        let req = ReviewRequest::new("opus", Slot::Opus, "p", OPUS_MODEL, "c");
        a.required_roles = vec![req.clone()];
        r.request = req;
        r.result.slot = Slot::Opus;
        r.result.requested_model = OPUS_MODEL.into();
        r.result.actual_model = OPUS_MODEL.into();
        r.result.judgment.verdict = ReviewVerdict::NeedsChanges;
        r.result.judgment.findings[0].proposed_checks.clear();
        assert_eq!(decide(&a, Slot::Codex, &[r], &[], &[]), Decision::Hold);
    }

    #[test]
    fn replay_with_different_command_never_clears_original_reproduction() {
        let (mut a, mut r, mut c) = fixture();
        c.verification.outcome = Outcome::Reproduced;
        let original = c.clone();
        let carried = replay_requirements(&[vec![original.clone()]]).unwrap();
        a.key.head = "fixed".into();
        r.key = a.key.clone();
        r.source.commit = a.key.head.clone();
        r.result.reviewed_sha = a.key.head.clone();
        c.verification.key = a.key.clone();
        c.verification.outcome = Outcome::NotReproduced;
        c.verification
            .artifact
            .as_mut()
            .unwrap()
            .argv
            .push("--workspace".into());
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &carried
            ),
            Decision::Hold
        );
        let history = replay_requirements(&[vec![original.clone()], vec![c.clone()]]).unwrap();
        assert!(history.iter().all(|item| item.unresolved));
        c.verification.artifact = original.verification.artifact.clone();
        c.verification.artifact.as_mut().unwrap().argv[0] = "/other/bin/cargo".into();
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &carried
            ),
            Decision::Hold
        );
        let history = replay_requirements(&[vec![original.clone()], vec![c.clone()]]).unwrap();
        assert!(history.iter().all(|item| item.unresolved));
        c.verification.artifact = original.verification.artifact;
        assert_eq!(
            decide(&a, Slot::Codex, &[r], &[c], &carried),
            Decision::Satisfied
        );
    }

    #[test]
    fn reproduction_reopens_only_matching_command_artifact() {
        let (_, _, mut a_fail) = fixture();
        a_fail.verification.key.head = "h1".into();
        a_fail.verification.outcome = Outcome::Reproduced;
        let mut a_pass = a_fail.clone();
        a_pass.verification.key.head = "h2".into();
        a_pass.verification.outcome = Outcome::NotReproduced;
        let mut b_fail = a_fail.clone();
        b_fail.verification.key.head = "h3".into();
        b_fail
            .verification
            .artifact
            .as_mut()
            .unwrap()
            .argv
            .push("--workspace".into());
        let mut b_pass = b_fail.clone();
        b_pass.verification.key.head = "h4".into();
        b_pass.verification.outcome = Outcome::NotReproduced;
        let history =
            replay_requirements(&[vec![a_fail], vec![a_pass], vec![b_fail], vec![b_pass]]).unwrap();
        assert_eq!(history.len(), 2);
        assert!(history.iter().all(|item| !item.unresolved));
    }

    #[test]
    fn mixed_case_repo_uses_same_assessment_history() {
        use crate::autopilot::{assessment, focused::Outcome};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("case.sqlite")).unwrap();
        db.migrate().unwrap();
        let (mut first, mut r, mut c) = fixture();
        first.key.repo = "O/R".into();
        r.key = first.key.clone();
        r.source.repo = first.key.repo.clone();
        c.verification.key = first.key.clone();
        c.verification.outcome = Outcome::Reproduced;
        assessment::create(&db, &first).unwrap();
        assessment::record_review(&db, &first.key, 1, &r).unwrap();
        assessment::record_check(&db, &first.key, 1, &c).unwrap();
        let latest = assessment::latest(&db, "o/r", 1, 2).unwrap().unwrap();
        assessment::settle(
            &db,
            &latest,
            assessment::State::Complete,
            "needs_changes".into(),
        )
        .unwrap();
        let (mut second, mut review, _) = fixture();
        second.round = 2;
        second.key.head = "fixed".into();
        second.required_checks.clear();
        review.key = second.key.clone();
        review.source.commit = second.key.head.clone();
        review.source.review_id = "2".into();
        review.result.reviewed_sha = second.key.head.clone();
        review.result.judgment.findings.clear();
        assessment::create(&db, &second).unwrap();
        assessment::record_review(&db, &second.key, 2, &review).unwrap();
        let latest = assessment::latest(&db, "O/r", 1, 2).unwrap().unwrap();
        assessment::settle(&db, &latest, assessment::State::Complete, "pass".into()).unwrap();
        assert_eq!(
            decide_stored(&db, &second.key, Slot::Codex).unwrap(),
            Decision::Hold
        );
    }

    #[test]
    fn legacy_noncanonical_assessment_cannot_be_silently_ignored() {
        use crate::autopilot::assessment;
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("legacy.sqlite")).unwrap();
        db.migrate().unwrap();
        let (mut old, _, _) = fixture();
        old.key.repo = "O/R".into();
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&("O/R", 1u64, 2u64, 1u64)).unwrap())
        );
        super::super::write_current(
            &db,
            &format!("assessment:v1:round:{digest}"),
            &serde_json::to_string(&old).unwrap(),
        )
        .unwrap();
        assert!(assessment::latest(&db, "o/r", 1, 2).is_err());
        assert!(assessment::create(&db, &fixture().0).is_err());
    }

    #[test]
    fn projection_hold_pass_and_stale_revision_are_atomic() {
        use crate::autopilot::{assessment, review, IssueRef};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("projection.sqlite")).unwrap();
        db.migrate().unwrap();
        let (mut a, mut r, c) = fixture();
        assessment::create(&db, &a).unwrap();
        assert_eq!(
            settle_and_project(&db, &a, Slot::Codex, "logic").unwrap(),
            Decision::Hold
        );
        let issue = IssueRef::new("o/r", 1);
        assert!(review::reviews_for_issue(&db, &issue).unwrap().is_empty());
        a.round = 2;
        a.key.head = "h2".into();
        r.key = a.key.clone();
        r.source.commit = a.key.head.clone();
        r.result.reviewed_sha = a.key.head.clone();
        let mut c = c;
        c.verification.key = a.key.clone();
        assessment::create(&db, &a).unwrap();
        assessment::record_review(&db, &a.key, 2, &r).unwrap();
        assessment::record_check(&db, &a.key, 2, &c).unwrap();
        assert!(settle_and_project(&db, &a, Slot::Codex, "logic").is_err());
        assert!(review::reviews_for_issue(&db, &issue).unwrap().is_empty());
        let latest = assessment::latest(&db, "o/r", 1, 2).unwrap().unwrap();
        assert_eq!(
            settle_and_project(&db, &latest, Slot::Codex, "logic").unwrap(),
            Decision::Satisfied
        );
        let rows = review::reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].verdict, Some(ReviewVerdict::Pass));
    }

    #[test]
    fn earlier_pending_or_unreplayable_round_holds_later_needs_changes() {
        use crate::autopilot::{assessment, review::ReviewVerdict};
        for mode in ["incomplete", "deferred", "missing_artifact"] {
            let dir = tempfile::tempdir().unwrap();
            let db = crate::db::schema::Database::open(&dir.path().join("history.sqlite")).unwrap();
            db.migrate().unwrap();
            let (first, r, mut c) = fixture();
            assessment::create(&db, &first).unwrap();
            if mode == "deferred" {
                assessment::defer(&db, &first.key, 1, vec!["budget".into()]).unwrap();
            }
            if mode == "missing_artifact" {
                c.verification.outcome = Outcome::Reproduced;
                c.verification.artifact = None;
                assessment::record_review(&db, &first.key, 1, &r).unwrap();
                assessment::record_check(&db, &first.key, 1, &c).unwrap();
                let latest = assessment::latest(&db, "o/r", 1, 2).unwrap().unwrap();
                assessment::settle(
                    &db,
                    &latest,
                    assessment::State::Complete,
                    "needs_changes".into(),
                )
                .unwrap();
            }
            let (mut next, mut review, mut check) = fixture();
            next.round = 2;
            next.key.head = "next".into();
            review.key = next.key.clone();
            review.source.commit = next.key.head.clone();
            review.source.review_id = "new".into();
            review.result.reviewed_sha = next.key.head.clone();
            review.result.judgment.verdict = ReviewVerdict::NeedsChanges;
            check.verification.key = next.key.clone();
            assessment::create(&db, &next).unwrap();
            assessment::record_review(&db, &next.key, 2, &review).unwrap();
            assessment::record_check(&db, &next.key, 2, &check).unwrap();
            let latest = assessment::latest(&db, "o/r", 1, 2).unwrap().unwrap();
            assessment::settle(
                &db,
                &latest,
                assessment::State::Complete,
                "needs_changes".into(),
            )
            .unwrap();
            assert_eq!(
                decide_stored(&db, &next.key, Slot::Codex).unwrap(),
                Decision::Hold,
                "{mode}"
            );
        }
    }

    #[test]
    fn review_source_claim_is_case_insensitive() {
        use crate::autopilot::assessment;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("claim.sqlite")).unwrap();
        db.migrate().unwrap();
        let (mut first, mut r, _) = fixture();
        first.key.repo = "O/R".into();
        r.key = first.key.clone();
        r.source.repo = "O/R".into();
        assessment::create(&db, &first).unwrap();
        assessment::record_review(&db, &first.key, 1, &r).unwrap();
        let (mut second, duplicate, _) = fixture();
        second.round = 2;
        assessment::create(&db, &second).unwrap();
        assert!(assessment::record_review(&db, &second.key, 2, &duplicate).is_err());
    }

    #[test]
    fn superseded_assessment_cannot_project_a_review() {
        use crate::autopilot::{assessment, review, IssueRef};
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("superseded.sqlite")).unwrap();
        db.migrate().unwrap();
        let (first, r, c) = fixture();
        assessment::create(&db, &first).unwrap();
        assessment::record_review(&db, &first.key, 1, &r).unwrap();
        assessment::record_check(&db, &first.key, 1, &c).unwrap();
        let supplied = assessment::latest(&db, "o/r", 1, 2).unwrap().unwrap();
        let (mut newer, _, _) = fixture();
        newer.round = 2;
        newer.key.head = "new".into();
        assessment::create(&db, &newer).unwrap();
        assert!(settle_and_project(&db, &supplied, Slot::Codex, "logic").is_err());
        assert!(review::reviews_for_issue(&db, &IssueRef::new("o/r", 1))
            .unwrap()
            .is_empty());
        assert_eq!(
            assessment::by_round(&db, "o/r", 1, 2, 1)
                .unwrap()
                .unwrap()
                .state,
            assessment::State::Incomplete
        );
    }
    #[test]
    fn under_tier_risk_and_invalid_selection_hold_but_reproduction_wins() {
        use crate::autopilot::review::RiskClass;
        let (a, mut r, mut c) = fixture();
        r.result.judgment.risk_class = RiskClass::DependencyBump;
        assert_eq!(
            decide(
                &a,
                Slot::Codex,
                std::slice::from_ref(&r),
                std::slice::from_ref(&c),
                &[]
            ),
            Decision::Hold
        );
        c.verification.outcome = Outcome::Reproduced;
        assert_eq!(decide(&a, Slot::Opus, &[r], &[c], &[]), Decision::Remediate);
        let (a, r, c) = fixture();
        assert_eq!(decide(&a, Slot::Opus, &[r], &[c], &[]), Decision::Hold);
    }
    #[test]
    fn standard_uncheckable_security_finding_remediates_when_tier_is_met() {
        use crate::autopilot::review::structured::Category;
        let (mut a, mut r, _) = fixture();
        a.required_checks.clear();
        r.result.judgment.verdict = ReviewVerdict::NeedsChanges;
        r.result.judgment.findings[0].category = Category::Security;
        r.result.judgment.findings[0].proposed_checks.clear();
        assert_eq!(decide(&a, Slot::Codex, &[r], &[], &[]), Decision::Remediate);
    }
    #[test]
    fn malformed_unrelated_assessment_does_not_block_other_repo() {
        use crate::autopilot::assessment;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::schema::Database::open(&dir.path().join("other.sqlite")).unwrap();
        db.migrate().unwrap();
        super::super::write_current(&db, "assessment:v1:round:bad", "not json").unwrap();
        assessment::create(&db, &fixture().0).unwrap();
        assert!(assessment::latest(&db, "o/r", 1, 2).unwrap().is_some());
    }
}
