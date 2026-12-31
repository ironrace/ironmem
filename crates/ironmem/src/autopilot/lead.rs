//! The Lead — build-ladder rung 8, and the ladder's last rung.
//!
//! Every rung before this one built a capability the Lead uses and left the
//! *deciding* to a human at a command line: which issue, which class, when.
//! [`lead_tick`] is that human. One tick is one full pass over the world:
//!
//! 1. Read both harness sources **once** ([`super::registry::HarnessMonitor`]) and
//!    reconcile it against the dispatch-state drawers (rung 7).
//! 2. Poll every `agent:blocked` issue for a human answer (rung 8's
//!    [`super::blocked`]), un-blocking the ones that have been answered
//!    *before* the backlog is read, so an answered issue is workable on the
//!    same tick rather than the next one.
//! 3. Run both supervision checks over every in-flight issue (rung 7), so a
//!    redirect issued this tick reaches this tick's dispatch and an
//!    escalation stops one.
//! 4. Fetch each repo's `agent:ready` backlog and choose
//!    ([`super::queue::plan_queue`]).
//! 5. Dispatch the top of the queue (rung 4's `run_issue`), up to
//!    [`LeadConfig::max_dispatches_per_tick`].
//! 6. Close out every issue found at its attempt cap — one whose run ended
//!    there, or one the queue deferred for it — with rung 6's summary
//!    comment and `agent:exhausted` ([`close_out_exhausted`], #345).
//!
//! # OQ9: is the Lead a Claude session at all?
//!
//! The spec's open question 9 was narrowed by rung 0 and left open pending
//! "rung 4/8 implementation experience", with the explicit caveat that
//! **cross-repo prioritization and thrash detection** were the two
//! responsibilities that could still tip it back toward a persistent Claude
//! session. Rung 7 built thrash detection and found it to be two clocks, a
//! string comparison and a table lookup. This rung builds the other one.
//!
//! The answer, from having written it: **cross-repo prioritization is not
//! judgment-shaped either.** Every input the choice needs is an exact value —
//! a label string, an approval flag, an integer attempt count, a float
//! against a float, a set membership test — and the ordering is a four-key
//! sort over immutable data. There is no step in [`super::queue::plan_queue`]
//! where a language model would be reading anything but its own guess. It is
//! ~40 lines of guards and a `sort_by`.
//!
//! So the recommendation stands and this rung is the evidence for it: a
//! Rust-native mechanical supervisor, unwedgeable by construction, with the
//! genuinely judgment-shaped steps isolated as short one-shot calls. There
//! are exactly three of them, and after rungs 7 and 8 they are smaller and
//! better-bounded than rev 6 assumed:
//!
//! | Judgment-shaped step | Where it is today | Why it is not mechanical |
//! |---|---|---|
//! | Dispatch-time risk classification | [`class_for`] reads a `risk:*` label; [`resolve_class`] asks rung 9's advisor when there is none, and falls back **closed** when it has no answer | Reading an issue's prose to route it |
//! | Composing a strategy redirect | Rung 7 generates the binding text; rung 9 may append a proposed alternative | It can forbid repeating a failure; it cannot propose a better approach |
//! | Drafting a human escalation question | [`notify_escalation`] posts the mechanical notice, with rung 9's drafted question added when there is one | Same: naming *what* is unclear is the judgment |
//!
//! ⟨rung 9⟩ All three are now **built**, in [`super::advise`], and all three
//! are **off unless an operator turns them on**. Nothing above changes when
//! they are off, and — the property the close-out actually rests on —
//! nothing above changes when they are on and *fail*. See
//! `a_failing_advisor_changes_nothing_about_the_tick`.
//!
//! None of the three is on the tick's critical path. A Lead that never makes
//! any of these calls still runs: it dispatches every issue as
//! `unclassified`, which cannot auto-merge (rung 5's `ClassMismatch` holds
//! it for a human), redirects in the mechanical form rung 7 ships, and asks
//! no questions. That is the real close-out — not "the LLM calls turned out
//! to be unnecessary", but **"the loop does not depend on them being
//! available"**, which is the property a cron-restarted supervisor needed.
//!
//! # What one tick will and will not do
//!
//! It will read GitHub, write labels and comments on blocked and exhausted
//! issues, comment on escalated ones, and spend money on dispatches. It will **not** review or merge: rungs 5 and 6
//! stay behind their own commands this rung. A tick that dispatched, then
//! reviewed, then merged would make the smallest unit of Lead activity the
//! largest possible blast radius, and merge is the one irreversible action
//! in the subsystem. Chaining them is an operator's decision, made per tick,
//! and `--dry-run` exists so the decision can be rehearsed first.

use std::path::PathBuf;

use serde::Serialize;

use super::advise::{self, Advice, AdviceConfig, Advisor};
use super::blocked::{self, BlockedPoll};
use super::gh::{self, GhRunner};
use super::labels::{self, AgentLabel, DispatchEligibility};
use super::lineage::{self, AttemptOutcome};
use super::merge::serialize_issue;
use super::queue::{self, QueueConfig, QueuePlan, RepoBacklog, IN_FLIGHT_SCAN_LIMIT};
#[cfg(test)]
use super::registry::AgentRegistry;
use super::registry::{HarnessMonitor, LivenessSnapshot};
use super::retry;
use super::run::{self, Dispatcher, IssueBrief, IssueRun, RunConfig};
use super::scrub::scrub_and_bound;
use super::stagnation::{self, ExhaustExecution};
use super::supervise::{self, SupervisionAction, SupervisionConfig, SupervisionReport};
use super::worktree;
use super::{validate_repo, IssueRef};
use crate::db::schema::Database;
use crate::error::MemoryError;

/// How many issues one tick will dispatch.
///
/// One, by default, and the default matters: a tick that dispatches its whole
/// queue turns a cron entry into an unbounded fan-out, and the concurrency
/// cap would be the only thing between a misconfigured schedule and every
/// slot filled at once. One per tick makes the *schedule* the rate limit,
/// which is the thing an operator can see and change without redeploying.
pub const DEFAULT_MAX_DISPATCHES_PER_TICK: usize = 1;

/// The label prefix [`class_for`] reads a dispatch-time risk class from.
///
/// No such label exists on this repo today (measured 2026-09-02, same read
/// that established the `priority:*` vocabulary). It is defined here rather
/// than inferred from an issue's text because inferring is the judgment-shaped
/// step OQ9 names, and a keyword heuristic pretending to be that inference
/// would be the worst of both: it would look like classification and route on
/// nothing.
pub const RISK_LABEL_PREFIX: &str = "risk:";

/// Bound on the whole escalation notice.
pub const MAX_NOTICE_CHARS: usize = 20_000;

/// Bound on any one quoted field inside it. Issue and lineage text is
/// scrubbed and bounded on the way to GitHub, like every other comment this
/// subsystem posts.
pub const MAX_NOTICE_FIELD_CHARS: usize = 1_000;

/// How many prior approaches the notice lists, newest first. Bounded to
/// whole approaches rather than truncated mid-sentence — rung 6's
/// exhaustion comment made the same choice for the same reason.
pub const MAX_NOTICE_APPROACHES: usize = 10;

/// One repo the Lead works, and the local checkout its worktrees come from.
///
/// The path is supplied per tick rather than stored on the repo's gate
/// config. Deliberate, and worth revisiting: a checkout location is
/// operator/machine state, not repo policy, and putting it on the approved
/// config would mean re-approving a repo because someone moved a directory.
/// The cost is that a cron entry carries knowledge the database does not.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoTarget {
    pub repo: String,
    /// Local checkout worktrees are cut from.
    pub path: PathBuf,
    /// Committish new issue branches are cut from.
    pub base: String,
}

/// Everything one tick needs.
#[derive(Debug, Clone, PartialEq)]
pub struct LeadConfig {
    pub targets: Vec<RepoTarget>,
    pub queue: QueueConfig,
    /// The `dispatch_class` on this is the **fallback** class, used for any
    /// issue carrying no `risk:*` label. See [`class_for`].
    pub run: RunConfig,
    pub supervision: SupervisionConfig,
    /// Rung 9's three one-shot judgment calls. Disabled by default; a tick
    /// with them disabled is byte-for-byte rung 8's tick.
    pub advice: AdviceConfig,
    pub max_dispatches_per_tick: usize,
    pub worktree_root: PathBuf,
    /// Read everything, decide everything, write nothing and spend
    /// nothing — with one exception: a dry run may finalise the exit
    /// record of an invocation that was awaiting a quiet worktree.
    pub dry_run: bool,
}

impl LeadConfig {
    pub fn validate(&self) -> Result<(), MemoryError> {
        if self.targets.is_empty() {
            return Err(MemoryError::Validation(
                "at least one repo target is required — a Lead with no repos has no \
                 backlog to work"
                    .into(),
            ));
        }
        let mut seen: Vec<&str> = Vec::new();
        for target in &self.targets {
            validate_repo(&target.repo)?;
            if target.base.trim().is_empty() {
                return Err(MemoryError::Validation(format!(
                    "repo target {} has an empty base committish",
                    target.repo
                )));
            }
            // A repo named twice would be listed twice, planned twice, and
            // could be dispatched twice in one tick against two different
            // checkouts of the same issue.
            if seen.contains(&target.repo.as_str()) {
                return Err(MemoryError::Validation(format!(
                    "repo {} is named more than once",
                    target.repo
                )));
            }
            seen.push(&target.repo);
        }
        if self.max_dispatches_per_tick == 0 {
            return Err(MemoryError::Validation(
                "max_dispatches_per_tick must be at least 1".into(),
            ));
        }
        // The run's budget message knows the implementer; the queue's, which
        // checks the same numbers, does not.
        self.run.validate()?;
        super::run::validate_worktree_root(self.run.implementer, &self.worktree_root)?;
        self.queue.validate()?;
        self.supervision.validate()?;
        self.advice.validate()?;
        Ok(())
    }
}

/// The dispatch class an issue has when nothing has classified it.
///
/// **Fails closed by construction:** it is not a
/// [`super::review::RiskClass`], so `decide_merge` holds at `ClassMismatch`
/// and the PR waits for a human rather than auto-merging.
///
/// One constant because four call sites spelled the literal — two CLI
/// defaults, the fallback rung 9 passes, and rung 10's advance class — and a
/// fifth spelling it differently would silently produce a class that merges
/// under nobody's rule.
pub const UNCLASSIFIED: &str = "unclassified";

/// The dispatch-time risk class for an issue.
///
/// Takes the `risk:<class>` label [`super::queue::QueuedIssue::risk_label`]
/// read, and otherwise returns `fallback` — normally `"unclassified"`, which
/// **fails closed**:
/// rung 5's `decide_merge` cannot parse it as a [`RiskClass`], so the PR
/// holds at `ClassMismatch` for a human rather than auto-merging. That is the
/// safe direction for a value nobody has actually judged.
///
/// The class is **not** validated against [`super::review::RiskClass`] here.
/// A `risk:banana` label is passed through verbatim and lands at the same
/// `ClassMismatch` hold — one place decides what a class means, and it is the
/// place that decides whether to merge.
pub fn class_for(risk_label: Option<&str>, fallback: &str) -> String {
    risk_label
        .map(str::to_string)
        .unwrap_or_else(|| fallback.to_string())
}

/// One blocked issue this tick looked at.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BlockedOutcome {
    #[serde(serialize_with = "serialize_issue")]
    pub issue: IssueRef,
    pub poll: BlockedPoll,
}

/// Something that went wrong for one repo or one issue without stopping the
/// tick.
///
/// A tick spans repos, and a repo whose `gh` call fails must not take the
/// others down with it — the whole point of a supervisor is that it keeps
/// running. Failures are collected and reported rather than propagated, with
/// one exception: a failure *inside* a dispatch is a real `Err` from
/// `run_issue`, which already banked whatever it spent.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TickProblem {
    pub what: String,
    pub detail: String,
}

fn serialize_issues<S: serde::Serializer>(issues: &[IssueRef], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(issues.iter().map(IssueRef::canonical))
}

/// One full pass of the Lead.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeadReport {
    pub dry_run: bool,
    /// Availability of the configured implementation harness source.
    /// Individual invocation identity uncertainty may still require a hold.
    pub registry_available: bool,
    pub reconciliation: Vec<supervise::Reconciliation>,
    /// Finished issues whose leftover dispatch state this tick removed, so
    /// they no longer hold a concurrency slot. Empty on a dry run.
    #[serde(serialize_with = "serialize_issues")]
    pub released: Vec<IssueRef>,
    pub blocked: Vec<BlockedOutcome>,
    pub supervision: Vec<SupervisionReport>,
    pub plan: QueuePlan,
    pub runs: Vec<IssueRun>,
    /// Every rung-9 advisor call this tick made, in the order it made them.
    /// Empty when the advisor is disabled, which is the default.
    pub advice: Vec<Advice>,
    /// Escalated issues a human was told about on the issue itself this
    /// tick. Independent of the advisor: the notice is mechanical, and the
    /// advisor only adds a drafted question to it when it has one.
    pub escalation_notices: Vec<EscalationNotice>,
    /// Every issue this tick found at its attempt cap and closed out (or, on
    /// a dry run, would have): rung 6's summary comment plus
    /// `agent:exhausted`. See [`close_out_exhausted`].
    pub exhausted: Vec<ExhaustExecution>,
    pub problems: Vec<TickProblem>,
}

/// One escalated issue a human was notified about.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EscalationNotice {
    #[serde(serialize_with = "serialize_issue")]
    pub issue: IssueRef,
    pub signature: String,
    /// Whether rung 9's advisor supplied a drafted question for the notice.
    pub drafted_question: bool,
}

/// Run one Lead tick.
///
/// See the module doc for the six steps and their order. Every step is
/// bounded and none of them can block: the registry read folds every failure
/// into [`RegistrySnapshot::Unavailable`], `gh` failures are collected into
/// [`LeadReport::problems`], and each dispatch is bounded by the repo's
/// wall-clock timeout (rung 7), its `--max-budget-usd` and its `--max-turns`.
pub fn lead_tick(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    agent_registry: &mut dyn HarnessMonitor,
    dispatcher: &mut dyn Dispatcher,
    advisor: &mut dyn Advisor,
    config: &LeadConfig,
) -> Result<LeadReport, MemoryError> {
    config.validate()?;
    // One host only: every target's repository on a local disk, or nothing
    // this tick proves about another controller holds.
    for target in &config.targets {
        super::issue_lock::git_common_dir(&target.path)?;
    }

    let mut problems: Vec<TickProblem> = Vec::new();
    let mut advice: Vec<Advice> = Vec::new();

    // ── 1. one registry read, shared by every step ──────────────────────
    //
    // Once, not per step: two reads inside one tick could disagree, and a
    // reconciliation that adopted a session the queue then treated as dead
    // would be a wrong answer rather than an error.
    let snapshot = agent_registry.snapshot();
    let reconciliation = supervise::reconcile(db, &snapshot)?;

    // ── 1b. give back the slots of issues that will never run again ──────
    //
    // Before the queue counts slots: it defers a finished issue before
    // `run_issue` could clear a state a crash left behind.
    let released = if config.dry_run {
        Vec::new()
    } else {
        match super::clear::release_settled_dispatches(db, &snapshot, config.queue.attempt_cap) {
            Ok(released) => released,
            Err(e) => {
                problems.push(TickProblem {
                    what: "release settled dispatch states".into(),
                    detail: super::coordinator::without_record_contents(e).to_string(),
                });
                Vec::new()
            }
        }
    };

    // ── 2. answered questions, before the backlog is read ───────────────
    let blocked = poll_blocked_issues(db, gh_runner, config, &mut problems);

    // ── 3. supervise what is already in flight ──────────────────────────
    let supervision = supervise_in_flight(db, &snapshot, config, &mut problems)?;

    // ── 3b. act on what supervision decided ⟨rung 9⟩ ────────────────────
    //
    // Two of the three judgment calls live here, and both are *additive*:
    // the redirect already in force is unchanged if no proposal comes back,
    // and the escalation notice is posted whether or not a question was
    // drafted. Ordered after supervision and before the backlog read so a
    // proposal armed this tick reaches this tick's dispatch — the same
    // reason blocked issues are polled first.
    let escalation_notices = act_on_supervision(
        db,
        gh_runner,
        advisor,
        &supervision,
        config,
        &mut advice,
        &mut problems,
    );

    // ── 4. read every backlog and choose ────────────────────────────────
    let backlogs = fetch_backlogs(gh_runner, config, &mut problems);
    // Scoped to the runner's own harness here, not configured separately, so
    // the queue can never admit a resume the runner will refuse.
    let queue_config = QueueConfig {
        implementer: Some(config.run.implementer),
        ..config.queue.clone()
    };
    let plan = queue::plan_queue(db, &backlogs, &snapshot, &queue_config)?;

    // ── 5. dispatch the top of the queue ────────────────────────────────
    let mut runs = Vec::new();
    let mut plan = plan;
    if !config.dry_run {
        let mut held = Vec::new();
        // An issue another controller holds takes none of this tick's
        // dispatches: the next one in the queue gets its turn.
        let mut attempted = 0;
        for queued in &plan.dispatch {
            if attempted >= config.max_dispatches_per_tick {
                break;
            }
            match dispatch_one(db, queued, config, dispatcher, advisor, &mut advice) {
                Ok(Dispatched::Ran(run)) => {
                    attempted += 1;
                    runs.push(run);
                }
                // Another controller has it: skipped this tick, said so.
                Ok(Dispatched::Held { detail }) => held.push(queue::Deferred {
                    issue: queued.issue.clone(),
                    priority: queued.priority,
                    reason: queue::DeferReason::HeldByAnotherController { detail },
                }),
                Err(e) => {
                    attempted += 1;
                    problems.push(TickProblem {
                        what: format!("dispatch {}", queued.issue.canonical()),
                        detail: super::coordinator::without_record_contents(e).to_string(),
                    });
                }
            }
        }
        // Reported once, as deferred, never also as dispatched.
        plan.dispatch
            .retain(|queued| !held.iter().any(|d| d.issue == queued.issue));
        plan.deferred.extend(held);
    }

    // ── 6. close out every issue at its attempt cap ─────────────────────
    let exhausted = close_out_exhausted(db, gh_runner, &plan, &runs, config, &mut problems);

    Ok(LeadReport {
        dry_run: config.dry_run,
        registry_available: snapshot.is_available(config.run.implementer),
        reconciliation,
        released,
        blocked,
        supervision,
        plan,
        runs,
        advice,
        escalation_notices,
        exhausted,
        problems,
    })
}

/// Close out every issue this tick found at its attempt cap: post rung 6's
/// summary comment and flip the issue to `agent:exhausted` (#345).
///
/// Before this, `run_issue` returned `AttemptCapExhausted` and the tick wrote
/// nothing. The queue then deferred the issue on every later tick, so it was
/// stuck rather than looping — but it kept `agent:ready` with no comment, and
/// an operator reading GitHub saw an issue waiting for its turn rather than
/// one that had stopped. The label whose whole purpose is to say so was only
/// ever applied by a human typing `ironmem autopilot exhaust`.
///
/// Two sources, and both are needed:
///
/// - a run this tick that **ended** at the cap, which is the normal path; and
/// - an issue the queue **deferred** as `AttemptCapReached`. That is the only
///   place a capped issue is ever seen again, because it is never dispatched
///   again: it is where a close-out whose label write failed is retried, and
///   where an issue stranded at its cap before this existed is reached.
///
/// One exception: an issue with a recorded success, which can only be at its
/// cap through rung 11's remediation, is left for `advance`'s human hold.
///
/// Closing out on every such tick is safe because it is idempotent by
/// construction: [`close_out_one`] reads the labels fresh, leaves an
/// `agent:exhausted` issue alone, and leaves an `agent:blocked` or opted-out
/// one alone too; it re-checks the cap against a `retry` granted since the
/// plan was made; and the posted-notice drawer stops a retry after a failed
/// label write from posting the summary twice. A dry run reads the labels and
/// reports what it would do, and writes nothing.
///
/// Failures are collected, not propagated, like every other GitHub write on
/// the tick: the dispatch already happened and is already banked.
fn close_out_exhausted(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    plan: &QueuePlan,
    runs: &[IssueRun],
    config: &LeadConfig,
    problems: &mut Vec<TickProblem>,
) -> Vec<ExhaustExecution> {
    let ended_at_cap = runs
        .iter()
        .filter(|r| r.terminal == run::TerminalReason::AttemptCapExhausted)
        .map(|r| (&r.issue, config.run.attempt_cap));
    let deferred_at_cap = plan
        .deferred
        .iter()
        .filter(|d| matches!(d.reason, queue::DeferReason::AttemptCapReached { .. }))
        .map(|d| (&d.issue, config.queue.attempt_cap));

    let mut exhausted = Vec::new();
    for (issue, attempt_cap) in ended_at_cap.chain(deferred_at_cap) {
        match close_out_one(db, gh_runner, issue, attempt_cap, config.dry_run) {
            Ok(Some(exec)) => exhausted.push(exec),
            Ok(None) => {}
            Err(e) => problems.push(TickProblem {
                what: format!("close out exhausted {}", issue.canonical()),
                detail: super::coordinator::without_record_contents(e).to_string(),
            }),
        }
    }
    exhausted
}

/// Close out one issue found at its cap, or `None` when it must be left
/// alone. Every guard reads fresh state: the plan was made before this
/// tick's dispatches ran, and those can take as long as their wall-clock
/// timeout.
fn close_out_one(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    issue: &IssueRef,
    attempt_cap: u32,
    dry_run: bool,
) -> Result<Option<ExhaustExecution>, MemoryError> {
    // The status key goes through `repo_slug`, so `own/er-repo#7` and
    // `own-er/repo#7` share one drawer. A status naming the other issue is
    // not this one's: acting on it would close this issue out on a foreign
    // count and publish the other repo's lineage here. Same check as
    // `retry::read_grant`.
    let status = lineage::get_issue_status(db, issue)?.filter(|s| s.issue == *issue);
    // A succeeded issue only reaches its cap through rung 11's red path, and
    // that exhaustion already has an owner: `advance` holds the PR for a
    // human with the reviewer's findings and flips the issue to
    // `agent:blocked`. It finds the issue through the `agent:ready` listing,
    // so applying `agent:exhausted` here would strip the label the hold needs
    // and swallow the hand-off.
    if status
        .as_ref()
        .is_some_and(|s| s.best_verdict == Some(AttemptOutcome::Success))
    {
        return Ok(None);
    }
    // Re-checked against the retry grant as it stands now, not as the queue
    // saw it: a human who ran `autopilot retry` while this tick's dispatches
    // were running must not have the issue closed out from under them.
    let attempted = status.map(|s| s.cumulative_attempt_n).unwrap_or(0);
    if retry::attempts_charged(attempted, retry::forgiven_through(db, issue)?) < attempt_cap {
        return Ok(None);
    }
    // And the labels, read fresh, must still say this is Autopilot's to
    // close: the exclusive transition would strip an `agent:blocked` a human
    // applied since the listing (losing the open question), or label an
    // issue they have since opted out. An already-exhausted issue goes
    // through, for `exhaust_issue`'s own idempotent cleanup.
    let current = gh::issue_labels(gh_runner, issue)?;
    match labels::eligibility(&current) {
        DispatchEligibility::Eligible | DispatchEligibility::Exhausted => {}
        DispatchEligibility::Blocked | DispatchEligibility::NotOptedIn => return Ok(None),
    }
    stagnation::exhaust_issue_with_labels(gh_runner, db, issue, current, dry_run).map(Some)
}

/// Poll every repo's `agent:blocked` issues for human answers.
fn poll_blocked_issues(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    config: &LeadConfig,
    problems: &mut Vec<TickProblem>,
) -> Vec<BlockedOutcome> {
    let mut outcomes = Vec::new();
    for target in &config.targets {
        let listings = match gh::list_labeled_issues(
            gh_runner,
            &target.repo,
            AgentLabel::Blocked.as_str(),
            config.queue.max_issues_per_repo,
        ) {
            Ok(listings) => listings,
            Err(e) => {
                problems.push(TickProblem {
                    what: format!("list {} blocked issues", target.repo),
                    detail: super::coordinator::without_record_contents(e).to_string(),
                });
                continue;
            }
        };
        for listing in listings {
            let issue = IssueRef::new(target.repo.clone(), listing.number);
            match blocked::poll_answer(db, gh_runner, &issue, config.dry_run) {
                Ok(poll) => outcomes.push(BlockedOutcome { issue, poll }),
                Err(e) => problems.push(TickProblem {
                    what: format!("poll {}", issue.canonical()),
                    detail: super::coordinator::without_record_contents(e).to_string(),
                }),
            }
        }
    }
    outcomes
}

/// Run both supervision checks over every in-flight issue in a target repo.
///
/// Scoped to the tick's targets rather than to every dispatch-state drawer in
/// the database: an in-flight issue in a repo this Lead was not asked to work
/// belongs to a different invocation's configuration, and supervising it here
/// could issue a redirect or an escalation against work this tick is not
/// responsible for.
fn supervise_in_flight(
    db: &Database,
    snapshot: &dyn LivenessSnapshot,
    config: &LeadConfig,
    problems: &mut Vec<TickProblem>,
) -> Result<Vec<SupervisionReport>, MemoryError> {
    let scan = super::dispatch_state::scan_dispatch_states(db, IN_FLIGHT_SCAN_LIMIT)?;
    // A drawer that cannot be read holds its slot in the queue and is
    // supervised by no one, so the tick names it, whatever repo it is for
    // (its repo cannot be read either). Reading writes nothing, so a dry run
    // names it too.
    for (key, why) in &scan.unreadable {
        problems.push(TickProblem {
            what: format!("read the dispatch state {key}"),
            detail: format!(
                "it cannot be read ({}); it holds a concurrency slot until a binary that reads \
                 it runs, or, once nothing runs for its issue, `ironmem autopilot \
                 clear-dispatch <repo> <issue>` releases it",
                scrub_and_bound(why, 200).text
            ),
        });
    }
    let mut reports = Vec::new();
    for state in scan.states {
        if !config.targets.iter().any(|t| t.repo == state.issue.repo) {
            continue;
        }
        // Supervision *writes* (the supervision record's two clocks, the
        // redirect, the escalation). A rehearsal that armed a redirect would
        // change what the next real tick does, which is not a rehearsal.
        if config.dry_run {
            continue;
        }
        match supervise::supervise_issue(db, &state.issue, snapshot, &config.supervision) {
            Ok(report) => reports.push(report),
            Err(e) => problems.push(TickProblem {
                what: format!("supervise {}", state.issue.canonical()),
                detail: super::coordinator::without_record_contents(e).to_string(),
            }),
        }
    }
    Ok(reports)
}

/// Act on what supervision decided ⟨rung 9⟩.
///
/// Two things, both **additive to rung 8's behaviour** and both safe to
/// omit:
///
/// 1. A newly-armed strategy redirect may get a model-proposed alternative
///    appended ([`super::advise::advise_strategy_redirect`]). If the advisor
///    is off, refuses, or fails, the redirect rung 7 generated stands
///    unchanged — it is the floor, never the thing being replaced.
/// 2. An escalated issue gets a comment telling a human, **once per
///    signature**. This is not conditional on the advisor: before rung 9 an
///    escalation stopped the work and said so only in a drawer, which is the
///    "reports but does not bind" shape this ladder has now hit four times.
///    The advisor only supplies the drafted question inside the notice.
///
/// Failures are collected, never propagated: a repo whose `gh` call fails
/// must not stop the tick, and neither must an advisor.
///
/// A restart that *also* armed a redirect gets no proposal this tick — only
/// [`SupervisionAction::Redirect`] is matched. Deliberate, and the cheap
/// direction: [`supervise::plan_supervision`] reports a restart when the
/// process is dead, a dead process cannot read a proposal anyway, and the
/// next tick reports `Redirect` and buys one if the issue is still
/// thrashing. The proposal is not lost, only deferred by one tick.
fn act_on_supervision(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    advisor: &mut dyn Advisor,
    supervision: &[SupervisionReport],
    config: &LeadConfig,
    advice: &mut Vec<Advice>,
    problems: &mut Vec<TickProblem>,
) -> Vec<EscalationNotice> {
    let mut notices = Vec::new();
    for report in supervision {
        match &report.action {
            SupervisionAction::Redirect { signature, .. } => {
                if !config.advice.enabled {
                    continue;
                }
                match propose_alternative(db, advisor, report, signature, config) {
                    Ok(Some(a)) => advice.push(a),
                    Ok(None) => {}
                    Err(e) => problems.push(TickProblem {
                        what: format!("propose a redirect for {}", report.issue.canonical()),
                        detail: super::coordinator::without_record_contents(e).to_string(),
                    }),
                }
            }
            SupervisionAction::Escalate { signature, .. } => {
                match notify_escalation(db, gh_runner, advisor, report, signature, config, advice) {
                    Ok(Some(notice)) => notices.push(notice),
                    Ok(None) => {}
                    Err(e) => problems.push(TickProblem {
                        what: format!("notify escalation on {}", report.issue.canonical()),
                        detail: super::coordinator::without_record_contents(e).to_string(),
                    }),
                }
            }
            _ => {}
        }
    }
    notices
}

/// Buy one model-proposed alternative for a redirect already in force.
///
/// Returns the [`Advice`] if a call was made at all. The write is
/// [`supervise::set_redirect_proposal`], which refuses a stale or duplicate
/// proposal — so this is idempotent per signature and is *paid for* once,
/// not once per tick.
fn propose_alternative(
    db: &Database,
    advisor: &mut dyn Advisor,
    report: &SupervisionReport,
    signature: &str,
    config: &LeadConfig,
) -> Result<Option<Advice>, MemoryError> {
    // Nothing to add to, or something already added. Checked before the call
    // so a poll loop cannot pay for an answer it would then discard.
    let Some(record) = supervise::get_supervision(db, &report.issue)? else {
        return Ok(None);
    };
    if record.redirect_signature.as_deref() != Some(signature) || record.redirect_proposal.is_some()
    {
        return Ok(None);
    }

    let target = match config.targets.iter().find(|t| t.repo == report.issue.repo) {
        Some(target) => target,
        None => return Ok(None),
    };
    let approaches = attempt_approaches(db, &report.issue)?;
    let advice = advise::advise_strategy_redirect(
        db,
        advisor,
        &target.path,
        &report.issue,
        signature,
        &approaches,
        &config.advice,
    )?;
    match advice.answered() {
        Some(proposal) => {
            supervise::set_redirect_proposal(db, &report.issue, signature, proposal)?;
        }
        // A decline and a failure are recorded as *asked*, so the call is
        // bought once per signature rather than once per tick. Only a success
        // being idempotent would leave the common case — an advisor that
        // declines, or one that cannot launch — paying again on every tick
        // until a new attempt lands, which is how one stuck issue drains the
        // whole day's advisor ceiling.
        //
        // A *refusal* is not recorded, and the distinction is the whole point
        // of [`AdviceStatus::ran`]: refused means no call was made and nothing
        // was spent, because the day's dollar ceiling or call count is gone.
        // Marking it asked would save nothing and forfeit the proposal for
        // good — the guard above returns early on every later tick, and the
        // signature only clears when a genuinely different failure lands. One
        // exhausted afternoon would cost this issue its proposal permanently
        // rather than until tomorrow.
        None if advice.status.ran() => {
            supervise::mark_redirect_proposal_asked(db, &report.issue, signature)?;
        }
        None => {}
    }
    Ok(Some(advice))
}

/// Tell a human, on the issue, that Autopilot has stopped working on it.
///
/// Once per signature: [`supervise::escalation_notified_signature`] gates the
/// comment and [`supervise::mark_escalation_notified`] records it **after**
/// the comment lands. The ordering is rung 6's lesson 15 in the direction
/// that matters here — a mark written first would swallow the one
/// notification the escalation exists to send, and an escalation never
/// self-resolves, so nothing would ever send it again.
///
/// That ordering means a failing `gh` re-runs this whole function on the next
/// tick, which is why the drafted question is cached the moment it is bought
/// ([`supervise::cache_escalation_question`]) and read back before any call is
/// made. The notice is *attempted* once per tick until it lands; the question
/// inside it is *paid for* once per signature. Without the cache, a `gh` that
/// stays broken — an expired token, a rate limit — re-buys the same question
/// every tick and drains the day's advisor ceiling on one issue, which is the
/// hole rung 9's redirect path closed and this path had left open.
#[allow(clippy::too_many_arguments)]
fn notify_escalation(
    db: &Database,
    gh_runner: &mut dyn GhRunner,
    advisor: &mut dyn Advisor,
    report: &SupervisionReport,
    signature: &str,
    config: &LeadConfig,
    advice: &mut Vec<Advice>,
) -> Result<Option<EscalationNotice>, MemoryError> {
    if supervise::escalation_notified_signature(db, &report.issue)?.as_deref() == Some(signature) {
        return Ok(None);
    }

    let approaches = attempt_approaches(db, &report.issue)?;
    let mut question = None;
    match supervise::escalation_question(db, &report.issue, signature)? {
        // Already bought for this signature on an earlier attempt whose `gh`
        // call failed. `Some(None)` is "asked, nothing came back" — a real
        // answer, and one that must not be re-asked.
        Some(cached) => question = cached,
        None => {
            if config.advice.enabled {
                if let Some(target) = config.targets.iter().find(|t| t.repo == report.issue.repo) {
                    // The brief is read only here, and only once per signature
                    // — an in-flight issue is not in any backlog listing, so
                    // its text is not already in hand. A failure degrades the
                    // prompt rather than skipping the notice.
                    let brief = gh::issue_brief(gh_runner, &report.issue).unwrap_or_default();
                    let drafted = advise::advise_human_question(
                        db,
                        advisor,
                        &target.path,
                        &report.issue,
                        &brief.title,
                        &brief.body,
                        signature,
                        &approaches,
                        &config.advice,
                    )?;
                    question = drafted.answered().map(str::to_string);
                    // Only when a call was actually made. A refusal — the
                    // day's ceiling spent — bought nothing, so caching it
                    // would forfeit the question until the escalation is
                    // cleared rather than until tomorrow.
                    if drafted.status.ran() {
                        supervise::cache_escalation_question(
                            db,
                            &report.issue,
                            signature,
                            question.as_deref(),
                        )?;
                    }
                    advice.push(drafted);
                }
            }
        }
    }

    gh::comment_on_issue(
        gh_runner,
        &report.issue,
        &render_escalation_comment(&report.issue, signature, &approaches, question.as_deref()),
    )?;
    supervise::mark_escalation_notified(db, &report.issue, signature)?;

    Ok(Some(EscalationNotice {
        issue: report.issue.clone(),
        signature: signature.to_string(),
        drafted_question: question.is_some(),
    }))
}

/// The escalation notice posted on the issue.
///
/// Carries [`blocked::AUTOPILOT_COMMENT_MARKER`] like every other comment
/// Autopilot writes. Rung 8's lesson 30: when identity cannot come from
/// authorship, every writer has to stamp, and a fifth renderer that forgot
/// would make this comment look like a human's answer to an open question.
///
/// It does **not** carry `QUESTION_MARKER` even when it contains a drafted
/// question, and it does not flip any label. An escalation is not the
/// `agent:blocked` question round trip: that one resumes on an answer, and
/// this one must not, because the thing being escalated is an approach the
/// supervisor has already proved does not converge. The comment names the
/// command that resumes it instead.
pub fn render_escalation_comment(
    issue: &IssueRef,
    signature: &str,
    approaches: &[String],
    question: Option<&str>,
) -> String {
    let mut body = String::from(blocked::AUTOPILOT_COMMENT_MARKER);
    body.push_str(&format!(
        "\n**Autopilot has stopped working on {issue}.**\n\n\
         Its attempts kept failing the same way, a redirected approach failed the same way \
         too, and it will not start another attempt on this issue without a human.\n\n\
         **The repeated failure:** {signature}\n",
        issue = issue.canonical(),
        signature = scrub_and_bound(signature, MAX_NOTICE_FIELD_CHARS).text,
    ));

    if !approaches.is_empty() {
        body.push_str("\n**Approaches already tried (newest first):**\n");
        for approach in approaches.iter().rev().take(MAX_NOTICE_APPROACHES) {
            body.push_str(&format!(
                "- {}\n",
                scrub_and_bound(approach, MAX_NOTICE_FIELD_CHARS).text
            ));
        }
    }

    if let Some(question) = question {
        body.push_str(&format!(
            "\n**A question that would unblock it:** {}\n\n\
             _Drafted by a model reading the failure history, not by a human._\n",
            scrub_and_bound(question, MAX_NOTICE_FIELD_CHARS).text
        ));
    }

    body.push_str(&format!(
        "\nTo resume it once the cause is understood:\n\n\
         ```\nironmem autopilot supervise {repo} {number} --clear-escalation\n```\n",
        repo = issue.repo,
        number = issue.number,
    ));

    scrub_and_bound(&body, MAX_NOTICE_CHARS).text
}

/// The approaches an issue has already tried, oldest first.
fn attempt_approaches(db: &Database, issue: &IssueRef) -> Result<Vec<String>, MemoryError> {
    Ok(super::lineage::attempts_for_issue(db, issue)?
        .into_iter()
        .filter(|a| !run::is_terminal_summary(&a.approach))
        .map(|a| a.approach)
        .collect())
}

/// Read every target repo's `agent:ready` backlog.
///
/// A repo whose listing fails is **omitted**, and the failure is recorded. It
/// is not represented as an empty backlog: rung 7's lesson 21 again, at repo
/// granularity — an empty listing is a claim that a repo has no work, and the
/// Lead acts on that claim by giving the repo's slots to another repo.
fn fetch_backlogs(
    gh_runner: &mut dyn GhRunner,
    config: &LeadConfig,
    problems: &mut Vec<TickProblem>,
) -> Vec<RepoBacklog> {
    let mut backlogs = Vec::new();
    for target in &config.targets {
        match gh::list_labeled_issues(
            gh_runner,
            &target.repo,
            AgentLabel::Ready.as_str(),
            config.queue.max_issues_per_repo,
        ) {
            Ok(issues) => backlogs.push(RepoBacklog {
                repo: target.repo.clone(),
                issues,
            }),
            Err(e) => problems.push(TickProblem {
                what: format!("list {} ready issues", target.repo),
                detail: super::coordinator::without_record_contents(e).to_string(),
            }),
        }
    }
    backlogs
}

/// The dispatch class for one queued issue, asking rung 9's advisor when
/// the repo has not already answered.
///
/// **The label always wins, and when there is a label no call is made.**
/// Paying a model to re-derive a fact the repo states outright is the
/// anti-pattern this ladder has avoided by construction; it is also the
/// difference between an advisor that supplements human judgment and one
/// that second-guesses it.
///
/// Every other path returns `config.run.dispatch_class` — the fallback,
/// normally `unclassified`, which **fails closed** at rung 5's
/// `ClassMismatch`. That includes an advisor that is off, refused,
/// unavailable, or that answered `unclear`. An advisor's answer is only ever
/// *better than nothing*, never load-bearing.
pub fn resolve_class(
    db: &Database,
    advisor: &mut dyn Advisor,
    queued: &queue::QueuedIssue,
    repo_path: &std::path::Path,
    config: &LeadConfig,
) -> Result<(String, Option<Advice>), MemoryError> {
    if let Some(label) = queued.risk_label.as_deref() {
        return Ok((class_for(Some(label), &config.run.dispatch_class), None));
    }
    if !config.advice.enabled {
        return Ok((class_for(None, &config.run.dispatch_class), None));
    }

    let advice = advise::advise_risk_class(
        db,
        advisor,
        repo_path,
        &queued.issue,
        &queued.title,
        &queued.body,
        &config.advice,
    )?;
    // `risk_class()` re-parses the answer rather than trusting the output
    // schema, so an answer outside the enum lands on the fallback exactly as
    // a refusal does.
    let class = match advice.risk_class() {
        Some(class) => class.as_str().to_string(),
        None => class_for(None, &config.run.dispatch_class),
    };
    Ok((class, Some(advice)))
}

/// What [`dispatch_one`] did with a selected issue.
enum Dispatched {
    Ran(IssueRun),
    /// Another controller holds the issue's lock: nothing was provisioned
    /// or dispatched.
    Held {
        detail: String,
    },
}

/// Provision a worktree and drive one issue, holding its lock
/// ([`super::issue_lock`]) from before the first check until the run ends.
fn dispatch_one(
    db: &Database,
    queued: &queue::QueuedIssue,
    config: &LeadConfig,
    dispatcher: &mut dyn Dispatcher,
    advisor: &mut dyn Advisor,
    advice: &mut Vec<Advice>,
) -> Result<Dispatched, MemoryError> {
    let target = config
        .targets
        .iter()
        .find(|t| t.repo == queued.issue.repo)
        .ok_or_else(|| {
            MemoryError::Validation(format!(
                "no repo target for {} — the queue selected an issue this tick was not \
                 configured to work",
                queued.issue.canonical()
            ))
        })?;

    // Taken before any check and held through the run, dispatch included:
    // a second controller that passed the same checks while this one waited
    // on the advisor would otherwise quarantine this one's live worktree.
    let _lock = match super::issue_lock::try_lock_issue(&target.path, &queued.issue)? {
        super::issue_lock::IssueLockAttempt::Acquired(lock) => lock,
        super::issue_lock::IssueLockAttempt::Held { path } => {
            return Ok(Dispatched::Held {
                detail: super::issue_lock::held_reason(&queued.issue, &path),
            })
        }
    };

    // Queue liveness admitted this issue under its persisted owner. Re-check
    // the current state through the injected dispatcher before advice or
    // worktree provisioning so a stale selection cannot mutate the checkout
    // under the wrong harness or while a supervised CLI process became live meanwhile.
    run::preflight_worktree_provisioning(db, &queued.issue, config.run.implementer, dispatcher)?;

    let mut run_config = config.run.clone();
    // Do not pay for advice on a run that dispatches nothing.
    let (class, classification) = if super::remediate::only_records_attempt(db, &queued.issue)? {
        let label = queued.risk_label.as_deref();
        (class_for(label, &config.run.dispatch_class), None)
    } else {
        resolve_class(db, advisor, queued, &target.path, config)?
    };
    if let Some(classification) = classification {
        advice.push(classification);
    }
    run_config.dispatch_class = class;
    // Validate the per-issue config *before* provisioning, so a class or
    // model that cannot dispatch does not leave a checkout and a branch
    // behind — rung 4's own review finding, in the one place rung 8 repeats
    // the pattern.
    run_config.validate()?;

    let tree = worktree::ensure_worktree(
        &target.path,
        &config.worktree_root,
        &queued.issue,
        &target.base,
    )?;
    // Record the base this branch was cut from, for `advance` to open the
    // pull request against (#338). Done at dispatch time because `advance`
    // is a separate invocation that cannot recover it later.
    let (resolved_base, is_branch) = worktree::resolve_recorded_base(&target.path, &target.base);
    if tree.branch_created {
        lineage::replace_issue_base(db, &queued.issue, &resolved_base, is_branch)?;
    } else {
        lineage::record_issue_base(db, &queued.issue, &resolved_base, is_branch)?;
    }

    run::run_issue(
        db,
        &queued.issue,
        &IssueBrief {
            title: queued.title.clone(),
            body: queued.body.clone(),
        },
        &tree,
        &run_config,
        dispatcher,
    )
    .map(Dispatched::Ran)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autopilot::advise::testing::{envelope_json, ScriptedAdvisor};
    use crate::autopilot::advise::{AdviceOutput, AdviceStatus};
    use crate::autopilot::dispatch::{DispatchOutcome, DispatchSpec, Verdict};
    use crate::autopilot::gh::testing::ScriptedGh;
    use crate::autopilot::gh::GhOutput;
    use crate::autopilot::registry::RegistryOutput;
    use crate::autopilot::stagnation::ExhaustOutcome;
    use crate::autopilot::supervise::{ProcessHealth, StrategyHealth};
    use crate::autopilot::{dispatch_state, gate_config, remediate, DispatchState};
    use std::path::Path;

    const REPO: &str = "ironrace/ironmem";

    /// A registry that replays one canned response.
    struct FakeRegistry(Result<RegistryOutput, MemoryError>);

    impl AgentRegistry for FakeRegistry {
        fn list(&mut self) -> Result<RegistryOutput, MemoryError> {
            match &self.0 {
                Ok(out) => Ok(out.clone()),
                Err(e) => Err(MemoryError::NotFound(e.to_string())),
            }
        }
    }

    /// An advisor that fails to launch on every call.
    ///
    /// The default for every test that is not about rung 9, and deliberately
    /// not a no-op stub: if any of them ever starts making an advisor call,
    /// this makes that call fail, and the test must still pass.
    fn no_advisor() -> ScriptedAdvisor {
        ScriptedAdvisor::broken()
    }

    fn empty_registry() -> FakeRegistry {
        FakeRegistry(Ok(RegistryOutput {
            stdout: "[]".to_string(),
            stderr: String::new(),
            success: true,
        }))
    }

    /// A dispatcher that records what it was asked to run and never spends.
    struct RecordingDispatcher {
        seen: Vec<(std::path::PathBuf, DispatchSpec)>,
    }

    impl RecordingDispatcher {
        fn new() -> Self {
            Self { seen: Vec::new() }
        }
    }

    impl Dispatcher for RecordingDispatcher {
        fn dispatch(
            &mut self,
            repo: &Path,
            spec: &DispatchSpec,
        ) -> Result<DispatchOutcome, MemoryError> {
            self.seen.push((repo.to_path_buf(), spec.clone()));
            Ok(DispatchOutcome {
                cost_usd: Some(0.10),
                num_turns: 2,
                duration_ms: 1_000,
                is_error: false,
                native_session_id: Some("11111111-2222-3333-4444-555555555555".to_string()),
                invocation_started: true,
                verdict: Some(Verdict::Met),
                reason: Some("scripted".to_string()),
                process_success: true,
                timed_out: false,
                session_refusal: None,
            })
        }
    }

    /// A dispatcher whose process never comes back cleanly — rung 4's
    /// infrastructure-failure path, which is "paused, not finished" and so
    /// keeps the issue's dispatch-state drawer for a test to read.
    struct FailingDispatcher {
        calls: usize,
    }

    impl FailingDispatcher {
        fn new() -> Self {
            Self { calls: 0 }
        }
    }

    impl Dispatcher for FailingDispatcher {
        fn dispatch(
            &mut self,
            _repo: &Path,
            _spec: &DispatchSpec,
        ) -> Result<DispatchOutcome, MemoryError> {
            self.calls += 1;
            Ok(DispatchOutcome {
                cost_usd: None,
                num_turns: 0,
                duration_ms: 10,
                is_error: true,
                native_session_id: Some("11111111-2222-3333-4444-555555555555".to_string()),
                invocation_started: true,
                verdict: None,
                reason: Some("scripted infrastructure failure".to_string()),
                process_success: false,
                timed_out: false,
                session_refusal: None,
            })
        }
    }

    /// A dispatcher that must never be called.
    struct RefusingDispatcher;

    impl Dispatcher for RefusingDispatcher {
        fn dispatch(
            &mut self,
            _repo: &Path,
            spec: &DispatchSpec,
        ) -> Result<DispatchOutcome, MemoryError> {
            panic!("this tick must not dispatch, but it dispatched {spec:?}");
        }
    }

    fn issue_list_json(entries: &[(u64, &[&str])]) -> String {
        let items: Vec<String> = entries
            .iter()
            .map(|(number, labels)| {
                let labels: Vec<String> = labels
                    .iter()
                    .map(|l| format!(r#"{{"name":"{l}"}}"#))
                    .collect();
                format!(
                    r#"{{"number":{number},"title":"issue {number}","body":"body",
                        "labels":[{}],"updatedAt":"2026-09-02T00:00:00Z"}}"#,
                    labels.join(",")
                )
            })
            .collect();
        format!("[{}]", items.join(","))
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

    /// A real git checkout, so `ensure_worktree` has something to cut from.
    fn git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            crate::autopilot::test_git::output(dir, args);
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        // Pinned: the global config signs and runs hooks; worktrees share this.
        run(&["config", "commit.gpgsign", "false"]);
        run(&["config", "core.hooksPath", "/dev/null"]);
        std::fs::write(dir.join("README.md"), "hi").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
    }

    struct Fixture {
        _root: tempfile::TempDir,
        repo_path: PathBuf,
        worktree_root: PathBuf,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let repo_path = root.path().join("checkout");
        std::fs::create_dir_all(&repo_path).unwrap();
        git_repo(&repo_path);
        let worktree_root = root.path().join("worktrees");
        Fixture {
            _root: root,
            repo_path,
            worktree_root,
        }
    }

    fn config(fixture: &Fixture) -> LeadConfig {
        LeadConfig {
            targets: vec![RepoTarget {
                repo: REPO.to_string(),
                path: fixture.repo_path.clone(),
                base: "HEAD".to_string(),
            }],
            queue: QueueConfig::default(),
            run: RunConfig::new("claude-sonnet-5", "unclassified"),
            supervision: SupervisionConfig::default(),
            // Off, as it ships. Every test below therefore exercises rung
            // 8's tick, and the rung-9 tests turn it on explicitly.
            advice: AdviceConfig::default(),
            max_dispatches_per_tick: DEFAULT_MAX_DISPATCHES_PER_TICK,
            worktree_root: fixture.worktree_root.clone(),
            dry_run: false,
        }
    }

    // ── configuration ───────────────────────────────────────────────────

    #[test]
    fn a_lead_with_no_repos_is_refused() {
        let f = fixture();
        let mut cfg = config(&f);
        cfg.targets.clear();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn the_same_repo_named_twice_is_refused() {
        // Otherwise one issue could be planned twice in a tick and dispatched
        // against two different checkouts.
        let f = fixture();
        let mut cfg = config(&f);
        let dup = cfg.targets[0].clone();
        cfg.targets.push(dup);
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn a_zero_dispatch_tick_is_refused() {
        let f = fixture();
        let mut cfg = config(&f);
        cfg.max_dispatches_per_tick = 0;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn a_muse_lead_refuses_a_worktree_root_with_whitespace() {
        // Every tick would otherwise provision a branch and worktree that
        // Muse's argv then refuses.
        let f = fixture();
        let mut cfg = config(&f);
        cfg.run.implementer = crate::autopilot::implementer::Implementer::Muse;
        cfg.run.model = "muse-wonder-1.0".into();
        cfg.validate().unwrap();
        cfg.worktree_root = f.worktree_root.join("work trees");
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("whitespace"), "{err}");
    }

    // ── risk classification ─────────────────────────────────────────────

    #[test]
    fn an_unlabeled_issue_dispatches_as_the_fallback_class() {
        assert_eq!(class_for(None, "unclassified"), "unclassified");
        assert_eq!(class_for(Some("logic"), "unclassified"), "logic");
    }

    #[test]
    fn the_fallback_class_cannot_be_auto_merged() {
        // The whole reason "unclassified" is a safe default: rung 5's
        // `decide_merge` cannot parse it, so the PR holds for a human.
        use crate::autopilot::review::RiskClass;
        assert!(RiskClass::from_schema_str(&class_for(None, "unclassified")).is_none());
    }

    // ── the tick ────────────────────────────────────────────────────────

    #[test]
    fn a_tick_polls_blocked_issues_before_it_reads_the_ready_backlog() {
        // An answered issue must be workable on the same tick, not the next.
        let db = approved_db();
        let f = fixture();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")), // blocked listing
            Ok(GhOutput::ok("[]")), // ready listing
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();

        assert!(gh_runner.seen[0].contains(&AgentLabel::Blocked.as_str().to_string()));
        assert!(gh_runner.seen[1].contains(&AgentLabel::Ready.as_str().to_string()));
        assert!(report.problems.is_empty());
        assert!(report.plan.is_empty());
    }

    #[test]
    fn a_tick_dispatches_the_top_of_the_queue_and_only_that() {
        let db = approved_db();
        let f = fixture();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[
                (7, &["agent:ready"]),
                (3, &["agent:ready", "priority:high"]),
            ]))),
        ]);
        let mut dispatcher = RecordingDispatcher::new();
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();

        assert_eq!(report.plan.dispatch.len(), 2, "both issues are eligible");
        assert_eq!(report.runs.len(), 1, "but only one is dispatched per tick");
        assert_eq!(report.runs[0].issue.number, 3, "the high-priority one");
        assert_eq!(dispatcher.seen.len(), 1);
        assert!(report.problems.is_empty());
    }

    #[test]
    fn an_issue_another_controller_holds_is_skipped_with_the_reason() {
        let db = approved_db();
        let f = fixture();
        let issue = IssueRef::new(REPO, 7);
        let tick = |db: &Database, dispatcher: &mut dyn Dispatcher| {
            let mut gh_runner = ScriptedGh::new(vec![
                Ok(GhOutput::ok("[]")),
                Ok(GhOutput::ok(&issue_list_json(&[(7, &["agent:ready"])]))),
            ]);
            lead_tick(
                db,
                &mut gh_runner,
                &mut empty_registry(),
                dispatcher,
                &mut no_advisor(),
                &config(&f),
            )
            .unwrap()
        };
        let held = match crate::autopilot::issue_lock::try_lock_issue(&f.repo_path, &issue).unwrap()
        {
            crate::autopilot::issue_lock::IssueLockAttempt::Acquired(lock) => lock,
            crate::autopilot::issue_lock::IssueLockAttempt::Held { .. } => unreachable!(),
        };

        let report = tick(&db, &mut RefusingDispatcher);
        assert!(report.runs.is_empty());
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        let deferred = report
            .plan
            .deferred
            .iter()
            .find(|d| d.issue == issue)
            .expect("the held issue is reported as deferred");
        match &deferred.reason {
            queue::DeferReason::HeldByAnotherController { detail } => {
                assert!(
                    detail.contains("another controller holds issue"),
                    "{detail}"
                );
                assert!(
                    detail.contains(&held.path().display().to_string()),
                    "{detail}"
                );
            }
            other => panic!("deferred for {other:?}"),
        }
        assert!(
            !worktree::worktree_path(&f.worktree_root, &issue).exists(),
            "nothing is provisioned for an issue another controller holds"
        );
        assert!(dispatch_state::get_dispatch_state(&db, &issue)
            .unwrap()
            .is_none());

        // Released (a crashed holder's descriptor closes the same way), the
        // next tick runs it.
        drop(held);
        let mut dispatcher = RecordingDispatcher::new();
        let report = tick(&db, &mut dispatcher);
        assert_eq!(report.runs.len(), 1);
        assert_eq!(dispatcher.seen.len(), 1);
    }

    /// C-M6c: a held issue takes none of the tick's dispatches and is
    /// reported once, as deferred.
    #[test]
    fn a_held_issue_takes_no_dispatch_slot_and_is_reported_only_as_deferred() {
        let db = approved_db();
        let f = fixture();
        let held_issue = IssueRef::new(REPO, 7);
        let _held = match crate::autopilot::issue_lock::try_lock_issue(&f.repo_path, &held_issue)
            .unwrap()
        {
            crate::autopilot::issue_lock::IssueLockAttempt::Acquired(lock) => lock,
            crate::autopilot::issue_lock::IssueLockAttempt::Held { .. } => unreachable!(),
        };
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[
                (7, &["agent:ready", "priority:high"]),
                (3, &["agent:ready"]),
            ]))),
        ]);
        let mut cfg = config(&f);
        cfg.max_dispatches_per_tick = 1;
        let mut dispatcher = RecordingDispatcher::new();
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();
        assert_eq!(report.runs.len(), 1, "{:?}", report.problems);
        assert_eq!(report.runs[0].issue.number, 3);
        assert!(!report.plan.dispatch.iter().any(|q| q.issue == held_issue));
        assert_eq!(
            report
                .plan
                .deferred
                .iter()
                .filter(|d| d.issue == held_issue)
                .count(),
            1
        );
    }

    #[test]
    fn the_dispatched_class_comes_from_the_issues_risk_label() {
        // Asserted against the dispatch-state drawer — the value the
        // Reviewer later compares its own classification against — rather
        // than against the fact that a dispatch happened. Rung 7's lesson
        // 27's sibling: a test that only proves the code ran is a comment.
        //
        // The dispatcher returns an infrastructure failure so the run is
        // "paused, not finished" and keeps its drawer; a met run clears it.
        let db = approved_db();
        let f = fixture();
        let mut cfg = config(&f);
        cfg.run.max_consecutive_infrastructure_failures = 1;
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(
                3,
                &["agent:ready", "risk:documentation"],
            )]))),
        ]);
        let mut dispatcher = FailingDispatcher::new();
        lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        let state = dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
            .unwrap()
            .expect("an infrastructure failure keeps the dispatch state");
        assert_eq!(state.dispatch_class, "documentation");
    }

    #[test]
    fn an_issue_with_no_risk_label_dispatches_as_the_configured_fallback() {
        let db = approved_db();
        let f = fixture();
        let mut cfg = config(&f);
        cfg.run.max_consecutive_infrastructure_failures = 1;
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
        ]);
        let mut dispatcher = FailingDispatcher::new();
        lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        let state = dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
            .unwrap()
            .unwrap();
        assert_eq!(state.dispatch_class, "unclassified");
    }

    #[test]
    fn ultrareview_dry_run_only_finalizes_quiet_evidence() {
        use crate::autopilot::implementer::Implementer;
        use crate::autopilot::invocation::{self, contract_tests::write_awaiting};
        use crate::autopilot::process_tree::{self, ProcessIdentity, ProcessSnapshot};
        use crate::autopilot::registry::{HarnessSnapshots, RegistrySnapshot};
        struct Monitor;
        impl HarnessMonitor for Monitor {
            fn snapshot(&mut self) -> HarnessSnapshots {
                HarnessSnapshots {
                    claude: RegistrySnapshot::Available(Vec::new()),
                    processes: ProcessSnapshot::Available(Vec::new()),
                }
            }
        }
        let db = approved_db();
        let f = fixture();
        let mut cfg = config(&f);
        cfg.dry_run = true;
        let issue = IssueRef::new(REPO, 3);
        let a = invocation::prepare_artifacts(&f.repo_path, &issue).unwrap();
        // A real reaped child supplies a birth which cannot still own its
        // reserved group/PID. No invented kernel observation is needed.
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.2")
            .spawn()
            .unwrap();
        let birth = process_tree::kernel_birth(child.id()).unwrap().unwrap();
        child.wait().unwrap();
        process_tree::persist_identity(
            &a,
            &ProcessIdentity {
                version: 1,
                root_pid: child.id(),
                root_pgid: child.id(),
                root_birth: Some(birth),
                schema_path: a.schema_path.clone(),
                invocation_id: a.invocation_id.clone(),
                descendants: Vec::new(),
            },
        )
        .unwrap();
        write_awaiting(
            &a,
            process_tree::current_uid().unwrap(),
            &f.repo_path,
            Vec::new(),
        );
        let state = DispatchState {
            issue: issue.clone(),
            implementer: Implementer::Codex,
            invocation_artifacts: Some(a.clone()),
            native_session_id: None,
            worktree_path: f.repo_path.to_str().unwrap().into(),
            ic_session_name: format!("ic-{}", issue.slug()),
            dispatch_class: "logic".into(),
            attempt_n: 1,
            state: "dispatching".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            session_uuid: "controller-only".into(),
            turn_n: 1,
            session_claimed: true,
            session_model: None,
            resume_refusals: 0,
            signing_held: false,
        };
        dispatch_state::upsert_dispatch_state(&db, &state).unwrap();
        let drawers = || {
            db.with_connection(|conn| {
                let mut stmt = conn.prepare("SELECT id, content FROM drawers ORDER BY id")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .unwrap()
        };
        let before = drawers();
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]);
        let report = lead_tick(
            &db,
            &mut gh,
            &mut Monitor,
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();
        assert!(report.runs.is_empty());
        assert!(invocation::has_valid_exit_record(&a));
        assert!(!invocation::is_awaiting_quiet(&a));
        assert_eq!(
            drawers(),
            before,
            "dry runs must leave all database records byte-identical"
        );
    }

    #[test]
    fn a_dry_run_spends_nothing_and_writes_nothing() {
        let db = approved_db();
        let f = fixture();
        let mut cfg = config(&f);
        cfg.dry_run = true;
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        assert!(report.dry_run);
        assert_eq!(report.plan.dispatch.len(), 1, "the plan is still computed");
        assert!(report.runs.is_empty(), "but nothing runs");
        assert!(
            dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_repo_whose_listing_fails_is_omitted_not_reported_as_empty() {
        // Rung 7's lesson 21 at repo granularity: an empty listing is a claim
        // that a repo has no work, and the Lead acts on it by giving the
        // repo's slots away.
        let db = approved_db();
        let f = fixture();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::failed("", "HTTP 403: rate limited")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();

        assert!(report.plan.is_empty());
        assert!(
            report.plan.deferred.is_empty(),
            "an unreadable repo yields no issues at all, deferred or otherwise"
        );
        assert_eq!(report.problems.len(), 1);
        assert!(report.problems[0].what.contains("ready issues"));
    }

    #[test]
    fn one_repos_failure_does_not_stop_another_repos_work() {
        let db = approved_db();
        gate_config::propose_gate_config(
            &db,
            "ironrace/other",
            vec!["cargo test".to_string()],
            Vec::new(),
        )
        .unwrap();
        gate_config::approve_gate_config(&db, "ironrace/other").unwrap();

        let f = fixture();
        let mut cfg = config(&f);
        cfg.targets.push(RepoTarget {
            repo: "ironrace/other".to_string(),
            path: f.repo_path.clone(),
            base: "HEAD".to_string(),
        });

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "HTTP 403")), // repo 1 blocked listing
            Ok(GhOutput::ok("[]")),               // repo 2 blocked listing
            Ok(GhOutput::failed("", "HTTP 403")), // repo 1 ready listing
            Ok(GhOutput::ok(&issue_list_json(&[(5, &["agent:ready"])]))),
        ]);
        let mut dispatcher = RecordingDispatcher::new();
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        assert_eq!(report.runs.len(), 1);
        assert_eq!(report.runs[0].issue.repo, "ironrace/other");
        assert_eq!(report.problems.len(), 2);
    }

    #[test]
    fn an_unreadable_registry_does_not_stop_the_tick() {
        let db = approved_db();
        let f = fixture();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
        ]);
        let mut registry = FakeRegistry(Err(MemoryError::NotFound("no claude".into())));
        let mut dispatcher = RecordingDispatcher::new();
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut registry,
            &mut dispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();

        assert!(!report.registry_available);
        assert_eq!(
            report.runs.len(),
            1,
            "an issue with no session has nothing to collide with"
        );
    }

    #[test]
    fn an_in_flight_issue_in_an_untargeted_repo_is_not_supervised() {
        // Its redirect and escalation budget belong to whichever invocation
        // is configured for that repo.
        let db = approved_db();
        let f = fixture();
        dispatch_state::upsert_dispatch_state(
            &db,
            &DispatchState {
                implementer: crate::autopilot::implementer::Implementer::Claude,
                native_session_id: None,
                invocation_artifacts: None,
                issue: IssueRef::new("ironrace/elsewhere", 1),
                worktree_path: "/tmp/wt".to_string(),
                ic_session_name: "ic-ironrace-elsewhere-1".to_string(),
                dispatch_class: "logic".to_string(),
                attempt_n: 1,
                state: "dispatching".to_string(),
                started_at: "2026-09-02T00:00:00Z".to_string(),
                session_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
                turn_n: 1,
                session_claimed: true,
                session_model: None,
                resume_refusals: 0,
                signing_held: false,
            },
        )
        .unwrap();

        let mut gh_runner = ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();
        assert!(report.supervision.is_empty());
    }

    /// a dispatch-state drawer that cannot be read holds a slot and is
    /// supervised by no one, so the tick names it, in no backlog or not.
    #[test]
    fn a_tick_names_a_dispatch_state_it_cannot_read() {
        let db = approved_db();
        let f = fixture();
        let key = dispatch_state::dispatch_state_key(&IssueRef::new("ironrace/elsewhere", 9));
        crate::autopilot::write_current(&db, &key, "not json").unwrap();
        let mut gh_runner = ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();
        assert!(
            report.problems.iter().any(|p| p.what.contains(&key)
                && p.detail.contains("cannot be read")
                && p.detail.contains("ironmem autopilot clear-dispatch")),
            "{:?}",
            report.problems
        );
    }

    #[test]
    fn an_answered_blocked_issue_is_unblocked_by_the_tick() {
        let db = approved_db();
        let f = fixture();
        let question = format!(
            "{}\nWhich schema?",
            crate::autopilot::blocked::QUESTION_MARKER
        );
        let mut gh_runner = ScriptedGh::new(vec![
            // blocked listing
            Ok(GhOutput::ok(&issue_list_json(&[(4, &["agent:blocked"])]))),
            // poll: labels, comments, ensure label, edit
            Ok(GhOutput::ok(r#"{"labels":[{"name":"agent:blocked"}]}"#)),
            Ok(GhOutput::ok(&format!(
                r#"{{"comments":[
                    {{"author":{{"login":"bot"}},"body":{},"createdAt":"2026-09-02T00:00:00Z"}},
                    {{"author":{{"login":"jeff"}},"body":"Use SQLite.","createdAt":"2026-09-02T01:00:00Z"}}
                ]}}"#,
                serde_json::to_string(&question).unwrap()
            ))),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("")),
            // ready listing
            Ok(GhOutput::ok("[]")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();

        assert_eq!(report.blocked.len(), 1);
        assert!(matches!(
            report.blocked[0].poll,
            crate::autopilot::blocked::BlockedPoll::Answered { .. }
        ));
        // Delivered, not merely observed.
        let answers =
            crate::autopilot::blocked::active_answers(&db, &IssueRef::new(REPO, 4)).unwrap();
        assert_eq!(answers.len(), 1);
    }

    // ── rung 9: the three judgment calls ────────────────────────────────

    fn advising(structured: &str) -> ScriptedAdvisor {
        ScriptedAdvisor::new(vec![Ok(AdviceOutput {
            stdout: envelope_json(structured, 0.02),
            stderr: String::new(),
            success: true,
        })])
    }

    fn with_advisor(f: &Fixture) -> LeadConfig {
        let mut cfg = config(f);
        cfg.advice.enabled = true;
        cfg
    }

    /// One `agent:ready` issue, no `risk:*` label.
    fn one_unlabeled_issue() -> ScriptedGh {
        ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
        ])
    }

    #[test]
    fn a_failing_advisor_changes_nothing_about_the_tick() {
        // **The rung's central claim.** OQ9's close-out does not rest on the
        // three calls being good; it rests on the loop not depending on them
        // being available. So a tick with the advisor on and broken must
        // dispatch the same issue, with the same class, and report no
        // problem — identically to a tick with the advisor off.
        let run_tick = |enabled: bool| {
            let db = approved_db();
            let f = fixture();
            let mut cfg = config(&f);
            cfg.advice.enabled = enabled;
            cfg.run.max_consecutive_infrastructure_failures = 1;
            let mut dispatcher = FailingDispatcher::new();
            let report = lead_tick(
                &db,
                &mut one_unlabeled_issue(),
                &mut empty_registry(),
                &mut dispatcher,
                &mut ScriptedAdvisor::broken(),
                &cfg,
            )
            .unwrap();
            let state = dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
                .unwrap()
                .expect("the issue was dispatched");
            (report, state.dispatch_class)
        };

        let (off, class_off) = run_tick(false);
        let (on, class_on) = run_tick(true);

        assert_eq!(class_off, "unclassified");
        assert_eq!(class_on, class_off, "a broken advisor changes no class");
        assert_eq!(on.runs.len(), off.runs.len(), "the same work happened");
        assert!(
            on.problems.is_empty() && off.problems.is_empty(),
            "an advisor that cannot launch is not a problem with the tick"
        );
        // It is reported, though — the operator can see it failed.
        assert_eq!(off.advice.len(), 0, "disabled means no call at all");
        assert_eq!(on.advice.len(), 1);
        assert!(matches!(
            on.advice[0].status,
            AdviceStatus::Unavailable { .. }
        ));
    }

    #[test]
    fn an_issue_with_a_risk_label_never_costs_an_advisor_call() {
        // The label is the answer. Paying a model to re-derive a fact the
        // repo states outright is the anti-pattern, and it is also the line
        // between supplementing human judgment and second-guessing it.
        let db = approved_db();
        let f = fixture();
        let mut cfg = with_advisor(&f);
        cfg.run.max_consecutive_infrastructure_failures = 1;
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(
                3,
                &["agent:ready", "risk:logic"],
            )]))),
        ]);
        let mut advisor = ScriptedAdvisor::broken();
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut FailingDispatcher::new(),
            &mut advisor,
            &cfg,
        )
        .unwrap();

        assert!(advisor.seen.is_empty(), "nothing was asked");
        assert!(report.advice.is_empty());
        assert_eq!(
            dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
                .unwrap()
                .unwrap()
                .dispatch_class,
            "logic"
        );
    }

    #[test]
    fn an_advised_class_reaches_the_dispatch_state_drawer() {
        // Asserted against the value the Reviewer later compares its own
        // classification with, not against the fact that a call was made.
        let db = approved_db();
        let f = fixture();
        let mut cfg = with_advisor(&f);
        cfg.run.max_consecutive_infrastructure_failures = 1;
        let mut advisor = advising(r#"{"risk_class":"documentation","reason":"README only"}"#);
        let report = lead_tick(
            &db,
            &mut one_unlabeled_issue(),
            &mut empty_registry(),
            &mut FailingDispatcher::new(),
            &mut advisor,
            &cfg,
        )
        .unwrap();

        assert_eq!(report.advice.len(), 1);
        assert_eq!(report.advice[0].status, AdviceStatus::Answered);
        assert_eq!(
            dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
                .unwrap()
                .unwrap()
                .dispatch_class,
            "documentation"
        );
    }

    #[test]
    fn an_unclear_class_falls_back_to_the_class_that_cannot_auto_merge() {
        let db = approved_db();
        let f = fixture();
        let mut cfg = with_advisor(&f);
        cfg.run.max_consecutive_infrastructure_failures = 1;
        let mut advisor = advising(r#"{"risk_class":"unclear","reason":"two sentences"}"#);
        lead_tick(
            &db,
            &mut one_unlabeled_issue(),
            &mut empty_registry(),
            &mut FailingDispatcher::new(),
            &mut advisor,
            &cfg,
        )
        .unwrap();

        assert_eq!(
            dispatch_state::get_dispatch_state(&db, &IssueRef::new(REPO, 3))
                .unwrap()
                .unwrap()
                .dispatch_class,
            "unclassified"
        );
    }

    #[test]
    fn a_dry_run_asks_the_advisor_nothing() {
        // A rehearsal must not spend. Classification happens at dispatch and
        // supervision is skipped outright, so a dry run makes no call at
        // all — which also means it cannot show the class it would choose.
        let db = approved_db();
        let f = fixture();
        let mut cfg = with_advisor(&f);
        cfg.dry_run = true;
        let mut advisor = ScriptedAdvisor::broken();
        let report = lead_tick(
            &db,
            &mut one_unlabeled_issue(),
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut advisor,
            &cfg,
        )
        .unwrap();

        assert!(advisor.seen.is_empty());
        assert!(report.advice.is_empty());
        assert!(report.escalation_notices.is_empty());
    }

    // ── the escalation notice ───────────────────────────────────────────

    /// An in-flight issue that has thrashed one signature past a redirect
    /// that was actually delivered, so supervision escalates it.
    fn escalated_issue(db: &Database, f: &Fixture) -> IssueRef {
        use crate::autopilot::lineage::{self, AttemptOutcome, AttemptRecord};

        let issue = IssueRef::new(REPO, 3);
        dispatch_state::upsert_dispatch_state(
            db,
            &DispatchState {
                implementer: crate::autopilot::implementer::Implementer::Claude,
                native_session_id: None,
                invocation_artifacts: None,
                issue: issue.clone(),
                worktree_path: f.repo_path.display().to_string(),
                ic_session_name: crate::autopilot::dispatch::ic_name(&issue),
                dispatch_class: "unclassified".to_string(),
                attempt_n: 4,
                state: "dispatching".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                session_claimed: true,
                session_model: None,
                resume_refusals: 0,
                signing_held: false,
                session_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
                turn_n: 0,
            },
        )
        .unwrap();
        for n in 1..=4u32 {
            lineage::record_attempt(
                db,
                &AttemptRecord {
                    issue: issue.clone(),
                    attempt_n: n,
                    approach: format!("attempt {n}: rewrote the parser"),
                    verdict: AttemptOutcome::Failed,
                    why_failed: Some("assertion failed: left == right".to_string()),
                    commit_sha: None,
                },
            )
            .unwrap();
        }
        // A redirect already issued and already delivered: escalation
        // requires proof the IC actually ran with it.
        supervise::upsert_supervision(
            db,
            &supervise::SupervisionRecord {
                issue: issue.clone(),
                fingerprint: String::new(),
                progress_observed_at: chrono::Utc::now().to_rfc3339(),
                first_absent_at: None,
                last_checked_at: chrono::Utc::now().to_rfc3339(),
                active_redirect: Some("do not repeat it".to_string()),
                redirect_signature: Some("assertion failed: left == right".to_string()),
                redirect_issued_after_attempts: Some(2),
                escalated_signature: None,
                redirect_proposal: None,
                escalation_notified_signature: None,
                escalation_question: None,
            },
        )
        .unwrap();
        issue
    }

    #[test]
    fn an_escalation_is_reported_to_a_human_even_with_no_advisor() {
        // Before rung 9 an escalation stopped the work and said so only in a
        // drawer — the "reports but does not bind" shape this ladder keeps
        // hitting. The notice is mechanical, so it does not depend on the
        // advisor at all.
        let db = approved_db();
        let f = fixture();
        let issue = escalated_issue(&db, &f);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")), // blocked listing
            Ok(GhOutput::ok("")),   // the escalation comment
            Ok(GhOutput::ok("[]")), // ready listing
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &config(&f),
        )
        .unwrap();

        assert_eq!(report.escalation_notices.len(), 1);
        assert!(!report.escalation_notices[0].drafted_question);
        assert!(report.problems.is_empty());

        let comment = gh_runner
            .seen
            .iter()
            .find(|argv| argv.contains(&"comment".to_string()))
            .expect("a comment was posted");
        let body = comment.last().unwrap();
        assert!(body.contains("--clear-escalation"), "it names the way out");
        assert!(body.contains("assertion failed"));
        assert_eq!(
            supervise::escalation_notified_signature(&db, &issue)
                .unwrap()
                .as_deref(),
            Some("assertion failed: left == right")
        );
    }

    #[test]
    fn a_human_is_told_once_per_signature_not_once_per_tick() {
        // An escalation never self-resolves, so the naive "notify the human"
        // is "bury the human" — rung 6's lesson 19, in the one place rung 9
        // adds a new comment writer.
        let db = approved_db();
        let f = fixture();
        escalated_issue(&db, &f);
        for tick in 0..2 {
            let mut gh_runner = ScriptedGh::new(if tick == 0 {
                vec![
                    Ok(GhOutput::ok("[]")),
                    Ok(GhOutput::ok("")),
                    Ok(GhOutput::ok("[]")),
                ]
            } else {
                // No comment call is scripted: a second one would run the
                // script dry and fail the tick.
                vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]
            });
            let report = lead_tick(
                &db,
                &mut gh_runner,
                &mut empty_registry(),
                &mut RefusingDispatcher,
                &mut no_advisor(),
                &config(&f),
            )
            .unwrap();
            assert!(
                report.problems.is_empty(),
                "tick {tick}: {:?}",
                report.problems
            );
            assert_eq!(
                report.escalation_notices.len(),
                if tick == 0 { 1 } else { 0 }
            );
        }
    }

    #[test]
    fn a_drafted_question_is_added_to_the_notice_when_the_advisor_has_one() {
        let db = approved_db();
        let f = fixture();
        escalated_issue(&db, &f);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")), // blocked listing
            Ok(GhOutput::ok(
                r#"{"title":"Migrate the table","body":"Move the rows"}"#,
            )), // issue brief
            Ok(GhOutput::ok("")),   // the escalation comment
            Ok(GhOutput::ok("[]")), // ready listing
        ]);
        let mut advisor = advising(
            r#"{"verdict":"question","question":"Should soft-deleted rows be migrated?","reason":"unstated"}"#,
        );
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut advisor,
            &with_advisor(&f),
        )
        .unwrap();

        assert_eq!(report.escalation_notices.len(), 1);
        assert!(report.escalation_notices[0].drafted_question);
        let body = gh_runner
            .seen
            .iter()
            .find(|argv| argv.contains(&"comment".to_string()))
            .unwrap()
            .last()
            .unwrap();
        assert!(body.contains("Should soft-deleted rows be migrated?"));
        assert!(
            body.contains("not by a human"),
            "a drafted question must not read as a human's"
        );
    }

    #[test]
    fn an_escalation_notice_is_posted_even_when_the_drafting_call_fails() {
        // The notice is the thing a human needs. Losing it because an
        // optional call failed would make rung 9 a regression.
        let db = approved_db();
        let f = fixture();
        escalated_issue(&db, &f);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::failed("", "HTTP 500")), // the brief read fails too
            Ok(GhOutput::ok("")),
            Ok(GhOutput::ok("[]")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut ScriptedAdvisor::broken(),
            &with_advisor(&f),
        )
        .unwrap();

        assert_eq!(report.escalation_notices.len(), 1);
        assert!(!report.escalation_notices[0].drafted_question);
    }

    // ── the redirect proposal ───────────────────────────────────────────

    #[test]
    fn a_proposal_is_attached_to_a_redirect_the_tick_just_armed() {
        let db = approved_db();
        let f = fixture();
        let issue = IssueRef::new(REPO, 3);
        {
            use crate::autopilot::lineage::{self, AttemptOutcome, AttemptRecord};
            dispatch_state::upsert_dispatch_state(
                &db,
                &DispatchState {
                    implementer: crate::autopilot::implementer::Implementer::Claude,
                    native_session_id: None,
                    invocation_artifacts: None,
                    issue: issue.clone(),
                    worktree_path: f.repo_path.display().to_string(),
                    ic_session_name: crate::autopilot::dispatch::ic_name(&issue),
                    dispatch_class: "unclassified".to_string(),
                    attempt_n: 3,
                    state: "dispatching".to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    session_claimed: true,
                    session_model: None,
                    resume_refusals: 0,
                    signing_held: false,
                    session_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
                    turn_n: 0,
                },
            )
            .unwrap();
            for n in 1..=3u32 {
                lineage::record_attempt(
                    &db,
                    &AttemptRecord {
                        issue: issue.clone(),
                        attempt_n: n,
                        approach: format!("attempt {n}"),
                        verdict: AttemptOutcome::Failed,
                        why_failed: Some("the same failure".to_string()),
                        commit_sha: None,
                    },
                )
                .unwrap();
            }
        }
        let mut advisor = advising(
            r#"{"verdict":"proposal","proposal":"The fixture is wrong, not the code.","reason":"three identical failures"}"#,
        );
        let report = lead_tick(
            &db,
            &mut ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]),
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut advisor,
            &with_advisor(&f),
        )
        .unwrap();

        assert_eq!(report.advice.len(), 1);
        assert_eq!(report.advice[0].status, AdviceStatus::Answered);

        let redirect = supervise::active_redirect(&db, &issue).unwrap().unwrap();
        assert!(
            redirect.contains("Do NOT repeat it"),
            "the mechanical floor survives"
        );
        assert!(redirect.contains("The fixture is wrong"));
    }

    #[test]
    fn a_failing_proposal_leaves_the_mechanical_redirect_exactly_as_rung_7_wrote_it() {
        let db = approved_db();
        let f = fixture();
        let issue = IssueRef::new(REPO, 3);
        {
            use crate::autopilot::lineage::{self, AttemptOutcome, AttemptRecord};
            dispatch_state::upsert_dispatch_state(
                &db,
                &DispatchState {
                    implementer: crate::autopilot::implementer::Implementer::Claude,
                    native_session_id: None,
                    invocation_artifacts: None,
                    issue: issue.clone(),
                    worktree_path: f.repo_path.display().to_string(),
                    ic_session_name: crate::autopilot::dispatch::ic_name(&issue),
                    dispatch_class: "unclassified".to_string(),
                    attempt_n: 3,
                    state: "dispatching".to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    session_claimed: true,
                    session_model: None,
                    resume_refusals: 0,
                    signing_held: false,
                    session_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
                    turn_n: 0,
                },
            )
            .unwrap();
            for n in 1..=3u32 {
                lineage::record_attempt(
                    &db,
                    &AttemptRecord {
                        issue: issue.clone(),
                        attempt_n: n,
                        approach: format!("attempt {n}"),
                        verdict: AttemptOutcome::Failed,
                        why_failed: Some("the same failure".to_string()),
                        commit_sha: None,
                    },
                )
                .unwrap();
            }
        }
        let report = lead_tick(
            &db,
            &mut ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]),
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut ScriptedAdvisor::broken(),
            &with_advisor(&f),
        )
        .unwrap();

        assert!(report.problems.is_empty());
        let redirect = supervise::active_redirect(&db, &issue).unwrap().unwrap();
        assert_eq!(
            redirect,
            supervise::redirect_text("the same failure", 3),
            "unchanged, byte for byte"
        );
    }

    #[test]
    fn a_declined_proposal_is_bought_once_per_signature_not_once_per_tick() {
        // The advisor that declines or cannot launch is the *common* case,
        // and it leaves `redirect_proposal` unset. If only a success were
        // idempotent, a cron ticking every minute would re-buy the same
        // non-answer until a new attempt landed — draining the day's advisor
        // ceiling on one stuck issue and starving every other issue's
        // classification.
        let db = approved_db();
        let f = fixture();
        let issue = IssueRef::new(REPO, 3);
        thrashing_issue(&db, &f, &issue);
        let mut advisor = ScriptedAdvisor::new(vec![Ok(AdviceOutput {
            stdout: envelope_json(
                r#"{"verdict":"no_proposal","proposal":"","reason":"nothing to go on"}"#,
                0.01,
            ),
            stderr: String::new(),
            success: true,
        })]);

        for tick in 0..2 {
            let report = lead_tick(
                &db,
                &mut ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]),
                &mut empty_registry(),
                &mut RefusingDispatcher,
                &mut advisor,
                &with_advisor(&f),
            )
            .unwrap();
            assert!(report.problems.is_empty(), "tick {tick}");
        }

        assert_eq!(advisor.seen.len(), 1, "asked once, not once per tick");
        // And the mechanical redirect is untouched by the marker.
        assert_eq!(
            supervise::active_redirect(&db, &issue).unwrap().unwrap(),
            supervise::redirect_text("the same failure", 3)
        );
    }

    /// An in-flight issue with three identical failures behind it, which is
    /// what `plan_supervision` reads as `Thrashing` and answers with a
    /// redirect.
    fn thrashing_issue(db: &Database, f: &Fixture, issue: &IssueRef) {
        use crate::autopilot::lineage::{self, AttemptOutcome, AttemptRecord};
        dispatch_state::upsert_dispatch_state(
            db,
            &DispatchState {
                implementer: crate::autopilot::implementer::Implementer::Claude,
                native_session_id: None,
                invocation_artifacts: None,
                issue: issue.clone(),
                worktree_path: f.repo_path.display().to_string(),
                ic_session_name: crate::autopilot::dispatch::ic_name(issue),
                dispatch_class: "unclassified".to_string(),
                attempt_n: 3,
                state: "dispatching".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                session_claimed: true,
                session_model: None,
                resume_refusals: 0,
                signing_held: false,
                session_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
                turn_n: 0,
            },
        )
        .unwrap();
        for n in 1..=3u32 {
            lineage::record_attempt(
                db,
                &AttemptRecord {
                    issue: issue.clone(),
                    attempt_n: n,
                    approach: format!("attempt {n}"),
                    verdict: AttemptOutcome::Failed,
                    why_failed: Some("the same failure".to_string()),
                    commit_sha: None,
                },
            )
            .unwrap();
        }
    }

    /// [`escalated_issue`] after supervision has actually escalated it — the
    /// state `notify_escalation` is called against, reached without driving a
    /// whole tick to get there.
    fn already_escalated_issue(db: &Database, f: &Fixture, signature: &str) -> IssueRef {
        let issue = escalated_issue(db, f);
        let mut record = supervise::get_supervision(db, &issue).unwrap().unwrap();
        record.escalated_signature = Some(signature.to_string());
        supervise::upsert_supervision(db, &record).unwrap();
        issue
    }

    #[test]
    fn a_refused_proposal_is_not_recorded_as_asked() {
        // The mirror of the test above, and the line between them is
        // `AdviceStatus::ran`. A *refusal* means the day's dollar ceiling or
        // call count is spent, so no call was made and nothing was bought.
        // Marking it asked would save nothing and forfeit the proposal
        // permanently: the guard in `propose_alternative` returns early on
        // every later tick, and the signature only clears when a genuinely
        // different failure lands. One exhausted afternoon must cost the
        // proposal until tomorrow, not for good.
        let db = approved_db();
        let f = fixture();
        let issue = IssueRef::new(REPO, 3);
        thrashing_issue(&db, &f, &issue);

        // The day's call ceiling spent, which is one of the two ways
        // `run_advice` refuses before spawning anything.
        let mut cfg = with_advisor(&f);
        cfg.advice.max_calls_per_day = 1;
        crate::autopilot::budget::record_advice_call(
            &db,
            &crate::autopilot::today_utc(),
            Some(0.001),
        )
        .unwrap();

        let mut advisor = ScriptedAdvisor::broken();
        let report = lead_tick(
            &db,
            &mut ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]),
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut advisor,
            &cfg,
        )
        .unwrap();
        assert!(report.problems.is_empty());
        assert!(
            advisor.seen.is_empty(),
            "a refusal never reaches the binary"
        );

        let record = supervise::get_supervision(&db, &issue).unwrap().unwrap();
        assert_eq!(
            record.redirect_proposal, None,
            "a refusal must leave the slot open — marking it asked would \
             forfeit the proposal for this signature forever"
        );
    }

    #[test]
    fn a_failing_gh_does_not_re_buy_the_escalation_question() {
        // The escalation's mark is written *after* the comment lands, and must
        // be: a mark written first would swallow the one notification an
        // escalation exists to send. That ordering means a failing `gh`
        // re-runs the whole notice next tick — so the drafted question has to
        // be cached at the moment it is bought, or a `gh` that stays broken
        // re-buys it every tick and drains the day's ceiling on one issue that
        // never self-resolves.
        const SIGNATURE: &str = "assertion failed: left == right";
        let db = approved_db();
        let f = fixture();
        let issue = already_escalated_issue(&db, &f, SIGNATURE);

        let mut advisor = ScriptedAdvisor::new(vec![Ok(AdviceOutput {
            stdout: envelope_json(
                r#"{"verdict":"question","question":"Which fixture is authoritative?","reason":"two disagree"}"#,
                0.01,
            ),
            stderr: String::new(),
            success: true,
        })]);

        // Two ticks whose `comment` call fails. The first buys the question
        // and cannot post it; the second must post without buying again.
        for tick in 0..2 {
            let report = notify_once(&db, &f, &mut advisor, &issue, SIGNATURE, true);
            assert!(report.is_none(), "tick {tick}: the comment did not land");
        }
        assert_eq!(
            advisor.seen.len(),
            1,
            "bought once per signature, however many times the notice is attempted"
        );

        // And when `gh` recovers, the notice still carries the question the
        // first tick paid for.
        let posted = notify_once(&db, &f, &mut advisor, &issue, SIGNATURE, false)
            .expect("the comment landed");
        assert!(posted.drafted_question, "the cached question was used");
        assert_eq!(advisor.seen.len(), 1, "and still not re-bought");
        assert_eq!(
            supervise::escalation_notified_signature(&db, &issue).unwrap(),
            Some(SIGNATURE.to_string())
        );
    }

    /// A `gh` that answers by *which* call was made rather than by position:
    /// once the question is cached the brief is not read at all, so a
    /// positional script would hand the comment the brief's response and the
    /// test would pass for the wrong reason.
    struct EscalationGh {
        comment_fails: bool,
    }

    impl crate::autopilot::gh::GhRunner for EscalationGh {
        fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
            match args.get(1).map(String::as_str) {
                Some("view") => Ok(GhOutput::ok(
                    r#"{"title":"the title","body":"the body","labels":[]}"#,
                )),
                Some("comment") if self.comment_fails => {
                    Err(MemoryError::NotFound("gh: rate limited".into()))
                }
                Some("comment") => Ok(GhOutput::ok("")),
                other => panic!("unexpected gh call: {other:?}"),
            }
        }
    }

    /// One `notify_escalation`, with `gh::comment_on_issue` scripted to fail
    /// or succeed. Returns the notice if one was sent.
    fn notify_once(
        db: &Database,
        f: &Fixture,
        advisor: &mut ScriptedAdvisor,
        issue: &IssueRef,
        signature: &str,
        comment_fails: bool,
    ) -> Option<EscalationNotice> {
        let mut gh_runner = EscalationGh { comment_fails };
        let mut advice = Vec::new();
        let report = SupervisionReport {
            issue: issue.clone(),
            process: ProcessHealth::Healthy,
            strategy: StrategyHealth::Thrashing {
                signature: signature.to_string(),
                consecutive: 3,
            },
            action: SupervisionAction::Escalate {
                signature: signature.to_string(),
                reason: "the redirect did not change the outcome".to_string(),
            },
            in_flight: true,
        };
        let out = notify_escalation(
            db,
            &mut gh_runner,
            advisor,
            &report,
            signature,
            &with_advisor(f),
            &mut advice,
        );
        match out {
            Ok(notice) => notice,
            // The scripted `gh` failure surfaces here; `act_on_supervision`
            // collects it as a tick problem and moves on. Asserted rather than
            // swallowed, so an unrelated error cannot masquerade as the one
            // this test is arranging.
            Err(e) => {
                assert!(e.to_string().contains("rate limited"), "{e}");
                None
            }
        }
    }

    // ── the notice itself ───────────────────────────────────────────────

    #[test]
    fn the_escalation_comment_is_stamped_like_every_other_autopilot_comment() {
        // Rung 8's lesson 30: half a marker scheme is worse than none. An
        // unstamped fifth renderer would make this comment readable as a
        // human's answer to an open question.
        let body = render_escalation_comment(
            &IssueRef::new(REPO, 3),
            "assertion failed",
            &["rewrote the parser".to_string()],
            Some("Which fixture is authoritative?"),
        );
        assert!(body.starts_with(blocked::AUTOPILOT_COMMENT_MARKER));
        assert!(
            !body.contains(blocked::QUESTION_MARKER),
            "an escalation is not the agent:blocked question round trip — an \
             answer must not resume an approach already proved not to converge"
        );
        assert!(body.contains("ironmem autopilot supervise"));
    }

    #[test]
    fn the_escalation_comment_is_scrubbed_and_bounded() {
        let secret = "token sk-ant-api03-AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKKKK";
        let body = render_escalation_comment(
            &IssueRef::new(REPO, 3),
            secret,
            &[format!("x{}", "y".repeat(50_000))],
            None,
        );
        assert!(!body.contains("sk-ant-api03-AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKKKK"));
        assert!(body.chars().count() <= MAX_NOTICE_CHARS);
    }

    // ── closing out an exhausted issue (#345) ───────────────────────────

    /// A dispatcher whose every attempt runs, is billed, and fails: a real
    /// `NotMet`, so each one is charged against the attempt cap.
    struct NotMetDispatcher {
        calls: usize,
    }

    impl Dispatcher for NotMetDispatcher {
        fn dispatch(
            &mut self,
            _repo: &Path,
            _spec: &DispatchSpec,
        ) -> Result<DispatchOutcome, MemoryError> {
            self.calls += 1;
            Ok(DispatchOutcome {
                cost_usd: Some(0.10),
                num_turns: 2,
                duration_ms: 1_000,
                is_error: false,
                native_session_id: Some("11111111-2222-3333-4444-555555555555".to_string()),
                invocation_started: true,
                verdict: Some(Verdict::NotMet),
                reason: Some("scripted failure".to_string()),
                process_success: true,
                timed_out: false,
                session_refusal: None,
            })
        }
    }

    /// The cap is enforced in the queue *and* in `run_issue`, so a test that
    /// lowers it must lower both, exactly as the CLI does.
    fn capped_config(f: &Fixture, cap: u32) -> LeadConfig {
        let mut cfg = config(f);
        cfg.run.attempt_cap = cap;
        cfg.queue.attempt_cap = cap;
        cfg
    }

    fn labels_json(labels: &[&str]) -> String {
        let labels: Vec<String> = labels
            .iter()
            .map(|l| format!(r#"{{"name":"{l}"}}"#))
            .collect();
        format!(r#"{{"labels":[{}]}}"#, labels.join(","))
    }

    fn posted_a_comment(gh_runner: &ScriptedGh) -> bool {
        gh_runner
            .seen
            .iter()
            .any(|argv| argv.contains(&"comment".to_string()))
    }

    #[test]
    fn a_tick_that_exhausts_an_issue_closes_it_out_on_the_issue() {
        // The live run's defect: `run_issue` returned `AttemptCapExhausted`
        // and the tick wrote nothing, so the issue kept `agent:ready` with no
        // comment — stuck, and indistinguishable on GitHub from one waiting
        // for its turn. Removing the close-out call must fail this test.
        let db = approved_db();
        let f = fixture();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")), // blocked listing
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))), // exhaust: label read
            Ok(GhOutput::ok("")),                             // the summary comment
            Ok(GhOutput::failed("", "label already exists")), // provision agent:exhausted
            Ok(GhOutput::ok("")),                             // the label edit
        ]);
        let mut dispatcher = NotMetDispatcher { calls: 0 };
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &capped_config(&f, 1),
        )
        .unwrap();

        assert_eq!(dispatcher.calls, 1);
        assert_eq!(report.runs.len(), 1);
        assert_eq!(
            report.runs[0].terminal,
            run::TerminalReason::AttemptCapExhausted
        );
        assert!(report.problems.is_empty(), "{:?}", report.problems);

        assert_eq!(report.exhausted.len(), 1, "{:?}", report.exhausted);
        assert_eq!(report.exhausted[0].issue, IssueRef::new(REPO, 3));
        let ExhaustOutcome::Exhausted {
            label_plan,
            commented,
            ..
        } = &report.exhausted[0].outcome
        else {
            panic!("expected Exhausted, got {:?}", report.exhausted[0].outcome);
        };
        assert!(commented);
        assert_eq!(label_plan.add, vec!["agent:exhausted".to_string()]);
        assert_eq!(label_plan.remove, vec!["agent:ready".to_string()]);

        // Asserted on what reached `gh`, not only on the report.
        let comment = gh_runner
            .seen
            .iter()
            .find(|argv| argv.contains(&"comment".to_string()))
            .expect("the summary comment is posted");
        assert!(comment.contains(&"3".to_string()), "{comment:?}");
        assert!(
            comment
                .iter()
                .any(|a| a.contains("Autopilot stopped working")),
            "{comment:?}"
        );
        assert!(
            gh_runner.seen.iter().any(|argv| argv
                .windows(2)
                .any(|w| w == ["--add-label", "agent:exhausted"])),
            "{:?}",
            gh_runner.seen
        );
    }

    #[test]
    fn a_repeat_tick_on_an_exhausted_issue_posts_no_second_summary() {
        // GitHub's issue listing can lag a label edit, so the next tick may
        // still see `agent:ready` on an issue this Lead has already closed
        // out. The close-out reads the labels fresh and leaves it alone.
        let db = approved_db();
        let f = fixture();
        let cfg = capped_config(&f, 1);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::ok("")),
        ]);
        lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut NotMetDispatcher { calls: 0 },
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:exhausted"]))),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        assert!(report.runs.is_empty());
        assert_eq!(report.exhausted.len(), 1);
        assert_eq!(
            report.exhausted[0].outcome,
            ExhaustOutcome::AlreadyExhausted
        );
        assert!(!posted_a_comment(&gh_runner), "{:?}", gh_runner.seen);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
    }

    #[test]
    fn a_failed_close_out_is_retried_by_the_next_tick_without_a_second_comment() {
        // The close-out is not a one-shot side effect of the dispatching
        // tick. If its label write fails, the issue is still `agent:ready`
        // and still at its cap, so every later tick defers it — and that
        // deferral is where the close-out is retried. Without the retry the
        // issue would be stranded exactly as before, with a comment but no
        // stop label.
        let db = approved_db();
        let f = fixture();
        let cfg = capped_config(&f, 1);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut NotMetDispatcher { calls: 0 },
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();
        assert!(report.exhausted.is_empty(), "{:?}", report.exhausted);
        assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
        assert!(report.problems[0].detail.contains("403"));

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::ok("")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        assert!(matches!(
            report.plan.deferred[0].reason,
            queue::DeferReason::AttemptCapReached { .. }
        ));
        let ExhaustOutcome::Exhausted { commented, .. } = &report.exhausted[0].outcome else {
            panic!("expected Exhausted, got {:?}", report.exhausted[0].outcome);
        };
        assert!(
            !commented,
            "the summary was already posted by the first tick"
        );
        assert!(!posted_a_comment(&gh_runner), "{:?}", gh_runner.seen);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
    }

    #[test]
    fn an_issue_already_stranded_at_its_cap_is_closed_out_by_the_next_tick() {
        // An issue that reached its cap before the Lead closed issues out
        // (the live run's #339) is deferred on every tick and never
        // dispatched again, so the deferral is the only place it can be
        // reached.
        let db = approved_db();
        let f = fixture();
        lineage::upsert_issue_status(
            &db,
            &lineage::IssueStatus {
                issue: IssueRef::new(REPO, 3),
                cumulative_attempt_n: 1,
                best_verdict: None,
                best_commit_sha: None,
            },
        )
        .unwrap();
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::ok("")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &capped_config(&f, 1),
        )
        .unwrap();

        assert!(report.runs.is_empty());
        assert!(matches!(
            report.exhausted[0].outcome,
            ExhaustOutcome::Exhausted {
                commented: true,
                ..
            }
        ));
        assert!(posted_a_comment(&gh_runner));
    }

    #[test]
    fn an_exhausted_remediation_is_left_for_advances_human_hold() {
        // Rung 11's red path spends the same attempt cap, and its exhaustion
        // already has an owner: `advance` holds the PR for a human, with the
        // reviewer's findings, and flips the issue to `agent:blocked`
        // (`an_issue_at_its_attempt_cap_falls_through_to_the_human_hold`).
        // `advance` only sees issues that still carry `agent:ready`, so a
        // Lead that applied `agent:exhausted` first would strip the label
        // that hold needs and swallow the hand-off the spec requires.
        let db = approved_db();
        let f = fixture();
        let issue = IssueRef::new(REPO, 3);
        let status = |attempts| lineage::IssueStatus {
            issue: issue.clone(),
            cumulative_attempt_n: attempts,
            best_verdict: Some(lineage::AttemptOutcome::Success),
            best_commit_sha: Some("abc123".to_string()),
        };
        lineage::upsert_issue_status(&db, &status(1)).unwrap();
        let armed = remediate::arm_remediation(
            &db,
            &remediate::ArmRequest {
                issue: &issue,
                pr_number: 7,
                head_sha: "abc123",
                findings: Some("the retry loop is unbounded"),
                attempt_cap: 2,
                max_review_rounds: remediate::DEFAULT_MAX_REVIEW_ROUNDS,
            },
        )
        .unwrap();
        assert!(armed.in_force(), "test setup did not arm: {armed:?}");
        // The remediation dispatch ran and failed: the cap is now spent.
        lineage::upsert_issue_status(&db, &status(2)).unwrap();

        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &capped_config(&f, 2),
        )
        .unwrap();

        assert!(
            matches!(
                report.plan.deferred[0].reason,
                queue::DeferReason::AttemptCapReached { .. }
            ),
            "{:?}",
            report.plan.deferred
        );
        assert!(report.exhausted.is_empty(), "{:?}", report.exhausted);
        assert_eq!(
            gh_runner.seen.len(),
            2,
            "no GitHub write: {:?}",
            gh_runner.seen
        );
        assert!(report.problems.is_empty(), "{:?}", report.problems);
    }

    #[test]
    fn a_dry_run_reports_the_close_out_and_writes_nothing() {
        let db = approved_db();
        let f = fixture();
        lineage::upsert_issue_status(
            &db,
            &lineage::IssueStatus {
                issue: IssueRef::new(REPO, 3),
                cumulative_attempt_n: 1,
                best_verdict: None,
                best_commit_sha: None,
            },
        )
        .unwrap();
        let mut cfg = capped_config(&f, 1);
        cfg.dry_run = true;
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();

        assert!(matches!(
            report.exhausted[0].outcome,
            ExhaustOutcome::WouldExhaust { .. }
        ));
        assert_eq!(gh_runner.seen.len(), 3, "reads only: {:?}", gh_runner.seen);
    }

    #[test]
    fn a_dry_run_keeps_the_notice_of_an_issue_already_exhausted_since_the_listing() {
        // A close-out whose label write failed keeps its notice so the next
        // real tick skips a second summary. A dry run that finds the label
        // applied since a stale `agent:ready` listing takes the
        // already-exhausted path, which must not delete that notice.
        let db = approved_db();
        let f = fixture();
        strand_at_cap(&db, 3, 1);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
        ]);
        lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &capped_config(&f, 1),
        )
        .unwrap();
        assert!(posted_a_comment(&gh_runner), "setup posted no summary");

        let mut cfg = capped_config(&f, 1);
        cfg.dry_run = true;
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:exhausted"]))),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();
        assert_eq!(
            report.exhausted[0].outcome,
            ExhaustOutcome::AlreadyExhausted
        );

        // The label is gone again (a human removed it, say). The notice the
        // dry run left alone still says the summary was posted.
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::ok("")),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &capped_config(&f, 1),
        )
        .unwrap();
        // Without the notice the close-out posts a second summary, which
        // takes the scripted label-create reply and fails the close-out.
        assert!(
            report.problems.is_empty(),
            "the dry run deleted the notice: {:?}",
            report.problems
        );
        let ExhaustOutcome::Exhausted { commented, .. } = &report.exhausted[0].outcome else {
            panic!("expected Exhausted, got {:?}", report.exhausted[0].outcome);
        };
        assert!(!commented, "the dry run deleted the notice");
        assert!(!posted_a_comment(&gh_runner), "{:?}", gh_runner.seen);
    }

    fn strand_at_cap(db: &Database, number: u64, attempts: u32) {
        lineage::upsert_issue_status(
            db,
            &lineage::IssueStatus {
                issue: IssueRef::new(REPO, number),
                cumulative_attempt_n: attempts,
                best_verdict: None,
                best_commit_sha: None,
            },
        )
        .unwrap();
    }

    #[test]
    fn a_capped_issue_a_human_blocked_since_the_listing_is_not_overwritten() {
        // The listing said `agent:ready`, but by the close-out a human has
        // moved it to `agent:blocked`. The exclusive transition would strip
        // that label, and the open question with it.
        let db = approved_db();
        let f = fixture();
        strand_at_cap(&db, 3, 1);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[(3, &["agent:ready"])]))),
            Ok(GhOutput::ok(&labels_json(&["agent:blocked"]))),
        ]);
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &capped_config(&f, 1),
        )
        .unwrap();

        assert!(report.exhausted.is_empty(), "{:?}", report.exhausted);
        assert_eq!(gh_runner.seen.len(), 3, "no write: {:?}", gh_runner.seen);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
    }

    /// Fails every dispatch, and grants a retry to `forgive` while doing so —
    /// a human running `autopilot retry` while the tick's dispatch is running.
    struct RetryingMidTick<'a> {
        db: &'a Database,
        forgive: IssueRef,
    }

    impl Dispatcher for RetryingMidTick<'_> {
        fn dispatch(
            &mut self,
            repo: &Path,
            spec: &DispatchSpec,
        ) -> Result<DispatchOutcome, MemoryError> {
            let attempted = lineage::get_issue_status(self.db, &self.forgive)?
                .map(|s| s.cumulative_attempt_n)
                .unwrap_or(0);
            retry::grant_retry(self.db, &self.forgive, attempted)?;
            NotMetDispatcher { calls: 0 }.dispatch(repo, spec)
        }
    }

    #[test]
    fn a_retry_granted_during_the_tick_is_not_closed_out_by_it() {
        // The plan deferred #3 at its cap before #4's dispatch ran. A human
        // forgave #3 meanwhile, so closing it out on the plan's word would
        // revert their retry.
        let db = approved_db();
        let f = fixture();
        strand_at_cap(&db, 3, 1);
        let mut gh_runner = ScriptedGh::new(vec![
            Ok(GhOutput::ok("[]")),
            Ok(GhOutput::ok(&issue_list_json(&[
                (3, &["agent:ready"]),
                (4, &["agent:ready"]),
            ]))),
            // #4 ended at its cap: its close-out
            Ok(GhOutput::ok(&labels_json(&["agent:ready"]))),
            Ok(GhOutput::ok("")),
            Ok(GhOutput::failed("", "label already exists")),
            Ok(GhOutput::ok("")),
        ]);
        let mut dispatcher = RetryingMidTick {
            db: &db,
            forgive: IssueRef::new(REPO, 3),
        };
        let report = lead_tick(
            &db,
            &mut gh_runner,
            &mut empty_registry(),
            &mut dispatcher,
            &mut no_advisor(),
            &capped_config(&f, 1),
        )
        .unwrap();

        assert!(report
            .plan
            .deferred
            .iter()
            .any(|d| d.issue == IssueRef::new(REPO, 3)
                && matches!(d.reason, queue::DeferReason::AttemptCapReached { .. })));
        let closed: Vec<_> = report.exhausted.iter().map(|e| &e.issue).collect();
        assert_eq!(closed, vec![&IssueRef::new(REPO, 4)]);
        assert_eq!(gh_runner.seen.len(), 6, "{:?}", gh_runner.seen);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
    }
    #[test]
    fn lead_snapshots_harnesses_once_and_reports_selected_availability() {
        use crate::autopilot::process_tree::ProcessSnapshot;
        use crate::autopilot::registry::{HarnessSnapshots, RegistrySnapshot};
        struct Monitor {
            calls: usize,
        }
        impl HarnessMonitor for Monitor {
            fn snapshot(&mut self) -> HarnessSnapshots {
                self.calls += 1;
                HarnessSnapshots {
                    claude: RegistrySnapshot::Unavailable {
                        reason: "no Claude installed".into(),
                    },
                    processes: ProcessSnapshot::Available(Vec::new()),
                }
            }
        }
        let db = approved_db();
        let f = fixture();
        let mut cfg = config(&f);
        cfg.run.implementer = crate::autopilot::implementer::Implementer::Codex;
        cfg.run.model = "gpt-6.1-sol".into();
        let mut monitor = Monitor { calls: 0 };
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok("[]")), Ok(GhOutput::ok("[]"))]);
        let report = lead_tick(
            &db,
            &mut gh,
            &mut monitor,
            &mut RefusingDispatcher,
            &mut no_advisor(),
            &cfg,
        )
        .unwrap();
        assert_eq!(monitor.calls, 1);
        assert!(report.registry_available);
        assert!(report.problems.is_empty());
    }
}
