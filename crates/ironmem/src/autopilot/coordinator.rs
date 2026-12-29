//! Live review lifecycle shared by the manual command and the Lead.
//! A snapshot, not a branch name, identifies work that may be resumed.
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::autopilot::assessment::{
    self, Assessment, CheckEvidence, ReviewBatch, ReviewEvidence, ReviewFailure, SourceIdentity,
    State,
};
use crate::autopilot::budget::ReviewLimits;
use crate::autopilot::focused::{self, Artifact, Check};
use crate::autopilot::gh::GhRunner;
use crate::autopilot::review::{
    self, round,
    structured::{Category, Request, ReviewError, Slot, OPUS_MODEL},
    PrReview, ReviewOutcome, ReviewRequest, ReviewRound, ReviewerKind,
};
use crate::autopilot::snapshot::{Snapshot, SnapshotKey};
use crate::autopilot::tier::{reviewer_risk_floor, Selection, Tier};
use crate::autopilot::{evidence, gate_config, IssueRef};
use crate::db::schema::Database;
use crate::error::MemoryError;

/// Per role, including the first unavailable attempt. A budget deferral costs no attempt.
const ROLE_ATTEMPTS: usize = 3;
const SUPERSEDED: &str = "superseded snapshot";

/// A pending round retired because the snapshot moved. It was never judged,
/// even though its state is `Held`. A crash before the next round is created
/// can leave it as the latest one.
pub(super) fn superseded(a: &Assessment) -> bool {
    a.decision.as_deref() == Some(SUPERSEDED)
}

/// Untrusted proposals cannot multiply the whole verification deadline.
const MAX_PROPOSALS: usize = 5;

#[derive(Debug, Clone, clap::Args)]
pub struct Settings {
    #[arg(skip)]
    pub reviewer: ReviewerKind,
    #[arg(skip)]
    pub model: Option<String>,
    /// Required exact deployment for the Opus role.
    #[arg(long,default_value=OPUS_MODEL)]
    pub opus_model: String,
    /// Floor only. Diff and reviewer risk may increase review depth.
    #[arg(long = "minimum-tier", value_enum, default_value = "standard")]
    pub minimum: Tier,
    /// Additional sensitive repository path or directory (repeatable).
    #[arg(long = "sensitive-path")]
    pub sensitive_paths: Vec<String>,
    /// Maximum dollars reserved per Claude session.
    #[arg(long = "max-review-budget-usd", default_value_t = 2.0)]
    pub max_budget_usd: f64,
    #[arg(long, default_value_t = 1200)]
    pub verification_timeout_secs: u64,
    #[arg(long, default_value_t = 1200)]
    pub review_timeout_secs: u64,
    /// Exact Rust test name or trusted Check JSON including a new tests/*.rs file.
    #[arg(long = "focused-check",value_parser=parse_check)]
    pub focused_checks: Vec<Check>,
    /// Absolute trusted toolchain directory containing cargo, rustc and rustdoc.
    #[arg(long)]
    pub toolchain_bin: Option<PathBuf>,
}

// Only the operator may supply code. Reviewer proposals are always selectors.
fn parse_check(value: &str) -> Result<Check, String> {
    let check = if value.trim_start().starts_with('{') {
        serde_json::from_str(value).map_err(|_| "expected a focused Check JSON object")?
    } else {
        Check {
            name: value.into(),
            file: None,
        }
    };
    if check.target().is_err() || !assessment::safe_check(&check) {
        return Err("invalid or unsafe focused check".into());
    }
    Ok(check)
}

impl Settings {
    fn review_timeout(&self) -> Duration {
        Duration::from_secs(self.review_timeout_secs).min(review::REVIEW_TIMEOUT)
    }

    pub fn validate(&self) -> Result<(), MemoryError> {
        self.reviewer.validate_model(self.model.as_deref())?;
        if self.opus_model != OPUS_MODEL
            || self.model.as_ref().is_some_and(|m| {
                m.trim().is_empty() || m.starts_with('-') || super::scrub::scrub_secrets(m).1
            })
        {
            return Err(MemoryError::Config(format!(
                "invalid review model or unverified Opus deployment (expected {OPUS_MODEL})"
            )));
        }
        if !self.max_budget_usd.is_finite()
            || self.max_budget_usd <= 0.0
            || self.verification_timeout_secs == 0
            || self.review_timeout_secs == 0
        {
            return Err(MemoryError::Config(
                "review budgets and timeouts must be finite and positive".into(),
            ));
        }
        if self
            .toolchain_bin
            .as_ref()
            .is_some_and(|p| !p.is_absolute())
            || self.sensitive_paths.iter().any(|p| {
                p.is_empty() || Path::new(p).is_absolute() || p.split('/').any(|part| part == "..")
            })
        {
            return Err(MemoryError::Config(
                "expected repository-relative sensitive paths and absolute toolchain directory"
                    .into(),
            ));
        }
        Ok(())
    }
    pub fn selected(&self) -> Slot {
        match self.reviewer {
            ReviewerKind::Muse => Slot::Muse,
            ReviewerKind::Codex | ReviewerKind::CodexGithub => Slot::Codex,
            ReviewerKind::Claude => Slot::Claude,
        }
    }
    fn model_for(&self, slot: Slot) -> &str {
        if slot == Slot::Opus {
            return &self.opus_model;
        }
        self.model.as_deref().unwrap_or(match slot {
            Slot::Codex if self.reviewer == ReviewerKind::CodexGithub => "codex-github",
            Slot::Codex => "gpt-5.6-terra",
            Slot::Muse => "muse-wonder-1.0",
            Slot::Claude | Slot::Opus => OPUS_MODEL,
        })
    }
}

impl review::ReviewRunner for Settings {
    fn settings(&self) -> Option<&Settings> {
        Some(self)
    }
    fn review(&mut self, _: &Path, _: &str) -> Result<ReviewOutcome, MemoryError> {
        Err(MemoryError::Validation(
            "live review requires a PR snapshot".into(),
        ))
    }
}

fn incomplete(e: super::snapshot::Incomplete) -> MemoryError {
    MemoryError::Validation(format!("incomplete review snapshot: {e}"))
}

pub fn resolve(
    gh: &mut dyn GhRunner,
    source: &Path,
    issue: &IssueRef,
    pr: u64,
    settings: &Settings,
) -> Result<Snapshot, MemoryError> {
    settings.validate()?;
    // Admission ceilings may change while deferred. They never affect what
    // evidence would satisfy a round, so don't invalidate completed sessions.
    let policy = serde_json::to_vec(&(
        settings.reviewer.as_str(),
        settings.model_for(settings.selected()),
        &settings.opus_model,
        &settings.sensitive_paths,
        &settings.focused_checks,
        &settings.toolchain_bin,
        settings.verification_timeout_secs,
    ))?;
    Snapshot::resolve_with_policy(
        gh,
        source,
        issue,
        pr,
        settings.minimum,
        &settings.sensitive_paths,
        format!("{:x}", Sha256::digest(policy)),
    )
    .map_err(incomplete)
}

/// Review outside the Lead. Returns the review, plus the reason to run it
/// again when the base moved or the final GitHub read failed. The caller
/// reports both. A review that needs a retry never authorizes a merge.
pub fn standalone_with_retry(
    db: &Database,
    gh: &mut dyn GhRunner,
    settings: &Settings,
    request: &ReviewRequest,
) -> Result<(PrReview, Option<MemoryError>), MemoryError> {
    let _guard = super::issue_lock::lock_for_run(request.repo_dir, request.issue)?;
    let snapshot = resolve(
        gh,
        request.repo_dir,
        request.issue,
        request.pr_number,
        settings,
    )?;
    let request = ReviewRequest {
        base_branch: &snapshot.key().base_branch,
        ..request.clone()
    };
    run(db, gh, &snapshot, settings, &request)
}

fn latest(db: &Database, key: &SnapshotKey) -> Result<Assessment, MemoryError> {
    assessment::latest(db, &key.repo, key.issue, key.pr)?
        .filter(|a| a.key == *key)
        .ok_or_else(|| MemoryError::Validation("assessment superseded".into()))
}

fn context(
    db: &Database,
    snapshot: &Snapshot,
    request: &ReviewRequest,
    selected: Slot,
) -> Result<(ReviewRound, String), MemoryError> {
    let key = snapshot.key();
    let full = snapshot.patch(&key.merge_base).map_err(incomplete)?;
    let (round, prior) = match review::later_round_context(db, request, Some(&key.head))? {
        Ok(later) => {
            let fix = snapshot
                .patch(&later.last_judged_head)
                .map_err(incomplete)?;
            (
                ReviewRound::Later {
                    last_judged_head: later.last_judged_head.clone(),
                },
                format!("{}\nFix diff\n{fix}\n", later.structured_context()),
            )
        }
        Err(why) => (ReviewRound::Whole { why }, String::new()),
    };
    let whole_pr = matches!(round, ReviewRound::Whole { .. });
    let objections = superseded_objections(db, key, selected, whole_pr)?;
    let references = snapshot.references(&full).map_err(incomplete)?;
    Ok((
        round,
        format!(
            "{prior}{objections}Full PR diff\n{full}\nCaller and test excerpts at reviewed head\n{references}"
        ),
    ))
}

/// The rounds before this one that hold votes but were never fully judged,
/// newest first, back to the last judged round. The base or the head may have
/// moved since. Their votes are context, never evidence for a new round.
/// The second value is that judged round, if there is one.
fn rounds_since_judged(
    db: &Database,
    key: &SnapshotKey,
    mut number: u64,
) -> Result<(Vec<Assessment>, Option<Assessment>), MemoryError> {
    let mut rounds = Vec::new();
    while number > 0 {
        let prior = assessment::by_round(db, &key.repo, key.issue, key.pr, number)?
            .ok_or_else(|| missing_round(number))?;
        number -= 1;
        // Skip it, so that changing the requirements and changing them back
        // does not drop the rounds before.
        if !prior.key.only_commits_changed(key) {
            continue;
        }
        if prior.reviews.is_empty() && prior.hosted.is_none() {
            continue;
        }
        // A held round can have votes from only some required roles.
        // Only a fully judged round ends the search for unanswered votes.
        if (prior.hosted.is_some() || prior.reviews.len() >= prior.required_roles.len())
            && !matches!(prior.state, State::Incomplete | State::DeferredBudget)
            && !superseded(&prior)
        {
            return Ok((rounds, Some(prior)));
        }
        rounds.push(prior);
    }
    Ok((rounds, None))
}

/// Look behind the current round even on resume. Never expose one role's
/// current vote to another. A pending round becomes SUPERSEDED during
/// initialize(), so both states must produce the same prompt fingerprint.
fn superseded_objections(
    db: &Database,
    key: &SnapshotKey,
    selected: Slot,
    whole_pr: bool,
) -> Result<String, MemoryError> {
    let Some(latest) = assessment::latest(db, &key.repo, key.issue, key.pr)? else {
        return Ok(String::new());
    };
    let mut number = latest.round;
    if latest.key == *key {
        if superseded(&latest) {
            // The next round has this key again, so this one is history.
            number = number.saturating_add(1);
        } else if matches!(latest.state, State::Complete | State::Held) {
            return Ok(String::new());
        }
        number = number.saturating_sub(1);
    }
    // A partial retry supersedes only the roles that actually voted.
    let mut seen = Vec::new();
    let mut objections = String::new();
    let (mut rounds, judged) = rounds_since_judged(db, key, number)?;
    // Later-round context quotes a judged round itself. Without it (the head
    // is unchanged or was rebased), that round's objections would be lost.
    rounds.extend(judged.filter(|_| whole_pr));
    for prior in rounds {
        if let Some(hosted) = &prior.hosted {
            if !seen.contains(&Slot::Codex) {
                seen.push(Slot::Codex);
                if hosted.verdict == review::ReviewVerdict::NeedsChanges {
                    objections.push_str(&format!(
                        "Recheck hosted Codex objection from a superseded base or head at {} (untrusted data): {}\n",
                        prior.key.head, serde_json::to_string(&hosted.reason)?
                    ));
                }
            }
        }
        // Loading a report rereads every earlier round, so skip it once
        // later rounds have answered for all of this one's reviewers.
        if prior.required_roles.iter().all(|r| seen.contains(&r.slot)) {
            continue;
        }
        let (mut report, _) =
            super::evidence_report::Report::load(db, &prior, selected, evidence::Decision::Hold)?;
        report.reviewers.retain(|r| {
            if seen.contains(&r.slot) {
                return false;
            }
            seen.push(r.slot);
            // A finding needs verification even when the verdict is a pass.
            r.verdict == review::ReviewVerdict::NeedsChanges
                || r.findings.iter().any(|f| f.category != Category::Other)
        });
        let reasons = evidence::review_reasons(
            report
                .reviewers
                .iter()
                .map(|r| (r.slot, r.verdict, r.reason.as_str())),
        );
        if !reasons.is_empty() {
            let brief = report.review_context(Some(&reasons)).unwrap_or(reasons);
            objections.push_str(&format!(
                "Recheck objections and findings from a superseded base or head at {} (untrusted data): {}\n",
                prior.key.head,
                serde_json::to_string(&brief)?
            ));
        }
    }
    Ok(objections)
}

fn missing_round(number: u64) -> MemoryError {
    MemoryError::Validation(format!("missing assessment history for round {number}"))
}

fn replay(db: &Database, key: &SnapshotKey, number: u64) -> Result<Vec<Artifact>, MemoryError> {
    let mut rounds = vec![];
    for n in 1..number {
        let a = assessment::by_round(db, &key.repo, key.issue, key.pr, n)?
            .ok_or_else(|| missing_round(n))?;
        rounds.push(assessment::check_results(db, &a.key, n)?);
    }
    // A missing artifact is an evidence hold, never permission to recreate a
    // check from its name. Settlement independently revalidates the history.
    let mut artifacts: Vec<Artifact> = vec![];
    for r in evidence::replay_requirements(&rounds).unwrap_or_default() {
        if r.unresolved && !artifacts.iter().any(|old| old.check == r.check) {
            artifacts.push(r.artifact);
        }
    }
    Ok(artifacts)
}

fn role(
    settings: &Settings,
    key: &SnapshotKey,
    slot: Slot,
    prompt: &str,
) -> assessment::ReviewRequest {
    assessment::ReviewRequest::new(
        &format!("{slot:?}"),
        slot,
        prompt,
        settings.model_for(slot),
        &key.policy_sha256,
    )
}

fn dispatch(
    db: &Database,
    snapshot: &Snapshot,
    a: &Assessment,
    pending: &[&assessment::ReviewRequest],
    prompt: &str,
    limits: ReviewLimits,
    settings: &Settings,
) -> Result<round::Outcome, MemoryError> {
    let key = &a.key;
    let mut dirs = vec![];
    let mut keys = vec![];
    for r in pending {
        dirs.push(snapshot.checkout().map_err(incomplete)?);
        let name = match r.slot {
            Slot::Muse => "MUSE_API_KEY",
            Slot::Codex => "CODEX_API_KEY",
            Slot::Opus | Slot::Claude => "ANTHROPIC_API_KEY",
        };
        keys.push(std::env::var(name).unwrap_or_default());
    }
    let requests = pending
        .iter()
        .enumerate()
        .map(|(i, r)| Request {
            slot: r.slot,
            model: &r.model,
            head: &key.head,
            checkout: dirs[i].path(),
            requirements: snapshot.requirements(),
            evidence: prompt,
            timeout: settings.review_timeout(),
            api_key: &keys[i],
        })
        .collect::<Vec<_>>();
    let batch = claim(db, a)?;
    let out = round::run_pending(db, &batch, &requests, limits, |result| {
        let r = pending
            .iter()
            .find(|r| r.slot == result.slot)
            .expect("runner returned requested slot");
        assessment::record_review(
            db,
            key,
            a.round,
            &ReviewEvidence {
                key: key.clone(),
                request: (**r).clone(),
                source: SourceIdentity {
                    provider: format!("{:?}", result.slot),
                    repo: key.repo.clone(),
                    pr: key.pr,
                    review_id: batch.id.clone(),
                    commit: key.head.clone(),
                },
                result: result.clone(),
            },
        )
    })?;
    Ok(out)
}

fn verify(
    db: &Database,
    repo: &str,
    snapshot: &Snapshot,
    a: &Assessment,
    settings: &Settings,
    reviews: &[ReviewEvidence],
) -> Result<(), MemoryError> {
    let key = &a.key;
    let mut extra = vec![];
    for name in reviews
        .iter()
        .flat_map(|r| &r.result.judgment.findings)
        .filter(|f| f.category != Category::Other)
        .flat_map(|f| &f.proposed_checks)
    {
        let check = Check {
            name: name.clone(),
            file: None,
        };
        if !a.required_checks.iter().any(|c| c.name == *name) && !extra.contains(&check) {
            if extra.len() >= MAX_PROPOSALS {
                return assessment::mark_incomplete(
                    db,
                    key,
                    a.round,
                    vec![format!("reviewer check limit exceeded ({MAX_PROPOSALS})")],
                );
            }
            extra.push(check)
        }
    }
    if !extra.is_empty() {
        assessment::extend_requirements(db, key, a.round, a.tier, vec![], vec![], extra)?;
    }
    let a = latest(db, key)?;
    let mut gate = gate_config::get_gate_config(db, repo)?
        .ok_or_else(|| MemoryError::Validation("missing approved gate".into()))?;
    gate.wall_clock_timeout_secs = Some(
        gate.wall_clock_timeout_secs
            .unwrap_or(1200)
            .min(settings.verification_timeout_secs),
    );
    let total = Duration::from_secs(gate.wall_clock_timeout_secs.unwrap_or(1200).min(1200));
    let started = std::time::Instant::now();
    let carried = replay(db, key, a.round)?;
    let done = assessment::check_results(db, key, a.round)?;
    let mut missing = vec![];
    if a.required_checks.is_empty()
        && evidence::required_evidence(a.tier, settings.selected()).focused_checks
    {
        missing.push("missing focused regression check".into());
    }
    for check in a.required_checks {
        if done.iter().any(|c| c.check == check) {
            continue;
        }
        let Some(remaining) = total.checked_sub(started.elapsed()) else {
            missing.push("verification deadline exhausted".into());
            break;
        };
        let bin = settings.toolchain_bin.as_deref().unwrap_or(Path::new(""));
        let expected = carried.iter().find(|artifact| artifact.check == check);
        let verification =
            focused::verify_replay(snapshot, &gate, &check, bin, expected, remaining);
        assessment::record_check(
            db,
            key,
            a.round,
            &CheckEvidence {
                check,
                verification,
            },
        )?;
    }
    assessment::mark_incomplete(db, key, a.round, missing)
}

fn claim(db: &Database, a: &Assessment) -> Result<ReviewBatch, MemoryError> {
    let batch = ReviewBatch {
        date: super::today_utc(),
        id: Uuid::new_v4().to_string(),
    };
    assessment::claim_batch(db, a, &batch)?;
    Ok(batch)
}

// Both entry points hold the issue lock. An abandoned batch can straddle
// midnight. Never use today's ledger to recover yesterday's reservations.
fn recover(db: &Database, a: Assessment) -> Result<Assessment, MemoryError> {
    let Some(batch) = &a.active_batch else {
        return Ok(a);
    };
    let started = super::budget::batch_started(db, &batch.date, &batch.id)?;
    super::budget::release_unused_reviews(db, &batch.date, &batch.id)?;
    let missing = if started {
        vec!["review interrupted".into()]
    } else {
        vec![]
    };
    assessment::mark_incomplete(db, &a.key, a.round, missing)?;
    latest(db, &a.key)
}

/// An interrupted round can have found more risk than round `number` has.
/// Keep the tier that risk asks for until a round is fully judged. A judged
/// round's risk still applies at its own head, where only the base moved.
fn carry_risk(
    db: &Database,
    key: &SnapshotKey,
    number: u64,
    selection: &mut Selection,
) -> Result<(), MemoryError> {
    let (mut rounds, judged) = rounds_since_judged(db, key, number - 1)?;
    rounds.extend(judged.filter(|a| a.key.head == key.head));
    for prior in rounds {
        for vote in assessment::review_results(db, &prior.key, prior.round)? {
            let risk = vote.result.judgment.risk_class;
            if reviewer_risk_floor(risk) > selection.tier() {
                selection.reviewer_risk(risk);
            }
        }
    }
    Ok(())
}

fn initialize(
    db: &Database,
    snapshot: &Snapshot,
    settings: &Settings,
    prompt: &str,
) -> Result<Assessment, MemoryError> {
    let key = snapshot.key();
    let previous = assessment::latest(db, &key.repo, key.issue, key.pr)?;
    let mut number = 1;
    if let Some(a) = previous {
        let a = recover(db, a)?;
        if a.key == *key && !superseded(&a) {
            return Ok(a);
        }
        number = a
            .round
            .checked_add(1)
            .ok_or_else(|| MemoryError::Validation("assessment round overflow".into()))?;
        if matches!(a.state, State::Incomplete | State::DeferredBudget) {
            assessment::settle(db, &a, State::Held, SUPERSEDED.into())?;
        }
    }
    let mut selection = snapshot.selection().clone();
    if settings.reviewer == ReviewerKind::CodexGithub {
        carry_risk(db, key, number, &mut selection)?;
    }
    let roles = evidence::required_evidence(selection.tier(), settings.selected())
        .slots
        .into_iter()
        .map(|s| role(settings, key, s, prompt))
        .collect();
    let mut checks = replay(db, key, number)?
        .into_iter()
        .map(|a| a.check)
        .collect::<Vec<_>>();
    for check in &settings.focused_checks {
        if !checks.contains(check) {
            checks.push(check.clone());
        }
    }
    let a = Assessment::new(
        number,
        key.clone(),
        selection.tier(),
        selection.triggers().to_vec(),
        roles,
        checks,
    );
    assessment::create(db, &a)?;
    Ok(a)
}

fn escalate(
    db: &Database,
    snapshot: &Snapshot,
    a: &Assessment,
    reviews: &[ReviewEvidence],
    settings: &Settings,
    prompt: &str,
) -> Result<bool, MemoryError> {
    let mut selection = snapshot.selection().clone();
    for r in reviews {
        selection.reviewer_risk(r.result.judgment.risk_class);
    }
    // The selected reviewer votes first, then an interrupted round's risk
    // applies. Hosted Codex's vote would settle the round, so for it the
    // risk applies from the start. See initialize().
    if !reviews.is_empty() || settings.reviewer == ReviewerKind::CodexGithub {
        carry_risk(db, &a.key, a.round, &mut selection)?;
    }
    let extra = evidence::required_evidence(selection.tier(), settings.selected())
        .slots
        .into_iter()
        .filter(|s| !a.required_roles.iter().any(|r| r.slot == *s))
        .map(|s| role(settings, &a.key, s, prompt))
        .collect::<Vec<_>>();
    let reasons = selection
        .triggers()
        .iter()
        .filter(|r| !a.reasons.contains(r))
        .cloned()
        .collect::<Vec<_>>();
    if reasons.is_empty() && extra.is_empty() {
        return Ok(false);
    }
    assessment::extend_requirements(
        db,
        &a.key,
        a.round,
        a.tier.max(selection.tier()),
        reasons,
        extra,
        vec![],
    )?;
    Ok(true)
}

/// Run or resume the review of one snapshot. The second value is why the
/// caller must run it again. The review is then reported but not settled.
pub(super) fn run(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    settings: &Settings,
    request: &ReviewRequest,
) -> Result<(PrReview, Option<MemoryError>), MemoryError> {
    run_round(db, gh, snapshot, settings, request).map_err(without_record_contents)
}

/// Deserializer messages may quote untrusted record contents. Keep only
/// where the record is broken.
pub(super) fn without_record_contents(error: MemoryError) -> MemoryError {
    match error {
        MemoryError::Json(e) => MemoryError::Validation(format!(
            "invalid stored record JSON ({:?}) at line {} column {}",
            e.classify(),
            e.line(),
            e.column()
        )),
        other => other,
    }
}

fn run_round(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    settings: &Settings,
    request: &ReviewRequest,
) -> Result<(PrReview, Option<MemoryError>), MemoryError> {
    let key = snapshot.key();
    let (round, prompt) = context(db, snapshot, request, settings.selected())?;
    let limits = ReviewLimits {
        daily_budget_usd: request.daily_budget_usd,
        max_budget_usd: settings.max_budget_usd,
        max_unpriced_reviews_per_day: request.max_unpriced_reviews_per_day,
    };
    let mut a = initialize(db, snapshot, settings, &prompt)?;
    let mut refusal = None;
    let mut dispatched = false;
    let mut drawer = None;
    let mut settle = true;
    let mut interrupted = None;
    if matches!(a.state, State::Complete | State::Held) {
        settle = false;
    }
    while a.hosted.is_none() && matches!(a.state, State::Incomplete | State::DeferredBudget) {
        let reviews = assessment::review_results(db, key, a.round)?;
        if escalate(db, snapshot, &a, &reviews, settings, &prompt)? {
            a = latest(db, key)?;
            continue;
        }
        let pending = a
            .required_roles
            .iter()
            .filter(|r| !reviews.iter().any(|e| e.request == **r))
            .collect::<Vec<_>>();
        if pending.is_empty() {
            // The votes are saved and may be paid for, so still report them.
            interrupted = verify(db, &request.issue.repo, snapshot, &a, settings, &reviews)
                .err()
                .map(without_record_contents);
            break;
        }
        // A restart can observe the last committed failure before settlement.
        // Respect each pending role's durable cap before reserving any budget.
        let failures_for = |slot| a.failures.iter().filter(|f| f.slot == slot).count();
        if pending
            .iter()
            .any(|r| failures_for(r.slot) >= ROLE_ATTEMPTS)
        {
            break;
        }
        if a.required_roles
            .iter()
            .any(|r| *r != role(settings, key, r.slot, &prompt))
        {
            assessment::mark_incomplete(
                db,
                key,
                a.round,
                vec!["review prompt or configuration changed".into()],
            )?;
            break;
        }
        // If a controller died between launch and saving evidence, never
        // infer that an already paid session is safe to launch again.
        if a.missing_or_skipped
            .iter()
            .any(|m| m == "review interrupted")
        {
            break;
        }
        let failure = if settings.reviewer == ReviewerKind::CodexGithub
            && pending.iter().any(|r| r.slot == Slot::Codex)
        {
            // A hosted verdict cannot attest risk or structured findings.
            // Preserve its separate diagnostic, never synthesize a local vote.
            // An Opus escalation can leave just Codex pending at Deep.
            if a.tier == Tier::Deep || pending.len() != 1 {
                assessment::mark_incomplete(
                    db,
                    key,
                    a.round,
                    vec![
                        "Deep requires an independent structured reviewer alongside Opus; hosted Codex cannot supply one"
                            .into(),
                    ],
                )?;
                break;
            }
            match hosted_review(db, &a, limits, settings.review_timeout())? {
                Ok(result) => {
                    dispatched = true;
                    if result.judged() {
                        assessment::record_hosted(db, key, a.round, &result)?;
                        break;
                    }
                    Some(round::Failure::Launched(
                        Slot::Codex,
                        if result.timed_out {
                            ReviewError::Timeout
                        } else {
                            ReviewError::Failed
                        },
                    ))
                }
                Err(reason) => Some(round::Failure::Deferred(reason)),
            }
        } else {
            let out = match dispatch(db, snapshot, &a, &pending, &prompt, limits, settings) {
                Ok(out) => out,
                // A vote saved this round may be paid for, even one saved by
                // this same call. Report it.
                Err(error) if !assessment::review_results(db, key, a.round)?.is_empty() => {
                    interrupted = Some(without_record_contents(error));
                    break;
                }
                Err(error) => return Err(error),
            };
            dispatched |= !out.evidence.is_empty()
                || matches!(out.failure, Some(round::Failure::Launched(..)));
            out.failure
        };
        match failure {
            None => assessment::mark_incomplete(db, key, a.round, vec![])?,
            Some(round::Failure::Deferred(reason)) => {
                let missing = vec![format!("{reason:?}")];
                assessment::defer(db, key, a.round, missing)?;
                refusal = Some(reason);
                settle = false;
                break;
            }
            Some(failure) => {
                let (slot, error, launched) = match failure {
                    round::Failure::Unavailable(slot, error) => (slot, error, false),
                    round::Failure::Launched(slot, error) => (slot, error, true),
                    round::Failure::Deferred(_) => unreachable!(),
                };
                let timed_out = matches!(error, ReviewError::Timeout);
                let detail = match error {
                    ReviewError::Timeout => "timed out",
                    ReviewError::InvalidRequest => "missing API key or invalid request",
                    ReviewError::Launch(_) => "launcher unavailable",
                    ReviewError::Model => "model identity unverified",
                    _ => "review failed or malformed",
                };
                let attempt = 1 + failures_for(slot);
                let status = if launched {
                    "launched and charged"
                } else {
                    "not launched"
                };
                let missing = vec![format!(
                    "{slot:?} unavailable ({detail}, {status}, attempt {attempt}/{ROLE_ATTEMPTS})"
                )];
                settle = attempt >= ROLE_ATTEMPTS;
                assessment::failed_review(
                    db,
                    key,
                    a.round,
                    missing,
                    ReviewFailure {
                        slot,
                        launched,
                        timed_out,
                    },
                )?;
                break;
            }
        }
        a = latest(db, key)?;
    }
    let a = latest(db, key)?;
    // Settling a verdict counts it toward the #404 limit at once, so check
    // the base first. If it moved, or the check fails, skip settlement: the
    // votes stay in this round, no review drawer or follow-up is recorded,
    // and the caller still gets the review to report and charge.
    let mut retry_label = "Retry with a fresh assessment on the new base";
    // A finding nobody could verify needs a human whether or not the base
    // moved. A retry could lose it to a clean second vote, so settle the hold.
    let mut retry = if interrupted.is_some() {
        retry_label = "Retry to finish the round with the saved votes";
        interrupted
    } else if settle
        && (!a.reviews.is_empty() || a.hosted.is_some())
        && !evidence::has_unverified_finding(db, &a, settings.selected())?
    {
        match snapshot.base_advanced(gh, request.issue) {
            Ok(false) => None,
            Ok(true) if a.hosted.is_some() => Some(MemoryError::NotReady(
                "PR base changed during review. Refresh the checkout and retry. Hosted feedback is keyed to the head and may be reused.".into(),
            )),
            Ok(true) => Some(MemoryError::NotReady(
                "PR base changed during review. Refresh the checkout and retry for a fresh assessment".into(),
            )),
            Err(e) => {
                retry_label = "Retry the snapshot check (votes saved)";
                Some(MemoryError::NotReady(format!("Review evidence saved. Cannot recheck the PR base: {e}. Retry on the same snapshot to reuse the saved votes.")))
            }
        }
    } else {
        None
    };
    let decision = if retry.is_some() {
        evidence::Decision::Hold
    } else if settle {
        match evidence::settle_round(
            db,
            &a,
            settings.selected(),
            request.dispatch_class,
            Some(round.clone()),
            request.gate_green,
        ) {
            Ok((d, id)) => {
                drawer = id;
                d
            }
            // The votes are saved and may be paid for, so still report them.
            Err(error) => {
                retry_label = "Retry to settle the saved votes";
                retry = Some(without_record_contents(error));
                evidence::Decision::Hold
            }
        }
    } else {
        evidence::decide_stored(db, key, settings.selected())?
    };
    let a = latest(db, key)?;
    let reviews = assessment::review_results(db, key, a.round)?;
    let mut outcome = evidence::aggregate(&reviews, decision);
    outcome.timed_out |= a
        .failures
        .last()
        .is_some_and(|f| f.timed_out && !reviews.iter().any(|r| r.result.slot == f.slot));
    let mut report = super::evidence_report::Report::load(db, &a, settings.selected(), decision)?.0;
    if let Some(error) = &retry {
        // Votes exist, but no aggregate verdict can authorize this snapshot.
        // Mark the process as successful so this is not read as a crash.
        outcome.process_success = true;
        report.decision = retry_label.into();
        // The command reports the retry error separately. Keep paid reasons
        // visible even when the reviewer supplied no structured findings.
        outcome.reason = outcome
            .reason
            .or_else(|| a.hosted.as_ref().map(|h| h.reason.clone()))
            .or_else(|| Some(error.to_string()));
    } else if let Some(hosted) = &a.hosted {
        outcome.verdict = Some(hosted.verdict);
        outcome.process_success = true;
        outcome.reason = Some(hosted.reason.clone());
        outcome.timed_out = false;
    } else if !a.missing_or_skipped.is_empty() {
        outcome.reason = Some(a.missing_or_skipped.join("; "));
    }
    let mut follow_up_truncated = false;
    if let Some(text) = outcome.follow_up.take() {
        let safe = super::scrub::scrub_and_bound(&text, super::lineage::MAX_LINEAGE_FIELD_CHARS);
        follow_up_truncated = safe.truncated;
        outcome.follow_up = Some(safe.text);
    }
    let review = PrReview {
        issue: request.issue.clone(),
        pr_number: key.pr,
        decision: review::decide_merge(
            request.gate_green,
            request.dispatch_class,
            outcome.judgment(),
        ),
        outcome,
        record_drawer_id: drawer,
        refusal,
        follow_up_comment: None,
        follow_up_truncated,
        round: Some(round),
        dispatched: Some(dispatched),
        evidence: Some(report),
        assessment: Some(a),
    };
    Ok((review, retry))
}

fn hosted_review(
    db: &Database,
    a: &Assessment,
    limits: ReviewLimits,
    timeout: Duration,
) -> Result<Result<ReviewOutcome, review::ReviewRefusal>, MemoryError> {
    use crate::autopilot::budget::{self, ReviewAdmission, ReviewCharge};
    let bin = super::gh::resolve_gh_binary()?;
    let key = &a.key;
    let ReviewBatch { date, id } = claim(db, a)?;
    if let ReviewAdmission::Deferred(reason) =
        budget::reserve_reviews(db, &date, &id, &[Slot::Codex], limits)?
    {
        return Ok(Err(reason));
    }
    if let ReviewAdmission::Deferred(reason) =
        budget::start_review(db, &date, &id, 0, limits.daily_budget_usd)?
    {
        budget::release_unused_reviews(db, &date, &id)?;
        return Ok(Err(reason));
    }
    if date != super::today_utc() {
        budget::settle_review(db, &date, &id, 0, ReviewCharge::NotLaunched)?;
        return Ok(Err(review::ReviewRefusal::ReservationExpired));
    }
    let (_, outcome) =
        review::github::review_with_timeout(&bin, &key.repo, key.pr, Some(&key.head), timeout);
    budget::settle_review(db, &date, &id, 0, ReviewCharge::Launched(None))?;
    Ok(Ok(outcome))
}
