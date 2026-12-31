//! Advance an issue through PR creation, tiered review, remediation and merge.
//! Settled assessments are reused only at the identical snapshot. Real
//! evidence holds notify once, and repeated holds leave burst capacity
//! for the next issue.
//!
//! Rung 8's queue names ten reasons an issue is not dispatched. Nine of them
//! are transient or terminal-by-design: a budget rolls over, a cap frees, a
//! human re-labels. One is neither.
//! [`super::queue::DeferReason::AlreadySucceeded`] is reported on every tick,
//! forever, and until this module nothing anywhere acted on it.
//!
//! That is the open end of the spec's data flow. An IC goes green and pushes
//! its branch; `run_issue` records the success and clears the dispatch-state
//! drawer; and then the arc the spec draws — *"Lead dispatches REVIEWER …
//! PASS + low-risk + class matches → Lead merges … records outcome, cleans
//! worktree"* — simply stopped. Every piece of it was built: rung 5 reviews
//! and decides, rung 6 merges and labels. Nothing joined them, so a green PR
//! waited on a human to notice it and type two more commands.
//!
//! [`advance_pass`] is that join. For each issue whose lineage records a
//! success, it opens the pull request if the branch has none, reviews it if
//! no review has read the PR's current head commit, applies rung 6's merge
//! authority, and — once the PR has landed — gives the worktree back.
//!
//! # The pull request nobody opened ⟨defect 7⟩
//!
//! This header used to read *"an IC goes green, pushes its branch and opens a
//! PR"*, and for eleven rungs that was an assumption rather than a
//! description. The spec says it — *"every IC terminal state is an open PR"*,
//! and its data flow draws *"push feature branch, open PR"* — but no code
//! anywhere implemented the second half. [`super::turn_prompt`] never asked
//! the IC for a pull request, or even for a push; [`super::gh`] had `pr
//! view`, `pr list` and `pr merge`, and no `pr create`. The first live run's
//! pull request was opened by hand, and nothing in the loop could have
//! noticed.
//!
//! It is the ladder's worst stall because it is the one nothing recovers
//! from. [`super::run::run_issue`] refuses to dispatch an issue whose lineage
//! records a success, so an IC cannot be sent back to open the pull request
//! it did not open; this pass then reports `NoOpenPr` on every tick, forever,
//! and only a human unlabelling the issue breaks the cycle.
//!
//! [`open_pull_request`] closes it, by the same move rung 10 made on
//! `AlreadySucceeded`: a permanent dead end becomes a step. The other half is
//! in [`super::turn_prompt`], where the **push** is now part of the goal
//! condition rather than a line of prose — a gate runs in the worktree, so
//! until now an IC could edit, commit, go green and report `met` truthfully
//! without the work ever reaching the remote.
//!
//! # What this module does not decide
//!
//! Deliberately almost everything. It runs no gate, judges no diff, and holds
//! no merge of its own: [`super::review::decide_merge`] is still the single
//! fail-closed answer to *"may this merge?"*, reached through
//! [`super::merge::execute_merge`] exactly as `autopilot merge` reaches it.
//! This module chooses only **which issue is at which step**, and it does so
//! from values it can point at — a label, a recorded verdict, two commit
//! SHAs compared for equality. There is no step in it where a language model
//! would be reading anything but its own guess, and so, like rungs 7 and 8,
//! it makes no model call at all.
//!
//! # Why it is not part of the Lead tick
//!
//! Rung 8 settled that *"a tick does not review or merge"*, because chaining
//! them would make the smallest unit of Lead activity the largest blast
//! radius. That holds, and nothing here changes `lead_tick`. `advance` is a
//! second, separately-authorized command that composes rungs 5 and 6 over the
//! issues rung 8's queue has finished with. An operator's cron runs the two
//! in order — `lead` starts work, `advance` finishes it — and each still
//! refuses on its own terms.
//!
//! # The two gates on the irreversible half
//!
//! Reviewing happens by default: it is already-authorized activity, bounded
//! by rung 5's own dollar and unpriced-call ceilings, and it is what makes
//! the merge decision available at all. **Merging does not.** Without
//! [`AdvanceConfig::merge`] the pass still runs [`super::merge::execute_merge`]
//! — every guard, every read — as a **rehearsal** (`dry_run`), except for the
//! review-round-limit hold under `--remediate`, which posts its PR comment
//! and issue label for real. [`AdvanceConfig::dry_run`] suppresses those
//! writes too. Merge is
//! the only irreversible action in the subsystem, and rung 9's precedent
//! applies: a bound that limits an already-authorized activity may default
//! on; a switch that decides whether a new kind of irreversible action
//! happens at all is an operator's explicit choice.
//!
//! # The other branch of the same fork ⟨rung 11⟩
//!
//! The reviewer's verdict is a fork, and rung 10 executed one side of it.
//! `PASS` merged; `NEEDS CHANGES` held the PR, commented, and moved the issue
//! to `agent:blocked` for a human. [`super::remediate`] executes the other
//! side, and this module is where it is decided, because this is where the
//! verdict is read.
//!
//! Under `--remediate`, a `needs_changes` verdict about the PR's **current
//! head** arms a re-dispatch instead of handing the PR over, and the merge is
//! then rehearsed rather than executed. That last part is the mechanism, not a
//! detail: rung 6's real hold sets `agent:blocked`, which strips `agent:ready`
//! and drops the issue out of the very listing [`advance_pass`] and the Lead
//! are built from — so a re-dispatch armed alongside it would never be
//! dispatched, and no question marker exists for `blocked::poll_answer` to
//! recover it by.
//!
//! The hand-off to a human still happens; it happens *later*, when the
//! automation has actually given up, and there are two ways it can.
//! `remediate::arm_remediation` checks the attempt cap first and answers
//! `CapReached`, which is not `in_force`, so a remediation that has spent its
//! own cap falls through to the real merge and rung 6 comments and labels
//! exactly as it always did. That is the spec's *"on exhaustion the PR stays
//! open for a human — never merged with an unresolved finding"*, with both
//! halves reachable. It then checks the review-round limit (#404) and answers
//! `RoundLimitReached` after `max_review_rounds` consecutive `needs_changes`
//! reviews of one PR: nothing is armed, and the merge step holds the PR for a
//! human with one comment on it, with or without `--merge`.
//!
//! # No eleventh drawer kind
//!
//! Every action *this* module takes is already recorded by the rung that owns
//! it: rung 5 writes a review record, rung 6 writes a merge record, and both
//! dedupe their own repeats. A record of *"I orchestrated"* would answer no
//! question the two of them cannot already answer, and rung 9's rule for the
//! tenth kind was that a kind earns its place by making a specific question
//! answerable later. This one does not.
//!
//! ⟨rung 11⟩ [`super::remediate::RemediationRecord`] *is* an eleventh kind,
//! and it earns its place by that same rule: it is not a record of an action
//! taken, it is the state two other modules read to decide whether to act at
//! all. Nothing else in the subsystem can answer *"which findings is this
//! dispatch supposed to be fixing?"*.
//!
//! # Ordering, which is this ladder's recurring bug class
//!
//! Within one issue: **look up the PR → open it if there is none → review →
//! merge → clean up.** The
//! cleanup is last and every part of it is idempotent, because by then the
//! merge has happened and cannot be undone — a cleanup failure is reported,
//! never propagated, exactly as rung 6 treats a label write that fails after
//! a merge lands.
//!
//! The worktree is removed **after the PR lands, never when the IC goes
//! green**, and the two facts are the same fact: the worktree is the
//! reviewer's input. Removing it at success would delete the checkout the
//! next step reads, and a reviewer pointed at a checkout that does not
//! contain the branch does not fail — it writes a confident review of
//! something else.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::autopilot::{issue_lock, lead::RepoTarget};
use crate::db::schema::Database;
use crate::error::MemoryError;

use super::gh::{self, GhRunner, MergeStrategy, PrLookup};
use super::labels::{self, AgentLabel, DispatchEligibility};
use super::lineage::{self, AttemptOutcome};
use super::merge::{self, serialize_issue, MergeExecution, MergeRequest};
use super::remediate::{self, ArmOutcome, ArmRequest};
use super::review::{self, PrReview, ReviewRequest, ReviewRunner, ReviewVerdict};
use super::worktree::{self, WorktreeRemoval};
use super::{dispatch_state, gate_config, queue, validate_repo, IssueRef};

/// How many issues one pass will carry a step forward.
///
/// A bound on a pass, not a persisted counter: it exists so a cron entry that
/// fires every few minutes cannot start twenty reviews at once on the morning
/// after a productive night. Rung 5's ceilings still bound the *day*; this
/// bounds the burst.
pub const DEFAULT_MAX_ADVANCES_PER_PASS: usize = 3;

/// Policy for one advance pass.
#[derive(Debug, Clone)]
pub struct AdvanceConfig {
    /// The repos to look at, and where each is checked out.
    pub targets: Vec<super::lead::RepoTarget>,
    /// How many `agent:ready` issues to list per repo.
    pub max_issues_per_repo: u32,
    /// See [`DEFAULT_MAX_ADVANCES_PER_PASS`].
    pub max_advances_per_pass: usize,
    /// Whether merges are executed. Off means every merge step is rehearsed,
    /// with one exception: under `remediate`, the review-round-limit hold
    /// (#404) is still posted for real, because nothing else tells a human.
    pub merge: bool,
    /// Whether a `needs_changes` verdict arms a re-dispatch (rung 11).
    ///
    /// Off by default, and off is exactly rung 10's behaviour: the PR is held,
    /// commented and flipped to `agent:blocked` for a human. On, the same
    /// verdict instead re-opens the issue for the IC that wrote it, and the
    /// merge is rehearsed rather than executed so the issue keeps the
    /// `agent:ready` label the Lead dispatches from.
    ///
    /// A switch rather than a default because turning it on changes what an
    /// existing `advance --merge` cron does: it re-opens work a human may
    /// believe is finished. A new optional feature must not alter the
    /// behaviour of a configuration that predates it (rung 9's lesson 43),
    /// and rungs 9 and 10 set the precedent with `--advisor` and `--merge`.
    /// The bounds on how much a remediation may spend are separate and
    /// always on.
    ///
    /// It is deliberately *not* justified as a guard against a human pushing
    /// to the branch at the same time: the spec records the operating
    /// assumption that this does not happen, and a flag would be a poor guard
    /// against it in any case.
    pub remediate: bool,
    /// The per-issue attempt cap remediations are dispatched under.
    ///
    /// Must be the value the Lead's [`super::run::RunConfig`] uses. A
    /// remediation armed against one cap and dispatched under another either
    /// never fires or never stops, and this module is the half that decides
    /// when the automation gives up and tells a human.
    pub attempt_cap: u32,
    /// How many consecutive `needs_changes` rounds one PR gets before a
    /// remediation stops being armed and the PR is held for a human (#404),
    /// unless the PR turns out to be merged or closed.
    ///
    /// Read only when `remediate` is on, and only here: this pass is what
    /// arms a fix, so the Lead has no matching setting to keep in step.
    /// See [`remediate::DEFAULT_MAX_REVIEW_ROUNDS`].
    pub max_review_rounds: u32,
    pub strategy: MergeStrategy,
    pub delete_branch: bool,
    /// Change nothing anywhere: no merge, no comment, no label, no cleanup.
    /// Implies a rehearsed merge regardless of [`AdvanceConfig::merge`].
    pub dry_run: bool,
    pub daily_budget_usd: f64,
    pub max_unpriced_reviews_per_day: u32,
    /// Where [`super::worktree::worktree_path`] resolves issue checkouts.
    pub worktree_root: PathBuf,
}

impl AdvanceConfig {
    /// Reject a configuration whose bounds cannot bind.
    ///
    /// The NaN check is rung 5's, spelled the same way rather than
    /// approximated: a NaN ceiling makes every `spent >= budget` comparison
    /// false, so the bound does not fail closed — it silently disappears.
    pub fn validate(&self) -> Result<(), MemoryError> {
        if !self.daily_budget_usd.is_finite() || self.daily_budget_usd <= 0.0 {
            return Err(MemoryError::Config(
                "daily_budget_usd must be a finite, positive number".into(),
            ));
        }
        if self.max_advances_per_pass == 0 {
            return Err(MemoryError::Config(
                "max_advances_per_pass must be at least 1".into(),
            ));
        }
        // Checked whether or not `remediate` is set. A cap of zero is a
        // nonsense configuration however it is read, and validating it only
        // under the new flag would let the same value pass one command line
        // and fail the next.
        if self.attempt_cap == 0 {
            return Err(MemoryError::Config("attempt_cap must be at least 1".into()));
        }
        // Checked whether or not `remediate` is set, for the reason the cap
        // is: the same value must not pass one command line and fail the
        // next.
        if self.max_review_rounds == 0 {
            return Err(MemoryError::Config(
                "max_review_rounds must be at least 1".into(),
            ));
        }
        for target in &self.targets {
            validate_repo(&target.repo)?;
        }
        Ok(())
    }
}

/// Why an issue in a backlog was not carried forward.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum SkipReason {
    /// No approved gate config, so there are no gate commands to build a
    /// review prompt from. Named here so the operator reads "onboard this
    /// repo" rather than a per-issue error.
    RepoNotApproved,
    /// A different repo owns this gate config storage key.
    GateConfigRepoMismatch { owner: String },
    /// Rung 6's label eligibility said no. An `agent:exhausted` or
    /// `agent:blocked` issue is one a human has taken back.
    NotEligible { eligibility: DispatchEligibility },
    /// Lineage records no success yet, so there is nothing to advance. This
    /// is the ordinary case for most of a backlog, and it is the exact
    /// complement of the queue's `AlreadySucceeded`.
    NoSuccessYet,
    /// The backlog names a repo no `--repo` target gives a checkout for, so
    /// there is nowhere to read a worktree from. Distinct from
    /// [`SkipReason::RepoNotApproved`], which would tell an operator to
    /// onboard a repo that is already onboarded.
    NoCheckout,
    /// The pass's own burst limit was reached before this issue's turn.
    PassLimitReached { limit: usize },
}

/// An issue that could not be carried forward, and why.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skipped {
    #[serde(serialize_with = "serialize_issue")]
    pub issue: IssueRef,
    pub reason: SkipReason,
}

/// A succeeded issue that cannot move, and what is in the way.
///
/// Every variant is a fact about the world rather than a failure of this
/// module, and every one is reported on each pass. That repetition is
/// deliberate: the fix for each is a human action, and an operator who stops
/// being told stops acting.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "stall", rename_all = "snake_case")]
pub enum Stall {
    /// No open pull request on the issue's branch, and Autopilot did not
    /// open one. Every reason is a fact about the world; see [`NoPrReason`].
    NoOpenPr { branch: String, reason: NoPrReason },
    /// More than one open PR shares the branch. GitHub permits it, and the
    /// candidates can target different bases, so picking one would mean
    /// merging a PR nobody named. See [`super::gh::PrLookup::Ambiguous`].
    AmbiguousPr { numbers: Vec<u64> },
    /// A review is needed and the issue's worktree is gone.
    ///
    /// **Fails closed rather than falling back to the main checkout.** The
    /// reviewer reads a diff from the checkout it is pointed at; one that
    /// does not contain the branch yields a confident review of the wrong
    /// thing, and that review is what authorizes a merge. Paying for it
    /// would be worse than paying for nothing.
    WorktreeMissing { path: String },
}

/// Why an issue with a recorded success has no open pull request.
///
/// Only one of these — nothing was ever opened, and the branch carries
/// commits — is a situation Autopilot resolves by itself, and it does not
/// appear here at all: it becomes [`AdvanceStep::OpenedPr`]. What is left is
/// the set of answers that are **not** "open a pull request", and keeping
/// them apart is the whole point. Rung 10 collapsed them into a bare
/// `NoOpenPr` and the operator could not tell a human's decision from a
/// dispatch that never reached the remote.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum NoPrReason {
    /// A pull request was opened on this branch and is now closed or merged.
    ///
    /// **Autopilot does not open a second one**, and this is the guard that
    /// makes opening the first one safe at all. A human closing a PR is a
    /// decision, and re-opening it every few minutes would overrule that
    /// decision with a cron entry. A *merged* one means the work landed and
    /// only the issue's label is stale — a second PR there would propose an
    /// empty diff forever.
    PriorPr { numbers: Vec<u64> },
    /// GitHub refused the create: the branch carries nothing the base does
    /// not already have, or is not on the remote at all.
    ///
    /// The loud form of the defect this module exists to stop being silent
    /// about. It names a dispatch that recorded a success without pushing —
    /// or, legitimately but rarely, an issue that needed no code change.
    BranchNotPushed { detail: String },
    /// A pull request appeared between the "has one ever existed?" read and
    /// the create. Nothing is wrong and nothing needs doing: the next pass's
    /// ordinary lookup finds it.
    RaceLost,
    /// The base recorded at dispatch time is not a branch — a SHA or a tag,
    /// both legal `--base` values to cut from, but a pull request cannot
    /// target a commit (#338). Fails closed rather than silently falling
    /// back to the repo's default branch, whose diff is not the diff that
    /// was cut.
    BaseNotBranch { base: String },
}

/// The step an issue is at.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum AdvanceStep {
    /// No pull request is open on the branch, and the pass has not yet asked
    /// GitHub whether one ever was. The transient step [`next_step`] returns
    /// and [`advance_issue`] always replaces — with [`AdvanceStep::OpenedPr`]
    /// or with a [`Stall::NoOpenPr`] naming the reason.
    ///
    /// It exists because the two halves need different powers. Deciding
    /// *which step an issue is at* is pure over the database, and rung 10
    /// made it so on purpose; deciding *whether a pull request may be opened*
    /// needs two GitHub reads and a write. Folding the second into
    /// [`next_step`] would have cost that purity, which is what makes the
    /// step table exhaustively testable without a network.
    NeedsPr { branch: String },
    /// `--dry-run`: a pull request **would** have been opened against
    /// `base_branch`, and was not.
    ///
    /// A step rather than a [`Stall`], though nothing was written. Every
    /// `Stall` is a fact about the world that only a human can change, and is
    /// re-reported on every pass for ever; this is neither — it is an
    /// artifact of the flag, and it stands in for the write a real pass would
    /// have made. Modelled as a stall it would also have been free of the
    /// burst limit ([`took_a_step`]), so a rehearsal over twenty green issues
    /// would predict twenty pull requests for a pass that in fact opens
    /// `max_advances_per_pass` of them and stops. This is the same shape as
    /// the rehearsed *review*, which has always been an
    /// [`AdvanceStep::Review`] under `--dry-run` and has always been charged.
    WouldOpenPr { base_branch: String },
    /// This pass opened the pull request.
    ///
    /// A step in its own right, and the pass stops here rather than flowing
    /// into the review. `advance_issue`'s contract is one step per issue per
    /// pass, and the alternative — create, then review, then merge in a
    /// single call — would make the first pass after a green IC the single
    /// most expensive thing the subsystem does, on an issue whose pull
    /// request has existed for under a second. The next pass reviews it
    /// through the ordinary path, from a lookup rather than from a value
    /// this pass is holding.
    OpenedPr {
        pr_number: u64,
        base_branch: String,
        url: String,
    },
    /// The PR's current head has never been reviewed.
    Review {
        pr_number: u64,
        head_sha: String,
        base_branch: String,
        gate_green: bool,
    },
    /// A review has read this exact head commit; rung 6 decides from here.
    Merge {
        pr_number: u64,
        head_sha: String,
        gate_green: bool,
    },
    /// Something a human has to resolve.
    Stalled(Stall),
}

/// What one issue's pass did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Advanced {
    #[serde(serialize_with = "serialize_issue")]
    pub issue: IssueRef,
    /// The class the review and the merge decision ran under. See
    /// [`dispatch_class`].
    pub dispatch_class: String,
    pub step: AdvanceStep,
    pub review: Option<PrReview>,
    /// The follow-ups this pass posted, or tried to, for reviews recorded
    /// before it (#408): a post that failed, or one never attempted. This
    /// pass's own review reports its follow-up on `review`. Left out of the
    /// JSON when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub follow_up_retries: Vec<review::FollowUpRetry>,
    /// What rung 11 did about a `needs_changes` verdict, or that it cleared a
    /// fix that no longer applies, which does not need `--remediate`. `None`
    /// when it did neither.
    pub remediation: Option<ArmOutcome>,
    pub merge: Option<MergeExecution>,
    pub cleanup: Option<Cleanup>,
}

impl Advanced {
    /// Whether this pass has done something a later error must not hide.
    /// That includes a limit it reached and a follow-up it could not post.
    fn did_something(&self) -> bool {
        self.review.is_some()
            || self.merge.is_some()
            || self.remediation.is_some()
            || !self.follow_up_retries.is_empty()
    }
}

/// Terminal bookkeeping for an issue whose PR has landed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cleanup {
    /// Whether a dispatch-state drawer was still present and was removed.
    ///
    /// Normally false: `run_issue` clears it when the IC goes green. It is
    /// attempted anyway because the paths that keep a drawer — a run paused
    /// on the daily budget, an infrastructure failure, an escalation — can
    /// all be followed by a later green run, and a drawer left behind holds a
    /// concurrency slot against work that has landed.
    pub dispatch_state_cleared: bool,
    pub worktree: WorktreeRemoval,
    /// A cleanup failure, reported rather than propagated: the merge has
    /// already happened, and losing the report of an irreversible action
    /// because the tidying failed is rung 6's mistake, not one to repeat.
    pub error: Option<String>,
}

/// Something that went wrong on one issue, which the pass survived.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdvanceProblem {
    pub what: String,
    pub detail: String,
}

impl AdvanceProblem {
    /// The only way to report an error, so that none quotes a stored record.
    fn new(what: impl Into<String>, error: MemoryError) -> Self {
        Self {
            what: what.into(),
            detail: super::coordinator::without_record_contents(error).to_string(),
        }
    }
}

/// One advance pass.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdvanceReport {
    pub dry_run: bool,
    /// Whether merges were executed or rehearsed.
    pub merge_enabled: bool,
    /// Whether a `needs_changes` verdict re-opened the issue (rung 11) or was
    /// held for a human (rung 10's behaviour).
    pub remediate_enabled: bool,
    pub advanced: Vec<Advanced>,
    /// Closed issues whose stale ready label was removed after a human merge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cleared_ready: Vec<String>,
    pub skipped: Vec<Skipped>,
    /// Per-issue and per-repo failures. A pass that reports problems still
    /// advanced everything it could: one repo's `gh` outage must not strand
    /// another repo's merged PR.
    pub problems: Vec<AdvanceProblem>,
}

/// An issue whose lineage records a success and whose labels still opt in.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub issue: IssueRef,
    /// The issue's title, verbatim from the backlog listing — the title of
    /// the pull request this pass may have to open. Taken from the listing
    /// already in hand rather than re-read per issue: `gh issue list` returns
    /// it, and a second `gh issue view` would buy nothing but a chance for
    /// the two to disagree.
    pub issue_title: String,
    /// Where the repo is checked out.
    pub repo_path: PathBuf,
    /// The `risk:*` label's value, by [`super::queue::risk_label`]'s rules.
    pub risk_label: Option<String>,
    /// The commit the gate was green at.
    pub green_commit_sha: Option<String>,
}

/// The dispatch class an advance runs under.
///
/// **The `risk:*` label, or `unclassified`.** Rung 8's `class_for`, with no
/// new resolution rule and — unlike rung 9's `resolve_class` — no advisor
/// call.
///
/// Two reasons not to ask a model here. The cheap one is lesson 34: by this
/// point the work is done and reviewed, and a class is either stated by a
/// label or absent. The load-bearing one is that this value is half of
/// `decide_merge`'s `ClassMismatch` test, so it is precisely the input that
/// decides whether a PR may merge **without a human**. Requiring a human to
/// have written `risk:documentation` before that can happen is not a gap in
/// the automation; it is the authorization.
///
/// The dispatch-time class recorded in the dispatch-state drawer is
/// deliberately not consulted: `run_issue` clears that drawer when the IC
/// goes green, so reading it would make the class depend on whether an
/// unrelated cleanup had run.
pub fn dispatch_class(risk_label: Option<&str>) -> String {
    super::lead::class_for(risk_label, super::lead::UNCLASSIFIED)
}

/// Whether [`plan_advance`] would list `issue`, labels aside: the two facts
/// it reads from the database before it looks at any PR — an approved gate
/// config for the repo, and a recorded [`AttemptOutcome::Success`].
///
/// For rung 6's approval hold, which must not tell a human that approving
/// is all it takes when this pass would skip the issue as
/// [`SkipReason::RepoNotApproved`] or [`SkipReason::NoSuccessYet`]. A PR
/// prepared by hand and taken through `autopilot review` and `autopilot
/// merge` has no recorded success, so `advance` never picks it up, whatever
/// its labels say. Kept beside `plan_advance` so the two cannot drift.
///
/// [`SkipReason::NoCheckout`] is not covered: the configured targets are an
/// `advance` argument, and rung 6 does not see them.
pub(super) fn advance_would_track(db: &Database, issue: &IssueRef) -> Result<bool, MemoryError> {
    Ok(gate_config::is_gate_config_approved(db, &issue.repo)?
        && remediate::own_status(db, issue)?
            .is_some_and(|s| s.best_verdict == Some(AttemptOutcome::Success)))
}

/// Choose the issues one pass will look at.
///
/// Pure over the database and `backlogs` — no network, no writes — for the
/// reason [`super::queue::plan_queue`] is: the choosing is then testable
/// exhaustively without a GitHub call.
///
/// Rung 7's escalation flag is deliberately **not** consulted. An escalation
/// says an approach is not converging; a recorded success settles that
/// question, and holding a green PR behind a stale flag would strand landed
/// work behind a warning about work that is finished.
pub fn plan_advance(
    db: &Database,
    backlogs: &[queue::RepoBacklog],
    config: &AdvanceConfig,
) -> Result<(Vec<Candidate>, Vec<Skipped>), MemoryError> {
    config.validate()?;
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();

    for backlog in backlogs {
        validate_repo(&backlog.repo)?;
        let repo_approved = match gate_config::is_gate_config_approved(db, &backlog.repo) {
            Ok(approved) => approved,
            Err(MemoryError::GateConfigRepoMismatch { owner, .. }) => {
                for listing in &backlog.issues {
                    skipped.push(Skipped {
                        issue: IssueRef::new(backlog.repo.clone(), listing.number),
                        reason: SkipReason::GateConfigRepoMismatch {
                            owner: owner.clone(),
                        },
                    });
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        let repo_path = config
            .targets
            .iter()
            .find(|t| t.repo == backlog.repo)
            .map(|t| t.path.clone());

        for listing in &backlog.issues {
            let issue = IssueRef::new(backlog.repo.clone(), listing.number);
            if !repo_approved {
                skipped.push(Skipped {
                    issue,
                    reason: SkipReason::RepoNotApproved,
                });
                continue;
            }
            let eligibility = labels::eligibility(&listing.labels);
            if !eligibility.is_eligible() {
                skipped.push(Skipped {
                    issue,
                    reason: SkipReason::NotEligible { eligibility },
                });
                continue;
            }
            // Never another repository's green commit, under a key they share.
            let status = remediate::own_status(db, &issue)?;
            let Some(status) = status.filter(|s| s.best_verdict == Some(AttemptOutcome::Success))
            else {
                skipped.push(Skipped {
                    issue,
                    reason: SkipReason::NoSuccessYet,
                });
                continue;
            };
            // A backlog for a repo with no target is unreachable through
            // `advance_pass` (the backlogs are built from the targets), but
            // the function is public and pure, so it must not silently
            // invent a path.
            let Some(repo_path) = repo_path.clone() else {
                skipped.push(Skipped {
                    issue,
                    reason: SkipReason::NoCheckout,
                });
                continue;
            };
            candidates.push(Candidate {
                issue,
                issue_title: listing.title.clone(),
                repo_path,
                risk_label: queue::risk_label(&listing.labels),
                green_commit_sha: status.best_commit_sha,
            });
        }
    }

    // Oldest issue first, so a pass truncated by the burst limit works
    // through the backlog in a stable order instead of re-picking whichever
    // repo GitHub listed first. The key is immutable, rung 8's rule.
    candidates.sort_by(|a, b| {
        a.issue
            .repo
            .cmp(&b.issue.repo)
            .then(a.issue.number.cmp(&b.issue.number))
    });
    Ok((candidates, skipped))
}

/// Which step `candidate` is at, given the PR lookup's answer.
///
/// Pure over the database and `lookup`.
///
/// The review trigger is **"no review has read this head commit"**, not "no
/// review exists". It is the same equality rung 6 enforces before merging —
/// a review authorizes the commit it read and no other — so an IC that
/// pushed a fix is re-reviewed automatically, and a PR whose head has not
/// moved is never re-reviewed and never re-billed.
pub fn next_step(
    db: &Database,
    candidate: &Candidate,
    lookup: &PrLookup,
    worktree_root: &Path,
    attempt_cap: u32,
) -> Result<AdvanceStep, MemoryError> {
    next_step_for_snapshot(db, candidate, lookup, worktree_root, attempt_cap, None)
}

fn next_step_for_snapshot(
    db: &Database,
    candidate: &Candidate,
    lookup: &PrLookup,
    worktree_root: &Path,
    attempt_cap: u32,
    key: Option<&super::snapshot::SnapshotKey>,
) -> Result<AdvanceStep, MemoryError> {
    let pr = match lookup {
        PrLookup::None => {
            return Ok(AdvanceStep::NeedsPr {
                branch: worktree::branch_name(&candidate.issue),
            })
        }
        PrLookup::Ambiguous { numbers } => {
            return Ok(AdvanceStep::Stalled(Stall::AmbiguousPr {
                numbers: numbers.clone(),
            }))
        }
        PrLookup::Found(pr) => pr,
    };

    // The gate was green at *some* commit. Asserting it is green at the PR's
    // head is only true when they are the same commit — a branch with
    // commits pushed after the green run has unverified code at its head, and
    // `decide_merge` requires green for the auto-merge it authorizes.
    //
    // An absent green SHA answers false, not true: unknown fails closed.
    //
    // Compared case-insensitively, the way `merge::evaluate` compares the
    // same two values. A differently-cased spelling of one commit is one
    // commit, and treating it as two would answer "not green" about a green
    // gate — silently, and while looking healthy.
    let gate_green = candidate
        .green_commit_sha
        .as_deref()
        .is_some_and(|sha| !sha.is_empty() && sha.eq_ignore_ascii_case(&pr.head_sha));

    // A structured assessment supersedes the legacy drawer, including
    // holds with no projected verdict and budget deferrals. Live callers
    // always supply the full identity, even before the first assessment.
    let assessment =
        super::assessment::latest(db, &candidate.issue.repo, candidate.issue.number, pr.number);
    // An unreadable evidence chain cannot be repaired by paying for another
    // review. Route it to the merge guard for a visible missing-evidence hold.
    let merge_step = || AdvanceStep::Merge {
        pr_number: pr.number,
        head_sha: pr.head_sha.clone(),
        gate_green,
    };
    let assessment = if let Some(key) = key {
        let Some(valid) = merge::read_evidence(&candidate.issue, pr.number, assessment)? else {
            return Ok(merge_step());
        };
        // Nor can a new review replace an earlier round that is gone.
        let history = super::coordinator::check_history(db, key);
        if merge::read_evidence(&candidate.issue, pr.number, history)?.is_none() {
            return Ok(merge_step());
        }
        valid
    } else {
        assessment?
    };
    if key.is_some() || assessment.is_some() {
        if assessment.is_some_and(|a| {
            a.key.head.eq_ignore_ascii_case(&pr.head_sha)
                && a.key.base_branch == pr.base_branch
                && key.is_none_or(|k| *k == a.key)
                && a.is_final()
        }) {
            return Ok(merge_step());
        }
        return Ok(AdvanceStep::Review {
            pr_number: pr.number,
            head_sha: pr.head_sha.clone(),
            base_branch: pr.base_branch.clone(),
            gate_green,
        });
    }

    // The base is compared as well as the head, for the reason rung 6
    // compares both before merging: a PR retargeted after its review was
    // reviewed against a diff that no longer exists. Head-only, a retargeted
    // PR reports as already reviewed forever — its head never moves, so no
    // pass ever re-reviews it — and `decide_merge` holds it at
    // `BaseBranchMismatch` with no way out. `None` is a review that predates
    // the field: unknown, so the comparison is skipped rather than read as a
    // mismatch, exactly as `merge::evaluate` skips it.
    // "The review" is the **latest** review for this PR — the same record
    // `merge::evaluate` reads through `latest_review_for_pr`. Selecting any
    // matching review here instead disagreed with that site after a second
    // retarget: a stale earlier review satisfied this check while the merge
    // read the newer one and held at `BaseBranchMismatch`, with no pass
    // able to move either answer (#348).
    //
    // The latest review must also have **judged**: a reviewer process that
    // failed is recorded (spend and failure stay visible) but produced no
    // verdict, so it cannot satisfy "has this head been reviewed?" — that
    // reading made a crashed review permanently unreviewable (#350).
    let latest = merge::latest_review_for_pr(db, &candidate.issue, pr.number)?;
    let reviewed_this_head = latest.as_ref().is_some_and(|r| {
        r.judged()
            && r.head_sha
                .as_deref()
                .is_some_and(|sha| sha.eq_ignore_ascii_case(&pr.head_sha))
            && {
                let reviewed_base = r.base_branch.as_deref().unwrap_or_default();
                reviewed_base.is_empty() || reviewed_base == pr.base_branch
            }
    });

    if reviewed_this_head {
        return Ok(AdvanceStep::Merge {
            pr_number: pr.number,
            head_sha: pr.head_sha.clone(),
            gate_green,
        });
    }

    // An unjudged review is retried, but not for ever: once the consecutive
    // unjudged reviews at this head reach the attempt cap, fall through to
    // the merge step, whose re-derived decision holds for a human
    // (`ReviewerDidNotRun`) instead of billing another doomed review. This
    // reuses the attempt-cap shape rather than inventing a review-specific
    // counter (#350).
    //
    // The streak counts only failures since the latest merge hold for
    // this PR at this head. That hold is the cap's own consequence — it
    // blocks the issue for a human, whose documented recovery is to
    // re-label it `agent:ready` — so a pass that runs after one is, by
    // construction, acting on a human's re-queue, and it must get a fresh
    // streak rather than re-holding on the spent one for ever. A cap of 0
    // is clamped to 1: `next_step` is public and takes the cap bare, and 0
    // must not silently uncap it for a caller that skipped validation.
    {
        let canonical = candidate.issue.canonical();
        let merges = merge::merges_for_issue(db, &candidate.issue)?;
        let held_since = merges
            .iter()
            .filter(|m| {
                m.issue.eq_ignore_ascii_case(&canonical)
                    && m.pr_number == pr.number
                    && !m.dry_run
                    && matches!(m.outcome, merge::MergeOutcome::Held(_))
                    && m.head_sha
                        .as_deref()
                        .is_some_and(|sha| sha.eq_ignore_ascii_case(&pr.head_sha))
            })
            .map(|m| m.write_seq)
            .max();
        let consecutive_failures = review::reviews_for_issue(db, &candidate.issue)?
            .iter()
            .rev()
            .filter(|r| r.issue.eq_ignore_ascii_case(&canonical) && r.pr_number == pr.number)
            .take_while(|r| {
                !r.judged()
                    && r.head_sha
                        .as_deref()
                        .is_some_and(|sha| sha.eq_ignore_ascii_case(&pr.head_sha))
                    && held_since.is_none_or(|held| r.write_seq > held)
            })
            .count();
        if consecutive_failures >= attempt_cap.max(1) as usize {
            return Ok(AdvanceStep::Merge {
                pr_number: pr.number,
                head_sha: pr.head_sha.clone(),
                gate_green,
            });
        }
    }

    let path = worktree::worktree_path(worktree_root, &candidate.issue);
    if !path.exists() {
        return Ok(AdvanceStep::Stalled(Stall::WorktreeMissing {
            path: path.to_string_lossy().to_string(),
        }));
    }

    Ok(AdvanceStep::Review {
        pr_number: pr.number,
        head_sha: pr.head_sha.clone(),
        base_branch: pr.base_branch.clone(),
        gate_green,
    })
}

/// Run one advance pass across every configured repo.
///
/// Per-issue failures are collected into [`AdvanceReport::problems`] and the
/// pass continues. A `gh` outage on one repo, or one issue whose review will
/// not launch, must not strand another issue's merged PR — the whole point of
/// a pass that runs unattended is that it makes whatever progress it can.
pub fn advance_pass(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    reviewer: &mut dyn ReviewRunner,
    config: &AdvanceConfig,
) -> Result<AdvanceReport, MemoryError> {
    let mut report = advance_with(db, gh_runner, reviewer, config, UnconfiguredMerge::Hold)
        .map_err(super::coordinator::without_record_contents)?;
    if report.merge_enabled {
        for target in &config.targets {
            if let Err(error) = clear_closed_ready(
                db,
                gh_runner,
                target,
                config.max_issues_per_repo,
                &mut report,
            ) {
                report.problems.push(AdvanceProblem::new(
                    format!("list closed ready issues for {}", target.repo),
                    error,
                ));
            }
        }
    }
    Ok(report)
}

// Keep closed issues entirely outside planning, review, and dispatch. A
// human merge can close an issue between passes, bypassing merge's normal
// label transition. Only repair the stale label, never touch local work.
fn clear_closed_ready(
    db: &Database,
    gh: &mut dyn GhRunner,
    target: &RepoTarget,
    limit: u32,
    report: &mut AdvanceReport,
) -> Result<(), MemoryError> {
    if !gate_config::is_gate_config_approved(db, &target.repo)? {
        return Ok(());
    }
    for listing in
        gh::list_closed_labeled_issues(gh, &target.repo, AgentLabel::Ready.as_str(), limit)?
    {
        let issue = IssueRef::new(&target.repo, listing.number);
        match clear_if_landed(db, gh, target, &issue) {
            Ok(true) => report.cleared_ready.push(issue.canonical()),
            Ok(false) => {}
            Err(error) => report.problems.push(AdvanceProblem::new(
                format!("clear agent:ready on {}", issue.canonical()),
                error,
            )),
        }
    }
    Ok(())
}

fn clear_if_landed(
    db: &Database,
    gh: &mut dyn GhRunner,
    target: &RepoTarget,
    issue: &IssueRef,
) -> Result<bool, MemoryError> {
    let issue_lock::IssueLockAttempt::Acquired(_lock) =
        issue_lock::try_lock_issue(&target.path, issue)?
    else {
        return Ok(false);
    };
    let Some(status) = lineage::get_issue_status(db, issue)?
        // Different owner/repo pairs can share a slug and thus a status key.
        .filter(|s| s.issue == *issue && s.best_verdict == Some(AttemptOutcome::Success))
    else {
        return Ok(false);
    };
    // A success can name no commit. Then no landing is known to be its own.
    let green = status.best_commit_sha;
    // The label waits for the dispatch, but a fix for a landed PR must end now
    // or a run could still pay for it.
    let dispatched = dispatch_state::get_dispatch_state(db, issue)?.is_some();
    let fix_left = match remediate::active_remediation(db, issue) {
        Ok(fix) => fix.is_some_and(|fix| !fix.ended),
        // It is deleted below.
        Err(MemoryError::Json(_) | MemoryError::Validation(_)) => true,
        Err(error) => return Err(error),
    };
    if (dispatched || green.is_none()) && !fix_left {
        return Ok(false);
    }
    let Some(pr) = gh::closed_ready_pr(gh, issue)? else {
        return Ok(false);
    };
    let branch = worktree::branch_name(issue);
    let Some(landed) = gh::landed_head(gh, &issue.repo, pr, &branch)? else {
        return Ok(false);
    };
    // Someone can land another commit. The label then stays, but no fix does.
    let is_green = green.is_some_and(|green| landed.eq_ignore_ascii_case(&green));
    if (!is_green && !fix_left)
        || !matches!(
            gh::open_pr_for_branch(gh, &issue.repo, &branch)?,
            PrLookup::None
        )
        || gh::closed_ready_pr(gh, issue)? != Some(pr)
    {
        return Ok(false);
    }
    // Before the label, so a failure here is tried again on the next pass.
    remediate::withdraw_for_ended_pr(db, issue, pr)?;
    if dispatched || !is_green {
        return Ok(false);
    }
    labels::apply_plan(
        gh,
        issue,
        labels::plan_exclusive(&[AgentLabel::Ready.as_str().into()], None),
    )?;
    Ok(true)
}

#[derive(Clone, Copy)]
enum UnconfiguredMerge {
    Hold,
    #[cfg(test)]
    GuardChain,
}

fn advance_with(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    reviewer: &mut dyn ReviewRunner,
    config: &AdvanceConfig,
    unconfigured: UnconfiguredMerge,
) -> Result<AdvanceReport, MemoryError> {
    config.validate()?;
    let mut problems = Vec::new();

    let backlogs = fetch_backlogs(gh_runner, config, &mut problems);
    let (candidates, mut skipped) = plan_advance(db, &backlogs, config)?;

    let mut advanced = Vec::new();
    // A human merge can close both the PR and its issue. Neither appears
    // in the ready listing. Reconcile only known Deep holds, never dispatch.
    for target in &config.targets {
        let holds = match merge::deep_holds(db, &target.repo) {
            Ok(holds) => holds,
            Err(e) => {
                problems.push(AdvanceProblem::new(
                    format!("list Deep holds for {}", target.repo),
                    e,
                ));
                continue;
            }
        };
        for (issue, pr_number) in holds {
            match reconcile_held(
                db,
                gh_runner,
                config,
                target,
                &issue,
                pr_number,
                &mut problems,
            ) {
                Ok(Some(step)) => advanced.push(step),
                Ok(None) => {}
                Err(e) => problems.push(AdvanceProblem::new(
                    format!("reconcile {}", issue.canonical()),
                    e,
                )),
            }
        }
    }

    // Counted separately from `advanced.len()`, because a stall is not a step
    // taken. A stall is a fact about the world that only a human can change —
    // an issue left `agent:ready` after its PR was merged and closed, two open
    // PRs on one branch — so it is reported again on every pass, forever.
    // Charging those repeats against the burst limit let three of them fill it
    // permanently, and every other green PR behind them was then never
    // reviewed, never merged, and never mentioned as anything but "deferred".
    let mut carried = 0usize;
    for candidate in candidates {
        if advanced.iter().any(|a| a.issue == candidate.issue) {
            continue;
        }
        if carried >= config.max_advances_per_pass {
            skipped.push(Skipped {
                issue: candidate.issue.clone(),
                reason: SkipReason::PassLimitReached {
                    limit: config.max_advances_per_pass,
                },
            });
            continue;
        }
        match advance_issue_with(
            db,
            gh_runner,
            reviewer,
            &candidate,
            config,
            unconfigured,
            &mut problems,
        ) {
            Ok(step) => {
                if took_a_step(&step) {
                    carried += 1;
                }
                advanced.push(step);
            }
            Err(e) => problems.push(AdvanceProblem::new(
                format!("advance {}", candidate.issue.canonical()),
                e,
            )),
        }
    }

    Ok(AdvanceReport {
        dry_run: config.dry_run,
        merge_enabled: config.merge && !config.dry_run,
        remediate_enabled: config.remediate && !config.dry_run,
        advanced,
        cleared_ready: Vec::new(),
        skipped,
        problems,
    })
}

/// Reconcile just one tracked PR. Isolate setup and GitHub errors so they
/// cannot strand another issue or repo in this pass.
fn reconcile_held(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    config: &AdvanceConfig,
    target: &super::lead::RepoTarget,
    issue: &IssueRef,
    pr_number: u64,
    problems: &mut Vec<AdvanceProblem>,
) -> Result<Option<Advanced>, MemoryError> {
    let lock = if config.dry_run {
        None
    } else {
        match super::issue_lock::try_lock_issue(&target.path, issue)? {
            super::issue_lock::IssueLockAttempt::Acquired(lock) => Some(lock),
            super::issue_lock::IssueLockAttempt::Held { .. } => return Ok(None),
        }
    };
    if !advance_would_track(db, issue)? {
        return Ok(None);
    }
    // Unknown, the landing is recorded but the worktree stays.
    let green = remediate::own_status(db, issue)?.and_then(|s| s.best_commit_sha);
    if dispatch_state::get_dispatch_state(db, issue)?
        .is_some_and(|s| s.phase() == Some(dispatch_state::DispatchPhase::PausedCompletionUnproven))
    {
        return Err(MemoryError::Validation(
            "dispatch completion is unproven, waiting for operator clearance".into(),
        ));
    }
    let request = MergeRequest {
        issue,
        pr_number,
        gate_green: true,
        strategy: config.strategy,
        delete_branch: false,
        dry_run: config.dry_run || !config.merge,
        round_limit: None,
    };
    let Some((execution, head_sha, gate_green)) =
        merge::reconcile_deep(db, gh_runner, &request, green.as_deref())?
    else {
        return Ok(None);
    };
    // This only answers for a landed PR, so nothing is left to fix.
    let candidate = Candidate {
        issue: issue.clone(),
        issue_title: String::new(),
        repo_path: target.path.clone(),
        risk_label: None,
        green_commit_sha: green,
    };
    // Another PR on the branch by now keeps the labels and the worktree.
    let label_cleared = execution.label_error.is_none() && !execution.branch_in_use;
    let mut advanced = Advanced {
        issue: issue.clone(),
        dispatch_class: "unclassified".into(),
        step: AdvanceStep::Merge {
            pr_number,
            head_sha,
            gate_green,
        },
        review: None,
        follow_up_retries: vec![],
        remediation: None,
        merge: Some(execution),
        cleanup: None,
    };
    if !request.dry_run {
        end_fix(db, &mut advanced, pr_number, None, problems);
    }
    drop(lock);
    advanced.cleanup =
        (!request.dry_run && gate_green && label_cleared).then(|| clean_up(db, &candidate, config));
    Ok(Some(advanced))
}

/// Whether this pass actually carried the issue forward, as against
/// re-reporting a condition it could not act on.
///
/// Only what the burst limit is spent on — rung 10's lesson 52, *a burst limit
/// must be spent by work, not by reports*, which cost that rung a MEDIUM
/// finding when stalls were charged against it.
///
/// A stall is the permanent form. ⟨rung 11⟩ An **already-armed remediation is
/// the transient form**, and it needs the same treatment: its head has not
/// moved, so no review was bought, and the merge was rehearsed — the pass did
/// nothing to it but say so. An IC can take several dispatches to push a fix,
/// and with the default limit of three, three remediating issues would fill
/// every pass for that whole window and starve every green PR behind them of
/// the review and merge they were ready for.
///
/// A *newly* armed remediation is not free and is charged: reaching it meant
/// either paying for the review that produced the verdict, or reading a stored
/// one and writing the record that re-opens the issue.
///
/// ⟨defect 7⟩ [`AdvanceStep::OpenedPr`] is charged too, and falls out of the
/// rule above rather than needing a clause: it is not a stall, and it carries
/// no already-armed remediation. It should be charged — a pull request is a
/// GitHub write, and a pass that opened one for every issue that went green
/// overnight is exactly the burst this limit exists to stop.
///
/// ⟨defect 7⟩ [`AdvanceStep::WouldOpenPr`] is charged too, and needs no clause
/// here: a rehearsed pull request is a step, not a stall, which is exactly why
/// it is not modelled as one. See that variant's doc.
///
/// ⟨#346⟩ A **pull request still waiting on its approval** is the third
/// form. That hold ([`merge::MergeHold::awaits_approval`]) leaves the issue
/// `agent:ready` so that the pass which sees the approval arrive can merge
/// it, which means the issue is re-read on every pass until a human gets to
/// it. A re-read that bought no review and found the same hold as last time
/// posted nothing and recorded nothing (`record_appended` is false), so it is
/// not charged — rehearsed or real, since each footing dedupes its own
/// records. The first hold, and any hold that has *changed* — a human now
/// requesting changes, say — is new, is commented on, and is charged.
fn took_a_step(advanced: &Advanced) -> bool {
    if matches!(advanced.step, AdvanceStep::Stalled(_)) {
        return false;
    }
    // ⟨#408⟩ A follow-up this pass posted for an earlier review is a GitHub
    // write, so a pass that made one is charged even where the two re-reads
    // below are not. A post that failed wrote nothing, and is not.
    if advanced
        .follow_up_retries
        .iter()
        .any(|retry| retry.comment == review::FollowUpComment::Posted)
    {
        return true;
    }
    // A pass that could only report saved votes again, because it could not
    // finish their round, or could not afford a review, bought nothing. Charging it would let a few such
    // issues starve every other PR.
    if advanced.review.as_ref().is_some_and(|r| {
        // Focused checks can take twenty minutes, so running one is charged.
        (r.retry.is_some() || r.refusal.is_some()) && !r.dispatched() && !r.checked
    }) && advanced.merge.is_none()
    {
        return false;
    }
    if advanced.review.is_none()
        && advanced.merge.as_ref().is_some_and(|m| {
            !m.record_appended
                && m.outcome.hold().is_some_and(|h| {
                    // A rehearsal here waits for a fix that is not finished.
                    h.awaits_approval()
                        || (m.rehearsed
                            && matches!(
                                advanced.remediation,
                                None | Some(ArmOutcome::AlreadyArmed { .. })
                            ))
                        || matches!(
                            h,
                            merge::MergeHold::DeepHumanRequired
                                | merge::MergeHold::ReviewersDisagree
                                | merge::MergeHold::VerificationInconclusive
                                | merge::MergeHold::MissingEvidence
                        )
                })
        })
    {
        return false;
    }
    !(advanced.review.is_none()
        && matches!(advanced.remediation, Some(ArmOutcome::AlreadyArmed { .. })))
}

/// List each target repo's `agent:ready` issues.
///
/// An unreadable repo is a reported problem, never an empty backlog: rung 7's
/// lesson 21 at repo granularity. An empty listing here would claim a repo
/// has no landed work, and the pass would act on that claim by cleaning up
/// nothing and telling nobody.
fn fetch_backlogs(
    gh_runner: &mut dyn GhRunner,
    config: &AdvanceConfig,
    problems: &mut Vec<AdvanceProblem>,
) -> Vec<queue::RepoBacklog> {
    let mut backlogs = Vec::new();
    for target in &config.targets {
        match gh::list_labeled_issues(
            gh_runner,
            &target.repo,
            AgentLabel::Ready.as_str(),
            config.max_issues_per_repo,
        ) {
            Ok(issues) => backlogs.push(queue::RepoBacklog {
                repo: target.repo.clone(),
                issues,
            }),
            Err(e) => problems.push(AdvanceProblem::new(
                format!("list {} ready issues", target.repo),
                e,
            )),
        }
    }
    backlogs
}

fn latest_round(
    db: &Database,
    issue: &IssueRef,
    pr: u64,
) -> Result<Option<(u64, super::snapshot::SnapshotKey)>, MemoryError> {
    let latest = super::assessment::latest(db, &issue.repo, issue.number, pr);
    // An unreadable one is the merge guard's to report.
    Ok(merge::read_evidence(issue, pr, latest)?
        .flatten()
        .map(|a| (a.round, a.key)))
}

/// Carry one issue forward by exactly one step.
///
/// Ordering: look up the PR, review, merge, clean up. Each stage's output is
/// the next one's input, and the irreversible one is third of four so the
/// bookkeeping that follows it can fail without erasing it.
fn advance_issue_with(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    reviewer: &mut dyn ReviewRunner,
    candidate: &Candidate,
    config: &AdvanceConfig,
    unconfigured: UnconfiguredMerge,
    problems: &mut Vec<AdvanceProblem>,
) -> Result<Advanced, MemoryError> {
    let branch = worktree::branch_name(&candidate.issue);
    let lookup = gh::open_pr_for_branch(gh_runner, &candidate.issue.repo, &branch)?;
    let mut reviewed_before = None;
    let snapshot = match (reviewer.settings(), &lookup) {
        (Some(settings), PrLookup::Found(pr)) => {
            reviewed_before = latest_round(db, &candidate.issue, pr.number)?;
            let snapshot = super::coordinator::resolve(
                gh_runner,
                &candidate.repo_path,
                &candidate.issue,
                pr.number,
                settings,
            )
            .inspect_err(|_| {
                // This pass ends here. Do not leave the Lead a fix to pay for
                // whose PR this one replaced.
                if !config.dry_run {
                    withdraw_replaced_fix(db, gh_runner, candidate, pr.number, problems);
                }
            })?;
            if !snapshot.key().head.eq_ignore_ascii_case(&pr.head_sha)
                || snapshot.key().base_branch != pr.base_branch
            {
                return Err(MemoryError::Validation(
                    "PR changed while resolving review snapshot".into(),
                ));
            }
            Some(snapshot)
        }
        _ => None,
    };
    let mut step = next_step_for_snapshot(
        db,
        candidate,
        &lookup,
        &config.worktree_root,
        config.attempt_cap,
        snapshot.as_ref().map(|s| s.key()),
    )?;
    let class = dispatch_class(candidate.risk_label.as_deref());

    // Step zero, and for eleven rungs it did not exist. Runs before the
    // review for the reason every stage here runs before the next one: its
    // output is the next stage's input, and there is nothing to review until
    // a pull request exists.
    if matches!(step, AdvanceStep::NeedsPr { .. }) {
        // The same `branch` the lookup above asked about, deliberately: the
        // guard and the write must name one branch, not two derivations of
        // one.
        step = open_pull_request(db, gh_runner, candidate, &branch, config)?;
    }
    let mut remediation = None;
    if let AdvanceStep::Stalled(Stall::NoOpenPr {
        reason: NoPrReason::PriorPr { numbers },
        ..
    }) = &step
    {
        // Each of these PRs closed or merged, perhaps between two passes.
        // Nobody should be paid to fix one.
        if !config.dry_run {
            match withdraw_fix_for_closed_prs(db, gh_runner, candidate, numbers) {
                Ok(withdrawn) => remediation = withdrawn,
                Err(error) => problems.push(AdvanceProblem::new(
                    format!(
                        "withdraw the fix for {}. It is still armed",
                        candidate.issue.canonical()
                    ),
                    error,
                )),
            }
        }
    }

    let (pr_number, head_sha, mut gate_green) = match &step {
        // `NeedsPr` is listed for exhaustiveness and is unreachable:
        // `open_pull_request` never returns it. Grouped with the genuine
        // terminals rather than given an `unreachable!`, because the cost of
        // being wrong about that is a panic in an unattended pass, and the
        // cost of being right about it is one honest line in the report.
        AdvanceStep::Stalled(_)
        | AdvanceStep::OpenedPr { .. }
        | AdvanceStep::WouldOpenPr { .. }
        | AdvanceStep::NeedsPr { .. } => {
            return Ok(Advanced {
                issue: candidate.issue.clone(),
                dispatch_class: class,
                step,
                review: None,
                follow_up_retries: Vec::new(),
                remediation,
                merge: None,
                cleanup: None,
            })
        }
        AdvanceStep::Review {
            pr_number,
            head_sha,
            gate_green,
            ..
        }
        | AdvanceStep::Merge {
            pr_number,
            head_sha,
            gate_green,
        } => (*pr_number, head_sha.clone(), *gate_green),
    };

    // Review and merge read and judge the live issue worktree, so they
    // run under the issue's lock, held from here to the end of the step:
    // a Lead dispatching into that worktree concurrently would make the
    // reviewed tree differ from the pinned head the review is recorded
    // against. Held means another controller owns the issue; this pass
    // leaves it for the next one.
    let issue_lock = if config.dry_run {
        None
    } else {
        match super::issue_lock::try_lock_issue(&candidate.repo_path, &candidate.issue) {
            Ok(super::issue_lock::IssueLockAttempt::Acquired(lock)) => Some(lock),
            Ok(super::issue_lock::IssueLockAttempt::Held { .. }) => {
                return Ok(Advanced {
                    issue: candidate.issue.clone(),
                    dispatch_class: class,
                    step,
                    review: None,
                    follow_up_retries: Vec::new(),
                    remediation: None,
                    merge: None,
                    cleanup: None,
                });
            }
            Err(e) => return Err(e),
        }
    };

    // A person or another pass can have taken the issue out of the queue since
    // this pass listed it. Reviewing or merging its PR now would undo that.
    if issue_lock.is_some() && snapshot.is_some() {
        if let Err(error) = still_ready_or_merged(db, gh_runner, &candidate.issue, pr_number) {
            // An armed fix of a PR that this one replaced would be paid for
            // meanwhile, and `regate` refuses while it is there.
            withdraw_fix_for_replaced_pr(db, gh_runner, candidate, &lookup, pr_number)?;
            return Err(error);
        }
    }
    // The Lead can have recorded a green commit while this pass was busy with
    // another issue. Judging the PR by the old one would block it.
    let refreshed;
    let candidate = if issue_lock.is_some() {
        let status = remediate::own_status(db, &candidate.issue)?;
        let recorded = status.is_some();
        let green = status.and_then(|status| status.best_commit_sha);
        // It can also have pushed that commit, after this pass read the PR.
        let is_head = |sha: &String| sha.eq_ignore_ascii_case(&head_sha);
        let changed = recorded && green != candidate.green_commit_sha;
        if changed && !green.as_ref().is_some_and(is_head) {
            return Err(MemoryError::NotReady(format!(
                "the Lead finished another commit while this pass waited. The next pass reads PR #{pr_number} again"
            )));
        }
        refreshed = Candidate {
            green_commit_sha: green,
            ..candidate.clone()
        };
        &refreshed
    } else {
        candidate
    };
    // Recording the last attempt at a fix ends the fix in force. So wait for
    // it, or it would end one that this pass arms from a new review. That is
    // also so if its fix ended, was cleared or cannot be read, or was for a PR
    // that this one replaced.
    if issue_lock.is_some() && remediate::attempt_unrecorded(db, &candidate.issue)? {
        // Or neither the Lead nor `autopilot run` could record the attempt.
        remediate::drop_unreadable(db, &candidate.issue)?;
        withdraw_fix_for_replaced_pr(db, gh_runner, candidate, &lookup, pr_number)?;
        return Err(MemoryError::NotReady(format!(
            "the last attempt at {} is not recorded yet. The Lead records it when it next runs \
             the issue. If the Lead does not run it, `ironmem autopilot run` does. If that \
             cannot recover it, use `ironmem autopilot clear-dispatch`",
            candidate.issue.canonical()
        )));
    }
    if let (Some(snapshot), PrLookup::Found(pr)) = (&snapshot, &lookup) {
        // Another controller reviewed a newer version while this one waited.
        // Reviewing the older one now would retire that paid review.
        let reviewed = latest_round(db, &candidate.issue, pr.number)?;
        if reviewed != reviewed_before && reviewed.is_some_and(|(_, key)| key != *snapshot.key()) {
            return Err(MemoryError::NotReady(format!(
                "PR #{} changed and was reviewed while this pass waited. The next pass reads it again",
                pr.number
            )));
        }
        step = next_step_for_snapshot(
            db,
            candidate,
            &lookup,
            &config.worktree_root,
            config.attempt_cap,
            Some(snapshot.key()),
        )?;
        if let AdvanceStep::Review {
            gate_green: now, ..
        }
        | AdvanceStep::Merge {
            gate_green: now, ..
        } = &step
        {
            gate_green = *now;
        }
        // Tell the human first. Another review would only start the count of
        // a PR that keeps changing again.
        if config.merge
            && !config.dry_run
            && matches!(step, AdvanceStep::Review { .. })
            && super::coordinator::handoff_due(db, &candidate.issue, pr.number)?
        {
            step = AdvanceStep::Merge {
                pr_number,
                head_sha: head_sha.clone(),
                gate_green,
            };
        }
    }
    // Re-read under the lock: a prior Claude dispatch may have released its
    // controller lock while a tool still holds the checkout/output pipe.
    if dispatch_state::get_dispatch_state(db, &candidate.issue)?.is_some_and(|state| {
        state.phase() == Some(dispatch_state::DispatchPhase::PausedCompletionUnproven)
    }) {
        return Err(MemoryError::Validation(format!(
            "completion is unproven for {}; review and merge wait for operator clearance",
            candidate.issue.canonical()
        )));
    }

    let mut advanced = Advanced {
        issue: candidate.issue.clone(),
        dispatch_class: class,
        step,
        review: None,
        follow_up_retries: Vec::new(),
        remediation: None,
        merge: None,
        cleanup: None,
    };
    let result = carry_forward(
        db,
        gh_runner,
        reviewer,
        candidate,
        config,
        unconfigured,
        problems,
        PullRequestStep {
            branch: &branch,
            lookup: &lookup,
            snapshot: snapshot.as_ref(),
            pr_number,
            head_sha: &head_sha,
            gate_green,
            issue_lock,
        },
        &mut advanced,
    );
    match result {
        Ok(()) => Ok(advanced),
        // An error stops the issue, but never hides what the pass already
        // did: a review it ran or reused, a follow-up it posted, a fix it
        // armed. Those stay in the report and the burst count.
        Err(error) if advanced.did_something() => {
            problems.push(AdvanceProblem::new(
                format!("advance {}", candidate.issue.canonical()),
                error,
            ));
            Ok(advanced)
        }
        Err(error) => Err(error),
    }
}

/// Withdraw a fix armed for another PR if `pr_number` is now the open PR of the
/// branch. The other one is closed, and the Lead would go on to pay for it.
fn withdraw_fix_for_replaced_pr(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    candidate: &Candidate,
    lookup: &PrLookup,
    pr_number: u64,
) -> Result<(), MemoryError> {
    let fix = merge::read_evidence(
        &candidate.issue,
        pr_number,
        remediate::active_remediation(db, &candidate.issue),
    )?
    .flatten()
    .filter(|fix| fix.pr_number != pr_number);
    // Or the Lead would go on to pay for a fix of the closed PR.
    if let (Some(fix), PrLookup::Found(_)) = (fix, lookup) {
        if still_the_open_pr(gh_runner, candidate, pr_number)? {
            remediate::withdraw_remediation(db, &candidate.issue, fix.pr_number, None)?;
        }
    }
    Ok(())
}

/// [`merge::still_ready`], but go on if the PR has merged. That closes its
/// issue, and only the merge guard records the landing and cleans up.
fn still_ready_or_merged(
    db: &Database,
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
    pr_number: u64,
) -> Result<(), MemoryError> {
    let Err(error) = merge::still_ready(db, gh, issue) else {
        return Ok(());
    };
    if gh::pr_snapshot(gh, &issue.repo, pr_number)?
        .state
        .eq_ignore_ascii_case("merged")
    {
        return Ok(());
    }
    Err(error)
}

/// Whether `pr` is still the only open one on this issue's branch. The listing
/// was read before the issue lock was taken. Another controller can since have
/// reviewed the PR that replaced it, and armed a fix for that one.
fn still_the_open_pr(
    gh: &mut dyn GhRunner,
    candidate: &Candidate,
    pr: u64,
) -> Result<bool, MemoryError> {
    let branch = worktree::branch_name(&candidate.issue);
    let lookup = gh::open_pr_for_branch(gh, &candidate.issue.repo, &branch)?;
    Ok(matches!(lookup, PrLookup::Found(open) if open.number == pr))
}

/// Clear a fix for a PR other than `open_pr`, the only open one on this
/// branch. The next pass tries again if this fails or the issue is locked.
fn withdraw_replaced_fix(
    db: &Database,
    gh: &mut dyn GhRunner,
    candidate: &Candidate,
    open_pr: u64,
    problems: &mut Vec<AdvanceProblem>,
) {
    let issue = &candidate.issue;
    let mut withdraw = || -> Result<(), MemoryError> {
        let replaced = |db| -> Result<Option<u64>, MemoryError> {
            Ok(remediate::active_remediation(db, issue)?
                .map(|fix| fix.pr_number)
                .filter(|pr| *pr != open_pr))
        };
        if replaced(db)?.is_none() {
            return Ok(());
        }
        let super::issue_lock::IssueLockAttempt::Acquired(_lock) =
            super::issue_lock::try_lock_issue(&candidate.repo_path, issue)?
        else {
            return Ok(());
        };
        if let Some(pr) = replaced(db)? {
            if !still_the_open_pr(gh, candidate, open_pr)? {
                return Ok(());
            }
            remediate::withdraw_remediation(db, issue, pr, None)?;
        }
        Ok(())
    };
    if let Err(error) = withdraw() {
        problems.push(AdvanceProblem::new(
            format!(
                "withdraw the fix of a replaced PR for {}",
                issue.canonical()
            ),
            super::coordinator::without_record_contents(error),
        ));
    }
}

/// Clear a fix whose PR is no longer open. The Lead may be working on it. If
/// so, the next pass tries again.
fn withdraw_fix_for_closed_prs(
    db: &Database,
    gh: &mut dyn GhRunner,
    candidate: &Candidate,
    closed: &[u64],
) -> Result<Option<ArmOutcome>, MemoryError> {
    let armed_for_one = |db| -> Result<Option<u64>, MemoryError> {
        Ok(remediate::active_remediation(db, &candidate.issue)?
            .map(|fix| fix.pr_number)
            .filter(|pr| closed.contains(pr)))
    };
    // Only the fix itself. An unreadable status is no reason to delete it.
    let unreadable = |db| {
        matches!(
            remediate::get_remediation(db, &candidate.issue),
            Err(MemoryError::Json(_) | MemoryError::Validation(_))
        )
    };
    if !unreadable(db) && armed_for_one(db)?.is_none() {
        return Ok(None);
    }
    let super::issue_lock::IssueLockAttempt::Acquired(_lock) =
        super::issue_lock::try_lock_issue(&candidate.repo_path, &candidate.issue)?
    else {
        tracing::info!(issue = %candidate.issue.canonical(), "a fix for a closed PR stays armed until the issue is unlocked");
        return Ok(None);
    };
    if unreadable(db) {
        // This branch has no open PR, so there is nothing it could be for.
        tracing::warn!(issue = %candidate.issue.canonical(), "deleting the unreadable fix of a closed PR");
        remediate::clear_remediation(db, &candidate.issue)?;
        return Ok(None);
    }
    let Some(pr) = armed_for_one(db)? else {
        return Ok(None);
    };
    // The listing covers every state, and a PR can be reopened between reads.
    let live = gh::pr_snapshot(gh, &candidate.issue.repo, pr)?;
    if live.state.eq_ignore_ascii_case("open") {
        return Ok(None);
    }
    remediate::withdraw_remediation(db, &candidate.issue, pr, None)
}

/// The open PR [`carry_forward`] acts on, as read just before the issue lock
/// was taken. The merge guard reads it again.
struct PullRequestStep<'a> {
    branch: &'a str,
    lookup: &'a PrLookup,
    snapshot: Option<&'a super::snapshot::Snapshot>,
    pr_number: u64,
    head_sha: &'a str,
    gate_green: bool,
    issue_lock: Option<super::issue_lock::IssueLock>,
}

/// Review, arm a fix or merge, then clean up. Each result is written to
/// `advanced` as soon as it exists, so the caller can still report it when a
/// later stage fails.
#[allow(clippy::too_many_arguments)]
fn carry_forward(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    reviewer: &mut dyn ReviewRunner,
    candidate: &Candidate,
    config: &AdvanceConfig,
    unconfigured: UnconfiguredMerge,
    problems: &mut Vec<AdvanceProblem>,
    pr: PullRequestStep<'_>,
    advanced: &mut Advanced,
) -> Result<(), MemoryError> {
    let PullRequestStep {
        branch,
        lookup,
        snapshot,
        pr_number,
        head_sha,
        gate_green,
        mut issue_lock,
    } = pr;
    // This branch now has another open PR, so the one that fix was for is
    // closed. `Found` means there is exactly one.
    if !config.dry_run && matches!(lookup, PrLookup::Found(_)) {
        match remediate::get_remediation(db, &candidate.issue) {
            Ok(Some(fix)) if fix.pr_number != pr_number => {
                if !still_the_open_pr(gh_runner, candidate, pr_number)? {
                    return Err(MemoryError::Validation(format!(
                        "PR #{pr_number} is no longer the open PR on this branch"
                    )));
                }
                end_fix(db, advanced, fix.pr_number, None, problems);
            }
            Ok(_) => {}
            // It cannot be dispatched, and left there it would stop this
            // issue's merge and the Lead's planning. A review that still asks
            // for the fix arms a new one.
            Err(error @ (MemoryError::Json(_) | MemoryError::Validation(_))) => {
                remediate::clear_remediation(db, &candidate.issue)?;
                problems.push(AdvanceProblem::new(
                    format!(
                        "read the fix for {}. The record is deleted",
                        candidate.issue.canonical()
                    ),
                    super::coordinator::without_record_contents(error),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    // #408: post the follow-ups this PR is still owed at its current head —
    // a post that failed, one a process that died after recording its review
    // never made, and one recorded by the standalone `review` command, which
    // posts nothing. Before this pass's own review, so that review's
    // follow-up is posted once, inline, below and not here as well. Under the
    // issue lock, so two controllers cannot both find one owed and post it
    // twice. `--dry-run` posts nothing.
    if !config.dry_run {
        retry_owed_follow_ups(
            db,
            gh_runner,
            candidate,
            branch,
            pr_number,
            head_sha,
            &mut advanced.follow_up_retries,
        )?;
    }

    if let AdvanceStep::Review { base_branch, .. } = &advanced.step {
        if config.dry_run {
            // A rehearsal does not spend money. Reviewing is the one paid
            // step here, and `--dry-run` means "change nothing" — a ledger
            // entry and a review drawer are changes.
            return Ok(());
        }
        let gate_commands = super::run::approved_gate_commands(db, &candidate.issue.repo)?;
        let repo_dir = worktree::worktree_path(&config.worktree_root, &candidate.issue);
        let request = ReviewRequest {
            issue: &candidate.issue,
            pr_number,
            base_branch,
            head_branch: branch,
            // Pinned to the SHA the listing reported rather than
            // re-resolved from the checkout. The checkout can be behind
            // the remote, and a review recorded against a stale SHA is
            // one rung 6 will refuse to merge — silently, and while
            // looking healthy.
            head_sha: Some(head_sha.to_owned()),
            dispatch_class: &advanced.dispatch_class,
            gate_commands: &gate_commands,
            gate_green,
            repo_dir: &repo_dir,
            daily_budget_usd: config.daily_budget_usd,
            max_unpriced_reviews_per_day: config.max_unpriced_reviews_per_day,
        };
        let mut done = match (reviewer.settings(), &snapshot) {
            (Some(settings), Some(snapshot)) => {
                let review = super::coordinator::run(db, gh_runner, snapshot, settings, &request)?;
                match &review.retry {
                    // The merge guard below records how the PR ended.
                    Some(retry) if retry.reason == review::RetryReason::PrNotOpen => {}
                    Some(retry) => problems.push(AdvanceProblem::new(
                        format!("advance {}", candidate.issue.canonical()),
                        MemoryError::NotReady(retry.detail.clone()),
                    )),
                    None => {}
                }
                review
            }
            _ => review::review_pr(db, reviewer, &request)?,
        };
        // `review_pr` returns the reason and the follow-up scrubbed and
        // bounded, so what reaches stdout, the log and the PR from here is
        // never the reviewer's raw text.
        //
        // #403: a judged review's non-blocking follow-up reaches a person as
        // a PR comment, posted here straight after the review that produced
        // it. A failed post is reported and does not stop the pass, because
        // the follow-up never affects the verdict; nothing records it as
        // posted, so the retry above (#408) posts it on the next pass that
        // finds the PR at this head. It is not one per head: `next_step`
        // reviews the same head again when the PR is retargeted to another
        // base, and that review posts its own.
        let projected_votes = done.record_drawer_id.is_some()
            && done
                .assessment
                .as_ref()
                .is_some_and(|a| !a.reviews.is_empty());
        // A review can take long enough for a person to take the issue back.
        // Then post nothing, arm no fix and write no hold. A PR that merged is
        // still recorded.
        let queued = if !config.dry_run
            && snapshot.is_some()
            && (done.dispatched() || done.checked)
            && done
                .retry
                .as_ref()
                .is_none_or(|retry| retry.reason == review::RetryReason::PrNotOpen)
        {
            still_ready_or_merged(db, gh_runner, &candidate.issue, pr_number)
        } else {
            Ok(())
        };
        let mut receipt = Ok(());
        if queued.is_err() {
            // The next pass that finds this PR posts the follow-up.
        } else if (done.dispatched() && done.outcome.judged()) || projected_votes {
            (done.follow_up_comment, receipt) = post_follow_up(
                db,
                gh_runner,
                &candidate.issue.repo,
                pr_number,
                head_sha,
                done.record_drawer_id.as_deref(),
                done.outcome.follow_up.as_deref(),
                done.follow_up_truncated,
            );
        }
        // Keep the review even if recording its follow-up failed.
        advanced.review = Some(done);
        queued?;
        receipt?;
    }

    // Only a settled assessment can reach the merge guards. A hold
    // needs a real disposition even when it has no legacy projection.
    let mut current_evidence = None;
    let mut remediation_assessment = None;
    let mut obsolete_fix = false;
    // An incomplete assessment cannot fall through to an older verdict.
    // For broken references, let the final merge guard record the hold.
    if let (Some(snapshot), Some(settings)) = (&snapshot, reviewer.settings()) {
        let current = merge::read_evidence(
            &candidate.issue,
            pr_number,
            super::assessment::latest(db, &candidate.issue.repo, candidate.issue.number, pr_number),
        )?;
        current_evidence = Some(match current {
            None => super::evidence::Decision::Hold,
            Some(Some(a)) if a.key == *snapshot.key() && a.is_settled() => {
                let read = merge::read_evidence(
                    &candidate.issue,
                    pr_number,
                    super::evidence::decide_stored(db, &a.key, settings.selected()),
                )?;
                let decision = read.unwrap_or(super::evidence::Decision::Hold);
                // An earlier review of this commit asked for a fix and nobody
                // in this one does. A hold with an objection, or without any
                // votes, does not answer the first review. Neither do votes
                // from only some of the reviewers, or any votes once a check
                // has reproduced the defect.
                obsolete_fix = !config.dry_run
                    && read.is_some()
                    && decision != super::evidence::Decision::Remediate
                    && a.hosted.is_none()
                    && a.is_judged()
                    && !super::coordinator::unconfirmed(&a)
                    && super::assessment::review_results(db, &a.key, a.round)?
                        .iter()
                        .all(|r| r.result.judgment.verdict == ReviewVerdict::Pass)
                    && !super::evidence::reproduced_at_head(db, &a.key, a.round)?;
                if decision == super::evidence::Decision::Remediate {
                    remediation_assessment = Some((a, settings.selected()));
                }
                decision
            }
            // Sent straight to the merge guard because an earlier round is
            // gone. It holds for a human.
            _ if advanced.review.is_none()
                && matches!(advanced.step, AdvanceStep::Merge { .. }) =>
            {
                super::evidence::Decision::Hold
            }
            // The PR closed or merged. The merge guard records that, whatever
            // state the review was left in.
            _ if advanced.review.as_ref().is_some_and(|r| {
                r.retry
                    .as_ref()
                    .is_some_and(|retry| retry.reason == review::RetryReason::PrNotOpen)
            }) =>
            {
                super::evidence::Decision::Hold
            }
            _ => return Ok(()),
        });
    }
    // The review says it has to run again, so nothing may act on it now, even
    // if its round was settled before the step that failed.
    if advanced.review.as_ref().is_some_and(|r| {
        r.retry
            .as_ref()
            .is_some_and(|retry| retry.reason != review::RetryReason::PrNotOpen)
    }) {
        return Ok(());
    }
    if obsolete_fix {
        // One armed for an earlier head too, if this review passed what a push
        // made of it. The Lead can still be working on it while the head is
        // not green.
        let earlier = gate_green || !remediate::attempted(db, &candidate.issue)?;
        let head = (!earlier).then_some(head_sha);
        end_fix(db, advanced, pr_number, head, problems);
    }
    // A review the day's ceilings *refused* is not a verdict, and the merge
    // must not be reached over it. `review_pr` records nothing when it
    // refuses, so `execute_merge` would find no review at this head, hold
    // `NotReviewed`, and — under `--merge` — comment and move the issue to
    // `agent:blocked`. That label strips `agent:ready`, so the issue leaves
    // this pass's listing, and a merge hold carries no question marker, so
    // `blocked::poll_answer` never resumes it either: a budget that rolled
    // over would need a human to unpick every green issue by hand. The
    // refusal's own contract is "retry when the day rolls over", so the issue
    // is left exactly where it was.
    if advanced
        .review
        .as_ref()
        .is_some_and(|r| r.refusal.is_some())
    {
        return Ok(());
    }

    // A review that just ran and did not judge must not fall straight
    // into the merge either (Greptile P1 on #371): `execute_merge` would
    // hold on it and block the issue, so no later pass could retry the
    // review the attempt cap exists to bound. Below the cap the pass
    // stops here and leaves the issue ready; at the cap, `next_step`
    // re-derives the Merge step and the hold proceeds as designed.
    if snapshot.is_none()
        && advanced
            .review
            .as_ref()
            .is_some_and(|r| !(r.outcome.process_success && r.outcome.verdict.is_some()))
    {
        let step_now = next_step(
            db,
            candidate,
            lookup,
            &config.worktree_root,
            config.attempt_cap,
        )?;
        if matches!(step_now, AdvanceStep::Review { .. }) {
            return Ok(());
        }
    }

    // ── Rung 11: the red path ────────────────────────────────────────────
    //
    // Read back from the *stored* review rather than from the `PrReview` in
    // hand, for the reason rung 6 re-derives its merge decision instead of
    // replaying a stored one: the stored review is what `execute_merge` is
    // about to read, and two sources of truth for "what did the reviewer
    // say?" is how they drift apart. It is also the only source available on
    // the `Merge` step, where this pass reviewed nothing at all.
    //
    // The head-SHA comparison is the same one rung 6 makes before merging and
    // rung 10 makes before re-reviewing: a verdict authorizes — or objects to
    // — the commit it read, and a `needs_changes` about some earlier commit is
    // not a reason to re-open the one in front of us.
    if config.remediate
        && !config.dry_run
        && current_evidence.is_none_or(|d| d == super::evidence::Decision::Remediate)
    {
        let objection = merge::latest_review_for_pr(db, &candidate.issue, pr_number)?.filter(|r| {
            r.verdict == Some(ReviewVerdict::NeedsChanges)
                && r.head_sha
                    .as_deref()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha))
        });
        // A reviewer can take minutes. Before persisting a re-dispatch,
        // re-read both the PR state and the entire snapshot under this lock.
        // A mismatch still reaches the terminal and stale merge guards.
        let current = match (&objection, &snapshot, reviewer.settings()) {
            (Some(_), Some(expected), Some(settings)) => {
                let pr = gh::pr_snapshot(gh_runner, &candidate.issue.repo, pr_number)?;
                pr.state.eq_ignore_ascii_case("open")
                    && pr.head_ref_oid == expected.key().head
                    && pr.base_ref_name == expected.key().base_branch
                    && pr.head_ref_name == branch
                    && match super::coordinator::resolve(
                        gh_runner,
                        &candidate.repo_path,
                        &candidate.issue,
                        pr_number,
                        settings,
                    ) {
                        // The PR can close between the two reads.
                        Ok(live) => live.is_open() && live.key() == expected.key(),
                        // A merge can leave nothing to resolve. Otherwise stop
                        // here: going on without the fix would hold the PR for
                        // a human over a failed read.
                        Err(error) => {
                            let now = gh::pr_snapshot(gh_runner, &candidate.issue.repo, pr_number)?;
                            if now.state.eq_ignore_ascii_case("open") {
                                return Err(error);
                            }
                            false
                        }
                    }
            }
            #[cfg(test)]
            (_, None, None) if matches!(unconfigured, UnconfiguredMerge::GuardChain) => true,
            _ => false,
        };
        if let Some(objection) = objection.filter(|_| current) {
            let findings = match (remediation_assessment.as_ref(), objection.reason) {
                (Some((a, selected)), Some(reason)) => Some(
                    super::evidence_report::remediation_reason(db, a, *selected, &reason)?,
                ),
                (_, reason) => reason,
            };
            let armed = remediate::arm_remediation(
                db,
                &ArmRequest {
                    issue: &candidate.issue,
                    pr_number,
                    head_sha,
                    findings: findings.as_deref(),
                    attempt_cap: config.attempt_cap,
                    max_review_rounds: config.max_review_rounds,
                },
            )?;
            // In the report before the next write, which can fail.
            advanced.remediation = Some(armed.clone());
            advanced.remediation = Some(remediate::refresh_findings(
                db,
                &candidate.issue,
                armed,
                findings.as_deref(),
            )?);
        }
    }

    // Rehearsed unless merging was asked for or the review-round limit
    // requires a real hold. Every guard and every read still runs;
    // `--dry-run` always suppresses GitHub writes.
    //
    // A remediation in force forces the rehearsal too, and that is the whole
    // mechanism rather than a nicety. Under `--merge`, rung 6's `NeedsChanges`
    // hold comments on the issue and sets `agent:blocked` — which strips
    // `agent:ready`, drops the issue out of the Lead's listing, and carries no
    // question marker for `blocked::poll_answer` to resume it by. The
    // re-dispatch this module just armed would then never be dispatched, and
    // only a human re-labelling could recover it. Holding for a human is the
    // right answer only once the automation has given up, which is exactly
    // what `ArmOutcome::CapReached` reports — and it is not `in_force`, so it
    // falls through to the real merge and the human is told.
    //
    // Confirmed against [`remediate::active_remediation`] rather than taken
    // from `ArmOutcome` alone, because the two answer different questions and
    // can disagree. `ArmOutcome::AlreadyArmed` says only *"a record exists for
    // this (pr, commit)"*; `active_remediation` is the definition the Lead's
    // `plan_queue` and `run_issue` actually dispatch from, and it also asks
    // whether a newer success has superseded the record. An IC that commits
    // locally and fails to push moves `best_commit_sha` past `armed_at_commit`
    // while the PR head stays exactly where the reviewer left it: the Lead
    // then defers `AlreadySucceeded` and never re-dispatches, while this
    // module would answer `AlreadyArmed` and rehearse the merge on every pass
    // for ever — an issue neither merged, nor re-opened, nor handed to a
    // human, and `took_a_step` charges nothing for saying so. Reading the same
    // function the Lead reads keeps the rehearsal tied to a re-dispatch that
    // will actually happen, and lets the exhausted case reach rung 6's real
    // hold.
    let remediation_in_force = advanced
        .remediation
        .as_ref()
        .is_some_and(ArmOutcome::in_force)
        && remediate::active_remediation(db, &candidate.issue)?.is_some_and(|fix| !fix.ended);
    // A later review can hold without asking for the fix again, while the
    // defect its check reproduced still stands. Blocking the issue then would
    // stop the Lead from ever running that fix.
    let fix_still_due = match snapshot {
        Some(snapshot) if config.remediate && advanced.remediation.is_none() => {
            let issue = &candidate.issue;
            let latest = super::assessment::latest(db, &issue.repo, issue.number, pr_number);
            match merge::read_evidence(issue, pr_number, latest)?.flatten() {
                // Someone has to look at a PR that keeps changing, or the next
                // pass pays for another review and starts counting again.
                Some(a) if !super::coordinator::kept_changing(&a) => {
                    let due = remediate::dispatchable(
                        db,
                        issue,
                        pr_number,
                        Some(head_sha),
                        config.attempt_cap,
                    )?;
                    // The Lead can also be partway through a fix for an
                    // earlier commit, with a head that is not green yet.
                    let unfinished = !due
                        && !gate_green
                        && remediate::attempted(db, issue)?
                        && remediate::dispatchable(db, issue, pr_number, None, config.attempt_cap)?
                        && remediate::get_remediation(db, issue)?
                            .is_some_and(|fix| !fix.is_for(pr_number, Some(head_sha)));
                    unfinished
                        || due
                            && merge::read_evidence(
                                issue,
                                pr_number,
                                super::evidence::reproduction_at_head(db, snapshot.key(), a.round),
                            )?
                            .flatten()
                            .unwrap_or(false)
                }
                _ => false,
            }
        }
        _ => false,
    };
    let remediation_in_force = remediation_in_force || fix_still_due;
    // #404: at the review-round limit nothing was armed, so nothing will
    // re-dispatch, and the hold is the only thing that tells a human. It
    // therefore runs for real even without `--merge` — a hold is not a
    // merge, and `execute_merge` cannot reach one for a request that carries
    // a round limit. `--dry-run` still writes nothing: arming is skipped on
    // a dry run, so `round_limit` is `None` there.
    //
    // Without `--merge` the request sets `rehearse_other_outcomes`, so
    // `execute_merge` rehearses every outcome but that hold: a PR found
    // merged or closed in the meantime is not the hold, and gets no comment,
    // no label and no clean-up.
    let round_limit = match &advanced.remediation {
        Some(ArmOutcome::RoundLimitReached { rounds, limit }) => Some(merge::RoundLimit {
            rounds: *rounds,
            limit: *limit,
            rehearse_other_outcomes: !config.merge,
        }),
        _ => None,
    };
    // Two answers, because the round-limit hold is real without `--merge`
    // and nothing else is. `merges_rehearsed` is whether this pass may act on
    // a landed PR — it gates the clean-up below, which removes the issue's
    // worktree and so must stay behind `--merge`. `request_dry_run` is what
    // `execute_merge` is told, and differs only by letting a round-limited
    // request reach the real hold.
    let mut merges_rehearsed = config.dry_run || !config.merge || remediation_in_force;
    let request_dry_run =
        config.dry_run || remediation_in_force || (!config.merge && round_limit.is_none());
    let request = MergeRequest {
        issue: &candidate.issue,
        pr_number,
        gate_green,
        strategy: config.strategy,
        delete_branch: config.delete_branch,
        dry_run: request_dry_run,
        round_limit,
    };
    let mut execution = match reviewer.settings() {
        Some(settings) => match merge::execute_live(
            db,
            gh_runner,
            &request,
            &candidate.repo_path,
            settings,
            snapshot.as_ref().map(|s| s.key()),
        ) {
            Ok(execution) => execution,
            Err(error) => {
                // The guard could not confirm the snapshot this fix was
                // armed for, so do not leave it for the Lead to pay for.
                // The review is stored: if it still applies, the next pass
                // arms the same fix again. The caller reports `error`.
                withdraw_new_fix(db, advanced, problems);
                return Err(error);
            }
        },
        None => match unconfigured {
            UnconfiguredMerge::Hold => merge::execute_merge(db, gh_runner, &request)?,
            #[cfg(test)]
            UnconfiguredMerge::GuardChain => merge::exercise_guard_chain(db, gh_runner, &request)?,
        },
    };

    // The PR can also close, merge or change between arming and the guard.
    let not_open = execution.outcome.landed()
        || matches!(
            execution.outcome.hold(),
            Some(merge::MergeHold::PrNotOpen { .. })
        );
    if not_open
        || matches!(
            execution.outcome.hold(),
            Some(
                merge::MergeHold::ReviewIsStale { .. }
                    | merge::MergeHold::BaseBranchMismatch { .. }
                    | merge::MergeHold::MissingEvidence
            )
        )
    {
        // Keep the guard's answer in the report even if a later write fails.
        advanced.merge = Some(execution.clone());
        if not_open && !config.dry_run {
            // Nobody should fix a PR that is no longer open, whichever pass
            // armed the fix.
            end_fix(db, advanced, pr_number, None, problems);
        } else {
            withdraw_new_fix(db, advanced, problems);
        }
        // Only the fix made this a rehearsal, so finish the landing now.
        if let (true, true, Some(settings)) = (
            remediation_in_force && execution.outcome.landed(),
            config.merge && !config.dry_run,
            reviewer.settings(),
        ) {
            merges_rehearsed = false;
            execution = merge::execute_live(
                db,
                gh_runner,
                &MergeRequest {
                    dry_run: false,
                    ..request
                },
                &candidate.repo_path,
                settings,
                snapshot.as_ref().map(|s| s.key()),
            )?;
        }
    }

    // Released before cleanup, which takes the same lock itself.
    drop(issue_lock.take());

    // Only for a PR that has actually landed, and never during a rehearsal.
    // If a person landed another commit, the worktree may hold work that
    // never reached it, so it stays. That is also so for a commit whose gate
    // was never green here: the worktree is then at another one.
    let landed_this_head = match &execution.outcome {
        merge::MergeOutcome::Merged { head_sha: sha, .. }
        | merge::MergeOutcome::AlreadyMerged { head_sha: sha } => {
            sha.eq_ignore_ascii_case(head_sha)
        }
        _ => false,
    };
    // Nor if the worktree is another open PR's by now.
    let landed_alone =
        landed_this_head && gate_green && !merges_rehearsed && !execution.branch_in_use;
    let cleanup = if landed_alone {
        Some(clean_up(db, candidate, config))
    } else {
        None
    };

    advanced.merge = Some(execution);
    advanced.cleanup = cleanup;
    Ok(())
}

/// Clear a fix this pass armed, or gave new findings that the guard could not
/// confirm. One an earlier pass armed and this one left as it was stays: the
/// Lead may already be working on it.
fn withdraw_new_fix(db: &Database, advanced: &mut Advanced, problems: &mut Vec<AdvanceProblem>) {
    if let Some(
        ArmOutcome::Armed {
            pr_number,
            head_sha,
            ..
        }
        | ArmOutcome::Refreshed {
            pr_number,
            head_sha,
            ..
        },
    ) = advanced.remediation.clone()
    {
        end_fix(db, advanced, pr_number, Some(&head_sha), problems);
    }
}

/// End a fix and say so in the report. A failure is reported and does not
/// stop the pass: a landing must still be recorded and cleaned up.
fn end_fix(
    db: &Database,
    advanced: &mut Advanced,
    pr_number: u64,
    head_sha: Option<&str>,
    problems: &mut Vec<AdvanceProblem>,
) {
    match remediate::withdraw_remediation(db, &advanced.issue, pr_number, head_sha) {
        Ok(Some(withdrawn)) => advanced.remediation = Some(withdrawn),
        Ok(None) => {}
        Err(error) => problems.push(AdvanceProblem::new(
            format!(
                "withdraw the fix for {}. It is still armed",
                advanced.issue.canonical()
            ),
            error,
        )),
    }
}

/// Post the follow-ups PR `pr_number` is still owed at `head_sha` (#408).
/// Called under the issue lock.
///
/// `head_sha` is what the listing reported *before* the lock was taken, and
/// another controller can push a new head and release the lock in between.
/// So when anything is owed, the PR is read again here, under the lock, and
/// nothing is posted unless it is still the same PR at the same head: a
/// follow-up about a head the PR no longer is would put findings about the
/// wrong diff in front of a person, and record them as delivered.
///
/// A head that moved owes nothing here — [`review::unposted_follow_ups`]
/// owes only reviews of the current head, and the next pass reads that one.
/// A re-read that fails is reported as each owed post's failure: nothing
/// records them as posted, so the next pass owes them still.
///
/// Only the controllers are serialised by the lock. A push by anything else
/// between this re-read and the post is not closed off here.
fn retry_owed_follow_ups(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    candidate: &Candidate,
    branch: &str,
    pr_number: u64,
    head_sha: &str,
    retries: &mut Vec<review::FollowUpRetry>,
) -> Result<(), MemoryError> {
    let owed = review::unposted_follow_ups(db, &candidate.issue, pr_number, head_sha)?;
    if owed.is_empty() {
        return Ok(());
    }
    match gh::open_pr_for_branch(gh_runner, &candidate.issue.repo, branch) {
        Ok(PrLookup::Found(pr))
            if pr.number == pr_number && pr.head_sha.eq_ignore_ascii_case(head_sha) => {}
        Ok(_) => {
            tracing::info!(
                issue = %candidate.issue.canonical(),
                pr = pr_number,
                "the PR is no longer at the head its owed follow-ups are about; posting none"
            );
            return Ok(());
        }
        Err(e) => {
            let error =
                super::scrub::scrub_and_bound(&e.to_string(), lineage::MAX_LINEAGE_FIELD_CHARS)
                    .text;
            tracing::warn!(
                error = %error,
                "autopilot could not re-read the PR before posting owed follow-ups"
            );
            retries.extend(owed.into_iter().map(|owed| review::FollowUpRetry {
                review_drawer_id: owed.review_drawer_id,
                comment: review::FollowUpComment::Failed {
                    error: error.clone(),
                },
            }));
            return Ok(());
        }
    }
    for owed in owed {
        let (comment, receipt) = post_follow_up(
            db,
            gh_runner,
            &candidate.issue.repo,
            pr_number,
            head_sha,
            Some(&owed.review_drawer_id),
            Some(&owed.text),
            owed.truncated,
        );
        if let Some(comment) = comment {
            retries.push(review::FollowUpRetry {
                review_drawer_id: owed.review_drawer_id,
                comment,
            });
        }
        receipt?;
    }
    Ok(())
}

/// Post one judged review's follow-up as a PR comment, and record that it
/// was posted (#403, #408). `None` when there is nothing to post.
///
/// Post first, record second. A process that dies between the two leaves
/// the follow-up unrecorded, and the next pass posts it again: a duplicate
/// comment, in exactly that window, is the price of never losing one. The
/// other order would lose the follow-up whenever the post failed after the
/// record was written. A record that fails to write is an error, returned
/// beside the comment because the comment is already on the PR. The pass
/// reports the issue as a problem: the next pass will post that comment
/// again, and a warning alone would let it repeat unseen.
///
/// A failed post is the scrubbed [`review::FollowUpComment::Failed`] and a
/// warning, never an error: the follow-up does not affect the verdict, and
/// the pass carries on.
#[allow(clippy::too_many_arguments)]
fn post_follow_up(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    repo: &str,
    pr_number: u64,
    head_sha: &str,
    review_drawer_id: Option<&str>,
    follow_up: Option<&str>,
    already_cut: bool,
) -> (Option<review::FollowUpComment>, Result<(), MemoryError>) {
    let Some(body) =
        review::render_follow_up_comment(pr_number, Some(head_sha), follow_up, already_cut)
    else {
        return (None, Ok(()));
    };
    match gh::comment_on_pr(gh_runner, repo, pr_number, &body) {
        Ok(()) => {
            let receipt = review_drawer_id.map_or(Ok(()), |id| {
                review::record_follow_up_posted(db, id).map(|_| ())
            });
            (Some(review::FollowUpComment::Posted), receipt)
        }
        Err(e) => {
            // `gh`'s stderr can quote the body it refused.
            let error =
                super::scrub::scrub_and_bound(&e.to_string(), lineage::MAX_LINEAGE_FIELD_CHARS)
                    .text;
            tracing::warn!(error = %error, "autopilot could not post a review follow-up");
            (Some(review::FollowUpComment::Failed { error }), Ok(()))
        }
    }
}

/// Open the pull request the IC's dispatch did not.
///
/// # Why this is not behind a flag
///
/// `--merge`, `--remediate` and `--advisor` are each opt-in, and the rule
/// behind all three (rung 9's lesson 43) is that a new optional feature must
/// not change what an existing configuration does. Opening the pull request
/// is not one of those, on every test the three of them pass and this does
/// not:
///
/// - **It is reversible.** Merging is not, which is the whole reason
///   `--merge` exists. A pull request opened in error is closed in one click,
///   and [`NoPrReason::PriorPr`] guarantees Autopilot will not re-open it.
/// - **It spends nothing.** No model is called; `--advisor` gates a cost.
/// - **It re-opens no finished work.** `--remediate` gates exactly that.
/// - **It is not new behaviour.** The spec has said since rev 1 that *"every
///   IC terminal state is an open PR"* and draws *"push feature branch, open
///   PR"* in its data flow. The pull request was always meant to exist by
///   now; the only thing that changes is which component creates it. An
///   operator whose cron runs `advance` is already asking for their green
///   issues to be carried to a merge, and a pass that refused to open the
///   pull request that carry depends on would be honouring the letter of a
///   rule written about irreversible actions.
///
/// `--dry-run` is honoured, because that flag means *change nothing* rather
/// than *do less*.
///
/// # Ordering
///
/// Ask whether a pull request ever existed → resolve the base → rehearse or
/// write. The guard is first and is the only thing standing between a cron
/// entry and a pull request re-opened over a human's decision every few
/// minutes, so it runs before anything can fail for an unrelated reason and
/// tempt a later reader to move it.
fn open_pull_request(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    candidate: &Candidate,
    branch: &str,
    config: &AdvanceConfig,
) -> Result<AdvanceStep, MemoryError> {
    let repo = &candidate.issue.repo;
    let stalled = |reason: NoPrReason| {
        AdvanceStep::Stalled(Stall::NoOpenPr {
            branch: branch.to_string(),
            reason,
        })
    };

    let prior = gh::prs_ever_for_branch(gh_runner, repo, branch)?;
    if !prior.is_empty() {
        return Ok(stalled(NoPrReason::PriorPr {
            numbers: prior.iter().map(|pr| pr.number).collect(),
        }));
    }

    // The base the branch was cut from, recorded in lineage at dispatch
    // time (#338). Before that recording existed this read the repo's
    // default branch from GitHub and assumed the branch was cut from it:
    // cut from `develop` on a repo whose default is `main`, the pull
    // request targeted `main` and its diff carried every commit `develop`
    // has that `main` lacks — which a reviewer then read, and which
    // `--merge` could land.
    //
    // A recorded base is used as recorded. One that is not a branch (a SHA
    // or tag, both legal `--base` values to cut from) fails closed with
    // [`NoPrReason::BaseNotBranch`]: a pull request cannot target a
    // commit, and silently falling back to the default would open exactly
    // the wrong diff above. No recorded base — every issue dispatched
    // before the recording existed — falls back to the default branch,
    // which is the old behaviour and right in the common case.
    //
    // Read even on a dry run: reads change nothing, and the base is the one
    // fact that makes the rehearsal worth printing. It is also the read most
    // likely to fail on a repo nobody has tried this against, and finding
    // that out during the rehearsal is the point of having one.
    let base = match lineage::issue_base(db, &candidate.issue)? {
        Some(recorded) => {
            // Branch-ness was judged at dispatch time, in the checkout
            // whose refs are authoritative; re-probing this checkout's
            // possibly stale refs could stall a base GitHub still has.
            if !recorded.is_branch {
                return Ok(stalled(NoPrReason::BaseNotBranch {
                    base: recorded.base_branch,
                }));
            }
            recorded.base_branch
        }
        None => gh::default_branch(gh_runner, repo)?,
    };
    if config.dry_run {
        return Ok(AdvanceStep::WouldOpenPr { base_branch: base });
    }
    // A person can have taken the issue back since this pass listed it. A
    // replaced gate does not matter yet: `regate` needs the PR.
    merge::still_queued(db, gh_runner, &candidate.issue)?;

    match gh::create_pr(
        gh_runner,
        repo,
        branch,
        &base,
        &pr_title(candidate),
        &pr_body(candidate, &base),
    )? {
        gh::PrCreation::Created { number, url } => Ok(AdvanceStep::OpenedPr {
            pr_number: number,
            base_branch: base,
            url,
        }),
        gh::PrCreation::AlreadyExists => Ok(stalled(NoPrReason::RaceLost)),
        gh::PrCreation::BranchNotPushed { detail } => {
            Ok(stalled(NoPrReason::BranchNotPushed { detail }))
        }
    }
}

/// The pull request's title: the issue's own, verbatim.
///
/// Falls back to naming the issue when the title is blank, because
/// `gh pr create --title ""` is refused and a refusal here would be reported
/// as an unexplained create failure rather than as the empty title it is.
fn pr_title(candidate: &Candidate) -> String {
    let title = candidate.issue_title.trim();
    if title.is_empty() {
        return format!("Autopilot: {}", candidate.issue.canonical());
    }
    if title.chars().count() <= MAX_PR_TITLE_CHARS {
        return title.to_string();
    }
    title
        .chars()
        .take(MAX_PR_TITLE_CHARS - 1)
        .chain(std::iter::once('…'))
        .collect()
}

/// GitHub's limit on a pull request title.
///
/// **Defensive, not a live hazard.** A GitHub *issue* title is capped at the
/// same 256, so a title arriving through [`plan_advance`] cannot exceed it —
/// but [`Candidate`] is public and its fields are public, so the cap is not a
/// property this function may assume.
///
/// Cut rather than passed through because a refusal for this reason is not one
/// [`gh::create_pr`] can name: it would become an `Err`, reported as a problem
/// on every tick for ever, with no path back — `run_issue` will not
/// re-dispatch an issue that records a success. Cheap insurance against
/// re-entering the exact stall ⟨defect 7⟩ exists to remove. Cut on a character
/// boundary, never a byte one.
const MAX_PR_TITLE_CHARS: usize = 256;

/// The pull request's body.
///
/// Deliberately mechanical. It is written from values this module can point
/// at — the issue, the branch, the base, the commit the gate was recorded
/// green at — and claims nothing about the diff, because nothing here has
/// read the diff. The reviewer reads the diff; a body that summarised it
/// would be a second, unreviewed account of the change sitting directly above
/// the reviewed one.
///
/// `Closes #n` is deliberate: it is what makes a merged pull request close
/// the issue, and an issue left open behind landed work is one of the
/// situations [`NoPrReason::PriorPr`] otherwise reports on every pass forever.
fn pr_body(candidate: &Candidate, base: &str) -> String {
    let green = match candidate.green_commit_sha.as_deref().map(str::trim) {
        Some(sha) if !sha.is_empty() => format!(
            "The gate was recorded green at `{sha}` — the issue branch's tip when the IC reported the gate met."
        ),
        _ => "No green commit was recorded for this issue.".to_string(),
    };
    format!(
        "Closes #{number}.\n\nOpened by Autopilot, which dispatched the work on {issue} and recorded a successful attempt. No human wrote this description.\n\n{green}\n\nBase: `{base}`. Risk class: `{class}`.\n",
        number = candidate.issue.number,
        issue = candidate.issue.canonical(),
        class = dispatch_class(candidate.risk_label.as_deref()),
    )
}

/// Give back what a landed issue was holding.
///
/// Never returns `Err`. The merge is done by the time this runs, and a
/// cleanup that fails must not take the record of an irreversible action with
/// it — rung 6's rule for a label write that fails after a merge, applied to
/// the two things that outlive one.
///
/// Both halves are idempotent, because a pass can reach this twice: a merge
/// whose label write failed leaves `agent:ready` in place, so the next pass
/// lists the issue again, reads the PR as `AlreadyMerged`, and cleans up a
/// second time.
///
/// **It is not, however, a retry loop.** A merge whose label write *succeeded*
/// clears every `agent:*` label, so the issue drops out of the `agent:ready`
/// listing this pass is built from and nothing brings it back. Whatever this
/// call leaves behind — a refused dirty worktree, a drawer a storage error
/// kept — is left behind for good, which is why the error is reported on
/// stdout rather than only stored. One exception is named as such: cleanup
/// skipped because a controller holds the issue frees its dispatch state
/// later (the Lead's release step) but no step of its own removes its
/// worktree — it goes only if a later pass reaches cleanup again while
/// the issue is still listed (the label-write-failed path above), and
/// otherwise by hand. So that worktree's removal is reported as
/// [`WorktreeRemoval::Skipped`] with the command that removes it.
fn clean_up(db: &Database, candidate: &Candidate, config: &AdvanceConfig) -> Cleanup {
    // Not while a controller holds the issue: it may be dispatching into the
    // worktree this would remove. Left for it, and said so.
    let _lock = match super::issue_lock::try_lock_issue(&candidate.repo_path, &candidate.issue) {
        Ok(super::issue_lock::IssueLockAttempt::Acquired(lock)) => lock,
        Ok(super::issue_lock::IssueLockAttempt::Held { path }) => {
            let worktree = worktree::worktree_path(&config.worktree_root, &candidate.issue);
            return Cleanup {
                dispatch_state_cleared: false,
                worktree: WorktreeRemoval::Skipped {
                    path: worktree.to_string_lossy().into_owned(),
                },
                error: Some(format!(
                    "cleanup skipped: {}; the worktree {} is left in place (a later \
                     pass retries it while the issue is still listed, or remove it \
                     with `git worktree remove {}` once no controller holds the issue)",
                    super::issue_lock::held_reason(&candidate.issue, &path),
                    worktree.display(),
                    worktree.display()
                )),
            };
        }
        Err(e) => {
            return Cleanup {
                dispatch_state_cleared: false,
                // Nothing was inspected, let alone removed: Skipped, the
                // variant that says a worktree may remain. Absent would
                // claim the checkout is gone.
                worktree: WorktreeRemoval::Skipped {
                    path: worktree::worktree_path(&config.worktree_root, &candidate.issue)
                        .to_string_lossy()
                        .into_owned(),
                },
                error: Some(format!("cleanup skipped: the issue's lock: {e}")),
            };
        }
    };
    let mut error = None;

    // A run that stopped before recording its attempt left its state to recover
    // it from, as `clear-dispatch` and the Lead's release step also hold. If
    // that cannot be read, there may be one.
    let claim = dispatch_state::get_claim(db, &candidate.issue)
        .and_then(|claim| Ok((claim, remediate::dispatch_unfinished(db, &candidate.issue)?)));
    let path = worktree::worktree_path(&config.worktree_root, &candidate.issue)
        .to_string_lossy()
        .into_owned();
    let (claim, kept) = match claim {
        Ok((Some(claim), _)) if !remediate::same_issue(&claim.state.issue, &candidate.issue) => {
            let kept = format!(
                "cleanup skipped: {} shares this issue's worktree path and has a dispatch \
                 there, so {path} is left in place",
                remediate::owner_name(&claim.state.issue),
            );
            (None, Some(kept))
        }
        Ok((Some(claim), true)) => {
            let kept = format!(
                "cleanup skipped: a {} invocation is waiting to be recorded. Its dispatch state holds \
                 a slot until then. Once it has ended, record it with `ironmem autopilot run {} \
                 {} --implementer {} --model <model> --title <issue title>` and the same \
                 database and path options, then run `git worktree remove {path}`",
                claim.state.implementer.label(),
                candidate.issue.repo,
                candidate.issue.number,
                claim.state.implementer.cli_name(),
            );
            (None, Some(kept))
        }
        Ok((claim, _)) => (claim, None),
        Err(e) => {
            let e = super::coordinator::without_record_contents(e);
            let kept = format!(
                "cleanup skipped: could not tell whether an invocation still has to be \
                 recorded: {e}. The worktree {path} is left in place"
            );
            (None, Some(kept))
        }
    };
    if let Some(kept) = kept {
        return Cleanup {
            dispatch_state_cleared: false,
            worktree: WorktreeRemoval::Skipped { path },
            error: Some(kept),
        };
    }

    // Only the exact drawer read, owner token included: one a run wrote
    // since is that run's.
    let dispatch_state_cleared = match claim.map_or(Ok(false), |claim| {
        dispatch_state::clear_claim_if_unchanged(db, &claim)
    }) {
        Ok(cleared) => cleared,
        Err(e) => {
            error = Some(format!("could not clear the dispatch state: {e}"));
            false
        }
    };

    let worktree = match worktree::remove_worktree(
        &candidate.repo_path,
        &config.worktree_root,
        &candidate.issue,
    ) {
        Ok(removal) => removal,
        Err(e) => {
            let detail = format!("could not remove the worktree: {e}");
            error = Some(match error {
                Some(first) => format!("{first}; {detail}"),
                None => detail,
            });
            WorktreeRemoval::Absent
        }
    };

    Cleanup {
        dispatch_state_cleared,
        worktree,
        error,
    }
}

#[cfg(test)]
mod tests {
    // Existing scripted passes cover the original gate, label, remediation
    // and approval semantics independently of live snapshot resolution.
    fn advance_pass(
        db: &Database,
        gh: &mut dyn GhRunner,
        reviewer: &mut dyn ReviewRunner,
        config: &AdvanceConfig,
    ) -> Result<AdvanceReport, MemoryError> {
        advance_with(db, gh, reviewer, config, UnconfiguredMerge::GuardChain)
    }
    fn advance_issue(
        db: &Database,
        gh: &mut dyn GhRunner,
        reviewer: &mut dyn ReviewRunner,
        candidate: &Candidate,
        config: &AdvanceConfig,
    ) -> Result<Advanced, MemoryError> {
        advance_issue_with(
            db,
            gh,
            reviewer,
            candidate,
            config,
            UnconfiguredMerge::GuardChain,
            &mut vec![],
        )
    }
    use super::*;
    use crate::autopilot::gh::testing::ScriptedGh;
    use crate::autopilot::gh::GhOutput;
    use crate::autopilot::lineage::IssueStatus;
    use crate::autopilot::merge::MergeOutcome;
    use crate::autopilot::review::{ReviewOutcome, ReviewVerdict, RiskClass};
    use crate::autopilot::run::DEFAULT_ATTEMPT_CAP;
    use crate::autopilot::{gate_config, DispatchState};

    const REPO: &str = "ironrace/ironmem";
    const GREEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const MOVED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const EARLIER: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn issue() -> IssueRef {
        IssueRef::new(REPO, 283)
    }

    fn approved_db() -> Database {
        let db = Database::open_in_memory().unwrap();
        gate_config::propose_gate_config(
            &db,
            REPO,
            vec!["cargo test --workspace".to_string()],
            Vec::new(),
        )
        .unwrap();
        gate_config::approve_gate_config(&db, REPO).unwrap();
        db
    }

    #[test]
    fn broken_deep_lock_does_not_abort_other_candidates() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        let blocked = IssueRef::new("other/repo", 284);
        gate_config::propose_gate_config(&db, &blocked.repo, vec!["true".into()], vec![]).unwrap();
        gate_config::approve_gate_config(&db, &blocked.repo).unwrap();
        let (other, _) = checkout_with_worktree();
        cfg.targets.insert(
            0,
            super::super::lead::RepoTarget {
                repo: blocked.repo.clone(),
                path: other.path().into(),
                base: "HEAD".into(),
            },
        );
        record_success(&db, &blocked, Some(GREEN));
        record_success(&db, &issue(), Some(GREEN));
        merge::record_merge(
            &db,
            &merge::MergeRecord {
                issue: blocked.clone(),
                pr_number: 324,
                gate_green: true,
                dry_run: false,
                outcome: MergeOutcome::Held(merge::MergeHold::DeepHumanRequired),
                base_branch: Some("main".into()),
                head_sha: Some(GREEN.into()),
                evidence: None,
            },
        )
        .unwrap();
        let path = super::super::issue_lock::lock_path(other.path(), &blocked).unwrap();
        std::fs::create_dir_all(path).unwrap();
        let listing = pr_list_json(322, GREEN).replace("]", ",") + &pr_list_json(323, GREEN)[1..];
        let mut gh = ScriptedGh::new(vec![
            ok("[]"),
            ok(&issue_list_json(issue().number, &["agent:ready"])),
            ok(&listing),
        ]);
        let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        assert_eq!(report.problems.len(), 1);
        assert!(report.problems[0].what.contains(&blocked.canonical()));
        assert!(report.problems[0].detail.contains("lock"));
        assert_eq!(report.advanced.len(), 1);
        assert_eq!(report.advanced[0].issue, issue());
        assert!(matches!(
            report.advanced[0].step,
            AdvanceStep::Stalled(Stall::AmbiguousPr { .. })
        ));
    }

    #[test]
    fn repeated_deep_hold_does_not_use_an_advance_slot() {
        let issue = IssueRef::new(REPO, 7);
        let mut advanced = Advanced {
            issue: issue.clone(),
            dispatch_class: "documentation".into(),
            step: AdvanceStep::Merge {
                pr_number: 42,
                head_sha: "head".into(),
                gate_green: true,
            },
            review: None,
            follow_up_retries: vec![],
            remediation: None,
            cleanup: None,
            merge: Some(MergeExecution {
                issue,
                pr_number: 42,
                evidence: None,
                outcome: merge::MergeOutcome::Held(merge::MergeHold::DeepHumanRequired),
                snapshot: None,
                label_plan: None,
                label_error: None,
                branch_in_use: false,
                commented: false,
                record_appended: false,
                rehearsed: true,
                record_drawer_id: "saved".into(),
            }),
        };
        assert!(!took_a_step(&advanced));
        // Nor does waiting for a fix that is not finished, but arming one does.
        advanced.merge.as_mut().unwrap().outcome =
            merge::MergeOutcome::Held(merge::MergeHold::Review(review::HoldReason::NeedsChanges));
        assert!(!took_a_step(&advanced));
        advanced.remediation = Some(ArmOutcome::Armed {
            pr_number: 42,
            head_sha: "head".into(),
            has_findings: true,
        });
        assert!(took_a_step(&advanced));
    }

    #[test]
    fn only_a_retry_that_ran_something_uses_an_advance_slot() {
        let issue = IssueRef::new(REPO, 7);
        for (dispatched, checked) in [(false, false), (false, true), (true, false)] {
            let outcome = review::ReviewOutcome::did_not_run();
            let mut advanced = Advanced {
                issue: issue.clone(),
                dispatch_class: "documentation".into(),
                step: AdvanceStep::Review {
                    pr_number: 42,
                    head_sha: "head".into(),
                    base_branch: "main".into(),
                    gate_green: true,
                },
                review: Some(PrReview {
                    dispatched: Some(dispatched),
                    checked,
                    evidence: None,
                    assessment: None,
                    issue: issue.clone(),
                    pr_number: 42,
                    decision: review::decide_merge(true, "documentation", outcome.judgment()),
                    outcome,
                    record_drawer_id: None,
                    refusal: None,
                    retry: Some(review::Retry::new(
                        review::RetryReason::SnapshotUnread,
                        "read failed",
                    )),
                    follow_up_comment: None,
                    follow_up_truncated: false,
                    round: None,
                }),
                follow_up_retries: vec![],
                remediation: None,
                cleanup: None,
                merge: None,
            };
            assert_eq!(took_a_step(&advanced), dispatched || checked);
            // The same for one that the day's budget refused.
            let review = advanced.review.as_mut().unwrap();
            review.retry = None;
            review.refusal = Some(review::ReviewRefusal::ReservationExpired);
            assert_eq!(took_a_step(&advanced), dispatched || checked);
        }
    }

    /// Record the lineage success that makes an issue a candidate.
    fn record_success(db: &Database, issue: &IssueRef, commit_sha: Option<&str>) {
        lineage::upsert_issue_status(
            db,
            &IssueStatus {
                issue: issue.clone(),
                best_verdict: Some(AttemptOutcome::Success),
                best_commit_sha: commit_sha.map(str::to_string),
                cumulative_attempt_n: 1,
            },
        )
        .unwrap();
    }

    /// Record a passing review of `pr_number` at `head_sha`, which is what
    /// makes an issue's next step the merge rather than another review.
    fn reviewed_at(db: &Database, issue: &IssueRef, pr_number: u64, head_sha: &str) {
        review::record_review(
            db,
            &review::ReviewRecord {
                issue: issue.clone(),
                pr_number,
                dispatch_class: "documentation".into(),
                head_sha: Some(head_sha.into()),
                base_branch: Some("main".into()),
                outcome: ReviewOutcome {
                    verdict: Some(ReviewVerdict::Pass),
                    risk_class: Some(RiskClass::Documentation),
                    reason: None,
                    follow_up: None,
                    total_cost_usd: None,
                    token_usage: None,
                    timed_out: false,
                    process_success: true,
                },
                decision: review::MergeDecision::EligibleForMerge {
                    class: RiskClass::Documentation,
                },
                round: None,
            },
        )
        .unwrap();
    }

    /// A recorded `needs_changes` review of `pr_number` at `head_sha`.
    fn reviewed_at_needing_changes(
        db: &Database,
        issue: &IssueRef,
        pr_number: u64,
        head_sha: &str,
    ) {
        review::record_review(
            db,
            &review::ReviewRecord {
                issue: issue.clone(),
                pr_number,
                dispatch_class: "documentation".into(),
                head_sha: Some(head_sha.into()),
                base_branch: Some("main".into()),
                outcome: ReviewOutcome {
                    verdict: Some(ReviewVerdict::NeedsChanges),
                    risk_class: Some(RiskClass::Documentation),
                    reason: Some("the retry loop is unbounded".to_string()),
                    follow_up: None,
                    total_cost_usd: None,
                    token_usage: None,
                    timed_out: false,
                    process_success: true,
                },
                decision: review::MergeDecision::HoldForHuman(
                    crate::autopilot::review::HoldReason::NeedsChanges,
                ),
                round: None,
            },
        )
        .unwrap();
    }

    fn listing(number: u64, labels: &[&str]) -> gh::IssueListing {
        serde_json::from_str(&format!(
            r#"{{"number":{number},"title":"t","body":"b","labels":[{}],"updatedAt":"2026-09-03T00:00:00Z"}}"#,
            labels
                .iter()
                .map(|l| format!(r#"{{"name":"{l}"}}"#))
                .collect::<Vec<_>>()
                .join(",")
        ))
        .unwrap()
    }

    fn backlog(issues: Vec<gh::IssueListing>) -> Vec<queue::RepoBacklog> {
        vec![queue::RepoBacklog {
            repo: REPO.to_string(),
            issues,
        }]
    }

    fn config(worktree_root: &Path, repo_path: &Path) -> AdvanceConfig {
        AdvanceConfig {
            targets: vec![super::super::lead::RepoTarget {
                repo: REPO.to_string(),
                path: repo_path.to_path_buf(),
                base: "HEAD".to_string(),
            }],
            max_issues_per_repo: 50,
            max_advances_per_pass: DEFAULT_MAX_ADVANCES_PER_PASS,
            merge: false,
            remediate: false,
            attempt_cap: DEFAULT_ATTEMPT_CAP,
            max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            strategy: MergeStrategy::Squash,
            delete_branch: false,
            dry_run: false,
            daily_budget_usd: 25.0,
            max_unpriced_reviews_per_day: 20,
            worktree_root: worktree_root.to_path_buf(),
        }
    }

    fn found(number: u64, head_sha: &str) -> PrLookup {
        PrLookup::Found(gh::PrForBranch {
            number,
            head_branch: worktree::branch_name(&issue()),
            head_sha: head_sha.to_string(),
            base_branch: "main".to_string(),
            is_draft: false,
            url: String::new(),
        })
    }

    /// A reviewer that records its calls and returns a canned verdict.
    struct StubReviewer {
        calls: usize,
        outcome: ReviewOutcome,
    }

    impl StubReviewer {
        fn passing() -> Self {
            Self {
                calls: 0,
                outcome: ReviewOutcome {
                    verdict: Some(ReviewVerdict::Pass),
                    risk_class: Some(RiskClass::Documentation),
                    reason: Some("looks right".to_string()),
                    follow_up: None,
                    total_cost_usd: None,
                    token_usage: None,
                    timed_out: false,
                    process_success: true,
                },
            }
        }
    }

    impl ReviewRunner for StubReviewer {
        fn review(
            &mut self,
            _repo_dir: &Path,
            _prompt: &str,
        ) -> Result<ReviewOutcome, MemoryError> {
            self.calls += 1;
            Ok(self.outcome.clone())
        }
    }

    /// A reviewer that must never be called.
    struct ForbiddenReviewer;

    impl ReviewRunner for ForbiddenReviewer {
        fn review(
            &mut self,
            _repo_dir: &Path,
            _prompt: &str,
        ) -> Result<ReviewOutcome, MemoryError> {
            panic!("this pass must not pay for a review");
        }
    }

    /// `gh api .../protection` on a branch with no classic protection.
    fn unprotected() -> Result<GhOutput, MemoryError> {
        Ok(GhOutput {
            stdout: String::new(),
            stderr: "gh: Branch not protected (HTTP 404)".into(),
            success: false,
            code: Some(1),
        })
    }

    /// The rulesets endpoint reporting no rules in force.
    fn no_rules() -> Result<GhOutput, MemoryError> {
        ok("[[]]")
    }

    /// A `gh` that ran and exited non-zero — not an `Err`, which is a `gh`
    /// that failed to start. [`gh::create_pr`] reads the two differently.
    fn ran_and_failed(stderr: &str) -> Result<GhOutput, MemoryError> {
        Ok(GhOutput {
            stdout: String::new(),
            stderr: stderr.into(),
            success: false,
            code: Some(1),
        })
    }

    fn ok(stdout: &str) -> Result<GhOutput, MemoryError> {
        Ok(GhOutput {
            stdout: stdout.into(),
            stderr: String::new(),
            success: true,
            code: Some(0),
        })
    }

    fn issue_list_json(number: u64, labels: &[&str]) -> String {
        format!(
            r#"[{{"number":{number},"title":"t","body":"b","labels":[{}],"updatedAt":"2026-09-03T00:00:00Z"}}]"#,
            labels
                .iter()
                .map(|l| format!(r#"{{"name":"{l}"}}"#))
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    fn pr_list_json(number: u64, head_sha: &str) -> String {
        format!(
            r#"[{{"number":{number},"headRefName":"{}","headRefOid":"{head_sha}","baseRefName":"main","isCrossRepository":false,"isDraft":false,"url":"u"}}]"#,
            worktree::branch_name(&issue())
        )
    }

    /// `gh pr view` as rung 6 reads it, for a mergeable open PR.
    fn pr_view_json(head_sha: &str) -> String {
        format!(
            r#"{{"number":322,"state":"OPEN","isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","baseRefName":"main","headRefName":"{}","headRefOid":"{head_sha}","reviewDecision":"APPROVED"}}"#,
            worktree::branch_name(&issue())
        )
    }

    /// A real checkout with the issue's worktree provisioned.
    fn checkout_with_worktree() -> (tempfile::TempDir, tempfile::TempDir) {
        let repo = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            crate::autopilot::test_git::output(repo.path(), args);
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        // Pinned: the global config signs and runs hooks; worktrees share this.
        run(&["config", "commit.gpgsign", "false"]);
        run(&["config", "core.hooksPath", "/dev/null"]);
        std::fs::write(repo.path().join("README.md"), "seed\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "seed"]);

        let roots = tempfile::tempdir().unwrap();
        worktree::ensure_worktree(repo.path(), roots.path(), &issue(), "HEAD").unwrap();
        (repo, roots)
    }

    #[test]
    fn collision_is_reported_and_other_repo_advances() {
        let db = approved_db();
        gate_config::propose_gate_config(&db, "foo-bar/baz", vec!["test".into()], vec![]).unwrap();
        gate_config::approve_gate_config(&db, "foo-bar/baz").unwrap();
        record_success(&db, &issue(), Some(GREEN));
        let root = tempfile::tempdir().unwrap();
        let mut backlogs = backlog(vec![listing(283, &["agent:ready"])]);
        backlogs.insert(
            0,
            queue::RepoBacklog {
                repo: "foo/bar-baz".into(),
                issues: vec![listing(1, &["agent:ready"])],
            },
        );
        let (candidates, skipped) =
            plan_advance(&db, &backlogs, &config(root.path(), root.path())).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].issue, issue());
        assert_eq!(skipped.len(), 1);
        assert!(serde_json::to_string(&skipped[0].reason)
            .unwrap()
            .contains("foo-bar/baz"));
    }

    #[test]
    fn damaged_positional_owner_is_reported_and_other_repo_continues() {
        let db = approved_db();
        gate_config::propose_gate_config(&db, "foo-bar/baz", vec!["test".into()], vec![]).unwrap();
        gate_config::approve_gate_config(&db, "foo-bar/baz").unwrap();
        gate_config::testing::store_raw_gate_config(
            &db,
            "foo-bar/baz",
            r#"["foo-bar/baz","approved",["test"],[],null,"2026-01-01",null,"30"]"#,
        );
        record_success(&db, &issue(), Some(GREEN));
        let root = tempfile::tempdir().unwrap();
        let mut backlogs = backlog(vec![listing(283, &["agent:ready"])]);
        backlogs.insert(
            0,
            queue::RepoBacklog {
                repo: "foo/bar-baz".into(),
                issues: vec![listing(1, &["agent:ready"])],
            },
        );
        let (candidates, skipped) =
            plan_advance(&db, &backlogs, &config(root.path(), root.path())).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].issue, issue());
        assert_eq!(skipped.len(), 1);
        assert!(serde_json::to_string(&skipped[0].reason)
            .unwrap()
            .contains("foo-bar/baz"));
    }

    // ── plan_advance: who is a candidate ────────────────────────────────

    #[test]
    fn a_succeeded_eligible_issue_in_an_approved_repo_is_a_candidate() {
        // The exact complement of the queue's `AlreadySucceeded` deferral —
        // the dead end this rung exists to turn into work.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let root = tempfile::tempdir().unwrap();
        let (candidates, skipped) = plan_advance(
            &db,
            &backlog(vec![listing(283, &["agent:ready", "risk:documentation"])]),
            &config(root.path(), root.path()),
        )
        .unwrap();

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].issue, issue());
        assert_eq!(candidates[0].risk_label.as_deref(), Some("documentation"));
        assert_eq!(candidates[0].green_commit_sha.as_deref(), Some(GREEN));
        assert!(skipped.is_empty());
    }

    #[test]
    fn an_issue_with_no_success_is_not_advanced() {
        let db = approved_db();
        let root = tempfile::tempdir().unwrap();
        let (candidates, skipped) = plan_advance(
            &db,
            &backlog(vec![listing(283, &["agent:ready"])]),
            &config(root.path(), root.path()),
        )
        .unwrap();
        assert!(candidates.is_empty());
        assert_eq!(skipped[0].reason, SkipReason::NoSuccessYet);
    }

    #[test]
    fn an_unapproved_repo_advances_nothing() {
        // The review prompt is built from the *approved* gate commands, so
        // there is nothing coherent to review without them.
        let db = Database::open_in_memory().unwrap();
        record_success(&db, &issue(), Some(GREEN));
        let root = tempfile::tempdir().unwrap();
        let (candidates, skipped) = plan_advance(
            &db,
            &backlog(vec![listing(283, &["agent:ready"])]),
            &config(root.path(), root.path()),
        )
        .unwrap();
        assert!(candidates.is_empty());
        assert_eq!(skipped[0].reason, SkipReason::RepoNotApproved);
    }

    #[test]
    fn an_issue_a_human_took_back_is_left_alone() {
        // `agent:exhausted` and `agent:blocked` are a human's stop sign, and
        // a landed PR does not override one.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let root = tempfile::tempdir().unwrap();
        for label in ["agent:exhausted", "agent:blocked"] {
            let (candidates, skipped) = plan_advance(
                &db,
                &backlog(vec![listing(283, &["agent:ready", label])]),
                &config(root.path(), root.path()),
            )
            .unwrap();
            assert!(candidates.is_empty(), "{label} must stop the advance");
            assert!(matches!(skipped[0].reason, SkipReason::NotEligible { .. }));
        }
    }

    #[test]
    fn conflicting_risk_labels_are_joined_rather_than_picked_between() {
        // Rung 8's rule, reused rather than re-derived: the joined value is
        // not a RiskClass, so it lands at `ClassMismatch` and holds.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let root = tempfile::tempdir().unwrap();
        let (candidates, _) = plan_advance(
            &db,
            &backlog(vec![listing(
                283,
                &["agent:ready", "risk:logic", "risk:documentation"],
            )]),
            &config(root.path(), root.path()),
        )
        .unwrap();
        assert_eq!(
            candidates[0].risk_label.as_deref(),
            Some("documentation+logic")
        );
        assert_eq!(
            dispatch_class(candidates[0].risk_label.as_deref()),
            "documentation+logic"
        );
    }

    #[test]
    fn an_issue_with_no_risk_label_advances_as_unclassified() {
        // Which cannot auto-merge. Requiring a human to have written
        // `risk:*` before a PR merges without one is the authorization, not
        // a gap in the automation.
        assert_eq!(dispatch_class(None), super::super::lead::UNCLASSIFIED);
    }

    // ── next_step: which step an issue is at ────────────────────────────

    // ── the pull request nothing used to open ───────────────────────────

    /// `gh issue view --json labels,state`, read just before a PR is opened.
    const STILL_READY: &str = r#"{"state":"OPEN","labels":[{"name":"agent:ready"}]}"#;

    /// `gh repo view --json defaultBranchRef`.
    fn default_branch_json(name: &str) -> String {
        format!(r#"{{"defaultBranchRef":{{"name":"{name}"}}}}"#)
    }

    /// A pass over one green issue whose branch has no open pull request.
    /// `after_lookup` scripts every `gh` call from the all-states listing on.
    fn pass_with_no_open_pr(
        config: &AdvanceConfig,
        db: &Database,
        after_lookup: Vec<Result<GhOutput, MemoryError>>,
    ) -> (AdvanceReport, ScriptedGh) {
        let mut responses = vec![ok(&issue_list_json(283, &["agent:ready"])), ok("[]")];
        responses.extend(after_lookup);
        let mut gh = ScriptedGh::new(responses);
        let report = advance_pass(db, &mut gh, &mut ForbiddenReviewer, config).unwrap();
        (report, gh)
    }

    #[test]
    fn a_green_issue_whose_branch_has_no_pull_request_gets_one_opened() {
        // Defect 7, and the reason the first live run's pull request had to
        // be opened by hand. The IC pushes; nothing in the loop opened the
        // pull request, and `advance` reported `NoOpenPr` forever because
        // `run_issue` will not re-dispatch an issue that records a success.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();

        let (report, gh) = pass_with_no_open_pr(
            &config(roots.path(), repo.path()),
            &db,
            vec![
                ok("[]"),
                ok(&default_branch_json("main")),
                ok(STILL_READY),
                ok("https://github.com/ironrace/ironmem/pull/341\n"),
            ],
        );

        assert_eq!(report.advanced.len(), 1);
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::OpenedPr { pr_number: 341, base_branch, .. } if base_branch == "main"
            ),
            "got {:?}",
            report.advanced[0].step
        );
        assert!(report.problems.is_empty(), "{:?}", report.problems);

        let create = gh
            .seen
            .iter()
            .find(|argv| argv.first().map(String::as_str) == Some("pr") && argv[1] == "create")
            .expect("a pull request was created");
        let value_of = |flag: &str| {
            create
                .iter()
                .position(|a| a == flag)
                .map(|at| create[at + 1].as_str())
                .unwrap_or_default()
        };
        assert_eq!(value_of("--head"), "autopilot/ironrace-ironmem-283");
        assert_eq!(value_of("--base"), "main");
        assert_eq!(value_of("--title"), "t", "the issue's own title");
        assert!(
            value_of("--body").contains("Closes #283"),
            "a merged pull request must close the issue, or its stale \
             `agent:ready` label stalls every later pass: {}",
            value_of("--body")
        );
    }

    #[test]
    fn opening_the_pull_request_is_the_whole_step_and_no_review_is_bought() {
        // `advance_issue`'s contract is one step per issue per pass.
        // `ForbiddenReviewer` panics if called, so this passing is the
        // assertion: the pull request is seconds old and the next pass
        // reviews it through the ordinary lookup.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.max_advances_per_pass = 1;

        let (report, gh) = pass_with_no_open_pr(
            &config,
            &db,
            vec![
                ok("[]"),
                ok(&default_branch_json("main")),
                ok(STILL_READY),
                ok("https://github.com/ironrace/ironmem/pull/341"),
            ],
        );
        assert!(report.advanced[0].review.is_none());
        assert!(report.advanced[0].merge.is_none());
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv[0] == "pr" && argv[1] == "merge"),
            "nothing may merge a pull request opened this same pass"
        );
    }

    #[test]
    fn opening_a_pull_request_spends_the_burst_limit() {
        // Unlike a stall, it is real work with a real cost to GitHub, and a
        // pass that opened one for every green issue at once is exactly the
        // "morning after a productive night" burst the limit exists for.
        let db = approved_db();
        for n in [283u64, 284] {
            record_success(&db, &IssueRef::new(REPO, n), Some(GREEN));
        }
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.max_advances_per_pass = 1;

        let mut gh = ScriptedGh::new(vec![
            ok(
                r#"[{"number":283,"title":"t","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"},{"number":284,"title":"t","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"}]"#,
            ),
            ok("[]"),
            ok("[]"),
            ok(&default_branch_json("main")),
            ok(STILL_READY),
            ok("https://github.com/ironrace/ironmem/pull/341"),
        ]);
        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(report.advanced.len(), 1);
        assert!(report
            .skipped
            .iter()
            .any(|s| matches!(s.reason, SkipReason::PassLimitReached { .. })));
    }

    #[test]
    fn a_pull_request_a_human_closed_is_never_re_opened() {
        // The guard that makes opening the first one safe. `PrLookup::None`
        // is three situations, and only one of them may be answered with a
        // write: re-opening a pull request a human closed would overrule that
        // human with a cron entry, every few minutes, forever.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();

        let (report, gh) = pass_with_no_open_pr(
            &config(roots.path(), repo.path()),
            &db,
            vec![ok(&pr_list_json(900, "bbbb"))],
        );
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::Stalled(Stall::NoOpenPr {
                    reason: NoPrReason::PriorPr { numbers },
                    ..
                }) if numbers == &[900]
            ),
            "got {:?}",
            report.advanced[0].step
        );
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv[0] == "pr" && argv[1] == "create"),
            "the guard runs before the write, not alongside it"
        );
        assert!(
            !gh.seen.iter().any(|argv| argv[0] == "repo"),
            "a stall this certain does not need the base resolved"
        );
    }

    #[test]
    fn a_recorded_dispatch_base_opens_the_pr_against_it_not_the_default() {
        // #338: the branch was cut from `develop` at dispatch time and that
        // was recorded, so the PR targets `develop` — not the repo default
        // the old code asked GitHub for, whose diff would have carried
        // every commit `develop` has that the default lacks.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        lineage::record_issue_base(&db, &issue(), "develop", true).unwrap();
        let (repo, roots) = checkout_with_worktree();
        crate::autopilot::test_git::output(repo.path(), &["branch", "develop"]);

        let (report, gh) = pass_with_no_open_pr(
            &config(roots.path(), repo.path()),
            &db,
            vec![
                ok("[]"),
                ok(STILL_READY),
                ok("https://github.com/ironrace/ironmem/pull/341\n"),
            ],
        );
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::OpenedPr { pr_number: 341, base_branch, .. } if base_branch == "develop"
            ),
            "got {:?}",
            report.advanced[0].step
        );
        assert!(
            !gh.seen.iter().any(|argv| argv[0] == "repo"),
            "a recorded base needs no default-branch lookup: {:?}",
            gh.seen
        );
        let create = gh
            .seen
            .iter()
            .find(|argv| argv.first().map(String::as_str) == Some("pr") && argv[1] == "create")
            .expect("a pull request was created");
        let at = create.iter().position(|a| a == "--base").unwrap();
        assert_eq!(create[at + 1], "develop");
    }

    #[test]
    fn a_recorded_base_that_is_not_a_branch_fails_closed() {
        // #338: a SHA or tag is a legal `--base` to cut from, but a pull
        // request cannot target a commit. That fails closed with its own
        // reason rather than silently falling back to the default branch.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        lineage::record_issue_base(&db, &issue(), GREEN, false).unwrap();
        let (repo, roots) = checkout_with_worktree();

        let (report, gh) =
            pass_with_no_open_pr(&config(roots.path(), repo.path()), &db, vec![ok("[]")]);
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::Stalled(Stall::NoOpenPr {
                    reason: NoPrReason::BaseNotBranch { base },
                    ..
                }) if base == GREEN
            ),
            "got {:?}",
            report.advanced[0].step
        );
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv[0] == "pr" && argv[1] == "create"),
            "no pull request may be opened against a non-branch base"
        );
    }

    #[test]
    fn a_dry_run_resolves_the_base_and_writes_nothing() {
        // `--dry-run` means change nothing, not do less: the reads still run,
        // so the rehearsal reports the base it would have targeted and fails
        // here rather than on the real pass if the repo cannot be read.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.dry_run = true;

        let (report, gh) = pass_with_no_open_pr(
            &config,
            &db,
            vec![ok("[]"), ok(&default_branch_json("release"))],
        );
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::WouldOpenPr { base_branch } if base_branch == "release"
            ),
            "got {:?}",
            report.advanced[0].step
        );
        assert!(!gh
            .seen
            .iter()
            .any(|argv| argv[0] == "pr" && argv[1] == "create"));
    }

    #[test]
    fn a_rehearsed_pull_request_spends_the_burst_limit_like_the_real_one() {
        // A rehearsal exists to predict the pass. Charged like every other
        // stall — that is, not at all — `--dry-run` over twenty green issues
        // would print twenty "would open a PR" lines and make twenty
        // `gh repo view` calls, for a pass that in fact opens
        // `max_advances_per_pass` of them and stops.
        let db = approved_db();
        for n in [283u64, 284] {
            record_success(&db, &IssueRef::new(REPO, n), Some(GREEN));
        }
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.dry_run = true;
        config.max_advances_per_pass = 1;

        let mut gh = ScriptedGh::new(vec![
            ok(
                r#"[{"number":283,"title":"t","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"},{"number":284,"title":"t","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"}]"#,
            ),
            ok("[]"),
            ok("[]"),
            ok(&default_branch_json("main")),
        ]);
        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(report.advanced.len(), 1);
        assert!(report
            .skipped
            .iter()
            .any(|s| matches!(s.reason, SkipReason::PassLimitReached { .. })));
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv[0] == "pr" && argv[1] == "create"),
            "a rehearsal still writes nothing"
        );
    }

    #[test]
    fn a_pull_request_title_too_long_for_github_is_cut_rather_than_refused() {
        // GitHub refuses a title over 256 characters, and `create_pr` cannot
        // name that refusal: it would become an `Err`, reported as a problem
        // on every pass for ever with no path back, because `run_issue` will
        // not re-dispatch an issue that records a success. A GitHub issue
        // title is capped at 256 too, so this cannot arrive through
        // `plan_advance` — but `Candidate`'s fields are public, so the cap is
        // not something `pr_title` may assume.
        let candidate = Candidate {
            issue: issue(),
            issue_title: "é".repeat(400),
            repo_path: PathBuf::from("/nowhere"),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let title = pr_title(&candidate);
        assert_eq!(title.chars().count(), MAX_PR_TITLE_CHARS);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn the_pr_body_names_the_green_commit_as_the_issue_branchs_tip() {
        // The run records the issue branch's tip, not whatever the IC's
        // worktree had checked out (`run::branch_tip`).
        let candidate = Candidate {
            issue: issue(),
            issue_title: "t".into(),
            repo_path: PathBuf::from("/nowhere"),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let body = pr_body(&candidate, "main");
        assert!(body.contains(GREEN), "{body}");
        assert!(body.contains("the issue branch's tip"), "{body}");
        assert!(!body.contains("worktree was on"), "{body}");
    }

    /// The cleanup after a merge removes nothing while a controller holds
    /// the issue: it may be dispatching into that worktree.
    #[test]
    fn cleanup_skips_an_issue_another_controller_holds() {
        let db = approved_db();
        let repo = tempfile::tempdir().unwrap();
        crate::autopilot::test_git::output(repo.path(), &["init", "-q"]);
        let state = crate::autopilot::DispatchState {
            implementer: crate::autopilot::implementer::Implementer::Claude,
            native_session_id: None,
            invocation_artifacts: None,
            issue: issue(),
            worktree_path: "/nowhere".into(),
            ic_session_name: "ic".into(),
            dispatch_class: "logic".into(),
            attempt_n: 1,
            state: "dispatching".into(),
            started_at: "now".into(),
            session_uuid: "11111111-1111-1111-1111-111111111111".into(),
            turn_n: 0,
            session_claimed: true,
            session_model: None,
            resume_refusals: 0,
            signing_held: false,
        };
        dispatch_state::upsert_dispatch_state(&db, &state).unwrap();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "t".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: None,
        };
        let roots = tempfile::tempdir().unwrap();
        let cfg = config(roots.path(), repo.path());
        let held =
            match crate::autopilot::issue_lock::try_lock_issue(repo.path(), &issue()).unwrap() {
                crate::autopilot::issue_lock::IssueLockAttempt::Acquired(lock) => lock,
                crate::autopilot::issue_lock::IssueLockAttempt::Held { .. } => unreachable!(),
            };
        let cleanup = clean_up(&db, &candidate, &cfg);
        assert!(!cleanup.dispatch_state_cleared);
        assert!(
            cleanup
                .error
                .as_deref()
                .is_some_and(|e| e.contains("another controller holds issue")),
            "{:?}",
            cleanup.error
        );
        // skipped is its own outcome, naming the worktree left
        // behind and how to remove it, so a later pass can retry it.
        let expected = worktree::worktree_path(roots.path(), &issue());
        assert!(
            matches!(&cleanup.worktree, WorktreeRemoval::Skipped { path } if path == &expected.to_string_lossy().to_string()),
            "{:?}",
            cleanup.worktree
        );
        assert!(
            cleanup
                .error
                .as_deref()
                .is_some_and(|e| e.contains("git worktree remove")),
            "{:?}",
            cleanup.error
        );
        assert!(dispatch_state::get_dispatch_state(&db, &issue())
            .unwrap()
            .is_some());
        drop(held);

        // Nor while an attempt is still to be recorded from it.
        let run = tempfile::tempdir().unwrap();
        let (artifacts, _) = crate::autopilot::process_tree::testing::invocation(run.path());
        let artifacts = serde_json::to_string(&artifacts)
            .unwrap()
            .replace("owner-repo-42", &issue().slug());
        let unrecorded = crate::autopilot::DispatchState {
            implementer: crate::autopilot::implementer::Implementer::Codex,
            invocation_artifacts: Some(serde_json::from_str(&artifacts).unwrap()),
            attempt_n: 9,
            ..state.clone()
        };
        dispatch_state::upsert_dispatch_state(&db, &unrecorded).unwrap();
        let cleanup = clean_up(&db, &candidate, &cfg);
        assert!(!cleanup.dispatch_state_cleared);
        assert!(matches!(cleanup.worktree, WorktreeRemoval::Skipped { .. }));
        let error = cleanup.error.unwrap();
        assert!(error.contains("waiting to be recorded"), "{error}");

        // Nor while another repository, which shares the key and the worktree
        // path, has a dispatch there. Its count of attempts is not this one's.
        let shared = |repo: &str| Candidate {
            issue: IssueRef::new(repo, 7),
            ..candidate.clone()
        };
        let (ours, theirs) = (shared("a-b/c"), shared("a/b-c"));
        assert_eq!(ours.issue.slug(), theirs.issue.slug());
        let other = crate::autopilot::DispatchState {
            issue: theirs.issue.clone(),
            ..state.clone()
        };
        dispatch_state::upsert_dispatch_state(&db, &other).unwrap();
        let cleanup = clean_up(&db, &ours, &cfg);
        assert!(!cleanup.dispatch_state_cleared);
        assert!(matches!(cleanup.worktree, WorktreeRemoval::Skipped { .. }));
        let kept = dispatch_state::get_dispatch_state(&db, &theirs.issue).unwrap();
        assert_eq!(kept.map(|state| state.issue), Some(theirs.issue));

        // Nor if nobody can tell, and its contents are not printed.
        crate::autopilot::write_current(
            &db,
            &dispatch_state::dispatch_state_key(&issue()),
            r#"{"issue":"private text"}"#,
        )
        .unwrap();
        let cleanup = clean_up(&db, &candidate, &cfg);
        assert!(!cleanup.dispatch_state_cleared);
        assert!(matches!(cleanup.worktree, WorktreeRemoval::Skipped { .. }));
        let error = cleanup.error.unwrap();
        assert!(!error.contains("private text"), "{error}");
        dispatch_state::upsert_dispatch_state(&db, &state).unwrap();
        assert!(clean_up(&db, &candidate, &cfg).dispatch_state_cleared);
    }

    #[test]
    fn a_blank_issue_title_still_names_the_issue() {
        // `gh pr create --title ""` is refused, and that refusal would be
        // reported as an unexplained create failure.
        let candidate = Candidate {
            issue: issue(),
            issue_title: "   ".into(),
            repo_path: PathBuf::from("/nowhere"),
            risk_label: None,
            green_commit_sha: None,
        };
        assert!(pr_title(&candidate).contains(&issue().canonical()));
    }

    #[test]
    fn a_branch_that_never_reached_the_remote_stalls_loudly_and_says_why() {
        // The IC recorded a success without pushing. Before this path that
        // was a bare "no open PR" an operator could not tell from a pull
        // request they had closed themselves.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();

        let (report, _) = pass_with_no_open_pr(
            &config(roots.path(), repo.path()),
            &db,
            vec![
                ok("[]"),
                ok(&default_branch_json("main")),
                ok(STILL_READY),
                ran_and_failed("GraphQL: No commits between main and autopilot/x"),
            ],
        );
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::Stalled(Stall::NoOpenPr {
                    reason: NoPrReason::BranchNotPushed { detail },
                    ..
                }) if detail.contains("No commits between")
            ),
            "got {:?}",
            report.advanced[0].step
        );
    }

    #[test]
    fn a_pull_request_that_appeared_mid_pass_is_a_lost_race_not_a_problem() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();

        let (report, _) = pass_with_no_open_pr(
            &config(roots.path(), repo.path()),
            &db,
            vec![
                ok("[]"),
                ok(&default_branch_json("main")),
                ok(STILL_READY),
                ran_and_failed(
                    "a pull request for branch \"autopilot/x\" already exists: https://x/pull/9",
                ),
            ],
        );
        assert!(
            matches!(
                &report.advanced[0].step,
                AdvanceStep::Stalled(Stall::NoOpenPr {
                    reason: NoPrReason::RaceLost,
                    ..
                })
            ),
            "got {:?}",
            report.advanced[0].step
        );
        assert!(report.problems.is_empty(), "a lost race is not a problem");
    }

    #[test]
    fn the_base_comes_from_github_and_never_from_the_targets_committish() {
        // `advance`'s CLI passes `base: "HEAD"` on every target, because the
        // pass cuts no branches. `HEAD` names a commit; a pull request needs
        // a branch, and `gh pr create --base HEAD` would be refused or, worse,
        // accepted against a branch literally named `HEAD`.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let config = config(roots.path(), repo.path());
        assert_eq!(config.targets[0].base, "HEAD", "the trap this guards");

        let (_, gh) = pass_with_no_open_pr(
            &config,
            &db,
            vec![
                ok("[]"),
                ok(&default_branch_json("trunk")),
                ok(STILL_READY),
                ok("https://github.com/ironrace/ironmem/pull/341"),
            ],
        );
        let create = gh
            .seen
            .iter()
            .find(|argv| argv[0] == "pr" && argv[1] == "create")
            .unwrap();
        let at = create.iter().position(|a| a == "--base").unwrap();
        assert_eq!(create[at + 1], "trunk");
    }

    #[test]
    fn a_succeeded_issue_with_no_open_pr_needs_one_rather_than_stalling() {
        // `next_step` is pure over the database, so it cannot ask GitHub
        // whether a pull request ever existed here — and that question is the
        // whole difference between "open one" and "a human closed it". It
        // reports the need and `advance_issue` answers it.
        let db = approved_db();
        let root = tempfile::tempdir().unwrap();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: root.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let step = next_step(
            &db,
            &candidate,
            &PrLookup::None,
            root.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(&step, AdvanceStep::NeedsPr { branch } if branch == "autopilot/ironrace-ironmem-283"),
            "got {step:?}"
        );
    }

    #[test]
    fn two_open_prs_stall_the_issue_rather_than_merging_one_of_them() {
        let db = approved_db();
        let root = tempfile::tempdir().unwrap();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: root.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let step = next_step(
            &db,
            &candidate,
            &PrLookup::Ambiguous {
                numbers: vec![7, 42],
            },
            root.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        match step {
            AdvanceStep::Stalled(Stall::AmbiguousPr { numbers }) => {
                assert_eq!(numbers, vec![7, 42])
            }
            other => panic!("expected a stall, got {other:?}"),
        }
    }

    #[test]
    fn ultrareview_review_respects_and_holds_the_issue_lock() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "test".into(),
            repo_path: repo.path().into(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let cfg = config(roots.path(), repo.path());
        let held = super::super::issue_lock::lock_for_run(repo.path(), &issue()).unwrap();
        let mut gh = ScriptedGh::new(vec![ok(&pr_list_json(322, GREEN))]);
        let result = advance_issue(&db, &mut gh, &mut ForbiddenReviewer, &candidate, &cfg).unwrap();
        assert!(result.review.is_none() && result.merge.is_none());
        drop(held);
        struct InspectLock(std::path::PathBuf);
        impl ReviewRunner for InspectLock {
            fn review(&mut self, _: &Path, _: &str) -> Result<ReviewOutcome, MemoryError> {
                assert!(matches!(
                    super::super::issue_lock::try_lock_issue(&self.0, &issue()).unwrap(),
                    super::super::issue_lock::IssueLockAttempt::Held { .. }
                ));
                // Judged (`needs_changes`), so the pass proceeds to the
                // merge stage this test exists to exercise; an unjudged
                // outcome would now stop after the review for a retry.
                Ok(ReviewOutcome {
                    verdict: Some(ReviewVerdict::NeedsChanges),
                    reason: Some("lock probe ends review".into()),
                    ..StubReviewer::passing().outcome
                })
            }
        }
        let mut gh = ScriptedGh::new(vec![
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);
        let result = advance_issue(
            &db,
            &mut gh,
            &mut InspectLock(repo.path().into()),
            &candidate,
            &cfg,
        )
        .unwrap();
        let review = result.review.unwrap();
        assert!(review.outcome.process_success);
        assert!(review.outcome.reason.unwrap().contains("lock probe"));
        assert!(matches!(
            result.merge.unwrap().outcome,
            merge::MergeOutcome::Held(_)
        ));
        drop(super::super::issue_lock::lock_for_run(repo.path(), &issue()).unwrap());
    }

    #[test]
    fn completion_unproven_blocks_review_and_merge() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let state = crate::autopilot::DispatchState {
            issue: issue(),
            implementer: crate::autopilot::Implementer::Claude,
            native_session_id: None,
            invocation_artifacts: None,
            worktree_path: worktree::worktree_path(roots.path(), &issue())
                .to_str()
                .unwrap()
                .into(),
            ic_session_name: "ic-test".into(),
            dispatch_class: "logic".into(),
            attempt_n: 0,
            state: "paused-completion-unproven".into(),
            started_at: "now".into(),
            session_uuid: "11111111-2222-4333-8444-555555555555".into(),
            turn_n: 1,
            session_claimed: true,
            session_model: None,
            resume_refusals: 0,
            signing_held: false,
        };
        dispatch_state::upsert_dispatch_state(&db, &state).unwrap();
        let state = dispatch_state::get_dispatch_state(&db, &issue())
            .unwrap()
            .unwrap();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "test".into(),
            repo_path: repo.path().into(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let cfg = config(roots.path(), repo.path());
        let mut gh = ScriptedGh::new(vec![ok(&pr_list_json(322, GREEN))]);
        let error = advance_issue(&db, &mut gh, &mut ForbiddenReviewer, &candidate, &cfg)
            .unwrap_err()
            .to_string();
        assert!(error.contains("completion is unproven"), "{error}");
        reviewed_at(&db, &issue(), 322, GREEN);
        let mut gh = ScriptedGh::new(vec![ok(&pr_list_json(322, GREEN))]);
        let error = advance_issue(&db, &mut gh, &mut ForbiddenReviewer, &candidate, &cfg)
            .unwrap_err()
            .to_string();
        assert!(error.contains("completion is unproven"), "{error}");
        assert_eq!(gh.seen.len(), 1, "no merge API call is allowed");
        record_success(&db, &issue(), Some(GREEN));
        merge::record_merge(
            &db,
            &merge::MergeRecord {
                issue: issue(),
                pr_number: 322,
                gate_green: true,
                dry_run: false,
                outcome: MergeOutcome::Held(merge::MergeHold::DeepHumanRequired),
                base_branch: Some("main".into()),
                head_sha: Some(GREEN.into()),
                evidence: None,
            },
        )
        .unwrap();
        let mut gh = ScriptedGh::new(vec![ok("[]"), ok(&merged_pr_view_json(GREEN))]);
        let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        assert!(report
            .problems
            .iter()
            .any(|p| p.detail.contains("completion is unproven")));
        assert_eq!(
            gh.seen.len(),
            1,
            "a parked IC prevents even terminal reconciliation"
        );
        assert_eq!(
            dispatch_state::get_dispatch_state(&db, &issue()).unwrap(),
            Some(state)
        );
    }

    #[test]
    fn ultrareview_advance_rehearsal_creates_no_lock_files() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "test".into(),
            repo_path: repo.path().into(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let mut cfg = config(roots.path(), repo.path());
        cfg.dry_run = true;
        let mut gh = ScriptedGh::new(vec![ok(&pr_list_json(322, GREEN))]);
        advance_issue(&db, &mut gh, &mut ForbiddenReviewer, &candidate, &cfg).unwrap();
        assert!(!repo.path().join(".git/ironmem/autopilot/locks").exists());
    }

    #[test]
    fn a_pr_whose_head_has_never_been_reviewed_is_reviewed() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(matches!(step, AdvanceStep::Review { pr_number: 322, .. }));
    }

    #[test]
    fn a_pr_already_reviewed_at_this_head_is_not_reviewed_again() {
        // The trigger is "no review has read *this commit*", so a PR whose
        // head has not moved is never re-billed. Without this the pass buys
        // a fresh review every cron tick, forever.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        reviewed_at(&db, &issue(), 322, GREEN);

        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(matches!(step, AdvanceStep::Merge { pr_number: 322, .. }));
    }

    #[test]
    fn a_review_of_an_older_commit_does_not_authorize_the_current_head() {
        // The same equality rung 6 enforces before merging. An IC that
        // pushed a fix is re-reviewed automatically.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        reviewed_at(&db, &issue(), 322, GREEN);

        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let step = next_step(
            &db,
            &candidate,
            &found(322, MOVED),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "a moved head must be reviewed again, got {step:?}"
        );
    }

    #[test]
    fn the_gate_is_green_only_when_the_pr_head_is_the_commit_it_was_green_at() {
        // The load-bearing guard of the rung. The gate ran at one commit; a
        // branch with commits pushed after it has unverified code at its
        // head, and `decide_merge` authorizes an auto-merge on green.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };

        let same = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        let moved = next_step(
            &db,
            &candidate,
            &found(322, MOVED),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        match (same, moved) {
            (
                AdvanceStep::Review {
                    gate_green: green_here,
                    ..
                },
                AdvanceStep::Review {
                    gate_green: green_there,
                    ..
                },
            ) => {
                assert!(green_here, "the gate was green at this very commit");
                assert!(
                    !green_there,
                    "a head that moved past the green commit is NOT green"
                );
            }
            other => panic!("expected two reviews, got {other:?}"),
        }
    }

    #[test]
    fn regate_human_head_only_after_approved_commands_pass() {
        use crate::autopilot::{regate, test_git};

        let db = Database::open_in_memory().unwrap();
        let (repo, roots) = checkout_with_worktree();
        let path = worktree::worktree_path(roots.path(), &issue());
        let old = worktree::resolve_commit(&path, "HEAD").unwrap();
        record_success(&db, &issue(), Some(&old));
        std::fs::write(path.join("README.md"), "resolved\n").unwrap();
        test_git::output(&path, &["commit", "-am", "human resolution"]);
        let head = worktree::resolve_commit(&path, "HEAD").unwrap();
        assert_ne!(old, head);
        let pr = pr_list_json(322, &head);
        let check = |expected| {
            let (candidates, _) = plan_advance(
                &db,
                &backlog(vec![listing(283, &["agent:ready"])]),
                &config(roots.path(), repo.path()),
            )
            .unwrap();
            let step = next_step(
                &db,
                &candidates[0],
                &found(322, &head),
                roots.path(),
                DEFAULT_ATTEMPT_CAP,
            )
            .unwrap();
            assert!(
                matches!(step, AdvanceStep::Review { gate_green, .. } if gate_green == expected)
            );
        };
        let run = |last: &str| {
            let mut gh = ScriptedGh::new(vec![ok(&pr), ok(last)]);
            regate::regate(&db, &mut gh, &issue(), repo.path(), roots.path(), &|| false)
        };
        let approve = |commands| {
            gate_config::propose_gate_config(&db, REPO, commands, vec![]).unwrap();
            gate_config::approve_gate_config(&db, REPO).unwrap();
        };
        assert!(run(&pr).is_err());
        gate_config::propose_gate_config(&db, REPO, vec!["true".into()], vec![]).unwrap();
        assert!(run(&pr).is_err());
        approve(vec!["true".into(), "exit 7".into()]);
        check(false);
        assert!(run(&pr).is_err());
        check(false);
        approve(vec!["grep -qx resolved README.md".into()]);
        assert!(run(&pr_list_json(322, MOVED)).is_err());
        assert!(run(&pr_list_json(323, &head)).is_err());
        assert!(run(&pr.replace("main", "release")).is_err());
        check(false);
        assert_eq!(run(&pr).unwrap(), head);
        check(true);
        assert_eq!(
            lineage::get_issue_status(&db, &issue())
                .unwrap()
                .unwrap()
                .cumulative_attempt_n,
            1
        );
    }

    #[test]
    fn regate_cannot_reopen_a_superseded_remediation() {
        let db = Database::open_in_memory().unwrap();
        let (repo, roots) = checkout_with_worktree();
        let path = worktree::worktree_path(roots.path(), &issue());
        let head = worktree::resolve_commit(&path, "HEAD").unwrap();
        gate_config::propose_gate_config(&db, REPO, vec!["true".into()], vec![]).unwrap();
        gate_config::approve_gate_config(&db, REPO).unwrap();
        record_success(&db, &issue(), Some(&head));
        reviewed_at_needing_changes(&db, &issue(), 322, &head);
        remediate::arm_remediation(
            &db,
            &ArmRequest {
                issue: &issue(),
                pr_number: 322,
                head_sha: &head,
                findings: Some("missing validation"),
                attempt_cap: DEFAULT_ATTEMPT_CAP,
                max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            },
        )
        .unwrap();
        assert!(remediate::active_remediation(&db, &issue())
            .unwrap()
            .is_some());
        record_success(&db, &issue(), Some(MOVED));
        assert!(remediate::active_remediation(&db, &issue())
            .unwrap()
            .is_none());
        let pr = pr_list_json(322, &head);
        let mut gh = ScriptedGh::new(vec![ok(&pr), ok(&pr)]);
        let err = crate::autopilot::regate::regate(
            &db,
            &mut gh,
            &issue(),
            repo.path(),
            roots.path(),
            &|| false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("reactivate"));
        assert!(remediate::active_remediation(&db, &issue())
            .unwrap()
            .is_none());
        assert_eq!(
            lineage::get_issue_status(&db, &issue())
                .unwrap()
                .unwrap()
                .best_commit_sha
                .as_deref(),
            Some(MOVED)
        );
    }

    #[test]
    fn regate_rejects_wrong_or_mutated_checkout_and_busy_issue() {
        use crate::autopilot::{issue_lock, regate};
        let db = Database::open_in_memory().unwrap();
        let (repo, roots) = checkout_with_worktree();
        let path = worktree::worktree_path(roots.path(), &issue());
        let head = worktree::resolve_commit(&path, "HEAD").unwrap();
        let pr = pr_list_json(322, &head);
        let run = |repo: &std::path::Path| {
            let mut gh = ScriptedGh::new(vec![ok(&pr), ok(&pr)]);
            regate::regate(&db, &mut gh, &issue(), repo, roots.path(), &|| false)
        };
        gate_config::propose_gate_config(&db, REPO, vec!["echo dirty > generated".into()], vec![])
            .unwrap();
        gate_config::approve_gate_config(&db, REPO).unwrap();
        assert!(run(repo.path()).is_err());
        record_success(&db, &issue(), Some(GREEN));
        let lock = issue_lock::lock_for_run(repo.path(), &issue()).unwrap();
        assert!(run(repo.path()).is_err());
        drop(lock);
        let (other, _other_root) = checkout_with_worktree();
        assert!(run(other.path()).is_err());
        std::fs::write(path.join("untracked"), "text").unwrap();
        assert!(run(repo.path()).is_err());
        assert!(!path.join("generated").exists());
        std::fs::remove_file(path.join("untracked")).unwrap();
        assert!(run(repo.path()).is_err());
        assert!(path.join("generated").exists());
        assert_eq!(
            lineage::get_issue_status(&db, &issue())
                .unwrap()
                .unwrap()
                .best_commit_sha
                .as_deref(),
            Some(GREEN)
        );
    }

    #[test]
    fn an_unknown_green_commit_is_not_green() {
        // Unknown fails closed, never toward a number — rung 5's lesson.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: None,
        };
        match next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap()
        {
            AdvanceStep::Review { gate_green, .. } => assert!(!gate_green),
            other => panic!("expected a review, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_worktree_stalls_the_review_rather_than_reviewing_the_wrong_checkout() {
        // A reviewer reads the diff from the checkout it is pointed at. One
        // that does not contain the branch does not fail — it writes a
        // confident review of something else, and that review authorizes a
        // merge.
        let db = approved_db();
        let repo = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Stalled(Stall::WorktreeMissing { .. })),
            "got {step:?}"
        );
    }

    #[test]
    fn a_missing_worktree_does_not_stall_a_pr_that_is_already_reviewed() {
        // The merge step is pure `gh` and needs no checkout at all.
        let db = approved_db();
        reviewed_at(&db, &issue(), 322, GREEN);
        let repo = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        assert!(matches!(
            next_step(
                &db,
                &candidate,
                &found(322, GREEN),
                roots.path(),
                DEFAULT_ATTEMPT_CAP
            )
            .unwrap(),
            AdvanceStep::Merge { .. }
        ));
    }

    // ── advance_pass: the pass itself ───────────────────────────────────

    const CLOSED_READY: &str = r#"{"number":403,"state":"CLOSED","labels":[{"name":"agent:ready"},{"name":"agent:blocked"}],"closedByPullRequestsReferences":[{"number":405,"repository":{"owner":{"login":"ironrace"},"name":"ironmem"}}]}"#;
    const LANDED: &str = r#"{"number":405,"state":"MERGED","isCrossRepository":false,"headRefName":"autopilot/ironrace-ironmem-403","headRefOid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;

    #[test]
    fn closed_ready_preserves_the_host_and_checks_both_owner_and_name() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        let issue = IssueRef::new("git.example.com/ironrace/ironmem", 403);
        cfg.targets[0].repo = issue.repo.clone();
        record_success(&db, &issue, Some(GREEN));
        for foreign in [
            CLOSED_READY.replace("ironrace", "other"),
            CLOSED_READY.replace("ironmem", "other"),
        ] {
            let mut gh = ScriptedGh::new(vec![ok(&foreign)]);
            assert!(!clear_if_landed(&db, &mut gh, &cfg.targets[0], &issue).unwrap());
            assert_eq!(gh.seen.len(), 1);
        }
        remediate::arm_remediation(
            &db,
            &remediate::ArmRequest {
                issue: &issue,
                pr_number: 405,
                head_sha: GREEN,
                findings: Some("too late"),
                attempt_cap: 5,
                max_review_rounds: 3,
            },
        )
        .unwrap();
        let landed = LANDED.replace("ironrace-ironmem", "git.example.com-ironrace-ironmem");
        let mut gh = ScriptedGh::new(vec![
            ok(CLOSED_READY),
            ok(&landed),
            ok("[]"),
            ok(CLOSED_READY),
            ok(""),
        ]);
        assert!(clear_if_landed(&db, &mut gh, &cfg.targets[0], &issue).unwrap());
        assert_eq!(gh.seen[4][..2], ["issue", "edit"]);
        assert_eq!(remediate::get_remediation(&db, &issue).unwrap(), None);
        for args in gh.seen {
            assert!(args
                .windows(2)
                .any(|w| w == ["--repo", issue.repo.as_str()]));
        }
    }

    #[test]
    fn a_pr_waits_until_the_last_attempt_at_its_fix_is_recorded() {
        // The fix is for this PR, or for a closed one that this PR replaced.
        for fixed_pr in [322, 321] {
            let db = approved_db();
            record_success(&db, &issue(), Some(GREEN));
            remediate::arm_remediation(
                &db,
                &remediate::ArmRequest {
                    issue: &issue(),
                    pr_number: fixed_pr,
                    head_sha: GREEN,
                    findings: Some("finding"),
                    attempt_cap: 5,
                    max_review_rounds: 3,
                },
            )
            .unwrap();
            let run = tempfile::tempdir().unwrap();
            let (artifacts, _) = crate::autopilot::process_tree::testing::invocation(run.path());
            let artifacts = serde_json::to_string(&artifacts)
                .unwrap()
                .replace("owner-repo-42", &issue().slug());
            let state = crate::autopilot::DispatchState {
                implementer: crate::autopilot::implementer::Implementer::Codex,
                native_session_id: None,
                invocation_artifacts: Some(serde_json::from_str(&artifacts).unwrap()),
                issue: issue(),
                worktree_path: "/nowhere".into(),
                ic_session_name: "ic".into(),
                dispatch_class: "logic".into(),
                attempt_n: 9,
                state: "dispatching".into(),
                started_at: "now".into(),
                session_uuid: String::new(),
                turn_n: 0,
                session_claimed: false,
                session_model: None,
                resume_refusals: 0,
                signing_held: false,
            };
            dispatch_state::upsert_dispatch_state(&db, &state).unwrap();
            let (repo, roots) = checkout_with_worktree();
            let mut cfg = config(roots.path(), repo.path());
            cfg.merge = true;
            cfg.remediate = true;
            // The issue list and the PR lookups, and nothing after them.
            let mut gh = ScriptedGh::new(vec![
                ok(&issue_list_json(
                    283,
                    &["agent:ready", "risk:documentation"],
                )),
                ok(&pr_list_json(322, GREEN)),
                ok(&pr_list_json(322, GREEN)),
                ok(&pr_list_json(322, GREEN)),
            ]);
            let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
            assert!(report.advanced.is_empty());
            assert!(report.problems[0].detail.contains("not recorded yet"));
            assert!(gh.seen[1..].iter().all(|args| args[..2] == ["pr", "list"]));
            let fix = remediate::get_remediation(&db, &issue()).unwrap().unwrap();
            assert_eq!(fix.ended, fixed_pr != 322);
            // Still so once that fix has ended.
            let mut gh = ScriptedGh::new(vec![
                ok(&issue_list_json(
                    283,
                    &["agent:ready", "risk:documentation"],
                )),
                ok(&pr_list_json(322, GREEN)),
                ok(&pr_list_json(322, GREEN)),
            ]);
            let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
            assert!(report.problems[0].detail.contains("not recorded yet"));
            // And if a person cleared the fix, or it cannot be read.
            for unreadable in [false, true] {
                remediate::clear_remediation(&db, &issue()).unwrap();
                if unreadable {
                    let key = remediate::remediation_key(&issue());
                    crate::autopilot::write_current(&db, &key, "{").unwrap();
                }
                let mut gh = ScriptedGh::new(vec![
                    ok(&issue_list_json(
                        283,
                        &["agent:ready", "risk:documentation"],
                    )),
                    ok(&pr_list_json(322, GREEN)),
                ]);
                let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
                assert!(report.problems[0].detail.contains("not recorded yet"));
                assert_eq!(remediate::get_remediation(&db, &issue()).unwrap(), None);
            }
        }
    }

    #[test]
    fn a_landing_ends_its_fix_whatever_else_is_left() {
        // A dispatch state is left, or someone landed a commit nobody gated,
        // or the success names no commit.
        // The fix can also be unreadable.
        for (dispatched, green, readable) in [
            (true, Some(GREEN), true),
            (false, Some(GREEN), true),
            (false, None, true),
            (true, Some(GREEN), false),
        ] {
            let db = approved_db();
            let (repo, roots) = checkout_with_worktree();
            let cfg = config(roots.path(), repo.path());
            let issue = IssueRef::new(REPO, 403);
            record_success(&db, &issue, green);
            remediate::arm_remediation(
                &db,
                &remediate::ArmRequest {
                    issue: &issue,
                    pr_number: 405,
                    head_sha: GREEN,
                    findings: Some("too late"),
                    attempt_cap: 5,
                    max_review_rounds: 3,
                },
            )
            .unwrap();
            if !readable {
                crate::autopilot::write_current(&db, &remediate::remediation_key(&issue), "{")
                    .unwrap();
            }
            let state = crate::autopilot::DispatchState {
                implementer: Default::default(),
                native_session_id: None,
                invocation_artifacts: None,
                issue: issue.clone(),
                worktree_path: "/nowhere".into(),
                ic_session_name: "ic".into(),
                dispatch_class: "logic".into(),
                attempt_n: 1,
                state: "paused-daily-budget".into(),
                started_at: "now".into(),
                session_uuid: String::new(),
                turn_n: 0,
                session_claimed: false,
                session_model: None,
                resume_refusals: 0,
                signing_held: false,
            };
            if dispatched {
                dispatch_state::upsert_dispatch_state(&db, &state).unwrap();
            }
            let landed = if dispatched {
                LANDED.to_string()
            } else {
                LANDED.replace(GREEN, &"b".repeat(40))
            };
            let mut gh = ScriptedGh::new(vec![
                ok(CLOSED_READY),
                ok(&landed),
                ok("[]"),
                ok(CLOSED_READY),
            ]);
            assert!(!clear_if_landed(&db, &mut gh, &cfg.targets[0], &issue).unwrap());
            assert_eq!(remediate::get_remediation(&db, &issue).unwrap(), None);
            // The label stays, and nothing was written to GitHub.
            assert_eq!(gh.seen.len(), 4);
        }
    }

    #[test]
    fn a_green_commit_of_a_colliding_repo_slug_is_not_this_issues() {
        let db = approved_db();
        let ours = IssueRef::new("foo/bar-baz", 1);
        let theirs = IssueRef::new("foo-bar/baz", 1);
        assert_eq!(ours.slug(), theirs.slug());
        gate_config::propose_gate_config(&db, &ours.repo, vec!["true".into()], vec![]).unwrap();
        gate_config::approve_gate_config(&db, &ours.repo).unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut cfg = config(root.path(), root.path());
        cfg.targets[0].repo = ours.repo.clone();
        let backlogs = [queue::RepoBacklog {
            repo: ours.repo.clone(),
            issues: vec![listing(1, &["agent:ready"])],
        }];
        for (owner, planned) in [(&theirs, 0), (&ours, 1)] {
            record_success(&db, owner, Some(GREEN));
            let (candidates, _) = plan_advance(&db, &backlogs, &cfg).unwrap();
            assert_eq!(candidates.len(), planned, "{}", owner.canonical());
            assert_eq!(advance_would_track(&db, &ours).unwrap(), planned == 1);
        }
    }

    #[test]
    fn closed_ready_rejects_a_success_from_a_colliding_repo_slug() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        let issue = IssueRef::new("example/project-one", 403);
        cfg.targets[0].repo = issue.repo.clone();
        let other = IssueRef::new("example-project/one", 403);
        assert_eq!(issue.slug(), other.slug());
        record_success(&db, &other, Some(GREEN));
        assert_eq!(
            lineage::get_issue_status(&db, &issue)
                .unwrap()
                .unwrap()
                .issue,
            other
        );
        let mut gh = ScriptedGh::new(vec![]);
        assert!(!clear_if_landed(&db, &mut gh, &cfg.targets[0], &issue).unwrap());
        assert!(gh.seen.is_empty());
    }

    #[test]
    fn closed_ready_compares_commit_ids_case_insensitively() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let issue = IssueRef::new(REPO, 403);
        record_success(&db, &issue, Some(&GREEN.to_ascii_uppercase()));
        let mut gh = ScriptedGh::new(vec![
            ok(CLOSED_READY),
            ok(LANDED),
            ok("[]"),
            ok(CLOSED_READY),
            ok(""),
        ]);
        assert!(clear_if_landed(&db, &mut gh, &cfg.targets[0], &issue).unwrap());
    }

    #[test]
    fn closed_ready_is_never_a_candidate_and_manual_merge_removes_only_ready() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        let issue = IssueRef::new(REPO, 403);
        record_success(&db, &issue, Some(GREEN));
        let listing = issue_list_json(403, &["agent:ready"]);
        let mut gh = ScriptedGh::new(vec![
            ok("[]"),
            ok(&listing),
            ok(CLOSED_READY),
            ok(LANDED),
            ok("[]"),
            ok(CLOSED_READY),
            ok(""),
        ]);
        let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        assert!(report.advanced.is_empty() && report.skipped.is_empty());
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(report.cleared_ready, [issue.canonical()]);
        assert!(gh.seen[0].windows(2).any(|w| w == ["--state", "open"]));
        assert!(gh.seen[1].windows(2).any(|w| w == ["--state", "closed"]));
        // gh 2.96.0 with http_unix_socket targeting a local GraphQL mock
        // emitted LabelRemove with only the id for agent:ready.
        assert_eq!(
            gh.seen[6],
            [
                "issue",
                "edit",
                "403",
                "--repo",
                REPO,
                "--remove-label",
                "agent:ready"
            ]
        );
        assert_eq!(gh.seen[2], gh.seen[5]);
        assert!(gh.seen[2].contains(&"number,state,labels,closedByPullRequestsReferences".into()));
    }

    #[test]
    fn closed_ready_requires_unambiguous_ownership_and_a_fresh_closure() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        let issue = IssueRef::new(REPO, 403);
        record_success(&db, &issue, Some(GREEN));
        let listing = issue_list_json(403, &["agent:ready"]);
        let reopened = CLOSED_READY.replace("CLOSED", "OPEN");
        let foreign = CLOSED_READY.replace("ironrace", "other");
        let fork = LANDED.replace("false", "true");
        let moved = LANDED.replace(GREEN, MOVED);
        let unmerged = LANDED.replace("MERGED", "CLOSED");
        let unrelated = LANDED.replace("-403", "-400");
        let successor = pr_list_json(406, MOVED);
        for script in [
            vec![&foreign[..]],
            vec![CLOSED_READY, &fork],
            vec![CLOSED_READY, &moved],
            vec![CLOSED_READY, &unmerged],
            vec![CLOSED_READY, &unrelated],
            vec![CLOSED_READY, LANDED, &successor],
            vec![CLOSED_READY, LANDED, "[]", &reopened],
            vec![CLOSED_READY, LANDED, "[]", &foreign],
        ] {
            let mut responses = vec![ok("[]"), ok(&listing)];
            responses.extend(script.iter().map(|s| ok(s)));
            let mut gh = ScriptedGh::new(responses);
            let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
            assert!(report.cleared_ready.is_empty());
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            assert_eq!(gh.seen.len(), script.len() + 2);
            assert!(gh.seen.iter().all(|args| args[1] != "edit"));
        }
    }

    #[test]
    fn closed_ready_skips_rehearsals_and_a_busy_issue_and_reports_edit_failure() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        let issue = IssueRef::new(REPO, 403);
        record_success(&db, &issue, Some(GREEN));
        let listing = issue_list_json(403, &["agent:ready"]);
        for (merge, dry_run) in [(false, false), (true, true)] {
            cfg.merge = merge;
            cfg.dry_run = dry_run;
            let mut gh = ScriptedGh::new(vec![ok("[]")]);
            let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
            assert!(report.cleared_ready.is_empty());
        }
        cfg.dry_run = false;
        let lock = issue_lock::lock_for_run(repo.path(), &issue).unwrap();
        let mut gh = ScriptedGh::new(vec![ok("[]"), ok(&listing)]);
        let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        assert!(report.cleared_ready.is_empty() && report.problems.is_empty());
        drop(lock);
        let mut gh = ScriptedGh::new(vec![
            ok("[]"),
            ok(&listing),
            ok(CLOSED_READY),
            ok(LANDED),
            ok("[]"),
            ok(CLOSED_READY),
            Ok(GhOutput::failed("", "HTTP 403")),
        ]);
        let report = super::advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        assert!(report.cleared_ready.is_empty());
        assert_eq!(report.problems.len(), 1);
        assert!(report.problems[0].detail.contains("HTTP 403"));
    }

    #[test]
    fn public_advance_requires_a_live_snapshot_before_arming() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.remediate = true;
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);
        let pass = super::advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
        assert!(pass.advanced[0].remediation.is_none());
        assert!(remediate::get_remediation(&db, &issue()).unwrap().is_none());
        assert_eq!(
            pass.advanced[0].merge.as_ref().unwrap().outcome.hold(),
            Some(&merge::MergeHold::MissingEvidence)
        );
    }

    #[test]
    fn public_advance_requires_configuration_even_with_a_pass() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);
        let pass = super::advance_pass(
            &db,
            &mut gh,
            &mut StubReviewer::passing(),
            &config(roots.path(), repo.path()),
        )
        .unwrap();
        assert_eq!(
            pass.advanced[0].merge.as_ref().unwrap().outcome.hold(),
            Some(&merge::MergeHold::MissingEvidence)
        );
        assert_eq!(gh.seen.len(), 3);
    }

    #[test]
    fn without_the_merge_flag_every_merge_is_rehearsed() {
        // Merge is the only irreversible action in the subsystem. Rung 9's
        // precedent: a switch deciding whether a new kind of irreversible
        // action happens at all is the operator's explicit choice.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
        ]);
        let mut reviewer = StubReviewer::passing();

        let report = advance_pass(
            &db,
            &mut gh,
            &mut reviewer,
            &config(roots.path(), repo.path()),
        )
        .unwrap();

        assert!(!report.merge_enabled);
        assert_eq!(reviewer.calls, 1, "reviewing is not gated on --merge");
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv.contains(&"merge".to_string())),
            "no `gh pr merge` was run: {:?}",
            gh.seen
        );
        let advanced = &report.advanced[0];
        assert!(matches!(
            advanced.merge.as_ref().unwrap().outcome,
            merge::MergeOutcome::WouldMerge { .. }
        ));
        assert!(advanced.cleanup.is_none(), "a rehearsal cleans nothing up");
    }

    #[test]
    fn a_dry_run_spends_nothing_and_reviews_nothing() {
        // A review is a paid call and a written drawer. "Change nothing"
        // has to include it.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.dry_run = true;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert!(report.dry_run);
        assert!(report.advanced[0].review.is_none());
        assert!(report.advanced[0].merge.is_none());
    }

    #[test]
    fn a_landed_merge_gives_the_worktree_and_the_slot_back() {
        // The step nothing did before this rung: the spec's "records
        // outcome, cleans worktree".
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        // A dispatch-state drawer left behind by a paused run. It holds a
        // concurrency slot against work that has now landed.
        dispatch_state::upsert_dispatch_state(
            &db,
            &DispatchState {
                implementer: crate::autopilot::implementer::Implementer::Claude,
                native_session_id: None,
                invocation_artifacts: None,
                issue: issue(),
                worktree_path: worktree::worktree_path(roots.path(), &issue())
                    .to_string_lossy()
                    .to_string(),
                ic_session_name: "autopilot-ic-283".into(),
                dispatch_class: "documentation".into(),
                attempt_n: 1,
                state: "paused-daily-budget".into(),
                started_at: "2026-09-03T00:00:00Z".into(),
                session_uuid: "11111111-2222-3333-4444-555555555555".into(),
                turn_n: 1,
                session_claimed: true,
                session_model: None,
                resume_refusals: 0,
                signing_held: false,
            },
        )
        .unwrap();

        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            // Neither classic protection nor a ruleset stands in the way, so
            // rung 6 is permitted to merge.
            unprotected(),
            no_rules(),
            ok("merged"),
            // no other PR is open on the branch
            ok("[]"),
            // clearing the `agent:*` labels: read, then edit
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;

        let report = advance_pass(&db, &mut gh, &mut StubReviewer::passing(), &config).unwrap();
        let advanced = &report.advanced[0];

        let outcome = &advanced.merge.as_ref().unwrap().outcome;
        assert!(outcome.landed(), "the PR must land, got {outcome:?}");

        let cleanup = advanced
            .cleanup
            .as_ref()
            .expect("a landed PR is cleaned up");
        assert!(cleanup.dispatch_state_cleared, "the slot is given back");
        assert!(
            matches!(cleanup.worktree, WorktreeRemoval::Removed { .. }),
            "the worktree is given back, got {:?}",
            cleanup.worktree
        );
        assert!(cleanup.error.is_none(), "{:?}", cleanup.error);
        assert!(
            dispatch_state::get_dispatch_state(&db, &issue())
                .unwrap()
                .is_none(),
            "the concurrency slot a paused run held is released"
        );
        assert!(
            !worktree::worktree_path(roots.path(), &issue()).exists(),
            "the checkout is gone from disk"
        );
    }

    // ── #346: an approval hold resumes on the approval ─────────────────

    /// One issue and its pull request, as [`ProtectedGitHub`] keeps them.
    struct FakeIssue {
        labels: Vec<String>,
        pr_number: u64,
        review_decision: String,
        merged: bool,
        comments: usize,
        /// Comments posted on the pull request (#404's round-limit hold).
        pr_comments: usize,
    }

    /// A GitHub that *remembers*: a base branch requiring one approving
    /// review, issues whose labels `gh issue edit` really changes, and a
    /// `gh issue list --label` that really filters on them.
    ///
    /// [`ScriptedGh`] replays a fixed script, so it cannot show the one thing
    /// #346 is about — a label written on one pass deciding whether the issue
    /// is even listed on the next.
    struct ProtectedGitHub {
        issues: std::collections::BTreeMap<u64, FakeIssue>,
        seen: Vec<Vec<String>>,
    }

    impl ProtectedGitHub {
        fn new() -> Self {
            Self {
                issues: std::collections::BTreeMap::new(),
                seen: Vec::new(),
            }
        }

        fn with_issue(mut self, number: u64, pr_number: u64, labels: &[&str]) -> Self {
            self.issues.insert(
                number,
                FakeIssue {
                    labels: labels.iter().map(|l| l.to_string()).collect(),
                    pr_number,
                    review_decision: "REVIEW_REQUIRED".into(),
                    merged: false,
                    comments: 0,
                    pr_comments: 0,
                },
            );
            self
        }

        /// A human approving the pull request on GitHub — and doing nothing
        /// else: no comment, no label.
        fn approve(&mut self, number: u64) {
            self.issues.get_mut(&number).unwrap().review_decision = "APPROVED".into();
        }

        /// A human submitting a "request changes" review on the PR.
        fn request_changes(&mut self, number: u64) {
            self.issues.get_mut(&number).unwrap().review_decision = "CHANGES_REQUESTED".into();
        }

        fn issue(&self, number: u64) -> &FakeIssue {
            &self.issues[&number]
        }

        fn number_arg(args: &[String]) -> u64 {
            args[2].parse().expect("a number in argv[2]")
        }

        fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .map(String::as_str)
        }
    }

    impl GhRunner for ProtectedGitHub {
        fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
            self.seen.push(args.to_vec());
            match (args[0].as_str(), args[1].as_str()) {
                ("issue", "list") => {
                    let label = Self::flag(args, "--label").unwrap();
                    let listed: Vec<String> = self
                        .issues
                        .iter()
                        .filter(|(_, i)| i.labels.iter().any(|l| l.eq_ignore_ascii_case(label)))
                        .map(|(n, i)| {
                            let labels: Vec<&str> = i.labels.iter().map(String::as_str).collect();
                            let one = issue_list_json(*n, &labels);
                            one[1..one.len() - 1].to_string()
                        })
                        .collect();
                    ok(&format!("[{}]", listed.join(",")))
                }
                ("pr", "list") => {
                    let head = Self::flag(args, "--head").unwrap();
                    let open = Self::flag(args, "--state") == Some("open");
                    let found = self
                        .issues
                        .iter()
                        .find(|(n, _)| worktree::branch_name(&IssueRef::new(REPO, **n)) == head)
                        .map(|(_, i)| i);
                    match found {
                        Some(i) if !(open && i.merged) => ok(&format!(
                            r#"[{{"number":{},"headRefName":"{head}","headRefOid":"{GREEN}","baseRefName":"main","isDraft":false,"url":"u"}}]"#,
                            i.pr_number
                        )),
                        _ => ok("[]"),
                    }
                }
                ("pr", "view") => {
                    let pr = Self::number_arg(args);
                    let i = self.issues.values().find(|i| i.pr_number == pr).unwrap();
                    ok(&format!(
                        r#"{{"number":{pr},"state":"{}","isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"{}","baseRefName":"main","headRefName":"h","headRefOid":"{GREEN}","reviewDecision":"{}"}}"#,
                        if i.merged { "MERGED" } else { "OPEN" },
                        // What GitHub really reports for a PR missing only
                        // its required approval.
                        if i.review_decision == "APPROVED" {
                            "CLEAN"
                        } else {
                            "BLOCKED"
                        },
                        i.review_decision
                    ))
                }
                ("pr", "merge") => {
                    let pr = Self::number_arg(args);
                    let i = self
                        .issues
                        .values_mut()
                        .find(|i| i.pr_number == pr)
                        .unwrap();
                    assert_eq!(
                        i.review_decision, "APPROVED",
                        "GitHub refuses a merge the protection rule has not been satisfied for"
                    );
                    i.merged = true;
                    ok("merged")
                }
                ("issue", "view") => {
                    let i = self.issue(Self::number_arg(args));
                    let labels: Vec<String> = i
                        .labels
                        .iter()
                        .map(|l| format!(r#"{{"name":"{l}"}}"#))
                        .collect();
                    ok(&format!(r#"{{"labels":[{}]}}"#, labels.join(",")))
                }
                ("issue", "edit") => {
                    let n = Self::number_arg(args);
                    let i = self.issues.get_mut(&n).unwrap();
                    for pair in args.windows(2) {
                        match pair[0].as_str() {
                            "--add-label" => i.labels.push(pair[1].clone()),
                            "--remove-label" => i.labels.retain(|l| l != &pair[1]),
                            _ => {}
                        }
                    }
                    ok("")
                }
                ("issue", "comment") => {
                    let n = Self::number_arg(args);
                    self.issues.get_mut(&n).unwrap().comments += 1;
                    ok("")
                }
                ("pr", "comment") => {
                    let pr = Self::number_arg(args);
                    self.issues
                        .values_mut()
                        .find(|i| i.pr_number == pr)
                        .unwrap()
                        .pr_comments += 1;
                    ok("")
                }
                ("label", "create") => ok(""),
                ("api", path) if path.ends_with("/protection") => ok(
                    r#"{"required_pull_request_reviews":{"required_approving_review_count":1},"enforce_admins":{"enabled":true}}"#,
                ),
                other => panic!("ProtectedGitHub was not expecting {other:?}: {args:?}"),
            }
        }
    }

    #[test]
    fn approving_a_held_pull_request_is_all_a_human_has_to_do_for_it_to_merge() {
        // #346. A protected branch holds every auto-merge candidate nobody
        // has approved yet at `HumanApprovalRequired` on its first pass — that is the commonest
        // hold there is. The recovery the hold describes is "a human
        // approves, and the next pass merges it". That recovery used to be
        // fiction: the hold moved the issue to `agent:blocked`, `advance`
        // lists only `agent:ready`, and an approval is not the comment
        // `agent:blocked` resumes on — so the approved PR sat there until a
        // human edited labels by hand.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        let mut github =
            ProtectedGitHub::new().with_issue(283, 322, &["agent:ready", "risk:documentation"]);

        // Pass 1: reviewed, passed, and held on the missing approval.
        let first = advance_pass(&db, &mut github, &mut StubReviewer::passing(), &config).unwrap();
        let held = first.advanced[0].merge.as_ref().expect("the merge ran");
        assert!(
            matches!(
                held.outcome.hold(),
                Some(merge::MergeHold::HumanApprovalRequired { .. })
            ),
            "got {:?}",
            held.outcome
        );
        assert!(
            held.commented,
            "the human is told what the PR is waiting on"
        );
        assert_eq!(github.issue(283).comments, 1);

        // Pass 2, nobody has approved yet: still held, and nothing new said.
        let waiting = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(
            waiting.advanced.len(),
            1,
            "an issue waiting on an approval must stay in the pass, skipped: {:?}",
            waiting.skipped
        );
        assert_eq!(
            github.issue(283).comments,
            1,
            "the same hold is not re-posted"
        );

        // The human approves the pull request. Nothing else: no comment, no
        // label edit.
        github.approve(283);

        // Pass 3 merges it. No review is bought — the head has not moved.
        let after = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(
            after.advanced.len(),
            1,
            "the approved issue must be picked up, skipped: {:?}",
            after.skipped
        );
        let merged = after.advanced[0].merge.as_ref().unwrap();
        assert!(merged.outcome.merged(), "got {:?}", merged.outcome);
        assert!(github.issue(283).merged);
        assert!(
            github
                .issue(283)
                .labels
                .iter()
                .all(|l| !l.starts_with("agent:")),
            "a merged issue leaves every queue: {:?}",
            github.issue(283).labels
        );
        assert!(
            after.advanced[0].cleanup.is_some(),
            "and the worktree is given back"
        );
    }

    #[test]
    fn a_pull_request_waiting_on_an_approval_does_not_spend_the_burst_limit() {
        // The cost of #346's fix, paid for here. Keeping a held issue in the
        // listing means it is re-read on every pass until somebody approves —
        // which may be days. That re-read buys no review, posts nothing and
        // records nothing; charged against the limit, three such PRs would
        // fill every pass and starve every green PR behind them (rung 10's
        // lesson 52).
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.max_advances_per_pass = 1;

        record_success(&db, &issue(), Some(GREEN));
        reviewed_at(&db, &issue(), 322, GREEN);
        let mut github =
            ProtectedGitHub::new().with_issue(283, 322, &["agent:ready", "risk:documentation"]);
        let first = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        assert!(
            first.advanced[0].merge.as_ref().unwrap().commented,
            "the first hold is new, is commented on, and is charged"
        );

        // A second green PR arrives, already approved, behind the waiting one.
        let second = IssueRef::new(REPO, 284);
        record_success(&db, &second, Some(GREEN));
        reviewed_at(&db, &second, 323, GREEN);
        github = {
            let mut g = github.with_issue(284, 323, &["agent:ready", "risk:documentation"]);
            g.approve(284);
            g
        };

        let report = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(
            report.advanced.len(),
            2,
            "both issues are reached, skipped: {:?}",
            report.skipped
        );
        let waiting = report
            .advanced
            .iter()
            .find(|a| a.issue == issue())
            .and_then(|a| a.merge.as_ref())
            .expect("the waiting issue was re-read");
        assert!(
            waiting
                .outcome
                .hold()
                .is_some_and(merge::MergeHold::awaits_approval)
                && !waiting.record_appended
                && !waiting.commented,
            "an unchanged approval hold: {waiting:?}"
        );
        assert!(
            report
                .skipped
                .iter()
                .all(|s| !matches!(s.reason, SkipReason::PassLimitReached { .. })),
            "re-reading an unchanged approval hold took no step: {:?}",
            report.skipped
        );
        assert!(github.issue(284).merged, "the PR behind it still merges");
        assert!(!github.issue(283).merged);
    }

    #[test]
    fn a_human_requesting_changes_is_handed_back_rather_than_waited_on() {
        // `CHANGES_REQUESTED` is a human objecting, not an approval pending.
        // Nothing in Autopilot makes the change they asked for, so the issue
        // goes to `agent:blocked` like any other hold — told so in a fresh
        // comment, and charged, because the hold changed.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.max_advances_per_pass = 1;

        record_success(&db, &issue(), Some(GREEN));
        reviewed_at(&db, &issue(), 322, GREEN);
        let mut github =
            ProtectedGitHub::new().with_issue(283, 322, &["agent:ready", "risk:documentation"]);
        advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(github.issue(283).comments, 1);

        github.request_changes(283);
        let second = IssueRef::new(REPO, 284);
        record_success(&db, &second, Some(GREEN));
        reviewed_at(&db, &second, 323, GREEN);
        github = {
            let mut g = github.with_issue(284, 323, &["agent:ready", "risk:documentation"]);
            g.approve(284);
            g
        };

        let report = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        let held = report.advanced[0].merge.as_ref().unwrap();
        assert!(
            matches!(
                held.outcome.hold(),
                Some(merge::MergeHold::HumanApprovalRequired { review_decision, .. })
                    if review_decision == "CHANGES_REQUESTED"
            ),
            "got {:?}",
            held.outcome
        );
        assert_eq!(
            github.issue(283).comments,
            2,
            "a changed hold is new information"
        );
        assert!(
            github
                .issue(283)
                .labels
                .iter()
                .any(|l| l == "agent:blocked")
                && !github.issue(283).labels.iter().any(|l| l == "agent:ready"),
            "handed back to a human: {:?}",
            github.issue(283).labels
        );
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.issue == second
                    && matches!(s.reason, SkipReason::PassLimitReached { .. })),
            "a changed hold is a step and spends the limit: {:?}",
            report.skipped
        );

        // A human puts `agent:ready` back without withdrawing the objection.
        // The hold is a repeat — nothing new to say — but it still writes
        // `agent:blocked` to GitHub, so it is not the free re-read an
        // approval hold is, and it is still charged.
        {
            let labels = &mut github.issues.get_mut(&283).unwrap().labels;
            labels.retain(|l| l != "agent:blocked");
            labels.push("agent:ready".into());
        }
        let again = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &config).unwrap();
        let repeat = again.advanced[0].merge.as_ref().unwrap();
        assert!(!repeat.record_appended && !repeat.commented, "{repeat:?}");
        assert!(
            github
                .issue(283)
                .labels
                .iter()
                .any(|l| l == "agent:blocked"),
            "re-blocked: {:?}",
            github.issue(283).labels
        );
        assert!(
            again
                .skipped
                .iter()
                .any(|s| s.issue == second
                    && matches!(s.reason, SkipReason::PassLimitReached { .. })),
            "a re-block is a GitHub write and is charged: {:?}",
            again.skipped
        );
    }

    // ── rung 11: the red path ───────────────────────────────────────────

    /// A reviewer that asks for changes, with a reason.
    fn needs_changes() -> StubReviewer {
        StubReviewer {
            calls: 0,
            outcome: ReviewOutcome {
                verdict: Some(ReviewVerdict::NeedsChanges),
                risk_class: Some(RiskClass::Documentation),
                reason: Some("the retry loop is unbounded".to_string()),
                follow_up: None,
                total_cost_usd: None,
                token_usage: None,
                timed_out: false,
                process_success: true,
            },
        }
    }

    #[test]
    fn a_needs_changes_verdict_arms_a_re_dispatch_instead_of_blocking_the_issue() {
        // Rung 11's central path, and the reason the merge below it must be
        // rehearsed: rung 6's real `NeedsChanges` hold sets `agent:blocked`,
        // which strips `agent:ready` and drops the issue out of the Lead's
        // listing — so the re-dispatch just armed would never be dispatched.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.remediate = true;

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &config).unwrap();
        let advanced = &report.advanced[0];

        assert!(
            matches!(
                advanced.remediation,
                Some(ArmOutcome::Armed {
                    pr_number: 322,
                    has_findings: true,
                    ..
                })
            ),
            "got {:?}",
            advanced.remediation
        );
        assert!(
            matches!(
                advanced.merge.as_ref().unwrap().outcome,
                MergeOutcome::Held(_)
            ),
            "the PR is still not merged with an unresolved finding"
        );
        let execution = advanced.merge.as_ref().unwrap();
        assert!(
            execution.label_plan.is_none() && !execution.commented,
            "an armed remediation forces the rehearsal: `agent:ready` survives \
and no `agent:blocked` comment is posted, or the Lead never sees the issue again"
        );

        // And the findings actually reached storage, where the next dispatch
        // reads them from.
        let armed = remediate::active_remediation(&db, &issue())
            .unwrap()
            .unwrap();
        assert_eq!(
            armed.findings.as_deref(),
            Some("the retry loop is unbounded")
        );
        assert_eq!(armed.head_sha, GREEN);
    }

    #[test]
    fn without_remediate_a_needs_changes_verdict_is_held_for_a_human() {
        // Rung 10's behaviour, byte for byte. Lesson 43: a new optional
        // feature must not change the configuration that predates it.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &config).unwrap();
        let advanced = &report.advanced[0];
        assert_eq!(advanced.remediation, None);
        let execution = advanced.merge.as_ref().unwrap();
        assert!(
            execution.label_plan.is_some() && execution.commented,
            "without --remediate the hold runs for real, exactly as rung 10 shipped it"
        );
        assert_eq!(remediate::get_remediation(&db, &issue()).unwrap(), None);
    }

    #[test]
    fn a_success_on_its_last_attempt_is_still_remediated_not_handed_over() {
        // Issue #344. The original work succeeded on attempt 5 of 5, and a
        // remediation's budget is its own rather than what the success left
        // over — so a `needs_changes` here arms a re-dispatch instead of
        // going straight to the human hold.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        lineage::record_attempt(
            &db,
            &lineage::AttemptRecord {
                issue: issue(),
                attempt_n: 5,
                approach: "went green".into(),
                verdict: AttemptOutcome::Success,
                why_failed: None,
                commit_sha: Some(GREEN.to_string()),
            },
        )
        .unwrap();
        lineage::upsert_issue_status(
            &db,
            &IssueStatus {
                issue: issue(),
                best_verdict: Some(AttemptOutcome::Success),
                best_commit_sha: Some(GREEN.to_string()),
                cumulative_attempt_n: 5,
            },
        )
        .unwrap();
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.remediate = true;
        config.attempt_cap = 5;

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &config).unwrap();
        let advanced = &report.advanced[0];
        assert!(
            matches!(advanced.remediation, Some(ArmOutcome::Armed { .. })),
            "got {:?}",
            advanced.remediation
        );
        let execution = advanced.merge.as_ref().unwrap();
        assert!(
            execution.label_plan.is_none() && !execution.commented,
            "a remediation in force rehearses the merge; the hold is for exhaustion"
        );
        assert!(remediate::active_remediation(&db, &issue())
            .unwrap()
            .is_some());
    }

    #[test]
    fn the_cap_is_reached_while_a_remediation_is_still_in_force_and_the_human_is_told() {
        // The ordinary way an unproductive remediation ends, and the one the
        // record itself can hide. The remediation has spent its own cap, so nothing
        // will re-dispatch it — but its remediation record is still *active*
        // (no newer success has landed), so a `remediation_in_force` derived
        // from `active_remediation` alone would rehearse the merge for ever
        // and rung 6's hold would never comment or label. `CapReached` is not
        // `in_force`, and that is what keeps the human reachable.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        lineage::record_attempt(
            &db,
            &lineage::AttemptRecord {
                issue: issue(),
                attempt_n: 1,
                approach: "went green".into(),
                verdict: AttemptOutcome::Success,
                why_failed: None,
                commit_sha: Some(GREEN.to_string()),
            },
        )
        .unwrap();
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        remediate::arm_remediation(
            &db,
            &ArmRequest {
                issue: &issue(),
                pr_number: 322,
                head_sha: GREEN,
                findings: Some("the retry loop is unbounded"),
                attempt_cap: 5,
                max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            },
        )
        .unwrap();
        // Green at attempt 1, the remediation dispatches spent its own cap of
        // five and never fixed it. Same commit, so the remediation is still
        // in force.
        lineage::upsert_issue_status(
            &db,
            &IssueStatus {
                issue: issue(),
                best_verdict: Some(AttemptOutcome::Success),
                best_commit_sha: Some(GREEN.to_string()),
                cumulative_attempt_n: 6,
            },
        )
        .unwrap();
        assert!(
            remediate::active_remediation(&db, &issue())
                .unwrap()
                .is_some(),
            "test setup: the record must still be active, or this proves nothing"
        );

        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.remediate = true;
        config.attempt_cap = 5;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        let advanced = &report.advanced[0];
        assert!(
            matches!(advanced.remediation, Some(ArmOutcome::CapReached { .. })),
            "got {:?}",
            advanced.remediation
        );
        assert!(
            advanced.merge.as_ref().unwrap().commented,
            "an exhausted issue reaches rung 6's real hold even with an active \
remediation record — otherwise the PR sits open and nobody is ever told"
        );
    }

    #[test]
    fn a_new_head_after_the_remediation_is_spent_still_reaches_the_human() {
        // A remediation that spent its own cap at one commit, then a
        // `needs_changes` about a *new* head (a failing dispatch still pushed
        // it). The new round is not a new budget (#344): `arm_remediation`
        // answers `CapReached` without writing a record, so the merge runs for
        // real and rung 6's hold tells a human, rather than a fresh cap being
        // armed for every pushed commit.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        lineage::record_attempt(
            &db,
            &lineage::AttemptRecord {
                issue: issue(),
                attempt_n: 1,
                approach: "went green".into(),
                verdict: AttemptOutcome::Success,
                why_failed: None,
                commit_sha: Some(GREEN.to_string()),
            },
        )
        .unwrap();
        remediate::arm_remediation(
            &db,
            &ArmRequest {
                issue: &issue(),
                pr_number: 322,
                head_sha: GREEN,
                findings: Some("the retry loop is unbounded"),
                attempt_cap: 5,
                max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            },
        )
        .unwrap();
        // Five failed remediation dispatches since the success at attempt 1;
        // the last of them pushed MOVED, which a reviewer then objected to.
        lineage::upsert_issue_status(
            &db,
            &IssueStatus {
                issue: issue(),
                best_verdict: Some(AttemptOutcome::Success),
                best_commit_sha: Some(GREEN.to_string()),
                cumulative_attempt_n: 6,
            },
        )
        .unwrap();
        reviewed_at_needing_changes(&db, &issue(), 322, MOVED);

        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, MOVED)),
            ok(&pr_view_json(MOVED)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.remediate = true;
        config.attempt_cap = 5;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        let advanced = &report.advanced[0];
        assert!(
            matches!(
                advanced.remediation,
                Some(ArmOutcome::CapReached {
                    attempts_charged: 5,
                    attempt_cap: 5,
                    ..
                })
            ),
            "got {:?}",
            advanced.remediation
        );
        assert!(
            advanced.merge.as_ref().unwrap().commented,
            "the spent remediation reaches rung 6's real hold"
        );
        assert_eq!(
            remediate::get_remediation(&db, &issue())
                .unwrap()
                .unwrap()
                .head_sha,
            GREEN,
            "no record is armed for the new head"
        );
    }

    #[test]
    fn a_needs_changes_about_a_commit_that_is_no_longer_the_head_arms_nothing() {
        // A verdict objects to the commit it read, and this is the case where
        // that matters: two `needs_changes` reviews, then a force-push back
        // to the earlier commit. The head is at GREEN, which review 1 did
        // read — but the *latest* review is about MOVED, which is no longer
        // there. Arming from it would hand the IC findings about a diff that
        // does not exist on the branch.
        //
        // The latest review is the one consulted, not the latest matching
        // one: rung 6's rule, for its reason — looking further back to find a
        // review that fits is how a re-review's verdict gets ignored.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        reviewed_at_needing_changes(&db, &issue(), 322, MOVED);

        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.remediate = true;

        // Since #348, `next_step` reads the latest review only, so the
        // earlier GREEN review no longer satisfies it and this pass pays
        // for a fresh review of GREEN (a passing stub here). What this test
        // pins is unchanged: the MOVED findings themselves arm nothing.
        let report = advance_pass(&db, &mut gh, &mut StubReviewer::passing(), &config).unwrap();
        assert_eq!(
            report.advanced[0].remediation, None,
            "findings about a commit that is not the head must not arm a fix"
        );
        assert_eq!(remediate::get_remediation(&db, &issue()).unwrap(), None);
    }

    #[test]
    fn a_passing_review_at_the_head_arms_nothing() {
        // The complement: only `needs_changes` opens the red path.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, MOVED);
        reviewed_at(&db, &issue(), 322, GREEN);

        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.remediate = true;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(report.advanced[0].remediation, None);
    }

    #[test]
    fn a_dry_run_arms_nothing() {
        // `--dry-run` means "read everything, change nothing", and an armed
        // remediation is a change that costs money on the next tick.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at(&db, &issue(), 322, GREEN);
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.remediate = true;
        config.dry_run = true;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert!(!report.remediate_enabled);
        assert_eq!(remediate::get_remediation(&db, &issue()).unwrap(), None);
    }

    #[test]
    fn a_second_pass_over_an_armed_issue_reports_it_and_rewrites_nothing() {
        // Idempotence keyed on (pr, commit), including the failure outcomes:
        // a remediation that was armed and dispatched and did not work is the
        // same remediation, not a new one. Rewriting it would reset the
        // delivery depth and make "has this been dispatched?" unanswerable.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        let (repo, roots) = checkout_with_worktree();

        let mut config = config(roots.path(), repo.path());
        config.remediate = true;

        let script = || {
            ScriptedGh::new(vec![
                ok(&issue_list_json(
                    283,
                    &["agent:ready", "risk:documentation"],
                )),
                ok(&pr_list_json(322, GREEN)),
                ok(&pr_view_json(GREEN)),
            ])
        };

        let first = advance_pass(&db, &mut script(), &mut ForbiddenReviewer, &config).unwrap();
        assert!(matches!(
            first.advanced[0].remediation,
            Some(ArmOutcome::Armed { .. })
        ));

        let second = advance_pass(&db, &mut script(), &mut ForbiddenReviewer, &config).unwrap();
        assert!(
            matches!(
                second.advanced[0].remediation,
                Some(ArmOutcome::AlreadyArmed {
                    dispatches_since: 0,
                    ..
                })
            ),
            "got {:?}",
            second.advanced[0].remediation
        );
    }

    #[test]
    fn a_superseded_remediation_stops_rehearsing_and_reaches_the_human_hold() {
        // `ArmOutcome::AlreadyArmed` and `active_remediation` answer different
        // questions, and this is the state where they disagree: the IC
        // committed locally and never pushed, so `best_commit_sha` moved to
        // MOVED while the PR's head stayed at GREEN, where the reviewer left
        // it. The Lead reads `active_remediation`, sees a newer success, and
        // defers `AlreadySucceeded` — nothing will ever re-dispatch this
        // issue. Rehearsing the merge on `AlreadyArmed` alone would then hold
        // the PR open, un-commented and unlabelled, on every pass for ever,
        // and `took_a_step` would charge nothing for the repetition.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        remediate::arm_remediation(
            &db,
            &ArmRequest {
                issue: &issue(),
                pr_number: 322,
                head_sha: GREEN,
                findings: Some("the retry loop is unbounded"),
                attempt_cap: DEFAULT_ATTEMPT_CAP,
                max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            },
        )
        .unwrap();
        // The IC's fix never reached the remote: a newer success, the same PR
        // head.
        record_success(&db, &issue(), Some(MOVED));
        assert_eq!(
            remediate::active_remediation(&db, &issue()).unwrap(),
            None,
            "test setup: the remediation must already be superseded"
        );

        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        config.remediate = true;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        let execution = report.advanced[0].merge.as_ref().unwrap();
        assert!(
            execution.commented,
            "a remediation nothing will dispatch must fall through to the real \
hold, or the PR is stranded with nobody told"
        );
    }

    const TWO_READY: &str = r#"[{"number":283,"title":"a","body":"b","labels":[{"name":"agent:ready"},{"name":"risk:documentation"}],"updatedAt":"2026-09-03T00:00:00Z"},{"number":284,"title":"a","body":"b","labels":[{"name":"agent:ready"},{"name":"risk:documentation"}],"updatedAt":"2026-09-03T00:00:00Z"}]"#;

    #[test]
    fn an_already_armed_remediation_does_not_spend_the_burst_limit() {
        // Rung 10's lesson 52 in its transient form. An IC can take several
        // dispatches to push a fix; while it does, the issue is re-reported
        // on every pass with no review bought and no merge written. Charging
        // those reports against the limit would let three remediating issues
        // fill every pass and starve the green PRs behind them.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.remediate = true;
        config.max_advances_per_pass = 1;

        // Issue 283 is mid-remediation; issue 284 is green and ready to merge.
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        remediate::arm_remediation(
            &db,
            &remediate::ArmRequest {
                issue: &issue(),
                pr_number: 322,
                head_sha: GREEN,
                findings: Some("the retry loop is unbounded"),
                attempt_cap: config.attempt_cap,
                max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            },
        )
        .unwrap();

        let second = IssueRef::new(REPO, 284);
        record_success(&db, &second, Some(GREEN));
        reviewed_at(&db, &second, 323, GREEN);

        let mut gh = ScriptedGh::new(vec![
            ok(TWO_READY),
            // 283: already armed, nothing bought.
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            // 284 still gets its turn.
            ok(&pr_list_json(323, GREEN)),
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
        ]);

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert!(
            matches!(
                report.advanced[0].remediation,
                Some(ArmOutcome::AlreadyArmed { .. })
            ),
            "got {:?}",
            report.advanced[0].remediation
        );
        assert_eq!(
            report.advanced.len(),
            2,
            "the green PR behind the remediating issue must still be reached, \
skipped: {:?}",
            report.skipped
        );
        assert!(
            report
                .skipped
                .iter()
                .all(|s| !matches!(s.reason, SkipReason::PassLimitReached { .. })),
            "nothing was deferred on the burst limit: {:?}",
            report.skipped
        );
    }

    fn pr_comments(gh: &ScriptedGh) -> Vec<&Vec<String>> {
        gh.seen
            .iter()
            .filter(|argv| argv.first().map(String::as_str) == Some("pr"))
            .filter(|argv| argv.get(1).map(String::as_str) == Some("comment"))
            .collect()
    }

    /// The rehearsal-merge reads a pass makes after its review, generously:
    /// `ScriptedGh` does not require every response to be consumed.
    fn rehearsal_reads() -> Vec<Result<GhOutput, MemoryError>> {
        vec![
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
        ]
    }

    #[test]
    fn a_non_empty_follow_up_is_posted_as_exactly_one_pr_comment() {
        // #403: non-blocking findings reach a person, once, as a comment on
        // the PR — and open no issue.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let config = config(roots.path(), repo.path());
        let mut reviewer = StubReviewer::passing();
        reviewer.outcome.follow_up = Some("rename `x` in foo.rs; same in bar.rs".into());

        let mut responses = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            // the follow-up comment
            ok(""),
        ];
        responses.extend(rehearsal_reads());
        let mut gh = ScriptedGh::new(responses);
        let report = advance_pass(&db, &mut gh, &mut reviewer, &config).unwrap();

        assert_eq!(reviewer.calls, 1);
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
        let argv = comments[0];
        assert_eq!(argv[2], "322");
        assert_eq!(argv[3..5], ["--repo".to_string(), REPO.to_string()]);
        assert_eq!(argv[5], "--body");
        assert!(argv[6].contains("rename `x` in foo.rs; same in bar.rs"));
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv.first().map(String::as_str) == Some("issue")
                    && argv.get(1).map(String::as_str) == Some("create")),
            "a follow-up opens no issue"
        );
        let review = report.advanced[0].review.as_ref().unwrap();
        assert_eq!(
            review.follow_up_comment,
            Some(review::FollowUpComment::Posted)
        );

        // Recorded as posted (#408), so the next pass — which does not
        // review this head again — does not post it a second time.
        assert!(
            review::follow_up_posted(&db, review.record_drawer_id.as_deref().unwrap()).unwrap()
        );
        let mut responses = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
        ];
        responses.extend(rehearsal_reads());
        let mut gh = ScriptedGh::new(responses);
        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(report.advanced[0].follow_up_retries.is_empty());
    }

    #[test]
    fn no_follow_up_and_a_failed_post_are_both_handled_without_stopping_the_pass() {
        // Without a follow-up nothing is posted.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let mut responses = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
        ];
        responses.extend(rehearsal_reads());
        let mut gh = ScriptedGh::new(responses);
        let report = advance_pass(&db, &mut gh, &mut StubReviewer::passing(), &cfg).unwrap();
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert_eq!(
            report.advanced[0]
                .review
                .as_ref()
                .unwrap()
                .follow_up_comment,
            None
        );

        // A failed post is reported, and the merge step still runs.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let mut reviewer = StubReviewer::passing();
        reviewer.outcome.follow_up = Some("rename x".into());
        let mut responses = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ran_and_failed("HTTP 403"),
        ];
        responses.extend(rehearsal_reads());
        let mut gh = ScriptedGh::new(responses);
        let report = advance_pass(&db, &mut gh, &mut reviewer, &cfg).unwrap();
        let advanced = &report.advanced[0];
        assert!(matches!(
            advanced.review.as_ref().unwrap().follow_up_comment,
            Some(review::FollowUpComment::Failed { .. })
        ));
        assert!(
            advanced.merge.is_some(),
            "the pass carried on to the merge step"
        );
    }

    /// One pass over the one issue with its PR open at `GREEN`, with
    /// `after_the_listing` scripted between the listings and the rehearsal
    /// reads.
    fn pass_with(
        db: &Database,
        reviewer: &mut dyn ReviewRunner,
        cfg: &AdvanceConfig,
        after_the_listing: Vec<Result<GhOutput, MemoryError>>,
    ) -> (AdvanceReport, ScriptedGh) {
        let mut responses = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
        ];
        responses.extend(after_the_listing);
        responses.extend(rehearsal_reads());
        let mut gh = ScriptedGh::new(responses);
        let report = advance_pass(db, &mut gh, reviewer, cfg).unwrap();
        (report, gh)
    }

    #[test]
    fn a_review_that_did_not_judge_posts_no_follow_up() {
        // A follow-up is posted only for a judged review (#350): a reviewer
        // whose process failed, or that returned no verdict, judged
        // nothing, and its text is not a finding to put in front of a
        // person.
        for (what, process_success, verdict) in [
            ("a failed process", false, Some(ReviewVerdict::Pass)),
            ("no verdict", true, None),
        ] {
            let db = approved_db();
            record_success(&db, &issue(), Some(GREEN));
            let (repo, roots) = checkout_with_worktree();
            let cfg = config(roots.path(), repo.path());
            let mut reviewer = StubReviewer::passing();
            reviewer.outcome.follow_up = Some("rename x".into());
            reviewer.outcome.process_success = process_success;
            reviewer.outcome.verdict = verdict;

            // A spare response, so a comment that should not be posted
            // fails the assertion below rather than the script.
            let (report, gh) = pass_with(&db, &mut reviewer, &cfg, vec![ok("")]);
            assert_eq!(reviewer.calls, 1, "{what}");
            assert!(pr_comments(&gh).is_empty(), "{what}: {:?}", gh.seen);
            let review = report.advanced[0].review.as_ref().unwrap();
            assert_eq!(review.follow_up_comment, None, "{what}");
            assert_eq!(
                review.outcome.follow_up.as_deref(),
                Some("rename x"),
                "{what}: the text is still reported"
            );
        }
    }

    #[test]
    fn a_needs_changes_review_with_a_follow_up_posts_it_and_is_still_remediated() {
        // The follow-up never changes what happens to the verdict: the
        // comment is posted, and the re-dispatch is armed as it would be
        // without one.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        cfg.remediate = true;
        let mut reviewer = needs_changes();
        reviewer.outcome.follow_up = Some("rename x in foo.rs".into());

        let (report, gh) = pass_with(&db, &mut reviewer, &cfg, vec![ok("")]);
        let advanced = &report.advanced[0];
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
        assert!(comments[0][6].contains("rename x in foo.rs"));
        assert!(
            !comments[0][6].contains("the retry loop is unbounded"),
            "the blocking finding is not part of the follow-up comment"
        );
        assert_eq!(
            advanced.review.as_ref().unwrap().follow_up_comment,
            Some(review::FollowUpComment::Posted)
        );
        assert!(
            matches!(
                advanced.remediation,
                Some(ArmOutcome::Armed {
                    pr_number: 322,
                    has_findings: true,
                    ..
                })
            ),
            "got {:?}",
            advanced.remediation
        );
        let armed = remediate::active_remediation(&db, &issue())
            .unwrap()
            .unwrap();
        assert_eq!(
            armed.findings.as_deref(),
            Some("the retry loop is unbounded"),
            "the follow-up is not a remediation finding"
        );
    }

    #[test]
    fn a_follow_up_is_scrubbed_in_the_comment_and_in_the_report() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        // Built at runtime, as `scrub`'s own tests build theirs.
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let mut reviewer = StubReviewer::passing();
        reviewer.outcome.follow_up = Some(format!("rename x; the fixture holds {token}"));
        reviewer.outcome.reason = Some(format!("fine; {token}"));

        let (report, gh) = pass_with(&db, &mut reviewer, &cfg, vec![ok("")]);
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
        assert!(
            comments[0][6].contains("rename x; the fixture holds [REDACTED]"),
            "{}",
            comments[0][6]
        );
        assert!(
            !comments[0][6].contains(&token),
            "the comment is unscrubbed"
        );
        let review = report.advanced[0].review.as_ref().unwrap();
        assert_eq!(
            review.outcome.follow_up.as_deref(),
            Some("rename x; the fixture holds [REDACTED]")
        );
        assert_eq!(review.outcome.reason.as_deref(), Some("fine; [REDACTED]"));
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains(&token), "the report is unscrubbed: {json}");
    }

    #[test]
    fn a_follow_up_cut_before_it_is_posted_says_so_in_the_comment() {
        // The review bounds the follow-up to the lineage field size before
        // the comment is rendered, so the comment's own bound never sees
        // the cut: the review says it happened.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let mut reviewer = StubReviewer::passing();
        reviewer.outcome.follow_up = Some("z".repeat(lineage::MAX_LINEAGE_FIELD_CHARS + 1));

        let (report, gh) = pass_with(&db, &mut reviewer, &cfg, vec![ok("")]);
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
        assert!(
            comments[0][6].ends_with("z\n```\n\n(The follow-up was cut to 4000 characters.)\n"),
            "the cut is not marked"
        );
        let review = report.advanced[0].review.as_ref().unwrap();
        assert!(review.follow_up_truncated);
        assert_eq!(
            serde_json::to_value(review).unwrap()["follow_up_truncated"],
            true
        );

        // One that fits is posted without the line, and the report has no
        // such key.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let mut reviewer = StubReviewer::passing();
        reviewer.outcome.follow_up = Some("z".repeat(lineage::MAX_LINEAGE_FIELD_CHARS));
        let (report, gh) = pass_with(&db, &mut reviewer, &cfg, vec![ok("")]);
        assert!(pr_comments(&gh)[0][6].ends_with("z\n```\n"));
        let review = report.advanced[0].review.as_ref().unwrap();
        assert!(serde_json::to_value(review)
            .unwrap()
            .get("follow_up_truncated")
            .is_none());
    }

    #[test]
    fn a_failed_follow_up_post_is_scrubbed_and_retried_once_by_the_next_pass() {
        // `gh` can quote what it refused, so the error it leaves in the
        // report is scrubbed. And the post is retried (#408): the next pass
        // does not review this head again, but nothing recorded the
        // follow-up as posted, so it posts it — once.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let mut reviewer = StubReviewer::passing();
        reviewer.outcome.follow_up = Some("rename x".into());

        let ((report, gh), log) = worktree::testing::with_captured_log(|| {
            pass_with(
                &db,
                &mut reviewer,
                &cfg,
                vec![ran_and_failed(&format!(
                    "HTTP 403: bad credentials {token}"
                ))],
            )
        });
        // The warning carries the same scrubbed error the report does.
        assert!(
            log.contains("autopilot could not post a review follow-up"),
            "{log}"
        );
        assert!(
            log.contains("HTTP 403: bad credentials [REDACTED]"),
            "{log}"
        );
        assert!(!log.contains(&token), "the log is unscrubbed");
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        let review = report.advanced[0].review.as_ref().unwrap();
        let Some(review::FollowUpComment::Failed { error }) = &review.follow_up_comment else {
            panic!("not a failed post: {:?}", review.follow_up_comment);
        };
        assert!(
            error.contains("HTTP 403: bad credentials [REDACTED]"),
            "{error}"
        );
        assert!(!error.contains(&token), "the error is unscrubbed: {error}");
        let drawer_id = review.record_drawer_id.clone().unwrap();
        assert!(!review::follow_up_posted(&db, &drawer_id).unwrap());

        // The next pass reviews nothing and posts the same follow-up, as the
        // same comment, on the same PR — after reading the PR again under
        // the lock and finding it still at that head.
        let first_body = pr_comments(&gh)[0][6].clone();
        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, GREEN)), ok("")],
        );
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(comments[0][2], "322");
        assert_eq!(comments[0][6], first_body);
        let advanced = &report.advanced[0];
        assert!(advanced.review.is_none());
        assert_eq!(
            advanced.follow_up_retries,
            [review::FollowUpRetry {
                review_drawer_id: drawer_id.clone(),
                comment: review::FollowUpComment::Posted,
            }]
        );
        assert!(advanced.merge.is_some(), "the pass carried on to the merge");
        assert!(review::follow_up_posted(&db, &drawer_id).unwrap());
        assert_eq!(
            serde_json::to_value(&report).unwrap()["advanced"][0]["follow_up_retries"],
            serde_json::json!([{"review_drawer_id": drawer_id, "comment": {"status": "posted"}}])
        );

        // And never again.
        let (report, gh) = pass_with(&db, &mut ForbiddenReviewer, &cfg, Vec::new());
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(report.advanced[0].follow_up_retries.is_empty());
        assert!(serde_json::to_value(&report).unwrap()["advanced"][0]
            .get("follow_up_retries")
            .is_none());
    }

    /// Record a passing review of PR 322 at `head`, as `advance` did before
    /// it died, or as the standalone `review` command does: with its
    /// follow-up, and no attempt to post it. Returns the review's drawer.
    fn reviewed_with_follow_up(db: &Database, head: &str, follow_up: &str) -> String {
        review::record_review(
            db,
            &review::ReviewRecord {
                issue: issue(),
                pr_number: 322,
                dispatch_class: "documentation".into(),
                head_sha: Some(head.into()),
                base_branch: Some("main".into()),
                outcome: ReviewOutcome {
                    follow_up: Some(follow_up.into()),
                    ..StubReviewer::passing().outcome
                },
                decision: review::MergeDecision::EligibleForMerge {
                    class: RiskClass::Documentation,
                },
                round: None,
            },
        )
        .unwrap()
        .drawer_id
    }

    #[test]
    fn a_review_recorded_with_no_post_attempt_is_posted_by_the_next_pass() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let drawer_id = reviewed_with_follow_up(&db, GREEN, "rename x in foo.rs");

        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, GREEN)), ok("")],
        );
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(comments[0][2], "322");
        assert!(comments[0][6].contains("rename x in foo.rs"));
        assert!(
            comments[0][6].contains(&format!("at `{}`", &GREEN[..12])),
            "the comment names the head: {}",
            comments[0][6]
        );
        assert_eq!(
            report.advanced[0].follow_up_retries,
            [review::FollowUpRetry {
                review_drawer_id: drawer_id.clone(),
                comment: review::FollowUpComment::Posted,
            }]
        );
        assert!(review::follow_up_posted(&db, &drawer_id).unwrap());

        let (report, gh) = pass_with(&db, &mut ForbiddenReviewer, &cfg, Vec::new());
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(report.advanced[0].follow_up_retries.is_empty());
    }

    #[test]
    fn posted_follow_ups_are_reported_and_charged_when_a_receipt_fails() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let first = reviewed_with_follow_up(&db, GREEN, "rename x");
        let second = reviewed_with_follow_up(&db, GREEN, "rename y");
        // Both posts succeed. Recording the second one fails.
        db.with_connection(|conn| {
            conn.execute_batch(&format!(
                "CREATE TRIGGER reject_receipt BEFORE INSERT ON drawers
                 WHEN NEW.source_file LIKE '%follow-up-posted:{second}%'
                 BEGIN SELECT RAISE(ABORT, 'receipt failed'); END;"
            ))?;
            Ok(())
        })
        .unwrap();
        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, GREEN)), ok(""), ok("")],
        );
        assert_eq!(pr_comments(&gh).len(), 2, "seen: {:?}", gh.seen);
        assert!(
            report.problems[0].detail.contains("receipt failed"),
            "{:?}",
            report.problems
        );
        assert_eq!(
            report.advanced[0].follow_up_retries,
            [first, second].map(|review_drawer_id| review::FollowUpRetry {
                review_drawer_id,
                comment: review::FollowUpComment::Posted,
            })
        );
        assert!(took_a_step(&report.advanced[0]));
    }

    #[test]
    fn a_retried_post_that_fails_again_is_reported_and_retried_again() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let drawer_id = reviewed_with_follow_up(&db, GREEN, "rename x");

        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, GREEN)), ran_and_failed("HTTP 502")],
        );
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        let retries = &report.advanced[0].follow_up_retries;
        assert!(
            matches!(
                retries.as_slice(),
                [review::FollowUpRetry {
                    comment: review::FollowUpComment::Failed { error },
                    ..
                }] if error.contains("HTTP 502")
            ),
            "{retries:?}"
        );
        assert!(!review::follow_up_posted(&db, &drawer_id).unwrap());
        assert!(
            report.advanced[0].merge.is_some(),
            "a failed retry does not stop the pass"
        );

        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, GREEN)), ok("")],
        );
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(
            report.advanced[0].follow_up_retries[0].comment,
            review::FollowUpComment::Posted
        );
    }

    #[test]
    fn a_follow_up_about_an_earlier_head_is_not_posted() {
        // Its findings are about a diff the PR no longer is.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        reviewed_with_follow_up(&db, EARLIER, "rename x");
        reviewed_at(&db, &issue(), 322, GREEN);

        let (report, gh) = pass_with(&db, &mut ForbiddenReviewer, &cfg, Vec::new());
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(report.advanced[0].follow_up_retries.is_empty());
    }

    /// The `gh pr list --head` reads a pass made.
    fn pr_listings(gh: &ScriptedGh) -> usize {
        gh.seen
            .iter()
            .filter(|argv| argv.first().map(String::as_str) == Some("pr"))
            .filter(|argv| argv.get(1).map(String::as_str) == Some("list"))
            .count()
    }

    #[test]
    fn an_owed_follow_up_is_not_posted_once_another_controller_moved_the_head() {
        // The listing reads `GREEN` before the issue lock is taken. Between
        // that read and this pass taking the lock, another controller
        // pushes `MOVED` and releases it. The re-read under the lock sees
        // `MOVED`, and the follow-up about `GREEN` is neither posted nor
        // recorded as posted.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let drawer_id = reviewed_with_follow_up(&db, GREEN, "rename x");

        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, MOVED))],
        );
        assert_eq!(pr_listings(&gh), 2, "re-read under the lock: {:?}", gh.seen);
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(report.advanced[0].follow_up_retries.is_empty());
        assert!(!review::follow_up_posted(&db, &drawer_id).unwrap());
    }

    #[test]
    fn an_owed_follow_up_is_not_posted_once_its_pr_is_gone_or_replaced() {
        for (what, relisting) in [
            ("closed", "[]".to_string()),
            ("replaced by another PR", pr_list_json(323, GREEN)),
        ] {
            let db = approved_db();
            record_success(&db, &issue(), Some(GREEN));
            let (repo, roots) = checkout_with_worktree();
            let cfg = config(roots.path(), repo.path());
            let drawer_id = reviewed_with_follow_up(&db, GREEN, "rename x");

            let (report, gh) = pass_with(&db, &mut ForbiddenReviewer, &cfg, vec![ok(&relisting)]);
            assert!(pr_comments(&gh).is_empty(), "{what}: {:?}", gh.seen);
            assert!(report.advanced[0].follow_up_retries.is_empty(), "{what}");
            assert!(
                !review::follow_up_posted(&db, &drawer_id).unwrap(),
                "{what}"
            );
        }
    }

    #[test]
    fn an_owed_follow_up_whose_pr_cannot_be_re_read_is_reported_and_still_owed() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let drawer_id = reviewed_with_follow_up(&db, GREEN, "rename x");

        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ran_and_failed("HTTP 502")],
        );
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        let retries = &report.advanced[0].follow_up_retries;
        assert!(
            matches!(
                retries.as_slice(),
                [review::FollowUpRetry {
                    review_drawer_id,
                    comment: review::FollowUpComment::Failed { error },
                }] if *review_drawer_id == drawer_id && error.contains("HTTP 502")
            ),
            "{retries:?}"
        );
        assert!(!review::follow_up_posted(&db, &drawer_id).unwrap());

        // Still owed: the next pass that re-reads the same head posts it.
        let (report, gh) = pass_with(
            &db,
            &mut ForbiddenReviewer,
            &cfg,
            vec![ok(&pr_list_json(322, GREEN)), ok("")],
        );
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(
            report.advanced[0].follow_up_retries[0].comment,
            review::FollowUpComment::Posted
        );
        assert!(review::follow_up_posted(&db, &drawer_id).unwrap());
    }

    #[test]
    fn a_dry_run_posts_no_owed_follow_up() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.dry_run = true;
        let drawer_id = reviewed_with_follow_up(&db, GREEN, "rename x");

        let (report, gh) = pass_with(&db, &mut ForbiddenReviewer, &cfg, Vec::new());
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(report.advanced[0].follow_up_retries.is_empty());
        assert!(!review::follow_up_posted(&db, &drawer_id).unwrap());
    }

    #[test]
    fn the_advance_report_says_which_round_the_review_was() {
        // The worktree does not hold `GREEN`, and no review came before:
        // the first review of a PR reads the whole of it, and says so.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let cfg = config(roots.path(), repo.path());
        let (report, _) = pass_with(&db, &mut StubReviewer::passing(), &cfg, Vec::new());
        let review = report.advanced[0].review.as_ref().unwrap();
        assert_eq!(
            review.round,
            Some(review::ReviewRound::Whole {
                why: review::WholePrReason::NoEarlierJudgedReview
            })
        );
        assert_eq!(
            review.advance_lines()[1],
            "round: whole PR (no earlier judged review of this PR)"
        );
        assert_eq!(
            serde_json::to_value(review).unwrap()["round"],
            serde_json::json!({"kind": "whole", "why": "no_earlier_judged_review"})
        );
    }

    #[test]
    fn a_held_merge_cleans_nothing_up() {
        // The other half of the rule: cleanup is terminal bookkeeping for a
        // PR that landed, and a held PR still needs its worktree — the next
        // pass reviews the fix in it.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            // A draft PR: rung 6 holds, whatever the review said.
            ok(&pr_view_json(GREEN).replace(r#""isDraft":false"#, r#""isDraft":true"#)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;

        let report = advance_pass(&db, &mut gh, &mut StubReviewer::passing(), &config).unwrap();
        let advanced = &report.advanced[0];
        assert!(!advanced.merge.as_ref().unwrap().outcome.landed());
        assert!(advanced.cleanup.is_none());
        assert!(
            worktree::worktree_path(roots.path(), &issue()).exists(),
            "a held PR keeps the checkout the next review reads"
        );
    }

    #[test]
    fn a_repo_whose_issues_cannot_be_listed_is_a_problem_not_an_empty_backlog() {
        // Rung 7's lesson 21 at repo granularity. An empty listing would be
        // a confident claim that a repo has no landed work.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput {
            stdout: String::new(),
            stderr: "could not reach api.github.com".into(),
            success: false,
            code: Some(1),
        })]);

        let report = advance_pass(
            &db,
            &mut gh,
            &mut ForbiddenReviewer,
            &config(roots.path(), repo.path()),
        )
        .unwrap();
        assert!(report.advanced.is_empty());
        assert_eq!(report.problems.len(), 1);
        assert!(report.problems[0].what.contains("list"));
    }

    #[test]
    fn one_issues_failure_does_not_strand_the_next_issues_pr() {
        // The whole point of a pass that runs unattended.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        record_success(&db, &IssueRef::new(REPO, 284), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        worktree::ensure_worktree(repo.path(), roots.path(), &IssueRef::new(REPO, 284), "HEAD")
            .unwrap();

        let mut gh = ScriptedGh::new(vec![
            ok(
                r#"[{"number":283,"title":"a","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"},{"number":284,"title":"c","body":"d","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"}]"#,
            ),
            // Issue 283's PR lookup fails outright.
            Ok(GhOutput {
                stdout: String::new(),
                stderr: "boom".into(),
                success: false,
                code: Some(1),
            }),
            // Issue 284's lookup answers: no open PR, and one already
            // merged on the branch — so nothing is opened and nothing else
            // is read.
            ok("[]"),
            ok(MERGED_PR),
        ]);

        let report = advance_pass(
            &db,
            &mut gh,
            &mut ForbiddenReviewer,
            &config(roots.path(), repo.path()),
        )
        .unwrap();
        assert_eq!(report.problems.len(), 1, "283 failed");
        assert_eq!(report.advanced.len(), 1, "284 was still looked at");
        assert_eq!(report.advanced[0].issue.number, 284);
    }

    /// The three-issue `agent:ready` listing both burst-limit tests read.
    /// One pull request on the branch, already merged — the listing
    /// `prs_ever_for_branch` returns and `open_pr_for_branch` does not.
    const MERGED_PR: &str = r#"[{"number":900,"headRefName":"autopilot/x","headRefOid":"bbbb","baseRefName":"main","isDraft":false,"url":"https://github.com/ironrace/ironmem/pull/900"}]"#;

    const THREE_READY: &str = r#"[{"number":283,"title":"a","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"},{"number":284,"title":"a","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"},{"number":285,"title":"a","body":"b","labels":[{"name":"agent:ready"}],"updatedAt":"2026-09-03T00:00:00Z"}]"#;

    #[test]
    fn the_pass_limit_bounds_the_burst_and_names_what_it_deferred() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        for n in [283u64, 284, 285] {
            record_success(&db, &IssueRef::new(REPO, n), Some(GREEN));
            reviewed_at(&db, &IssueRef::new(REPO, n), 322, GREEN);
        }
        let mut gh = ScriptedGh::new(vec![
            ok(THREE_READY),
            // Only issue 283 gets this far: one PR lookup, one snapshot and
            // the two protection reads. A fourth `gh` call would mean the
            // limit did not bind, and `ScriptedGh` panics on one.
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            unprotected(),
            no_rules(),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.max_advances_per_pass = 1;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(report.advanced.len(), 1);
        assert_eq!(report.advanced[0].issue.number, 283);
        assert_eq!(
            report
                .skipped
                .iter()
                .filter(|s| matches!(s.reason, SkipReason::PassLimitReached { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn a_stall_does_not_spend_the_burst_limit_it_took_no_step_with() {
        // The starvation this counter used to cause. A stall is a fact only a
        // human can change — an issue left `agent:ready` after its PR was
        // merged and closed is the ordinary case — so it is reported again on
        // every pass, forever. Charging those repeats against the limit let
        // three of them fill it permanently, and every green PR behind them
        // was then never reviewed and never merged.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        for n in [283u64, 284, 285] {
            record_success(&db, &IssueRef::new(REPO, n), Some(GREEN));
        }
        // Two reads per issue: no PR is open, and one already merged here —
        // which is exactly the "left `agent:ready` after its PR was merged
        // and closed" case above, and the reason Autopilot does not open a
        // replacement.
        let mut gh = ScriptedGh::new(vec![
            ok(THREE_READY),
            ok("[]"),
            ok(MERGED_PR),
            ok("[]"),
            ok(MERGED_PR),
            ok("[]"),
            ok(MERGED_PR),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.max_advances_per_pass = 1;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        assert_eq!(report.advanced.len(), 3, "all three stalls are reported");
        assert!(report.advanced.iter().all(|a| matches!(
            &a.step,
            AdvanceStep::Stalled(Stall::NoOpenPr {
                reason: NoPrReason::PriorPr { .. },
                ..
            })
        )));
        assert!(
            !report
                .skipped
                .iter()
                .any(|s| matches!(s.reason, SkipReason::PassLimitReached { .. })),
            "a stall took no step, so it spent none of the burst limit"
        );
    }

    #[test]
    fn a_refused_review_stops_the_issue_rather_than_blocking_it_as_unreviewed() {
        // `review_pr` records nothing when the day's ceilings refuse it, so
        // falling through to `execute_merge` would hold `NotReviewed`, comment,
        // and move the issue to `agent:blocked` — which strips `agent:ready`
        // and never self-resumes, because a merge hold carries no question
        // marker. A budget that rolls over must not need a human to unpick
        // every green issue.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        // Spend the day's dollars, which is what `advance` inherits from the
        // night's dispatches.
        super::super::budget::accumulate_daily_spend(&db, &super::super::today_utc(), 40.0)
            .unwrap();

        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &config).unwrap();
        let advanced = &report.advanced[0];
        assert_eq!(
            advanced.review.as_ref().unwrap().refusal,
            Some(review::ReviewRefusal::DailyBudgetExhausted)
        );
        assert!(
            advanced.merge.is_none(),
            "a refused review must not reach the merge"
        );
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv.contains(&"edit".to_string())),
            "no label was written: {:?}",
            gh.seen
        );
    }

    #[test]
    fn an_unjudged_review_below_the_cap_does_not_reach_the_merge() {
        // Greptile P1 on #371: under `--merge` the pass that records a
        // failed review used to fall straight into `execute_merge`, which
        // held and blocked the issue — so the retry the cap exists to
        // allow never happened. Below the cap the pass must stop after
        // the review and leave the issue ready for the next pass.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
        ]);
        let mut config = config(roots.path(), repo.path());
        config.merge = true;
        let mut reviewer = StubReviewer {
            calls: 0,
            outcome: failed_review_outcome(),
        };

        let report = advance_pass(&db, &mut gh, &mut reviewer, &config).unwrap();
        let advanced = &report.advanced[0];
        assert!(advanced.review.is_some(), "the review ran");
        assert!(
            advanced.merge.is_none(),
            "an unjudged review below the cap must not reach the merge: {:?}",
            advanced.merge
        );
        assert!(
            !gh.seen
                .iter()
                .any(|argv| argv.contains(&"edit".to_string())),
            "no label was written: {:?}",
            gh.seen
        );
    }

    #[test]
    fn a_retargeted_pr_is_reviewed_again_rather_than_held_forever() {
        // Rung 6 refuses to merge a PR whose base moved since the review. The
        // head never moves when a PR is retargeted, so a head-only trigger
        // reported it as already reviewed on every pass and it sat at
        // `BaseBranchMismatch` with no way out.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        reviewed_at(&db, &issue(), 322, GREEN);

        let candidate = Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: repo.path().to_path_buf(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        };
        let mut retargeted = found(322, GREEN);
        if let PrLookup::Found(pr) = &mut retargeted {
            pr.base_branch = "release/1.x".to_string();
        }
        let step = next_step(
            &db,
            &candidate,
            &retargeted,
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "a moved base must be reviewed again, got {step:?}"
        );
    }

    /// Record a review of `pr_number` at `head_sha` against `base_branch`
    /// with an arbitrary outcome, for the selection tests below.
    fn record_review_with(
        db: &Database,
        issue: &IssueRef,
        pr_number: u64,
        head_sha: &str,
        base_branch: &str,
        outcome: ReviewOutcome,
    ) -> String {
        review::record_review(
            db,
            &review::ReviewRecord {
                issue: issue.clone(),
                pr_number,
                dispatch_class: "documentation".into(),
                head_sha: Some(head_sha.into()),
                base_branch: Some(base_branch.into()),
                outcome,
                decision: review::MergeDecision::HoldForHuman(
                    crate::autopilot::review::HoldReason::ReviewerDidNotRun,
                ),
                round: None,
            },
        )
        .unwrap()
        .drawer_id
    }

    fn failed_review_outcome() -> ReviewOutcome {
        ReviewOutcome {
            verdict: None,
            risk_class: None,
            reason: None,
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: false,
        }
    }

    fn candidate() -> Candidate {
        Candidate {
            issue: issue(),
            issue_title: "A test issue".into(),
            repo_path: PathBuf::new(),
            risk_label: None,
            green_commit_sha: Some(GREEN.into()),
        }
    }

    #[test]
    fn a_failed_review_does_not_suppress_the_next_review() {
        // #350: a reviewer process that failed produced no judgment, so the
        // head has not been reviewed — the next pass must review it again
        // rather than treating the failure record as a completed review.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());

        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "a failed review must be retried, got {step:?}"
        );
    }

    #[test]
    fn a_review_without_a_verdict_does_not_suppress_the_next_review() {
        // #350: process success alone is not a judgment either.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        record_review_with(
            &db,
            &issue(),
            322,
            GREEN,
            "main",
            ReviewOutcome {
                process_success: true,
                ..failed_review_outcome()
            },
        );

        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "a verdict-less review must be retried, got {step:?}"
        );
    }

    #[test]
    fn a_double_retarget_is_reviewed_again_rather_than_held_forever() {
        // #348: main -> release/1.x -> main. `next_step` must read the same
        // (latest) review `merge::evaluate` reads; the stale main review
        // recorded first must not satisfy it while the latest review was
        // taken against release/1.x.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        reviewed_at(&db, &issue(), 322, GREEN);
        std::thread::sleep(std::time::Duration::from_millis(5));
        record_review_with(
            &db,
            &issue(),
            322,
            GREEN,
            "release/1.x",
            ReviewOutcome {
                verdict: Some(ReviewVerdict::Pass),
                risk_class: Some(RiskClass::Documentation),
                reason: None,
                follow_up: None,
                total_cost_usd: None,
                token_usage: None,
                timed_out: false,
                process_success: true,
            },
        );

        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "the latest review was against another base, so this base must be reviewed again, got {step:?}"
        );
    }

    #[test]
    fn failed_reviews_at_the_attempt_cap_fall_through_to_the_merge_hold() {
        // #350: an unjudged review is retried, but not for ever. Once the
        // consecutive failures at this head reach the attempt cap, the step
        // is the merge — whose decision holds for a human
        // (`ReviewerDidNotRun`) instead of billing another review.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        for _ in 0..3 {
            record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 3).unwrap();
        assert!(
            matches!(step, AdvanceStep::Merge { .. }),
            "failures at the cap must stop re-reviewing, got {step:?}"
        );
    }

    #[test]
    fn hosted_failures_without_a_head_count_toward_the_attempt_cap() {
        struct UnavailableHostedReviewer;
        impl ReviewRunner for UnavailableHostedReviewer {
            fn review(&mut self, _: &Path, _: &str) -> Result<ReviewOutcome, MemoryError> {
                panic!("local harness launched")
            }

            fn remote_review(
                &mut self,
                _: &ReviewRequest,
            ) -> Option<(Option<String>, ReviewOutcome)> {
                Some((None, failed_review_outcome()))
            }
        }

        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut config = config(roots.path(), repo.path());
        config.attempt_cap = 2;
        for attempt in 1..=config.attempt_cap {
            let mut gh = ScriptedGh::new(vec![
                ok(&issue_list_json(
                    283,
                    &["agent:ready", "risk:documentation"],
                )),
                ok(&pr_list_json(322, GREEN)),
                ok(&pr_view_json(GREEN)),
            ]);
            let report =
                advance_pass(&db, &mut gh, &mut UnavailableHostedReviewer, &config).unwrap();
            let advanced = &report.advanced[0];
            assert!(advanced.review.is_some());
            if attempt == config.attempt_cap {
                assert_eq!(
                    advanced.merge.as_ref().unwrap().outcome,
                    MergeOutcome::Held(merge::MergeHold::Review(
                        review::HoldReason::ReviewerDidNotRun
                    ))
                );
            } else {
                assert!(advanced.merge.is_none());
            }
        }

        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            config.attempt_cap,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Merge { .. }),
            "hosted failures at the pinned head must reach the cap, got {step:?}"
        );
        let records = review::reviews_for_issue(&db, &issue()).unwrap();
        assert_eq!(records.len(), config.attempt_cap as usize);
        assert!(records
            .iter()
            .all(|record| !record.judged() && record.head_sha.as_deref() == Some(GREEN)));
    }

    #[test]
    fn a_verdict_from_a_failed_process_does_not_count_as_judged() {
        // The AND half of `judged()`: a reviewer that timed out can still
        // leave a parseable verdict behind (the Codex path parses its last
        // message regardless of exit), and that must not satisfy the head.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        record_review_with(
            &db,
            &issue(),
            322,
            GREEN,
            "main",
            ReviewOutcome {
                verdict: Some(ReviewVerdict::Pass),
                risk_class: Some(RiskClass::Documentation),
                reason: None,
                follow_up: None,
                total_cost_usd: None,
                token_usage: None,
                timed_out: false,
                process_success: false,
            },
        );

        let step = next_step(
            &db,
            &candidate,
            &found(322, GREEN),
            roots.path(),
            DEFAULT_ATTEMPT_CAP,
        )
        .unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "a verdict from a failed process must be re-reviewed, got {step:?}"
        );
    }

    #[test]
    fn failures_at_another_head_or_pr_do_not_count_toward_the_cap() {
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        // Cap-many failures at a head the PR has moved away from.
        for _ in 0..3 {
            record_review_with(&db, &issue(), 322, MOVED, "main", failed_review_outcome());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 3).unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "failures at another head must not cap this one, got {step:?}"
        );
        // Cap-many failures on another PR of the same issue.
        for _ in 0..3 {
            record_review_with(&db, &issue(), 999, GREEN, "main", failed_review_outcome());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 3).unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "failures on another PR must not cap this one, got {step:?}"
        );
        // A judged review interrupts the streak: fail, judged, fail, fail
        // is two consecutive failures, not three.
        record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
        std::thread::sleep(std::time::Duration::from_millis(5));
        reviewed_at(&db, &issue(), 322, GREEN);
        std::thread::sleep(std::time::Duration::from_millis(5));
        record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
        std::thread::sleep(std::time::Duration::from_millis(5));
        record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 3).unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "an intervening judged review resets the streak, got {step:?}"
        );
    }

    #[test]
    fn a_hold_at_the_cap_releases_the_head_for_a_later_retry() {
        // Once the cap's fall-through has held the PR for a human, the
        // streak is spent: a human re-queueing the issue (the hold's own
        // documented recovery) must get a fresh review, not the same hold
        // for ever.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        for _ in 0..3 {
            record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        merge::record_merge(
            &db,
            &merge::MergeRecord {
                evidence: None,
                issue: issue(),
                pr_number: 322,
                gate_green: true,
                dry_run: false,
                outcome: MergeOutcome::Held(merge::MergeHold::NotReviewed),
                base_branch: Some("main".into()),
                head_sha: Some(GREEN.into()),
            },
        )
        .unwrap();

        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 3).unwrap();
        assert!(
            matches!(step, AdvanceStep::Review { .. }),
            "a held cap must release the head for retry, got {step:?}"
        );
    }

    #[test]
    fn failures_written_after_the_hold_count_even_when_their_clock_says_before() {
        // #406: the streak restarts at the hold by write order. Three
        // failures written after the hold under a clock stepped back are
        // stamped before it; a `recorded_at` comparison would count none of
        // them and bill a fourth review instead of holding.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        for _ in 0..3 {
            record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
        }
        merge::record_merge(
            &db,
            &merge::MergeRecord {
                evidence: None,
                issue: issue(),
                pr_number: 322,
                gate_green: true,
                dry_run: false,
                outcome: MergeOutcome::Held(merge::MergeHold::NotReviewed),
                base_branch: Some("main".into()),
                head_sha: Some(GREEN.into()),
            },
        )
        .unwrap();
        for _ in 0..3 {
            let after_the_hold =
                record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());
            review::restamp_review_for_test(&db, &after_the_hold, "2000-01-01T00:00:00+00:00");
        }

        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 3).unwrap();
        assert!(
            matches!(step, AdvanceStep::Merge { .. }),
            "three failures since the hold reach the cap, got {step:?}"
        );
    }

    #[test]
    fn a_zero_attempt_cap_still_bounds_failed_reviews() {
        // `next_step` is public and takes the cap bare; 0 must not silently
        // uncap it for a caller that skipped AdvanceConfig validation.
        let db = approved_db();
        let (repo, roots) = checkout_with_worktree();
        let mut candidate = candidate();
        candidate.repo_path = repo.path().to_path_buf();
        record_review_with(&db, &issue(), 322, GREEN, "main", failed_review_outcome());

        let step = next_step(&db, &candidate, &found(322, GREEN), roots.path(), 0).unwrap();
        assert!(
            matches!(step, AdvanceStep::Merge { .. }),
            "a zero cap must fall through to the hold, got {step:?}"
        );
    }

    #[test]
    fn a_nan_budget_is_refused_rather_than_silently_removing_the_ceiling() {
        let root = tempfile::tempdir().unwrap();
        let mut config = config(root.path(), root.path());
        config.daily_budget_usd = f64::NAN;
        assert!(config.validate().is_err());
        config.daily_budget_usd = 25.0;
        config.max_advances_per_pass = 0;
        assert!(config.validate().is_err());
    }

    // ── #404: the review-round limit ────────────────────────────────────

    /// Two earlier `needs_changes` rounds on PR 322, at two earlier heads.
    fn two_earlier_rounds(db: &Database) {
        reviewed_at_needing_changes(db, &issue(), 322, EARLIER);
        std::thread::sleep(std::time::Duration::from_millis(5));
        reviewed_at_needing_changes(db, &issue(), 322, MOVED);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    /// What a pass that reaches the real hold reads and writes after the
    /// listings: the PR, the issue's labels, the comment, the label write.
    fn hold_script() -> Vec<Result<GhOutput, MemoryError>> {
        vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
            ok(""),
        ]
    }

    #[test]
    fn a_third_needs_changes_round_holds_the_pr_instead_of_arming_a_fix() {
        // With and without `--merge`: the hold is not a merge, and a loop
        // that stopped dispatching without telling anyone would be silent.
        for merge_enabled in [false, true] {
            let db = approved_db();
            record_success(&db, &issue(), Some(GREEN));
            two_earlier_rounds(&db);
            let (repo, roots) = checkout_with_worktree();
            let mut cfg = config(roots.path(), repo.path());
            cfg.merge = merge_enabled;
            cfg.remediate = true;
            let mut gh = ScriptedGh::new(hold_script());

            let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
            let advanced = &report.advanced[0];

            assert_eq!(
                advanced.remediation,
                Some(ArmOutcome::RoundLimitReached {
                    rounds: 3,
                    limit: 3,
                }),
                "merge={merge_enabled}"
            );
            let execution = advanced.merge.as_ref().unwrap();
            assert_eq!(
                execution.outcome.hold(),
                Some(&merge::MergeHold::Review(
                    review::HoldReason::ReviewRoundsExhausted {
                        rounds: 3,
                        limit: 3,
                    }
                )),
                "merge={merge_enabled}"
            );
            assert!(
                execution.commented && execution.label_plan.is_some(),
                "merge={merge_enabled}: the hold is real, not rehearsed"
            );
            assert!(
                !execution.rehearsed,
                "merge={merge_enabled}: and the report says so"
            );
            let comments = pr_comments(&gh);
            assert_eq!(comments.len(), 1, "seen: {:?}", gh.seen);
            assert_eq!(comments[0][2], "322");
            assert!(comments[0][6].contains("has not converged"));
            assert!(comments[0][6].contains("the retry loop is unbounded"));
            assert!(
                gh.seen
                    .iter()
                    .any(|argv| argv.iter().any(|arg| arg == "agent:blocked")),
                "seen: {:?}",
                gh.seen
            );
            assert_eq!(
                remediate::get_remediation(&db, &issue()).unwrap(),
                None,
                "nothing is armed, so the Lead has nothing to dispatch"
            );
            assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);
        }
    }

    #[test]
    fn a_second_needs_changes_round_still_arms_a_fix() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, MOVED);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        cfg.remediate = true;
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();

        assert!(
            matches!(
                report.advanced[0].remediation,
                Some(ArmOutcome::Armed { .. })
            ),
            "got {:?}",
            report.advanced[0].remediation
        );
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert_eq!(gh.seen.len(), 3, "seen: {:?}", gh.seen);
    }

    #[test]
    fn a_configured_limit_of_two_holds_on_the_second_round() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        reviewed_at_needing_changes(&db, &issue(), 322, MOVED);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.remediate = true;
        cfg.max_review_rounds = 2;
        let mut gh = ScriptedGh::new(hold_script());

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();

        assert_eq!(
            report.advanced[0].remediation,
            Some(ArmOutcome::RoundLimitReached {
                rounds: 2,
                limit: 2,
            })
        );
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);
    }

    #[test]
    fn a_relabelled_issue_gets_a_fresh_count_and_no_second_comment() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        two_earlier_rounds(&db);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        cfg.remediate = true;
        let mut gh = ScriptedGh::new(hold_script());
        advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
        assert_eq!(pr_comments(&gh).len(), 1, "test setup: the hold ran");
        assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);
        std::thread::sleep(std::time::Duration::from_millis(5));

        // A person re-labels the issue `agent:ready`; the head has not moved.
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);
        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        let advanced = &report.advanced[0];

        assert!(
            matches!(advanced.remediation, Some(ArmOutcome::Armed { .. })),
            "only reviews recorded after the hold count; got {:?}",
            advanced.remediation
        );
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(!advanced.merge.as_ref().unwrap().commented);
        assert_eq!(gh.seen.len(), 3, "seen: {:?}", gh.seen);
    }

    #[test]
    fn a_second_pass_over_a_held_issue_posts_no_second_comment() {
        // `ProtectedGitHub` keeps the label the hold writes, so the second
        // pass lists issues the way GitHub would after the hold.
        for merge_enabled in [false, true] {
            let db = approved_db();
            record_success(&db, &issue(), Some(GREEN));
            two_earlier_rounds(&db);
            let (repo, roots) = checkout_with_worktree();
            let mut cfg = config(roots.path(), repo.path());
            cfg.merge = merge_enabled;
            cfg.remediate = true;
            let mut github =
                ProtectedGitHub::new().with_issue(283, 322, &["agent:ready", "risk:documentation"]);

            let first = advance_pass(&db, &mut github, &mut needs_changes(), &cfg).unwrap();
            assert_eq!(
                first.advanced[0].remediation,
                Some(ArmOutcome::RoundLimitReached {
                    rounds: 3,
                    limit: 3,
                }),
                "merge={merge_enabled}"
            );
            assert_eq!(github.issue(283).pr_comments, 1, "merge={merge_enabled}");
            assert!(
                github
                    .issue(283)
                    .labels
                    .iter()
                    .any(|l| l == "agent:blocked")
                    && !github.issue(283).labels.iter().any(|l| l == "agent:ready"),
                "merge={merge_enabled}: {:?}",
                github.issue(283).labels
            );
            // The listings, the PR view, the label read, the PR comment, the
            // label create and the label edit.
            assert_eq!(
                github.seen.len(),
                7,
                "merge={merge_enabled}, seen: {:?}",
                github.seen
            );

            github.seen.clear();
            let second = advance_pass(&db, &mut github, &mut ForbiddenReviewer, &cfg).unwrap();

            // Only the `agent:ready` listing, which no longer has the issue.
            assert_eq!(
                github.seen.len(),
                1,
                "merge={merge_enabled}, seen: {:?}",
                github.seen
            );
            assert_eq!(github.seen[0][..2], ["issue", "list"]);
            assert!(
                !github.seen.iter().any(|argv| matches!(
                    (argv[0].as_str(), argv[1].as_str()),
                    ("pr", "comment")
                        | ("issue", "comment")
                        | ("issue", "edit")
                        | ("label", "create")
                )),
                "merge={merge_enabled}, seen: {:?}",
                github.seen
            );
            assert_eq!(github.issue(283).pr_comments, 1, "merge={merge_enabled}");
            assert!(
                second.advanced.is_empty() && second.skipped.is_empty(),
                "merge={merge_enabled}: the held issue is not carried forward: {second:?}"
            );
            assert!(second.problems.is_empty(), "merge={merge_enabled}");
        }
    }

    #[test]
    fn a_dry_run_at_the_limit_writes_nothing() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        two_earlier_rounds(&db);
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        cfg.remediate = true;
        cfg.dry_run = true;
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
        ]);

        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        let advanced = &report.advanced[0];

        // What the header reads: a dry run reports neither flag, so it does
        // not say a round-limit hold is posted.
        assert!(report.dry_run && !report.merge_enabled && !report.remediate_enabled);
        assert_eq!(advanced.remediation, None);
        let execution = advanced.merge.as_ref().unwrap();
        assert!(!execution.commented && execution.label_plan.is_none());
        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert_eq!(gh.seen.len(), 3, "seen: {:?}", gh.seen);
    }

    /// `gh pr view` for PR 322 after somebody merged it.
    fn merged_pr_view_json(head_sha: &str) -> String {
        pr_view_json(head_sha).replace(r#""state":"OPEN""#, r#""state":"MERGED""#)
    }

    /// The listings, then a PR view that finds the PR already merged.
    fn merged_at_the_limit_script(tail: Vec<Result<GhOutput, MemoryError>>) -> ScriptedGh {
        let mut script = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&merged_pr_view_json(GREEN)),
        ];
        script.extend(tail);
        ScriptedGh::new(script)
    }

    #[test]
    fn without_merge_a_pr_found_merged_at_the_limit_writes_nothing_and_cleans_nothing() {
        // Without `--merge` the round-limit hold is the only thing this pass
        // may do for real. A PR somebody merged in the meantime is the
        // rehearsed stand-down, and its worktree is left where it is.
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        two_earlier_rounds(&db);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.remediate = true;
        let mut gh = merged_at_the_limit_script(Vec::new());

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
        let advanced = &report.advanced[0];

        assert_eq!(
            advanced.remediation,
            Some(ArmOutcome::RoundLimitReached {
                rounds: 3,
                limit: 3,
            })
        );
        let execution = advanced.merge.as_ref().unwrap();
        assert!(
            matches!(execution.outcome, MergeOutcome::AlreadyMerged { .. }),
            "got {:?}",
            execution.outcome
        );
        assert!(!execution.commented && execution.label_plan.is_none());
        assert!(
            execution.rehearsed,
            "the stand-down is reported as rehearsed"
        );
        assert!(gh_writes(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert_eq!(gh.seen.len(), 3, "seen: {:?}", gh.seen);
        assert!(advanced.cleanup.is_none(), "a rehearsal cleans nothing up");
        assert!(
            worktree::worktree_path(roots.path(), &issue()).exists(),
            "the issue's worktree is still on disk"
        );
    }

    #[test]
    fn a_landed_commit_that_was_not_green_here_keeps_the_worktree() {
        let db = approved_db();
        record_success(&db, &issue(), Some(&"b".repeat(40)));
        two_earlier_rounds(&db);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        cfg.remediate = true;
        let mut gh = merged_at_the_limit_script(vec![
            ok("[]"),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
        ]);
        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
        let advanced = &report.advanced[0];
        assert!(advanced.merge.as_ref().unwrap().outcome.landed());
        assert!(advanced.cleanup.is_none());
        assert!(worktree::worktree_path(roots.path(), &issue()).exists());
    }

    #[test]
    fn with_merge_a_pr_found_merged_at_the_limit_is_stood_down_and_cleaned_up() {
        // `--merge` behaviour, unchanged: what a landed PR gets everywhere
        // else (see `a_landed_merge_gives_the_worktree_and_the_slot_back`).
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        two_earlier_rounds(&db);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.merge = true;
        cfg.remediate = true;
        let mut gh = merged_at_the_limit_script(vec![
            // no other PR is open on the branch
            ok("[]"),
            // clearing the `agent:*` labels: read, then edit
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            // the already-merged comment on the issue
            ok(""),
        ]);

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
        let advanced = &report.advanced[0];

        let execution = advanced.merge.as_ref().unwrap();
        assert!(
            matches!(execution.outcome, MergeOutcome::AlreadyMerged { .. }),
            "got {:?}",
            execution.outcome
        );
        assert!(execution.outcome.landed());
        assert!(!execution.rehearsed);
        assert!(execution.commented, "the issue is told it landed");
        let plan = execution
            .label_plan
            .as_ref()
            .expect("a landed PR clears the labels");
        assert_eq!(plan.remove, vec!["agent:ready".to_string()]);
        assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);

        let cleanup = advanced
            .cleanup
            .as_ref()
            .expect("a landed PR is cleaned up");
        assert!(
            matches!(cleanup.worktree, WorktreeRemoval::Removed { .. }),
            "the worktree is given back, got {:?}",
            cleanup.worktree
        );
        assert!(cleanup.error.is_none(), "{:?}", cleanup.error);
        assert!(
            !worktree::worktree_path(roots.path(), &issue()).exists(),
            "the checkout is gone from disk"
        );
    }

    /// Every argv in `gh` that writes to GitHub.
    fn gh_writes(gh: &ScriptedGh) -> Vec<&Vec<String>> {
        gh.seen
            .iter()
            .filter(|argv| {
                matches!(
                    (argv[0].as_str(), argv[1].as_str()),
                    ("pr", "comment")
                        | ("pr", "merge")
                        | ("issue", "comment")
                        | ("issue", "edit")
                        | ("label", "create")
                )
            })
            .collect()
    }

    fn issue_comments(gh: &ScriptedGh) -> Vec<&Vec<String>> {
        gh.seen
            .iter()
            .filter(|argv| argv.first().map(String::as_str) == Some("issue"))
            .filter(|argv| argv.get(1).map(String::as_str) == Some("comment"))
            .collect()
    }

    /// Three `needs_changes` rounds on PR 322, the newest at `GREEN`, and a
    /// remediation that has spent a cap of five since the success at
    /// attempt 1: both limits are reached at once.
    fn cap_and_round_limit_both_reached() -> Database {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        lineage::record_attempt(
            &db,
            &lineage::AttemptRecord {
                issue: issue(),
                attempt_n: 1,
                approach: "went green".into(),
                verdict: AttemptOutcome::Success,
                why_failed: None,
                commit_sha: Some(GREEN.to_string()),
            },
        )
        .unwrap();
        two_earlier_rounds(&db);
        reviewed_at_needing_changes(&db, &issue(), 322, GREEN);
        lineage::upsert_issue_status(
            &db,
            &IssueStatus {
                issue: issue(),
                best_verdict: Some(AttemptOutcome::Success),
                best_commit_sha: Some(GREEN.to_string()),
                cumulative_attempt_n: 6,
            },
        )
        .unwrap();
        db
    }

    #[test]
    fn when_the_cap_and_the_round_limit_are_both_reached_the_cap_applies() {
        // The cap is checked first, so the outcome is `CapReached` and the
        // hold is the existing `NeedsChanges` one: on the issue, and only
        // under `--merge`.
        for merge_enabled in [true, false] {
            let db = cap_and_round_limit_both_reached();
            let (repo, roots) = checkout_with_worktree();
            let mut cfg = config(roots.path(), repo.path());
            cfg.merge = merge_enabled;
            cfg.remediate = true;
            cfg.attempt_cap = 5;
            let mut gh = ScriptedGh::new(hold_script());

            let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
            let advanced = &report.advanced[0];

            assert!(
                matches!(advanced.remediation, Some(ArmOutcome::CapReached { .. })),
                "merge={merge_enabled}: got {:?}",
                advanced.remediation
            );
            let execution = advanced.merge.as_ref().unwrap();
            assert_eq!(
                execution.outcome.hold(),
                Some(&merge::MergeHold::Review(review::HoldReason::NeedsChanges)),
                "merge={merge_enabled}"
            );
            assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
            if merge_enabled {
                assert_eq!(issue_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
                assert!(execution.commented && execution.label_plan.is_some());
                assert!(!execution.rehearsed);
                assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);
            } else {
                assert!(gh_writes(&gh).is_empty(), "seen: {:?}", gh.seen);
                assert!(execution.rehearsed);
                assert_eq!(gh.seen.len(), 3, "seen: {:?}", gh.seen);
            }
        }
    }

    #[test]
    fn a_follow_up_on_the_third_round_is_posted_before_the_hold() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        two_earlier_rounds(&db);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.remediate = true;
        let mut reviewer = needs_changes();
        reviewer.outcome.follow_up = Some("rename `x` in foo.rs".into());
        let mut script = vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            // the follow-up comment
            ok(""),
        ];
        script.extend(hold_script().into_iter().skip(2));
        let mut gh = ScriptedGh::new(script);

        let report = advance_pass(&db, &mut gh, &mut reviewer, &cfg).unwrap();

        assert_eq!(
            report.advanced[0].remediation,
            Some(ArmOutcome::RoundLimitReached {
                rounds: 3,
                limit: 3,
            })
        );
        let comments = pr_comments(&gh);
        assert_eq!(comments.len(), 2, "seen: {:?}", gh.seen);
        assert!(
            comments[0][6].contains("rename `x` in foo.rs"),
            "{}",
            comments[0][6]
        );
        assert!(
            comments[1][6].contains("has not converged"),
            "{}",
            comments[1][6]
        );
        assert_eq!(gh.seen.len(), 8, "seen: {:?}", gh.seen);
    }

    #[test]
    fn a_failed_label_write_on_the_hold_without_merge_is_retried_without_a_second_comment() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        two_earlier_rounds(&db);
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.remediate = true;
        let mut script = hold_script();
        *script.last_mut().unwrap() = ran_and_failed("gh: Resource not accessible (HTTP 403)");
        let mut gh = ScriptedGh::new(script);

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();

        // `execute_merge` returns the label failure as an `Err`, which the
        // pass reports as a problem. The review it paid for stays reported.
        assert_eq!(report.advanced.len(), 1, "{:?}", report.advanced);
        assert!(report.advanced[0].review.is_some());
        assert!(report.advanced[0].merge.is_none());
        assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);

        // The next pass labels and records, and says nothing new.
        let mut gh = ScriptedGh::new(vec![
            ok(&issue_list_json(
                283,
                &["agent:ready", "risk:documentation"],
            )),
            ok(&pr_list_json(322, GREEN)),
            ok(&pr_view_json(GREEN)),
            ok(r#"{"labels":[{"name":"agent:ready"}]}"#),
            ok(""),
            ok(""),
        ]);
        let report = advance_pass(&db, &mut gh, &mut ForbiddenReviewer, &cfg).unwrap();
        let execution = report.advanced[0].merge.as_ref().unwrap();

        assert!(pr_comments(&gh).is_empty(), "seen: {:?}", gh.seen);
        assert!(!execution.commented && execution.record_appended);
        assert!(!execution.rehearsed);
        assert!(
            gh.seen.iter().any(|argv| argv[0] == "issue"
                && argv[1] == "edit"
                && argv.iter().any(|arg| arg == "agent:blocked")),
            "seen: {:?}",
            gh.seen
        );
        assert_eq!(
            merge::merges_for_issue(&db, &issue())
                .unwrap()
                .iter()
                .filter(|m| !m.dry_run)
                .count(),
            1,
            "the hold is recorded once its label is on"
        );
        assert_eq!(gh.seen.len(), 6, "seen: {:?}", gh.seen);
    }

    #[test]
    fn a_review_round_limit_of_one_holds_on_the_first_needs_changes() {
        let db = approved_db();
        record_success(&db, &issue(), Some(GREEN));
        let (repo, roots) = checkout_with_worktree();
        let mut cfg = config(roots.path(), repo.path());
        cfg.remediate = true;
        cfg.max_review_rounds = 1;
        let mut gh = ScriptedGh::new(hold_script());

        let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();

        assert_eq!(
            report.advanced[0].remediation,
            Some(ArmOutcome::RoundLimitReached {
                rounds: 1,
                limit: 1,
            })
        );
        assert_eq!(remediate::get_remediation(&db, &issue()).unwrap(), None);
        assert_eq!(pr_comments(&gh).len(), 1, "seen: {:?}", gh.seen);
        assert_eq!(gh.seen.len(), 7, "seen: {:?}", gh.seen);
    }

    #[test]
    fn without_remediate_the_round_limit_is_not_consulted() {
        // Three rounds and a limit of one, but no `--remediate`: today's
        // `NeedsChanges` hold, byte for byte, whatever the limit says.
        let run = |max_review_rounds: u32| {
            let db = approved_db();
            record_success(&db, &issue(), Some(GREEN));
            two_earlier_rounds(&db);
            let (repo, roots) = checkout_with_worktree();
            let mut cfg = config(roots.path(), repo.path());
            cfg.merge = true;
            cfg.max_review_rounds = max_review_rounds;
            let mut gh = ScriptedGh::new(hold_script());
            let report = advance_pass(&db, &mut gh, &mut needs_changes(), &cfg).unwrap();
            (report, gh)
        };

        let (limited, limited_gh) = run(1);
        let (default, default_gh) = run(remediate::DEFAULT_MAX_REVIEW_ROUNDS);

        let advanced = &limited.advanced[0];
        assert_eq!(advanced.remediation, None);
        let execution = advanced.merge.as_ref().unwrap();
        assert_eq!(
            execution.outcome.hold(),
            Some(&merge::MergeHold::Review(review::HoldReason::NeedsChanges))
        );
        assert!(
            pr_comments(&limited_gh).is_empty(),
            "seen: {:?}",
            limited_gh.seen
        );
        assert_eq!(issue_comments(&limited_gh).len(), 1);
        assert_eq!(limited_gh.seen.len(), 7, "seen: {:?}", limited_gh.seen);
        assert_eq!(limited_gh.seen, default_gh.seen);
        assert_eq!(
            execution.outcome,
            default.advanced[0].merge.as_ref().unwrap().outcome
        );
    }

    #[test]
    fn a_review_round_limit_of_zero_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let mut cfg = config(root.path(), root.path());
        cfg.max_review_rounds = 0;
        let err = cfg.validate().unwrap_err();
        assert!(
            err.to_string()
                .contains("max_review_rounds must be at least 1"),
            "{err}"
        );
    }
}
