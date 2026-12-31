//! Merge authority and cross-dispatch stagnation — build-ladder rung 6.
//!
//! Rung 5 answered *"may this merge?"* and stopped there deliberately:
//! [`super::review::decide_merge`] returns a [`MergeDecision`] and executes
//! nothing. This module is that decision's only consumer, and it does the
//! three things the spec's data flow puts after the review:
//!
//! - **`PASS` + low-risk + class match ─► `Lead merges via gh pr merge`.**
//! - **otherwise ─► `PR stays open, labeled, human notified`** — except a
//!   PR waiting only on an approval, which is not relabeled (see below).
//! - **retries exhausted ─► `agent:exhausted`**, with a comment summarizing
//!   everything that was tried.
//!
//! # The decision is re-derived, not replayed
//!
//! [`execute_merge`] reads the issue's recorded reviews and calls
//! [`super::review::decide_merge`] again on the facts it finds, rather than
//! deserializing the decision rung 5 already stored. Two reasons, and the
//! second is the load-bearing one:
//!
//! 1. There is then exactly one implementation of the merge guard in the
//!    codebase. A stored decision would be a second answer that could drift.
//! 2. `gate_green` is an input to the decision and is a *present-tense* fact.
//!    A `PASS` recorded when the gate was green says nothing about a gate
//!    that has since gone red.
//!
//! # Evidence and label order
//!
//! [`standalone`] and advance both check terminal PR state, then the
//! round limit, then live identity and independent evidence. The whole
//! snapshot is compared once more right before the merge. Missing,
//! inconclusive, conflicting or Deep evidence blocks the issue without
//! another paid review of the same settled snapshot. Exhausted stays
//! exhausted. The legacy [`execute_merge`] API has no checkout or policy
//! and can only reconcile terminal state or hold. The existing gate,
//! class, draft, commit, base, protection, CI and head pin remain mandatory.
//!
//! # Five more guards, all execution-time
//!
//! Rung 5's guards are about the review. These are about the world between
//! the review and the merge, and none of them can be expressed in rung 5's
//! vocabulary because rung 5 never talks to GitHub:
//!
//! | Guard | Why it cannot be skipped |
//! |---|---|
//! | A review exists for **this PR** | A `PASS` on PR #10 is not a `PASS` on PR #12 |
//! | Its head SHA is the PR's head SHA | Otherwise the merge lands a commit no reviewer read |
//! | The PR is open, not a draft, mergeable | GitHub would refuse anyway; refusing first yields a reason a human can act on |
//! | The base branch is the one that was reviewed | A retargeted PR was reviewed against a different diff |
//! | The base branch's review requirement is met | The spec's `enforce_admins` case — see below |
//!
//! # Branch protection: the open question rung 6 was handed
//!
//! The design names the Lead as "SOLE merge authority via `gh pr merge`", and
//! the ladder's notes flag that repos whose default branch requires a
//! human-approved review — *this* repository among them, with
//! `enforce_admins` on and therefore no admin bypass — make that claim false.
//! Resolved by asking rather than assuming, in two halves that have to be
//! asked together:
//!
//! 1. **Does the base branch require a human approval?** Read from the
//!    branch's protection rules *and* from the rulesets in force on it — the
//!    modern mechanism, which the classic protection endpoint reports as a
//!    404 and this once read as "unprotected".
//! 2. **Does this PR have one?** Read from GitHub's own `reviewDecision`
//!    for the PR. Protection describes the branch, not the pull request: it
//!    still says an approving review is required after one has been given,
//!    so answering only the first question refused an approved PR forever.
//!
//! A requirement that is unmet holds with
//! [`MergeHold::HumanApprovalRequired`]. Autopilot is not the reviewer of
//! record there and cannot become one; the honest outcome is an open PR and
//! a notified human. A requirement that is *met* is not a hold — the human
//! supplied exactly what the rule asked for.
//!
//! That hold, when it waits only on an approval
//! ([`MergeHold::awaits_approval`]), alone among them does **not** move the
//! issue to `agent:blocked` (#346): its labels are left as they are, so an
//! `agent:ready` issue stays in the next `advance --merge` pass, which
//! re-reads `reviewDecision` — and the approval by itself is what lets the
//! merge through. A human who requested changes (`CHANGES_REQUESTED`) is not
//! waiting on an approval, and that hold goes to `agent:blocked` like any
//! other. See [`HoldDisposition`].
//!
//! The guard runs before the mergeability check, because GitHub reports
//! `mergeStateStatus: BLOCKED` for a PR whose only problem is the missing
//! approval: asking about mergeability first made this guard unreachable in
//! the one configuration it exists for, and handed the human a symptom
//! instead of a cause.
//!
//! Protection that *cannot be read* holds too — see
//! [`super::gh::BranchProtection::Unknown`].

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::gh::{self, BranchProtection, GhRunner, MergeStrategy, PrSnapshot};
use super::labels::{self, AgentLabel};
use super::lineage::MAX_LINEAGE_FIELD_CHARS;
use super::review::{decide_merge, MergeDecision, RecordedReviewSummary, ReviewJudgment};
use super::scrub::scrub_and_bound;
use super::{
    validate_repo, zero_embedding, IssueRef, ADDED_BY, ISSUE_ENTITY_TYPE, MAX_ISSUE_EDGES, ROOM,
    WING,
};
use crate::autopilot::evidence_report::Report;
use crate::db::knowledge_graph::KnowledgeGraph;
use crate::db::schema::Database;
use crate::error::MemoryError;

/// The most characters an issue comment this module posts may contain.
///
/// GitHub's own limit is 65,536; this is deliberately well under it so that
/// the bound is ours and is hit predictably, rather than GitHub's and hit as
/// a failed API call at the worst possible moment. An exhaustion summary that
/// needs more than this has more attempts than a human will read anyway, and
/// the full record is in lineage.
pub const MAX_COMMENT_CHARS: usize = 20_000;

// ── holds ───────────────────────────────────────────────────────────────

/// Why a merge did not happen, at execution time.
///
/// Distinct from [`super::review::HoldReason`], which is about the *review*.
/// The two are composed rather than merged: [`MergeHold::Review`] carries
/// rung 5's answer verbatim, so a human reading a hold can always tell
/// whether the change was judged unfit or the world simply moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "hold", rename_all = "snake_case")]
pub enum MergeHold {
    DeepHumanRequired,
    MissingEvidence,
    ReviewersDisagree,
    VerificationInconclusive,
    /// Rung 5's fail-closed gate said no.
    Review(super::review::HoldReason),
    /// No review has ever been recorded for this issue *and this PR*.
    /// "Infrastructure failure never becomes implicit approval" — and neither
    /// does never having asked.
    NotReviewed,
    /// A review exists but does not record which commit it read, so it cannot
    /// be tied to the commit being merged. Every review recorded before rung
    /// 6 is in this state.
    ReviewHeadUnknown {
        reviewed_at: String,
    },
    /// The PR's head has moved since the review. The IC pushed again, or
    /// somebody did.
    ReviewIsStale {
        reviewed_head: String,
        current_head: String,
    },
    /// The PR is neither open nor merged — closed without merging, most
    /// likely. A merged PR is [`MergeOutcome::AlreadyMerged`], not a hold.
    PrNotOpen {
        state: String,
    },
    /// The PR is a draft. A draft is an explicit "not yet" from whoever set
    /// it, including the IC.
    PrIsDraft,
    /// GitHub does not consider the PR mergeable, or has not finished
    /// deciding. `UNKNOWN` is held on for the same reason `Unknown`
    /// protection is: not-yet-computed is not "yes".
    PrNotMergeable {
        mergeable: String,
        merge_state_status: String,
    },
    /// The PR now targets a different base branch than the one reviewed
    /// against, so the reviewed diff is not the diff that would land.
    BaseBranchMismatch {
        reviewed_base: String,
        current_base: String,
    },
    /// The base branch requires an approving human review, and this PR does
    /// not have one.
    HumanApprovalRequired {
        base: String,
        required_approving_review_count: u64,
        /// A CODEOWNERS approval is required, independent of the count.
        require_code_owner_reviews: bool,
        enforce_admins: bool,
        /// GitHub's `reviewDecision` for this PR at the time of the hold —
        /// `REVIEW_REQUIRED`, `CHANGES_REQUESTED`, or empty. Carried so the
        /// comment can tell a human whether nobody has reviewed yet or
        /// somebody has asked for changes, which are different next steps,
        /// and so that a move between them counts as a *changed* hold and is
        /// commented on again rather than deduplicated away.
        review_decision: String,
    },
    /// The base branch's protection rules could not be read.
    ProtectionUnknown {
        detail: String,
    },
    /// `gh pr merge` itself refused, and a re-read confirmed the PR is still
    /// open — so the merge definitely did not land.
    MergeCommandFailed {
        detail: String,
    },
    /// `gh pr merge` failed *and* the PR's state could not be re-read, so
    /// whether the merge landed is genuinely unknown.
    ///
    /// Its own variant because the honest thing to say is the whole point.
    /// `gh pr merge` deletes the head branch *after* performing the merge,
    /// so a failure there can sit on top of a completed merge; the re-read
    /// exists to tell those apart, and when the re-read itself fails —
    /// a rate limit, a dropped socket, a `gh` that is suddenly gone — the
    /// module knows nothing. Reporting `MergeCommandFailed` there told a
    /// human "PR #N was not merged" about a PR that may well be merged,
    /// which is the fail-closed rule inverted: an unanswered question became
    /// a definite negative claim.
    MergeResultUnknown {
        detail: String,
        read_failure: String,
    },
}

impl MergeHold {
    /// One line, for a comment and for the CLI's text output.
    pub fn summary(&self) -> String {
        match self {
            // Delegated, not `{:?}`: two of `HoldReason`'s variants carry
            // payloads, and Debug-formatting them put
            // `ClassMismatch { dispatch_class: "documentation", .. }` into a
            // comment written for a human.
            MergeHold::DeepHumanRequired => {
                "Deep requires a human to merge on GitHub. Approval or re-adding agent:ready \
                 alone cannot authorize Autopilot"
                    .into()
            }
            MergeHold::MissingEvidence => {
                "required review evidence is missing, incomplete or no longer matches the \
                 live PR and review settings"
                    .into()
            }
            MergeHold::ReviewersDisagree => {
                "reviewers disagree about whether this change can land".into()
            }
            MergeHold::VerificationInconclusive => {
                "focused verification was skipped or inconclusive".into()
            }
            MergeHold::Review(reason) => reason.summary(),
            MergeHold::NotReviewed => {
                "no review has been recorded for this PR, and gates alone never authorize a merge"
                    .to_string()
            }
            MergeHold::ReviewHeadUnknown { reviewed_at } => format!(
                "the review recorded at {reviewed_at} does not name the commit it read, \
so it cannot be tied to this PR's head"
            ),
            MergeHold::ReviewIsStale {
                reviewed_head,
                current_head,
            } => format!(
                "the PR head moved after the review: reviewed {}, now {}",
                short_sha(reviewed_head),
                short_sha(current_head)
            ),
            MergeHold::PrNotOpen { state } => format!("the PR is {state}, not open"),
            MergeHold::PrIsDraft => "the PR is a draft".to_string(),
            MergeHold::PrNotMergeable {
                mergeable,
                merge_state_status,
            } => format!(
                "GitHub reports mergeable={mergeable}, mergeStateStatus={merge_state_status}"
            ),
            MergeHold::BaseBranchMismatch {
                reviewed_base,
                current_base,
            } => format!(
                "the PR was reviewed against {reviewed_base} but now targets {current_base}"
            ),
            MergeHold::HumanApprovalRequired {
                base,
                required_approving_review_count,
                require_code_owner_reviews,
                enforce_admins,
                review_decision,
            } => {
                // Rendered from whichever requirement actually applies. A
                // count of zero with code owners required is a real
                // configuration, and "requires 0 approving review(s)" would
                // read to a human as though nothing were wrong.
                let requirement = match (
                    *required_approving_review_count,
                    *require_code_owner_reviews,
                ) {
                    (0, _) => "an approving review from a code owner".to_string(),
                    (n, false) => format!("{n} approving review(s)"),
                    (n, true) => format!("{n} approving review(s), including a code owner's"),
                };
                format!(
                    "{base} requires {requirement}{}, which Autopilot cannot supply{}",
                    if *enforce_admins {
                        " and enforces the rule on administrators too"
                    } else {
                        ""
                    },
                    if review_decision.is_empty() {
                        String::new()
                    } else {
                        format!(" (GitHub currently reports {review_decision})")
                    }
                )
            }
            MergeHold::ProtectionUnknown { detail } => {
                format!("the base branch's protection rules could not be read: {detail}")
            }
            MergeHold::MergeCommandFailed { detail } => format!("`gh pr merge` failed: {detail}"),
            MergeHold::MergeResultUnknown {
                detail,
                read_failure,
            } => format!(
                "`gh pr merge` failed ({detail}) and the pull request's state could not be \
re-read afterwards ({read_failure}), so whether the merge landed is unknown — check the \
pull request before doing anything else"
            ),
        }
    }

    /// The comment's opening line.
    ///
    /// Varies by hold because one of them must not assert a negative: for
    /// [`MergeHold::MergeResultUnknown`] the module does not know whether
    /// the merge happened, and "PR #7 was not merged" would be a claim it
    /// cannot support.
    fn headline(&self, pr_number: u64) -> String {
        match self {
            MergeHold::MergeResultUnknown { .. } => {
                format!("**Autopilot: PR #{pr_number} may or may not have been merged.**")
            }
            // No merge was attempted, so "was not merged" would describe
            // something that did not happen.
            MergeHold::Review(super::review::HoldReason::ReviewRoundsExhausted {
                rounds, ..
            }) => format!(
                "**Autopilot: PR #{pr_number} is held for a human after {rounds} review round{}.**",
                if *rounds == 1 { "" } else { "s" }
            ),
            _ => format!("**Autopilot: PR #{pr_number} was not merged.**"),
        }
    }

    /// Whether this is the review-round limit's hold (#404).
    ///
    /// The one definition every reader uses — where [`finish`] posts the
    /// comment, the order it writes the label and the record in, and the
    /// wording [`render_hold_comment_with_rounds`] picks — so the routing
    /// and the text cannot drift apart.
    pub fn is_round_limit(&self) -> bool {
        matches!(
            self,
            MergeHold::Review(super::review::HoldReason::ReviewRoundsExhausted { .. })
        )
    }

    /// Whether this hold is waiting on nothing but a human approving the PR —
    /// the one hold that leaves the issue's labels alone (#346; see
    /// [`HoldDisposition::AwaitsApproval`]).
    ///
    /// Not every [`MergeHold::HumanApprovalRequired`]. `CHANGES_REQUESTED`
    /// means a human objected: nothing in Autopilot will make the change
    /// they asked for, so telling them "approving is all it needs" would be
    /// false, and re-reading the PR every pass would wait on an approval
    /// nobody intends to give. That one goes to `agent:blocked` like any
    /// other hold.
    ///
    /// The single definition both readers use — [`hold_disposition`], and
    /// `advance`'s burst-limit accounting — so the label that keeps the issue
    /// in the pass and the rule that makes re-reading it free cannot drift.
    pub fn awaits_approval(&self) -> bool {
        matches!(
            self,
            MergeHold::HumanApprovalRequired { review_decision, .. }
                if !review_decision.eq_ignore_ascii_case("CHANGES_REQUESTED")
        )
    }

    /// Whether this hold leaves the pull request open.
    ///
    /// A positive list, not an exclusion list. Written as "everything except
    /// `MergeResultUnknown`" it told a human "**The pull request stays
    /// open**" three lines under "the PR is CLOSED, not open" — a hold whose
    /// entire content is that the PR is *not* open. Enumerating the holds
    /// that genuinely leave it open means a variant added later has to opt
    /// in rather than inherit a claim that may not be true of it.
    fn pr_definitely_still_open(&self) -> bool {
        matches!(
            self,
            MergeHold::Review(_)
                | MergeHold::DeepHumanRequired
                | MergeHold::MissingEvidence
                | MergeHold::ReviewersDisagree
                | MergeHold::VerificationInconclusive
                | MergeHold::NotReviewed
                | MergeHold::ReviewHeadUnknown { .. }
                | MergeHold::ReviewIsStale { .. }
                | MergeHold::PrIsDraft
                | MergeHold::PrNotMergeable { .. }
                | MergeHold::BaseBranchMismatch { .. }
                | MergeHold::HumanApprovalRequired { .. }
                | MergeHold::ProtectionUnknown { .. }
                | MergeHold::MergeCommandFailed { .. }
        )
    }
}

/// First 8 characters of a SHA, or the whole string if it is shorter.
pub(crate) fn short_sha(sha: &str) -> String {
    sha.chars().take(8).collect()
}

// ── outcome ─────────────────────────────────────────────────────────────

/// What [`execute_merge`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MergeOutcome {
    /// The PR was merged.
    Merged {
        strategy: MergeStrategy,
        head_sha: String,
    },
    /// Every guard passed but `dry_run` was set, so nothing was written to
    /// GitHub. Reported as its own variant rather than as a `Merged` with a
    /// flag, so no consumer can mistake a rehearsal for a merge.
    WouldMerge {
        strategy: MergeStrategy,
        head_sha: String,
    },
    /// The PR was already merged before Autopilot got here — by a human, or
    /// by an earlier run whose `gh pr merge` landed the merge and then failed
    /// on a later step.
    ///
    /// Not a [`MergeHold`], and that is the whole reason it exists. A hold
    /// means "this PR is still open and waiting on somebody"; routing an
    /// already-merged PR through one made Autopilot post *"PR #7 was not
    /// merged … the pull request stays open and is labeled `agent:blocked`"*
    /// on a PR that was merged and closed, and park the issue in the one
    /// label that auto-resumes — re-queueing work that had already landed.
    AlreadyMerged { head_sha: String },
    /// The PR was not merged, and why.
    Held(MergeHold),
}

impl MergeOutcome {
    /// Whether *this run* performed the merge. Deliberately excludes
    /// [`MergeOutcome::AlreadyMerged`]: the audit trail's question is what
    /// Autopilot did, and "found it merged" is not "merged it".
    pub fn merged(&self) -> bool {
        matches!(self, MergeOutcome::Merged { .. })
    }

    /// Whether the PR is merged now, however it got that way. The question
    /// the *label* transition asks, as against the one the record asks.
    pub fn landed(&self) -> bool {
        matches!(
            self,
            MergeOutcome::Merged { .. } | MergeOutcome::AlreadyMerged { .. }
        )
    }

    /// The hold, if this outcome is one.
    pub fn hold(&self) -> Option<&MergeHold> {
        match self {
            MergeOutcome::Held(h) => Some(h),
            _ => None,
        }
    }
}

/// The full result of one merge attempt.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergeExecution {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Report>,
    #[serde(serialize_with = "serialize_issue")]
    pub issue: IssueRef,
    pub pr_number: u64,
    /// Flattened, for the reason [`super::stagnation::ExhaustExecution`]'s
    /// twin field is: [`MergeOutcome`] is already internally tagged on
    /// `"outcome"`, so nesting it under a field of the same name emitted
    /// `{"outcome":{"outcome":"merged",…}}` — a doubly-nested key nothing
    /// asked for.
    #[serde(flatten)]
    pub outcome: MergeOutcome,
    /// The PR as GitHub described it, when we got far enough to ask.
    pub snapshot: Option<PrSnapshot>,
    /// The label transition applied to the issue. `None` when no `agent:*`
    /// label was touched — a dry run, a hold on an already-exhausted issue,
    /// or a hold waiting on a pull-request approval.
    pub label_plan: Option<labels::LabelPlan>,
    /// Why the label transition did not happen, when the outcome was a
    /// merge and the label write failed.
    ///
    /// A merge cannot be undone, so its report must survive a later failure
    /// rather than being replaced by one. `None` on every other outcome,
    /// where a label failure is still an `Err`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_error: Option<String>,
    /// Whether the PR had landed or closed, but another one is, or may be, open on its
    /// branch. The labels and the worktree are then left for that one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub branch_in_use: bool,
    /// Whether a notification comment was posted.
    pub commented: bool,
    /// Whether a *new* merge record was appended, as against this attempt
    /// matching the one already at the head of this PR's history. A poll
    /// loop on an unchanging hold appends nothing after its first pass.
    pub record_appended: bool,
    /// Whether this attempt was rehearsed: nothing written to GitHub, and
    /// recorded on the dry-run footing. Taken from the request `finish` ran
    /// on, so a round-limited request whose other outcomes are rehearsed
    /// (`RoundLimit::rehearse_other_outcomes`) reports `true` for a PR found
    /// merged or closed, and `false` for the hold it posted for real. A
    /// caller that did not ask for merges reads this, not its own flag, to
    /// tell a real write from a rehearsal (#404).
    pub rehearsed: bool,
    /// The drawer id of the new or reused audit record. Repeated observations
    /// of a landed commit retain the evidence recovered during cleanup, even
    /// when the current caller supplies no gate assertion. A storage failure
    /// returns `Err` before this report is built.
    pub record_drawer_id: String,
}

pub(crate) fn serialize_issue<S: serde::Serializer>(
    issue: &IssueRef,
    s: S,
) -> Result<S::Ok, S::Error> {
    s.serialize_str(&issue.canonical())
}

/// The review-round limit a caller found reached (#404): the PR's
/// consecutive `needs_changes` rounds, and the limit they reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundLimit {
    pub rounds: u32,
    pub limit: u32,
    /// The caller did not ask for merges to be executed, so any outcome
    /// OTHER than the round-limit hold is rehearsed: recorded on the dry-run
    /// footing, with nothing written to GitHub. `advance` without `--merge`
    /// still holds for real at the limit, because nothing else will tell a
    /// human; a PR found merged or closed meanwhile is not that hold.
    pub rehearse_other_outcomes: bool,
}

/// Inputs to [`execute_merge`].
pub struct MergeRequest<'a> {
    pub issue: &'a IssueRef,
    pub pr_number: u64,
    /// Whether the repo's approved gate is green **right now**. Supplied by
    /// the caller for exactly the reason [`super::review::decide_merge`]
    /// takes it as a parameter: this module never runs a gate, and making the
    /// caller state it keeps "we merged without checking" inexpressible.
    pub gate_green: bool,
    pub strategy: MergeStrategy,
    /// Whether to delete the head branch after a successful merge.
    pub delete_branch: bool,
    /// Perform every check and every read, write nothing. The rehearsal an
    /// irreversible action deserves.
    pub dry_run: bool,
    /// Set when [`super::remediate::arm_remediation`] answered
    /// `RoundLimitReached` (#404). The request then holds with
    /// `HoldReason::ReviewRoundsExhausted` unless the PR is already merged or
    /// closed: the guard sits after those two checks and ahead of the review
    /// lookup in [`evaluate`], so no stored verdict can carry such a request
    /// to `gh pr merge`. `None` everywhere else, including `ironmem autopilot
    /// merge`.
    pub round_limit: Option<RoundLimit>,
}

// ── execution ───────────────────────────────────────────────────────────

/// Reconcile terminal state for legacy callers. Use [`standalone`] for live merges.
///
/// Never returns `Ok` with a merge that skipped a guard: every early return
/// below is a hold, and the `gh pr merge` call is reachable only by falling
/// through all of them — the same shape as
/// [`super::review::decide_merge`]'s.
pub fn execute_merge(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    request: &MergeRequest,
) -> Result<MergeExecution, MemoryError> {
    // There is no checkout or policy here. A legacy API call can still
    // reconcile a landed PR and apply a hold, never authorize a new merge.
    execute_guarded(
        db,
        gh_runner,
        request,
        None,
        false,
        |_, _| Ok((None, Some(MergeHold::MissingEvidence))),
        |_| Ok(()),
    )
}

/// Standalone callers take the same lock as review. Advance holds it already.
pub fn standalone(
    db: &Database,
    gh: &mut dyn GhRunner,
    request: &MergeRequest,
    source: &std::path::Path,
    settings: &super::coordinator::Settings,
) -> Result<MergeExecution, MemoryError> {
    let _lock = super::issue_lock::lock_for_run(source, request.issue)?;
    let execution = execute_live(db, gh, request, source, settings, None)
        .map_err(super::coordinator::without_record_contents)?;
    // `advance` may not list the issue again, and a later run would pay for a
    // fix that nobody needs. Not propagated: the merge itself is finished.
    let ended = execution.outcome.landed()
        || matches!(execution.outcome.hold(), Some(MergeHold::PrNotOpen { .. }));
    if ended && !request.dry_run {
        end_landed_fix(db, request);
    }
    Ok(execution)
}

/// Refuse to go on with an issue that a person took back since the pass listed
/// it, or whose repository's gate is no longer approved.
pub(super) fn still_queued(
    db: &Database,
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
) -> Result<(), MemoryError> {
    if !super::gate_config::is_gate_config_approved(db, &issue.repo)? {
        return Err(MemoryError::NotReady(format!(
            "the gate of {} is no longer approved",
            issue.repo
        )));
    }
    gh::require_ready(gh, issue)
}

/// [`still_queued`], and the gate that the issue's green commit passed is still
/// the approved one.
pub(super) fn still_ready(
    db: &Database,
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
) -> Result<(), MemoryError> {
    still_queued(db, gh, issue)?;
    passed_approved_gate(db, issue)
}

fn passed_approved_gate(db: &Database, issue: &IssueRef) -> Result<(), MemoryError> {
    let approved = super::run::approved_gate_commands(db, &issue.repo)?;
    let approved = super::gate_config::commands_sha256(&approved);
    if super::lineage::green_gate(db, issue)?.is_some_and(|passed| passed != approved) {
        return Err(MemoryError::NotReady(format!(
            "another gate was approved for {} since {} passed one. `ironmem autopilot regate {} {}` \
             runs the new gate on the PR. If a fix is armed, the next attempt runs it, or \
             `ironmem autopilot remediate --clear` ends the fix",
            issue.repo,
            issue.canonical(),
            issue.repo,
            issue.number
        )));
    }
    Ok(())
}

fn end_landed_fix(db: &Database, request: &MergeRequest) {
    if let Err(error) =
        super::remediate::withdraw_for_ended_pr(db, request.issue, request.pr_number)
    {
        let error = super::coordinator::without_record_contents(error);
        tracing::warn!(issue = %request.issue.canonical(), %error, "could not end the fix of a PR that ended");
    }
}

pub(super) fn execute_live(
    db: &Database,
    gh: &mut dyn GhRunner,
    request: &MergeRequest,
    source: &std::path::Path,
    settings: &super::coordinator::Settings,
    advance_snapshot: Option<&super::snapshot::SnapshotKey>,
) -> Result<MergeExecution, MemoryError> {
    let ended = std::cell::RefCell::new(None);
    // Standalone, the gate was green for the commit that was reviewed. A
    // landed PR is recorded even if its assessment cannot be read.
    let reviewed_head = || {
        let issue = request.issue;
        crate::autopilot::assessment::latest(db, &issue.repo, issue.number, request.pr_number)
            .ok()
            .flatten()
            .map(|a| a.key.head)
    };
    let gated = advance_snapshot
        .map(|key| key.head.clone())
        .or_else(reviewed_head);
    let result = execute_live_once(
        db,
        gh,
        request,
        source,
        settings,
        advance_snapshot,
        gated.as_deref(),
        &ended,
    );
    let reviewed = ended.borrow().clone();
    if result.is_ok() || reviewed.is_none() {
        return result;
    }
    // The PR closed or merged between two reads, so nothing was written yet.
    // Read it once more to record how it ended.
    execute_live_once(
        db,
        gh,
        request,
        source,
        settings,
        advance_snapshot,
        gated.as_deref().or(reviewed.as_deref()),
        &ended,
    )
}

/// `ended` is set to the head the first read saw if the PR stopped being open
/// after it.
#[allow(clippy::too_many_arguments)]
fn execute_live_once(
    db: &Database,
    gh: &mut dyn GhRunner,
    request: &MergeRequest,
    source: &std::path::Path,
    settings: &super::coordinator::Settings,
    advance_snapshot: Option<&super::snapshot::SnapshotKey>,
    gated_head: Option<&str>,
    ended: &std::cell::RefCell<Option<String>>,
) -> Result<MergeExecution, MemoryError> {
    use crate::autopilot::snapshot::Live;
    use crate::autopilot::{assessment, coordinator, evidence};
    let no_longer_open = |head: &str| {
        *ended.borrow_mut() = Some(head.to_owned());
        MemoryError::NotReady("The PR is no longer open. Run the command again".into())
    };
    let confirmed = std::cell::RefCell::new(None);
    let guard = |gh: &mut dyn GhRunner, pr: &PrSnapshot| {
        let issue = request.issue;
        let missing = Some(MergeHold::MissingEvidence);
        let Some(a) = assessment::latest(db, &issue.repo, issue.number, request.pr_number)? else {
            return Ok((None, missing));
        };
        // An unfinished review needs another run, not a human. Under advance
        // that is a PR that closed during its review and was then reopened.
        if !a.is_settled() && request.round_limit.is_none() {
            // Another run cannot replace a round that is gone. That holds.
            coordinator::check_history(db, &a.key)?;
            return Err(MemoryError::NotReady(
                "The last review was set aside before it finished. Review the PR again".into(),
            ));
        }
        let decision = evidence::decide_stored(db, &a.key, settings.selected())?;
        let (mut report, hold) = Report::load(db, &a, settings.selected(), decision)?;
        // Say which reviewer Opus replaced only once the settings are known
        // to be the ones this assessment ran under.
        let replaced = report.replaced.take();
        let mut report = Some(report);
        if request.round_limit.is_some() {
            return Ok((report, None));
        }
        if a.key.head != pr.head_ref_oid {
            return Ok((
                report,
                Some(MergeHold::ReviewIsStale {
                    reviewed_head: a.key.head,
                    current_head: pr.head_ref_oid.clone(),
                }),
            ));
        }
        if a.key.base_branch != pr.base_ref_name {
            return Ok((
                report,
                Some(MergeHold::BaseBranchMismatch {
                    reviewed_base: a.key.base_branch,
                    current_base: pr.base_ref_name.clone(),
                }),
            ));
        }
        // A finding nobody could verify goes to a human. Decide that before
        // the live read, which fails when a new base is not fetched yet.
        // So does a PR that keeps changing, whatever the votes were.
        if advance_snapshot == Some(&a.key)
            && (coordinator::kept_changing(&a)
                || (hold.is_some()
                    && evidence::has_unverified_finding(db, &a, settings.selected())?))
        {
            // This pass resolved the snapshot under these same settings.
            if let Some(report) = &mut report {
                report.replaced = replaced;
            }
            return Ok((report, hold.or(missing)));
        }
        // Never remove a ready label because GitHub or the local source
        // could not be read. A verified mismatch below is a different case.
        let live = match coordinator::resolve(gh, source, issue, request.pr_number, settings) {
            Ok(live) => live,
            Err(err) => {
                // A merge can leave nothing to resolve: an empty diff, or a
                // base that is gone or not fetched yet.
                let now = gh::pr_snapshot(gh, &issue.repo, request.pr_number);
                if now.is_ok_and(|now| !now.state.eq_ignore_ascii_case("open")) {
                    return Err(no_longer_open(&pr.head_ref_oid));
                }
                return Err(MemoryError::NotReady(err.to_string()));
            }
        };
        if !live.is_open() {
            return Err(no_longer_open(&pr.head_ref_oid));
        }
        if live.key() != &a.key {
            // Only advance can buy a replacement review next pass. A base
            // tip moving under that pass must not remove agent:ready.
            if advance_snapshot == Some(&a.key) && a.key.only_base_changed(live.key()) {
                return Err(MemoryError::NotReady(
                    "PR base changed during review. Retry advance for a fresh assessment".into(),
                ));
            }
            return Ok((report, missing));
        }
        if let Some(report) = &mut report {
            report.replaced = replaced;
        }
        let reviews = assessment::review_results(db, &a.key, a.round)?;
        let mut selection = live.selection().clone();
        for r in &reviews {
            selection.reviewer_risk(r.result.judgment.risk_class);
        }
        if selection.tier() > a.tier
            || assessment::latest(db, &issue.repo, issue.number, request.pr_number)?.as_ref()
                != Some(&a)
        {
            return Ok((report, missing));
        }
        if hold.is_some() {
            return Ok((report, hold));
        }
        if decision == evidence::Decision::Remediate {
            return Ok((
                report,
                Some(MergeHold::Review(super::review::HoldReason::NeedsChanges)),
            ));
        }
        let aggregate = evidence::aggregate(&reviews, decision);
        // The aggregate used by the existing class guard must agree with
        // the current independent reviews, even if another writer added a
        // different legacy drawer at the same SHA.
        let valid = latest_review_for_pr(db, issue, request.pr_number)?.is_some_and(|r| {
            r.risk_class == aggregate.risk_class
                && r.verdict == aggregate.verdict
                && r.head_sha.as_ref() == Some(&a.key.head)
                && r.base_branch.as_ref() == Some(&a.key.base_branch)
        });
        *confirmed.borrow_mut() = Some(live);
        Ok((report, if valid { None } else { missing }))
    };
    // GitHub's merge call can pin the head but not the base, so compare the
    // whole snapshot once more just before it. A base that moves after this
    // read is only caught by a branch rule that requires up-to-date branches.
    let confirm = |gh: &mut dyn GhRunner| {
        let confirmed = confirmed.borrow();
        let live = confirmed
            .as_ref()
            .ok_or_else(|| MemoryError::Validation("the snapshot was not confirmed".into()))?;
        // Reviews can take long enough for a person to take the issue back.
        // One who runs `merge` by hand has already decided. This comes first,
        // so that nothing is between the last look at the base and the merge.
        let queued = match advance_snapshot {
            Some(_) => still_ready(db, gh, request.issue),
            None => Ok(()),
        };
        match live
            .live(gh, request.issue)
            .map_err(|e| MemoryError::NotReady(e.to_string()))?
        {
            // GitHub took a while to answer. Reading the gate again does not.
            Live::Unchanged => queued.and_then(|()| match advance_snapshot {
                Some(_) => passed_approved_gate(db, request.issue),
                None => Ok(()),
            }),
            Live::NotOpen => Err(no_longer_open(&live.key().head)),
            Live::BaseMoved | Live::Changed => Err(MemoryError::NotReady(
                "The PR changed just before the merge. Run the command again".into(),
            )),
        }
    };
    execute_guarded(
        db,
        gh,
        request,
        gated_head,
        advance_snapshot.is_some(),
        guard,
        confirm,
    )
}

type EvidenceResult = Result<(Option<Report>, Option<MergeHold>), MemoryError>;

/// Missing or inconsistent evidence is a hold. Preserve operational errors
/// so a transient failure cannot remove an issue from the ready queue.
pub(super) fn read_evidence<T>(
    issue: &IssueRef,
    pr: u64,
    result: Result<T, MemoryError>,
) -> Result<Option<T>, MemoryError> {
    match result {
        Err(MemoryError::Validation(reason)) => {
            let detail = scrub_and_bound(&reason, MAX_LINEAGE_FIELD_CHARS);
            tracing::warn!(issue = %issue.canonical(), pr, reason = ?detail.text, "invalid Autopilot review evidence");
            Ok(None)
        }
        Err(MemoryError::Json(error)) => {
            // Deserializer messages may quote untrusted record contents.
            tracing::warn!(issue = %issue.canonical(), pr, category = ?error.classify(), line = error.line(), column = error.column(),
                "invalid Autopilot review evidence JSON");
            Ok(None)
        }
        other => other.map(Some),
    }
}

fn execute_guarded(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    request: &MergeRequest,
    gated_head: Option<&str>,
    from_queue: bool,
    guard: impl FnOnce(&mut dyn GhRunner, &PrSnapshot) -> EvidenceResult,
    confirm: impl FnOnce(&mut dyn GhRunner) -> Result<(), MemoryError>,
) -> Result<MergeExecution, MemoryError> {
    validate_repo(&request.issue.repo)?;
    let mut evidence = None;
    let mut seen = None;
    let (outcome, snapshot) = evaluate(
        db,
        gh_runner,
        request,
        |gh, pr| {
            seen = Some(pr.head_ref_oid.clone());
            let (report, hold) = read_evidence(request.issue, request.pr_number, guard(gh, pr))?
                .unwrap_or((None, Some(MergeHold::MissingEvidence)));
            evidence = report;
            Ok(hold)
        },
        confirm,
    )?;
    // A person can land a commit the caller never read. Its gate result says
    // nothing about that commit, so do not record one for it.
    let gated_head = gated_head.or(seen.as_deref());
    let other_commit = matches!(&outcome, MergeOutcome::AlreadyMerged { head_sha }
        if gated_head.is_none_or(|head| !head.eq_ignore_ascii_case(head_sha)));
    let request = &MergeRequest {
        gate_green: request.gate_green && !other_commit,
        ..*request
    };
    // Nor does the evidence.
    let evidence = evidence.filter(|_| !other_commit);
    // #404: a request that sets `rehearse_other_outcomes` is real for the
    // round-limit hold and for nothing else. `evaluate` returns before
    // anything that writes when a round limit is set, so rehearsing here, in
    // `finish`, is the whole difference: a PR found merged or closed is
    // recorded as a rehearsal and nothing is written to GitHub.
    if request
        .round_limit
        .is_some_and(|limit| limit.rehearse_other_outcomes)
        && !outcome.hold().is_some_and(MergeHold::is_round_limit)
    {
        let rehearsal = MergeRequest {
            dry_run: true,
            ..*request
        };
        return finish(
            db, gh_runner, &rehearsal, from_queue, outcome, snapshot, evidence,
        );
    }
    finish(
        db, gh_runner, request, from_queue, outcome, snapshot, evidence,
    )
}

/// Run every guard and report what the merge *is*, performing the merge
/// itself but none of the bookkeeping around it.
///
/// Split from [`finish`] so each guard reads as its own answer —
/// `return Ok((MergeOutcome::Held(MergeHold::PrIsDraft), Some(snapshot)))` —
/// rather than burying the reason three arguments into a five-line call.
/// [`execute_merge`] is then the whole shape in two lines: decide, then
/// record and notify exactly once.
///
/// The `gh pr merge` call is reachable only by falling through every guard
/// below, the same construction [`super::review::decide_merge`] uses.
fn evaluate(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    request: &MergeRequest,
    guard: impl FnOnce(&mut dyn GhRunner, &PrSnapshot) -> Result<Option<MergeHold>, MemoryError>,
    confirm: impl FnOnce(&mut dyn GhRunner) -> Result<(), MemoryError>,
) -> Result<(MergeOutcome, Option<PrSnapshot>), MemoryError> {
    // 1. The PR as GitHub sees it now — before any storage guard, and that
    //    ordering is load-bearing.
    //
    //    This read used to come third, after the review lookup and rung 5's
    //    gate, so that a PR with no recorded review could be refused without
    //    a single API call. That saving bought a wrong answer: an
    //    already-merged PR whose review was missing, or whose gate had since
    //    gone red, or whose reviewer said `needs_changes` before a human
    //    merged it anyway, never reached the merged check at all. It was
    //    told "PR #N was not merged … the pull request stays open" and
    //    parked in `agent:blocked`, which auto-resumes. Three reachable
    //    paths, all of them saying something false about a PR that had
    //    landed.
    //
    //    One `gh pr view` is a cheap price for never asserting the state of
    //    a pull request without having looked at it.
    let snapshot = gh::pr_snapshot(gh_runner, &request.issue.repo, request.pr_number)?;

    if snapshot.state.eq_ignore_ascii_case("merged") {
        let head_sha = snapshot.head_ref_oid.clone();
        return Ok((MergeOutcome::AlreadyMerged { head_sha }, Some(snapshot)));
    }

    // 2. Is it open? Directly after the merged check and *before* the
    //    storage guards, for the same reason the snapshot itself moved to
    //    the front: every hold below this line describes a pull request that
    //    is still open — "the review is stale", "the base moved", "nobody
    //    reviewed it" — and the comment those holds render says so in as
    //    many words. Reached on a closed PR, they told a human "**The pull
    //    request stays open**" about a PR somebody had closed. Whether it is
    //    open is knowable here, from a snapshot already in hand, so no hold
    //    that assumes it should be reachable before it is checked.
    if !snapshot.state.eq_ignore_ascii_case("open") {
        let state = snapshot.state.clone();
        return Ok((
            MergeOutcome::Held(MergeHold::PrNotOpen { state }),
            Some(snapshot),
        ));
    }

    // 2a. The review-round limit (#404). Ahead of the review lookup and of
    //     every guard that can fall through to the merge, so a request that
    //     carries it cannot merge whatever the stored review says. Below the
    //     merged and open checks, so the comment's "stays open" is still
    //     true of the PR it is posted on.
    //
    //     Any guard added above this one must not write. A round-limited
    //     request may arrive with `dry_run: false` from a caller that did not
    //     ask for merges (`advance` without `--merge`); only `finish`, after
    //     `RoundLimit::rehearse_other_outcomes` has been applied, may write.
    if let Some(RoundLimit { rounds, limit, .. }) = request.round_limit {
        // Attach the report without giving any other policy decision
        // precedence over this absolute hold. No merge can be attempted.
        let _ = guard(gh_runner, &snapshot)?;
        let reason = super::review::HoldReason::ReviewRoundsExhausted { rounds, limit };
        return Ok((
            MergeOutcome::Held(MergeHold::Review(reason)),
            Some(snapshot),
        ));
    }

    // 2b. After terminal state and the absolute round limit, before any
    // legacy verdict. Missing/stale evidence, reviewer disagreement,
    // inconclusive checks and Deep all block the issue (exhausted stays
    // exhausted). None is an approval-only wait. A reproduced defect
    // reaches the existing needs-changes path, rehearsed while armed.
    if let Some(hold) = guard(gh_runner, &snapshot)? {
        return Ok((MergeOutcome::Held(hold), Some(snapshot)));
    }

    // 3. The review.
    let Some(review) = latest_review_for_pr(db, request.issue, request.pr_number)? else {
        return Ok((MergeOutcome::Held(MergeHold::NotReviewed), Some(snapshot)));
    };

    // 4. Rung 5's gate, re-derived against the *present* gate state.
    //
    //    Built directly, with no fabricated fields: `decide_merge` takes
    //    exactly the three facts it decides on, so this layer supplies
    //    everything the decision needs rather than padding a wider struct
    //    with `None`s it has no way to know.
    let decision = decide_merge(
        request.gate_green,
        &review.dispatch_class,
        ReviewJudgment {
            process_success: review.process_success,
            verdict: review.verdict,
            risk_class: review.risk_class,
        },
    );
    if let MergeDecision::HoldForHuman(reason) = decision {
        return Ok((
            MergeOutcome::Held(MergeHold::Review(reason)),
            Some(snapshot),
        ));
    }

    if snapshot.is_draft {
        return Ok((MergeOutcome::Held(MergeHold::PrIsDraft), Some(snapshot)));
    }

    // 5. Did the reviewer read *this* commit?
    let Some(reviewed_head) = review.head_sha.clone() else {
        return Ok((
            MergeOutcome::Held(MergeHold::ReviewHeadUnknown {
                reviewed_at: review.recorded_at.clone(),
            }),
            Some(snapshot),
        ));
    };
    if !reviewed_head.eq_ignore_ascii_case(&snapshot.head_ref_oid) {
        let current_head = snapshot.head_ref_oid.clone();
        return Ok((
            MergeOutcome::Held(MergeHold::ReviewIsStale {
                reviewed_head,
                current_head,
            }),
            Some(snapshot),
        ));
    }

    // 6. Is it still the same merge? A retargeted PR was reviewed against a
    //    diff that no longer exists. `None` means the review predates the
    //    field — unknown, so the comparison is skipped rather than reported
    //    as a mismatch; the head-SHA guard above still protects the diff.
    let reviewed_base = review.base_branch.as_deref().unwrap_or_default();
    if !reviewed_base.is_empty() && reviewed_base != snapshot.base_ref_name {
        let hold = MergeHold::BaseBranchMismatch {
            reviewed_base: reviewed_base.to_string(),
            current_base: snapshot.base_ref_name.clone(),
        };
        return Ok((MergeOutcome::Held(hold), Some(snapshot)));
    }

    // 7. Branch protection — the ladder's open question.
    //
    //    **Before** the mergeability guard, and that ordering is the whole
    //    point. GitHub reports `mergeStateStatus: BLOCKED` for a PR that is
    //    merely missing its required approval, so checking mergeability first
    //    made this guard unreachable in exactly the configuration it exists
    //    for: the human got "GitHub reports mergeStateStatus=BLOCKED", which
    //    names a symptom, instead of "main requires 1 approving review(s)",
    //    which names the thing they can do something about.
    //
    //    A rule that *is* satisfied is not a hold. `branch_protection`
    //    describes the branch, not this PR — reading only that refused an
    //    approved PR forever, because the rule still says an approval is
    //    required after one has been given. `reviewDecision` is GitHub's own
    //    answer for this PR, and it accounts for CODEOWNERS as well as the
    //    count, so it is the right question to ask of both requirements.
    let hold = match gh::branch_protection(gh_runner, &request.issue.repo, &snapshot.base_ref_name)?
    {
        BranchProtection::NoHumanApprovalRequired => None,
        BranchProtection::HumanApprovalRequired { .. } if snapshot.human_approved() => None,
        BranchProtection::HumanApprovalRequired {
            required_approving_review_count,
            require_code_owner_reviews,
            enforce_admins,
        } => Some(MergeHold::HumanApprovalRequired {
            base: snapshot.base_ref_name.clone(),
            required_approving_review_count,
            require_code_owner_reviews,
            enforce_admins,
            review_decision: snapshot.review_decision.clone(),
        }),
        BranchProtection::Unknown { detail } => Some(MergeHold::ProtectionUnknown { detail }),
    };
    if let Some(hold) = hold {
        return Ok((MergeOutcome::Held(hold), Some(snapshot)));
    }

    // 8. Would GitHub take the merge at all? Last of the read-only guards,
    //    because it is the least specific: everything above names a cause,
    //    this names only the symptom GitHub reports.
    if !snapshot.mergeable.eq_ignore_ascii_case("mergeable")
        || !mergeable_state_permits(&snapshot.merge_state_status)
    {
        let hold = MergeHold::PrNotMergeable {
            mergeable: snapshot.mergeable.clone(),
            merge_state_status: snapshot.merge_state_status.clone(),
        };
        return Ok((MergeOutcome::Held(hold), Some(snapshot)));
    }

    // 9. Every guard passed.
    let head_sha = snapshot.head_ref_oid.clone();
    if request.dry_run {
        return Ok((
            MergeOutcome::WouldMerge {
                strategy: request.strategy,
                head_sha,
            },
            Some(snapshot),
        ));
    }

    confirm(gh_runner)?;
    let argv = gh::pr_merge_argv_at(
        &request.issue.repo,
        request.pr_number,
        request.strategy,
        request.delete_branch,
        &head_sha,
    );
    // A spawn failure rules out a write. Once gh started, a timeout,
    // wait error or incomplete pipe can hide a successful merge.
    let out = match gh_runner.run(&argv) {
        Ok(output) => output,
        Err(err @ MemoryError::NotFound(_)) => return Err(err),
        Err(err) => gh::GhOutput {
            success: false,
            code: None,
            stdout: String::new(),
            stderr: err.to_string(),
        },
    };
    if !out.success {
        // A non-zero exit is not proof that no merge happened. `gh pr merge`
        // performs the merge and *then* deletes the head branch, so a
        // deletion GitHub refuses — a ruleset that forbids it, a 403 —
        // exits non-zero on a PR that is merged; so does losing the response
        // to a timeout after the mutation applied. Reporting a hold there
        // told a human "PR #N was not merged" about a merged PR and parked
        // the issue in `agent:blocked`, which auto-resumes and re-queues
        // work that has already landed.
        //
        // So: ask. A re-read that says `MERGED` is the authoritative answer
        // and outranks the exit code. A re-read that fails answers nothing,
        // and is discarded rather than propagated — the merge command's own
        // failure is the more useful thing to report.
        let detail = format!(
            "exit {:?}: {}",
            out.code,
            scrub_and_bound(out.stderr.trim(), MAX_LINEAGE_FIELD_CHARS).text
        );
        let after = gh::pr_snapshot(gh_runner, &request.issue.repo, request.pr_number);
        let hold = match after {
            // Merged — but by whom? `--match-head-commit` makes GitHub
            // refuse if the head moved, so a 409 *plus* a merged PR whose
            // head is not the commit we named means somebody else merged a
            // newer commit while we were asking. Reporting that as
            // `Merged` would write "Autopilot merged this" into the audit
            // trail for an action Autopilot did not take, and would pair a
            // `head_sha` we tried to merge with a record naming the one
            // that actually landed.
            Ok(ref s) if s.state.eq_ignore_ascii_case("merged") => {
                let landed = s.head_ref_oid.clone();
                let outcome = if landed.eq_ignore_ascii_case(&head_sha) {
                    MergeOutcome::Merged {
                        strategy: request.strategy,
                        head_sha,
                    }
                } else {
                    MergeOutcome::AlreadyMerged { head_sha: landed }
                };
                return Ok((outcome, after.ok()));
            }
            // The re-read answered and said the PR is still open. The exit
            // code is then the whole story and may be reported as one.
            Ok(ref s) if s.state.eq_ignore_ascii_case("open") => {
                MergeHold::MergeCommandFailed { detail }
            }
            // It answered something else — `CLOSED`, most likely a human
            // closing the PR while the merge was being attempted. Reporting
            // `MergeCommandFailed` there produced a comment claiming "the
            // pull request stays open" about a closed PR, and a record
            // asserting a state nothing had confirmed.
            Ok(ref s) => MergeHold::PrNotOpen {
                state: s.state.clone(),
            },
            // The re-read did not answer. Discarding this error and
            // reporting `MergeCommandFailed` would turn "we could not ask"
            // into "the merge did not happen" — the one inversion this
            // module exists to prevent. The error is carried into the hold
            // so the human sees *both* failures, not just the first.
            Err(ref e) => MergeHold::MergeResultUnknown {
                detail,
                read_failure: scrub_and_bound(&e.to_string(), MAX_LINEAGE_FIELD_CHARS).text,
            },
        };
        return Ok((MergeOutcome::Held(hold), after.ok().or(Some(snapshot))));
    }

    Ok((
        MergeOutcome::Merged {
            strategy: request.strategy,
            head_sha,
        },
        Some(snapshot),
    ))
}

/// Whether GitHub's `mergeStateStatus` permits a merge.
///
/// # A known limitation, stated rather than hidden
///
/// `UNKNOWN` — and [`MergeHold::ProtectionUnknown`] with it — is often
/// *transient*: GitHub has not finished computing the answer and would give
/// a real one seconds later. Rung 6 nonetheless escalates it like every hold
/// but a missing approval, with a comment and `agent:blocked`, because it has no retry or
/// backoff of its own and the alternative is worse: silently declining to
/// notify anybody would leave a genuinely stuck PR spinning with no human
/// ever told. Escalating a self-resolving condition costs one comment, which
/// the dedup bounds to exactly one, and a label a human can clear. That is
/// the right side to err on until a rung adds bounded retries.
///
/// Only `CLEAN` and `UNSTABLE` do. `UNSTABLE` means non-required checks are
/// failing or pending while every *required* one has passed — GitHub will
/// merge it, and refusing would make Autopilot unable to merge in any repo
/// with an optional check. Everything else, `UNKNOWN` included, holds: an
/// answer GitHub has not finished computing is not a yes.
fn mergeable_state_permits(status: &str) -> bool {
    status.eq_ignore_ascii_case("clean") || status.eq_ignore_ascii_case("unstable")
}

/// Apply the outcome's side effects — label, comment, lineage record — and
/// assemble the report.
///
/// Every terminal path in [`execute_merge`] funnels through here so that no
/// outcome can be returned without the label and notification the spec
/// attaches to it ("PR stays open, **labeled, human notified**"), and so that
/// the record is written exactly once. The one deliberate exception to the
/// label is a PR waiting only on an approval — see [`hold_disposition`].
///
/// # Where the record goes in the order, and why it differs by outcome
///
/// A merge records **first**: it has already happened and cannot be undone,
/// so no later failure may be allowed to take its audit entry with it.
///
/// A hold records **after its comment**: nothing irreversible has happened,
/// and the record is itself what suppresses the next run's comment.
/// Recording first meant a comment that failed to post still left a record
/// saying the hold had been reported — and the human was then never told, on
/// that run or any later one, because the reason had not changed. Every hold
/// but one then writes its label.
///
/// The round-limit hold ([`MergeHold::is_round_limit`], #404) writes its
/// label **before** its record, because its record is what resets the round
/// count (`remediate::review_rounds` counts only reviews after it). Recorded
/// first, a failed `agent:blocked` write left the issue `agent:ready` with a
/// fresh count, so the next pass armed a fix and the loop resumed under a
/// comment saying it had stopped. With no record yet, though, the record
/// cannot suppress the next pass's comment, so this hold keeps a local
/// [`RoundLimitNotice`]: written right after its comment posts, marked once
/// the label lands, and cleared once the hold is recorded. A label write that
/// keeps failing then retries only the label, and the comment is posted
/// once; a record write that failed after the label landed is commented
/// again on the re-queue that follows. Its order is comment (unless noticed)
/// → notice → label → mark → record → clear. A failed mark or clear is
/// logged and does not stop the hold.
///
/// The two orderings are not a inconsistency to be tidied away. They are the
/// same rule applied to different stakes: never lose the record of something
/// that cannot be undone, and never claim to have said something that was
/// not said.
fn finish(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    request: &MergeRequest,
    from_queue: bool,
    outcome: MergeOutcome,
    snapshot: Option<PrSnapshot>,
    evidence: Option<Report>,
) -> Result<MergeExecution, MemoryError> {
    // Read before anything is appended, or it would always find itself.
    let previous = last_record_for_pr(db, request.issue, request.pr_number, request.dry_run)?;

    let record = MergeRecord {
        evidence: evidence.clone(),
        issue: request.issue.clone(),
        pr_number: request.pr_number,
        gate_green: request.gate_green,
        dry_run: request.dry_run,
        outcome: outcome.clone(),
        base_branch: snapshot.as_ref().map(|s| s.base_ref_name.clone()),
        head_sha: snapshot.as_ref().map(|s| s.head_ref_oid.clone()),
    };
    // A landing needs one comment per SHA, even after the watch retires.
    // A retry can recover a gate or evidence, but a later observation
    // without that information cannot invalidate what we already verified.
    let deep_marker = deep_key(&request.issue.repo, request.issue.number, request.pr_number);
    let pending_landing = !request.dry_run
        && matches!(outcome, MergeOutcome::AlreadyMerged { .. })
        && super::read_current(db, &deep_marker)?.is_some();
    let same_landing = !request.dry_run
        && matches!(outcome, MergeOutcome::AlreadyMerged { .. })
        && previous.as_ref().is_some_and(|p| p.outcome == outcome);
    let repeat = previous.filter(|p| {
        if same_landing {
            let recovered = pending_landing
                && ((record.evidence.is_some() && record.evidence != p.evidence)
                    || (record.gate_green && !p.gate_green && p.evidence.is_none()));
            return !recovered;
        }
        p.says_the_same_as(&record)
    });
    // An identical hold after a *new* review is not a repeat (Greptile P1
    // on #371): the review is a new fact the last hold predates, and
    // deduping here would freeze the recorded hold that bounds the
    // failed-review streak, so a re-queued issue went straight back to
    // the hold without a fresh review ever being counted.
    let repeat = match repeat {
        previous if same_landing => previous,
        Some(previous) => {
            // "Newer" by write order, not `recorded_at`: a review written
            // after the hold under a clock stepped back would otherwise
            // look older than it, and the hold would be deduped (#406).
            let has_newer_review = super::review::reviews_for_issue(db, request.issue)?
                .iter()
                .any(|r| r.pr_number == request.pr_number && r.write_seq > previous.write_seq);
            if has_newer_review {
                None
            } else {
                Some(previous)
            }
        }
        None => None,
    };

    let mut commented = false;
    let mut label_plan = None;
    let mut label_error = None;
    let mut branch_in_use = false;
    let record_drawer_id;

    // A PR that closed says nothing about one that replaced it. If that cannot
    // be read, nothing is written and the next pass tries again.
    if !request.dry_run && matches!(outcome.hold(), Some(MergeHold::PrNotOpen { .. })) {
        let branch = super::worktree::branch_name(request.issue);
        branch_in_use = match gh::open_pr_for_branch(gh_runner, &request.issue.repo, &branch)? {
            gh::PrLookup::None => false,
            gh::PrLookup::Found(open) if open.number == request.pr_number => {
                // The list can lag behind a PR that just closed.
                let live = gh::pr_snapshot(gh_runner, &request.issue.repo, open.number)?;
                if live.state.eq_ignore_ascii_case("open") {
                    return Err(MemoryError::NotReady(format!(
                        "PR #{} was reopened. Run this again",
                        open.number
                    )));
                }
                false
            }
            _ => true,
        };
    }

    match (&outcome, request.dry_run) {
        // A rehearsal writes nothing to GitHub; the record is the only trace
        // it leaves, and a repeated rehearsal leaves none.
        (_, true) | (MergeOutcome::WouldMerge { .. }, _) => {
            record_drawer_id = record_once(db, &record, repeat.as_ref())?;
        }
        (MergeOutcome::Held(_), _) if branch_in_use => {
            record_drawer_id = record_once(db, &record, repeat.as_ref())?;
        }
        // Recorded *before* the label write: by this point the merge has
        // happened and cannot be undone, so a `gh issue edit` that failed —
        // a 403, a rate limit, a dropped connection — must not propagate out
        // of `finish` and take the record of the one irreversible action
        // Autopilot performs with it. Recording first costs a
        // never-executed record only when *storage* fails, which is before
        // anything has been written to GitHub at all.
        (MergeOutcome::Merged { .. }, _) => {
            record_drawer_id = record_once(db, &record, repeat.as_ref())?;
            // Clear every `agent:*` label. A merged issue that keeps
            // `agent:ready` is re-picked by the next poll forever — the
            // same budget livelock the spec's stagnation control exists
            // to prevent, arrived at from the opposite direction.
            //
            // A failure here is reported, not propagated. `?` here threw
            // away a fully-populated `MergeExecution` carrying
            // `MergeOutcome::Merged` and the record id, so a merge that
            // *succeeded* and then hit a 403 on `gh issue edit` was
            // indistinguishable, to every caller, from one that never
            // happened. The merge is the irreversible part and the caller
            // has to be told about it; the label is retried on the next
            // pass, which now recognises the PR as `AlreadyMerged` and
            // clears the labels then.
            (label_plan, label_error, branch_in_use) = clear_landed_labels(gh_runner, request);
        }
        // Same terminal state as a merge Autopilot performed itself: the
        // work has landed, so no `agent:*` label should keep the issue in
        // any queue. Commented once — `repeat` suppresses the second — so
        // the issue records that Autopilot saw it and stood down.
        (MergeOutcome::AlreadyMerged { .. }, _) => {
            // The labels are cleared *before* the comment is written, for
            // the reason the hold arm reads them first: the comment says
            // what happened to them. Commenting first asserted "every
            // `agent:*` label has been cleared from this issue" and only
            // then attempted the clear — so a 403 left that sentence
            // standing and false, with the dedup below guaranteeing no
            // later run would ever correct it.
            //
            // A label write that fails must not erase the fact that the PR
            // has landed, so it is reported rather than propagated — the
            // same rule as the `Merged` arm.
            (label_plan, label_error, branch_in_use) = clear_landed_labels(gh_runner, request);
            // Only a PR known to be open keeps the issue from being told.
            let replaced = branch_in_use && label_error.is_none();
            if !replaced && !same_landing && repeat.is_none() {
                let comment = render_already_merged_comment(request, label_error.is_none());
                if let Err(error) = gh::comment_on_issue(gh_runner, request.issue, &comment) {
                    // The issue may not be listed again, so do not leave the
                    // Lead a fix to pay for.
                    end_landed_fix(db, request);
                    // Nor lose the landing.
                    record_once(db, &record, repeat.as_ref())?;
                    return Err(error);
                }
                commented = true;
            }
            record_drawer_id = record_once(db, &record, repeat.as_ref())?;
            // Keep the marker until both the landing record and label
            // clear succeed. A failed edit leaves the issue off the ready
            // list, so only this marker can trigger a later retry.
            if pending_landing && !branch_in_use && label_error.is_none() {
                db.delete_drawer(&super::logical_drawer_id(&deep_marker))?;
            }
        }
        // Recorded *after* the comment, and the opposite of the merge case
        // for the opposite reason: nothing irreversible has happened, and
        // the record is what suppresses the next run's comment. Recording
        // first meant a comment that failed to post left behind a record
        // claiming the hold had been reported, and the human was then never
        // told about that hold — on any later run — because the reason had
        // not changed.
        (MergeOutcome::Held(hold), _) => {
            // The labels are read *first*, before the comment is written,
            // because the comment says what happens to them — and that is
            // not `agent:blocked` on an exhausted issue, nor on one waiting
            // only on an approval. Writing
            // a fixed string first told the human "labeled `agent:blocked`"
            // on every hold against an exhausted issue, which was both false
            // and, thanks to the dedup below, never corrected.
            let current = gh::issue_labels(gh_runner, request.issue)?;
            // `advance` listed it as ready. A person took it back since then.
            let eligibility = labels::eligibility(&current);
            if from_queue
                && !eligibility.is_eligible()
                && eligibility != labels::DispatchEligibility::Exhausted
            {
                return Err(MemoryError::NotReady(format!(
                    "{} is no longer queued for Autopilot, so its hold is not posted",
                    request.issue.canonical()
                )));
            }
            let tracked = super::advance::advance_would_track(db, request.issue)?;
            let disposition = hold_disposition(&current, hold, tracked);

            // Not re-posted when the previous attempt on this PR held for
            // the *same* reason: `HumanApprovalRequired` on a protected
            // branch never resolves on its own, so a poll loop would
            // otherwise bury the issue in identical comments — the shape
            // `exhaust_issue` already refuses. A hold that has *changed*
            // is new information and is still commented on.
            // The newest counted round this pass's round-limit notice is
            // keyed on, when it has one: set below, then marked once the
            // label lands. See [`RoundLimitNotice`].
            let mut notice_round: Option<String> = None;
            if repeat.is_none() {
                // #404: the round-limit hold lists what each round said, and
                // is posted on the pull request, where the diff those rounds
                // read is. Read here, before this hold is recorded, so the
                // rounds are the ones that reached the limit. Every other
                // hold comments on the issue, as before.
                //
                // The notice bridges "the comment posted, the label write then
                // failed": no record exists yet to suppress the next pass's
                // comment, so without it every retry re-posted the same one.
                // It is keyed on the newest counted round, so a later hold over
                // newer rounds is commented, and a notice whose label already
                // landed does not suppress (see [`RoundLimitNotice`]). With no
                // rounds there is nothing to key on, and the comment is posted
                // with no notice.
                if hold.is_round_limit() {
                    let rounds =
                        super::remediate::review_rounds(db, request.issue, request.pr_number)?;
                    let newest = rounds.first().map(|round| round.recorded_at.as_str());
                    notice_round = newest.map(str::to_string);
                    let noticed = match newest {
                        Some(newest) => {
                            round_limit_notice_covers(db, request.issue, request.pr_number, newest)?
                        }
                        None => false,
                    };
                    if !noticed {
                        gh::comment_on_pr(
                            gh_runner,
                            &request.issue.repo,
                            request.pr_number,
                            &hold_comment(request, hold, disposition, &rounds, evidence.as_ref()),
                        )?;
                        if let Some(newest) = newest {
                            record_round_limit_notice(
                                db,
                                request.issue,
                                request.pr_number,
                                newest,
                                false,
                            )?;
                        }
                        commented = true;
                    }
                } else {
                    gh::comment_on_issue(
                        gh_runner,
                        request.issue,
                        &hold_comment(request, hold, disposition, &[], evidence.as_ref()),
                    )?;
                    commented = true;
                }
            }
            // Every other hold records before it labels. The round-limit
            // hold labels first (#404) because its record is what resets the
            // round count (`remediate::review_rounds` counts only reviews
            // after it): recorded first, a failed `agent:blocked` write left
            // the issue `agent:ready` with a fresh count, so the next pass
            // armed a fix and the loop resumed under a comment saying it had
            // stopped. Labeled first, a failed write leaves no record and the
            // count stands; the notice written above keeps the next pass from
            // posting the comment again, so it retries the label and record.
            //
            // The notice is marked once the label lands, so a failed record
            // write that a human then re-queues is commented again rather than
            // re-blocked in silence, and cleared once the hold is recorded. A
            // failed mark or clear is logged, not propagated.
            if hold.is_round_limit() {
                label_plan = apply_hold_labels(gh_runner, request.issue, &current, disposition)?;
                // Not propagated: by now the comment is posted and the label
                // has landed, and only the record is left. Failing here left
                // the issue `agent:blocked` with no record and an unmarked
                // notice, so a human's re-label was blocked again with no
                // comment. Going on to the record finishes the hold, and the
                // clear below removes the unmarked notice.
                if let Some(newest) = &notice_round {
                    if let Err(error) = record_round_limit_notice(
                        db,
                        request.issue,
                        request.pr_number,
                        newest,
                        true,
                    ) {
                        tracing::warn!(
                            error = %error,
                            issue = %request.issue.canonical(),
                            "autopilot could not mark the round-limit notice"
                        );
                    }
                }
                record_drawer_id = record_once(db, &record, repeat.as_ref())?;
                // Not propagated: the hold is commented, labeled and recorded,
                // and a failed local delete must not report a finished hold as
                // a failed run. The stale notice it leaves is harmless: the
                // record just written resets the round count, so no later
                // hold's newest round can ever match it, and the next hold's
                // notice overwrites it.
                if let Err(error) = clear_round_limit_notice(db, request.issue) {
                    tracing::warn!(
                        error = %error,
                        issue = %request.issue.canonical(),
                        "autopilot could not clear the round-limit notice"
                    );
                }
            } else {
                record_drawer_id = record_once(db, &record, repeat.as_ref())?;
                label_plan = apply_hold_labels(gh_runner, request.issue, &current, disposition)?;
            }
            // Not propagated either: the hold is finished. Without this, one
            // requeue of a PR that keeps changing is held again.
            if let Err(error) = super::coordinator::handed_off(db, request.issue, request.pr_number)
            {
                let error = super::coordinator::without_record_contents(error);
                tracing::warn!(
                    %error,
                    issue = %request.issue.canonical(),
                    "autopilot could not record that a human was told"
                );
            }
        }
    }

    let evidence = evidence.or_else(|| repeat.as_ref().and_then(|p| p.evidence.clone()));
    Ok(MergeExecution {
        evidence,
        issue: request.issue.clone(),
        pr_number: request.pr_number,
        outcome,
        snapshot,
        label_plan,
        label_error,
        branch_in_use,
        commented,
        record_appended: repeat.is_none(),
        rehearsed: request.dry_run,
        record_drawer_id,
    })
}

/// Clear every `agent:*` label of an issue whose PR landed. They stay if
/// another PR is open on the branch by now, since they are about that one. If
/// that cannot be read they stay too, and a later pass retries. Returns the
/// label plan, what failed, and whether another PR is, or may be, open.
fn clear_landed_labels(
    gh_runner: &mut dyn GhRunner,
    request: &MergeRequest,
) -> (Option<labels::LabelPlan>, Option<String>, bool) {
    match gh::has_successor(gh_runner, request.issue, request.pr_number) {
        Ok(false) => {
            let (plan, error) =
                split_label_result(labels::set_exclusive_label(gh_runner, request.issue, None));
            (plan, error, false)
        }
        Ok(true) => (None, None, true),
        Err(error) => {
            let error = format!("could not check for another open PR on the branch: {error}");
            (None, Some(error), true)
        }
    }
}

/// The round-limit hold's notice (#404): a local record that its comment is
/// on the pull request, bridging the passes in which that hold has not yet
/// finished.
///
/// Its lifecycle, all inside [`finish`]:
///
/// 1. **Written** with `label_applied: false` right after the comment posts.
///    A label write that then fails leaves it in place, so the retry skips
///    the comment and redoes only the label.
/// 2. **Marked** `label_applied: true` right after the label write succeeds,
///    before the record. A notice still marked when the hold comes round
///    again means the record write failed and a human has since re-queued
///    the issue, so it does not suppress the comment: re-blocking the issue
///    with no explanation would be worse than a second, truthful comment.
///    A failed mark is logged and the record is still written.
/// 3. **Cleared** once the hold is recorded. A notice that is present
///    therefore means this hold did not finish, or that the clear failed
///    after it did; the record written before the clear resets the round
///    count, so such a notice never matches a later hold's rounds.
///
/// Only ever suppresses a repeat comment: nothing else reads it, and
/// `remediate::review_rounds` does not, so it can never change the count.
#[derive(Debug, Serialize, Deserialize)]
struct RoundLimitNotice {
    issue: String,
    repo: String,
    issue_number: u64,
    pr_number: u64,
    /// The `recorded_at` of the newest counted round: the comment covered
    /// the rounds that end here.
    newest_round_at: String,
    /// Whether the hold's label write has succeeded. Defaulted so a notice
    /// written before the field existed parses, as one whose label is still
    /// owed.
    #[serde(default)]
    label_applied: bool,
    posted_at: String,
}

/// The logical key of the round-limit notice drawer. Per issue, the shape of
/// `stagnation::exhaustion_notice_key`: a later hold's notice overwrites it.
fn round_limit_notice_key(issue: &IssueRef) -> String {
    format!("round-limit-notice:{}", issue.slug())
}

/// This issue's round-limit notice, if one is stored and belongs to it.
///
/// A notice that will not parse, or belongs to a slug-equal other issue,
/// reads as absent, whose worst case is one duplicate comment — the rule
/// `stagnation::owned_exhaustion_notice` follows, and like it a storage
/// failure is still an error.
fn owned_round_limit_notice(
    db: &Database,
    issue: &IssueRef,
) -> Result<Option<RoundLimitNotice>, MemoryError> {
    let Some(drawer) = super::read_current(db, &round_limit_notice_key(issue))? else {
        return Ok(None);
    };
    let Ok(notice) = serde_json::from_str::<RoundLimitNotice>(&drawer.content) else {
        return Ok(None);
    };
    // The key goes through `repo_slug`, so `owner/repo#42` and
    // `owner-repo#42` share it: the stored canonical name is checked, not
    // trusted.
    let owned = notice.issue.eq_ignore_ascii_case(&issue.canonical());
    Ok(owned.then_some(notice))
}

/// Whether the round-limit comment for exactly these rounds — this PR, and
/// this newest counted round — is already on the pull request and its label
/// is still owed. A notice whose label has landed does not cover: see
/// [`RoundLimitNotice`].
fn round_limit_notice_covers(
    db: &Database,
    issue: &IssueRef,
    pr_number: u64,
    newest_round_at: &str,
) -> Result<bool, MemoryError> {
    Ok(owned_round_limit_notice(db, issue)?.is_some_and(|notice| {
        notice.pr_number == pr_number
            && notice.newest_round_at == newest_round_at
            && !notice.label_applied
    }))
}

/// Write (or rewrite) the round-limit notice for the rounds ending at
/// `newest_round_at` on `pr_number`.
fn record_round_limit_notice(
    db: &Database,
    issue: &IssueRef,
    pr_number: u64,
    newest_round_at: &str,
    label_applied: bool,
) -> Result<(), MemoryError> {
    let content = serde_json::to_string(&RoundLimitNotice {
        issue: issue.canonical(),
        repo: issue.repo.clone(),
        issue_number: issue.number,
        pr_number,
        newest_round_at: newest_round_at.to_string(),
        label_applied,
        posted_at: chrono::Utc::now().to_rfc3339(),
    })?;
    super::write_current(db, &round_limit_notice_key(issue), &content)?;
    Ok(())
}

/// Delete this issue's round-limit notice once its hold is recorded, the
/// shape of `stagnation::clear_exhaustion_notice`.
///
/// Only a notice this issue owns is deleted: the key is shared with any
/// slug-equal issue, whose outstanding notice must not be taken down by this
/// one's hold.
fn clear_round_limit_notice(db: &Database, issue: &IssueRef) -> Result<bool, MemoryError> {
    if owned_round_limit_notice(db, issue)?.is_none() {
        return Ok(false);
    }
    let id = super::logical_drawer_id(&round_limit_notice_key(issue));
    db.with_transaction(|tx| {
        let deleted = Database::delete_drawer_tx(tx, &id)?;
        Database::wal_log_tx(
            tx,
            "autopilot_clear_round_limit_notice",
            &json!({
                "drawer_id": &id,
                "issue": issue.canonical(),
                "deleted": deleted,
            }),
            None,
        )?;
        Ok(deleted)
    })
}

/// The label write a hold's disposition calls for, or `None` when it calls
/// for none.
fn apply_hold_labels(
    gh_runner: &mut dyn GhRunner,
    issue: &IssueRef,
    current: &[String],
    disposition: HoldDisposition,
) -> Result<Option<labels::LabelPlan>, MemoryError> {
    Ok(match disposition {
        HoldDisposition::Blocked => Some(labels::apply_plan(
            gh_runner,
            issue,
            labels::plan_exclusive(current, Some(AgentLabel::Blocked)),
        )?),
        // Nothing to write. An exhausted issue keeps its permanent stop
        // sign, which `plan_exclusive` toward `agent:blocked` would take
        // down; an issue waiting on an approval keeps the label that lets
        // the next pass see the approval arrive. See [`hold_disposition`].
        HoldDisposition::StaysExhausted | HoldDisposition::AwaitsApproval { .. } => None,
    })
}

/// Split a label write's result into "what was applied" and "what went
/// wrong", so a caller can report both rather than choosing one.
///
/// Used only on the two outcomes where the pull request has already landed.
/// Everywhere else a label failure is still an `Err`: nothing irreversible
/// has happened, so stopping and retrying loses nothing.
fn split_label_result(
    result: Result<labels::LabelPlan, MemoryError>,
) -> (Option<labels::LabelPlan>, Option<String>) {
    match result {
        Ok(plan) => (Some(plan), None),
        Err(e) => (None, Some(e.to_string())),
    }
}

/// Append `record`, unless an identical one is already at the head of this
/// PR's history — in which case return *its* drawer id.
///
/// Merge records share the issue entity with attempts and reviews, and a
/// hold that never resolves is polled indefinitely; appending an identical
/// record on every pass would grow the trail without adding a fact. The
/// audit question a reader asks is "what did Autopilot do, and when did it
/// change its mind" — repeats answer neither.
fn record_once(
    db: &Database,
    record: &MergeRecord,
    repeat: Option<&RecordedMergeSummary>,
) -> Result<String, MemoryError> {
    match repeat {
        Some(previous) => {
            // Closing a PR retires its watch. Reopening it can leave the
            // audit record unchanged, but the next human merge still matters.
            if watches_deep(record) {
                let key = deep_key(&record.issue.repo, record.issue.number, record.pr_number);
                if super::read_current(db, &key)?.is_none() {
                    db.with_transaction(|tx| watch_deep(tx, record))?;
                }
            }
            Ok(previous.drawer_id.clone())
        }
        None => record_merge(db, record),
    }
}

/// What a hold does to the issue's `agent:*` labels — and so what its
/// comment tells the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldDisposition {
    /// The issue carries `agent:exhausted` and keeps it. Nothing is written.
    StaysExhausted,
    /// The pull request is waiting on nothing but an approval
    /// ([`MergeHold::awaits_approval`]) — not on an answer — so **no label is
    /// touched**. An exhausted issue is [`HoldDisposition::StaysExhausted`]
    /// instead, whatever the hold.
    ///
    /// `resume` says what will pick the approval up, so the comment can say
    /// truthfully whether approving is all it takes.
    AwaitsApproval { resume: ApprovalResume },
    /// The issue is moved to `agent:blocked` for a human.
    Blocked,
}

/// What resumes a [`HoldDisposition::AwaitsApproval`] hold once the PR is
/// approved.
///
/// Three cases, not a `queued` flag: the labels are only one of the things
/// `advance` checks. A PR taken through `autopilot review` and `autopilot
/// merge` by hand carries `agent:ready` but has no recorded success, so a
/// label check alone promised a resume that `advance` would skip as
/// `NoSuccessYet` — and pointed at a label edit that would not help either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalResume {
    /// `advance` tracks the issue ([`super::advance::advance_would_track`])
    /// and its labels list it — `agent:ready`, and nothing that overrides
    /// it. Approving is all it takes.
    Advance,
    /// `advance` tracks the issue, but its labels keep it out of the
    /// listing. Re-running `merge` or making `agent:ready` its only label
    /// both work.
    Relabel,
    /// `advance` does not track the issue whatever its labels, so only
    /// re-running `merge` works.
    MergeCommand,
}

/// What a hold should do to an issue's labels. See [`HoldDisposition`].
///
/// `agent:blocked` is the right label for most holds — "awaiting a human" is
/// what it means. The spec defines three labels and inventing a fourth here
/// would put a state in the repo that nothing else in the design knows how
/// to clear.
///
/// **Except a missing approval** (#346). `agent:blocked` resumes on a newer
/// human *comment* after a question Autopilot asked; a merge hold asks no
/// question, and an approval is not a comment. Worse, the label strips
/// `agent:ready`, and `advance` lists only `agent:ready` issues — so a held
/// PR left the one pass that would have seen the approval arrive, and the
/// commonest hold on any protected branch needed a hand-edited label to get
/// out of. The issue therefore keeps the labels it has: on the normal path
/// that is `agent:ready`, the next `advance --merge` re-reads
/// `reviewDecision`, and the approval alone is what lets it merge. Nothing
/// is *added* either — an issue that was never opted in must not be opted
/// in by a hold.
///
/// `set_exclusive_label` removes every *other* `agent:*` label, so applying
/// `agent:blocked` unconditionally took an exhausted issue — one the spec
/// says **never self-resumes** — and moved it to the one label that does. An
/// exhausted issue therefore keeps `agent:exhausted`, whatever the hold: the
/// stop sign stays up, and the comment still explains why this attempt
/// stopped.
///
/// `tracked` is [`super::advance::advance_would_track`], read by the caller
/// so this stays pure. It decides only what the comment says about resuming
/// ([`ApprovalResume`]), never the labels.
///
/// Pure, so the comment and the label write cannot disagree about the
/// answer: both are derived from one call on one reading of the labels.
fn hold_disposition(current: &[String], hold: &MergeHold, tracked: bool) -> HoldDisposition {
    let eligibility = labels::eligibility(current);
    if eligibility == labels::DispatchEligibility::Exhausted {
        HoldDisposition::StaysExhausted
    } else if hold.awaits_approval() {
        let resume = match (tracked, eligibility.is_eligible()) {
            (true, true) => ApprovalResume::Advance,
            (true, false) => ApprovalResume::Relabel,
            (false, _) => ApprovalResume::MergeCommand,
        };
        HoldDisposition::AwaitsApproval { resume }
    } else {
        HoldDisposition::Blocked
    }
}

/// The comment posted when Autopilot finds the PR already merged.
///
/// Its own text rather than a [`render_hold_comment`] with a different
/// reason: every sentence in that one — "was not merged", "stays open",
/// "labeled for a human", "re-labeling puts it back in the queue" — is false
/// of a PR that has landed.
/// `labels_cleared` is passed in rather than assumed: this comment used to
/// state the clearing as accomplished fact while being written *before* the
/// attempt, so a refused `gh issue edit` left a false sentence on the issue
/// that no later run would correct.
pub fn render_already_merged_comment(request: &MergeRequest, labels_cleared: bool) -> String {
    let labels = if labels_cleared {
        format!(
            "Every `agent:*` label has been cleared from this issue so it is not picked up \
again; re-label it `{}` if there is more to do.",
            AgentLabel::Ready.as_str()
        )
    } else {
        format!(
            "The `agent:*` labels could **not** be cleared from this issue, so it may be \
picked up again — remove them by hand, or leave `{}` on it if there is more to do.",
            AgentLabel::Ready.as_str()
        )
    };
    let body = format!(
        "**Autopilot: PR #{pr} is already merged.**\n\n\
Autopilot did not merge it on this run. {labels}\n\n\
<sub>Autopilot rung 6.</sub>{marker}",
        pr = request.pr_number,
        marker = super::blocked::AUTOPILOT_COMMENT_MARKER,
    );
    scrub_and_bound(&body, MAX_COMMENT_CHARS).text
}

/// The comment posted on a held PR's issue.
///
/// Pure, so the exact text a human sees is asserted in tests rather than
/// discovered in production. Scrubbed and bounded because a hold reason can
/// quote `gh`'s stderr and a review's reason, both of which quote the diff.
///
/// `disposition` is what actually happens to the issue's labels, passed in
/// rather than assumed: the sentence naming the label was once a fixed
/// string, and on an exhausted issue it named a label that was deliberately
/// not applied.
pub fn render_hold_comment(
    request: &MergeRequest,
    hold: &MergeHold,
    disposition: HoldDisposition,
) -> String {
    render_hold_comment_with_rounds(request, hold, disposition, &[])
}

/// [`render_hold_comment`], with the review rounds that led to the hold
/// listed newest first (#404). With no rounds the two are identical.
///
/// Unlike every other hold's, the round-limit hold's text
/// ([`MergeHold::is_round_limit`]) is posted on the pull request itself,
/// not on its issue, and its wording says so: it names the issue as what
/// carries the label, the pull request as what will not be merged, and
/// says the hold was recorded rather than that a merge was tried.
///
/// Each round's reason was scrubbed and bounded when the review was
/// recorded; it is flattened to one line here by the helper the exhaustion
/// summary uses ([`super::stagnation::one_line`]), so reviewer text cannot
/// break out of its bullet, then fenced as an inline code span so it cannot
/// open an HTML comment or `<details>` that swallows the rest of the
/// comment, or `@`-mention anyone. The whole body is scrubbed and bounded
/// again on the way out.
pub(crate) fn render_hold_comment_with_rounds(
    request: &MergeRequest,
    hold: &MergeHold,
    disposition: HoldDisposition,
    rounds: &[RecordedReviewSummary],
) -> String {
    hold_comment(request, hold, disposition, rounds, None)
}

fn hold_comment(
    request: &MergeRequest,
    hold: &MergeHold,
    disposition: HoldDisposition,
    rounds: &[RecordedReviewSummary],
    evidence: Option<&Report>,
) -> String {
    let mut rounds_block = render_rounds_block(rounds);
    if let Some(report) = evidence {
        // Indent every line as code, including lines supplied by reviewers.
        let text = report
            .text()
            .lines()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = scrub_and_bound(
            &text,
            MAX_COMMENT_CHARS.saturating_sub(rounds_block.chars().count() + 2500),
        );
        rounds_block.push_str(&format!("### Review evidence\n\n{}\n\n", text.text));
        if text.truncated {
            rounds_block.push_str("See the stored assessment for the complete report.\n\n");
        }
    }
    let round_limit = hold.is_round_limit();
    // `pub`, so a caller could pair a disposition with a hold it does not
    // describe — and `AwaitsApproval`'s text tells a human to approve.
    debug_assert!(
        disposition == HoldDisposition::StaysExhausted
            || matches!(disposition, HoldDisposition::AwaitsApproval { .. })
                == hold.awaits_approval(),
        "{disposition:?} does not describe {hold:?}"
    );
    let still_open = if hold.pr_definitely_still_open() {
        "The pull request stays open. "
    } else {
        ""
    };
    // Who carries the label. The round-limit hold is posted on the pull
    // request (#404), where a bare "It" reads as the PR; every other hold
    // is posted on the issue and keeps its text unchanged.
    let (labeled_subject, merge_object, queue_tail) = if round_limit {
        (
            "The issue",
            "the pull request",
            " with a fresh count: only reviews recorded after this hold are counted",
        )
    } else {
        ("It", "it", "")
    };
    // Show a template, never the operator's paths or inline test sources.
    let resume_merge = || {
        format!(
            "After approval, repeat `ironmem autopilot merge {} {} --pr {} <original options>`. \
Use the same `--db` and checkout (`--path` from `review` or the checkout mapped by `advance --repo`). Repeat the original \
`--reviewer`, `--model`, `--opus-model`, `--minimum-tier`, \
`--sensitive-path`, `--focused-check`, `--toolchain-bin` and `--verification-timeout-secs` \
settings. Preserve the order of repeated options and confirm `--strategy` and `--delete-branch` before merging. Add `--gate-green` only \
after verifying the gate on the current head. Rehearse with `--dry-run` first.",
            request.issue.repo, request.issue.number, request.pr_number,
        )
    };
    let disposition = match disposition {
        HoldDisposition::StaysExhausted => format!(
            "The issue keeps `{}` and Autopilot will not retry it; a human must re-label it \
`{}` to put it back in the queue.",
            AgentLabel::Exhausted.as_str(),
            AgentLabel::Ready.as_str()
        ),
        HoldDisposition::AwaitsApproval {
            resume: ApprovalResume::Advance,
        } => format!(
            "{still_open}**Approving the pull request is all it needs.** The issue keeps \
`{ready}`, and the next `ironmem autopilot advance --merge` pass re-checks the approval and \
merges it if nothing else has changed — no label edit is needed. To take the issue back \
instead, label it `{blocked}`.",
            ready = AgentLabel::Ready.as_str(),
            blocked = AgentLabel::Blocked.as_str(),
        ),
        HoldDisposition::AwaitsApproval {
            resume: ApprovalResume::Relabel,
        } => format!(
            "{still_open}Its labels were left as they are, and they do not queue it for \
`ironmem autopilot advance`. {resume} Alternatively, make `{ready}` its only `agent:*` label \
so the next `advance --merge` pass can recheck it.",
            resume = resume_merge(),
            ready = AgentLabel::Ready.as_str(),
        ),
        HoldDisposition::AwaitsApproval {
            resume: ApprovalResume::MergeCommand,
        } => format!(
            "{still_open}Its labels were left as they are. `ironmem autopilot advance` will not \
pick this issue up whatever its labels: Autopilot has no successful attempt on record for it, \
or the repository's gate is not approved. {resume}",
            resume = resume_merge(),
        ),
        HoldDisposition::Blocked if hold == &MergeHold::MissingEvidence => format!(
            "{still_open}The issue is labeled `{}`. Check the reviewer settings and review the current snapshot. If saved evidence is unreadable, restore the complete evidence history from a verified backup. A push or label change cannot repair missing records. Once resolved, requeue with `{}`.",
            AgentLabel::Blocked.as_str(),
            AgentLabel::Ready.as_str()
        ),
        HoldDisposition::Blocked => format!(
            "{still_open}{labeled_subject} is labeled `{}` for a human. Autopilot will not merge \
{merge_object} on its own; re-labeling the issue `{}` after resolving the above puts it back in \
the queue{queue_tail}.",
            AgentLabel::Blocked.as_str(),
            AgentLabel::Ready.as_str()
        ),
    };
    let body = format!(
        "{headline}\n\n{summary}.\n\n{rounds_block}{disposition}\n\n\
<sub>Gate reported {gate} {gate_when}. Autopilot rung 6.</sub>{marker}",
        headline = hold.headline(request.pr_number),
        summary = hold.summary(),
        gate = if request.gate_green {
            "green"
        } else {
            "not green"
        },
        // The round-limit hold attempted no merge.
        gate_when = if round_limit {
            "when this hold was recorded"
        } else {
            "at merge time"
        },
        marker = super::blocked::AUTOPILOT_COMMENT_MARKER,
    );
    scrub_and_bound(&body, MAX_COMMENT_CHARS).text
}

/// The "what each round said" section of a round-limit hold comment, or an
/// empty string when there are no rounds to list.
fn render_rounds_block(rounds: &[RecordedReviewSummary]) -> String {
    use super::stagnation::{one_line, MAX_ATTEMPTS_IN_COMMENT};

    if rounds.is_empty() {
        return String::new();
    }
    let mut block = format!(
        "### What the reviewer said ({} round{}, most recent first)\n\n",
        rounds.len(),
        if rounds.len() == 1 { "" } else { "s" }
    );
    for (index, round) in rounds.iter().take(MAX_ATTEMPTS_IN_COMMENT).enumerate() {
        let head = round
            .head_sha
            .as_deref()
            .map(|sha| format!(" at `{}`", short_sha(sha)))
            .unwrap_or_default();
        // Reviewer text is fenced as an inline code span, with a fence one
        // backtick longer than its longest run so nothing inside closes it
        // (the rule `review::render_follow_up_comment` uses). The fallback is
        // our own text and is not fenced.
        let reason = round
            .reason
            .as_deref()
            .map(one_line)
            .filter(|reason| !reason.is_empty())
            .map(|reason| {
                let fence = "`".repeat(longest_backtick_run(&reason) + 1);
                format!("{fence} {reason} {fence}")
            })
            .unwrap_or_else(|| "the reviewer recorded no reason".to_string());
        block.push_str(&format!(
            "- **Round {n}**{head}: {reason}\n",
            n = rounds.len() - index
        ));
    }
    if rounds.len() > MAX_ATTEMPTS_IN_COMMENT {
        block.push_str(&format!(
            "\n<sub>{} older round(s) omitted; every review is in Autopilot's knowledge \
base.</sub>\n",
            rounds.len() - MAX_ATTEMPTS_IN_COMMENT
        ));
    }
    block.push('\n');
    block
}

/// The length of the longest run of backticks in `text`.
fn longest_backtick_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

// ── storage ─────────────────────────────────────────────────────────────

const MERGE_ENTITY_TYPE: &str = "merge";
const HAS_MERGE_PREDICATE: &str = "has_merge";

/// One merge attempt, as the caller supplies it.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeRecord {
    pub evidence: Option<Report>,
    pub issue: IssueRef,
    pub pr_number: u64,
    pub gate_green: bool,
    pub dry_run: bool,
    pub outcome: MergeOutcome,
    pub base_branch: Option<String>,
    pub head_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MergeBody {
    #[serde(default)]
    evidence: Option<Report>,
    issue: String,
    repo: String,
    issue_number: u64,
    pr_number: u64,
    gate_green: bool,
    dry_run: bool,
    outcome: MergeOutcome,
    base_branch: Option<String>,
    head_sha: Option<String>,
    /// Same role as `lineage::AttemptRecord`'s and `review::ReviewBody`'s:
    /// guarantees this record's content — and so its content-derived drawer
    /// id — is unique even when two merge attempts agree in every field, so
    /// the second cannot silently overwrite the first. Merge attempts repeat:
    /// a held PR is re-attempted after a human resolves the hold.
    record_id: String,
    recorded_at: String,
}

// A real Deep hold removes agent:ready. Track that exact issue and PR in
// the same transaction as its audit record, independent of GitHub listings.
fn deep_key(repo: &str, issue: u64, pr: u64) -> String {
    format!("deep-hold:{repo}:{issue}:{pr}")
}

// These observations leave the existing Deep watch unchanged. They must
// also be skipped when reconstructing its head from the audit history.
fn preserves_deep_watch(outcome: &MergeOutcome, evidence: Option<&Report>) -> bool {
    matches!(outcome, MergeOutcome::AlreadyMerged { .. })
        || (outcome.hold() == Some(&MergeHold::MissingEvidence) && evidence.is_none())
}

fn watches_deep(record: &MergeRecord) -> bool {
    !record.dry_run
        && record.outcome.hold().is_some_and(|hold| {
            hold == &MergeHold::DeepHumanRequired
                || record
                    .evidence
                    .as_ref()
                    .is_some_and(|report| report.tier == super::tier::Tier::Deep)
        })
}

fn watch_deep(tx: &rusqlite::Transaction<'_>, record: &MergeRecord) -> Result<(), MemoryError> {
    let key = deep_key(&record.issue.repo, record.issue.number, record.pr_number);
    super::write_current_tx(
        tx,
        &key,
        &serde_json::to_string(&(record.issue.number, record.pr_number))?,
    )?;
    Ok(())
}

pub(super) fn deep_holds(db: &Database, repo: &str) -> Result<Vec<(IssueRef, u64)>, MemoryError> {
    let prefix = format!("{}deep-hold:{repo}:", super::LOGICAL_KEY_SOURCE_PREFIX);
    let mut pending = vec![];
    for drawer in db.get_drawers_by_source_prefix(WING, ROOM, &prefix, MAX_ISSUE_EDGES)? {
        let (number, pr): (u64, u64) = serde_json::from_str(&drawer.content)?;
        if drawer.id == super::logical_drawer_id(&deep_key(repo, number, pr)) {
            pending.push((IssueRef::new(repo, number), pr));
        }
    }
    Ok(pending)
}

/// A closed PR retires the watch. Only a confirmed human merge of the
/// same branch with no open successor may touch labels. Never merge here.
pub(super) fn reconcile_deep(
    db: &Database,
    gh: &mut dyn GhRunner,
    request: &MergeRequest,
    green: Option<&str>,
) -> Result<Option<(MergeExecution, String, bool)>, MemoryError> {
    // A standalone merge can observe the human landing without asserting
    // --gate-green. Its AlreadyMerged record describes the label attempt,
    // not the head that was watched. Keep the original hold for retries.
    let Some(previous) = records_for_pr(db, request.issue, request.pr_number, false)?
        .rfind(|record| !preserves_deep_watch(&record.outcome, record.evidence.as_ref()))
    else {
        return Ok(None);
    };
    if previous.outcome.hold().is_none() {
        return Ok(None);
    }
    let pr = gh::pr_snapshot(gh, &request.issue.repo, request.pr_number)?;
    if pr.head_ref_name != super::worktree::branch_name(request.issue) {
        return Ok(None);
    }
    if pr.state.eq_ignore_ascii_case("closed") && !request.dry_run {
        // First, so a failure here is tried again on the next pass.
        super::remediate::withdraw_for_ended_pr(db, request.issue, request.pr_number)?;
        let key = deep_key(&request.issue.repo, request.issue.number, request.pr_number);
        db.delete_drawer(&super::logical_drawer_id(&key))?;
        return Ok(None);
    }
    if !pr.state.eq_ignore_ascii_case("merged")
        || pr.head_ref_oid.is_empty()
        || !matches!(
            gh::open_pr_for_branch(gh, &request.issue.repo, &pr.head_ref_name)?,
            gh::PrLookup::None
        )
    {
        return Ok(None);
    }
    let head_sha = pr.head_ref_oid.clone();
    let gate_green =
        green == Some(head_sha.as_str()) && previous.head_sha.as_ref() == Some(&head_sha);
    let confirmed = MergeRequest {
        gate_green,
        ..*request
    };
    let outcome = MergeOutcome::AlreadyMerged {
        head_sha: head_sha.clone(),
    };
    // A stale hold carries the evidence of the commit before this one.
    let stale = matches!(
        previous.outcome.hold(),
        Some(MergeHold::ReviewIsStale { .. })
    );
    let evidence = previous.evidence.filter(|_| gate_green && !stale);
    let execution = finish(db, gh, &confirmed, true, outcome, Some(pr), evidence)?;
    Ok(Some((execution, head_sha, gate_green)))
}

/// Append a merge record to the issue's lineage.
///
/// **Append-only, no `logical_key`** — the seventh drawer kind, of the same
/// shape as attempts and reviews and for the same reason: a hold and a later
/// merge of the same PR are two facts, and keying them would destroy the
/// first. This is the audit trail for the only irreversible thing Autopilot
/// does.
///
/// # Append-only is about *transitions*, not about invocations
///
/// [`record_once`] declines to call this when the attempt is identical to
/// the one already at the head of the PR's history, and that is not a
/// weakening of the guarantee above. Every state this PR has been in is
/// still recorded, in order, and none overwrites another. What is not
/// recorded is the tenth consecutive poll finding the same unresolved hold —
/// which adds no fact, and which this module already declined to *comment*
/// on for exactly that reason. Extending the same judgment from the comment
/// to the record makes the two consistent; treating a repeated invocation as
/// a new fact was what let a poll loop grow the trail without end.
pub fn record_merge(db: &Database, record: &MergeRecord) -> Result<String, MemoryError> {
    validate_repo(&record.issue.repo)?;

    let body = MergeBody {
        evidence: record.evidence.clone(),
        issue: record.issue.canonical(),
        repo: record.issue.repo.clone(),
        issue_number: record.issue.number,
        pr_number: record.pr_number,
        gate_green: record.gate_green,
        dry_run: record.dry_run,
        outcome: record.outcome.clone(),
        base_branch: record.base_branch.clone(),
        head_sha: record.head_sha.clone(),
        record_id: uuid::Uuid::new_v4().to_string(),
        recorded_at: chrono::Utc::now().to_rfc3339(),
    };

    let content = serde_json::to_string(&body)?;
    let drawer_id = crate::db::drawers::generate_id(&content, WING, ROOM);
    let issue_entity = record.issue.entity_name();
    let embedding = zero_embedding();

    db.with_transaction(|tx| {
        Database::insert_drawer_tx(
            tx, &drawer_id, &content, &embedding, WING, ROOM, "", ADDED_BY,
        )?;
        KnowledgeGraph::add_triple_tx(
            tx,
            &issue_entity,
            ISSUE_ENTITY_TYPE,
            HAS_MERGE_PREDICATE,
            &drawer_id,
            MERGE_ENTITY_TYPE,
            None,
            1.0,
            None,
        )?;
        if !body.dry_run {
            let key = deep_key(&body.repo, body.issue_number, body.pr_number);
            // Keep the watch through pending label cleanup or an unreadable
            // assessment, which tells us nothing about a previous Deep tier.
            let preserve = preserves_deep_watch(&body.outcome, body.evidence.as_ref());
            if watches_deep(record) {
                watch_deep(tx, record)?;
            } else if !preserve && super::read_current(db, &key)?.is_some() {
                Database::delete_drawer_tx(tx, &super::logical_drawer_id(&key))?;
            }
        }
        Database::wal_log_tx(
            tx,
            "autopilot_record_merge",
            &json!({
                "drawer_id": &drawer_id,
                "issue": &body.issue,
                "pr_number": body.pr_number,
                "merged": body.outcome.merged(),
            }),
            None,
        )?;
        Ok(())
    })?;

    Ok(drawer_id)
}

/// One recorded merge attempt, read back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedMergeSummary {
    #[serde(default)]
    pub evidence: Option<Report>,
    /// The drawer this was read out of, so a caller that decides *not* to
    /// append a duplicate can still name the record that says the same
    /// thing.
    pub drawer_id: String,
    /// The issue this record hangs off, in canonical `repo#number` form.
    /// Read back rather than assumed — see [`Self::says_the_same_as`].
    pub issue: String,
    pub pr_number: u64,
    pub gate_green: bool,
    pub dry_run: bool,
    pub outcome: MergeOutcome,
    pub base_branch: Option<String>,
    pub head_sha: Option<String>,
    /// Wall-clock time of the write. For display only, as
    /// [`RecordedReviewSummary::recorded_at`] is (#406).
    pub recorded_at: String,
    /// The record's position in the write order: the `rowid` of its
    /// `has_merge` edge. Taken from the same table as
    /// [`RecordedReviewSummary::write_seq`], so the two compare: a review
    /// with a larger `write_seq` than a hold was written after it, whatever
    /// the clock said.
    pub write_seq: i64,
}

impl RecordedMergeSummary {
    /// Whether this record already states everything `candidate` would.
    ///
    /// Deliberately every field that describes the *attempt* and none that
    /// describe the *writing* of it: `recorded_at`, `write_seq` and the
    /// record's uuid differ on every pass by construction, so including them
    /// would make nothing ever a repeat.
    fn says_the_same_as(&self, candidate: &MergeRecord) -> bool {
        // `issue` is compared even though `last_record_for_pr` reads only
        // this issue's own lineage. That lineage is keyed by
        // `IssueRef::entity_name()`, whose `repo_slug` maps every character
        // outside `[A-Za-z0-9_.-]` to `-` — so `owner/repo#42` and
        // `owner-repo#42` share one entity and one history. Without this
        // line a hold on the second would be suppressed as a repeat of the
        // first: no comment, no record, and a human never told. Asserting an
        // invariant is cheaper than trusting it.
        self.issue
            .eq_ignore_ascii_case(&candidate.issue.canonical())
            && self.pr_number == candidate.pr_number
            && self.gate_green == candidate.gate_green
            && self.dry_run == candidate.dry_run
            && same_evidence(self.evidence.as_ref(), candidate.evidence.as_ref())
            && self.outcome == candidate.outcome
            && self.base_branch == candidate.base_branch
            && self.head_sha == candidate.head_sha
    }
}

/// Records written before `replaced` existed lack it, so a report that only
/// adds it is still the same one. The recorded one was scrubbed when it was
/// read, so scrub the other too.
fn same_evidence(recorded: Option<&Report>, candidate: Option<&Report>) -> bool {
    match (recorded, candidate) {
        (Some(recorded), Some(candidate)) => {
            recorded
                == &Report {
                    replaced: recorded.replaced.and(candidate.replaced),
                    ..candidate.clone().scrubbed()
                }
        }
        (recorded, candidate) => recorded == candidate,
    }
}

/// Every recorded merge attempt for an issue, oldest first: in the order
/// they were written ([`RecordedMergeSummary::write_seq`]), not by the wall
/// clock, for the reason [`super::review::reviews_for_issue`] gives.
pub fn merges_for_issue(
    db: &Database,
    issue: &IssueRef,
) -> Result<Vec<RecordedMergeSummary>, MemoryError> {
    let kg = KnowledgeGraph::new(db);
    let entity = match kg.resolve_entity(&issue.entity_name(), Some(ISSUE_ENTITY_TYPE)) {
        Ok(entity) => entity,
        Err(MemoryError::NotFound(_)) => return Ok(Vec::new()),
        Err(other) => return Err(other),
    };

    let triples = kg.query_entity_current_with_predicate_in_write_order(
        &entity.id,
        HAS_MERGE_PREDICATE,
        MAX_ISSUE_EDGES,
    )?;
    let mut records = Vec::new();
    for (write_seq, triple) in triples {
        let Some(object_entity) = kg.get_entity(&triple.object)? else {
            continue;
        };
        let Some(drawer) = db.get_drawer(&object_entity.name)? else {
            continue;
        };
        let body: MergeBody = serde_json::from_str(&drawer.content)?;
        records.push(RecordedMergeSummary {
            evidence: body.evidence.map(Report::scrubbed),
            drawer_id: object_entity.name.clone(),
            issue: body.issue,
            pr_number: body.pr_number,
            gate_green: body.gate_green,
            dry_run: body.dry_run,
            outcome: body.outcome,
            base_branch: body.base_branch,
            head_sha: body.head_sha,
            recorded_at: body.recorded_at,
            write_seq,
        });
    }
    // The query hands the rows back newest-written first. Every rowid is
    // distinct, so this order is total: two records stamped with the same
    // instant still sort in the order they were written, and `rfind` takes
    // the one written last.
    records.sort_by_key(|r| r.write_seq);
    Ok(records)
}

/// The most recent record for this PR at the same rehearsal-or-real footing
/// as the attempt about to be recorded.
///
/// Matching on `dry_run` is what keeps the two kinds of history from
/// interfering. A rehearsal notifies nobody, so it must never suppress a
/// real comment; and a real attempt must not make the next rehearsal look
/// like a repeat of something that was actually written to GitHub. Comparing
/// only within a footing gives each its own answer to "have we already said
/// this?".
fn last_record_for_pr(
    db: &Database,
    issue: &IssueRef,
    pr_number: u64,
    dry_run: bool,
) -> Result<Option<RecordedMergeSummary>, MemoryError> {
    Ok(records_for_pr(db, issue, pr_number, dry_run)?.next_back())
}

fn records_for_pr(
    db: &Database,
    issue: &IssueRef,
    pr_number: u64,
    dry_run: bool,
) -> Result<impl DoubleEndedIterator<Item = RecordedMergeSummary>, MemoryError> {
    let records = merges_for_issue(db, issue)?;
    // Filtered on the issue for the reason `says_the_same_as` compares it:
    // `repo_slug` collapses `owner/repo` and `owner-repo` onto one lineage
    // entity. Without this, two colliding issues polling the same PR number
    // never match each other's records — `repeat` is always `None` — and the
    // dedup inverts from losing a notification into an unbounded stream of
    // comments and records.
    // Case-insensitive for the reason `latest_review_for_pr` documents: the
    // entity these records hang off is keyed on a lowercased name, so an
    // exact match would miss this issue's own records whenever the caller
    // spelled the repo differently.
    let canonical = issue.canonical();
    Ok(records.into_iter().filter(move |r| {
        r.issue.eq_ignore_ascii_case(&canonical) && r.pr_number == pr_number && r.dry_run == dry_run
    }))
}

/// The most recent review recorded for this issue **and this PR**.
///
/// Filtering by PR number is not a nicety: an issue's reviews accumulate
/// across PRs, and a `PASS` on an abandoned PR must never authorize merging a
/// different one. Taking the *latest* rather than the latest `pass` is the
/// other half — a `needs_changes` recorded after a `pass` is the current
/// answer, and picking the pass out of the history would let a re-review's
/// finding be ignored by looking further back.
pub(crate) fn latest_review_for_pr(
    db: &Database,
    issue: &IssueRef,
    pr_number: u64,
) -> Result<Option<RecordedReviewSummary>, MemoryError> {
    let reviews: Vec<RecordedReviewSummary> = super::review::reviews_for_issue(db, issue)?;
    // Filtered on the issue as well as the PR, the third place in this
    // module that must not trust `repo_slug`. It collapses `owner/repo` and
    // `owner-repo` onto one lineage entity, and a fork pair — plausibly
    // slug-colliding, plausibly sharing commits — could therefore offer one
    // repo's `PASS` as a candidate review for the other's PR of the same
    // number. The head-SHA guard blocks that only while the two heads
    // differ, which for a fork pair is not something to rely on.
    //
    // Compared case-*insensitively*, and that is not a nicety. `canonical()`
    // preserves whatever case the caller spelled the repo in, while the
    // knowledge-graph entity these records hang off is keyed on a lowercased
    // name — so `--repo ironrace/ironmem` and `--repo ironrace/IronMem`
    // resolve to the same entity and return each other's records, but their
    // canonical strings differ. An exact comparison would then reject a
    // review that genuinely belongs to this issue and report `NotReviewed`,
    // and the PR would never merge. GitHub repo names are ASCII, so
    // `eq_ignore_ascii_case` is the same equivalence the entity id uses; the
    // slug collision this filter exists for differs by `/` versus `-`, not
    // by case, so it is still caught.
    let canonical = issue.canonical();
    Ok(reviews
        .into_iter()
        .rfind(|r| r.issue.eq_ignore_ascii_case(&canonical) && r.pr_number == pr_number))
}

#[cfg(test)]
pub(super) fn exercise_guard_chain(
    db: &Database,
    gh: &mut dyn GhRunner,
    req: &MergeRequest,
) -> Result<MergeExecution, MemoryError> {
    execute_guarded(
        db,
        gh,
        req,
        None,
        false,
        |_, _| Ok((None, None)),
        |_| Ok(()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autopilot::gh::testing::ScriptedGh;
    use crate::autopilot::gh::GhOutput;
    use crate::autopilot::review::{
        record_review, HoldReason, ReviewOutcome, ReviewRecord, ReviewVerdict, RiskClass,
    };

    // The existing scripted GitHub tests exercise the guard chain after
    // assessment validation. Public entry points are covered separately.
    fn execute_merge(
        db: &Database,
        gh: &mut dyn GhRunner,
        req: &MergeRequest,
    ) -> Result<MergeExecution, MemoryError> {
        super::exercise_guard_chain(db, gh, req)
    }

    fn issue() -> IssueRef {
        IssueRef::new("owner/repo", 42)
    }

    fn db() -> Database {
        Database::open_in_memory().expect("in-memory db")
    }

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OTHER_HEAD: &str = "2222222222222222222222222222222222222222";

    fn pass_outcome() -> ReviewOutcome {
        ReviewOutcome {
            verdict: Some(ReviewVerdict::Pass),
            risk_class: Some(RiskClass::Documentation),
            reason: Some("docs only".into()),
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: true,
        }
    }

    fn needs_changes_outcome(reason: &str) -> ReviewOutcome {
        ReviewOutcome {
            verdict: Some(ReviewVerdict::NeedsChanges),
            risk_class: Some(RiskClass::Documentation),
            reason: Some(reason.into()),
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: true,
        }
    }

    const FIRST_HEAD: &str = "3333333333333333333333333333333333333333";

    fn round_limited(dry_run: bool) -> MergeRequest<'static> {
        MergeRequest {
            round_limit: Some(RoundLimit {
                rounds: 3,
                limit: 3,
                rehearse_other_outcomes: false,
            }),
            ..request(dry_run)
        }
    }

    fn pr_comment_bodies(gh: &ScriptedGh) -> Vec<&String> {
        gh.seen
            .iter()
            .filter(|argv| argv[0] == "pr" && argv[1] == "comment")
            .map(|argv| &argv[6])
            .collect()
    }

    /// Record a review of `pr` against `main`, and return its drawer id.
    fn store_review(
        database: &Database,
        pr: u64,
        head: Option<&str>,
        outcome: ReviewOutcome,
    ) -> String {
        store_review_against(database, pr, head, Some("main"), outcome)
    }

    fn store_review_against(
        database: &Database,
        pr: u64,
        head: Option<&str>,
        base: Option<&str>,
        outcome: ReviewOutcome,
    ) -> String {
        let decision = decide_merge(true, "documentation", outcome.judgment());
        record_review(
            database,
            &ReviewRecord {
                issue: issue(),
                pr_number: pr,
                dispatch_class: "documentation".into(),
                head_sha: head.map(|h| h.to_string()),
                base_branch: base.map(|b| b.to_string()),
                outcome,
                decision,
                round: None,
            },
        )
        .expect("review should record")
        .drawer_id
    }

    fn pr_view_ok(state: &str, head: &str) -> GhOutput {
        pr_view_reviewed(state, head, "")
    }

    /// A PR view carrying an explicit `reviewDecision` — `APPROVED`,
    /// `REVIEW_REQUIRED`, or empty for a base that requires nothing.
    fn pr_view_reviewed(state: &str, head: &str, review_decision: &str) -> GhOutput {
        GhOutput::ok(&format!(
            r#"{{"state":"{state}","isDraft":false,"mergeable":"MERGEABLE",
                "mergeStateStatus":"CLEAN","baseRefName":"main",
                "headRefName":"autopilot/owner-repo-42","headRefOid":"{head}",
                "reviewDecision":"{review_decision}",
                "url":"https://github.com/owner/repo/pull/7"}}"#
        ))
    }

    /// The classic protection endpoint's 404. On its own it no longer
    /// answers the question — [`no_rules`] is what completes it.
    fn unprotected() -> GhOutput {
        GhOutput::failed("", "gh: Branch not protected (HTTP 404)")
    }

    /// The rulesets endpoint reporting no rules in force.
    fn no_rules() -> GhOutput {
        GhOutput::ok("[[]]")
    }

    /// `gh label create` for a label the repo does not have yet. Every plan
    /// that *adds* a label now provisions it first.
    fn label_created() -> GhOutput {
        GhOutput::ok("")
    }

    /// Classic protection requiring one approving review, admins included —
    /// this very repository's configuration.
    fn protected_requiring_one_approval() -> GhOutput {
        GhOutput::ok(
            r#"{"required_pull_request_reviews":{"required_approving_review_count":1},
                "enforce_admins":{"enabled":true}}"#,
        )
    }

    fn request(dry_run: bool) -> MergeRequest<'static> {
        static ISSUE: std::sync::OnceLock<IssueRef> = std::sync::OnceLock::new();
        MergeRequest {
            issue: ISSUE.get_or_init(issue),
            pr_number: 7,
            gate_green: true,
            strategy: MergeStrategy::Squash,
            delete_branch: true,
            dry_run,
            round_limit: None,
        }
    }

    #[test]
    fn enforce_no_configuration_cannot_merge_a_legacy_pass() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
        ]);
        let exec = super::execute_merge(&database, &mut gh_runner, &request(true)).unwrap();
        assert_eq!(
            serde_json::to_value(exec).unwrap()["hold"],
            "missing_evidence"
        );
        assert_eq!(gh_runner.seen.len(), 1);
    }

    // ── the happy path ──────────────────────────────────────────────────

    #[test]
    fn a_clean_low_risk_pass_on_an_unprotected_branch_merges() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            // clearing the labels: read, then edit
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.merged(), "{:?}", exec.outcome);
        let merge_argv = &gh_runner.seen[3];
        assert!(merge_argv.contains(&"--squash".to_string()));
        assert!(
            merge_argv.contains(&"--match-head-commit".to_string())
                && merge_argv.contains(&HEAD.to_string()),
            "the merge must pin the reviewed commit: {merge_argv:?}"
        );
    }

    #[test]
    fn a_merged_issue_is_stripped_of_every_agent_label() {
        // Otherwise a stale `agent:ready` makes the Lead re-pick finished
        // work on every poll, forever.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        let plan = exec.label_plan.expect("a merge clears labels");
        assert!(plan.add.is_empty(), "a merged issue gets no new label");
        assert_eq!(plan.remove, vec!["agent:ready".to_string()]);
    }

    #[test]
    fn a_dry_run_checks_everything_and_writes_nothing_to_github() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(true)).unwrap();

        assert!(
            matches!(exec.outcome, MergeOutcome::WouldMerge { .. }),
            "{:?}",
            exec.outcome
        );
        assert_eq!(
            gh_runner.seen.len(),
            3,
            "only the reads happened: the PR view and the two protection lookups"
        );
        assert!(!exec.commented);
        assert!(exec.label_plan.is_none());
    }

    // ── review guards ───────────────────────────────────────────────────

    #[test]
    fn an_unreviewed_pr_is_never_merged_but_github_is_still_asked_first() {
        // This used to assert that an unreviewed PR cost *no* API calls,
        // because the review lookup came first. That saving bought a wrong
        // answer: a PR a human had already merged, whose review was never
        // recorded, was told "PR #7 was not merged … the pull request stays
        // open" and parked in `agent:blocked`. One `gh pr view` is the price
        // of never asserting a pull request's state without looking at it.
        let database = db();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(exec.outcome.hold(), Some(&MergeHold::NotReviewed));
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|a| a.contains(&"merge".to_string())),
            "nothing may be merged"
        );
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|a| a.iter().any(|s| s.contains("protection"))),
            "and nothing beyond the PR read is asked: {:?}",
            gh_runner.seen
        );
    }

    #[test]
    fn a_merged_pr_is_recognised_even_when_no_review_was_ever_recorded() {
        // The path the storage-first ordering hid: a human opens, reviews
        // and merges the PR before Autopilot's reviewer ever runs.
        let database = db();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.landed(), "{:?}", exec.outcome);
        assert!(exec.outcome.hold().is_none(), "a landed PR is not a hold");
    }

    #[test]
    fn a_merged_pr_is_recognised_even_when_the_gate_has_since_gone_red() {
        // And the second hidden path: the review passed, the PR was merged,
        // and the gate then went red on an unrelated commit. `decide_merge`
        // held before anyone asked GitHub anything.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(
            &database,
            &mut gh_runner,
            &MergeRequest {
                gate_green: false,
                ..request(false)
            },
        )
        .unwrap();

        assert!(exec.outcome.landed(), "{:?}", exec.outcome);
    }

    #[test]
    fn a_review_recorded_under_a_differently_cased_repo_still_authorizes_the_merge() {
        // `canonical()` keeps the caller's spelling; the knowledge-graph
        // entity is keyed on a lowercased name. So these two resolve to one
        // entity and see each other's records, and an exact string filter
        // would report a reviewed PR as `NotReviewed` — blocking the merge
        // forever on nothing but a capital letter.
        let database = db();
        let recorded_as = IssueRef::new("Owner/Repo", 42);
        let merged_as = IssueRef::new("owner/repo", 42);

        let outcome = pass_outcome();
        let decision = decide_merge(true, "documentation", outcome.judgment());
        record_review(
            &database,
            &ReviewRecord {
                issue: recorded_as,
                pr_number: 7,
                dispatch_class: "documentation".into(),
                head_sha: Some(HEAD.into()),
                base_branch: Some("main".into()),
                outcome,
                decision,
                round: None,
            },
        )
        .unwrap();

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
        ]);
        let exec = execute_merge(
            &database,
            &mut gh_runner,
            &MergeRequest {
                issue: &merged_as,
                pr_number: 7,
                gate_green: true,
                strategy: MergeStrategy::Squash,
                delete_branch: true,
                dry_run: false,
                round_limit: None,
            },
        )
        .unwrap();

        assert!(
            exec.outcome.merged(),
            "a capital letter must not withhold a recorded review: {:?}",
            exec.outcome
        );
    }

    #[test]
    fn a_pass_on_a_slug_colliding_issue_does_not_authorize_this_one() {
        // `repo_slug` maps `/` to `-`, so `own/er-repo#7` and `own-er/repo#7`
        // share one lineage entity — a fork pair, plausibly sharing commits.
        // One repo's `PASS` must not authorize the other's PR of the same
        // number, and the head-SHA guard cannot be relied on to catch it.
        let database = db();
        let other = IssueRef::new("own/er-repo", 42);
        let mine = IssueRef::new("own-er/repo", 42);
        assert_eq!(other.slug(), mine.slug(), "the collision under test");

        let outcome = pass_outcome();
        let decision = decide_merge(true, "documentation", outcome.judgment());
        record_review(
            &database,
            &ReviewRecord {
                issue: other.clone(),
                pr_number: 7,
                dispatch_class: "documentation".into(),
                head_sha: Some(HEAD.into()),
                base_branch: Some("main".into()),
                outcome,
                decision,
                round: None,
            },
        )
        .unwrap();

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        let exec = execute_merge(
            &database,
            &mut gh_runner,
            &MergeRequest {
                issue: &mine,
                pr_number: 7,
                gate_green: true,
                strategy: MergeStrategy::Squash,
                delete_branch: true,
                dry_run: false,
                round_limit: None,
            },
        )
        .unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::NotReviewed),
            "another issue's review is not this one's: {:?}",
            exec.outcome
        );
    }

    #[test]
    fn a_pass_on_a_different_pr_does_not_authorize_this_one() {
        // The whole reason `latest_review_for_pr` filters by PR number.
        let database = db();
        store_review(&database, 99, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(exec.outcome.hold(), Some(&MergeHold::NotReviewed));
    }

    #[test]
    fn a_later_needs_changes_overrides_an_earlier_pass() {
        // Taking the latest review rather than the latest *passing* one:
        // otherwise a re-review's finding is ignored by looking further back.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        std::thread::sleep(std::time::Duration::from_millis(5));
        store_review(
            &database,
            7,
            Some(HEAD),
            ReviewOutcome {
                verdict: Some(ReviewVerdict::NeedsChanges),
                risk_class: Some(RiskClass::Documentation),
                reason: Some("found something".into()),
                follow_up: None,
                total_cost_usd: None,
                token_usage: None,
                timed_out: false,
                process_success: true,
            },
        );
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::Review(HoldReason::NeedsChanges))
        );
    }

    #[test]
    fn a_red_gate_holds_even_on_a_recorded_pass() {
        // `gate_green` is present tense: a PASS recorded when the gate was
        // green says nothing about a gate that has since gone red.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        let req = MergeRequest {
            gate_green: false,
            ..request(false)
        };

        let exec = execute_merge(&database, &mut gh_runner, &req).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::Review(HoldReason::GateNotGreen))
        );
    }

    #[test]
    fn a_high_risk_class_holds_even_with_a_pass() {
        let database = db();
        let outcome = ReviewOutcome {
            risk_class: Some(RiskClass::Security),
            ..pass_outcome()
        };
        // Recorded with a matching dispatch class so the *only* thing holding
        // it is the class being high-risk.
        let decision = decide_merge(true, "security", outcome.judgment());
        record_review(
            &database,
            &ReviewRecord {
                issue: issue(),
                pr_number: 7,
                dispatch_class: "security".into(),
                head_sha: Some(HEAD.into()),
                base_branch: Some("main".into()),
                outcome,
                decision,
                round: None,
            },
        )
        .unwrap();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::Review(HoldReason::HighRiskClass {
                class: RiskClass::Security
            }))
        );
    }

    // ── freshness guards ────────────────────────────────────────────────

    #[test]
    fn a_hold_after_a_new_review_is_a_new_record_not_a_repeat() {
        // Greptile P1 on #371: `record_once` dedups an identical hold, so
        // the recorded hold that bounds the failed-review streak never
        // advanced once a new review had landed — a re-queued issue went
        // straight back to the hold without a fresh review. A review
        // recorded after the previous hold makes the next identical hold
        // a new fact, and it must be appended.
        let database = db();
        let failed = ReviewOutcome {
            verdict: None,
            risk_class: None,
            reason: None,
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: false,
        };
        let script = || {
            ScriptedGh::new(vec![
                Ok(pr_view_ok("OPEN", HEAD)),
                Ok(GhOutput::ok(r#"{"labels":[]}"#)),
                Ok(GhOutput::ok("")),
                Ok(label_created()),
                Ok(GhOutput::ok("")),
            ])
        };
        store_review(&database, 7, Some(HEAD), failed.clone());
        let mut gh_runner = script();
        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();
        assert!(matches!(
            exec.outcome,
            MergeOutcome::Held(MergeHold::Review(_))
        ));
        assert_eq!(merges_for_issue(&database, &issue()).unwrap().len(), 1);

        std::thread::sleep(std::time::Duration::from_millis(5));
        store_review(&database, 7, Some(HEAD), failed);
        let mut gh_runner = script();
        execute_merge(&database, &mut gh_runner, &request(false)).unwrap();
        assert_eq!(
            merges_for_issue(&database, &issue()).unwrap().len(),
            2,
            "a hold after a new review must be appended, not deduped"
        );
    }

    #[test]
    fn a_review_written_after_the_hold_is_newer_even_when_its_clock_says_before() {
        // #406: "a new review since the last hold" is decided by write
        // order. A clock stepped back between the hold and the review would
        // stamp the review earlier than the hold, and a `recorded_at`
        // comparison would then dedup the next hold as a repeat.
        let database = db();
        let failed = ReviewOutcome {
            verdict: None,
            risk_class: None,
            reason: None,
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: false,
        };
        let script = || {
            ScriptedGh::new(vec![
                Ok(pr_view_ok("OPEN", HEAD)),
                Ok(GhOutput::ok(r#"{"labels":[]}"#)),
                Ok(GhOutput::ok("")),
                Ok(label_created()),
                Ok(GhOutput::ok("")),
            ])
        };
        store_review(&database, 7, Some(HEAD), failed.clone());
        let mut gh_runner = script();
        execute_merge(&database, &mut gh_runner, &request(false)).unwrap();
        assert_eq!(merges_for_issue(&database, &issue()).unwrap().len(), 1);

        let after_the_hold = store_review(&database, 7, Some(HEAD), failed);
        super::super::review::restamp_review_for_test(
            &database,
            &after_the_hold,
            "2000-01-01T00:00:00+00:00",
        );
        let mut gh_runner = script();
        execute_merge(&database, &mut gh_runner, &request(false)).unwrap();
        let merges = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(
            merges.len(),
            2,
            "a review written after the hold is new, whatever its stamp says"
        );
        assert!(merges[0].write_seq < merges[1].write_seq);
    }

    #[test]
    fn a_review_that_moved_on_is_stale_and_holds() {
        // Goal 5: no change reaches the default branch without a reviewer
        // having read *it*.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", OTHER_HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::ReviewIsStale {
                reviewed_head: HEAD.into(),
                current_head: OTHER_HEAD.into(),
            })
        );
    }

    #[test]
    fn a_review_with_no_recorded_head_cannot_authorize_a_merge() {
        // Every review recorded before rung 6 is in this state, and "we don't
        // know what was reviewed" must not read as "nothing changed".
        let database = db();
        store_review(&database, 7, None, pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(
                exec.outcome.hold(),
                Some(MergeHold::ReviewHeadUnknown { .. })
            ),
            "{:?}",
            exec.outcome
        );
    }

    #[test]
    fn a_retargeted_pr_holds_because_the_reviewed_diff_is_not_the_one_landing() {
        // The review read `develop..head`; the PR now targets `main`, so the
        // diff that would land is one no reviewer has seen.
        let database = db();
        store_review_against(&database, 7, Some(HEAD), Some("develop"), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)), // baseRefName is "main"
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::BaseBranchMismatch {
                reviewed_base: "develop".into(),
                current_base: "main".into(),
            })
        );
    }

    #[test]
    fn a_review_with_no_recorded_base_skips_the_comparison_rather_than_inventing_one() {
        // Every review recorded before the field existed: unknown is not a
        // mismatch, and the head-SHA guard still protects the diff.
        let database = db();
        store_review_against(&database, 7, Some(HEAD), None, pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.merged(), "{:?}", exec.outcome);
    }

    #[test]
    fn head_comparison_is_case_insensitive() {
        let database = db();
        store_review(&database, 7, Some(&HEAD.to_uppercase()), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.merged(), "{:?}", exec.outcome);
    }

    // ── PR-state guards ─────────────────────────────────────────────────

    #[test]
    fn an_already_merged_pr_is_stood_down_from_rather_than_held() {
        // A hold says "this PR is still open and waiting on somebody". Said
        // of a merged PR it produced three false sentences in two — "was not
        // merged", "stays open", "labeled for a human" — and parked the
        // issue in `agent:blocked`, the one label that auto-resumes, which
        // re-queues work that has already landed.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome,
            MergeOutcome::AlreadyMerged {
                head_sha: HEAD.into()
            }
        );
        assert!(
            !exec.outcome.merged(),
            "Autopilot did not merge it, and the record must not say it did"
        );
        assert!(exec.outcome.landed());
        let plan = exec.label_plan.expect("a landed PR clears the labels");
        assert!(plan.add.is_empty(), "no agent:* label survives a merge");
        assert_eq!(plan.remove, vec!["agent:ready".to_string()]);
    }

    #[test]
    fn the_already_merged_comment_does_not_claim_the_pr_is_open() {
        let body = render_already_merged_comment(&request(false), true);
        assert!(body.contains("already merged"));
        assert!(!body.contains("was not merged"));
        assert!(!body.contains("stays open"));
        assert!(!body.contains("agent:blocked"));
    }

    #[test]
    fn a_failed_clear_reaches_the_comment_that_describes_it() {
        // The renderer is tested with both booleans and the ordering is
        // tested with a *successful* clear — so a regression that hard-coded
        // `true` at the call site would pass both and restore exactly the
        // falsehood this exists to remove. This pins the wiring.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.label_error.is_some(), "the clear failed");
        assert!(exec.commented);
        let comment = gh_runner
            .seen
            .iter()
            .find(|a| a.contains(&"comment".to_string()))
            .expect("the issue must be commented on");
        let body = comment.join(" ");
        assert!(
            body.contains("could **not** be cleared"),
            "the comment must carry the failure through: {body}"
        );
        assert!(
            !body.contains("has been cleared"),
            "and must not also claim success: {body}"
        );
    }

    #[test]
    fn the_already_merged_comment_does_not_claim_a_label_clear_that_failed() {
        // Written before the clear was attempted, this sentence stood as a
        // falsehood on the issue whenever `gh issue edit` refused — and the
        // record dedup guaranteed no later run would correct it.
        let cleared = render_already_merged_comment(&request(false), true);
        assert!(cleared.contains("has been cleared"), "{cleared}");

        let failed = render_already_merged_comment(&request(false), false);
        assert!(
            !failed.contains("has been cleared"),
            "must not claim a clear that did not happen: {failed}"
        );
        assert!(failed.contains("could **not** be cleared"), "{failed}");
        assert!(
            failed.contains("picked up again"),
            "and must say what that means for the human: {failed}"
        );
    }

    #[test]
    fn a_landing_is_announced_even_if_the_branch_cannot_be_listed() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::failed("", "HTTP 403: rate limit")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.commented && exec.branch_in_use);
        assert!(exec.label_error.is_some());
        let body = gh_runner.seen.last().unwrap().join(" ");
        assert!(body.contains("could **not** be cleared"), "{body}");
    }

    #[test]
    fn an_already_merged_pr_clears_its_labels_before_it_says_it_did() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.commented);
        let label_call = gh_runner
            .seen
            .iter()
            .position(|a| a.contains(&"edit".to_string()))
            .expect("the labels must be edited");
        let comment_call = gh_runner
            .seen
            .iter()
            .position(|a| a.contains(&"comment".to_string()))
            .expect("the issue must be commented on");
        assert!(
            label_call < comment_call,
            "the clear must precede the sentence describing it: {:?}",
            gh_runner.seen
        );
    }

    #[test]
    fn a_closed_but_unmerged_pr_is_still_a_hold() {
        // The distinction is merged-versus-not, not open-versus-not: a PR
        // somebody closed without merging genuinely does await a human.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("CLOSED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::PrNotOpen {
                state: "CLOSED".into()
            })
        );
        let plan = exec.label_plan.expect("a hold labels the issue");
        assert_eq!(plan.add, vec!["agent:blocked".to_string()]);
    }

    #[test]
    fn a_draft_pr_holds() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok(&format!(
                r#"{{"state":"OPEN","isDraft":true,"mergeable":"MERGEABLE",
                    "mergeStateStatus":"CLEAN","baseRefName":"main",
                    "headRefName":"h","headRefOid":"{HEAD}","url":"u"}}"#
            ))),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(exec.outcome.hold(), Some(&MergeHold::PrIsDraft));
    }

    #[test]
    fn a_conflicting_pr_holds() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok(&format!(
                r#"{{"state":"OPEN","isDraft":false,"mergeable":"CONFLICTING",
                    "mergeStateStatus":"DIRTY","baseRefName":"main",
                    "headRefName":"h","headRefOid":"{HEAD}","url":"u"}}"#
            ))),
            // the protection lookups now precede the mergeability guard
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(exec.outcome.hold(), Some(MergeHold::PrNotMergeable { .. })),
            "{:?}",
            exec.outcome
        );
    }

    #[test]
    fn an_unknown_merge_state_holds_because_not_yet_computed_is_not_yes() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok(&format!(
                r#"{{"state":"OPEN","isDraft":false,"mergeable":"UNKNOWN",
                    "mergeStateStatus":"UNKNOWN","baseRefName":"main",
                    "headRefName":"h","headRefOid":"{HEAD}","url":"u"}}"#
            ))),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(matches!(
            exec.outcome.hold(),
            Some(MergeHold::PrNotMergeable { .. })
        ));
    }

    #[test]
    fn an_unstable_but_mergeable_pr_still_merges() {
        // UNSTABLE = a non-required check is red. GitHub will merge it, and
        // refusing would make Autopilot useless in any repo with an optional
        // check.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok(&format!(
                r#"{{"state":"OPEN","isDraft":false,"mergeable":"MERGEABLE",
                    "mergeStateStatus":"UNSTABLE","baseRefName":"main",
                    "headRefName":"h","headRefOid":"{HEAD}","url":"u"}}"#
            ))),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.merged(), "{:?}", exec.outcome);
    }

    // ── branch protection ───────────────────────────────────────────────

    #[test]
    fn a_branch_requiring_a_human_approval_holds() {
        // The ladder's open question, answered by asking GitHub rather than
        // by assuming. This is this very repository's configuration.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::HumanApprovalRequired {
                base: "main".into(),
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: true,
                review_decision: "REVIEW_REQUIRED".into(),
            })
        );
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|a| a.contains(&"merge".to_string())),
            "no merge may be attempted against a protected branch"
        );
        // #346: not `agent:blocked`. That label strips `agent:ready`, drops
        // the issue out of `advance`'s listing, and resumes only on a comment
        // — so the approval this hold is waiting for could never resume it.
        assert!(
            exec.label_plan.is_none(),
            "an approval hold leaves the labels alone: {:?}",
            exec.label_plan
        );
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|a| a.starts_with(&["issue".to_string(), "edit".to_string()])),
            "no label may be written: {:?}",
            gh_runner.seen
        );
        assert!(exec.commented, "the human must be notified");
    }

    #[test]
    fn an_approved_pr_on_a_protected_branch_merges() {
        // The rung's headline claim, and the one that did not work. Branch
        // protection describes the *branch*: it still says "an approving
        // review is required" after one has been given, so reading only the
        // rule refused an approved PR forever — on a repo with required
        // reviews, which is this one, rung 6 could never merge anything.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "APPROVED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.merged(), "{:?}", exec.outcome);
    }

    #[test]
    fn an_unapproved_pr_is_told_it_needs_an_approval_not_that_it_is_unmergeable() {
        // GitHub reports `mergeStateStatus: BLOCKED` for a PR whose only
        // problem is the missing approval. Checking mergeability first made
        // the protection guard unreachable in exactly the configuration it
        // exists for, and handed the human a symptom instead of a cause.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok(&format!(
                r#"{{"state":"OPEN","isDraft":false,"mergeable":"MERGEABLE",
                    "mergeStateStatus":"BLOCKED","baseRefName":"main",
                    "headRefName":"h","headRefOid":"{HEAD}",
                    "reviewDecision":"REVIEW_REQUIRED","url":"u"}}"#
            ))),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(
                exec.outcome.hold(),
                Some(MergeHold::HumanApprovalRequired { .. })
            ),
            "{:?}",
            exec.outcome
        );
        let summary = exec.outcome.hold().unwrap().summary();
        assert!(
            summary.contains("main requires 1 approving review"),
            "{summary}"
        );
        assert!(
            summary.contains("REVIEW_REQUIRED"),
            "the human is told what GitHub currently says: {summary}"
        );
    }

    #[test]
    fn an_approved_pr_that_github_still_blocks_is_held_on_the_real_reason() {
        // Approval satisfies the protection guard but is not a merge: a
        // required check that is still red must hold, on its own reason.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok(&format!(
                r#"{{"state":"OPEN","isDraft":false,"mergeable":"MERGEABLE",
                    "mergeStateStatus":"BLOCKED","baseRefName":"main",
                    "headRefName":"h","headRefOid":"{HEAD}",
                    "reviewDecision":"APPROVED","url":"u"}}"#
            ))),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(exec.outcome.hold(), Some(MergeHold::PrNotMergeable { .. })),
            "{:?}",
            exec.outcome
        );
    }

    #[test]
    fn unreadable_protection_holds_rather_than_reading_as_unprotected() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
            // the rules endpoint needs no admin and is still consulted, but
            // finding no ruleset cannot vouch for classic protection we were
            // not allowed to read
            Ok(no_rules()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(
                exec.outcome.hold(),
                Some(MergeHold::ProtectionUnknown { .. })
            ),
            "{:?}",
            exec.outcome
        );
    }

    #[test]
    fn a_timeout_at_either_protection_endpoint_records_and_reports_the_hold() {
        let timeout = || Err(MemoryError::Validation("gh timed out".into()));
        for (classic, rules) in [(timeout(), Ok(no_rules())), (Ok(unprotected()), timeout())] {
            let database = db();
            store_review(&database, 7, Some(HEAD), pass_outcome());
            let mut gh = ScriptedGh::new(vec![
                Ok(pr_view_ok("OPEN", HEAD)),
                classic,
                rules,
                Ok(GhOutput::ok(r#"{"labels":[]}"#)),
                Ok(GhOutput::ok("")),
                Ok(label_created()),
                Ok(GhOutput::ok("")),
            ]);
            let exec = execute_merge(&database, &mut gh, &request(false)).unwrap();
            assert!(matches!(exec.outcome.hold(),
                Some(MergeHold::ProtectionUnknown { detail }) if detail.contains("timed out")));
            assert!(exec.commented);
            assert!(exec.record_appended);
            assert!(gh.seen.iter().any(|args| args
                .windows(2)
                .any(|w| w == ["--add-label", "agent:blocked"])));
            assert!(!gh.seen.iter().any(|args| args[..2] == ["pr", "merge"]));
        }
    }

    #[test]
    fn a_timeout_before_pr_or_label_state_is_known_cannot_guess_a_disposition() {
        let timeout = || Err(MemoryError::Validation("gh timed out".into()));
        for responses in [
            vec![timeout()],
            vec![Ok(pr_view_ok("OPEN", HEAD)), timeout()],
        ] {
            let database = db();
            let mut gh = ScriptedGh::new(responses);
            let error = execute_merge(&database, &mut gh, &request(false)).unwrap_err();
            assert!(error.to_string().contains("timed out"));
            assert!(gh.seen.iter().all(|args| args[1] == "view"));
        }
    }

    #[test]
    fn a_refused_merge_command_becomes_a_hold_not_an_error() {
        // GitHub refusing is information for a human, not a crash: an `Err`
        // here would skip the label and the comment the spec requires.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::failed("", "Pull request is not mergeable")),
            // the re-read that decides whether the failure was pre- or
            // post-mutation: still OPEN, so it was pre-mutation
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(
                exec.outcome.hold(),
                Some(MergeHold::MergeCommandFailed { .. })
            ),
            "{:?}",
            exec.outcome
        );
        assert!(exec.commented);
    }

    #[test]
    fn a_timed_out_merge_is_reconciled_against_github() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Err(MemoryError::Validation("gh timed out after 60s".into())),
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);
        let exec = execute_merge(&database, &mut runner, &request(false)).unwrap();
        assert!(exec.outcome.merged());
        assert!(!exec.commented);
        assert_eq!(exec.label_plan.unwrap().remove, vec!["agent:ready"]);
    }

    #[test]
    fn a_merge_command_that_failed_after_the_merge_landed_is_reported_as_a_merge() {
        // `gh pr merge` merges and *then* deletes the head branch, so a
        // refused deletion exits non-zero on a PR that is merged. Believing
        // the exit code told a human "PR #7 was not merged" about a merged
        // PR and parked the issue in `agent:blocked`, which auto-resumes.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::failed(
                "",
                "failed to delete remote branch autopilot/owner-repo-42: HTTP 403",
            )),
            // the re-read: GitHub says it is merged, and that outranks the
            // exit code
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.merged(), "{:?}", exec.outcome);
        assert!(!exec.commented, "a merge posts no 'was not merged' comment");
        let plan = exec.label_plan.expect("a merge clears labels");
        assert_eq!(plan.remove, vec!["agent:ready".to_string()]);
    }

    #[test]
    fn a_merge_command_failure_whose_re_read_also_fails_still_holds() {
        // The re-read answers nothing, so the merge command's own failure is
        // the most useful thing to report — and it must not become an `Err`
        // that skips the label and the comment.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::failed("", "HTTP 502")),
            Ok(GhOutput::failed("", "HTTP 502")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            matches!(
                exec.outcome.hold(),
                Some(MergeHold::MergeResultUnknown { .. })
            ),
            "an unanswered re-read is not a definite 'not merged': {:?}",
            exec.outcome
        );
        let summary = exec.outcome.hold().unwrap().summary();
        assert!(summary.contains("unknown"), "{summary}");
        assert!(exec.commented);
    }

    // ── storage ─────────────────────────────────────────────────────────

    #[test]
    fn a_repeated_hold_appends_no_second_record_and_names_the_first() {
        // Merge records share the issue entity with reviews. A hold that
        // never resolves is polled indefinitely, and appending an identical
        // record every pass grew the trail without adding a fact — until, at
        // the traversal cap, the reviews fell out of the window and this
        // module read "never reviewed" and held the PR forever. The
        // per-predicate budget makes that unreachable; not writing the
        // repeat at all is why the trail stays readable.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let first = {
            let mut gh_runner = ScriptedGh::new(vec![
                Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
                Ok(protected_requiring_one_approval()),
                Ok(GhOutput::ok(r#"{"labels":[]}"#)),
                Ok(GhOutput::ok("")),
                Ok(label_created()),
                Ok(GhOutput::ok("")),
            ]);
            execute_merge(&database, &mut gh_runner, &request(false)).unwrap()
        };
        assert!(first.record_appended);

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:blocked"}]}"#)),
        ]);
        let second = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(!second.record_appended, "the repeat states nothing new");
        assert_eq!(
            second.record_drawer_id, first.record_drawer_id,
            "the report still names the record that says this"
        );
        assert_eq!(merges_for_issue(&database, &issue()).unwrap().len(), 1);
    }

    #[test]
    fn a_hold_that_changed_is_a_new_fact_and_is_recorded() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", OTHER_HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        let second = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(second.record_appended);
        let records = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(records.len(), 2, "two different holds are two facts");
        assert!(records.iter().all(|r| !r.outcome.merged()));
    }

    #[test]
    fn a_rehearsal_and_a_real_attempt_keep_separate_histories() {
        // A dry run notifies nobody, so it must never suppress a real
        // comment — nor be suppressed by one.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        for dry in [true, true, false] {
            let mut responses = vec![
                Ok(pr_view_ok("OPEN", HEAD)),
                Ok(unprotected()),
                Ok(no_rules()),
            ];
            if !dry {
                responses.push(Ok(GhOutput::ok("merged")));
                responses.push(Ok(GhOutput::ok(r#"{"labels":[]}"#)));
            }
            let mut gh_runner = ScriptedGh::new(responses);
            execute_merge(&database, &mut gh_runner, &request(dry)).unwrap();
        }

        let records = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(
            records.len(),
            2,
            "the repeated rehearsal collapses; the real merge does not: {records:?}"
        );
        assert!(records[0].dry_run && !records[1].dry_run);
    }

    #[test]
    fn the_same_hold_is_not_commented_on_twice() {
        // `HumanApprovalRequired` on a protected branch never resolves on its
        // own, so a poll loop would bury the issue in identical comments —
        // the shape `exhaust_issue` already refuses.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let first = {
            let mut gh_runner = ScriptedGh::new(vec![
                Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
                Ok(protected_requiring_one_approval()),
                Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
                Ok(GhOutput::ok("")),
            ]);
            execute_merge(&database, &mut gh_runner, &request(false)).unwrap()
        };
        assert!(first.commented, "the first hold must notify the human");

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
        ]);
        let second = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(!second.commented, "the same hold says nothing new");
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|a| a.contains(&"comment".to_string())),
            "no comment may be posted: {:?}",
            gh_runner.seen
        );
        assert!(
            !second.record_drawer_id.is_empty(),
            "the report still names the record that already says this"
        );
    }

    #[test]
    fn a_comment_that_failed_to_post_does_not_suppress_the_next_one() {
        // The record is what suppresses the next run's comment, so writing
        // it before the comment meant a failed post left a record claiming
        // the hold had been reported — and the human was never told, on that
        // run or any later one, because the reason had not changed.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
        ]);
        let err = execute_merge(&database, &mut gh_runner, &request(false)).unwrap_err();
        assert!(err.to_string().contains("403"), "{err}");
        assert!(
            merges_for_issue(&database, &issue()).unwrap().is_empty(),
            "an unsent comment leaves no record claiming it was sent"
        );

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
        ]);
        let second = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(second.commented, "the human must still be told");
    }

    #[test]
    fn a_hold_on_an_exhausted_issue_leaves_the_stop_sign_up() {
        // `agent:exhausted` never self-resumes, per the spec. But
        // `set_exclusive_label` removes every *other* `agent:*` label, so
        // applying `agent:blocked` unconditionally moved an exhausted issue
        // to the one label that *does* auto-resume — Autopilot clearing its
        // own permanent stop sign.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:exhausted"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.outcome.hold().is_some());
        assert!(
            exec.label_plan.is_none(),
            "no label transition at all: {:?}",
            exec.label_plan
        );
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|a| a.contains(&"--add-label".to_string())),
            "nothing may be added over agent:exhausted: {:?}",
            gh_runner.seen
        );
        assert!(exec.commented, "the attempt is still explained");
    }

    #[test]
    fn a_hold_that_changed_is_commented_on_again() {
        // Suppressing a *different* reason would hide new information.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", OTHER_HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        let second = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(matches!(
            second.outcome.hold(),
            Some(MergeHold::ReviewIsStale { .. })
        ));
        assert!(second.commented, "a new reason is new information");
    }

    #[test]
    fn a_merge_is_recorded_even_when_the_label_write_fails() {
        // The merge already happened and cannot be undone; losing the audit
        // record of the only irreversible action would be the worse half.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(
            exec.outcome.merged(),
            "a merge that happened must be reported as one: {:?}",
            exec.outcome
        );
        let label_error = exec.label_error.expect("the label failure is reported");
        assert!(label_error.contains("403"), "{label_error}");
        assert!(exec.label_plan.is_none());

        let records = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(records.len(), 1, "the merge must still be on the record");
        assert!(records[0].outcome.merged());
    }

    #[test]
    fn a_dry_run_is_recorded_as_a_dry_run() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
        ]);
        execute_merge(&database, &mut gh_runner, &request(true)).unwrap();

        let records = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].dry_run, "a rehearsal must not read as a merge");
        assert!(!records[0].outcome.merged());
    }

    #[test]
    fn the_json_shape_puts_the_outcome_tag_at_the_top_level() {
        // The defect the previous review pass fixed for `ExhaustExecution`,
        // with a regression test, and that was applied to one twin and not
        // the other: without the flatten, `merge --json` emits
        // `{"outcome":{"outcome":"merged",…}}`.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::ok("merged")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
        ]);
        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        let json = serde_json::to_value(&exec).unwrap();
        assert_eq!(json["outcome"], "merged");
        assert_eq!(json["strategy"], "squash");
        assert_eq!(json["head_sha"], HEAD);
        assert!(
            json["outcome"]["outcome"].is_null(),
            "no doubly-nested tag: {json}"
        );
    }

    #[test]
    fn an_issue_with_no_merges_reads_back_empty() {
        let database = db();
        assert!(merges_for_issue(&database, &issue()).unwrap().is_empty());
    }

    #[test]
    fn a_closed_pr_is_reported_closed_even_when_nothing_was_ever_reviewed() {
        // The open check sits above the storage guards precisely so that
        // `NotReviewed` — whose comment says "the pull request stays open" —
        // cannot be reached on a PR somebody closed.
        let database = db();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("CLOSED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::PrNotOpen {
                state: "CLOSED".into()
            }),
            "a closed PR's state outranks the missing review: {:?}",
            exec.outcome
        );
    }

    #[test]
    fn a_closed_pr_is_reported_closed_even_when_the_gate_is_red() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("CLOSED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(
            &database,
            &mut gh_runner,
            &MergeRequest {
                gate_green: false,
                ..request(false)
            },
        )
        .unwrap();

        assert!(
            matches!(exec.outcome.hold(), Some(MergeHold::PrNotOpen { .. })),
            "{:?}",
            exec.outcome
        );
    }

    #[test]
    fn every_hold_that_claims_the_pr_is_open_is_only_reachable_on_an_open_pr() {
        // The positive list in `pr_definitely_still_open` is only sound if
        // `evaluate` cannot produce those holds for a non-open PR. The open
        // guard's position is what makes that true, so pin the pairing.
        for hold in [
            MergeHold::NotReviewed,
            MergeHold::Review(HoldReason::GateNotGreen),
            MergeHold::PrIsDraft,
        ] {
            assert!(
                hold.pr_definitely_still_open(),
                "{hold:?} claims the PR is open"
            );
        }
        for hold in [
            MergeHold::PrNotOpen {
                state: "CLOSED".into(),
            },
            MergeHold::MergeResultUnknown {
                detail: String::new(),
                read_failure: String::new(),
            },
        ] {
            assert!(!hold.pr_definitely_still_open(), "{hold:?}");
        }
    }

    #[test]
    fn no_hold_comment_claims_the_pr_is_open_while_saying_it_is_closed() {
        // The exclusion-list version of `pr_definitely_still_open` printed
        // "The pull request stays open" three lines under "the PR is CLOSED,
        // not open".
        for hold in [
            MergeHold::PrNotOpen {
                state: "CLOSED".into(),
            },
            MergeHold::MergeResultUnknown {
                detail: "exit 1".into(),
                read_failure: "HTTP 502".into(),
            },
        ] {
            let body = render_hold_comment(&request(false), &hold, HoldDisposition::Blocked);
            assert!(
                !body.contains("stays open"),
                "{hold:?} must not claim the PR is open:\n{body}"
            );
        }
        // …while a hold that genuinely leaves it open still says so.
        let body = render_hold_comment(
            &request(false),
            &MergeHold::PrIsDraft,
            HoldDisposition::Blocked,
        );
        assert!(body.contains("stays open"), "{body}");
    }

    #[test]
    fn a_merge_command_failure_on_a_concurrently_closed_pr_reports_it_closed() {
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(unprotected()),
            Ok(no_rules()),
            Ok(GhOutput::failed("", "Pull request is not mergeable")),
            // a human closed it while the merge was being attempted
            Ok(pr_view_ok("CLOSED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::PrNotOpen {
                state: "CLOSED".into()
            }),
            "a re-read that says CLOSED is not 'the merge simply failed'"
        );
    }

    #[test]
    fn the_hold_comment_names_the_reason_and_the_way_back() {
        let body = render_hold_comment(
            &request(false),
            &MergeHold::HumanApprovalRequired {
                base: "main".into(),
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: true,
                review_decision: "REVIEW_REQUIRED".into(),
            },
            HoldDisposition::AwaitsApproval {
                resume: ApprovalResume::Advance,
            },
        );
        assert!(body.contains("was not merged"));
        assert!(body.contains("main requires 1 approving review"));
        assert!(
            !render_hold_comment(
                &request(false),
                &MergeHold::HumanApprovalRequired {
                    base: "main".into(),
                    required_approving_review_count: 0,
                    require_code_owner_reviews: true,
                    enforce_admins: true,
                    review_decision: "REVIEW_REQUIRED".into(),
                },
                HoldDisposition::AwaitsApproval {
                    resume: ApprovalResume::Advance,
                },
            )
            .contains("0 approving review"),
            "a code-owner requirement must not read to a human as \"requires 0\""
        );
        assert!(body.contains("administrators"));
        // #346: the way back from a missing approval is the approval.
        assert!(
            body.contains("Approving the pull request is all it needs"),
            "{body}"
        );
        assert!(body.contains("keeps `agent:ready`"), "{body}");
        assert!(body.contains("advance --merge"), "{body}");
        assert!(
            !body.contains("labeled `agent:blocked`"),
            "an approval hold does not block the issue: {body}"
        );
    }

    fn assert_merge_recovery(body: &str) {
        for option in [
            "--db",
            "--path",
            "--repo",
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
            assert!(body.contains(option), "{option} absent: {body}");
        }
        assert!(!body.contains("--pr 7 --gate-green`"), "{body}");
    }

    #[test]
    fn an_approval_hold_on_an_unqueued_issue_does_not_promise_advance_will_merge_it() {
        // No label is touched on an approval hold, so an issue `advance`
        // does not list — never opted in, or blocked by hand — is not picked
        // up by the approval alone, and the comment must not say it is.
        let body = render_hold_comment(
            &request(false),
            &MergeHold::HumanApprovalRequired {
                base: "main".into(),
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: false,
                review_decision: "REVIEW_REQUIRED".into(),
            },
            HoldDisposition::AwaitsApproval {
                resume: ApprovalResume::Relabel,
            },
        );
        assert_merge_recovery(&body);
        assert!(!body.contains("all it needs"), "{body}");
        assert!(body.contains("ironmem autopilot merge"), "{body}");
        assert!(body.contains("agent:ready"), "{body}");
    }

    #[test]
    fn an_approval_hold_advance_does_not_track_offers_only_the_merge_command() {
        // A PR taken through `autopilot review` and `autopilot merge` by
        // hand has no recorded success, so `advance` skips it as
        // `NoSuccessYet` whatever its labels: neither "approving is all it
        // needs" nor "re-label it `agent:ready`" is true of it.
        let body = render_hold_comment(
            &request(false),
            &MergeHold::HumanApprovalRequired {
                base: "main".into(),
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: false,
                review_decision: "REVIEW_REQUIRED".into(),
            },
            HoldDisposition::AwaitsApproval {
                resume: ApprovalResume::MergeCommand,
            },
        );
        assert_merge_recovery(&body);
        assert!(!body.contains("all it needs"), "{body}");
        assert!(
            body.contains("ironmem autopilot merge owner/repo 42 --pr 7"),
            "{body}"
        );
        assert!(body.contains("no successful attempt"), "{body}");
        assert!(
            !body.contains("agent:ready"),
            "a label edit would not help, so none is offered: {body}"
        );
    }

    #[test]
    fn an_approval_hold_without_a_recorded_success_does_not_promise_a_resume() {
        // End to end: `agent:ready` on the issue, but no lineage success, so
        // the comment actually posted must not tell the human that
        // approving is all it takes.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        assert!(exec.commented);
        let body = gh_runner
            .seen
            .iter()
            .find(|a| a.contains(&"comment".to_string()))
            .expect("the issue must be commented on")
            .join(" ");
        assert!(!body.contains("all it needs"), "{body}");
        assert!(body.contains("ironmem autopilot merge"), "{body}");
    }

    #[test]
    fn an_approval_hold_advance_tracks_promises_the_resume() {
        // The other half: with an approved gate and a recorded success,
        // `advance` lists an `agent:ready` issue, so approving is all it
        // takes.
        let database = db();
        crate::autopilot::gate_config::propose_gate_config(
            &database,
            "owner/repo",
            vec!["cargo test --workspace".to_string()],
            Vec::new(),
        )
        .unwrap();
        crate::autopilot::gate_config::approve_gate_config(&database, "owner/repo").unwrap();
        crate::autopilot::lineage::upsert_issue_status(
            &database,
            &crate::autopilot::lineage::IssueStatus {
                issue: issue(),
                best_verdict: Some(crate::autopilot::lineage::AttemptOutcome::Success),
                best_commit_sha: Some(HEAD.into()),
                cumulative_attempt_n: 1,
            },
        )
        .unwrap();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_reviewed("OPEN", HEAD, "REVIEW_REQUIRED")),
            Ok(protected_requiring_one_approval()),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        execute_merge(&database, &mut gh_runner, &request(false)).unwrap();

        let body = gh_runner
            .seen
            .iter()
            .find(|a| a.contains(&"comment".to_string()))
            .expect("the issue must be commented on")
            .join(" ");
        assert!(body.contains("all it needs"), "{body}");
    }

    #[test]
    fn a_missing_approval_is_the_one_hold_that_leaves_the_labels_alone() {
        let approval = MergeHold::HumanApprovalRequired {
            base: "main".into(),
            required_approving_review_count: 1,
            require_code_owner_reviews: false,
            enforce_admins: true,
            review_decision: "REVIEW_REQUIRED".into(),
        };
        let ready = vec!["agent:ready".to_string()];
        let awaits = |resume| HoldDisposition::AwaitsApproval { resume };
        assert_eq!(
            hold_disposition(&ready, &approval, true),
            awaits(ApprovalResume::Advance)
        );
        assert_eq!(
            hold_disposition(&[], &approval, true),
            awaits(ApprovalResume::Relabel),
            "a hold must not opt an issue in"
        );
        assert_eq!(
            hold_disposition(
                &["agent:ready".to_string(), "agent:blocked".to_string()],
                &approval,
                true
            ),
            awaits(ApprovalResume::Relabel),
            "a human's `agent:blocked` stays up and is not read as queued"
        );
        assert_eq!(
            hold_disposition(&ready, &approval, false),
            awaits(ApprovalResume::MergeCommand),
            "`agent:ready` is not enough when `advance` would skip the issue"
        );
        assert_eq!(
            hold_disposition(&[], &approval, false),
            awaits(ApprovalResume::MergeCommand)
        );
        assert_eq!(
            hold_disposition(&["Agent:Exhausted".to_string()], &approval, true),
            HoldDisposition::StaysExhausted
        );
        assert_eq!(
            hold_disposition(&ready, &MergeHold::PrIsDraft, true),
            HoldDisposition::Blocked,
            "every other hold still goes to a human"
        );
        let objection = MergeHold::HumanApprovalRequired {
            base: "main".into(),
            required_approving_review_count: 1,
            require_code_owner_reviews: false,
            enforce_admins: true,
            review_decision: "CHANGES_REQUESTED".into(),
        };
        assert_eq!(
            hold_disposition(&ready, &objection, true),
            HoldDisposition::Blocked,
            "a human who requested changes is not waiting on an approval"
        );
    }

    #[test]
    fn every_hold_renders_a_nonempty_summary() {
        // A hold a human cannot read is a hold that gets ignored.
        let holds = vec![
            MergeHold::Review(HoldReason::NeedsChanges),
            // The payload-carrying `HoldReason`s specifically: these are what
            // rendered as Rust debug output before `HoldReason::summary`
            // existed, and the `{` assertion below only catches them if they
            // are actually exercised.
            MergeHold::Review(HoldReason::HighRiskClass {
                class: RiskClass::Logic,
            }),
            MergeHold::Review(HoldReason::ClassMismatch {
                dispatch_class: "documentation".into(),
                diff_class: RiskClass::Logic,
            }),
            MergeHold::Review(HoldReason::GateNotGreen),
            MergeHold::Review(HoldReason::ReviewerDidNotRun),
            MergeHold::Review(HoldReason::NoVerdict),
            MergeHold::Review(HoldReason::ReviewRoundsExhausted {
                rounds: 3,
                limit: 3,
            }),
            MergeHold::NotReviewed,
            MergeHold::ReviewHeadUnknown {
                reviewed_at: "2026-08-31T00:00:00Z".into(),
            },
            MergeHold::ReviewIsStale {
                reviewed_head: HEAD.into(),
                current_head: OTHER_HEAD.into(),
            },
            MergeHold::PrNotOpen {
                state: "CLOSED".into(),
            },
            MergeHold::PrIsDraft,
            MergeHold::PrNotMergeable {
                mergeable: "CONFLICTING".into(),
                merge_state_status: "DIRTY".into(),
            },
            MergeHold::BaseBranchMismatch {
                reviewed_base: "main".into(),
                current_base: "develop".into(),
            },
            MergeHold::HumanApprovalRequired {
                base: "main".into(),
                required_approving_review_count: 2,
                require_code_owner_reviews: false,
                enforce_admins: false,
                review_decision: "REVIEW_REQUIRED".into(),
            },
            MergeHold::HumanApprovalRequired {
                base: "main".into(),
                required_approving_review_count: 0,
                require_code_owner_reviews: true,
                enforce_admins: true,
                review_decision: "REVIEW_REQUIRED".into(),
            },
            MergeHold::ProtectionUnknown {
                detail: "403".into(),
            },
            MergeHold::MergeCommandFailed {
                detail: "boom".into(),
            },
        ];
        for hold in holds {
            let summary = hold.summary();
            assert!(!summary.trim().is_empty(), "{hold:?} rendered nothing");
            assert!(
                !summary.contains("{"),
                "{hold:?} left a format placeholder: {summary}"
            );
        }
    }

    #[test]
    fn a_stale_review_summary_shows_both_short_shas() {
        let summary = MergeHold::ReviewIsStale {
            reviewed_head: HEAD.into(),
            current_head: OTHER_HEAD.into(),
        }
        .summary();
        assert!(summary.contains("11111111"));
        assert!(summary.contains("22222222"));
    }

    #[test]
    fn a_round_limit_hold_has_a_pinned_stored_shape() {
        // #404. This is what a merge record stores, and what
        // `remediate::review_rounds` will look for to restart the count.
        let hold = MergeHold::Review(HoldReason::ReviewRoundsExhausted {
            rounds: 3,
            limit: 3,
        });
        let json = serde_json::to_string(&hold).unwrap();
        assert_eq!(
            json,
            r#"{"hold":"review","reason":"review_rounds_exhausted","rounds":3,"limit":3}"#
        );
        assert_eq!(serde_json::from_str::<MergeHold>(&json).unwrap(), hold);
    }

    // ── #404: the review-round limit ────────────────────────────────────

    #[test]
    fn a_round_limit_hold_comments_once_on_the_pr_and_blocks_the_issue() {
        let database = db();
        for (head, reason) in [
            (FIRST_HEAD, "first finding"),
            (OTHER_HEAD, "second finding"),
            (HEAD, "third finding"),
        ] {
            store_review(&database, 7, Some(head), needs_changes_outcome(reason));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        // The PR view, the label read, the PR comment, the label create
        // and the label edit.
        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::Review(HoldReason::ReviewRoundsExhausted {
                rounds: 3,
                limit: 3,
            }))
        );
        assert!(exec.commented && exec.record_appended);
        assert!(exec.label_plan.is_some());
        assert!(
            gh_runner
                .seen
                .iter()
                .any(|argv| argv.iter().any(|arg| arg == "agent:blocked")),
            "seen: {:?}",
            gh_runner.seen
        );

        let bodies = pr_comment_bodies(&gh_runner);
        assert_eq!(bodies.len(), 1, "seen: {:?}", gh_runner.seen);
        let body = bodies[0];
        assert!(body.contains("has not converged"), "{body}");
        let third = body.find("third finding").expect("round 3 is listed");
        let second = body.find("second finding").expect("round 2 is listed");
        let first = body.find("first finding").expect("round 1 is listed");
        assert!(third < second && second < first, "newest first: {body}");
        assert!(body.contains("with a fresh count"), "{body}");
        assert!(
            body.starts_with("**Autopilot: PR #7 is held for a human after 3 review rounds.**"),
            "{body}"
        );
        assert!(
            body.contains("Gate reported green when this hold was recorded."),
            "{body}"
        );
        assert!(
            body.contains("Autopilot will not merge the pull request on its own"),
            "{body}"
        );
        // Posted on the PR, so the sentence names what carries the label.
        assert!(
            body.contains("The issue is labeled `agent:blocked`"),
            "{body}"
        );
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|argv| argv[0] == "issue" && argv[1] == "comment"),
            "this hold comments on the PR, not the issue"
        );

        // A second pass over the same held PR says nothing new: the PR view
        // and the label read, and nothing written.
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:blocked"}]}"#)),
        ]);
        let again = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();
        assert_eq!(gh_runner.seen.len(), 2, "seen: {:?}", gh_runner.seen);
        assert!(!again.commented && !again.record_appended);
        assert!(pr_comment_bodies(&gh_runner).is_empty());
    }

    #[test]
    fn a_round_limit_request_never_reaches_the_merge_even_over_a_recorded_pass() {
        // The guard is unconditional: a caller that says the limit is
        // reached gets a hold whatever the stored review says.
        let database = db();
        store_review(&database, 7, Some(HEAD), pass_outcome());
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(matches!(
            exec.outcome.hold(),
            Some(MergeHold::Review(HoldReason::ReviewRoundsExhausted { .. }))
        ));
        assert!(
            !gh_runner
                .seen
                .iter()
                .any(|argv| argv[0] == "pr" && argv[1] == "merge"),
            "seen: {:?}",
            gh_runner.seen
        );
    }

    #[test]
    fn the_round_limit_comment_flattens_reviewer_text_and_stays_bounded() {
        let round = |reason: Option<&str>, head: &str| RecordedReviewSummary {
            issue: issue().canonical(),
            pr_number: 7,
            dispatch_class: "documentation".into(),
            head_sha: Some(head.into()),
            base_branch: Some("main".into()),
            verdict: Some(ReviewVerdict::NeedsChanges),
            risk_class: Some(RiskClass::Documentation),
            reason: reason.map(str::to_string),
            follow_up: None,
            round: None,
            timed_out: false,
            process_success: true,
            recorded_at: "2026-11-12T00:00:00+00:00".into(),
            write_seq: 0,
        };
        let rounds = vec![
            round(Some("line one\n# a heading\n- a bullet"), HEAD),
            round(None, OTHER_HEAD),
        ];
        let hold = MergeHold::Review(HoldReason::ReviewRoundsExhausted {
            rounds: 2,
            limit: 2,
        });

        let body = render_hold_comment_with_rounds(
            &request(false),
            &hold,
            HoldDisposition::Blocked,
            &rounds,
        );

        assert!(
            body.contains("**Round 2** at `11111111`: ` line one # a heading - a bullet `\n"),
            "{body}"
        );
        assert!(body.contains("the reviewer recorded no reason"), "{body}");
        assert!(body.contains("**Round 2** at `11111111`"), "{body}");
        assert!(
            body.contains("**Round 1** at `22222222`: the reviewer recorded no reason\n"),
            "{body}"
        );
        assert!(body.contains(super::super::blocked::AUTOPILOT_COMMENT_MARKER));
        assert!(body.chars().count() <= MAX_COMMENT_CHARS);

        // Every other hold renders exactly as before: the whole body, built
        // from the format strings at 59df9c3b, before #404 touched them.
        assert_eq!(
            render_hold_comment(
                &request(false),
                &MergeHold::NotReviewed,
                HoldDisposition::Blocked
            ),
            "**Autopilot: PR #7 was not merged.**\n\n\
no review has been recorded for this PR, and gates alone never authorize a merge.\n\n\
The pull request stays open. It is labeled `agent:blocked` for a human. Autopilot will not \
merge it on its own; re-labeling the issue `agent:ready` after resolving the above puts it \
back in the queue.\n\n\
<sub>Gate reported green at merge time. Autopilot rung 6.</sub><!-- autopilot -->"
        );
        // Posted on the issue, so every other hold keeps "It is labeled".
        let other = render_hold_comment(
            &request(false),
            &MergeHold::NotReviewed,
            HoldDisposition::Blocked,
        );
        assert!(other.contains("It is labeled `agent:blocked`"), "{other}");
        assert!(!other.contains("The issue is labeled"), "{other}");
        assert!(
            other.starts_with("**Autopilot: PR #7 was not merged.**"),
            "{other}"
        );
        assert!(
            other.contains("Autopilot will not merge it on its own"),
            "{other}"
        );
        assert!(other.contains("puts it back in the queue.\n"), "{other}");
        assert!(!other.contains("fresh count"), "{other}");
        assert!(other.contains("at merge time."), "{other}");
    }

    #[test]
    fn a_rehearsed_round_limit_hold_writes_nothing_to_github() {
        let database = db();
        for (head, reason) in [
            (FIRST_HEAD, "first finding"),
            (OTHER_HEAD, "second finding"),
            (HEAD, "third finding"),
        ] {
            store_review(&database, 7, Some(head), needs_changes_outcome(reason));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut gh_runner = ScriptedGh::new(vec![Ok(pr_view_ok("OPEN", HEAD))]);

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(true)).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::Review(HoldReason::ReviewRoundsExhausted {
                rounds: 3,
                limit: 3,
            }))
        );
        assert!(!exec.commented);
        assert!(exec.label_plan.is_none());
        assert!(
            !gh_runner.seen.iter().any(|argv| matches!(
                (argv[0].as_str(), argv[1].as_str()),
                ("pr", "comment") | ("issue", "comment") | ("issue", "edit")
            )),
            "seen: {:?}",
            gh_runner.seen
        );
        // Only the PR view.
        assert_eq!(gh_runner.seen.len(), 1, "seen: {:?}", gh_runner.seen);
        // A rehearsed hold does not reset the count.
        assert_eq!(
            crate::autopilot::remediate::review_rounds(&database, &issue(), 7)
                .unwrap()
                .len(),
            3
        );
    }

    fn store_three_rounds(database: &Database) {
        for (head, reason) in [
            (FIRST_HEAD, "first finding"),
            (OTHER_HEAD, "second finding"),
            (HEAD, "third finding"),
        ] {
            store_review(database, 7, Some(head), needs_changes_outcome(reason));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn real_merge_records(database: &Database) -> usize {
        merges_for_issue(database, &issue())
            .unwrap()
            .iter()
            .filter(|m| m.pr_number == 7 && !m.dry_run)
            .count()
    }

    fn rendered_round(reason: Option<&str>, head: Option<&str>) -> RecordedReviewSummary {
        RecordedReviewSummary {
            issue: issue().canonical(),
            pr_number: 7,
            dispatch_class: "documentation".into(),
            head_sha: head.map(str::to_string),
            base_branch: Some("main".into()),
            verdict: Some(ReviewVerdict::NeedsChanges),
            risk_class: Some(RiskClass::Documentation),
            reason: reason.map(str::to_string),
            follow_up: None,
            round: None,
            timed_out: false,
            process_success: true,
            recorded_at: "2026-11-12T00:00:00+00:00".into(),
            write_seq: 0,
        }
    }

    fn round_limit_hold(rounds: u32) -> MergeHold {
        MergeHold::Review(HoldReason::ReviewRoundsExhausted {
            rounds,
            limit: rounds,
        })
    }

    #[test]
    fn a_failed_label_write_on_a_round_limit_hold_records_nothing_and_a_retry_completes_it() {
        // The record is what resets the round count, so it is written only
        // once `agent:blocked` is on the issue.
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::failed(
                "",
                "gh: Resource not accessible (HTTP 403)",
            )),
        ]);

        let result = execute_merge(&database, &mut gh_runner, &round_limited(false));

        assert!(result.is_err(), "{result:?}");
        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert_eq!(real_merge_records(&database), 0);
        assert_eq!(
            crate::autopilot::remediate::review_rounds(&database, &issue(), 7)
                .unwrap()
                .len(),
            3
        );

        assert_eq!(pr_comment_bodies(&gh_runner).len(), 1);

        // The next pass retries the half that failed: the comment for these
        // rounds is already on the PR, so it labels and records only.
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ]);
        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();
        assert_eq!(gh_runner.seen.len(), 4, "seen: {:?}", gh_runner.seen);
        assert!(!exec.commented && exec.record_appended);
        assert!(exec.label_plan.is_some());
        assert!(pr_comment_bodies(&gh_runner).is_empty());
        assert!(gh_runner
            .seen
            .iter()
            .any(|argv| argv[0] == "issue" && argv[1] == "edit"));
        assert_eq!(real_merge_records(&database), 1);
    }

    #[test]
    fn a_failed_pr_comment_on_a_round_limit_hold_records_nothing_and_writes_no_label() {
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::failed(
                "",
                "gh: Resource not accessible (HTTP 403)",
            )),
        ]);

        let result = execute_merge(&database, &mut gh_runner, &round_limited(false));

        assert!(result.is_err(), "{result:?}");
        assert_eq!(gh_runner.seen.len(), 3, "seen: {:?}", gh_runner.seen);
        assert!(
            !gh_runner.seen.iter().any(|argv| matches!(
                (argv[0].as_str(), argv[1].as_str()),
                ("issue", "edit") | ("label", "create")
            )),
            "seen: {:?}",
            gh_runner.seen
        );
        assert_eq!(real_merge_records(&database), 0);
        assert_eq!(
            crate::autopilot::remediate::review_rounds(&database, &issue(), 7)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn an_exhausted_issue_at_the_round_limit_keeps_its_label_and_its_comment_promises_no_fresh_count(
    ) {
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:exhausted"}]}"#)),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 3, "seen: {:?}", gh_runner.seen);
        assert!(exec.commented && exec.record_appended);
        assert!(exec.label_plan.is_none());
        assert!(
            !gh_runner.seen.iter().any(|argv| matches!(
                (argv[0].as_str(), argv[1].as_str()),
                ("issue", "edit") | ("label", "create")
            )),
            "seen: {:?}",
            gh_runner.seen
        );
        let bodies = pr_comment_bodies(&gh_runner);
        assert_eq!(bodies.len(), 1);
        let body = bodies[0];
        assert!(body.contains("The issue keeps `agent:exhausted`"), "{body}");
        assert!(!body.contains("fresh count"), "{body}");
        assert!(!body.contains("agent:blocked"), "{body}");
    }

    #[test]
    fn the_round_limit_comment_fences_reviewer_text_so_it_cannot_hide_or_ping() {
        let rounds = vec![
            rendered_round(Some("see <!-- unclosed and <details>"), Some(HEAD)),
            rendered_round(Some("ask @someone and @org/team"), Some(OTHER_HEAD)),
            rendered_round(Some("a ``` fence"), Some(FIRST_HEAD)),
        ];

        let body = render_hold_comment_with_rounds(
            &request(false),
            &round_limit_hold(3),
            HoldDisposition::Blocked,
            &rounds,
        );

        assert!(
            body.contains("- **Round 3** at `11111111`: ` see <!-- unclosed and <details> `\n"),
            "{body}"
        );
        assert!(
            body.contains("- **Round 2** at `22222222`: ` ask @someone and @org/team `\n"),
            "{body}"
        );
        assert!(
            body.contains("- **Round 1** at `33333333`: ```` a ``` fence ````\n"),
            "{body}"
        );
        // Every bullet closes its own span, so what follows is outside it.
        let bullets: Vec<&str> = body
            .lines()
            .filter(|line| line.starts_with("- **Round"))
            .collect();
        assert_eq!(bullets.len(), 3, "{body}");
        let last_bullet = body.rfind("- **Round").unwrap();
        let after = &body[last_bullet..];
        let after = &after[after.find('\n').unwrap()..];
        assert!(
            after.contains("The issue is labeled `agent:blocked` for a human."),
            "{after}"
        );
        assert!(after.contains("with a fresh count"), "{after}");
        assert!(
            after.ends_with(super::super::blocked::AUTOPILOT_COMMENT_MARKER),
            "{after}"
        );
    }

    #[test]
    fn the_round_limit_comment_lists_at_most_ten_rounds() {
        assert_eq!(super::super::stagnation::MAX_ATTEMPTS_IN_COMMENT, 10);
        let rounds: Vec<RecordedReviewSummary> = (0..12)
            .map(|i| rendered_round(Some(&format!("finding {i}")), Some(HEAD)))
            .collect();

        let body = render_hold_comment_with_rounds(
            &request(false),
            &round_limit_hold(12),
            HoldDisposition::Blocked,
            &rounds,
        );

        assert!(
            body.contains("### What the reviewer said (12 rounds, most recent first)"),
            "{body}"
        );
        let numbers: Vec<String> = body
            .lines()
            .filter(|line| line.starts_with("- **Round "))
            .map(|line| {
                line["- **Round ".len()..]
                    .split("**")
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect();
        let expected: Vec<String> = (3..=12).rev().map(|n| n.to_string()).collect();
        assert_eq!(numbers, expected, "{body}");
        assert!(body.contains("2 older round(s) omitted"), "{body}");
    }

    #[test]
    fn a_round_with_no_head_renders_without_an_at_clause() {
        let rounds = vec![rendered_round(Some("no head"), None)];

        let body = render_hold_comment_with_rounds(
            &request(false),
            &round_limit_hold(1),
            HoldDisposition::Blocked,
            &rounds,
        );

        assert!(body.contains("- **Round 1**: ` no head `\n"), "{body}");
        assert!(
            body.starts_with("**Autopilot: PR #7 is held for a human after 1 review round.**"),
            "{body}"
        );
    }

    #[test]
    fn a_label_write_that_keeps_failing_posts_the_round_limit_comment_once() {
        let database = db();
        store_three_rounds(&database);
        let failing_label_write = || {
            Ok(GhOutput::failed(
                "",
                "gh: Resource not accessible (HTTP 403)",
            ))
        };
        let mut comments = 0;
        for pass in 0..3 {
            let mut script = vec![
                Ok(pr_view_ok("OPEN", HEAD)),
                Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            ];
            if pass == 0 {
                script.push(Ok(GhOutput::ok("")));
            }
            script.push(Ok(label_created()));
            script.push(failing_label_write());
            let mut gh_runner = ScriptedGh::new(script);

            let result = execute_merge(&database, &mut gh_runner, &round_limited(false));

            assert!(result.is_err(), "pass {pass}: {result:?}");
            let expected = if pass == 0 { 5 } else { 4 };
            assert_eq!(
                gh_runner.seen.len(),
                expected,
                "pass {pass}, seen: {:?}",
                gh_runner.seen
            );
            comments += pr_comment_bodies(&gh_runner).len();
        }
        assert_eq!(comments, 1);
        assert_eq!(real_merge_records(&database), 0);
        assert_eq!(
            crate::autopilot::remediate::review_rounds(&database, &issue(), 7)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn a_later_round_limit_hold_with_newer_rounds_is_commented_again() {
        let database = db();
        store_three_rounds(&database);
        let script = || {
            ScriptedGh::new(vec![
                Ok(pr_view_ok("OPEN", HEAD)),
                Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
                Ok(GhOutput::ok("")),
                Ok(label_created()),
                Ok(GhOutput::ok("")),
            ])
        };
        let mut gh_runner = script();
        let first = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();
        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(first.commented && first.record_appended);
        std::thread::sleep(std::time::Duration::from_millis(5));

        // A human re-labels the issue, and three more rounds go the same way.
        for reason in ["fourth finding", "fifth finding", "sixth finding"] {
            store_review(&database, 7, Some(HEAD), needs_changes_outcome(reason));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut gh_runner = script();
        let second = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(second.commented && second.record_appended);
        let bodies = pr_comment_bodies(&gh_runner);
        assert_eq!(bodies.len(), 1, "seen: {:?}", gh_runner.seen);
        let body = bodies[0];
        assert!(body.contains("sixth finding"), "{body}");
        assert!(body.contains("fourth finding"), "{body}");
        assert!(!body.contains("third finding"), "{body}");
        assert_eq!(real_merge_records(&database), 2);
    }

    #[test]
    fn the_round_limit_fence_survives_backticks_at_either_end() {
        let rounds = vec![
            rendered_round(Some("`starts with a backtick"), Some(HEAD)),
            rendered_round(Some("ends with a backtick`"), Some(HEAD)),
            rendered_round(Some("```"), Some(HEAD)),
        ];

        let body = render_hold_comment_with_rounds(
            &request(false),
            &round_limit_hold(3),
            HoldDisposition::Blocked,
            &rounds,
        );

        assert!(
            body.contains("- **Round 3** at `11111111`: `` `starts with a backtick ``\n"),
            "{body}"
        );
        assert!(
            body.contains("- **Round 2** at `11111111`: `` ends with a backtick` ``\n"),
            "{body}"
        );
        assert!(
            body.contains("- **Round 1** at `11111111`: ```` ``` ````\n"),
            "{body}"
        );
    }

    /// The newest counted round for PR 7, the timestamp a notice keys on.
    fn newest_round_at(database: &Database) -> String {
        crate::autopilot::remediate::review_rounds(database, &issue(), 7)
            .unwrap()
            .first()
            .expect("rounds are recorded")
            .recorded_at
            .clone()
    }

    fn a_full_round_limit_script() -> ScriptedGh {
        ScriptedGh::new(vec![
            Ok(pr_view_ok("OPEN", HEAD)),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(label_created()),
            Ok(GhOutput::ok("")),
        ])
    }

    #[test]
    fn a_requeue_after_the_label_landed_but_the_record_did_not_is_commented_again() {
        // The state a failed record write leaves: the comment posted, the
        // label landed, no record. `record_merge` has no practical failure
        // to script here, so the state is built through the module's own
        // helper. A human has since re-labeled the issue `agent:ready`.
        let database = db();
        store_three_rounds(&database);
        let newest = newest_round_at(&database);
        record_round_limit_notice(&database, &issue(), 7, &newest, true).unwrap();
        let mut gh_runner = a_full_round_limit_script();

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(exec.commented && exec.record_appended);
        assert!(exec.label_plan.is_some());
        assert_eq!(pr_comment_bodies(&gh_runner).len(), 1);
        assert_eq!(real_merge_records(&database), 1);
    }

    #[test]
    fn a_recorded_round_limit_hold_leaves_no_notice_behind() {
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = a_full_round_limit_script();

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(exec.commented && exec.record_appended);
        assert!(
            super::super::read_current(&database, &round_limit_notice_key(&issue()))
                .unwrap()
                .is_none(),
            "a notice that survives means the hold did not finish"
        );
    }

    #[test]
    fn a_failed_notice_mark_still_records_the_round_limit_hold() {
        // The mark is the notice rewritten with `label_applied: true`. A
        // trigger refuses exactly that write, so the first notice write (with
        // `label_applied: false`) and the clear still go through.
        let database = db();
        store_three_rounds(&database);
        database
            .exec_raw(
                r#"CREATE TRIGGER refuse_notice_mark_insert
                 BEFORE INSERT ON drawers
                 WHEN NEW.content LIKE '%"label_applied":true%'
                 BEGIN
                     SELECT RAISE(ABORT, 'forced notice mark failure');
                 END;
                 CREATE TRIGGER refuse_notice_mark_update
                 BEFORE UPDATE ON drawers
                 WHEN NEW.content LIKE '%"label_applied":true%'
                 BEGIN
                     SELECT RAISE(ABORT, 'forced notice mark failure');
                 END;"#,
            )
            .unwrap();
        let mut gh_runner = a_full_round_limit_script();

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(exec.commented && exec.record_appended);
        assert!(exec.label_plan.is_some());
        assert_eq!(pr_comment_bodies(&gh_runner).len(), 1);
        assert_eq!(real_merge_records(&database), 1);
        assert_eq!(
            crate::autopilot::remediate::review_rounds(&database, &issue(), 7)
                .unwrap()
                .len(),
            0,
            "the record reset the count"
        );
        assert!(
            super::super::read_current(&database, &round_limit_notice_key(&issue()))
                .unwrap()
                .is_none(),
            "the unmarked notice is cleared once the hold is recorded"
        );
    }

    #[test]
    fn a_notice_for_another_pr_does_not_suppress_the_comment() {
        let database = db();
        store_three_rounds(&database);
        let newest = newest_round_at(&database);
        record_round_limit_notice(&database, &issue(), 8, &newest, false).unwrap();
        let mut gh_runner = a_full_round_limit_script();

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(exec.commented);
        assert_eq!(pr_comment_bodies(&gh_runner).len(), 1);
    }

    #[test]
    fn a_notice_from_a_slug_colliding_issue_does_not_suppress_the_comment() {
        let database = db();
        store_three_rounds(&database);
        let newest = newest_round_at(&database);
        let colliding = IssueRef::new("owner-repo", 42);
        assert_eq!(
            round_limit_notice_key(&colliding),
            round_limit_notice_key(&issue()),
            "the setup needs the two keys to collide"
        );
        record_round_limit_notice(&database, &colliding, 7, &newest, false).unwrap();
        let mut gh_runner = a_full_round_limit_script();

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(exec.commented);
        assert_eq!(pr_comment_bodies(&gh_runner).len(), 1);
    }

    // ── #404: without `--merge`, only the hold itself is real ───────────

    /// A round-limited request from a caller that did not ask for merges to
    /// be executed (`advance` without `--merge`).
    fn rehearsing_round_limited() -> MergeRequest<'static> {
        MergeRequest {
            round_limit: Some(RoundLimit {
                rounds: 3,
                limit: 3,
                rehearse_other_outcomes: true,
            }),
            ..request(false)
        }
    }

    /// Any argv that writes to GitHub.
    fn github_writes(gh: &ScriptedGh) -> Vec<&Vec<String>> {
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

    #[test]
    fn a_rehearsing_round_limit_request_on_a_merged_pr_rehearses_the_stand_down() {
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![Ok(pr_view_ok("MERGED", HEAD))]);

        let exec = execute_merge(&database, &mut gh_runner, &rehearsing_round_limited()).unwrap();

        assert_eq!(
            exec.outcome,
            MergeOutcome::AlreadyMerged {
                head_sha: HEAD.into()
            }
        );
        assert!(!exec.commented);
        assert!(exec.label_plan.is_none());
        assert!(
            github_writes(&gh_runner).is_empty(),
            "seen: {:?}",
            gh_runner.seen
        );
        // Only the PR view.
        assert_eq!(gh_runner.seen.len(), 1, "seen: {:?}", gh_runner.seen);
        let records = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].dry_run, "recorded on the dry-run footing");
        assert_eq!(real_merge_records(&database), 0);
    }

    #[test]
    fn a_rehearsing_round_limit_request_on_a_closed_pr_rehearses_the_closed_hold() {
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![Ok(pr_view_ok("CLOSED", HEAD))]);

        let exec = execute_merge(&database, &mut gh_runner, &rehearsing_round_limited()).unwrap();

        assert_eq!(
            exec.outcome.hold(),
            Some(&MergeHold::PrNotOpen {
                state: "CLOSED".into()
            })
        );
        assert!(!exec.commented);
        assert!(exec.label_plan.is_none());
        assert!(
            github_writes(&gh_runner).is_empty(),
            "seen: {:?}",
            gh_runner.seen
        );
        assert_eq!(gh_runner.seen.len(), 1, "seen: {:?}", gh_runner.seen);
        let records = merges_for_issue(&database, &issue()).unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].dry_run, "recorded on the dry-run footing");
        assert_eq!(real_merge_records(&database), 0);
    }

    #[test]
    fn a_rehearsing_round_limit_request_on_an_open_pr_still_holds_for_real() {
        // The one outcome `rehearse_other_outcomes` keeps real, and it must
        // be exactly the hold a `--merge` caller gets.
        let run = |request: &MergeRequest| {
            let database = db();
            store_three_rounds(&database);
            let mut gh_runner = a_full_round_limit_script();
            let exec = execute_merge(&database, &mut gh_runner, request).unwrap();
            (exec, gh_runner.seen, real_merge_records(&database))
        };

        let (held, held_seen, held_records) = run(&rehearsing_round_limited());
        let (merging, merging_seen, merging_records) = run(&round_limited(false));

        assert_eq!(held_seen.len(), 5, "seen: {held_seen:?}");
        assert_eq!(held_seen, merging_seen);
        assert_eq!(held.outcome, merging.outcome);
        assert_eq!(held.outcome.hold(), Some(&round_limit_hold(3)));
        assert!(held.commented && held.record_appended);
        assert_eq!(held.label_plan, merging.label_plan);
        assert!(held.label_plan.is_some());
        assert!(
            held_seen
                .iter()
                .any(|argv| argv.iter().any(|arg| arg == "agent:blocked")),
            "seen: {held_seen:?}"
        );
        assert_eq!(held_records, 1, "a real record, which resets the count");
        assert_eq!(merging_records, 1);
    }

    #[test]
    fn an_execution_says_whether_it_was_rehearsed() {
        // A real round-limit hold made by a caller that did not ask for
        // merges is not a rehearsal, and the report must be able to say so.
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = a_full_round_limit_script();
        let real = execute_merge(&database, &mut gh_runner, &rehearsing_round_limited()).unwrap();
        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert!(real.commented);
        assert!(!real.rehearsed, "the hold was written to GitHub");

        // A dry run is a rehearsal.
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![Ok(pr_view_ok("OPEN", HEAD))]);
        let dry = execute_merge(&database, &mut gh_runner, &round_limited(true)).unwrap();
        assert_eq!(gh_runner.seen.len(), 1, "seen: {:?}", gh_runner.seen);
        assert!(dry.rehearsed);

        // So is the outcome a rehearsing request downgrades: the PR merged.
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![Ok(pr_view_ok("MERGED", HEAD))]);
        let downgraded =
            execute_merge(&database, &mut gh_runner, &rehearsing_round_limited()).unwrap();
        assert_eq!(gh_runner.seen.len(), 1, "seen: {:?}", gh_runner.seen);
        assert!(matches!(
            downgraded.outcome,
            MergeOutcome::AlreadyMerged { .. }
        ));
        assert!(downgraded.rehearsed, "reported on the footing it ran on");
    }

    #[test]
    fn a_round_limit_request_from_a_merging_caller_still_stands_down_for_real() {
        // `--merge` behaviour, unchanged: a merged PR is stood down from on
        // GitHub, labels cleared and the issue told.
        let database = db();
        store_three_rounds(&database);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(pr_view_ok("MERGED", HEAD)),
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:ready"}]}"#)),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("")),
        ]);

        let exec = execute_merge(&database, &mut gh_runner, &round_limited(false)).unwrap();

        assert_eq!(
            exec.outcome,
            MergeOutcome::AlreadyMerged {
                head_sha: HEAD.into()
            }
        );
        assert!(exec.commented);
        let plan = exec.label_plan.expect("a landed PR clears the labels");
        assert_eq!(plan.remove, vec!["agent:ready".to_string()]);
        // The PR view, the label read, the label edit, the issue comment.
        assert_eq!(gh_runner.seen.len(), 5, "seen: {:?}", gh_runner.seen);
        assert_eq!(real_merge_records(&database), 1);
    }
}
