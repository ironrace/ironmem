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
    structured::{self, Category, Request, ReviewError, Slot, OPUS_MODEL},
    PrReview, Retry, RetryReason, ReviewOutcome, ReviewRequest, ReviewRound, ReviewerKind,
};
use crate::autopilot::snapshot::{Live, Snapshot, SnapshotKey};
use crate::autopilot::tier::{reviewer_risk_floor, Tier};
use crate::autopilot::{evidence, gate_config, IssueRef};
use crate::db::schema::Database;
use crate::error::MemoryError;

/// Per role, including the first unavailable attempt. A budget deferral costs no attempt.
const ROLE_ATTEMPTS: usize = 3;
/// How many reviews in a row of one head may be set aside because the base
/// moved or the issue was edited. Any change under the last one counts, a push
/// included. That one is settled as a hold, so a busy
/// PR cannot spend the review budget without telling anyone.
const MAX_SET_ASIDE: usize = 3;
const CARRIED_TIER: &str = "carried from review round";
const PR_CHANGED: &str = "PR changed during review";
const BASE_MOVED: &str = "PR base changed during review";
const NOT_RECHECKED: &str = "PR could not be read again after its last review";
const KEEPS_CHANGING: &str = "PR or its base changed during too many reviews in a row";

/// A reviewer may have finished without its vote being saved.
pub(super) const REVIEW_INTERRUPTED: &str = "review interrupted";
/// Written before a check runs and removed with its saved result. If it is
/// still there, the check may have reproduced a defect that nobody recorded.
const CHECK_INTERRUPTED: &str = "no saved result from a run of";

/// Whether this says evidence against the commit may have been lost. A new
/// base or new issue text does not bring it back, so every later round of
/// this commit holds, until a push.
pub(super) fn lost_evidence(missing: &str) -> bool {
    missing == REVIEW_INTERRUPTED || lost_check(missing)
}

pub(super) fn lost_check(missing: &str) -> bool {
    missing.starts_with(CHECK_INTERRUPTED)
}

/// Whether this round's votes are about a PR that has since changed, or a base
/// that is gone, so they can only hold.
pub(super) fn outdated(a: &Assessment) -> bool {
    kept_changing(a) || a.missing_or_skipped.iter().any(|m| m == PR_CHANGED)
}

/// Whether the base moved, or the PR could not be read again, after the last
/// vote. Such a round can still settle as a hold for a finding that nobody
/// could verify. Its follow-up is not posted, and a check that passed in it
/// settles nothing.
pub(super) fn unconfirmed(a: &Assessment) -> bool {
    outdated(a)
        || a.missing_or_skipped
            .iter()
            .any(|m| m == BASE_MOVED || m == NOT_RECHECKED)
}

/// Whether this round was settled as a hold because the PR kept changing
/// under its reviewers.
pub(super) fn kept_changing(a: &Assessment) -> bool {
    a.missing_or_skipped.iter().any(|m| m == KEEPS_CHANGING)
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
                m.trim().is_empty() || m.starts_with('-') || super::scrub::looks_secret(m)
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

/// Review outside the Lead. The caller must report [`PrReview::retry`]: such
/// a review settled nothing and has to run again.
pub fn standalone(
    db: &Database,
    gh: &mut dyn GhRunner,
    settings: &Settings,
    request: &ReviewRequest,
) -> Result<PrReview, MemoryError> {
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
    run_round(db, gh, &snapshot, settings, &request, false).map_err(without_record_contents)
}

fn latest(db: &Database, key: &SnapshotKey) -> Result<Assessment, MemoryError> {
    assessment::latest(db, &key.repo, key.issue, key.pr)?
        .filter(|a| a.key == *key)
        .ok_or_else(|| MemoryError::Validation("assessment superseded".into()))
}

/// Every round before the one to run, oldest first, with its votes and
/// checks. Their votes are context and policy, never evidence for a new round.
#[derive(Default)]
struct History {
    rounds: Vec<(Assessment, Vec<ReviewEvidence>)>,
    checks: Vec<Vec<CheckEvidence>>,
    /// The same, as [`evidence::replay_checks`] reads them.
    replays: Vec<Vec<CheckEvidence>>,
}

impl History {
    /// `None` when the current round is settled: nothing will run.
    fn load(db: &Database, key: &SnapshotKey) -> Result<Option<Self>, MemoryError> {
        let current = match assessment::latest(db, &key.repo, key.issue, key.pr)? {
            None => 1,
            Some(a) if a.key == *key && a.is_final() => return Ok(None),
            Some(a) if a.resumes(key) => a.round,
            Some(a) => a.round.saturating_add(1),
        };
        let mut history = Self::default();
        for n in 1..current {
            let a =
                assessment::by_round(db, &key.repo, key.issue, key.pr, n)?.ok_or_else(|| {
                    MemoryError::Validation(format!("missing assessment history for round {n}"))
                })?;
            let votes = assessment::review_results(db, &a.key, n)?;
            history
                .checks
                .push(assessment::check_results(db, &a.key, n)?);
            history.replays.push(evidence::replay_checks(db, &a)?);
            history.rounds.push((a, votes));
        }
        Ok(Some(history))
    }

    /// The deepest tier earlier rounds ask for, and the round that asks.
    ///
    /// Every round at this same head counts, with the tier it ran at, so
    /// moving the base any number of times or editing the issue never lowers
    /// it. Risk that a reviewer reported counts for the rest of the PR, since
    /// a push, a retarget or other settings do not show that it is gone.
    fn tier_floor(&self, key: &SnapshotKey) -> Option<(Tier, u64)> {
        let mut floor: Option<(Tier, u64)> = None;
        for (a, votes) in self.rounds.iter().rev() {
            let reported = votes
                .iter()
                .map(|v| reviewer_risk_floor(v.result.judgment.risk_class))
                .max();
            let ran_at = a.key.same_head(key).then_some(a.tier);
            if let Some(tier) = reported.max(ran_at) {
                if floor.is_none_or(|(best, _)| tier > best) {
                    floor = Some((tier, a.round));
                }
            }
        }
        floor
    }

    /// Reviews of this head, newest first and in a row, that never counted
    /// because the base moved or the issue was edited. Only such a change
    /// starts another round before this one is settled, so a round needs no
    /// marker to say so. One can be missing if a write failed. A round whose
    /// last vote came in after the change is settled, and does carry one.
    fn set_aside(&self, key: &SnapshotKey) -> usize {
        self.rounds
            .iter()
            .rev()
            .map(|(a, _)| a)
            .filter(|a| a.has_votes())
            .take_while(|a| {
                a.key.same_head(key) && (!a.is_settled() || (outdated(a) && !kept_changing(a)))
            })
            .count()
    }

    /// Objections and unverified findings nobody has answered, newest first,
    /// back to and including the last judged round. The later-round prompt
    /// already quotes a judged round's objections, so unless the whole PR is
    /// under review again only its unverified findings are added.
    ///
    /// Never shows one role's current vote to another: the current round is
    /// not in the history.
    fn unanswered(
        &self,
        db: &Database,
        key: &SnapshotKey,
        selected: Slot,
        whole_pr: bool,
    ) -> Result<String, MemoryError> {
        // A partial retry supersedes only the roles that actually voted.
        let mut seen = Vec::new();
        let mut objections = String::new();
        for (index, (prior, votes)) in self.rounds.iter().enumerate().rev() {
            // Skip a round with other requirements or policy. Changing them
            // back must not drop the rounds before it.
            if !prior.key.same_review_scope(key) || !prior.has_votes() {
                continue;
            }
            let quoted = prior.is_judged() && !whole_pr;
            if let Some(hosted) = &prior.hosted {
                if !seen.contains(&Slot::Codex) {
                    seen.push(Slot::Codex);
                    if hosted.verdict == review::ReviewVerdict::NeedsChanges && !quoted {
                        objections.push_str(&format!(
                            "Recheck hosted Codex objection from a superseded base or head at {} (untrusted data): {}\n",
                            prior.key.head, quoted_again(&hosted.reason)?
                        ));
                    }
                }
            }
            let (mut report, _) = super::evidence_report::Report::load_with(
                db,
                prior,
                selected,
                evidence::Decision::Hold,
                &self.checks[..index],
            )?;
            let open =
                evidence::open_findings(votes, &self.replays[index], review::ReviewVerdict::Pass)
                    .collect::<Vec<_>>();
            report.reviewers.retain(|r| {
                if seen.contains(&r.slot) {
                    return false;
                }
                seen.push(r.slot);
                // A finding needs verification even when the verdict is a pass.
                (r.verdict == review::ReviewVerdict::NeedsChanges && !quoted)
                    || (r.verdict == review::ReviewVerdict::Pass
                        && r.findings.iter().any(|f| open.contains(&f)))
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
                    quoted_again(&brief)?
                ));
            }
            if prior.is_judged() {
                break;
            }
        }
        Ok(objections)
    }

    /// The reproductions a new round must replay.
    fn replay(&self) -> Vec<Artifact> {
        // A missing artifact is an evidence hold, never permission to recreate
        // a check from its name. Settlement independently revalidates the
        // history.
        let mut artifacts: Vec<Artifact> = vec![];
        let required = evidence::replay_requirements(&self.replays).unwrap_or_else(|error| {
            tracing::warn!(
                ?error,
                "cannot replay earlier reproductions, so the review will hold"
            );
            vec![]
        });
        for r in required {
            if r.unresolved && !artifacts.iter().any(|old| old.check == r.check) {
                artifacts.push(r.artifact);
            }
        }
        artifacts
    }
}

/// Stored review text for another reviewer, as a JSON string. An earlier
/// version may have stored it with less scrubbing.
fn quoted_again(text: &str) -> Result<String, MemoryError> {
    let (text, _) = super::scrub::scrub_joined(text, super::scrub::scrub_secrets);
    Ok(serde_json::to_string(&text)?)
}

/// The round a PR that keeps changing was handed to a human for.
fn handoff_key(issue: &IssueRef, pr: u64) -> String {
    // Lowercase, as GitHub names are the same in any case.
    let issue = issue.canonical().to_ascii_lowercase();
    format!("autopilot:kept-changing-handoff:{issue}:{pr}")
}

/// Whether the latest round was settled because the PR keeps changing, and
/// no human was told yet: the comment or the label could not be written.
/// Another review would start the count again.
pub(super) fn handoff_due(db: &Database, issue: &IssueRef, pr: u64) -> Result<bool, MemoryError> {
    let latest = assessment::latest(db, &issue.repo, issue.number, pr)?;
    // One that was not settled yet still is by the review itself.
    let Some(a) = latest.filter(|a| kept_changing(a) && a.is_settled()) else {
        return Ok(false);
    };
    let told = super::read_current(db, &handoff_key(issue, pr))?;
    Ok(told.is_none_or(|drawer| drawer.content != a.round.to_string()))
}

/// Record that a human was told, so a requeue gets a new review.
pub(super) fn handed_off(db: &Database, issue: &IssueRef, pr: u64) -> Result<(), MemoryError> {
    if let Some(a) = assessment::latest(db, &issue.repo, issue.number, pr)?.filter(kept_changing) {
        super::write_current(db, &handoff_key(issue, pr), &a.round.to_string())?;
    }
    Ok(())
}

fn context(
    db: &Database,
    snapshot: &Snapshot,
    request: &ReviewRequest,
    selected: Slot,
    history: Option<&History>,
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
    let objections = match history {
        Some(history) => history.unanswered(db, key, selected, whole_pr)?,
        None => String::new(),
    };
    let references = snapshot.references(&full).map_err(incomplete)?;
    Ok((
        round,
        format!(
            "{prior}{objections}Full PR diff\n{full}\nCaller and test excerpts at reviewed head\n{references}"
        ),
    ))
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

#[allow(clippy::too_many_arguments)]
fn dispatch(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    issue: &IssueRef,
    pending: &[&assessment::ReviewRequest],
    prompt: &str,
    limits: ReviewLimits,
    settings: &Settings,
    progress: &mut Progress,
) -> Result<Option<round::Failure>, MemoryError> {
    let a = progress.a.clone();
    let from_queue = progress.from_queue;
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
    let batch = claim(db, &a)?;
    let mut out = round::Outcome::default();
    let mut saved = 0;
    // Stop before paying for another reviewer if the PR has moved on or
    // cannot be read. The caller reads it again and reports which.
    let proceed = || match snapshot.live(gh, issue) {
        Ok(live) => {
            let ready = match from_queue && live == Live::Unchanged {
                true => super::merge::still_ready(db, gh, issue),
                false => Ok(()),
            };
            if let Err(error) = &ready {
                tracing::warn!(pr = key.pr, %error, "not starting the next reviewer");
            }
            live == Live::Unchanged && ready.is_ok()
        }
        Err(error) => {
            tracing::warn!(pr = key.pr, %error, "cannot recheck the PR before the next reviewer");
            false
        }
    };
    let result = round::run_pending(db, &batch, &requests, limits, &mut out, proceed, |result| {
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
        )?;
        saved += 1;
        Ok(())
    });
    progress.launched |= out.launched;
    let mut votes = out.evidence.iter().map(assessment::scrub_result);
    progress.saved.extend(votes.by_ref().take(saved));
    progress.unsaved.extend(votes);
    result.map(|()| out.failure)
}

/// A name that looks like a credential is stored redacted, so it can no longer
/// be run. Its finding stays open and holds the PR.
fn runnable(check: &str) -> bool {
    !check.contains("[REDACTED")
}

#[allow(clippy::too_many_arguments)]
fn verify(
    db: &Database,
    repo: &str,
    snapshot: &Snapshot,
    a: &Assessment,
    settings: &Settings,
    reviews: &[ReviewEvidence],
    carried: &[Artifact],
    ran: &mut bool,
) -> Result<(), MemoryError> {
    let key = &a.key;
    let mut extra = vec![];
    for name in reviews
        .iter()
        .flat_map(|r| &r.result.judgment.findings)
        .filter(|f| f.category != Category::Other)
        .flat_map(|f| &f.proposed_checks)
        .filter(|name| runnable(name))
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
    // Give an earlier reviewer's open finding another chance to be settled by
    // the check it named. If there is no room, it stays open and holds the PR.
    // Proposals saved before an interruption still take up room.
    let room = MAX_PROPOSALS.saturating_sub(
        a.required_checks
            .iter()
            .filter(|c| !settings.focused_checks.contains(c))
            .filter(|c| !carried.iter().any(|artifact| artifact.check == **c))
            .count(),
    );
    // When every reviewer wants changes, that decides it. An inconclusive
    // extra check would only turn the fix into a hold.
    let open = if reviews
        .iter()
        .any(|r| r.result.judgment.verdict == review::ReviewVerdict::Pass)
    {
        evidence::unverified_findings(db, key, a.round)?
    } else {
        vec![]
    };
    for name in open
        .into_iter()
        .filter(|open| open.round < a.round)
        .flat_map(|open| open.finding.proposed_checks)
        .filter(|name| runnable(name))
    {
        let check = Check { name, file: None };
        if extra.len() < room
            && !a.required_checks.iter().any(|c| c.name == check.name)
            && !extra.contains(&check)
        {
            extra.push(check);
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
    let done = assessment::check_results(db, key, a.round)?;
    // Every vote is in, so an interrupted reviewer no longer matters.
    let mut missing = a
        .missing_or_skipped
        .iter()
        .filter(|m| lost_check(m))
        .cloned()
        .collect::<Vec<_>>();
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
        // The gate can be replaced or lose its approval while the reviewers
        // run. A skipped check would settle the round, and its votes would be
        // lost.
        let approved = gate_config::get_gate_config(db, repo)?.is_some_and(|now| {
            now.state == gate_config::GateConfigState::Approved
                && now.gate_commands() == gate.gate_commands()
        });
        if !approved {
            return Err(MemoryError::NotReady(format!(
                "the gate of {repo} was replaced or is no longer approved, so {} did not run. The votes are saved",
                check.name
            )));
        }
        let bin = settings.toolchain_bin.as_deref().unwrap_or(Path::new(""));
        let expected = carried.iter().find(|artifact| artifact.check == check);
        let marker = format!("{CHECK_INTERRUPTED} {}", check.name);
        let rerun = missing.contains(&marker);
        if !rerun {
            missing.push(marker.clone());
            assessment::mark_incomplete(db, key, a.round, missing.clone())?;
        }
        *ran = true;
        let verification =
            focused::verify_replay(snapshot, &gate, &check, bin, expected, remaining);
        let reproduced = verification.outcome == focused::Outcome::Reproduced;
        let evidence = CheckEvidence {
            check,
            verification,
        };
        // A pass now does not say what a lost run found.
        let settled = reproduced || !rerun;
        let saved = assessment::record_check_and_clear(
            db,
            key,
            a.round,
            &evidence,
            settled.then_some(marker.as_str()),
        );
        if let Err(error) = saved {
            let error = without_record_contents(error);
            return Err(MemoryError::NotReady(if reproduced {
                format!(
                    "could not save a reproduction by {}: {error}",
                    evidence.check.name
                )
            } else {
                format!(
                    "could not save the result of {}: {error}",
                    evidence.check.name
                )
            }));
        }
        if settled {
            missing.retain(|m| *m != marker);
        }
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
    let started = super::budget::started_reviews(db, &batch.date, &batch.id)?;
    let saved = assessment::review_results(db, &a.key, a.round)?
        .iter()
        .filter(|r| r.source.review_id == batch.id)
        .count()
        + usize::from(a.hosted.is_some());
    super::budget::release_unused_reviews(db, &batch.date, &batch.id)?;
    let missing = if started > saved {
        vec![REVIEW_INTERRUPTED.into()]
    } else {
        vec![]
    };
    assessment::mark_incomplete(db, &a.key, a.round, missing)?;
    latest(db, &a.key)
}

/// Fail if a round that the next review builds on is missing or unreadable.
pub(super) fn check_history(db: &Database, key: &SnapshotKey) -> Result<(), MemoryError> {
    History::load(db, key).map(drop)
}

fn initialize(
    db: &Database,
    snapshot: &Snapshot,
    settings: &Settings,
    prompt: &str,
    history: &History,
) -> Result<Assessment, MemoryError> {
    let key = snapshot.key();
    let previous = assessment::latest(db, &key.repo, key.issue, key.pr)?;
    let mut number = 1;
    let mut lost: Vec<String> = history
        .rounds
        .iter()
        .filter(|(a, _)| a.key.same_commit(key))
        .flat_map(|(a, _)| &a.missing_or_skipped)
        .filter(|m| lost_evidence(m))
        .cloned()
        .collect();
    if let Some(a) = previous {
        if a.resumes(key) {
            return Ok(a);
        }
        number = a
            .round
            .checked_add(1)
            .ok_or_else(|| MemoryError::Validation("assessment round overflow".into()))?;
        if matches!(a.state, State::Incomplete | State::DeferredBudget) {
            assessment::settle(db, &a, State::Held, assessment::SUPERSEDED.into())?;
        }
    }
    let mut selection = snapshot.selection().clone();
    if let Some((tier, round)) = history.tier_floor(key) {
        if tier > selection.tier() {
            selection.record(tier, &format!("{CARRIED_TIER} {round}"), &[]);
        }
    }
    let roles = evidence::required_evidence(selection.tier(), settings.selected())
        .slots
        .into_iter()
        .map(|s| role(settings, key, s, prompt))
        .collect();
    let mut checks = history
        .replay()
        .into_iter()
        .map(|a| a.check)
        .collect::<Vec<_>>();
    for check in &settings.focused_checks {
        if !checks.contains(check) {
            checks.push(check.clone());
        }
    }
    let mut a = Assessment::new(
        number,
        key.clone(),
        selection.tier(),
        selection.triggers().to_vec(),
        roles,
        checks,
    );
    lost.sort();
    lost.dedup();
    a.missing_or_skipped = lost;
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
    // The round can already be deeper than this diff and its votes ask for.
    // See History::tier_floor().
    let tier = a.tier.max(selection.tier());
    let extra = evidence::required_evidence(tier, settings.selected())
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
    assessment::extend_requirements(db, &a.key, a.round, tier, reasons, extra, vec![])?;
    Ok(true)
}

/// What one call has done so far. It outlives an error, so that a review that
/// was paid for is still reported.
struct Progress {
    a: Assessment,
    refusal: Option<review::ReviewRefusal>,
    /// Whether `advance` took the issue from the queue. A person who runs
    /// `review` by hand can review any issue.
    from_queue: bool,
    /// Whether this call started a reviewer, which may have been charged.
    launched: bool,
    /// Whether this call ran a focused check.
    checked: bool,
    settle: bool,
    /// The PR was found changed before the next reviewer started.
    stopped: Option<RetryReason>,
    /// Votes saved in this call, for the report if they cannot be read back.
    saved: Vec<structured::ReviewerResult>,
    /// Finished votes that could not be saved. Both lists are scrubbed.
    unsaved: Vec<structured::ReviewerResult>,
    unsaved_hosted: Option<(review::ReviewVerdict, String)>,
}

impl Progress {
    fn interrupted(&self, error: MemoryError) -> Retry {
        let unsaved = !self.unsaved.is_empty() || self.unsaved_hosted.is_some();
        let error = without_record_contents(error).to_string();
        Retry::new(
            if unsaved {
                RetryReason::VoteNotSaved
            } else {
                RetryReason::Interrupted
            },
            error,
        )
    }

    fn paid(&self) -> bool {
        self.launched || self.a.has_votes()
    }
}

/// Run or resume the review of one snapshot for `advance`. A review with
/// [`PrReview::retry`] is reported but not settled.
pub(super) fn run(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    settings: &Settings,
    request: &ReviewRequest,
) -> Result<PrReview, MemoryError> {
    run_round(db, gh, snapshot, settings, request, true).map_err(without_record_contents)
}

/// Deserializer messages may quote untrusted record contents. Keep only
/// where the record is broken.
pub fn without_record_contents(error: MemoryError) -> MemoryError {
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

/// Collect the votes and checks this round still needs.
#[allow(clippy::too_many_arguments)]
fn collect(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    settings: &Settings,
    request: &ReviewRequest,
    prompt: &str,
    history: &History,
    p: &mut Progress,
) -> Result<(), MemoryError> {
    let key = snapshot.key();
    let limits = ReviewLimits {
        daily_budget_usd: request.daily_budget_usd,
        max_budget_usd: settings.max_budget_usd,
        max_unpriced_reviews_per_day: request.max_unpriced_reviews_per_day,
    };
    while p.a.hosted.is_none() && !p.a.is_settled() {
        let a = p.a.clone();
        let reviews = assessment::review_results(db, key, a.round)?;
        if escalate(db, snapshot, &a, &reviews, settings, prompt)? {
            p.a = latest(db, key)?;
            continue;
        }
        let pending = a
            .required_roles
            .iter()
            .filter(|r| !reviews.iter().any(|e| e.request == **r))
            .collect::<Vec<_>>();
        if pending.is_empty() {
            verify(
                db,
                &request.issue.repo,
                snapshot,
                &a,
                settings,
                &reviews,
                &history.replay(),
                &mut p.checked,
            )?;
            break;
        }
        // If a controller died between launch and saving evidence, never
        // infer that an already paid session is safe to launch again.
        if a.missing_or_skipped.iter().any(|m| lost_evidence(m)) {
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
            .any(|r| *r != role(settings, key, r.slot, prompt))
        {
            assessment::mark_incomplete(
                db,
                key,
                a.round,
                vec!["review prompt or configuration changed".into()],
            )?;
            break;
        }
        // Do not pay for a review of a PR that has already moved on.
        p.stopped = match snapshot
            .live(gh, request.issue)
            .map_err(|e| MemoryError::NotReady(format!("Cannot recheck the PR: {e}")))?
        {
            Live::Unchanged => None,
            Live::BaseMoved => Some(RetryReason::BaseMoved),
            Live::Changed => Some(RetryReason::PrChanged),
            Live::NotOpen => Some(RetryReason::PrNotOpen),
        };
        if p.stopped.is_some() {
            break;
        }
        // Nor for an issue that a person took back while the last one ran.
        if p.from_queue && p.launched {
            super::merge::still_ready(db, gh, request.issue)?;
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
            match hosted_review(db, &a, limits, settings.review_timeout(), p)? {
                Ok(result) => {
                    if result.judged() {
                        assessment::record_hosted(db, key, a.round, &result)?;
                        p.unsaved_hosted = None;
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
            dispatch(
                db,
                gh,
                snapshot,
                request.issue,
                &pending,
                prompt,
                limits,
                settings,
                p,
            )?
        };
        match failure {
            None => assessment::mark_incomplete(db, key, a.round, vec![])?,
            Some(round::Failure::Deferred(reason)) => {
                let missing = vec![format!("{reason:?}")];
                assessment::defer(db, key, a.round, missing)?;
                p.refusal = Some(reason);
                p.settle = false;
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
                p.settle = attempt >= ROLE_ATTEMPTS;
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
        p.a = latest(db, key)?;
    }
    p.a = latest(db, key)?;
    Ok(())
}

/// Why this round must not be settled, if it must not. Settling a verdict
/// counts it toward the #404 limit at once, so read the PR first. If it
/// changed before every vote was in, or only its base moved, the votes stay in
/// this round, no review drawer or follow-up is recorded, and the caller still
/// gets the review to report and charge. The third such round in a row is
/// settled as a hold instead.
fn before_settling(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    settings: &Settings,
    request: &ReviewRequest,
    history: &History,
    p: &mut Progress,
) -> Result<Option<Retry>, MemoryError> {
    let retry = |reason, detail: String| Ok(Some(Retry::new(reason, detail)));
    let reason = match p.stopped {
        Some(RetryReason::PrNotOpen) => {
            return retry(RetryReason::PrNotOpen, "The PR is no longer open".into())
        }
        Some(reason) => reason,
        // A settled round is reused, but not to call a closed PR eligible.
        None if !snapshot.is_open() => {
            return retry(RetryReason::PrNotOpen, "The PR is no longer open".into())
        }
        None if !p.settle || !p.a.has_votes() => return Ok(None),
        None => match snapshot.live(gh, request.issue) {
            Ok(Live::NotOpen) => {
                return retry(RetryReason::PrNotOpen, "The PR is no longer open".into())
            }
            // Every vote is in, but for another commit or other requirements.
            // Settle that as a hold, so the verdict never counts.
            // It counts towards the limit like any other change.
            Ok(Live::Changed) => {
                let last = history.set_aside(snapshot.key()) + 1 >= MAX_SET_ASIDE;
                let mut missing = p.a.missing_or_skipped.clone();
                missing.push(if last { KEEPS_CHANGING } else { PR_CHANGED }.into());
                assessment::mark_incomplete(db, &p.a.key, p.a.round, missing)?;
                p.a = latest(db, snapshot.key())?;
                return Ok(None);
            }
            // A finding nobody could verify needs a human whether or not the
            // base moved, so settle the hold.
            live if evidence::has_unverified_finding(db, &p.a, settings.selected())? => {
                let marker = match live {
                    Ok(Live::BaseMoved) => BASE_MOVED,
                    Ok(_) => return Ok(None),
                    Err(error) => {
                        tracing::warn!(pr = p.a.key.pr, %error, "holding for an unverified finding without rechecking the PR");
                        NOT_RECHECKED
                    }
                };
                let mut missing = p.a.missing_or_skipped.clone();
                missing.push(marker.into());
                assessment::mark_incomplete(db, &p.a.key, p.a.round, missing)?;
                p.a = latest(db, snapshot.key())?;
                return Ok(None);
            }
            Ok(Live::BaseMoved) => RetryReason::BaseMoved,
            Ok(_) => return Ok(None),
            Err(e) => return retry(
                RetryReason::SnapshotUnread,
                format!("Review evidence saved. Cannot recheck the PR base: {e}. Retry on the same snapshot to reuse the saved votes."),
            ),
        },
    };
    let marker = match reason {
        RetryReason::BaseMoved => BASE_MOVED,
        _ => PR_CHANGED,
    };
    if p.a.has_votes() {
        let last = history.set_aside(snapshot.key()) + 1 >= MAX_SET_ASIDE;
        let mut missing = p.a.missing_or_skipped.clone();
        missing.retain(|m| m != marker);
        missing.push(if last { KEEPS_CHANGING } else { marker }.into());
        assessment::mark_incomplete(db, &p.a.key, p.a.round, missing)?;
        p.a = latest(db, snapshot.key())?;
        if last {
            p.settle = true;
            return Ok(None);
        }
    }
    if reason != RetryReason::BaseMoved {
        return retry(reason, format!("{marker}. Run it again"));
    }
    let next = if p.a.hosted.is_some() {
        "Refresh the checkout and retry. Hosted feedback is keyed to the head and may be reused."
    } else {
        "Refresh the checkout and retry for a fresh assessment"
    };
    retry(RetryReason::BaseMoved, format!("{BASE_MOVED}. {next}"))
}

fn run_round(
    db: &Database,
    gh: &mut dyn GhRunner,
    snapshot: &Snapshot,
    settings: &Settings,
    request: &ReviewRequest,
    from_queue: bool,
) -> Result<PrReview, MemoryError> {
    let key = snapshot.key();
    // First, because it can add or clear what the history says is lost.
    if let Some(a) = assessment::latest(db, &key.repo, key.issue, key.pr)? {
        recover(db, a)?;
    }
    let history = History::load(db, key)?;
    let (round, prompt) = context(db, snapshot, request, settings.selected(), history.as_ref())?;
    let history = history.unwrap_or_default();
    let a = initialize(db, snapshot, settings, &prompt, &history)?;
    let mut p = Progress {
        settle: !a.is_settled(),
        a,
        refusal: None,
        from_queue,
        launched: false,
        checked: false,
        stopped: None,
        saved: vec![],
        unsaved: vec![],
        unsaved_hosted: None,
    };
    let mut drawer = None;
    // From here on an error must not hide a review that was paid for. Without
    // one there is nothing to report, so it is returned as it is.
    let result = collect(
        db, gh, snapshot, settings, request, &prompt, &history, &mut p,
    )
    .and_then(|()| before_settling(db, gh, snapshot, settings, request, &history, &mut p))
    .and_then(|retry| {
        let decision = if retry.is_some() {
            evidence::Decision::Hold
        } else if p.settle {
            let (decision, id) = evidence::settle_round(
                db,
                &p.a,
                settings.selected(),
                request.dispatch_class,
                Some(round.clone()),
                request.gate_green,
            )?;
            drawer = id;
            decision
        } else {
            evidence::decide_stored(db, key, settings.selected())?
        };
        Ok((decision, retry))
    });
    let (decision, mut retry) = match result {
        Ok(result) => result,
        Err(error) if p.paid() => (evidence::Decision::Hold, Some(p.interrupted(error))),
        Err(error) => return Err(error),
    };
    let stored = latest(db, key).and_then(|a| {
        let reviews = assessment::review_results(db, key, a.round)?;
        let report = super::evidence_report::Report::load(db, &a, settings.selected(), decision)?.0;
        Ok((a, reviews, report))
    });
    let (a, reviews, mut report) = match stored {
        Ok(stored) => stored,
        Err(error) if p.paid() => {
            let mut failed = p.interrupted(error);
            if let Some(first) = retry.take() {
                failed.detail = format!("{}. Then: {}", first.detail, failed.detail);
            }
            retry = Some(failed);
            let mut report = super::evidence_report::Report::without_evidence(&p.a);
            report.reviewers.extend(p.saved.drain(..).map(Into::into));
            (p.a.clone(), vec![], report)
        }
        Err(error) => return Err(error),
    };
    for vote in &p.unsaved {
        report
            .skipped
            .push(format!("{:?} vote was not saved", vote.slot));
        report.reviewers.push(vote.clone().into());
    }
    if let Some((verdict, _)) = &p.unsaved_hosted {
        report
            .skipped
            .push(format!("hosted Codex vote ({verdict:?}) was not saved"));
    }
    let mut outcome = evidence::aggregate(&reviews, decision);
    outcome.timed_out |= a
        .failures
        .last()
        .is_some_and(|f| f.timed_out && !reviews.iter().any(|r| r.result.slot == f.slot));
    if let Some(retry) = &retry {
        // No aggregate verdict can authorize this snapshot. If votes exist,
        // mark the process as successful so this is not read as a crash.
        outcome.process_success =
            a.has_votes() || !p.unsaved.is_empty() || p.unsaved_hosted.is_some();
        outcome.verdict = None;
        report.decision = retry.reason.label().into();
        // The command reports the retry separately. Keep paid reasons visible
        // even when the reviewer supplied no structured findings.
        // One that was not saved is only here.
        let reasons = evidence::review_reasons(
            report
                .reviewers
                .iter()
                .map(|v| (v.slot, v.verdict, v.reason.as_str())),
        );
        outcome.reason = Some(reasons)
            .filter(|reasons| !reasons.is_empty())
            .or_else(|| report.hosted.as_ref().map(|h| h.reason.clone()))
            .or_else(|| p.unsaved_hosted.take().map(|(_, reason)| reason))
            .or_else(|| Some(retry.detail.clone()));
    } else if let Some(hosted) = &a.hosted {
        outcome.verdict = (!outdated(&a)).then_some(hosted.verdict);
        outcome.process_success = true;
        outcome.reason = report.hosted.as_ref().map(|h| h.reason.clone());
        outcome.timed_out = false;
    } else if !a.missing_or_skipped.is_empty() {
        outcome.reason = Some(a.missing_or_skipped.join("; "));
    }
    // It is about a PR that has since changed, so do not post it there. A
    // base-only retry is reported with it, and the caller posts nothing.
    if outdated(&a) || (retry.is_none() && unconfirmed(&a)) {
        outcome.follow_up = None;
    }
    let mut follow_up_truncated = false;
    if let Some(text) = outcome.follow_up.take() {
        let safe = super::scrub::scrub_and_bound(&text, super::lineage::MAX_LINEAGE_FIELD_CHARS);
        follow_up_truncated = safe.truncated;
        outcome.follow_up = Some(safe.text);
    }
    Ok(PrReview {
        issue: request.issue.clone(),
        pr_number: key.pr,
        decision: review::decide_merge(
            request.gate_green,
            request.dispatch_class,
            outcome.judgment(),
        ),
        outcome,
        record_drawer_id: drawer,
        refusal: p.refusal,
        retry,
        follow_up_comment: None,
        follow_up_truncated,
        round: Some(round),
        dispatched: Some(p.launched),
        checked: p.checked,
        evidence: Some(report),
        assessment: Some(a),
    })
}

fn hosted_review(
    db: &Database,
    a: &Assessment,
    limits: ReviewLimits,
    timeout: Duration,
    p: &mut Progress,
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
    p.launched = true;
    if let (true, Some(verdict), Some(reason)) =
        (outcome.judged(), outcome.verdict, outcome.reason.as_deref())
    {
        let limit = super::lineage::MAX_LINEAGE_FIELD_CHARS;
        let reason = assessment::hosted_reason(reason, key.pr, limit);
        p.unsaved_hosted = Some((verdict, reason));
    }
    budget::settle_review(db, &date, &id, 0, ReviewCharge::Launched(None))?;
    Ok(Ok(outcome))
}
