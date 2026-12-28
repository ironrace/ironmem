//! Autopilot backlog runner (build-ladder rungs 1-11).
//!
//! See `docs/iron/specs/2026-08-21-autonomous-backlog-runner-design.md` for
//! the full design. Rung 1 built the storage half — the `backlog-lineage`
//! drawer room and its knowledge-graph edges. Rung 2 adds the [`dispatch`]
//! primitive (build the IC's argv, run it, parse its result JSON) and the
//! [`turn_prompt`] template that fills the `/goal` condition — together, the
//! *IC lifecycle* CLI invocation the spec's rung-0/rung-2 validation rounds
//! measured. Rung 3 adds [`onboard`], the Onboarder that infers gate
//! commands from a repo's build manifests and proposes them via
//! [`gate_config`]. Rung 4 adds [`worktree`] (one checkout per issue) and
//! [`run`], the end-to-end single-issue loop that finally *consumes* a
//! [`dispatch::DispatchOutcome`] — banking its cost to the ledger, deciding
//! whether it consumes an attempt, and writing the lineage and
//! dispatch-state records the earlier rungs only defined shapes for. Rung 5
//! adds [`review`] and [`review_prompt`], the fresh-context, read-only,
//! cross-model (Codex) Reviewer that re-classifies the diff's risk and
//! reviews it — and, in [`review::decide_merge`], the single fail-closed
//! answer to "may this merge?". Rung 6 adds [`gh`] (the one place every
//! GitHub write goes through), [`labels`] (the three `agent:*` labels and
//! their differing resume semantics), and [`merge`] — the sole consumer of
//! rung 5's [`review::MergeDecision`], which executes it: `gh pr merge` on
//! the fall-through, and otherwise a labeled PR and a notified human. Merge
//! authority is the Lead's alone, and [`merge`] is where it lives. Rung 7
//! adds [`registry`] (the `claude agents --json` liveness read) and
//! [`supervise`] — the spec's two required supervision checks and the
//! dispatch-state reconciliation a restarted Lead rebuilds its picture of the
//! world from. It is also where the wall-clock bound three earlier rungs
//! deferred finally lands, as a **per-repo** value on [`gate_config`] rather
//! than a global constant. Rung 8 closes the ladder with the Lead itself:
//! [`queue`] (the cross-repo `agent:ready` backlog, ordered by `priority:*`
//! and bounded by the concurrency cap, the attempt cap and the day's
//! ledger), [`blocked`] (the human-question round trip, whose *resume* half
//! the spec calls "the one-way door rev 1 left open"), and [`lead`] — one
//! bounded tick that reconciles, unblocks, supervises, chooses and
//! dispatches. [`lead`]'s module doc carries the ladder's answer to the
//! spec's open question 9.
//!
//! Rung 9 builds that answer's stated residual: [`advise`], the three
//! judgment-shaped one-shot calls rung 8 left *specified and located, not
//! built* — dispatch-time risk classification, composing a strategy
//! redirect, and drafting the question an escalation puts to a human. All
//! three are **off by default**, and every one of them degrades to the
//! rung-8 behaviour when disabled, refused, or failing, because OQ9's
//! close-out rests on the loop not depending on them. Rung 9 also gives the
//! escalation itself a voice: before it, an escalation stopped the work and
//! said so only in a drawer.
//!
//! The implementer itself is [`implementer`]: Claude directly, or a
//! supervised CLI (Codex, Muse, Agy) whose every launch is an [`invocation`]
//! tracked in [`process_tree`] and supervised by [`invocation`], with
//! [`codex_dispatch`], [`muse_dispatch`] and [`agy_dispatch`] supplying argv and parsing. The old `codex_process` module stays as a deprecated
//! shim over `process_tree` until 0.9.0.
//!
//! # The drawer kinds, one room
//!
//! The spec's *Storage* section defines five distinct drawer kinds, all
//! living in the same room (`ROOM`, `"backlog-lineage"`) but distinguished by
//! whether — and how — `logical_key` is used:
//!
//! 1. [`lineage::AttemptRecord`] — plain `add_drawer` calls, **no
//!    `logical_key`, ever**. One drawer per attempt, append-only.
//! 2. [`lineage::IssueStatus`] — `logical_key` per issue: best-so-far state,
//!    overwritten on each update.
//! 3. [`dispatch_state::DispatchState`] — `logical_key` per in-flight issue:
//!    the Lead's crash-safe memory.
//! 4. [`budget::BudgetLedgerEntry`] — `logical_key` per date: the daily spend
//!    ledger, accumulated across invocations.
//! 5. [`gate_config::GateConfig`] — `logical_key` per repo: the
//!    `pending` → `approved` gate-config state machine (storage/transition;
//!    [`onboard`] is the rung-3 Onboarder that infers the proposed content).
//!
//! Rung 6 adds a seventh, also of kind 1's shape:
//! [`merge::MergeRecord`] — one drawer per merge *attempt*, `has_merge`
//! edge, no `logical_key`. A hold and a later merge of the same PR are two
//! facts for the same reason a `needs_changes` and a later `pass` are, and
//! this is the audit trail for the only irreversible action in the whole
//! subsystem.
//!
//! Rung 9 adds a tenth, of kind 1's shape:
//! [`advise::AdviceRecord`](advise::record_advice) — one drawer per advisor
//! call, `has_advice` edge, **no `logical_key`**. Two classifications of one
//! issue are two facts, and the earlier is what a later disagreement is read
//! against. It is recorded because rung 9 introduces the first model
//! judgment inside the loop and one of the three produces a value that gates
//! auto-merge, so "which model said `documentation`, when, at what price,
//! and why" has to stay answerable — the same reason rung 6 records every
//! merge.
//!
//! Rung 11 adds an eleventh, of kind 2's shape:
//! [`remediate::RemediationRecord`] — `logical_key` per issue, holding the
//! reviewer's `needs_changes` findings and the PR **commit** they are about.
//! It exists so the spec's *"NEEDS CHANGES → re-dispatch IC to fix"* arrow can
//! be executed at all: [`remediate::active_remediation`] is the second,
//! narrower reason [`queue::plan_queue`] and [`run::run_issue`] may dispatch an
//! issue whose lineage records a success, and its findings fill
//! [`turn_prompt::TurnPromptInputs::remediation`] so the IC is *told* what to
//! fix rather than re-dispatched blind. It carries no "resolved" flag on
//! purpose — a remediation is over when the issue records a newer success than
//! the one it was armed against, which is a fact about the world rather than a
//! write that can be lost.
//!
//! Rung 8 adds a ninth, also of kind 2's shape:
//! [`blocked::BlockedRecord`] — `logical_key` per issue, holding the bounded
//! question/answer history. It exists so a human's answer is **delivered**
//! rather than merely observed: [`blocked::active_answers`] fills
//! [`turn_prompt::TurnPromptInputs::human_answers`], without which a
//! re-dispatched IC would resume a session that asked a question and was
//! never told the answer.
//!
//! Rung 7 adds an eighth, of kind 2's shape:
//! [`supervise::SupervisionRecord`] — `logical_key` per issue, holding the
//! origins of the two clocks process-health measures against and which
//! strategy interventions have already been made. It exists because both of
//! the spec's death conditions are *elapsed times since a transition*, and a
//! transition is not observable in a point-in-time read.
//!
//! Rung 5 adds a sixth, of kind 1's shape: [`review::ReviewRecord`] — plain
//! `add_drawer` calls, **no `logical_key`**, one drawer per review. The spec
//! does not name it separately because it never enumerated the Reviewer's
//! own output as storage, but it belongs to the append-only group for the
//! same reason attempts do: the spec re-dispatches the IC on NEEDS CHANGES
//! and reviews again, so a NEEDS CHANGES and a later PASS on the same PR are
//! two facts, not one overwritten one.
//!
//! #408 adds one of kind 2's shape beside it:
//! [`review::record_follow_up_posted`] — `logical_key` per *review drawer*,
//! written once that review's follow-up reached the PR as a comment. The
//! review drawer itself is append-only and content-addressed, so "was it
//! posted?" cannot be written into it after the fact; this record is the
//! answer, and its absence on a review that tracks it is what
//! [`advance`] retries.
//!
//! # The `logical_key` hazard
//!
//! `add_drawer`'s `logical_key` *rewrites* the drawer in that wing/room —
//! that is exactly what makes kinds 2–5 above work as "current state", and
//! exactly why kind 1 (attempt lineage) must never use it: doing so would
//! silently destroy every earlier attempt's history the moment a new one is
//! filed. [`write_current`] is the **only** write path in this module that
//! takes a `logical_key`; [`lineage::record_attempt`] deliberately never
//! calls it — its drawer id is derived straight from content via
//! `crate::db::drawers::generate_id`, so there is no `logical_key` argument
//! in that code path to mis-supply in the first place. The same is true of
//! [`review::record_review`]. See
//! `lineage::tests::n_failed_attempts_produce_n_distinct_drawers` and
//! `review::tests::two_reviews_of_the_same_pr_produce_two_drawers` for the
//! regression guards.
//!
//! # Wing and room
//!
//! The spec's storage table names a single room (`backlog-lineage`,
//! mentioned five times as "same room") and is silent on wing. Rather than
//! inventing a per-repo wing scheme the spec doesn't ask for, every kind
//! above shares one fixed wing ([`WING`], `"autopilot"`) and disambiguates by
//! repo inside the logical key or record body instead — a judgment call,
//! documented here so it's easy to revisit.

/// Strip one layer of matching `"`/`'` quoting from a token, e.g. a TOML
/// bare-or-quoted key segment (`"workspace"` → `workspace`) or a quoted YAML
/// scalar (`"$HOME/.cargo/bin/cargo test"`). TOML allows a table header's key
/// to be quoted (`["workspace"]` is exactly as valid as `[workspace]`) and
/// YAML allows any scalar to be, so both of gate inference's readers need the
/// same one-layer strip.
///
/// Does not handle a *dotted* TOML header with only some segments quoted
/// (e.g. `["workspace".package]`) — closing that fully needs a real TOML
/// parser, the same limitation `onboard::is_cargo_workspace` documents for
/// the unquoted dotted-key-only form.
fn strip_matching_quotes(s: &str) -> &str {
    for quote in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(quote) && s.ends_with(quote) {
            return &s[1..s.len() - 1];
        }
    }
    s
}

/// `<dir>/<name>`, but only when an entry with *exactly* that name is in
/// `dir`'s listing.
///
/// The listing is the point. `Path::join` resolves through the OS's own
/// path lookup, which on a case-insensitive-but-case-preserving filesystem
/// (default macOS APFS) silently matches a differently-cased entry that a
/// case-sensitive one (Linux, where gate commands actually run in CI) would
/// not — so the identical checkout could infer a different gate depending on
/// which machine ran onboarding.
///
/// A missing `dir` is `Ok(None)`: nothing to read and nothing to report. Any
/// other listing failure is the caller's to report, because a directory that
/// exists and cannot be read is not the same as one that does not exist —
/// the difference between "this repo has no CI" and "this repo's CI is
/// invisible to me".
fn exact_entry(dir: &std::path::Path, name: &str) -> Result<Option<std::path::PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("failed to read '{}': {err}", dir.display())),
    };
    // A per-entry failure is not "not found": on a network or fuse mount an
    // entry can fail to stat while the directory lists fine, and reporting
    // that as absence is the conflation this function exists to prevent.
    for entry in entries {
        let entry = entry.map_err(|err| format!("failed to read '{}': {err}", dir.display()))?;
        if entry.file_name() == std::ffi::OsStr::new(name) {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

pub mod advance;
pub mod advise;
pub mod agy_dispatch;
pub mod assessment;
pub mod blocked;
pub mod budget;
pub mod ci_evidence;
pub mod clear;
pub mod codex_dispatch;
pub mod coordinator;
pub mod dispatch;
pub mod dispatch_state;
pub mod evidence;
pub mod evidence_report;
pub mod focused;
pub mod gate_config;
pub mod gh;
pub mod implementer;
pub mod invocation;
pub mod issue_lock;
pub mod labels;
pub mod lead;
pub mod lineage;
pub mod local_fs;
pub mod merge;
pub mod muse_dispatch;
pub mod onboard;
pub mod process_tree;
/// The old name of [`process_tree`], from before Muse joined Codex as a
/// supervised harness. Kept, deprecated, until 0.9.0.
#[deprecated(
    note = "renamed to `process_tree`; it covers every supervised harness; removal in 0.9.0"
)]
pub mod codex_process {
    /// Renamed to [`ProcessSource`]. A trait cannot be aliased on stable
    /// Rust, so this re-export carries no deprecation warning of its own.
    pub use super::process_tree::ProcessSource as CodexProcessSource;
    pub use super::process_tree::*;

    /// Renamed to [`ProcessSnapshot`].
    #[deprecated(note = "renamed to `process_tree::ProcessSnapshot`; removal in 0.9.0")]
    pub type CodexProcessSnapshot = ProcessSnapshot;

    /// Renamed to [`UnixProcesses`]: the type, and (below) the unit value.
    #[deprecated(note = "renamed to `process_tree::UnixProcesses`; removal in 0.9.0")]
    pub type UnixCodexProcesses = UnixProcesses;
    /// The unit value of [`UnixCodexProcesses`].
    #[deprecated(note = "renamed to `process_tree::UnixProcesses`; removal in 0.9.0")]
    #[allow(non_upper_case_globals)]
    pub const UnixCodexProcesses: UnixProcesses = UnixProcesses;

    /// Renamed to [`parse_processes`]: it reads every supervised harness's rows.
    #[deprecated(note = "renamed to `process_tree::parse_processes`; removal in 0.9.0")]
    pub fn parse_codex_processes(text: &str) -> Result<Vec<ProcessRow>, String> {
        parse_processes(text)
    }
}
pub mod queue;
pub mod registry;
pub mod remediate;
pub mod retry;
pub mod review;
pub mod review_prompt;
pub mod run;
pub mod scrub;
pub mod snapshot;
pub mod stagnation;
pub mod status;
pub mod supervise;
pub mod tier;
#[cfg(test)]
pub(crate) use crate::test_git;
pub mod turn_prompt;
pub mod worktree;

use crate::db::drawers::{generate_id, Drawer};
use crate::db::read_only::ReadOnlyDb;
use crate::db::schema::Database;
use crate::error::MemoryError;
// Imported (not duplicated) from `crate::mcp::tools`, which re-exports them
// from the `drawers` tool module: a drawer written through
// `mcp__ironmem__add_drawer{logical_key}` and one written through this
// module for the same logical key must compute the same id/source-file, and
// a hand-copied literal here could silently drift out of sync with the
// original.
use crate::mcp::tools::{LOGICAL_KEY_ID_PREFIX, LOGICAL_KEY_SOURCE_PREFIX};

pub use advise::{Advice, AdviceConfig, AdviceKind, AdviceStatus, Advisor, ClaudeAdvisor};
pub use blocked::{ask_human, poll_answer, AskOutcome, BlockedPoll, BlockedRecord, QaPair};
pub use budget::BudgetLedgerEntry;
pub use dispatch::{DispatchOutcome, DispatchSpec, SessionMode, Verdict};
pub use dispatch_state::DispatchState;
pub use gate_config::{GateConfig, GateConfigState};
pub use implementer::Implementer;
pub use invocation::{InvocationArtifacts, InvocationRecovery};
/// Renamed to [`InvocationArtifacts`]; kept, deprecated, until 0.9.0.
#[deprecated(note = "renamed to `InvocationArtifacts`; removal in 0.9.0")]
pub type CodexArtifacts = InvocationArtifacts;
/// Renamed to [`InvocationRecovery`]; kept, deprecated, until 0.9.0.
#[deprecated(note = "renamed to `InvocationRecovery`; removal in 0.9.0")]
pub type CodexRecovery = InvocationRecovery;
pub use lead::{lead_tick, LeadConfig, LeadReport, RepoTarget};
pub use lineage::{AttemptOutcome, AttemptRecord, IssueStatus, RecordedAttempt};
pub use onboard::{infer_gate_commands, onboard_repo, InferredGates};
pub use queue::{
    plan_queue, DeferReason, Deferred, Priority, QueueConfig, QueuePlan, QueuedIssue, RepoBacklog,
};
#[allow(deprecated)]
pub use registry::TwoHarnessMonitor;
pub use registry::{
    AgentRegistry, ClaudeAgentRegistry, HarnessMonitor, HarnessProcessMonitor, HarnessSnapshots,
    Liveness, LivenessSnapshot, RegistrySnapshot,
};
pub use review::reviews_for_issue;
pub use review::{
    decide_merge, record_review, review_pr, run_muse_review, run_review, CodexReviewer, HoldReason,
    MergeDecision, MuseReviewSpec, MuseReviewer, PrReview, RecordedReview, RecordedReviewSummary,
    ReviewOutcome, ReviewRecord, ReviewRefusal, ReviewRequest, ReviewRunner, ReviewSpec,
    ReviewTokenUsage, ReviewVerdict, ReviewerKind, RiskClass, DEFAULT_MAX_UNPRICED_REVIEWS_PER_DAY,
};
pub use review_prompt::ReviewPromptInputs;
pub use run::{
    approved_gate_commands, run_issue, ClaudeDispatcher, DispatchClassification, DispatchSummary,
    Dispatcher, IssueBrief, IssueRun, RunConfig, TerminalReason,
};
pub use supervise::{
    active_redirect, assess_process_health, assess_strategy_health, reconcile, supervise_issue,
    ProcessHealth, ReconcileVerdict, Reconciliation, StrategyHealth, SupervisionAction,
    SupervisionConfig, SupervisionRecord, SupervisionReport,
};
pub use turn_prompt::{PriorAttempt, TurnPromptInputs};
pub use worktree::{ensure_worktree, Worktree};

/// Drawer wing shared by every Autopilot backlog-lineage record. See the
/// module doc's *Wing and room* section for why this is a single constant
/// rather than one wing per repo.
pub const WING: &str = "autopilot";

/// The single drawer room the spec defines for all five lineage kinds.
pub const ROOM: &str = "backlog-lineage";

/// `added_by` recorded on every drawer this module writes, so a
/// `get_drawer`/`search` reader can tell Autopilot's own bookkeeping apart
/// from human- or MCP-client-authored content in the same database.
const ADDED_BY: &str = "autopilot";

/// A GitHub issue, scoped to its repo. Autopilot spans "all write-access
/// repos" (see the spec's Problem section), so an issue number alone is
/// ambiguous — every lineage kind that's keyed per-issue carries the repo
/// alongside it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IssueRef {
    pub repo: String,
    pub number: u64,
}

impl IssueRef {
    pub fn new(repo: impl Into<String>, number: u64) -> Self {
        Self {
            repo: repo.into(),
            number,
        }
    }

    /// Human-readable `repo#number` form, used as the attempt record's
    /// `issue` field (which the spec's shape gives no separate `repo`
    /// sibling to).
    pub fn canonical(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    /// Filesystem/logical-key-safe slug: `repo_slug-number`. Used to build
    /// every per-issue logical key in this module.
    pub(crate) fn slug(&self) -> String {
        format!("{}-{}", repo_slug(&self.repo), self.number)
    }

    /// The knowledge-graph entity name for this issue. Must satisfy
    /// `sanitize::sanitize_name`'s character class so a human can still
    /// `kg_query` it directly (no `:` or `/`), which is why it uses
    /// [`IssueRef::slug`] rather than [`IssueRef::canonical`].
    pub(crate) fn entity_name(&self) -> String {
        format!("issue-{}", self.slug())
    }
}

/// Reduce a repo identifier (e.g. `"owner/repo"`) to characters safe for both
/// a logical key (`sanitize::sanitize_logical_key`'s charset) and a
/// knowledge-graph entity name (`sanitize::sanitize_name`'s, which is
/// stricter — no `:`). Anything outside `[A-Za-z0-9_.-]` becomes `-`.
pub(crate) fn repo_slug(repo: &str) -> String {
    repo.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Minimal validation for a repo identifier. Deliberately permissive on
/// character set (repo strings such as `"owner/repo"` are expected and are
/// never used as a drawer wing/room/logical-key literal directly — only
/// [`repo_slug`]'s output is), but still rejects the empty/oversized/control
/// character cases a malformed caller could otherwise persist.
pub(crate) fn validate_repo(repo: &str) -> Result<(), MemoryError> {
    let trimmed = repo.trim();
    if trimmed.is_empty() {
        return Err(MemoryError::Validation(
            "repo must be a non-empty string".into(),
        ));
    }
    if trimmed.chars().count() > 200 {
        return Err(MemoryError::Validation(
            "repo exceeds maximum length of 200".into(),
        ));
    }
    if trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return Err(MemoryError::Validation(
            "repo contains control characters".into(),
        ));
    }
    Ok(())
}

/// Shared between [`gate_config::propose_gate_config`]'s `Result`-returning
/// storage-boundary check and [`turn_prompt::render`]'s `assert!` — both
/// exist to catch the same "a dispatch needs a real gate to satisfy"
/// invariant, at two different points a caller can violate it, so both
/// quote this one string rather than two independently-maintained literals
/// that could silently drift apart.
pub(crate) const EMPTY_GATE_COMMANDS_MSG: &str =
    "gate_commands must not be empty — a dispatch needs a real gate to satisfy";

/// A zero vector of the bundled embedder's dimensionality. Every Autopilot
/// drawer is written directly against [`Database`], not through the `App`
/// layer that owns a real `Embedder` — these records exist to be found by
/// exact `logical_key`/`id` lookup and knowledge-graph traversal (see the
/// spec's note that semantic search alone can't reliably enumerate an
/// issue's attempts), not by semantic search, so paying to load the
/// embedding model on Autopilot's write path buys nothing today. Re-embedding
/// these drawers for real, if a later rung wants them to also participate in
/// `search`, is a follow-up rather than something this storage layer needs to
/// decide now.
fn zero_embedding() -> Vec<f32> {
    vec![0.0; ironrace_embed::EMBED_DIM]
}

/// The knowledge-graph entity type every per-issue record hangs off.
///
/// One declaration rather than one per record kind: [`lineage`], [`review`]
/// and [`merge`] all resolve the *same* entity, and a module spelling it
/// differently would silently read an empty history.
pub(crate) const ISSUE_ENTITY_TYPE: &str = "issue";

/// The `LIMIT` every issue→record traversal passes to
/// `KnowledgeGraph::query_entity_current_with_predicate`.
///
/// **One number, applied once per record kind.** `has_attempt`, `has_review`
/// and `has_merge` each get their own budget of this size, because the
/// traversals ask SQLite for one predicate at a time.
///
/// That split is load-bearing, not tidiness. The unrestricted
/// `query_entity_current` applies its `LIMIT` across *all* of an entity's
/// edges, newest-first, before any caller can filter — so a PR polled on a
/// hold that never resolves would append `has_merge` edges until every
/// `has_review` edge fell outside the window, and `merge` would then read
/// "this PR was never reviewed" and hold forever. Not an error, a wrong
/// answer. Per-predicate budgets make that failure inexpressible.
///
/// It lived as three separate private constants (`MAX_ATTEMPTS_PER_ISSUE`,
/// `MAX_REVIEWS_PER_ISSUE`, `MAX_MERGES_PER_ISSUE`) that had to be equal by
/// construction and were kept so only by three doc comments pointing at each
/// other. That is a comment, not an invariant; this is the invariant.
///
/// Generous but bounded — see `KnowledgeGraph::query_entity_current`'s own
/// doc on why a cap exists at all (a well-connected hub entity could
/// otherwise dump unbounded rows).
pub(crate) const MAX_ISSUE_EDGES: usize = 10_000;

/// Today's date in UTC, in the `YYYY-MM-DD` spelling
/// [`budget::budget_key`] expects.
///
/// Shared by every module that touches the daily ledger so the ledger key
/// can only ever be spelled one way: an IC dispatch and a reviewer that
/// disagreed about the date format would silently bank into two different
/// drawers and neither ceiling would see the other's spend.
pub(crate) fn today_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

/// The deterministic drawer id for a given logical key, computed exactly the
/// way `mcp__ironmem__add_drawer`/`get_drawer` do it — see
/// [`LOGICAL_KEY_ID_PREFIX`]'s caveat.
fn logical_drawer_id(key: &str) -> String {
    generate_id(&format!("{LOGICAL_KEY_ID_PREFIX}{key}"), WING, ROOM)
}

/// Write (or overwrite) the current drawer for `key` in this module's
/// wing/room. This is the **only** write path in this module that uses a
/// logical key — kinds 2–5 in the module doc call this, kind 1 (attempt
/// lineage) never does.
pub(crate) fn write_current(
    db: &Database,
    key: &str,
    content: &str,
) -> Result<String, MemoryError> {
    db.with_transaction(|tx| write_current_tx(tx, key, content))
}

/// [`write_current`] inside a caller's transaction, for a read-modify-write
/// that must commit as one (see [`Database::with_immediate_transaction`]).
pub(crate) fn write_current_tx(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    content: &str,
) -> Result<String, MemoryError> {
    let id = logical_drawer_id(key);
    let source_file = format!("{LOGICAL_KEY_SOURCE_PREFIX}{key}");
    let embedding = zero_embedding();
    Database::insert_drawer_tx(
        tx,
        &id,
        content,
        &embedding,
        WING,
        ROOM,
        &source_file,
        ADDED_BY,
    )?;
    Database::wal_log_tx(
        tx,
        "autopilot_write_current",
        &serde_json::json!({ "id": &id, "logical_key": key }),
        None,
    )?;
    Ok(id)
}

/// Read the current drawer for `key` in this module's wing/room, if any.
pub(crate) fn read_current(db: &Database, key: &str) -> Result<Option<Drawer>, MemoryError> {
    let id = logical_drawer_id(key);
    db.get_drawer(&id)
}

/// [`read_current`] over a read-only handle (#420).
///
/// Same id, same lookup. It is a separate function rather than a generic one
/// so that `ironmem autopilot status` reads through a [`ReadOnlyDb`]. The
/// connection under that handle is opened `SQLITE_OPEN_READ_ONLY`, and that
/// flag is what refuses a write. The handle's own methods are reads, but it
/// also lends its raw connection, so the type is not the guarantee.
pub(crate) fn read_current_read_only(
    db: &ReadOnlyDb,
    key: &str,
) -> Result<Option<Drawer>, MemoryError> {
    db.get_drawer(&logical_drawer_id(key))
}

/// Fixtures shared by this module's children's unit tests.
#[cfg(test)]
pub(crate) mod testing {
    use crate::db::schema::Database;

    /// A migrated database on disk. `Database::open_read_only` refuses to
    /// create a file, so a test of a read-only read needs a real one.
    ///
    /// The path is spelled as `std::path::absolute` spells it, so a test
    /// that compares it with a path the code made absolute passes under a
    /// `TMPDIR` that holds `//` or `/./`.
    pub(crate) fn on_disk_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = std::path::absolute(dir.path().join("memory.sqlite3")).unwrap();
        let db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        (dir, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pre-Muse public names still resolve, deprecated, to the renamed
    /// items until 0.9.0.
    #[test]
    #[allow(deprecated)]
    fn the_renamed_supervised_cli_items_keep_their_old_names() {
        fn artifacts(a: CodexArtifacts) -> InvocationArtifacts {
            a
        }
        fn recovery(r: codex_dispatch::CodexRecovery) -> InvocationRecovery {
            r
        }
        fn snapshot(s: codex_process::CodexProcessSnapshot) -> process_tree::ProcessSnapshot {
            s
        }
        fn source(s: &mut dyn codex_process::CodexProcessSource) -> process_tree::ProcessSnapshot {
            process_tree::snapshot(s)
        }
        // The old constructor's signature, and a dispatcher like any other.
        let _: fn() -> Result<run::CodexDispatcher, MemoryError> = run::CodexDispatcher::resolve;
        fn dispatcher(d: run::CodexDispatcher) -> Box<dyn run::Dispatcher> {
            Box::new(d)
        }
        let _ = (artifacts, recovery, snapshot, source, dispatcher);
        let _: CodexRecovery = InvocationRecovery::NoPriorInvocation;
        let _: codex_process::UnixCodexProcesses = codex_process::UnixCodexProcesses;
        assert_eq!(
            codex_process::parse_codex_processes("").ok(),
            process_tree::parse_processes("").ok()
        );
    }

    #[test]
    fn repo_slug_replaces_unsafe_characters() {
        assert_eq!(repo_slug("ironrace/ironmem"), "ironrace-ironmem");
        assert_eq!(repo_slug("plain-repo"), "plain-repo");
        assert_eq!(repo_slug("weird repo!!"), "weird-repo--");
    }

    #[test]
    fn issue_ref_slug_and_entity_name_avoid_reserved_characters() {
        let issue = IssueRef::new("ironrace/ironmem", 283);
        assert_eq!(issue.slug(), "ironrace-ironmem-283");
        assert_eq!(issue.entity_name(), "issue-ironrace-ironmem-283");
        assert_eq!(issue.canonical(), "ironrace/ironmem#283");
        // No `/`, `#`, or `:` — safe for both sanitize_name and
        // sanitize_logical_key's character classes.
        assert!(!issue.slug().contains('/'));
        assert!(!issue.entity_name().contains('/'));
        assert!(!issue.entity_name().contains(':'));
    }

    #[test]
    fn validate_repo_rejects_empty_and_control_characters() {
        assert!(validate_repo("").is_err());
        assert!(validate_repo("   ").is_err());
        assert!(validate_repo("owner/repo\u{0}").is_err());
        assert!(validate_repo("owner/repo").is_ok());
    }

    #[test]
    fn write_current_is_idempotent_on_the_computed_id() {
        let db = Database::open_in_memory().unwrap();
        let id_first = write_current(&db, "test-key", "v1").unwrap();
        let id_second = write_current(&db, "test-key", "v2").unwrap();
        assert_eq!(
            id_first, id_second,
            "same logical key must resolve to the same drawer id"
        );
        let drawer = db.get_drawer(&id_second).unwrap().unwrap();
        assert_eq!(drawer.content, "v2");
    }

    #[test]
    fn logical_key_prefixes_are_imported_from_the_shared_mcp_add_drawer_scheme() {
        // `LOGICAL_KEY_ID_PREFIX`/`LOGICAL_KEY_SOURCE_PREFIX` are `use`d from
        // `crate::mcp::tools` (see the import above), not duplicated as
        // separate literals — so this pins today's actual values rather than
        // asserting a local copy stayed in sync with itself. If
        // `mcp/tools/drawers.rs` ever changes either value, this fails here
        // instead of the two write paths silently diverging onto different
        // drawer ids for the same logical key.
        assert_eq!(LOGICAL_KEY_ID_PREFIX, "logical-key:");
        assert_eq!(LOGICAL_KEY_SOURCE_PREFIX, "logical:");
    }

    #[test]
    fn generate_id_never_reuses_an_id_for_distinct_content() {
        // The primitive `lineage::record_attempt` builds its append-only
        // write path on: distinct content must hash to distinct ids within
        // the same wing/room.
        let id_a = generate_id("content a", WING, ROOM);
        let id_b = generate_id("content b", WING, ROOM);
        assert_ne!(id_a, id_b);
    }
}

#[cfg(test)]
mod assessment_tests;
