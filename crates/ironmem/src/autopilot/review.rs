//! The Reviewer — build-ladder rung 5.
//!
//! Implements the spec's *Roles* entry: "a short-lived, fresh-context,
//! read-only agent the Lead dispatches once an IC's PR is open. It performs
//! **both** merge-time jobs: re-classify the diff's risk, and review the diff
//! for correctness/security, returning `PASS` or `NEEDS CHANGES`. The
//! original routing sent a Claude IC to **Codex** for cross-model review.
//! Not a tier — it supervises nothing and holds no state."
//!
//! The separate [`structured`] slots are offline until the coordinator (#462).
//!
//! # Which harness runs it
//!
//! **Selectable, `--reviewer muse|codex|codex-github`, defaulting to Muse since
//! 2026-09-15**, when the Codex subscription the spec's routing assumed
//! ended — Codex is kept, not retired; see [`MuseReviewer`],
//! [`build_muse_argv`] and [`parse_muse_terminal`]. Implementation and review
//! harnesses are now selected independently. Local reviewer paths preserve the
//! enforceable property — fresh invocation, no implementation session state,
//! and separate accounting — but a harness name is not proof of the
//! underlying model family, and Codex reviewing a Codex implementation is not
//! cross-model by construction. [`CodexReviewer`] remains available to anyone
//! with `codex` on `PATH`, and everything below that says "Codex" is about
//! that path. [`ReviewerKind`] carries the table of what each one guarantees,
//! because they do not guarantee the same things. The hosted GitHub reviewer
//! provides no risk class or fresh-session guarantee and always holds for a human.
//!
//! One guarantee does **not** survive it: `codex exec --output-schema` forced
//! the verdict's shape, and `muse exec` has no equivalent, so the shape is
//! stated in the prompt ([`super::review_prompt`]) and
//! [`parse_review_message`] refuses anything else. Fail-closed either way — a
//! non-conforming reply is [`HoldReason::NoVerdict`], not a guess.
//!
//! This module builds that invocation, runs it, parses its verdict, banks its
//! spend, records it to lineage, and computes the **merge decision**. It does
//! not *execute* a merge: `gh pr merge`, label flips, and the human
//! notification are rung 6's, and the spec makes merge authority the Lead's
//! alone. Rung 5 answers "may this merge?"; rung 6 acts on the answer.
//!
//! # Fail closed, in one function
//!
//! Four separate rows of the spec's error table all end at "no merge", and
//! [`decide_merge`] is the single place they are enforced:
//!
//! | Spec row | Enforced by |
//! |---|---|
//! | "Reviewer itself fails to run → treated as NOT reviewed. Infrastructure failure never becomes implicit approval." | [`HoldReason::ReviewerDidNotRun`] |
//! | "Reviewer uncertain, or returns NEEDS CHANGES" | [`HoldReason::NeedsChanges`] (the prompt routes uncertainty here — see [`super::review_prompt`]) |
//! | "Everything touching logic, protocol, security, or public API opens a PR and waits for a human regardless of reviewer verdict." | [`HoldReason::HighRiskClass`] |
//! | "Diff's risk class ≠ dispatch-time class → Fail closed. Never merge on the stale class." | [`HoldReason::ClassMismatch`] |
//!
//! [`MergeDecision::EligibleForMerge`] is reachable only by falling through
//! every one of them, so a new hazard is added by inserting a guard rather
//! than by remembering to check something at each call site.
//!
//! # Two asymmetries with the IC dispatch primitive
//!
//! Rung 2's [`super::dispatch`] and this module both spawn a headless agent
//! and parse a schema-forced verdict, but the harnesses differ in two ways
//! that are easy to get backwards:
//!
//! 1. **Claude wants the schema inline; Codex wants a file path.** Rung 0
//!    measured `claude --json-schema <path>` failing with "not valid JSON",
//!    which is why [`super::dispatch::IC_VERDICT_JSON_SCHEMA`] is passed as a
//!    literal. `codex exec --output-schema` documents the exact opposite:
//!    "Path to a JSON Schema file". [`run_review`] therefore writes
//!    [`REVIEW_VERDICT_JSON_SCHEMA`] to a scratch file. Same guarantee, two
//!    opposite spellings — see [`build_argv`].
//! 2. **Codex reports no dollar figure.** `claude --output-format json`
//!    returns `total_cost_usd`, which is what makes rung 4's budget
//!    *pre-authorization* exact. `codex exec --json` emits token counts and
//!    no price, and `codex exec` has no `--max-budget-usd` equivalent at all.
//!    See *Reviewer spend is unpriced* below.
//!
//! # Reviewer spend is unpriced, and that is recorded rather than hidden
//!
//! The spec's authoritative meter is "the sum of `total_cost_usd` across IC
//! **and Reviewer** invocations". For a Codex reviewer that sum is not
//! available, and the tempting move — bank `0.0` — would make the ledger
//! quietly wrong in the one direction that matters, exactly the failure the
//! spec's *Budget accounting* section rejects transcript ingestion for
//! ("best-effort by design ... silently under-counts").
//!
//! So: [`ReviewOutcome::total_cost_usd`] is an `Option`, `None` means
//! *unknown, not free*, and [`super::budget::record_unpriced_review`]
//! increments a distinct `unpriced_review_count` on the day's ledger. A
//! reader of that drawer sees a total that is explicitly a floor (any
//! unpriced counter non-zero). Reviews have their own counter so they
//! cannot consume the IC dispatch headroom
//! (`max_unpriced_dispatches_per_day`) — the same split rung 9 gave the
//! advisor.
//!
//! Two consequences are accepted deliberately for rung 5, both worth
//! revisiting when rung 6 gives the Lead real merge authority:
//!
//! - **The reviewer is bounded by invocation count, not by dollars.** This
//!   is not a stylistic choice. A dollar ceiling is *inert* against an
//!   unpriced invocation: it never moves `total_cost_usd`, so a
//!   reviewer-only workload runs forever under a daily budget it can never
//!   reach. (Rung 5's end-to-end smoke test caught exactly this — six
//!   reviews ran, the ledger read `$0.00`, and a `--daily-budget-usd 0.01`
//!   refusal never fired.) So [`review_pr`] checks two ceilings: the day's
//!   priced spend, and [`ReviewRequest::max_unpriced_reviews_per_day`].
//!   Spend that cannot be measured in dollars has to be bounded in
//!   invocations, or it is not bounded at all.
//! - **Pre-authorization is still weaker than the IC's**, even with that
//!   bound. `codex exec` exposes no per-invocation ceiling, so an individual
//!   review's cost is unbounded — rung 4 could promise the day's total was
//!   bounded *by construction*, and this cannot. What it can promise is that
//!   the *number* of unbounded invocations is capped.
//! - **Token usage is captured, price is not.** [`ReviewTokenUsage`] is
//!   persisted with the review record so a later rung can price it
//!   retroactively without re-running anything — at which point the dollar
//!   ceiling starts working and the count becomes a backstop rather than the
//!   only bound.

use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db::knowledge_graph::KnowledgeGraph;
use crate::db::schema::Database;
use crate::error::MemoryError;

use super::lineage::MAX_LINEAGE_FIELD_CHARS;
use super::scrub::scrub_and_bound;
use super::{
    validate_repo, zero_embedding, IssueRef, ADDED_BY, ISSUE_ENTITY_TYPE, MAX_ISSUE_EDGES, ROOM,
    WING,
};

pub mod github;
pub mod round;
pub mod structured;

/// The schema forced onto every Reviewer invocation via `--output-schema`.
///
/// Mirrors [`super::dispatch::IC_VERDICT_JSON_SCHEMA`]'s role — without it,
/// rung 0 measured that a result carries no verdict field the caller can
/// trust — but adds `risk_class`, because the spec gives the Reviewer two
/// jobs and a merge decision needs both answers. `additionalProperties:
/// false` and every field `required`, so a partial answer is a parse
/// failure (→ [`HoldReason::NoVerdict`]) rather than a half-trusted one.
///
/// **Passed to Codex as a file path, not inline** — the opposite of the IC
/// schema. See the module doc's *Two asymmetries*.
///
/// `follow_up` (#403) is the reviewer's non-blocking findings: the ones that
/// did not change the verdict. It is accepted in every round, though only
/// the later-round prompt asks for it — the first round's prompt is
/// unchanged by #403. Codex applies this schema in strict mode,
/// which wants every property in `required`, so it is required and typed
/// `["string","null"]` — "none" is `null`, not an absent key. A Muse reply
/// that omits it still parses: [`parse_review_message`] defaults it.
pub const REVIEW_VERDICT_JSON_SCHEMA: &str = r#"{"type":"object","properties":{"verdict":{"type":"string","enum":["pass","needs_changes"]},"risk_class":{"type":"string","enum":["documentation","dependency_bump","mechanical_rename","test_only","logic","protocol","security","public_api"]},"reason":{"type":"string"},"follow_up":{"type":["string","null"]}},"required":["verdict","risk_class","reason","follow_up"],"additionalProperties":false}"#;

/// How many *unpriced* reviewer invocations may run in one day before
/// [`review_pr`] refuses.
///
/// **No spec basis** — documented here as an operator-tunable placeholder, in
/// the same spirit as rung 4's `DEFAULT_N_TURNS`/`DEFAULT_ATTEMPT_CAP`. It is
/// the *only* bound on reviewer spend that actually holds today (see
/// [`ReviewRefusal::UnpricedReviewCapReached`]), so it is set at roughly twice
/// the number of IC dispatches rung 4's own defaults allow in a day
/// (`daily_budget_usd / max_budget_usd` = 10): a reviewer runs about once per
/// PR, and a PR can be reviewed more than once when the first pass returns
/// NEEDS CHANGES.
pub const DEFAULT_MAX_UNPRICED_REVIEWS_PER_DAY: u32 = 20;

/// The eight risk classes the spec's *Who classifies, and when* section
/// names, in two groups.
///
/// The split is the spec's, verbatim: "Low-risk classes eligible for
/// auto-merge on green *and* reviewer PASS: documentation, dependency bumps,
/// mechanical renames, test-only changes. Everything touching logic,
/// protocol, security, or public API opens a PR and waits for a human
/// regardless of reviewer verdict."
///
/// Do not put `#[serde(skip*)]` on a variant: the router-envelope test
/// (`crates/ironmem/tests/autopilot_router_envelope.rs`) lists the variants
/// through the derive, which leaves a skipped variant out, so a skipped class
/// would slip past it. Do not put `#[serde(other)]` on one either, for a
/// different reason: the derive keeps an `other` variant in its list, but
/// that variant would silently absorb an unknown class in a stored review
/// record (`risk_class: Option<RiskClass>` is deserialized when a recorded
/// review is read back), turning a class this build does not know into one it
/// does instead of failing to parse. That test refuses both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    Documentation,
    DependencyBump,
    MechanicalRename,
    TestOnly,
    Logic,
    Protocol,
    Security,
    PublicApi,
}

impl RiskClass {
    /// Whether this class is eligible for auto-merge at all (given a PASS and
    /// a matching dispatch-time class).
    ///
    /// Written as an exhaustive `match` with no wildcard arm on purpose: a
    /// ninth class added later must be classified deliberately at this line
    /// rather than defaulting into either group by omission. Defaulting the
    /// wrong way here ships unreviewed code.
    ///
    /// The router-envelope integration test
    /// (`crates/ironmem/tests/autopilot_router_envelope.rs`) calls this on
    /// every variant and checks the `/evaluate-issue` router text against the
    /// result. It sees the library as built for integration tests, without
    /// `cfg(test)`, as the binary does; only logic gated on
    /// `cfg(debug_assertions)` (on in the test profile, off in release) could
    /// still make the release binary differ from what it checked, so keep
    /// such gates out of this function.
    pub fn is_low_risk(self) -> bool {
        match self {
            RiskClass::Documentation
            | RiskClass::DependencyBump
            | RiskClass::MechanicalRename
            | RiskClass::TestOnly => true,
            RiskClass::Logic | RiskClass::Protocol | RiskClass::Security | RiskClass::PublicApi => {
                false
            }
        }
    }

    /// The schema's own lowercase spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            RiskClass::Documentation => "documentation",
            RiskClass::DependencyBump => "dependency_bump",
            RiskClass::MechanicalRename => "mechanical_rename",
            RiskClass::TestOnly => "test_only",
            RiskClass::Logic => "logic",
            RiskClass::Protocol => "protocol",
            RiskClass::Security => "security",
            RiskClass::PublicApi => "public_api",
        }
    }

    /// Parse one of the schema's enum values.
    ///
    /// Deliberately exact-match and case-sensitive: this parses two very
    /// different things — the Reviewer's schema-constrained answer (which is
    /// already restricted to these spellings) and the Lead's free-form
    /// `--class` string (which is not). For the latter, an unrecognized
    /// value must land at [`HoldReason::ClassMismatch`], and normalizing
    /// near-misses would quietly turn a typo into an auto-merge.
    pub fn from_schema_str(s: &str) -> Option<Self> {
        match s {
            "documentation" => Some(RiskClass::Documentation),
            "dependency_bump" => Some(RiskClass::DependencyBump),
            "mechanical_rename" => Some(RiskClass::MechanicalRename),
            "test_only" => Some(RiskClass::TestOnly),
            "logic" => Some(RiskClass::Logic),
            "protocol" => Some(RiskClass::Protocol),
            "security" => Some(RiskClass::Security),
            "public_api" => Some(RiskClass::PublicApi),
            _ => None,
        }
    }
}

/// The Reviewer's review verdict — the spec's `PASS` / `NEEDS CHANGES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Pass,
    NeedsChanges,
}

impl ReviewVerdict {
    fn from_schema_str(s: &str) -> Option<Self> {
        match s {
            "pass" => Some(ReviewVerdict::Pass),
            "needs_changes" => Some(ReviewVerdict::NeedsChanges),
            _ => None,
        }
    }
}

/// Everything [`build_argv`] needs to construct one Reviewer invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewSpec {
    /// `-m`. `None` leaves Codex on its configured default rather than
    /// pinning a model this repo has no measurement for — the spec's *Model
    /// routing* table says only "Codex", naming no specific model.
    pub model: Option<String>,
    /// The rendered prompt from [`super::review_prompt::render`].
    pub prompt: String,
    /// Where [`run_review`] wrote [`REVIEW_VERDICT_JSON_SCHEMA`], for
    /// `--output-schema`.
    pub schema_path: PathBuf,
    /// Where Codex should write the agent's final message, for `-o`. Read
    /// back by [`parse_review_message`].
    pub last_message_path: PathBuf,
}

/// Build the argv passed to the `codex` binary for one review. Pure and
/// unit-testable without spawning a process, mirroring
/// [`super::dispatch::build_argv`].
///
/// Every flag here is load-bearing:
///
/// - `exec` — the non-interactive form. The bare `codex` entry point forwards
///   to the interactive CLI, which would hang headless.
/// - `-s read-only` — the spec's "read-only" is a sandbox property here, not
///   just a prompt instruction. This is the flag that makes it true.
/// - `--ephemeral` — "holds no state", enforced: no session file is
///   persisted for a role that has nothing to resume.
/// - `--json` — JSONL events on stdout, which is where the token counts come
///   from ([`parse_codex_token_usage`]).
/// - `--output-schema` / `-o` — the verdict guard: a schema-constrained final
///   message, written where it can be read back deterministically instead of
///   scraped out of the event stream.
/// - `-C` — the working root. The reviewer reads a checkout it does not own.
///
/// There is deliberately no `--name`: `codex exec` has no such flag, and
/// unlike an IC (which rung 2 gave a deterministic address for `ListAgents`
/// and the abort path) a reviewer is short-lived, holds no state, and is
/// never messaged, so there is nothing to address.
pub fn build_argv(spec: &ReviewSpec, repo_dir: &Path) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "-s".to_string(),
        "read-only".to_string(),
        "--ephemeral".to_string(),
        "--json".to_string(),
        "--output-schema".to_string(),
        spec.schema_path.to_string_lossy().to_string(),
        "-o".to_string(),
        spec.last_message_path.to_string_lossy().to_string(),
        "-C".to_string(),
        repo_dir.to_string_lossy().to_string(),
    ];
    if let Some(model) = &spec.model {
        args.push("-m".to_string());
        args.push(model.clone());
    }
    // The prompt is read from stdin (`-`, codex-cli 0.163, measured), never
    // passed as an argument: an argument is visible to every user in `ps`,
    // and the prompt quotes the issue, the diff and the gate output.
    // [`run_review_bounded`] writes `spec.prompt` to a private file and makes
    // it the reviewer's stdin. `-` is the trailing positional, after every
    // flag and its value.
    args.push("-".to_string());
    args
}

/// Cumulative token usage for one review, as reported by Codex.
///
/// Not a price. See the module doc's *Reviewer spend is unpriced*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewTokenUsage {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
}

/// One review's outcome: the verdict, the class, and whatever accounting the
/// harness was able to give.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewOutcome {
    /// `None` when the final message was absent, unparseable, or carried a
    /// value outside the schema's enum — never silently a pass.
    pub verdict: Option<ReviewVerdict>,
    /// `None` on the same conditions as `verdict`.
    pub risk_class: Option<RiskClass>,
    pub reason: Option<String>,
    /// Non-blocking findings that did not change the verdict (#403), from
    /// any round. [`super::advance`] posts a judged review's non-empty one
    /// on the PR as a single comment. [`parse_review_message`] reads an
    /// empty or blank one as `None`.
    pub follow_up: Option<String>,
    /// `None` for a Codex reviewer, which reports no dollar figure. **Not
    /// zero** — see the module doc.
    pub total_cost_usd: Option<f64>,
    /// `None` when the event stream carried no token accounting at all.
    pub token_usage: Option<ReviewTokenUsage>,
    /// True only when the review reached its wall-clock limit.
    pub timed_out: bool,
    /// Whether the reviewer process itself exited zero.
    pub process_success: bool,
}

impl ReviewOutcome {
    /// The outcome of a reviewer that never produced anything usable —
    /// the spec's "Reviewer itself fails to run ... treated as NOT
    /// reviewed".
    ///
    /// Exists as a named constructor so a caller handling a spawn error has
    /// an obvious, correct value to record and route through
    /// [`decide_merge`], rather than assembling one field-by-field and
    /// getting `process_success` backwards.
    pub fn did_not_run() -> Self {
        Self {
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
}

/// The verdict object the schema forces, as parsed from the final message.
#[derive(Debug, Clone, Deserialize)]
struct RawReviewMessage {
    #[serde(default)]
    verdict: Option<String>,
    #[serde(default)]
    risk_class: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    /// Absent and `null` both read as `None`; any other non-string value
    /// fails the whole parse, which is no verdict.
    #[serde(default)]
    follow_up: Option<String>,
}

/// What [`parse_review_message`] read out of a final message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedReview {
    pub verdict: Option<ReviewVerdict>,
    pub risk_class: Option<RiskClass>,
    pub reason: Option<String>,
    /// `None` when the reply had no `follow_up`, a `null` one, or one that
    /// was empty or only whitespace.
    pub follow_up: Option<String>,
}

/// Parse the Reviewer's final message into a verdict, class, reason and
/// follow-up.
///
/// Tolerates surrounding whitespace and a markdown code fence, because those
/// are formatting noise around an otherwise-conforming answer. It tolerates
/// **nothing else**: a message that is prose, truncated, or carries a value
/// outside the schema's enums yields no verdict or no class (a message that
/// is not the expected JSON yields [`ParsedReview::default`]), which
/// [`decide_merge`] turns into [`HoldReason::NoVerdict`]. There is
/// deliberately no path that infers a verdict from prose — that would
/// reintroduce exactly the guess the `--output-schema` flag exists to
/// eliminate.
pub fn parse_review_message(message: &str) -> ParsedReview {
    let trimmed = strip_code_fence(message.trim());
    let Ok(raw) = serde_json::from_str::<RawReviewMessage>(trimmed) else {
        return ParsedReview::default();
    };
    let verdict = raw
        .verdict
        .as_deref()
        .and_then(ReviewVerdict::from_schema_str);
    let risk_class = raw
        .risk_class
        .as_deref()
        .and_then(RiskClass::from_schema_str);
    ParsedReview {
        verdict,
        risk_class,
        reason: raw.reason,
        follow_up: raw.follow_up.filter(|text| !text.trim().is_empty()),
    }
}

/// Strip a single ```/```json fence wrapping the whole message, if present.
fn strip_code_fence(s: &str) -> &str {
    let Some(rest) = s.strip_prefix("```") else {
        return s;
    };
    // Drop the optional language tag on the opening fence line.
    let after_tag = match rest.find('\n') {
        Some(idx) => &rest[idx + 1..],
        None => return s,
    };
    match after_tag.rfind("```") {
        Some(idx) => after_tag[..idx].trim(),
        None => s,
    }
}

/// Extract cumulative token usage from a `codex exec --json` event stream.
///
/// Returns the **last** usage object seen, which is the cumulative total for
/// the session (matching `metrics::transcript`'s Codex rollout parser).
///
/// # Why this searches by shape rather than by a fixed path
///
/// The exact event envelope `codex exec --json` emits was **not verified
/// against a live run** in rung 5 — running Codex costs money, and rung 4's
/// lesson on that is explicit. What is known from this repo's own Codex
/// rollout parser is the inner shape: an object carrying
/// `total_token_usage: {input_tokens, cached_input_tokens, output_tokens}`.
/// So this walks each JSON line looking for that object anywhere in the tree
/// rather than asserting a path (`event_msg.payload.info....`) that a version
/// bump could move.
///
/// Absence yields `None` — *unknown*, never zero. A caller must not read a
/// missing count as a free review; [`review_pr`] records it as unpriced
/// either way.
pub fn parse_codex_token_usage(stdout: &str) -> Option<ReviewTokenUsage> {
    let mut last = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Non-JSON lines are tolerated individually: a Codex stream can carry
        // plain diagnostics alongside its events, and one of them must not
        // discard the accounting from the rest.
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(usage) = find_total_token_usage(&value) {
            last = Some(usage);
        }
    }
    last
}

fn find_total_token_usage(value: &serde_json::Value) -> Option<ReviewTokenUsage> {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(usage) = map.get("total_token_usage") {
                let g = |k: &str| usage.get(k).and_then(|v| v.as_i64());
                // Require the field to actually be present and numeric.
                // Defaulting a missing component to 0 would silently report a
                // partial count as a complete one.
                if let (Some(input), Some(cached), Some(output)) = (
                    g("input_tokens"),
                    g("cached_input_tokens"),
                    g("output_tokens"),
                ) {
                    return Some(ReviewTokenUsage {
                        input_tokens: input,
                        cached_input_tokens: cached,
                        output_tokens: output,
                    });
                }
            }
            map.values().find_map(find_total_token_usage)
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_total_token_usage),
        _ => None,
    }
}

/// Locate the `codex` binary on `PATH`, reusing `launcher`'s own binary
/// validation — the spec's *Reuse* section: "this is what makes a Codex
/// reviewer nearly free".
pub fn resolve_codex_binary() -> Result<PathBuf, MemoryError> {
    reviewer_binary_in(
        crate::launcher::Harness::Codex,
        &std::env::var_os("PATH").unwrap_or_default(),
    )
}

/// Resolve `muse` on `PATH`, through the harness registry rather than a
/// literal — the registry is the single place a harness's binary name lives.
pub fn resolve_muse_binary() -> Result<PathBuf, MemoryError> {
    reviewer_binary_in(
        crate::launcher::Harness::Muse,
        &std::env::var_os("PATH").unwrap_or_default(),
    )
}

/// `harness`'s binary on `path_var`, skipping relative entries: a review
/// runs in the PR's checkout, where a relative entry such as `.` would reach
/// a file in the repository under review.
fn reviewer_binary_in(
    harness: crate::launcher::Harness,
    path_var: &std::ffi::OsStr,
) -> Result<PathBuf, MemoryError> {
    crate::launcher::find_launcher(harness.binary(), path_var)
}

/// Write `bytes` to a new file at `path` readable by its owner only.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// Private per-review files and, for structured slots, isolated homes and
/// workspace. Removed on drop.
///
/// Hand-rolled rather than `tempfile::TempDir` because `tempfile` is a
/// dev-dependency here (see `Cargo.toml`'s note on keeping it out of release
/// builds), and pulling it into `[dependencies]` for scratch storage would change
/// what every release build compiles.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn create() -> Result<Self, MemoryError> {
        let path = std::env::temp_dir().join(format!("ironmem-review-{}", uuid::Uuid::new_v4()));
        // Owner-only: the files inside hold the issue text and the diff.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|e| {
                    MemoryError::Config(format!(
                        "cannot create reviewer scratch dir {}: {e}",
                        path.display()
                    ))
                })?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&path).map_err(|e| {
            MemoryError::Config(format!(
                "cannot create reviewer scratch dir {}: {e}",
                path.display()
            ))
        })?;
        Ok(Self { path })
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // Best-effort: a leftover scratch dir in the system temp dir is
        // harmless, and failing a completed review over cleanup would be
        // worse than leaking it.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Wall-clock bound on one review.
///
/// Rung 5 shipped the reviewer unbounded, which was survivable while
/// `autopilot review` was a command a human typed and could interrupt. Rung
/// 10 runs it from `autopilot advance`, unattended, so a wedged `codex` stops
/// every *other* issue's advance behind it — the shape rung 9's review found
/// in the advisor, in the module that had the same excuse.
///
/// **Lesson 26 for the fifth time on this ladder** (rungs 4→5, 5→7, 7→9, and
/// now 5→10): when a rung makes an existing subprocess run unattended, it
/// inherits the earlier bound, it does not re-earn the omission.
///
/// A fixed constant rather than a per-repo value, unlike
/// [`super::gate_config::GateConfig::wall_clock_timeout_secs`]: a review
/// reads a diff and runs no gate suite, so it does not scale with the repo's
/// tests. Twenty minutes is generous for a read-only agent on a large diff
/// and still finite.
pub const REVIEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1_200);

/// How often [`run_review_bounded`] checks whether the reviewer has exited.
const REVIEW_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Run one review: write the schema, spawn `bin` with [`build_argv`]'s argv
/// in `repo_dir`, capture stdout, and read the verdict back out of the
/// last-message file.
///
/// Bounded at [`REVIEW_TIMEOUT`]. See [`run_review_bounded`] for the bound
/// itself and for what a timeout is reported as.
///
/// # Error contract
///
/// Mirrors [`super::run::Dispatcher`]'s: a failure to **start** the process is
/// [`MemoryError::NotFound`]; everything else is a different variant. A
/// process that ran but produced no usable verdict is **not** an error — it
/// returns an outcome with `verdict: None`, which [`decide_merge`] holds on.
/// That distinction matters because a spawn failure and an unparseable
/// verdict warrant different operator responses, and collapsing both into
/// `Err` would lose the accounting (token usage) from the second.
pub fn run_review(
    bin: &Path,
    repo_dir: &Path,
    model: Option<String>,
    prompt: String,
) -> Result<ReviewOutcome, MemoryError> {
    run_review_bounded(bin, repo_dir, model, prompt, REVIEW_TIMEOUT)
}

/// What one bounded reviewer invocation produced, before any harness decides
/// what it means.
///
/// Split out because the spawn, the two drain threads and the bound are the
/// same work whichever reviewer runs — only the argv that goes in and the
/// meaning read out of stdout differ. Keeping one copy keeps the reasoning in
/// the comments below true of every reviewer rather than of whichever one was
/// written first.
struct BoundedRun {
    /// stdout, empty after a forced stop (see the join note below).
    stdout: Vec<u8>,
    timed_out: bool,
    status: std::io::Result<ExitStatus>,
}

/// Spawn `bin` with `args` in `repo_dir`, drain both pipes, and reap it if it
/// outlives `timeout`.
fn spawn_bounded(
    bin: &Path,
    args: &[String],
    repo_dir: &Path,
    timeout: std::time::Duration,
    stdin: Option<std::fs::File>,
) -> Result<BoundedRun, MemoryError> {
    let mut command = std::process::Command::new(bin);
    // The reviewer judges a local diff; it never needs the controller's
    // GitHub token or SSH agent, and a prompt-injected reviewer must not
    // inherit them. Its own harness credentials (config files, API keys)
    // are untouched.
    command
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("SSH_AUTH_SOCK");
    command
        .args(args)
        .current_dir(repo_dir)
        // A file, or nulled explicitly. `spawn` inherits all three streams
        // where the `output` call this replaced nulled stdin for you, and
        // inheriting it hands the reviewer the caller's stdin — a TTY under
        // an interactive `autopilot review` — so a reviewer that reads it
        // blocks until the bound fires. That is the wedge the bound exists to
        // prevent, made likelier by the bound that prevents it. A file ends,
        // so it cannot wedge.
        .stdin(match stdin {
            Some(file) => std::process::Stdio::from(file),
            None => std::process::Stdio::null(),
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    spawn_configured_bounded(command, timeout)
}

fn spawn_configured_bounded(
    command: std::process::Command,
    timeout: std::time::Duration,
) -> Result<BoundedRun, MemoryError> {
    spawn_with_stdout_limit(command, u64::MAX, timeout)
}

/// Capture at most max_bytes. Truncation is silent and the child can exit
/// with a broken pipe. Pass ceiling + 1 and check length before exit status.
fn spawn_with_stdout_limit(
    mut command: std::process::Command,
    max_bytes: u64,
    timeout: std::time::Duration,
) -> Result<BoundedRun, MemoryError> {
    // Its own process group, so the bound reaps what the reviewer *started*.
    // Live reviewers can start commands. Structured slots also use this
    // helper even when their tools are disabled.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    // Same `ETXTBSY` retry the IC dispatch uses, and for the same reason: this
    // process spawns from several threads, and a reviewer binary an installer
    // or updater wrote moments ago is briefly unexecutable through no fault of
    // the launch.
    let mut child = super::dispatch::retry_on_etxtbsy(|| command.spawn())
        .map_err(|e| MemoryError::NotFound(format!("failed to launch reviewer: {e}")))?;

    // Drain both pipes on their own threads for the whole life of the
    // process. `--json` makes the reviewer's stdout a JSONL event stream that
    // routinely exceeds the OS pipe buffer, so reading it only after exit
    // would deadlock, and the bound would then kill a healthy review and
    // report it as timed out. Rung 7's finding, carried over rather than
    // rediscovered.
    let stdout_drain = super::dispatch::drain(
        child
            .stdout
            .take()
            .map(|pipe| std::io::Read::take(pipe, max_bytes)),
    );
    let stderr_drain = super::dispatch::drain(child.stderr.take());

    let (timed_out, mut status) = wait_for_reviewer(&mut child, timeout, Child::try_wait);
    // Skip joins after a forced stop: the drain threads block on pipes whose
    // writer was just killed, and while that normally ends them immediately,
    // an orphaned grandchild holding the write end would make the join hang
    // for as long as *it* lives — reintroducing, after the kill, the
    // unbounded wait the kill just ended.
    //
    // **The exit path's join is not bounded, and that is a residual, not a
    // guarantee.** A grandchild that outlives a cleanly-exiting reviewer and
    // holds the pipe's write end blocks this join for as long as it lives.
    // The bound above does not cover it. Unchanged from the `Command::output`
    // this replaced — which reads both pipes to EOF and blocks in exactly the
    // same case — and the same shape as rung 7's `run_dispatch_bounded`, so
    // it is stated here rather than quietly inherited.
    // stderr is drained but not read, exactly as the unbounded path left it:
    // every fact a caller reads out of this run comes from stdout's event
    // stream (or, on the Codex path, the last-message file it names). Draining
    // it is not optional even so — an undrained pipe is what deadlocks the
    // process the bound is timing.
    let stdout = if timed_out || status.is_err() {
        Vec::new()
    } else {
        let _ = stderr_drain.join();
        // Output cut short is never read as the whole review: the run is
        // reported as one whose exit cannot be trusted, which is no success.
        match super::dispatch::drained(stdout_drain) {
            Ok(stdout) => stdout,
            Err(e) => {
                status = Err(std::io::Error::other(format!(
                    "the reviewer's output could not be read: {e}"
                )));
                Vec::new()
            }
        }
    };

    Ok(BoundedRun {
        stdout,
        timed_out,
        status,
    })
}

/// Both a missed deadline and a failed poll require cleanup. Only the
/// deadline counts as a timeout, even if reaping later yields an exit code.
fn wait_for_reviewer(
    child: &mut Child,
    timeout: std::time::Duration,
    mut try_wait: impl FnMut(&mut Child) -> std::io::Result<Option<ExitStatus>>,
) -> (bool, std::io::Result<ExitStatus>) {
    let started = std::time::Instant::now();
    let wait_error = loop {
        match try_wait(child) {
            Ok(Some(status)) => return (false, Ok(status)),
            Err(error) => break Some(error),
            Ok(None) if started.elapsed() >= timeout => break None,
            Ok(None) => std::thread::sleep(REVIEW_POLL_INTERVAL),
        }
    };
    super::dispatch::kill_process_group(child);
    let status = child.wait();
    match wait_error {
        Some(error) => (false, Err(error)),
        None => (true, status),
    }
}

/// [`run_review`] with an explicit bound, so the bound is testable against a
/// stub binary without waiting [`REVIEW_TIMEOUT`].
///
/// A timeout is **a review that ran**, not one that failed to launch:
/// `process_success` is false, which [`review_pr`] routes to
/// [`HoldReason::ReviewerDidNotRun`] and `decide_merge` holds on, and the
/// invocation still counts against the day's unpriced-review ceiling. A
/// wedged reviewer that banked nothing would be retried every pass forever —
/// rung 9's lesson 41, which is about exactly this: the failure outcomes need
/// the same accounting the success one gets.
pub fn run_review_bounded(
    bin: &Path,
    repo_dir: &Path,
    model: Option<String>,
    prompt: String,
    timeout: std::time::Duration,
) -> Result<ReviewOutcome, MemoryError> {
    let scratch = ScratchDir::create()?;
    let schema_path = scratch.path.join("verdict-schema.json");
    let last_message_path = scratch.path.join("last-message.txt");
    std::fs::write(&schema_path, REVIEW_VERDICT_JSON_SCHEMA).map_err(|e| {
        MemoryError::Config(format!(
            "cannot write reviewer schema to {}: {e}",
            schema_path.display()
        ))
    })?;

    // Owner-only: it holds the issue and the diff, and stays out of `ps`.
    let prompt_path = scratch.path.join("review-prompt.txt");
    write_private(&prompt_path, prompt.as_bytes()).map_err(|e| {
        MemoryError::Config(format!(
            "cannot write reviewer prompt to {}: {e}",
            prompt_path.display()
        ))
    })?;
    let spec = ReviewSpec {
        model,
        prompt,
        schema_path,
        last_message_path: last_message_path.clone(),
    };
    let args = build_argv(&spec, repo_dir);
    let stdin = std::fs::File::open(&prompt_path).map_err(|e| {
        MemoryError::Config(format!(
            "cannot open reviewer prompt {}: {e}",
            prompt_path.display()
        ))
    })?;
    let run = spawn_bounded(bin, &args, repo_dir, timeout, Some(stdin))?;

    let stdout = String::from_utf8_lossy(&run.stdout);
    let token_usage = parse_codex_token_usage(&stdout);

    // A missing last-message file means the reviewer produced no final
    // message — same fail-closed treatment as an unparseable one. A killed
    // reviewer reaches here too, and reaches it with nothing written.
    let message = std::fs::read_to_string(&last_message_path).unwrap_or_default();
    let ParsedReview {
        verdict,
        risk_class,
        reason,
        follow_up,
    } = parse_review_message(&message);

    Ok(ReviewOutcome {
        verdict,
        risk_class,
        reason,
        follow_up,
        // Codex reports no price. See the module doc.
        total_cost_usd: None,
        token_usage,
        timed_out: run.timed_out,
        // A timeout is not a success, and neither is a `wait` that could not
        // report one: unknown fails closed, exactly as rung 9's advisor does.
        process_success: !run.timed_out && run.status.map(|s| s.success()).unwrap_or(false),
    })
}

/// Why a PR is being held for a human instead of auto-merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum HoldReason {
    /// The gate was not green. A reviewer PASS never substitutes for it: the
    /// spec's low-risk auto-merge is "on green **and** reviewer PASS".
    GateNotGreen,
    /// The reviewer process failed to run, or ran and exited non-zero.
    /// "Infrastructure failure never becomes implicit approval."
    ReviewerDidNotRun,
    /// The reviewer ran but produced no schema-valid verdict and class.
    NoVerdict,
    /// The reviewer found something, or was uncertain.
    NeedsChanges,
    /// The diff's own class is one that always waits for a human.
    HighRiskClass { class: RiskClass },
    /// The class derived from the diff disagrees with the Lead's
    /// dispatch-time class — including the case where the dispatch-time
    /// class was never a recognized class at all.
    ClassMismatch {
        dispatch_class: String,
        diff_class: RiskClass,
    },
    /// The reviewer returned `needs_changes` in `rounds` consecutive rounds
    /// on this PR, reaching the `limit` set by `--max-review-rounds` (#404).
    ///
    /// [`decide_merge`] never returns this: it is not a judgment about one
    /// review. [`super::remediate::arm_remediation`] detects it and
    /// [`super::merge::execute_merge`] holds on it, so the fix loop stops
    /// before the attempt cap when its approach is not converging.
    ReviewRoundsExhausted { rounds: u32, limit: u32 },
}

impl HoldReason {
    /// One human-readable line, for the GitHub comment a held PR posts.
    ///
    /// Lives here rather than in [`super::merge`] because this module owns
    /// the vocabulary: only the layer that knows what `ClassMismatch` *means*
    /// can say it in prose, and a later rung adding a variant gets a compile
    /// error here rather than silently changing public comment text.
    pub fn summary(&self) -> String {
        match self {
            HoldReason::GateNotGreen => {
                "the repo's approved gate was not green, and a reviewer PASS never \
substitutes for it"
                    .to_string()
            }
            HoldReason::ReviewerDidNotRun => {
                "the reviewer did not run, and an infrastructure failure never becomes \
implicit approval"
                    .to_string()
            }
            HoldReason::NoVerdict => {
                "the reviewer returned no usable verdict or risk class".to_string()
            }
            HoldReason::NeedsChanges => "the reviewer asked for changes".to_string(),
            HoldReason::HighRiskClass { class } => format!(
                "the diff is classed `{}`, which always waits for a human",
                class.as_str()
            ),
            HoldReason::ClassMismatch {
                dispatch_class,
                diff_class,
            } => format!(
                "the diff classifies as `{}` but was dispatched as `{}`, and a mismatch \
between the two always fails closed",
                diff_class.as_str(),
                dispatch_class.trim()
            ),
            HoldReason::ReviewRoundsExhausted { rounds, limit } => format!(
                "the reviewer asked for changes in {rounds} consecutive round{} (the limit is \
{limit}), so the fix loop has not converged and Autopilot has stopped dispatching fixes",
                if *rounds == 1 { "" } else { "s" }
            ),
        }
    }
}

/// Whether this PR may be auto-merged, and if not, why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum MergeDecision {
    /// Every guard passed. Rung 6 executes the merge; rung 5 only says it is
    /// permitted.
    EligibleForMerge {
        class: RiskClass,
    },
    HoldForHuman(HoldReason),
}

impl MergeDecision {
    pub fn is_eligible(&self) -> bool {
        matches!(self, MergeDecision::EligibleForMerge { .. })
    }
}

/// Exactly the facts [`decide_merge`] decides on.
///
/// [`ReviewOutcome`] carries reporting and accounting fields that the
/// decision never reads. Rung 6 re-derives the decision from a *stored*
/// review without cost or token data. Keeping this type narrow ensures
/// both paths always decide on the same inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewJudgment {
    /// The reviewer process ran and exited zero.
    pub process_success: bool,
    pub verdict: Option<ReviewVerdict>,
    pub risk_class: Option<RiskClass>,
}

impl ReviewOutcome {
    /// Whether this review produced a judgment: the reviewer process
    /// succeeded **and** returned a verdict. The same rule as
    /// [`RecordedReviewSummary::judged`], for a review that has just run.
    pub fn judged(&self) -> bool {
        self.process_success && self.verdict.is_some()
    }

    /// The subset of this outcome that authorizes (or refuses) a merge.
    pub fn judgment(&self) -> ReviewJudgment {
        ReviewJudgment {
            process_success: self.process_success,
            verdict: self.verdict,
            risk_class: self.risk_class,
        }
    }
}

/// Decide whether a reviewed PR may be auto-merged.
///
/// `gate_green` is an explicit parameter rather than something inferred here
/// because this module never runs a gate; making the caller state it keeps
/// the function total and makes "we merged without checking" impossible to
/// express.
///
/// # Guard order
///
/// The guards are ordered by how much a human reading the hold reason
/// learns from it, not by severity — every one of them is equally
/// disqualifying, and a PR can trip several at once:
///
/// 1. `gate_green` — if the gate is red, the review is moot.
/// 2. The reviewer did not run, or did not answer. These say nothing about
///    the diff at all.
/// 3. `needs_changes` — a concrete finding, the most actionable thing a
///    human can be handed.
/// 4. High-risk class, then class mismatch — properties of the change
///    itself, reported only once the review is known to be clean.
pub fn decide_merge(
    gate_green: bool,
    dispatch_class: &str,
    judgment: ReviewJudgment,
) -> MergeDecision {
    if !gate_green {
        return MergeDecision::HoldForHuman(HoldReason::GateNotGreen);
    }
    if !judgment.process_success {
        return MergeDecision::HoldForHuman(HoldReason::ReviewerDidNotRun);
    }
    if judgment.verdict == Some(ReviewVerdict::NeedsChanges) {
        return MergeDecision::HoldForHuman(HoldReason::NeedsChanges);
    }
    let (Some(_), Some(diff_class)) = (judgment.verdict, judgment.risk_class) else {
        return MergeDecision::HoldForHuman(HoldReason::NoVerdict);
    };
    if !diff_class.is_low_risk() {
        return MergeDecision::HoldForHuman(HoldReason::HighRiskClass { class: diff_class });
    }
    if RiskClass::from_schema_str(dispatch_class.trim()) != Some(diff_class) {
        return MergeDecision::HoldForHuman(HoldReason::ClassMismatch {
            dispatch_class: dispatch_class.to_string(),
            diff_class,
        });
    }
    MergeDecision::EligibleForMerge { class: diff_class }
}

const REVIEW_ENTITY_TYPE: &str = "review";
const HAS_REVIEW_PREDICATE: &str = "has_review";

/// One review, as the caller supplies it. `reason` is scrubbed and
/// length-bounded by [`record_review`] before it is persisted — a review
/// reason quotes the diff and can carry anything the diff carried.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewRecord {
    pub issue: IssueRef,
    pub pr_number: u64,
    pub dispatch_class: String,
    /// The commit the reviewer actually read, or the intended target of
    /// an unjudged attempt, if known. Rung 6 refuses to merge a PR whose
    /// head has moved since this SHA, so a record without one cannot
    /// authorize a merge at all — see [`RecordedReviewSummary::head_sha`].
    pub head_sha: Option<String>,
    /// The base branch the review was taken against, if the caller knows it.
    /// Rung 6 refuses to merge a PR that has since been retargeted, because
    /// the reviewed diff is not then the diff that would land — see
    /// [`RecordedReviewSummary::base_branch`].
    pub base_branch: Option<String>,
    pub outcome: ReviewOutcome,
    pub decision: MergeDecision,
    /// The prompt chosen for the reviewer (#403): the whole PR and why, or
    /// a later round and the head the new commits are read from. Recorded
    /// even when the reviewer failed to launch. `None` when the caller does
    /// not know.
    pub round: Option<ReviewRound>,
}

/// The JSON actually written to the drawer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReviewBody {
    issue: String,
    repo: String,
    issue_number: u64,
    pr_number: u64,
    dispatch_class: String,
    /// `#[serde(default)]` so every review recorded before rung 6 existed
    /// reads back as `None` — which rung 6 treats as "the reviewed commit is
    /// unknown" and holds on, rather than as "the head has not moved".
    #[serde(default)]
    head_sha: Option<String>,
    /// `#[serde(default)]` for the same reason `head_sha` is: a review
    /// recorded before the field existed reads back as `None`, which rung 6
    /// treats as "the reviewed base is unknown" and skips the comparison on,
    /// rather than as a mismatch.
    #[serde(default)]
    base_branch: Option<String>,
    verdict: Option<ReviewVerdict>,
    risk_class: Option<RiskClass>,
    reason: Option<String>,
    total_cost_usd: Option<f64>,
    token_usage: Option<ReviewTokenUsage>,
    #[serde(default)]
    timed_out: bool,
    process_success: bool,
    decision: serde_json::Value,
    /// Same role as [`super::lineage::AttemptRecord`]'s: guarantees this
    /// record's content — and therefore its content-derived drawer id — is
    /// unique even when two reviews of the same PR agree in every field, so
    /// the second cannot silently overwrite the first via
    /// `insert_drawer`'s `ON CONFLICT(id) DO UPDATE`. Reviews repeat: the
    /// spec re-dispatches the IC on NEEDS CHANGES and reviews again.
    record_id: String,
    recorded_at: String,
    reason_redacted: bool,
    reason_truncated: bool,
    /// Scrubbed and bounded exactly as `reason` is. `#[serde(default)]`: a
    /// review recorded before #403 reads back as having no follow-up.
    #[serde(default)]
    follow_up: Option<String>,
    /// What the scrub did to `follow_up`, as `reason_redacted` and
    /// `reason_truncated` say for `reason`. Defaulted for the same reason.
    #[serde(default)]
    follow_up_redacted: bool,
    #[serde(default)]
    follow_up_truncated: bool,
    /// [`ReviewRecord::round`]. Defaulted: a review recorded before #403
    /// reads back as `None`, "not recorded".
    #[serde(default)]
    round: Option<ReviewRound>,
    /// Whether this review's follow-up has its posting tracked (#408): every
    /// review [`record_review`] writes says `true`, and its follow-up is
    /// posted until [`record_follow_up_posted`] says it was. Defaulted to
    /// `false`, and that is the point of the field: a review recorded before
    /// #408 may well have had its follow-up posted by #403's inline post,
    /// and nothing recorded it, so it is never retried — retrying it would
    /// post every such follow-up a second time.
    #[serde(default)]
    follow_up_post_tracked: bool,
    /// Actual votes on a held assessment, used only for later prompts and
    /// nonblocking follow-ups. A hold never supplies an aggregate verdict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held_votes: Vec<ReviewVerdict>,
}

impl ReviewBody {
    fn has_context(&self) -> bool {
        (self.process_success && self.verdict.is_some()) || !self.held_votes.is_empty()
    }

    fn has_objection(&self) -> bool {
        self.verdict == Some(ReviewVerdict::NeedsChanges)
            || self.held_votes.contains(&ReviewVerdict::NeedsChanges)
    }
}

/// What [`record_review`] persisted.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedReview {
    pub drawer_id: String,
    pub redacted: bool,
    pub truncated: bool,
}

/// Append a review record to the issue's lineage.
///
/// **Append-only, no `logical_key`** — the same hazard the module doc's
/// *`logical_key` hazard* section describes for attempts applies here for the
/// same reason: a NEEDS CHANGES review followed by a PASS review of the same
/// PR are two facts, and keying them would destroy the first.
pub fn record_review(db: &Database, record: &ReviewRecord) -> Result<RecordedReview, MemoryError> {
    db.with_transaction(|tx| record_review_tx(tx, record, vec![]))
}

pub(crate) fn record_review_tx(
    tx: &rusqlite::Transaction<'_>,
    record: &ReviewRecord,
    held_votes: Vec<ReviewVerdict>,
) -> Result<RecordedReview, MemoryError> {
    validate_repo(&record.issue.repo)?;

    let reason_scrub = record
        .outcome
        .reason
        .as_deref()
        .map(|text| scrub_and_bound(text, MAX_LINEAGE_FIELD_CHARS));
    let follow_up_scrub = record
        .outcome
        .follow_up
        .as_deref()
        .map(|text| scrub_and_bound(text, MAX_LINEAGE_FIELD_CHARS));

    let body = ReviewBody {
        issue: record.issue.canonical(),
        repo: record.issue.repo.clone(),
        issue_number: record.issue.number,
        pr_number: record.pr_number,
        dispatch_class: record.dispatch_class.clone(),
        head_sha: record.head_sha.clone(),
        base_branch: record.base_branch.clone(),
        verdict: record.outcome.verdict,
        risk_class: record.outcome.risk_class,
        reason: reason_scrub.as_ref().map(|o| o.text.clone()),
        total_cost_usd: record.outcome.total_cost_usd,
        token_usage: record.outcome.token_usage,
        timed_out: record.outcome.timed_out,
        process_success: record.outcome.process_success,
        decision: serde_json::to_value(&record.decision)?,
        record_id: uuid::Uuid::new_v4().to_string(),
        recorded_at: chrono::Utc::now().to_rfc3339(),
        reason_redacted: reason_scrub.as_ref().is_some_and(|o| o.redacted),
        reason_truncated: reason_scrub.as_ref().is_some_and(|o| o.truncated),
        follow_up: follow_up_scrub.as_ref().map(|o| o.text.clone()),
        follow_up_redacted: follow_up_scrub.as_ref().is_some_and(|o| o.redacted),
        follow_up_truncated: follow_up_scrub.as_ref().is_some_and(|o| o.truncated),
        round: record.round.clone(),
        follow_up_post_tracked: true,
        held_votes,
    };

    let content = serde_json::to_string(&body)?;
    let drawer_id = crate::db::drawers::generate_id(&content, WING, ROOM);
    let issue_entity = record.issue.entity_name();
    let embedding = zero_embedding();

    // Drawer and edge in one transaction, matching
    // `lineage::record_attempt`: a crash between the two would leave a
    // review drawer no traversal can reach.
    {
        Database::insert_drawer_tx(
            tx, &drawer_id, &content, &embedding, WING, ROOM, "", ADDED_BY,
        )?;
        KnowledgeGraph::add_triple_tx(
            tx,
            &issue_entity,
            ISSUE_ENTITY_TYPE,
            HAS_REVIEW_PREDICATE,
            &drawer_id,
            REVIEW_ENTITY_TYPE,
            None,
            1.0,
            None,
        )?;
        Database::wal_log_tx(
            tx,
            "autopilot_record_review",
            &json!({
                "drawer_id": &drawer_id,
                "issue": &body.issue,
                "pr_number": body.pr_number,
            }),
            None,
        )?;
    }

    Ok(RecordedReview {
        drawer_id,
        redacted: body.reason_redacted,
        truncated: body.reason_truncated,
    })
}

/// One recorded review, as read back from storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedReviewSummary {
    /// The issue this review hangs off, in canonical `repo#number` form.
    ///
    /// Surfaced so callers can filter on it: `repo_slug` collapses
    /// `owner/repo` and `owner-repo` onto one lineage entity, so an issue's
    /// reviews are not by themselves guaranteed to be *its* reviews.
    ///
    /// Defaulted defensively rather than out of need: nothing deserializes
    /// *this* struct from storage — the stored type is `ReviewBody`, whose
    /// `issue` is required and has been present since rung 5 — so no
    /// existing payload can lack it. The attribute costs nothing and masks
    /// nothing: a `ReviewBody` missing `issue` still errors out of
    /// `reviews_for_issue`, which holds the merge.
    #[serde(default)]
    pub issue: String,
    pub pr_number: u64,
    pub dispatch_class: String,
    /// The commit this review read, or the intended target of an unjudged
    /// attempt. `None` for a review recorded before the field existed, and
    /// for one whose caller could not resolve the head
    /// branch. Both are "unknown", and rung 6's
    /// [`super::merge::execute_merge`] holds on unknown: a PASS that cannot
    /// be tied to a specific commit is not evidence about the commit being
    /// merged.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// The base branch this review was taken against. `None` for a review
    /// recorded before the field existed. Rung 6's
    /// [`super::merge::execute_merge`] holds when it disagrees with the PR's
    /// current base: a retargeted PR was reviewed against a diff that no
    /// longer exists.
    #[serde(default)]
    pub base_branch: Option<String>,
    pub verdict: Option<ReviewVerdict>,
    pub risk_class: Option<RiskClass>,
    pub reason: Option<String>,
    /// The review's non-blocking follow-up (#403), scrubbed on the way in.
    /// `None` for a review recorded before the field existed.
    #[serde(default)]
    pub follow_up: Option<String>,
    /// Which prompt this review was given (#403). `None` for a review
    /// recorded before the field existed.
    #[serde(default)]
    pub round: Option<ReviewRound>,
    /// Older reviews did not distinguish a timeout from other failures.
    #[serde(default)]
    pub timed_out: bool,
    pub process_success: bool,
    /// When the review was recorded, by the wall clock. **For display
    /// only**: a clock that steps backwards between two reviews stamps the
    /// later one earlier, so this says nothing reliable about which came
    /// last. [`Self::write_seq`] does (#406).
    pub recorded_at: String,
    /// The review's position in the order reviews (and merge records) were
    /// written: the `rowid` of its `has_review` edge, from
    /// [`KnowledgeGraph::query_entity_current_with_predicate_in_write_order`].
    /// [`reviews_for_issue`] orders on it, and it compares with
    /// [`super::merge::RecordedMergeSummary::write_seq`], which is taken from
    /// the same table. Read back, never stored, so a review recorded before
    /// #406 has one too. Defaulted only so a summary deserialized from
    /// elsewhere still parses; storage always supplies it.
    #[serde(default)]
    pub write_seq: i64,
}

impl RecordedReviewSummary {
    /// Whether this review actually produced a judgment: the reviewer
    /// process succeeded **and** returned a verdict. A crashed, timed-out
    /// or otherwise unsuccessful invocation is recorded (its spend and
    /// failure stay visible) but judged nothing, so it must not satisfy
    /// any "has this been reviewed?" question.
    pub fn judged(&self) -> bool {
        self.process_success && self.verdict.is_some()
    }
}

/// Every recorded review for an issue, oldest first.
///
/// "Oldest" means first *written*, not earliest `recorded_at` (#406). The
/// timestamp is the wall clock, and every caller takes the last element as
/// the newest review — the one the merge decision reads, the head a later
/// round diffs from — so a backward clock step, or two reviews stamped with
/// the same instant, must not reorder them. The order is
/// [`RecordedReviewSummary::write_seq`].
///
/// This is the review half of the spec's "exact issue→attempt traversal":
/// semantic `search` cannot reliably enumerate an issue's records, so
/// [`record_review`] writes a `has_review` edge and this walks it. Without
/// it a review would be persisted and then effectively unfindable — the
/// exact problem the knowledge-graph edges exist to prevent, and the reason
/// rung 6 can ask "has this PR already been reviewed, and what did it say?"
/// rather than re-reviewing on every poll.
///
/// Returns an empty vec (not an error) for an issue with no reviews yet.
pub fn reviews_for_issue(
    db: &Database,
    issue: &IssueRef,
) -> Result<Vec<RecordedReviewSummary>, MemoryError> {
    let mut records = Vec::new();
    for (write_seq, _, body) in review_bodies(db, issue)? {
        records.push(RecordedReviewSummary {
            issue: body.issue,
            pr_number: body.pr_number,
            dispatch_class: body.dispatch_class,
            head_sha: body.head_sha,
            base_branch: body.base_branch,
            verdict: body.verdict,
            risk_class: body.risk_class,
            reason: body.reason,
            follow_up: body.follow_up,
            round: body.round,
            timed_out: body.timed_out,
            process_success: body.process_success,
            recorded_at: body.recorded_at,
            write_seq,
        });
    }
    // The query hands the rows back newest-written first. Every rowid is
    // distinct, so this order is total.
    records.sort_by_key(|r| r.write_seq);
    Ok(records)
}

/// Every stored review body hanging off `issue`'s `has_review` edges, with
/// its `write_seq` (the `rowid` of that edge, #406) and the id of the drawer
/// it is stored in. Newest-written first, as the query returns them: callers
/// that need an order sort on the `write_seq`.
fn review_bodies(
    db: &Database,
    issue: &IssueRef,
) -> Result<Vec<(i64, String, ReviewBody)>, MemoryError> {
    let kg = KnowledgeGraph::new(db);
    let entity = match kg.resolve_entity(&issue.entity_name(), Some(ISSUE_ENTITY_TYPE)) {
        Ok(entity) => entity,
        Err(MemoryError::NotFound(_)) => return Ok(Vec::new()),
        Err(other) => return Err(other),
    };

    let triples = kg.query_entity_current_with_predicate_in_write_order(
        &entity.id,
        HAS_REVIEW_PREDICATE,
        MAX_ISSUE_EDGES,
    )?;
    let mut bodies = Vec::new();
    for (write_seq, triple) in triples {
        // `triple.object` is the *entity* id, not the drawer id stored as
        // that entity's `name` — the same indirection
        // `lineage::attempts_for_issue` documents.
        let Some(object_entity) = kg.get_entity(&triple.object)? else {
            continue;
        };
        let Some(drawer) = db.get_drawer(&object_entity.name)? else {
            continue;
        };
        let body: ReviewBody = serde_json::from_str(&drawer.content)?;
        bodies.push((write_seq, drawer.id, body));
    }
    Ok(bodies)
}

/// A judged review's follow-up that has not reached its PR yet (#408).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnpostedFollowUp {
    /// The drawer the review is stored in: the key its posted state is
    /// recorded under, and where its text is.
    pub(crate) review_drawer_id: String,
    /// The follow-up as stored: already scrubbed and bounded.
    pub(crate) text: String,
    /// Whether the stored follow-up was cut ([`ReviewBody`]'s
    /// `follow_up_truncated`), so the comment says so.
    pub(crate) truncated: bool,
}

/// The follow-ups `advance` still owes PR `pr_number` at `head_sha` (#408),
/// oldest review first.
///
/// One per review that is this issue's (not a `repo_slug` collision's), of
/// this PR, of this head, judged, with a non-blank follow-up, recorded after
/// #408 (`follow_up_post_tracked`), and with no
/// [`record_follow_up_posted`] record. A review of an earlier head is not
/// owed: its findings are about a diff the PR no longer is. A review
/// recorded before #408 is not owed either — see `follow_up_post_tracked`.
pub(crate) fn unposted_follow_ups(
    db: &Database,
    issue: &IssueRef,
    pr_number: u64,
    head_sha: &str,
) -> Result<Vec<UnpostedFollowUp>, MemoryError> {
    let canonical = issue.canonical();
    let mut owed = Vec::new();
    for (write_seq, drawer_id, body) in review_bodies(db, issue)? {
        let of_this_head = body
            .head_sha
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha));
        let judged = body.has_context();
        let Some(text) = body.follow_up.filter(|t| !t.trim().is_empty()) else {
            continue;
        };
        // Compared ignoring ASCII case, as `later_round_context` and
        // `merge::latest_review_for_pr` do: the entity is keyed on a
        // lowercased name, so `ironrace/IronMem` and `ironrace/ironmem` read
        // each other's reviews, and an exact comparison would leave a
        // genuine review's follow-up unposted for ever.
        if !body.issue.eq_ignore_ascii_case(&canonical)
            || body.pr_number != pr_number
            || !of_this_head
            || !judged
            || !body.follow_up_post_tracked
            || follow_up_posted(db, &drawer_id)?
        {
            continue;
        }
        owed.push((
            write_seq,
            UnpostedFollowUp {
                review_drawer_id: drawer_id,
                text,
                truncated: body.follow_up_truncated,
            },
        ));
    }
    // By write, not by `recorded_at`: the wall clock can step backwards
    // between two reviews (#406). Every `write_seq` is distinct.
    owed.sort_by_key(|(write_seq, _)| *write_seq);
    Ok(owed.into_iter().map(|(_, owed)| owed).collect())
}

fn follow_up_posted_key(review_drawer_id: &str) -> String {
    format!("follow-up-posted:{review_drawer_id}")
}

/// Record that the follow-up of the review stored in `review_drawer_id`
/// reached its PR as a comment (#408). Written only after `gh pr comment`
/// succeeded; overwriting it again is harmless.
pub(crate) fn record_follow_up_posted(
    db: &Database,
    review_drawer_id: &str,
) -> Result<(), MemoryError> {
    let content = serde_json::to_string(&json!({
        "review_drawer_id": review_drawer_id,
        "posted_at": chrono::Utc::now().to_rfc3339(),
    }))?;
    super::write_current(db, &follow_up_posted_key(review_drawer_id), &content)?;
    Ok(())
}

/// Whether [`record_follow_up_posted`] has been written for this review.
pub(crate) fn follow_up_posted(db: &Database, review_drawer_id: &str) -> Result<bool, MemoryError> {
    Ok(super::read_current(db, &follow_up_posted_key(review_drawer_id))?.is_some())
}

/// Overwrite a stored review's `recorded_at`, and its edge's
/// `extracted_at`, with `at`: what a review written under a clock that
/// said `at` would have stored. The drawer id is unchanged, so the edge
/// still reaches it. Test-only (#406): there is no other way to make a
/// clock step backwards between two writes.
#[cfg(test)]
pub(crate) fn restamp_review_for_test(db: &Database, drawer_id: &str, at: &str) {
    let drawer = db.get_drawer(drawer_id).unwrap().expect("drawer exists");
    let mut body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
    body["recorded_at"] = serde_json::Value::String(at.to_string());
    let content = serde_json::to_string(&body).unwrap().replace('\'', "''");
    db.exec_raw(&format!(
        "UPDATE drawers SET content = '{content}' WHERE id = '{drawer_id}';
         UPDATE triples SET extracted_at = '{at}'
         WHERE object IN (SELECT id FROM entities WHERE name = '{drawer_id}');"
    ))
    .unwrap();
}

/// How [`review_pr`] runs the reviewer.
///
/// A trait for the same reason [`super::run::Dispatcher`] is one: it makes
/// the whole policy layer — budget pre-authorization, ledger accounting,
/// lineage writes, the merge decision — testable against a real database
/// without spawning `codex` and spending real money.
///
/// # Error contract
///
/// A failure to **start** the process must be [`MemoryError::NotFound`];
/// anything else must be a different variant. Both are routed to
/// [`HoldReason::ReviewerDidNotRun`] by [`review_pr`], so the distinction is
/// for the operator reading the error, not for control flow.
pub trait ReviewRunner {
    /// Live CLI policy. Legacy injected runners have no structured provider.
    fn settings(&self) -> Option<&super::coordinator::Settings> {
        None
    }
    /// Return a hosted result and its authoritative head, or None for a local harness.
    /// A hosted attempt counts against the unpriced review cap.
    fn remote_review(
        &mut self,
        _request: &ReviewRequest,
    ) -> Option<(Option<String>, ReviewOutcome)> {
        None
    }
    fn review(&mut self, repo_dir: &Path, prompt: &str) -> Result<ReviewOutcome, MemoryError>;
}

/// Inputs to one `muse exec` review.
pub struct MuseReviewSpec {
    /// `--model`. `None` leaves Muse on its configured default, for the same
    /// reason [`ReviewSpec::model`] does: this repo has no measurement
    /// justifying a pin.
    pub model: Option<String>,
    /// Where the rendered prompt was written, for `--prompt-file`.
    pub prompt_path: PathBuf,
}

/// Build the argv for one `muse exec` review.
///
/// Measured against **Muse Code 1.3.0** (`muse exec --help`, 2026-09-15)
/// rather than written by analogy with [`build_argv`] — a stub accepts
/// whatever argv it is handed, so unit tests here pass whether these flags
/// exist or not.
///
/// What differs from Codex's argv, and why:
///
/// - **No `--output-schema`.** `muse exec` has no such flag, so the verdict's
///   shape is stated in the prompt ([`super::review_prompt::render`]) and read
///   back out of the terminal event. The schema constant stays for
///   [`CodexReviewer`].
/// - **No `-o`/`--output-last-message`.** Muse has no equivalent; the final
///   message arrives in the `run.terminal.*` event that `--json` streams, so
///   there is no scratch file to read and none to miss.
/// - **`--prompt-file`, not a trailing positional.** [`build_argv`]'s note
///   applies — a prompt beginning with `-` is dispatched on the dash and a
///   lone `-` means "read stdin". A path closes both, so the guarantee the
///   ordering only suggested there is real here.
/// - **`--disable-write` is not `codex -s read-only`, and nothing here is.**
///   Measured on 1.3.0 against a live tool-calling run: with
///   `--approval-mode never --disable-write`, a shell
///   `echo MUTATED > probe.txt` **succeeded, unprompted**. `--disable-write`
///   stops the non-shell write tools (`write_file`/`edit_file`/`apply_patch`)
///   and nothing else; `--approval-mode untrusted` allows the same write;
///   there is no built-in `readonly` permission profile (the id does not
///   exist); and `--disable-shell` would stop the reviewer running the
///   `git diff` the prompt tells it to run. **Muse exposes no flag that makes
///   the workspace read-only to the shell.** What stands in for it is
///   [`run_muse_review_bounded`] checking the checkout afterwards — an
///   *after-the-fact detection*, and narrower than a sandbox in two ways
///   worth naming rather than discovering: it sees only what `git` reports
///   inside `repo_dir`, so a write to an ignored path (`target/`, a local
///   `.env`) or to anything outside that directory is invisible to it, and
///   it detects rather than prevents — the write has already happened, and
///   what the check buys is that its author's verdict is not trusted.
/// - **`--sandbox-network restricted` is the network half of
///   `codex exec -s read-only`.** Without it nothing but the prompt's wording
///   stopped the reviewer running `git push`, `gh pr comment` or
///   `gh pr merge` — the actions the spec reserves for `merge.rs` and for a
///   human — and the checkout comparison below cannot see a remote action at
///   all. Measured on 1.3.0 in one live tool-calling run: with it,
///   `git status --porcelain` still exits 0, while `curl https://example.com`
///   exits 6 and `git ls-remote https://github.com/...` exits 128, both
///   "Could not resolve host".
///
///   Note the **shape** of the refusal: DNS simply fails. No sandbox or
///   permission message is emitted, so neither the prompt nor any parser here
///   should expect a typed denial — a reviewer that tries the network sees an
///   ordinary network error.
/// - **`--approval-mode never` does not deny tools.** The same live run read a
///   file successfully, so `never` is the "do not prompt" setting a headless
///   run needs, not a deny-everything one. Worth measuring: had it denied, the
///   reviewer would have answered from the prompt alone, reported `completed`,
///   and produced a verdict indistinguishable downstream from one that had
///   actually read the diff.
/// - **`--workspace`** is passed as well as `current_dir`. Muse reports
///   `workspace root: <cwd> (cwd default)` when it is omitted, so naming it
///   makes the root the reviewer reads explicit instead of inherited.
/// - **`--no-session-log` is Muse's `--ephemeral`.** The spec's "holds no
///   state" is an *enforced* property for Codex, not a wish, and it does not
///   lapse just because the flag is spelled differently. Measured on 1.3.0:
///   without it a `muse exec` writes a full session directory under
///   `$XDG_DATA_HOME/muse/sessions/<date>/<uuid>/` (a 100 KB `session.jsonl`
///   for a one-line echo run), so an unattended `autopilot advance` would
///   accrue one resumable transcript per review forever. With it no session
///   directory is created and the terminal event still arrives on stdout —
///   the only thing given up is local session messaging, which a role that
///   "supervises nothing and is never messaged" has no use for.
pub fn build_muse_argv(spec: &MuseReviewSpec, repo_dir: &Path) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--approval-mode".to_string(),
        "never".to_string(),
        "--disable-write".to_string(),
        // The network half of `codex exec -s read-only`. See the doc above.
        "--sandbox-network".to_string(),
        "restricted".to_string(),
        "--no-session-log".to_string(),
        "--workspace".to_string(),
        repo_dir.to_string_lossy().to_string(),
        "--prompt-file".to_string(),
        spec.prompt_path.to_string_lossy().to_string(),
    ];
    if let Some(model) = &spec.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    args
}

/// The terminal outcome Muse reported for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuseTerminal {
    /// The outcome word — `"completed"` for a run that finished.
    pub terminal: String,
    /// The agent's final message.
    pub text: String,
}

/// Find a run's terminal event in a `muse exec --json` stream.
///
/// Muse emits an event-sourced JSONL stream; every line carries a `payload`,
/// and the run's outcome is the record whose `payload.kind` is
/// `"run_terminal"`. Measured on Muse Code 1.3.0:
///
/// ```text
/// {"payload_type":"run.terminal.completed", ...,
///  "payload":{"kind":"run_terminal","terminal":"completed","text":"...","reason":null}}
/// ```
///
/// **`task.lifecycle.failed` records are deliberately not read here.** A
/// subtask can fail while the run completes — one did in the measured run (a
/// skill reminder) — so treating a task failure as the run's verdict would
/// report a failure the run did not have, and hold a PR on it.
///
/// The **last** `run_terminal` wins, and lines that are not JSON are skipped.
/// Measured on 1.3.0, Muse's human-readable notices ("muse: workspace root:
/// ...", "tbh: reasoning effort ...") go to **stderr**, so today's stream is
/// pure JSONL — but tolerating a non-JSON line costs nothing and a strict
/// parse would reject a whole completed review over one line that carries no
/// events.
pub fn parse_muse_terminal(stdout: &str) -> Option<MuseTerminal> {
    let mut found = None;
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let payload = &value["payload"];
        if payload["kind"].as_str() != Some("run_terminal") {
            continue;
        }
        let Some(terminal) = payload["terminal"].as_str() else {
            continue;
        };
        found = Some(MuseTerminal {
            terminal: terminal.to_string(),
            text: payload["text"].as_str().unwrap_or_default().to_string(),
        });
    }
    found
}

/// Everything about a checkout that a reviewer must not have changed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckoutSnapshot {
    /// `git status --porcelain`, verbatim.
    porcelain: String,
    /// The commit `HEAD` names, or `None` on a checkout with no commits yet.
    head: Option<String>,
}

/// Snapshot `repo_dir`, or `None` when it cannot be read as a git checkout.
///
/// Both halves are load-bearing and neither is sufficient alone. Porcelain
/// text catches an uncommitted edit but not a *committed* one — `git add -A &&
/// git commit` restores the porcelain output it started from. `HEAD` catches
/// the commit but not the edit. Together they cover both, which is the whole
/// property [`run_muse_review_bounded`] is enforcing after the fact because
/// Muse offers no flag that enforces it up front.
fn checkout_snapshot(repo_dir: &Path) -> Option<CheckoutSnapshot> {
    Some(CheckoutSnapshot {
        porcelain: super::worktree::status_porcelain(repo_dir).ok()?,
        // `None` here is a legitimate state (an initialised repo with no
        // commits), not a read failure — `status_porcelain` above is what
        // answers "is this a checkout at all".
        head: super::worktree::resolve_commit(repo_dir, "HEAD"),
    })
}

/// Run one review with `muse exec`, bounded at [`REVIEW_TIMEOUT`].
pub fn run_muse_review(
    bin: &Path,
    repo_dir: &Path,
    model: Option<String>,
    prompt: String,
) -> Result<ReviewOutcome, MemoryError> {
    run_muse_review_bounded(bin, repo_dir, model, prompt, REVIEW_TIMEOUT)
}

/// [`run_muse_review`] with an explicit bound, so the bound is testable
/// against a stub binary without waiting [`REVIEW_TIMEOUT`].
///
/// `process_success` requires three things, not two: the process was not
/// reaped by the bound, it exited zero, **and** the stream carried a
/// `run_terminal` saying `completed`. The third is not redundant — a run that
/// ends some other way still exits, and without it an unfinished review would
/// be recorded as one that ran and simply had no verdict. A run that did not
/// say `completed` also **loses its verdict**, rather than keeping one
/// alongside a false `process_success`: the stored row is what `advance`'s
/// remediation arm consults, and it reads the verdict without the flag.
///
/// A fourth condition can only fail it: a reviewer that **modified the
/// checkout** loses its verdict entirely, because Muse has no read-only
/// sandbox to prevent the write. See the comment at the check.
pub fn run_muse_review_bounded(
    bin: &Path,
    repo_dir: &Path,
    model: Option<String>,
    prompt: String,
    timeout: std::time::Duration,
) -> Result<ReviewOutcome, MemoryError> {
    let scratch = ScratchDir::create()?;
    let prompt_path = scratch.path.join("review-prompt.txt");
    // Owner-only, as the Codex path's prompt: it holds the issue and the
    // diff, which may themselves carry secrets.
    write_private(&prompt_path, prompt.as_bytes()).map_err(|e| {
        MemoryError::Config(format!(
            "cannot write reviewer prompt to {}: {e}",
            prompt_path.display()
        ))
    })?;

    let spec = MuseReviewSpec { model, prompt_path };
    let args = build_muse_argv(&spec, repo_dir);

    // What the checkout looked like before the reviewer touched it. `None`
    // means "cannot tell" — `repo_dir` need not be a git checkout — and the
    // check below is then skipped rather than turning an unknowable into a
    // failure.
    let before = checkout_snapshot(repo_dir);

    let run = spawn_bounded(bin, &args, repo_dir, timeout, None)?;

    let stdout = String::from_utf8_lossy(&run.stdout);
    let terminal = parse_muse_terminal(&stdout);
    let completed = terminal
        .as_ref()
        .is_some_and(|t| t.terminal == MUSE_TERMINAL_COMPLETED);

    // The verdict is read *only* out of a run that said `completed`, for the
    // reason the checkout check below discards one rather than flagging it: a
    // row that carries a verdict looks like a judgment to every later reader,
    // and `process_success` is not what they all consult. `advance`'s
    // remediation arm reads the *stored* `needs_changes` and re-dispatches the
    // IC against its attempt cap on the strength of it alone — so a run that
    // ended `aborted` after printing a verdict-shaped last message would cost
    // an attempt on a review that never finished. Not a verdict, then; the
    // terminal word is kept as the reason so a human holding the PR can see
    // how it ended.
    let ParsedReview {
        verdict,
        risk_class,
        reason,
        follow_up,
    } = if completed {
        let message = terminal
            .as_ref()
            .map(|t| t.text.as_str())
            .unwrap_or_default();
        parse_review_message(message)
    } else {
        let reason = terminal.as_ref().map(|t| {
            format!(
                "reviewer run ended '{}' without completing; verdict discarded",
                t.terminal
            )
        });
        ParsedReview {
            reason,
            ..ParsedReview::default()
        }
    };

    // Did the reviewer write to the checkout it was judging?
    //
    // It can: see [`build_muse_argv`] — no flag Muse offers makes the
    // workspace read-only to the shell, and a live run proved a shell write
    // goes through unprompted. `advance` runs this against the issue's own
    // worktree, whose branch is what a merge would take, so a reviewer that
    // edits a file and then reports on what it edited is both judging its own
    // work and leaving that work where the next dispatch will find it.
    //
    // Compared as porcelain *text* rather than a dirty/clean flag, so a
    // checkout that was already dirty is still answerable: same text, nothing
    // changed. And compared alongside `HEAD`, because porcelain text alone
    // answers the wrong question for the worst case: a reviewer that runs
    // `git add -A && git commit` leaves the porcelain output it started with
    // (usually empty) while moving the branch a merge would take, so the edit
    // this check exists to catch would pass it *because* it was committed.
    //
    // A snapshot that reads before and not after is a change too, not a
    // "cannot tell": the checkout was answerable a moment ago, so whatever
    // made it unanswerable happened during the review.
    //
    // The verdict is discarded, not merely flagged. A run that wrote to the
    // tree is not one whose judgment about that tree can be trusted, and
    // leaving a `pass` on the record with only `process_success` false invites
    // exactly the misreading #350 is about — a row that looks like a judgment
    // because it carries one.
    if let Some(before) = before {
        if checkout_snapshot(repo_dir).as_ref() != Some(&before) {
            return Ok(ReviewOutcome {
                verdict: None,
                risk_class: None,
                reason: Some(
                    "reviewer modified the checkout it was reviewing; verdict discarded"
                        .to_string(),
                ),
                follow_up: None,
                total_cost_usd: None,
                token_usage: None,
                timed_out: run.timed_out,
                process_success: false,
            });
        }
    }

    Ok(ReviewOutcome {
        verdict,
        risk_class,
        reason,
        follow_up,
        // Muse reports no price, exactly as Codex does not. See the module doc.
        total_cost_usd: None,
        // **Not measured.** No usage record appeared in a `--provider echo`
        // run, and no live-provider run has been captured, so this reports
        // nothing rather than guessing at an envelope. The per-day invocation
        // ceiling is what bounds reviewer spend either way.
        token_usage: None,
        timed_out: run.timed_out,
        process_success: !run.timed_out
            && run.status.map(|s| s.success()).unwrap_or(false)
            && completed,
    })
}

/// The `terminal` value Muse reports for a run that finished.
pub const MUSE_TERMINAL_COMPLETED: &str = "completed";

/// Which harness runs the review.
///
/// Three are implemented, and the choice is a real one rather than a migration
/// artifact. Muse is the default because Codex's subscription ended on
/// 2026-09-15, but Codex remains correct for anyone who has `codex` on
/// `PATH`. Local reviews use a fresh invocation and independent accounting;
/// harness selection alone does not prove underlying model-family diversity,
/// and a Codex implementer followed by a Codex reviewer is not cross-model
/// merely because the two roles are separate.
///
/// The reviewers are not interchangeable in what they guarantee, and a caller
/// switching between them should know which one they are getting:
///
/// | | Codex | Muse | Codex GitHub |
/// |---|---|---|---|
/// | verdict shape | forced by `--output-schema` | requested in prompt | trusted bot state; no risk class |
/// | read-only | `-s read-only` | `--disable-write` and checkout check | reads GitHub; may request review in a comment |
/// | token usage | reported | not reported | not reported |
/// | cost | not reported | not reported | not reported |
///
/// Hosted reviews use the live head and wait up to 20 minutes after at most
/// one `@codex review` request. Findings details are limited to available
/// comments. A missing risk class always prevents automatic merge. No harness
/// selection guarantees model or session separation from implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewerKind {
    /// `muse exec`. The default since 2026-09-15.
    #[default]
    Muse,
    /// `codex exec`. Still supported; requires a Codex subscription.
    Codex,
    Claude,
    /// Hosted Codex GitHub app review.
    CodexGithub,
}

impl ReviewerKind {
    /// The spelling used on the command line and in messages.
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewerKind::Muse => "muse",
            ReviewerKind::Codex => "codex",
            ReviewerKind::Claude => "claude",
            ReviewerKind::CodexGithub => "codex-github",
        }
    }

    /// Parse a `--reviewer` value, case-insensitively.
    ///
    /// `None` for anything unrecognized rather than a silent fallback to the
    /// default: a typo'd `--reviewer codx` that quietly ran Muse would be a
    /// reviewer swap the operator did not ask for and could not see.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "muse" => Some(ReviewerKind::Muse),
            "codex" => Some(ReviewerKind::Codex),
            "claude" => Some(ReviewerKind::Claude),
            "codex-github" => Some(ReviewerKind::CodexGithub),
            _ => None,
        }
    }

    /// Every spelling [`parse`](Self::parse) accepts, for error messages and
    /// for the CLI's own help text — so the two can never drift apart.
    pub const ALL: &'static [&'static str] = &["muse", "codex", "codex-github", "claude"];

    /// Validate reviewer-specific options without resolving a binary.
    pub fn validate_model(self, model: Option<&str>) -> Result<(), MemoryError> {
        if self == Self::CodexGithub && model.is_some() {
            return Err(MemoryError::Config(
                "codex-github does not accept a model override".into(),
            ));
        }
        Ok(())
    }

    /// Resolve this harness's binary now, so a missing one is reported before
    /// any state is written rather than at the moment of dispatch.
    pub fn resolve(self, model: Option<String>) -> Result<Box<dyn ReviewRunner>, MemoryError> {
        self.validate_model(model.as_deref())?;
        Ok(match self {
            ReviewerKind::Claude => {
                return Err(MemoryError::Config(
                    "Claude requires the structured review coordinator".into(),
                ))
            }
            ReviewerKind::Muse => Box::new(MuseReviewer::resolve(model)?),
            ReviewerKind::Codex => Box::new(CodexReviewer::resolve(model)?),
            ReviewerKind::CodexGithub => Box::new(GithubReviewer {
                bin: super::gh::resolve_gh_binary()?,
            }),
        })
    }
}

struct GithubReviewer {
    bin: PathBuf,
}
impl ReviewRunner for GithubReviewer {
    fn review(&mut self, _: &Path, _: &str) -> Result<ReviewOutcome, MemoryError> {
        Err(MemoryError::Config(
            "hosted review requires PR context".into(),
        ))
    }
    fn remote_review(
        &mut self,
        request: &ReviewRequest,
    ) -> Option<(Option<String>, ReviewOutcome)> {
        Some(github::review(
            &self.bin,
            &request.issue.repo,
            request.pr_number,
            request.head_sha.as_deref(),
        ))
    }
}

/// The production [`ReviewRunner`]: a real `muse exec` invocation.
///
/// Muse replaced Codex here on 2026-09-15, when the Codex subscription it
/// depended on ended. [`CodexReviewer`] is kept — it is correct for anyone who
/// still has `codex` on `PATH` — but nothing in this crate constructs it now.
pub struct MuseReviewer {
    bin: PathBuf,
    model: Option<String>,
}

impl MuseReviewer {
    /// Resolve `muse` on `PATH` now, so a missing binary is reported before
    /// any state is written rather than at the moment of dispatch.
    pub fn resolve(model: Option<String>) -> Result<Self, MemoryError> {
        Ok(Self {
            bin: resolve_muse_binary()?,
            model,
        })
    }
}

impl ReviewRunner for MuseReviewer {
    fn review(&mut self, repo_dir: &Path, prompt: &str) -> Result<ReviewOutcome, MemoryError> {
        run_muse_review(&self.bin, repo_dir, self.model.clone(), prompt.to_string())
    }
}

/// The production [`ReviewRunner`]: a real `codex exec` invocation.
pub struct CodexReviewer {
    bin: PathBuf,
    model: Option<String>,
}

impl CodexReviewer {
    /// Resolve `codex` on `PATH` now, so a missing binary is reported before
    /// any state is written rather than at the moment of dispatch.
    pub fn resolve(model: Option<String>) -> Result<Self, MemoryError> {
        Ok(Self {
            bin: resolve_codex_binary()?,
            model,
        })
    }
}

impl ReviewRunner for CodexReviewer {
    fn review(&mut self, repo_dir: &Path, prompt: &str) -> Result<ReviewOutcome, MemoryError> {
        run_review(&self.bin, repo_dir, self.model.clone(), prompt.to_string())
    }
}

/// Inputs to [`review_pr`].
#[derive(Clone)]
pub struct ReviewRequest<'a> {
    pub issue: &'a IssueRef,
    pub pr_number: u64,
    pub base_branch: &'a str,
    pub head_branch: &'a str,
    /// Override for the commit this review reads. **Normally `None`** —
    /// [`review_pr`] resolves it from `repo_dir` and `head_branch`, which is
    /// everything the computation needs. Set it only when the caller already
    /// knows the SHA and wants to pin it.
    ///
    /// It is recorded verbatim so rung 6 can tell whether the PR it is about
    /// to merge is still the change this review read, and a review with no
    /// SHA cannot authorize a merge at all — so leaving the resolution to
    /// each caller meant a caller that forgot produced reviews that were
    /// permanently unmergeable, silently and while looking healthy.
    pub head_sha: Option<String>,
    /// The Lead's dispatch-time class, compared against the reviewer's.
    pub dispatch_class: &'a str,
    /// The repo's approved gate commands.
    pub gate_commands: &'a [String],
    /// Whether the gate was green when the PR was opened. The Lead knows
    /// this; this module never runs a gate.
    pub gate_green: bool,
    /// Checkout the reviewer reads. Read-only to it.
    pub repo_dir: &'a Path,
    /// The day's ledger ceiling, in the same units as
    /// [`super::run::RunConfig::daily_budget_usd`].
    ///
    /// **Inert for a Codex reviewer on its own.** A reviewer that reports no
    /// price never moves the ledger's total, so this ceiling can only ever be
    /// reached by the IC dispatches sharing the day with it —
    /// `max_unpriced_reviews_per_day` is what bounds the reviewer itself.
    pub daily_budget_usd: f64,
    /// How many unpriced reviewer invocations may run today. See
    /// [`DEFAULT_MAX_UNPRICED_REVIEWS_PER_DAY`].
    pub max_unpriced_reviews_per_day: u32,
}

/// The result of reviewing one PR.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PrReview {
    /// Whether this invocation launched any reviewer. Legacy injected
    /// runners use the pre-coordinator refusal convention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatched: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<super::evidence_report::Report>,
    /// Whether this call ran a focused check, as against reporting saved ones.
    #[serde(skip)]
    pub checked: bool,
    /// Available to report builders. Never serialize raw paths or test source.
    #[serde(skip)]
    pub assessment: Option<super::assessment::Assessment>,
    #[serde(serialize_with = "serialize_issue")]
    pub issue: IssueRef,
    pub pr_number: u64,
    pub outcome: ReviewOutcome,
    pub decision: MergeDecision,
    /// The drawer id of the appended review record. `None` when the review
    /// was refused before it ran (see [`PrReview::dispatched`]) or left the
    /// round unfinished. With [`PrReview::retry`] it is set only if the round
    /// settled before the step that failed.
    pub record_drawer_id: Option<String>,
    /// Why no reviewer was launched, or `None` when one was.
    ///
    /// A *launch failure* is not a refusal: it produced a recorded, held
    /// review, so it reports `None` here and `ReviewerDidNotRun` as its
    /// decision. This field exists so a Lead can tell "retry when the day
    /// rolls over" from "something is broken".
    pub refusal: Option<ReviewRefusal>,
    /// Why this review has to run again, if it does. It never authorizes a
    /// merge, even if its round was settled before a later step failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<Retry>,
    /// Whether the review's non-empty `follow_up` reached the PR as a
    /// comment (#403). `None` when there was nothing to post, or when the
    /// caller does not post — only [`super::advance`] does. Set by the
    /// caller, never by [`review_pr`], which holds no `gh` runner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_up_comment: Option<FollowUpComment>,
    /// Whether `outcome.follow_up` was cut to
    /// [`MAX_LINEAGE_FIELD_CHARS`] (#403): the reviewer wrote more than
    /// this report, the review's drawer and the PR comment hold. Left out
    /// of the JSON when `false`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub follow_up_truncated: bool,
    /// The prompt chosen for the reviewer (#403), also recorded when the
    /// reviewer failed to launch and so never read it. `None` only when a
    /// ceiling refused the review before a prompt was chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round: Option<ReviewRound>,
}

/// A review that was reported but not settled. See [`PrReview::retry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Retry {
    pub reason: RetryReason,
    pub detail: String,
}

impl Retry {
    /// `detail` can quote `gh`, and is printed as it is.
    pub(super) fn new(reason: RetryReason, detail: impl AsRef<str>) -> Self {
        Self {
            reason,
            detail: one_line(
                &super::scrub::scrub_secrets(&super::scrub::strip_hidden(detail.as_ref()).0).0,
                MAX_LINEAGE_FIELD_CHARS,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryReason {
    /// The base moved. The next review gets a fresh assessment.
    BaseMoved,
    /// The head, base branch or requirements changed before every vote was in.
    PrChanged,
    /// The PR closed or merged.
    PrNotOpen,
    /// The final GitHub read failed. The votes are saved.
    SnapshotUnread,
    /// A step failed after a reviewer started. Any votes so far are saved, but
    /// if a reviewer may still have been running the next run holds.
    Interrupted,
    /// A finished vote could not be saved, so the next run may need a human.
    VoteNotSaved,
}

impl RetryReason {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::BaseMoved => "Retry with a fresh assessment on the new base",
            Self::PrChanged => "Retry on the current PR",
            Self::PrNotOpen => "The PR is no longer open",
            Self::SnapshotUnread => "Retry the snapshot check (votes saved)",
            Self::Interrupted => "Run it again. It may hold for a human",
            Self::VoteNotSaved => "A vote could not be saved. The next run may hold for a human",
        }
    }
}

/// Which prompt a review was rendered with (#403).
///
/// Recorded on the review and printed with it, because a fallback to the
/// whole PR is otherwise invisible: the review looks the same, costs a
/// whole-PR read, and nothing says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewRound {
    /// The first-round prompt: the whole PR, `git diff <base>...<head>`.
    Whole { why: WholePrReason },
    /// The later-round prompt: `git diff <last_judged_head>..<head>` first.
    Later { last_judged_head: String },
}

impl ReviewRound {
    /// One line for the text reports.
    pub fn describe(&self) -> String {
        match self {
            Self::Whole { why } => format!("whole PR ({})", why.describe()),
            Self::Later { last_judged_head } => format!(
                "later round (new commits read from {})",
                last_judged_head.chars().take(12).collect::<String>()
            ),
        }
    }
}

/// Why a review read the whole PR rather than the commits since the last
/// judged review (#403). `later_round_context` holds the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WholePrReason {
    /// The head under review could not be resolved to a commit.
    HeadUnresolved,
    /// No earlier review of this PR judged it: this is the first round.
    NoEarlierJudgedReview,
    /// The last judged review did not classify the whole diff.
    LastJudgedClassMissing,
    /// The last judged review recorded no base branch.
    LastJudgedBaseUnrecorded,
    /// The last judged review read another base: the PR was retargeted.
    BaseChangedSinceLastJudged,
    /// The last judged review recorded no head.
    LastJudgedHeadUnrecorded,
    /// The last judged review read this same head: there are no new commits.
    SameHeadAsLastJudged,
    /// Git says the last judged head is not an ancestor of this head: a
    /// force-push rewrote the branch.
    LastJudgedHeadNotAnAncestor,
    /// A merge commit lies between the last judged head and this head, so
    /// the diff between them holds whatever the merge brought in.
    MergeSinceLastJudgedHead,
    /// Git could not answer (the checkout lacks a commit, a recorded head is
    /// not a commit SHA, or git failed). The error is logged.
    AncestryUnreadable,
}

impl WholePrReason {
    /// A short phrase for the text reports and the log.
    pub fn describe(self) -> &'static str {
        match self {
            Self::HeadUnresolved => "the head under review could not be resolved",
            Self::NoEarlierJudgedReview => "no earlier judged review of this PR",
            Self::LastJudgedClassMissing => "the last judged review had no risk class",
            Self::LastJudgedBaseUnrecorded => "the last judged review recorded no base",
            Self::BaseChangedSinceLastJudged => "the last judged review read another base",
            Self::LastJudgedHeadUnrecorded => "the last judged review recorded no head",
            Self::SameHeadAsLastJudged => "the last judged review read this same head",
            Self::LastJudgedHeadNotAnAncestor => {
                "the last judged head is not an ancestor of this head"
            }
            Self::MergeSinceLastJudgedHead => {
                "a merge commit lies between the last judged head and this head"
            }
            Self::AncestryUnreadable => {
                "git could not tell whether the last judged head is an ancestor of this head"
            }
        }
    }
}

/// What became of a review's follow-up comment (#403).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FollowUpComment {
    Posted,
    /// `gh pr comment` failed — or, for a retried post, so did the re-read
    /// of the PR that must precede it. Reported, and retried by the next
    /// `advance` pass that finds the PR still at the reviewed head (#408):
    /// nothing records it as posted, so [`unposted_follow_ups`] still owes
    /// it.
    Failed {
        /// The failure as [`MemoryError`] prints it (its own prefix, the
        /// command, and `gh`'s stderr), scrubbed and cut to
        /// [`MAX_LINEAGE_FIELD_CHARS`].
        error: String,
    },
}

/// A follow-up an `advance` pass posted for a review an earlier pass, or the
/// standalone `review` command, recorded (#408).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FollowUpRetry {
    /// The drawer of the review the follow-up belongs to.
    pub review_drawer_id: String,
    pub comment: FollowUpComment,
}

impl FollowUpRetry {
    /// The one line `advance` prints for this post without `--json`. A
    /// failed post's error is cut as [`PrReview::advance_lines`] cuts it.
    pub fn advance_line(&self) -> String {
        match &self.comment {
            FollowUpComment::Posted => format!(
                "follow-up of the earlier review {}: posted as a PR comment",
                self.review_drawer_id
            ),
            FollowUpComment::Failed { error } => format!(
                "follow-up of the earlier review {}: NOT posted as a PR comment ({}) — the next pass retries it",
                self.review_drawer_id,
                one_line(error, MAX_ADVANCE_LINE_ERROR_CHARS)
            ),
        }
    }
}

/// The longest follow-up text a comment quotes, after scrubbing.
const MAX_FOLLOW_UP_CHARS: usize = 4_000;

/// The longest follow-up comment body, everything included. Room for the
/// text, two fences that can each be one backtick longer than it, and the
/// fixed prose, so the bound never cuts the closing fence off — and far
/// under GitHub's 65,536-character comment limit.
const MAX_FOLLOW_UP_COMMENT_CHARS: usize = 3 * MAX_FOLLOW_UP_CHARS + 1_000;

/// The PR comment carrying a judged review's non-blocking follow-up (#403),
/// or `None` when there is nothing to post.
///
/// The reviewer's text is scrubbed and bounded, then fenced with one more
/// backtick than its longest backtick run and never fewer than three, so
/// nothing it quotes from the diff renders as markdown or notifies an
/// `@`-mentioned account. Only the text is scrubbed: scrubbing the assembled
/// body let a text ending in `some_key:` take the closing fence for that
/// key's value and redact it. When the text was cut, here or (`already_cut`)
/// by the caller, a line under the fence says so.
///
/// `head_sha` is quoted only when it is a full hexadecimal commit SHA: it
/// comes from `gh`, unvalidated, and anything else is left out rather than
/// placed in the comment's markdown. Opens no issues: a person reads the
/// comment and decides.
pub(crate) fn render_follow_up_comment(
    pr_number: u64,
    head_sha: Option<&str>,
    follow_up: Option<&str>,
    already_cut: bool,
) -> Option<String> {
    let text = follow_up.map(str::trim).filter(|t| !t.is_empty())?;
    let scrubbed = scrub_and_bound(text, MAX_FOLLOW_UP_CHARS);
    let text = scrubbed.text;
    let longest_run = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run.max(2) + 1);
    let at = head_sha
        .filter(|sha| matches!(sha.len(), 40 | 64) && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|sha| format!(" at `{}`", &sha[..12]))
        .unwrap_or_default();
    let cut = if scrubbed.truncated || already_cut {
        format!("\n(The follow-up was cut to {MAX_FOLLOW_UP_CHARS} characters.)\n")
    } else {
        String::new()
    };
    let body = format!(
        "{marker}\n**Autopilot review follow-up for PR #{pr_number}{at}**\n\n\
         The reviewer noted these non-blocking findings that did not change \
         the verdict. Autopilot has opened no issue for them.\n\n\
         {fence}text\n{text}\n{fence}\n{cut}",
        marker = super::blocked::AUTOPILOT_COMMENT_MARKER,
    );
    // Bounded, not scrubbed again: see above. The parts cannot reach the
    // bound (see `MAX_FOLLOW_UP_COMMENT_CHARS`); this is the backstop.
    Some(body.chars().take(MAX_FOLLOW_UP_COMMENT_CHARS).collect())
}

/// Why [`review_pr`] declined to launch a reviewer at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewRefusal {
    /// The day's priced spend has already reached the ceiling.
    DailyBudgetExhausted,
    /// The day's *unpriced* invocation count has reached its ceiling.
    ///
    /// This is the bound that actually holds for a Codex reviewer, and it
    /// exists because the dollar one does not: an unpriced invocation never
    /// moves `total_cost_usd`, so a reviewer-only workload could run
    /// forever under a dollar cap that can never be reached. A spend that
    /// cannot be measured in dollars has to be bounded in invocations or it
    /// is not bounded at all. See
    /// [`ReviewRequest::max_unpriced_reviews_per_day`].
    UnpricedReviewCapReached,
    /// A structured review batch cannot fund a new launch after UTC rollover.
    ReservationExpired,
}

impl PrReview {
    /// Whether a reviewer process was actually launched.
    pub fn dispatched(&self) -> bool {
        self.dispatched.unwrap_or_else(|| self.refusal.is_none())
    }

    /// The plain-text report `ironmem autopilot review` prints without
    /// `--json`, newline-terminated: the issue and PR, then one indented
    /// entry per field. The verdict, diff risk class and decision are always
    /// printed (an absent verdict or class prints `None`). The refusal,
    /// reason, follow-up, round, token and record entries are left out when
    /// there is nothing to say. A follow-up that was cut
    /// (`follow_up_truncated`) is followed by a line saying so, as the PR
    /// comment and the `--json` report say it.
    ///
    /// The reason and the follow-up (#403) are the reviewer's text, already
    /// scrubbed by [`review_pr`]. Here their control, bidirectional and
    /// zero-width characters are dropped
    /// and their later lines are indented six spaces, past the report's own
    /// two-space fields, so no part of them reads as a report field or
    /// reaches the terminal as an escape sequence (`report_entry`). The
    /// standalone command posts no comment, so without `--json` this entry
    /// is where the person who ran it sees the follow-up; it is also stored
    /// in the review's drawer, and the next `advance` pass that finds the PR
    /// at this head posts it (#408). A review that must run again
    /// ([`PrReview::retry`]) has no drawer yet, so its follow-up is only in
    /// this report.
    pub fn text_report(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Issue {} PR #{}",
            self.issue.canonical(),
            self.pr_number
        );
        if let Some(refusal) = &self.refusal {
            let which = if self.has_votes() {
                "the next reviewer was"
            } else {
                "reviewer:"
            };
            let _ = writeln!(out, "  {which} not dispatched ({refusal:?})");
        } else if self.outcome.timed_out {
            let _ = writeln!(out, "  reviewer: timed out");
        }
        let _ = writeln!(out, "  verdict: {:?}", self.outcome.verdict);
        let _ = writeln!(out, "  diff risk class: {:?}", self.outcome.risk_class);
        if let Some(reason) = &self.outcome.reason {
            let _ = writeln!(out, "  reason: {}", report_entry(reason));
        }
        if let Some(follow_up) = self
            .outcome
            .follow_up
            .as_deref()
            .map(report_entry)
            .filter(|t| !t.is_empty())
        {
            let _ = writeln!(out, "  follow-up (non-blocking): {follow_up}");
            if self.follow_up_truncated {
                let _ = writeln!(
                    out,
                    "  follow-up was cut to {MAX_LINEAGE_FIELD_CHARS} characters"
                );
            }
        }
        if let Some(round) = &self.round {
            let _ = writeln!(out, "  round: {}", round.describe());
        }
        if let Some(usage) = &self.outcome.token_usage {
            let _ = writeln!(
                out,
                "  tokens: {} in ({} cached), {} out — no price reported by Codex",
                usage.input_tokens, usage.cached_input_tokens, usage.output_tokens
            );
        }
        let _ = writeln!(out, "  decision: {:?}", self.decision);
        if let Some(id) = &self.record_drawer_id {
            let _ = writeln!(out, "  recorded: {id}");
        }
        if let Some(report) = &self.evidence {
            let _ = writeln!(out, "{}", report.text());
        }
        out
    }

    /// Whether an earlier reviewer already voted in this round.
    fn has_votes(&self) -> bool {
        self.evidence
            .as_ref()
            .is_some_and(|e| !e.reviewers.is_empty())
    }

    /// The lines `ironmem autopilot advance` prints for this review without
    /// `--json`, unindented: the verdict and decision (or why no reviewer
    /// ran), which prompt the reviewer was given (#403: the whole PR and
    /// why, or a later round), then what became of the follow-up comment
    /// when there was one to post. A failed post is named here because the
    /// pass does not stop for it, and the text output would otherwise read
    /// like a pass whose review had no follow-up.
    ///
    /// Each reviewer that asked for changes gets a `review reason (<role>):`
    /// line. Without one, a single `review reason:` line says why a hosted
    /// review asked for changes, or why there is no verdict.
    ///
    /// Every entry is one line. The failed post's error is the
    /// [`MemoryError`] text, which ends with `gh`'s stderr and can span
    /// lines, so its control characters become spaces and it is cut to
    /// `MAX_ADVANCE_LINE_ERROR_CHARS` (300); `follow_up_comment` under `--json`
    /// carries up to [`MAX_LINEAGE_FIELD_CHARS`] of it. The line ends with the id of the
    /// review's drawer, where the follow-up text is, because the text
    /// output prints the follow-up nowhere else.
    pub fn advance_lines(&self) -> Vec<String> {
        let mut lines = vec![match &self.refusal {
            // Named rather than folded into the verdict line: a ceiling
            // that refused the review is "retry when the day rolls over",
            // and the pass stops the issue here rather than letting the
            // merge report it as unreviewed.
            // An earlier reviewer may already have voted this round.
            Some(refusal) if self.has_votes() => {
                format!("review: incomplete, the next reviewer was NOT dispatched ({refusal:?}) — the merge was not attempted")
            }
            Some(refusal) => {
                format!("review: NOT dispatched ({refusal:?}) — the merge was not attempted")
            }
            None if self.outcome.timed_out => format!("review: timed out / {:?}", self.decision),
            None => format!("review: {:?} / {:?}", self.outcome.verdict, self.decision),
        }];
        let objections = self
            .evidence
            .iter()
            .flat_map(|e| &e.reviewers)
            .filter(|r| r.verdict == ReviewVerdict::NeedsChanges && !r.reason.is_empty())
            .collect::<Vec<_>>();
        if !objections.is_empty() {
            // One line each, so a long objection cannot hide another.
            for r in objections {
                lines.push(format!(
                    "review reason ({:?}): {}",
                    r.slot,
                    one_line(&r.reason, MAX_ADVANCE_LINE_ERROR_CHARS)
                ));
            }
            // An objection does not explain why another reviewer is missing.
            if let Some(a) = self.assessment.as_ref().filter(|a| {
                self.refusal.is_none() && self.retry.is_none() && !a.missing_or_skipped.is_empty()
            }) {
                lines.push(format!(
                    "review incomplete: {}",
                    one_line(
                        &a.missing_or_skipped.join("; "),
                        MAX_ADVANCE_LINE_ERROR_CHARS
                    )
                ));
            }
        } else if self.refusal.is_none()
            && ((self.outcome.verdict == Some(ReviewVerdict::NeedsChanges)
                && self.evidence.as_ref().is_none_or(|e| e.hosted.is_some()))
                || (self.round.is_none() && self.outcome.risk_class.is_none())
                || self.assessment.as_ref().is_some_and(|a| {
                    !a.missing_or_skipped.is_empty()
                        || (self.outcome.verdict.is_none() && self.outcome.process_success)
                }))
        {
            if let Some(reason) = &self.outcome.reason {
                lines.push(format!(
                    "review reason: {}",
                    one_line(reason, MAX_ADVANCE_LINE_ERROR_CHARS)
                ));
            }
        }
        if let Some(retry) = &self.retry {
            lines.push(format!(
                "review incomplete: {}",
                one_line(&retry.detail, MAX_ADVANCE_LINE_ERROR_CHARS)
            ));
        }
        if let Some(round) = &self.round {
            lines.push(format!("round: {}", round.describe()));
        }
        match &self.follow_up_comment {
            None => {}
            Some(FollowUpComment::Posted) => {
                lines.push("follow-up: posted as a PR comment".to_string());
            }
            Some(FollowUpComment::Failed { error }) => {
                let error = one_line(error, MAX_ADVANCE_LINE_ERROR_CHARS);
                // A review whose comment failed was recorded, so the id is
                // there; without one there is no drawer to point at.
                let drawer = self
                    .record_drawer_id
                    .as_deref()
                    .map(|id| {
                        format!(
                            " — its text is in the review's drawer {id}, and the next pass retries it"
                        )
                    })
                    .unwrap_or_default();
                lines.push(format!(
                    "follow-up: NOT posted as a PR comment ({error}){drawer}"
                ));
            }
        }
        lines
    }
}

/// The longest error [`PrReview::advance_lines`] quotes on its failed-post
/// line, in characters. Enough for the command and `gh`'s first line of
/// stderr, which names the failure; the `--json` report carries more.
const MAX_ADVANCE_LINE_ERROR_CHARS: usize = 300;

/// A reviewer's text as one entry of [`PrReview::text_report`]: a tab becomes
/// a space, every other control character is dropped, every line break (a newline, a carriage
/// return, or one of Unicode's line and paragraph separators) starts a new
/// line, blank lines go, and each line after the first is indented six
/// spaces. The report's own fields sit at two, so reviewer text can neither
/// forge one nor send the terminal an escape sequence.
fn report_entry(text: &str) -> String {
    text.split(is_line_break)
        .map(|line| {
            line.chars()
                // Dropped, it could join the halves of a secret.
                .map(|c| if c == '\t' { ' ' } else { c })
                .filter(|c| !c.is_control() && !crate::sanitize::is_forgeable_invisible(*c))
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n      ")
}

/// Whether `c` ends a line in a terminal or a markdown renderer.
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// `text` as one line of at most `max_chars` characters: every control
/// character (a newline, a tab, an escape) becomes a space, bidirectional
/// and zero-width characters are dropped, runs of
/// whitespace collapse to one space, and a cut is marked with `…`, which
/// counts toward the bound.
fn one_line(text: &str, max_chars: usize) -> String {
    let flat: String = text
        .chars()
        .filter(|c| !crate::sanitize::is_forgeable_invisible(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let mut cut: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

fn serialize_issue<S>(issue: &IssueRef, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&issue.canonical())
}

/// What the earlier judged reviews of a PR already covered (#403): the
/// inputs of a later round's prompt.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LaterRoundContext {
    /// The head the most recent judged review of this PR read.
    pub(super) last_judged_head: String,
    /// The head now under review. `last_judged_head` is a strict ancestor
    /// of it, with no merge commit between them.
    head_sha: String,
    /// Whether that most recent judged review returned `needs_changes`.
    /// When it passed, the commits since are not a fix for anything it
    /// found, and the prompt says so.
    last_review_asked_for_changes: bool,
    /// The `reason` of every judged review of this PR against the base now
    /// under review that returned `needs_changes`, oldest first. A pass's
    /// reason is not a finding and is left out, as is a review against
    /// another base or one that recorded no base.
    earlier_findings: Vec<String>,
    /// The non-empty `follow_up` of every judged review against that base,
    /// whatever its verdict, oldest first.
    earlier_follow_ups: Vec<String>,
}

impl LaterRoundContext {
    pub(super) fn structured_context(&self) -> String {
        use crate::autopilot::review_prompt::quote_earlier;
        let job = if self.last_review_asked_for_changes {
            "Verify the fix against the earlier findings."
        } else {
            "Check the new commits for reopened findings."
        };
        format!(
            "Later round from {} to {}. {job}\n{}{}",
            self.last_judged_head,
            self.head_sha,
            quote_earlier(&self.earlier_findings, "finding").unwrap_or_default(),
            quote_earlier(&self.earlier_follow_ups, "follow-up").unwrap_or_default()
        )
    }

    fn prompt_inputs(&self) -> super::review_prompt::LaterRound<'_> {
        super::review_prompt::LaterRound {
            last_judged_head: &self.last_judged_head,
            head_sha: &self.head_sha,
            last_review_asked_for_changes: self.last_review_asked_for_changes,
            earlier_reasons: &self.earlier_findings,
            earlier_follow_ups: &self.earlier_follow_ups,
        }
    }
}

/// Whether reviewing `head_sha` is a later round of `request`'s PR (#403):
/// `Ok` with what the earlier rounds said, or `Err` with why the whole PR is
/// reviewed instead.
///
/// A later round needs all of: an earlier review of **this** PR that judged
/// (including individual structured votes on a hold, excluding failed runs), a recorded head on
/// the most recent one, a recorded base on it equal to the base under review,
/// that head being a strict ancestor of the one under review in the
/// reviewer's checkout, and no merge commit between the two. Anything else —
/// no judged review, an unresolved head, an unrecorded head or base, a
/// retargeted PR (the new base exposes code no round judged), a force-push
/// that rewrote the head, a checkout that lacks it, the same head again
/// (there are no new commits to read), or the base merged into the branch
/// since (the diff from the last judged head would then hold everything the
/// merge brought in) — is round 1, which reviews the whole PR as before, and
/// each has its own [`WholePrReason`]. A git failure is logged here and is
/// round 1 too.
///
/// The most recent judged review may have **passed**: a push after a pass is
/// still a later round. Only the reasons of rounds that returned
/// `needs_changes` are quoted as findings, and only reviews against the
/// current base are quoted at all.
pub(super) fn later_round_context(
    db: &Database,
    request: &ReviewRequest,
    head_sha: Option<&str>,
) -> Result<Result<LaterRoundContext, WholePrReason>, MemoryError> {
    let Some(head_sha) = head_sha else {
        return Ok(Err(WholePrReason::HeadUnresolved));
    };
    // Filtered on the canonical issue as well as the PR, because
    // `repo_slug` collapses `owner/repo` and `owner-repo` onto one entity.
    // Compared ignoring ASCII case, as `merge::latest_review_for_pr` does:
    // the entity is keyed on a lowercased name, so `ironrace/IronMem` and
    // `ironrace/ironmem` read each other's reviews, and an exact comparison
    // would drop a genuine earlier round and restart at round one.
    let canonical = request.issue.canonical();
    let mut judged: Vec<_> = review_bodies(db, request.issue)?
        .into_iter()
        .rev() // review_bodies is newest first
        .map(|(_, _, body)| body)
        .filter(|r| {
            r.issue.eq_ignore_ascii_case(&canonical)
                && r.pr_number == request.pr_number
                && r.has_context()
        })
        .collect();
    // The most recent judged review must have read this same base: after a
    // retarget, `last_judged_head..head` omits code the new base exposes,
    // and a finding there would be wrongly downgraded to a follow-up. An
    // unrecorded base (a review recorded before the base was) cannot vouch
    // for it either.
    let Some(last) = judged.last() else {
        return Ok(Err(WholePrReason::NoEarlierJudgedReview));
    };
    if last.risk_class.is_none() && last.held_votes.is_empty() {
        return Ok(Err(WholePrReason::LastJudgedClassMissing));
    }
    match last.base_branch.as_deref() {
        None => return Ok(Err(WholePrReason::LastJudgedBaseUnrecorded)),
        Some(base) if base != request.base_branch => {
            return Ok(Err(WholePrReason::BaseChangedSinceLastJudged));
        }
        Some(_) => {}
    }
    let Some(last_judged_head) = last.head_sha.clone() else {
        return Ok(Err(WholePrReason::LastJudgedHeadUnrecorded));
    };
    let last_review_asked_for_changes = last.has_objection();
    if last_judged_head.eq_ignore_ascii_case(head_sha) {
        return Ok(Err(WholePrReason::SameHeadAsLastJudged));
    }
    // "Git said no" and "git could not say" are both round 1, but only the
    // second is a fault worth a warning.
    let unreadable = |e: MemoryError| {
        tracing::warn!(
            error = %scrub_and_bound(&e.to_string(), MAX_LINEAGE_FIELD_CHARS).text,
            "autopilot could not compare the last judged head with the head under review; reviewing the whole PR"
        );
        WholePrReason::AncestryUnreadable
    };
    match super::worktree::commit_is_ancestor(request.repo_dir, &last_judged_head, head_sha) {
        Ok(true) => {}
        Ok(false) => return Ok(Err(WholePrReason::LastJudgedHeadNotAnAncestor)),
        Err(e) => return Ok(Err(unreadable(e))),
    }
    match super::worktree::merge_commit_between(request.repo_dir, &last_judged_head, head_sha) {
        Ok(false) => {}
        Ok(true) => return Ok(Err(WholePrReason::MergeSinceLastJudgedHead)),
        Err(e) => return Ok(Err(unreadable(e))),
    }
    judged.retain(|r| r.base_branch.as_deref() == Some(request.base_branch));
    let mut earlier_findings = Vec::new();
    let mut earlier_follow_ups = Vec::new();
    for review in judged {
        if review.has_objection() {
            earlier_findings.extend(review.reason);
        }
        earlier_follow_ups.extend(review.follow_up.filter(|text| !text.trim().is_empty()));
    }
    // An earlier version may have stored them with less scrubbing.
    for text in earlier_findings.iter_mut().chain(&mut earlier_follow_ups) {
        *text = super::scrub::scrub_joined(text, super::scrub::scrub_secrets).0;
    }
    Ok(Ok(LaterRoundContext {
        last_judged_head,
        head_sha: head_sha.to_string(),
        last_review_asked_for_changes,
        earlier_findings,
        earlier_follow_ups,
    }))
}

/// Review one PR end to end: pre-authorize against the daily ledger, run the
/// reviewer, bank its (unpriced) spend, append a lineage record, and return
/// the merge decision.
///
/// # Budget refusal is not a hold reason
///
/// When either ceiling is reached, no reviewer runs and the returned
/// decision is [`HoldReason::ReviewerDidNotRun`] — correctly, since nothing
/// reviewed the diff — with [`PrReview::refusal`] distinguishing it from a
/// reviewer that launched and failed. The spec's "reviewer fails to run ⇒
/// not reviewed ⇒ no auto-merge" holds either way; the field exists so a
/// Lead can tell "retry when the day rolls over" from "something is broken".
///
/// Unlike an IC dispatch, this cannot *pre*-authorize the invocation's own
/// ceiling, because `codex exec` has none to set. See the module doc's
/// *Reviewer spend is unpriced*.
pub fn review_pr(
    db: &Database,
    runner: &mut dyn ReviewRunner,
    request: &ReviewRequest,
) -> Result<PrReview, MemoryError> {
    validate_repo(&request.issue.repo)?;
    // Same check `run::RunConfig::validate` applies, for the same reason: a
    // NaN ceiling makes every `spent_today >= daily_budget_usd` comparison
    // false, so the dollar bound silently disappears instead of failing
    // closed. A caller must not be able to spell "no ceiling" by accident.
    if !request.daily_budget_usd.is_finite() || request.daily_budget_usd <= 0.0 {
        return Err(MemoryError::Config(
            "daily_budget_usd must be a finite, positive number".into(),
        ));
    }

    let today = super::today_utc();
    let ledger = super::budget::get_daily_spend(db, &today)?;
    let spent_today = ledger.as_ref().map(|e| e.total_cost_usd).unwrap_or(0.0);
    let unpriced_today = ledger
        .as_ref()
        .map(|e| e.unpriced_review_count)
        .unwrap_or(0);

    // Two ceilings, because one of them cannot see the reviewer at all: an
    // unpriced invocation never moves `total_cost_usd`, so a dollar cap alone
    // would let a reviewer-only workload run unbounded forever under a budget
    // it can never reach.
    let refusal = if spent_today >= request.daily_budget_usd {
        Some(ReviewRefusal::DailyBudgetExhausted)
    } else if unpriced_today >= request.max_unpriced_reviews_per_day {
        Some(ReviewRefusal::UnpricedReviewCapReached)
    } else {
        None
    };
    if let Some(refusal) = refusal {
        let outcome = ReviewOutcome::did_not_run();
        let decision = decide_merge(
            request.gate_green,
            request.dispatch_class,
            outcome.judgment(),
        );
        return Ok(PrReview {
            assessment: None,
            dispatched: None,
            checked: false,
            evidence: None,
            issue: request.issue.clone(),
            pr_number: request.pr_number,
            outcome,
            decision,
            record_drawer_id: None,
            refusal: Some(refusal),
            follow_up_comment: None,
            retry: None,
            follow_up_truncated: false,
            round: None,
        });
    }

    let remote = runner.remote_review(request);
    let (head_sha, round, outcome, launched) = if let Some((head, outcome)) = remote {
        // A hosted failure before resolving the PR head still counts as an
        // attempt at the caller's pinned target. A judged result must have
        // its own authoritative head, and an unpinned failure stays unknown.
        let head = if !outcome.judged() {
            head.or_else(|| request.head_sha.clone())
        } else {
            head
        };
        (head, None, outcome, true)
    } else {
        // Resolved here, not by the caller: every input is already in `request`,
        // so a caller cannot get it wrong by omission. `None` survives as
        // "unknown", which rung 6 holds on.
        let head_sha = request
            .head_sha
            .clone()
            .or_else(|| super::worktree::resolve_commit(request.repo_dir, request.head_branch));

        let later = later_round_context(db, request, head_sha.as_deref())?;
        let round = match &later {
            Ok(later) => ReviewRound::Later {
                last_judged_head: later.last_judged_head.clone(),
            },
            Err(why) => {
                // The first review of a PR is the ordinary case; any other
                // reason is a narrower prompt that was not used.
                if *why == WholePrReason::NoEarlierJudgedReview {
                    tracing::debug!(
                        reason = why.describe(),
                        "autopilot review reads the whole PR"
                    );
                } else {
                    tracing::info!(
                        reason = why.describe(),
                        "autopilot review fell back to the whole PR"
                    );
                }
                ReviewRound::Whole { why: *why }
            }
        };
        let prompt = super::review_prompt::render(&super::review_prompt::ReviewPromptInputs {
            issue: request.issue,
            pr_number: request.pr_number,
            base_branch: request.base_branch,
            head_branch: request.head_branch,
            dispatch_class: request.dispatch_class,
            gate_commands: request.gate_commands,
            later_round: later.as_ref().ok().map(LaterRoundContext::prompt_inputs),
        });

        // A reviewer that fails to launch is not an error for this function: it
        // is the spec's "treated as NOT reviewed", which must still be recorded
        // and held on rather than propagated as an `Err` a caller might retry
        // into an unbounded loop.
        let (outcome, launched) = match runner.review(request.repo_dir, &prompt) {
            Ok(outcome) => (outcome, true),
            Err(e) => {
                tracing::warn!(error = %e, "autopilot reviewer failed to run; treating as NOT reviewed");
                (ReviewOutcome::did_not_run(), false)
            }
        };

        (head_sha, Some(round), outcome, launched)
    };

    // Bank the invocation before deciding anything with it: a review that
    // ran cost money whatever its verdict, and rung 4 banks failed dispatches
    // for the same reason.
    //
    // An `Err` from the runner is the one case that banks *nothing*. Per the
    // [`ReviewRunner`] error contract every such failure happens before the
    // process is spawned, so no tokens were spent — and the unpriced counter
    // is the only bound on reviewer spend that actually holds, so charging a
    // never-launched reviewer against it would let a broken `codex` exhaust
    // the day's reviews for free. Rung 4 draws the same line for the same
    // reason (`run::run_issue`'s dispatch-error arm banks no cost), and the
    // `refusal` field's "retry tomorrow vs. something is broken" distinction
    // only survives if a broken reviewer never turns into a budget refusal.
    if launched {
        match outcome.total_cost_usd {
            // A price only counts as a price if it is one. A harness that
            // reports a negative, NaN, or infinite figure has told us nothing
            // usable, and `accumulate_daily_spend` rejects all three — which
            // would turn a review that actually ran into an `Err` that
            // discards its record *and* its merge decision. Routing it to the
            // unpriced counter instead keeps this module's whole thesis
            // intact: unknown is recorded as unknown, never as free.
            Some(cost) if cost.is_finite() && cost >= 0.0 => {
                super::budget::accumulate_daily_spend(db, &today, cost)?;
            }
            Some(cost) => {
                tracing::warn!(
                    cost,
                    "autopilot reviewer reported an unusable price; banking it as unpriced"
                );
                super::budget::record_unpriced_review(db, &today)?;
            }
            None => {
                super::budget::record_unpriced_review(db, &today)?;
            }
        }
    }

    let decision = decide_merge(
        request.gate_green,
        request.dispatch_class,
        outcome.judgment(),
    );
    let recorded = record_review(
        db,
        &ReviewRecord {
            issue: request.issue.clone(),
            pr_number: request.pr_number,
            dispatch_class: request.dispatch_class.to_string(),
            head_sha,
            base_branch: Some(request.base_branch.to_string()),
            outcome: outcome.clone(),
            decision: decision.clone(),
            round: round.clone(),
        },
    )?;

    // Scrubbed on the way out, as the record was on the way in: a reason or
    // follow-up quotes the diff and can carry whatever the diff carried,
    // and the caller prints it, logs it or posts it. Done here so no caller
    // can forget to.
    let mut outcome = outcome;
    if let Some(reason) = outcome.reason.take() {
        outcome.reason = Some(scrub_and_bound(&reason, MAX_LINEAGE_FIELD_CHARS).text);
    }
    let mut follow_up_truncated = false;
    if let Some(follow_up) = outcome.follow_up.take() {
        let scrubbed = scrub_and_bound(&follow_up, MAX_LINEAGE_FIELD_CHARS);
        follow_up_truncated = scrubbed.truncated;
        outcome.follow_up = Some(scrubbed.text);
    }

    Ok(PrReview {
        assessment: None,
        dispatched: None,
        checked: false,
        evidence: None,
        issue: request.issue.clone(),
        pr_number: request.pr_number,
        outcome,
        decision,
        record_drawer_id: Some(recorded.drawer_id),
        refusal: None,
        follow_up_comment: None,
        retry: None,
        follow_up_truncated,
        round,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_reviewer_classless_needs_changes_holds_for_findings() {
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.verdict = Some(ReviewVerdict::NeedsChanges);
        outcome.risk_class = None;
        assert_eq!(
            decide_merge(true, "documentation", outcome.judgment()),
            MergeDecision::HoldForHuman(HoldReason::NeedsChanges)
        );
    }

    #[test]
    fn a_reviewer_binary_is_never_found_through_a_relative_path_entry() {
        for harness in [
            crate::launcher::Harness::Codex,
            crate::launcher::Harness::Muse,
        ] {
            let (_planted, relative) =
                super::super::run::planted_relative_path_entry(harness.binary());
            let err = reviewer_binary_in(harness, relative.as_os_str()).unwrap_err();
            assert!(matches!(err, MemoryError::NotFound(_)), "{err}");
        }
    }

    // ── risk classes ────────────────────────────────────────────────────

    #[test]
    fn the_spec_s_four_low_risk_classes_are_the_only_low_risk_ones() {
        for class in [
            RiskClass::Documentation,
            RiskClass::DependencyBump,
            RiskClass::MechanicalRename,
            RiskClass::TestOnly,
        ] {
            assert!(class.is_low_risk(), "{} must be low risk", class.as_str());
        }
        for class in [
            RiskClass::Logic,
            RiskClass::Protocol,
            RiskClass::Security,
            RiskClass::PublicApi,
        ] {
            assert!(
                !class.is_low_risk(),
                "{} must never be auto-mergeable",
                class.as_str()
            );
        }
    }

    #[test]
    fn every_schema_enum_value_round_trips_through_the_class_parser() {
        // The schema string and the enum are two independent lists; a value
        // in one and not the other means the Reviewer can return something
        // that parses to `None` and silently becomes a hold.
        let schema: serde_json::Value = serde_json::from_str(REVIEW_VERDICT_JSON_SCHEMA).unwrap();
        let values = schema["properties"]["risk_class"]["enum"]
            .as_array()
            .expect("schema must constrain risk_class to an enum");
        assert_eq!(values.len(), 8);
        for value in values {
            let s = value.as_str().unwrap();
            let parsed = RiskClass::from_schema_str(s)
                .unwrap_or_else(|| panic!("schema value {s} does not parse to a RiskClass"));
            assert_eq!(parsed.as_str(), s);
        }
    }

    #[test]
    fn every_schema_verdict_value_round_trips_through_the_verdict_parser() {
        let schema: serde_json::Value = serde_json::from_str(REVIEW_VERDICT_JSON_SCHEMA).unwrap();
        let values = schema["properties"]["verdict"]["enum"].as_array().unwrap();
        assert_eq!(values.len(), 2);
        for value in values {
            assert!(ReviewVerdict::from_schema_str(value.as_str().unwrap()).is_some());
        }
    }

    #[test]
    fn the_schema_requires_every_field_and_forbids_extras() {
        let schema: serde_json::Value = serde_json::from_str(REVIEW_VERDICT_JSON_SCHEMA).unwrap();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(required.contains(&"verdict"));
        assert!(required.contains(&"risk_class"));
        assert!(required.contains(&"reason"));
        // Codex's strict mode wants every property required, so "no
        // follow-up" is `null`, not an absent key (#403).
        assert!(required.contains(&"follow_up"));
        assert_eq!(
            schema["properties"]["follow_up"]["type"],
            serde_json::json!(["string", "null"])
        );
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(
            properties.len(),
            required.len(),
            "every property is required"
        );
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    }

    // ── argv ────────────────────────────────────────────────────────────

    fn sample_spec() -> ReviewSpec {
        ReviewSpec {
            model: None,
            prompt: "review this".to_string(),
            schema_path: PathBuf::from("/tmp/scratch/verdict-schema.json"),
            last_message_path: PathBuf::from("/tmp/scratch/last-message.txt"),
        }
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> &'a str {
        let idx = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("missing flag {flag} in argv: {args:?}"));
        &args[idx + 1]
    }

    #[test]
    fn argv_uses_the_non_interactive_exec_subcommand() {
        // A bare `codex` forwards to the interactive CLI, which would hang
        // with no TTY. `exec` must be the first argument.
        let args = build_argv(&sample_spec(), Path::new("/repo"));
        assert_eq!(args[0], "exec");
    }

    #[test]
    fn argv_sandboxes_the_reviewer_read_only() {
        // The spec's "read-only" is a sandbox property, not a prompt
        // suggestion. This is the flag that enforces it.
        let args = build_argv(&sample_spec(), Path::new("/repo"));
        assert_eq!(value_after(&args, "-s"), "read-only");
        assert!(
            !args
                .iter()
                .any(|a| a.contains("bypass") || a.contains("danger")),
            "reviewer must never be granted write or bypass access: {args:?}"
        );
    }

    #[test]
    fn argv_holds_no_state_and_emits_json_events() {
        let args = build_argv(&sample_spec(), Path::new("/repo"));
        assert!(args.contains(&"--ephemeral".to_string()));
        assert!(args.contains(&"--json".to_string()));
    }

    #[test]
    fn output_schema_is_passed_as_a_file_path_never_inline() {
        // The exact opposite of the IC dispatch schema, which rung 0
        // measured must be inline. Passing this one inline would be read as
        // a (nonexistent) path.
        let args = build_argv(&sample_spec(), Path::new("/repo"));
        let value = value_after(&args, "--output-schema");
        assert_eq!(value, "/tmp/scratch/verdict-schema.json");
        assert!(
            serde_json::from_str::<serde_json::Value>(value).is_err(),
            "schema must be a path here, not inline JSON"
        );
    }

    #[test]
    fn argv_points_the_reviewer_at_the_supplied_checkout() {
        let args = build_argv(&sample_spec(), Path::new("/repo/checkout"));
        assert_eq!(value_after(&args, "-C"), "/repo/checkout");
        assert_eq!(value_after(&args, "-o"), "/tmp/scratch/last-message.txt");
    }

    #[test]
    fn the_prompt_is_read_from_stdin_and_never_in_the_argv() {
        // `-`, after every flag *and every flag's value*: emitted between
        // `-m` and the model name it would be consumed as the model. The
        // prompt itself is never an argument, where `ps` would show it.
        let mut spec = sample_spec();
        spec.model = Some("gpt-5-codex".to_string());
        spec.prompt = "review this secret diff".to_string();
        let args = build_argv(&spec, Path::new("/repo"));
        assert_eq!(args.last().unwrap(), "-");
        assert!(
            !args.iter().any(|a| a.contains("review this secret diff")),
            "{args:?}"
        );
        assert_eq!(value_after(&args, "-m"), "gpt-5-codex");
    }

    /// The bounded run hands the reviewer its prompt on stdin, from a file
    /// only its owner can read.
    #[cfg(unix)]
    #[test]
    fn the_codex_reviewer_reads_its_prompt_from_a_private_file_on_stdin() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("seen");
        let bin = dir.path().join("codex");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\ncat > '{0}.stdin'\nfor a in \"$@\"; do echo \"$a\"; done > '{0}.argv'\nexit 0\n",
                out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = tempfile::tempdir().unwrap();
        run_review_bounded(
            &bin,
            repo.path(),
            None,
            "the prompt".into(),
            std::time::Duration::from_secs(10),
        )
        .unwrap();
        let stdin = std::fs::read_to_string(dir.path().join("seen.stdin")).unwrap();
        assert_eq!(stdin, "the prompt");
        let argv = std::fs::read_to_string(dir.path().join("seen.argv")).unwrap();
        assert!(!argv.contains("the prompt"), "{argv}");
        assert_eq!(argv.lines().last(), Some("-"));
    }

    #[test]
    fn a_model_is_passed_only_when_one_was_chosen() {
        let args = build_argv(&sample_spec(), Path::new("/repo"));
        assert!(!args.contains(&"-m".to_string()));

        let mut spec = sample_spec();
        spec.model = Some("gpt-5-codex".to_string());
        let args = build_argv(&spec, Path::new("/repo"));
        assert_eq!(value_after(&args, "-m"), "gpt-5-codex");
    }

    // ── parsing the verdict ─────────────────────────────────────────────

    #[test]
    fn parses_a_conforming_message() {
        let parsed = parse_review_message(
            r#"{"verdict":"pass","risk_class":"documentation","reason":"docs only"}"#,
        );
        assert_eq!(parsed.verdict, Some(ReviewVerdict::Pass));
        assert_eq!(parsed.risk_class, Some(RiskClass::Documentation));
        assert_eq!(parsed.reason.as_deref(), Some("docs only"));
        // A reply without `follow_up` — a typical Muse round-1 reply — still
        // parses, with no follow-up.
        assert_eq!(parsed.follow_up, None);
    }

    #[test]
    fn a_verdict_with_a_follow_up_parses_and_keeps_it() {
        let parsed = parse_review_message(
            r#"{"verdict":"pass","risk_class":"logic","reason":"fix resolves it","follow_up":"rename x in foo.rs:12"}"#,
        );
        assert_eq!(parsed.verdict, Some(ReviewVerdict::Pass));
        assert_eq!(parsed.risk_class, Some(RiskClass::Logic));
        assert_eq!(parsed.follow_up.as_deref(), Some("rename x in foo.rs:12"));

        // What Codex's strict schema produces when there is none.
        let parsed = parse_review_message(
            r#"{"verdict":"needs_changes","risk_class":"logic","reason":"r","follow_up":null}"#,
        );
        assert_eq!(parsed.verdict, Some(ReviewVerdict::NeedsChanges));
        assert_eq!(parsed.follow_up, None);
    }

    #[test]
    fn a_follow_up_of_any_other_type_is_no_verdict() {
        for message in [
            r#"{"verdict":"pass","risk_class":"logic","reason":"r","follow_up":3}"#,
            r#"{"verdict":"pass","risk_class":"logic","reason":"r","follow_up":["a"]}"#,
            r#"{"verdict":"pass","risk_class":"logic","reason":"r","follow_up":{"x":1}}"#,
        ] {
            assert_eq!(
                parse_review_message(message),
                ParsedReview::default(),
                "{message}"
            );
        }
    }

    #[test]
    fn tolerates_whitespace_and_a_code_fence() {
        let parsed = parse_review_message(
            "\n```json\n{\"verdict\":\"needs_changes\",\"risk_class\":\"logic\",\"reason\":\"off by one\"}\n```\n",
        );
        assert_eq!(parsed.verdict, Some(ReviewVerdict::NeedsChanges));
        assert_eq!(parsed.risk_class, Some(RiskClass::Logic));
    }

    #[test]
    fn prose_never_becomes_a_verdict() {
        // The whole point of --output-schema: no path infers a verdict from
        // text. Each of these must be a NoVerdict hold, not a guess.
        for message in [
            "",
            "Looks good to me, I'd merge it.",
            "PASS",
            "{\"verdict\":\"pass\"}", // no class
            "{\"risk_class\":\"documentation\",\"reason\":\"x\"}", // no verdict
            "{\"verdict\":\"looks_fine\",\"risk_class\":\"documentation\",\"reason\":\"x\"}",
            "{\"verdict\":\"pass\",\"risk_class\":\"trivial\",\"reason\":\"x\"}",
            "{\"verdict\":\"pass\",\"risk_class\":\"Documentation\",\"reason\":\"x\"}",
            "{truncated",
        ] {
            let parsed = parse_review_message(message);
            assert!(
                parsed.verdict.is_none() || parsed.risk_class.is_none(),
                "message must not yield a complete verdict: {message}"
            );
        }
    }

    // ── token accounting ────────────────────────────────────────────────

    #[test]
    fn reads_the_last_cumulative_token_count_from_the_event_stream() {
        let stdout = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":10,"output_tokens":20}}}}
not json at all
{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":300,"cached_input_tokens":40,"output_tokens":90}}}}
"#;
        let usage = parse_codex_token_usage(stdout).expect("usage must be found");
        assert_eq!(usage.input_tokens, 300);
        assert_eq!(usage.cached_input_tokens, 40);
        assert_eq!(usage.output_tokens, 90);
    }

    #[test]
    fn token_usage_is_found_regardless_of_envelope_depth() {
        // The parser searches by shape rather than by a fixed path, because
        // the `codex exec --json` envelope was not verified against a live
        // run. A version bump that moves the object must not silently zero
        // the accounting.
        let stdout = r#"{"msg":{"total_token_usage":{"input_tokens":5,"cached_input_tokens":1,"output_tokens":2}}}"#;
        let usage = parse_codex_token_usage(stdout).unwrap();
        assert_eq!(usage.input_tokens, 5);
    }

    #[test]
    fn absent_or_partial_token_accounting_is_unknown_not_zero() {
        assert_eq!(parse_codex_token_usage(""), None);
        assert_eq!(parse_codex_token_usage("{\"type\":\"other\"}\n"), None);
        // A partial object must not be reported as a complete count with
        // zeroed components.
        assert_eq!(
            parse_codex_token_usage(r#"{"total_token_usage":{"input_tokens":5}}"#),
            None
        );
    }

    // ── the merge decision ──────────────────────────────────────────────

    fn passing_outcome(class: RiskClass) -> ReviewOutcome {
        ReviewOutcome {
            verdict: Some(ReviewVerdict::Pass),
            risk_class: Some(class),
            reason: Some("looks correct".to_string()),
            follow_up: None,
            total_cost_usd: None,
            token_usage: None,
            timed_out: false,
            process_success: true,
        }
    }

    #[test]
    fn pass_plus_low_risk_plus_matching_class_is_the_only_way_to_merge() {
        let decision = decide_merge(
            true,
            "documentation",
            passing_outcome(RiskClass::Documentation).judgment(),
        );
        assert_eq!(
            decision,
            MergeDecision::EligibleForMerge {
                class: RiskClass::Documentation
            }
        );
        assert!(decision.is_eligible());
    }

    #[test]
    fn reviewer_needs_changes_means_no_merge() {
        // Spec Testing table: "Reviewer returns NEEDS CHANGES → no merge
        // occurs" — Goal 5, gates alone never authorize a merge.
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.verdict = Some(ReviewVerdict::NeedsChanges);
        assert_eq!(
            decide_merge(true, "documentation", outcome.judgment()),
            MergeDecision::HoldForHuman(HoldReason::NeedsChanges)
        );
    }

    #[test]
    fn a_reviewer_that_never_ran_means_no_merge() {
        // Spec Testing table: "Reviewer process fails to start → no merge
        // occurs. Infrastructure failure ≠ approval."
        assert_eq!(
            decide_merge(
                true,
                "documentation",
                ReviewOutcome::did_not_run().judgment()
            ),
            MergeDecision::HoldForHuman(HoldReason::ReviewerDidNotRun)
        );
    }

    #[test]
    fn a_reviewer_that_exited_non_zero_means_no_merge_even_with_a_pass_on_stdout() {
        // A process can flush a complete, schema-valid "pass" and then die.
        // Same guard as `DispatchOutcome::process_success` in rung 2.
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.process_success = false;
        assert_eq!(
            decide_merge(true, "documentation", outcome.judgment()),
            MergeDecision::HoldForHuman(HoldReason::ReviewerDidNotRun)
        );
    }

    #[test]
    fn a_reviewer_that_answered_nothing_usable_means_no_merge() {
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.verdict = None;
        assert_eq!(
            decide_merge(true, "documentation", outcome.judgment()),
            MergeDecision::HoldForHuman(HoldReason::NoVerdict)
        );

        // A verdict with no class is equally unusable: the class half of the
        // decision would have nothing to check.
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.risk_class = None;
        assert_eq!(
            decide_merge(true, "documentation", outcome.judgment()),
            MergeDecision::HoldForHuman(HoldReason::NoVerdict)
        );
    }

    #[test]
    fn a_high_risk_diff_waits_for_a_human_regardless_of_the_verdict() {
        // Spec: "Everything touching logic, protocol, security, or public
        // API opens a PR and waits for a human regardless of reviewer
        // verdict" — note this holds even when the Lead *also* classified it
        // that way, so the classes agree.
        for class in [
            RiskClass::Logic,
            RiskClass::Protocol,
            RiskClass::Security,
            RiskClass::PublicApi,
        ] {
            assert_eq!(
                decide_merge(true, class.as_str(), passing_outcome(class).judgment()),
                MergeDecision::HoldForHuman(HoldReason::HighRiskClass { class }),
                "{} must never auto-merge",
                class.as_str()
            );
        }
    }

    #[test]
    fn a_docs_dispatch_whose_diff_touches_logic_opens_a_pr_instead_of_merging() {
        // Spec Testing table, verbatim: "Dispatch class `docs`, diff touches
        // logic → PR, not merge. Double classification fails closed."
        let decision = decide_merge(
            true,
            "documentation",
            passing_outcome(RiskClass::Logic).judgment(),
        );
        assert_eq!(
            decision,
            MergeDecision::HoldForHuman(HoldReason::HighRiskClass {
                class: RiskClass::Logic
            })
        );
        assert!(!decision.is_eligible());
    }

    #[test]
    fn two_disagreeing_low_risk_classes_still_fail_closed() {
        // The subtler half of the same rule: both classes are low risk, so
        // neither guard above fires, but the spec says "Any mismatch between
        // the two ... fails closed to a human PR. Never merge on the stale
        // class."
        assert_eq!(
            decide_merge(
                true,
                "documentation",
                passing_outcome(RiskClass::TestOnly).judgment()
            ),
            MergeDecision::HoldForHuman(HoldReason::ClassMismatch {
                dispatch_class: "documentation".to_string(),
                diff_class: RiskClass::TestOnly,
            })
        );
    }

    #[test]
    fn an_unrecognized_dispatch_class_is_a_mismatch_not_a_wildcard() {
        // `ironmem autopilot run` defaults `--class` to "unclassified",
        // which is not a risk class at all. The safe reading is "we never
        // said what this was", so it can never match — a Lead that forgot to
        // classify cannot auto-merge by omission.
        assert_eq!(
            decide_merge(
                true,
                "unclassified",
                passing_outcome(RiskClass::Documentation).judgment()
            ),
            MergeDecision::HoldForHuman(HoldReason::ClassMismatch {
                dispatch_class: "unclassified".to_string(),
                diff_class: RiskClass::Documentation,
            })
        );
        assert!(!decide_merge(
            true,
            "",
            passing_outcome(RiskClass::Documentation).judgment()
        )
        .is_eligible());
        assert!(!decide_merge(
            true,
            "docs",
            passing_outcome(RiskClass::Documentation).judgment()
        )
        .is_eligible());
    }

    #[test]
    fn surrounding_whitespace_on_the_dispatch_class_is_not_a_mismatch() {
        // A CLI-supplied class can carry stray whitespace; that is a
        // formatting artifact, not a different class.
        assert!(decide_merge(
            true,
            "  documentation  ",
            passing_outcome(RiskClass::Documentation).judgment()
        )
        .is_eligible());
    }

    #[test]
    fn a_red_gate_is_never_rescued_by_a_reviewer_pass() {
        // Auto-merge is "on green *and* reviewer PASS" — both, not either.
        assert_eq!(
            decide_merge(
                false,
                "documentation",
                passing_outcome(RiskClass::Documentation).judgment()
            ),
            MergeDecision::HoldForHuman(HoldReason::GateNotGreen)
        );
    }

    // ── storage ─────────────────────────────────────────────────────────

    fn sample_record(issue: &IssueRef, reason: &str) -> ReviewRecord {
        let outcome = ReviewOutcome {
            verdict: Some(ReviewVerdict::NeedsChanges),
            risk_class: Some(RiskClass::Logic),
            reason: Some(reason.to_string()),
            follow_up: None,
            total_cost_usd: None,
            token_usage: Some(ReviewTokenUsage {
                input_tokens: 1200,
                cached_input_tokens: 300,
                output_tokens: 400,
            }),
            timed_out: false,
            process_success: true,
        };
        let decision = decide_merge(true, "documentation", outcome.judgment());
        ReviewRecord {
            issue: issue.clone(),
            pr_number: 322,
            dispatch_class: "documentation".to_string(),
            head_sha: Some("0".repeat(40)),
            base_branch: Some("main".to_string()),
            outcome,
            decision,
            round: None,
        }
    }

    #[test]
    fn two_reviews_of_the_same_pr_produce_two_drawers() {
        // The `logical_key` hazard, in this module's shape: a NEEDS CHANGES
        // review and a later PASS on the same PR are two facts. Even two
        // *identical* reviews must not collapse, since the drawer id is
        // content-derived.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);

        let first = record_review(&db, &sample_record(&issue, "same reason")).unwrap();
        let second = record_review(&db, &sample_record(&issue, "same reason")).unwrap();
        assert_ne!(first.drawer_id, second.drawer_id);

        let rows = db.get_drawers(Some(WING), Some(ROOM), usize::MAX).unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn a_review_is_reachable_from_its_issue_by_graph_traversal() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        record_review(&db, &sample_record(&issue, "off by one")).unwrap();

        let reviews = reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].pr_number, 322);
        assert_eq!(reviews[0].verdict, Some(ReviewVerdict::NeedsChanges));
        assert_eq!(reviews[0].risk_class, Some(RiskClass::Logic));

        // ...and via the raw KG primitive, the same one
        // `mcp__ironmem__kg_query` calls, to prove the traversal is not
        // hiding behind this module's own convenience wrapper.
        let kg = KnowledgeGraph::new(&db);
        let entity = kg
            .resolve_entity(&issue.entity_name(), Some(ISSUE_ENTITY_TYPE))
            .expect("issue entity must exist after a review is recorded");
        let edges = kg
            .query_entity_current(&entity.id, 50)
            .unwrap()
            .into_iter()
            .filter(|t| t.predicate == HAS_REVIEW_PREDICATE)
            .count();
        assert_eq!(edges, 1);
    }

    #[test]
    fn every_review_of_an_issue_is_enumerable_oldest_first() {
        // Reviews repeat: NEEDS CHANGES → re-dispatch → review again. Rung 6
        // needs to read what the last one said rather than re-reviewing on
        // every poll, so all of them must be reachable, not just the latest.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        for reason in ["first finding", "second finding", "third finding"] {
            record_review(&db, &sample_record(&issue, reason)).unwrap();
        }

        let reviews = reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(reviews.len(), 3);
        let reasons: Vec<&str> = reviews.iter().filter_map(|r| r.reason.as_deref()).collect();
        assert_eq!(
            reasons,
            vec!["first finding", "second finding", "third finding"]
        );
    }

    #[test]
    fn an_issue_with_no_reviews_enumerates_empty_rather_than_erroring() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 999);
        assert_eq!(reviews_for_issue(&db, &issue).unwrap(), Vec::new());
    }

    #[test]
    fn an_issue_s_attempts_and_reviews_do_not_leak_into_each_other() {
        // Both kinds hang off the same issue entity in the same room; only
        // the predicate separates them. A traversal that ignored it would
        // try to deserialize an attempt as a review.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        super::super::lineage::record_attempt(
            &db,
            &super::super::lineage::AttemptRecord {
                issue: issue.clone(),
                attempt_n: 1,
                approach: "tried the obvious thing".to_string(),
                verdict: super::super::lineage::AttemptOutcome::Failed,
                why_failed: Some("gate red".to_string()),
                commit_sha: None,
            },
        )
        .unwrap();
        record_review(&db, &sample_record(&issue, "off by one")).unwrap();

        assert_eq!(reviews_for_issue(&db, &issue).unwrap().len(), 1);
        assert_eq!(
            super::super::lineage::attempts_for_issue(&db, &issue)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_review_reason_is_scrubbed_before_it_is_persisted() {
        // A review reason quotes the diff, so it can carry anything the diff
        // carried. Same write-path guarantee as `lineage::record_attempt`.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let secret = "AKIAIOSFODNN7EXAMPLE";
        let recorded = record_review(
            &db,
            &sample_record(&issue, &format!("hardcoded key {secret} in the diff")),
        )
        .unwrap();

        let drawer = db.get_drawer(&recorded.drawer_id).unwrap().unwrap();
        assert!(
            !drawer.content.contains(secret),
            "review reason reached storage unscrubbed"
        );
        assert!(recorded.redacted);
    }

    #[test]
    fn the_persisted_record_keeps_the_decision_and_the_token_usage() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let recorded = record_review(&db, &sample_record(&issue, "off by one")).unwrap();

        let drawer = db.get_drawer(&recorded.drawer_id).unwrap().unwrap();
        let body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
        assert_eq!(body["pr_number"], 322);
        assert_eq!(body["decision"]["decision"], "hold_for_human");
        assert_eq!(body["decision"]["reason"], "needs_changes");
        assert_eq!(body["dispatch_class"], "documentation");
        assert_eq!(body["risk_class"], "logic");
        // Unpriced, and stored as null rather than 0.0 — see the module doc.
        assert!(body["total_cost_usd"].is_null());
        assert_eq!(body["token_usage"]["input_tokens"], 1200);
    }

    #[test]
    fn a_malformed_repo_is_rejected_before_anything_is_written() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("", 283);
        assert!(record_review(&db, &sample_record(&issue, "x")).is_err());
        assert_eq!(
            db.get_drawers(Some(WING), Some(ROOM), usize::MAX)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn github_reviewer_persists_authoritative_head_and_holds_classless_pass() {
        struct Remote;
        impl ReviewRunner for Remote {
            fn review(&mut self, _: &Path, _: &str) -> Result<ReviewOutcome, MemoryError> {
                panic!("local harness launched")
            }
            fn remote_review(
                &mut self,
                _: &ReviewRequest,
            ) -> Option<(Option<String>, ReviewOutcome)> {
                let mut outcome = passing_outcome(RiskClass::Documentation);
                outcome.risk_class = None;
                outcome.total_cost_usd = None;
                Some((Some("a".repeat(40)), outcome))
            }
        }
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let request = sample_request(&issue, &[], Path::new("/no-checkout"));
        let result = review_pr(&db, &mut Remote, &request).unwrap();
        assert_eq!(
            result.decision,
            MergeDecision::HoldForHuman(HoldReason::NoVerdict)
        );
        assert_eq!(result.round, None);
        let capped = ReviewRequest {
            max_unpriced_reviews_per_day: 1,
            ..sample_request(&issue, &[], Path::new("/no-checkout"))
        };
        let refused = review_pr(&db, &mut Remote, &capped).unwrap();
        assert_eq!(
            refused.refusal,
            Some(ReviewRefusal::UnpricedReviewCapReached)
        );
        let records = reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(
            records[0].head_sha.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            super::super::budget::get_daily_spend(&db, &super::super::today_utc())
                .unwrap()
                .unwrap()
                .unpriced_review_count,
            1
        );
        assert_eq!(
            later_round_context(&db, &request, Some(&"b".repeat(40)))
                .unwrap()
                .err(),
            Some(WholePrReason::LastJudgedClassMissing)
        );
    }

    #[test]
    fn github_reviewer_preserves_unknown_or_authoritative_heads() {
        struct Remote(Option<String>, ReviewOutcome);
        impl ReviewRunner for Remote {
            fn review(&mut self, _: &Path, _: &str) -> Result<ReviewOutcome, MemoryError> {
                panic!("local harness launched")
            }

            fn remote_review(
                &mut self,
                _: &ReviewRequest,
            ) -> Option<(Option<String>, ReviewOutcome)> {
                Some((self.0.clone(), self.1.clone()))
            }
        }

        let (repo, _) = fixture_repo("autopilot/ironrace-ironmem-283");
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let db = Database::open_in_memory().unwrap();
        let pinned = "a".repeat(40);
        let moved = "b".repeat(40);
        let cases = [
            (None, None, ReviewOutcome::did_not_run(), None),
            (
                Some(pinned.clone()),
                Some(moved.clone()),
                ReviewOutcome::did_not_run(),
                Some(moved),
            ),
            (
                Some(pinned),
                None,
                passing_outcome(RiskClass::Documentation),
                None,
            ),
        ];
        for (pinned, authoritative, outcome, expected) in cases {
            let request = ReviewRequest {
                head_sha: pinned,
                ..sample_request(&issue, &[], repo.path())
            };
            review_pr(&db, &mut Remote(authoritative, outcome), &request).unwrap();
            let records = reviews_for_issue(&db, &issue).unwrap();
            assert_eq!(records.last().unwrap().head_sha, expected);
        }
    }

    #[test]
    fn github_reviewer_selection_and_model_override() {
        assert_eq!(
            ReviewerKind::parse(" CODEX-GITHUB "),
            Some(ReviewerKind::CodexGithub)
        );
        assert_eq!(ReviewerKind::CodexGithub.as_str(), "codex-github");
        assert!(ReviewerKind::CodexGithub.validate_model(None).is_ok());
        assert!(matches!(
            ReviewerKind::CodexGithub.resolve(Some("model".into())),
            Err(MemoryError::Config(message)) if message == "codex-github does not accept a model override"
        ));
    }

    #[test]
    fn github_reviewer_classless_judgments_force_whole_pr() {
        for verdict in [ReviewVerdict::Pass, ReviewVerdict::NeedsChanges] {
            let db = Database::open_in_memory().unwrap();
            let issue = IssueRef::new("ironrace/ironmem", 283);
            let request = sample_request(&issue, &[], Path::new("/no-checkout"));
            let mut record = sample_record(&issue, "hosted");
            record.outcome.verdict = Some(verdict);
            record.outcome.risk_class = None;
            record.head_sha = Some("a".repeat(40));
            record.base_branch = Some("main".into());
            record_review(&db, &record).unwrap();
            assert_eq!(
                later_round_context(&db, &request, Some(&"b".repeat(40)))
                    .unwrap()
                    .err(),
                Some(WholePrReason::LastJudgedClassMissing)
            );
        }
    }

    // ── review_pr, the policy layer ─────────────────────────────────────

    /// A [`ReviewRunner`] that returns a canned outcome without spawning
    /// anything — the same reason rung 4's `Dispatcher` is a trait: the
    /// policy layer must be testable against a real database without
    /// spending real money.
    ///
    /// The failure case is configured as a message rather than a
    /// `MemoryError` because `MemoryError` is not `Clone`, and the stub has
    /// to be able to answer more than once.
    struct StubRunner {
        outcome: Result<ReviewOutcome, String>,
        calls: usize,
        last_prompt: String,
    }

    impl StubRunner {
        fn returning(outcome: ReviewOutcome) -> Self {
            Self {
                outcome: Ok(outcome),
                calls: 0,
                last_prompt: String::new(),
            }
        }

        /// A runner whose process never starts — `NotFound`, per the
        /// [`ReviewRunner`] error contract.
        fn failing_to_launch(message: &str) -> Self {
            Self {
                outcome: Err(message.to_string()),
                calls: 0,
                last_prompt: String::new(),
            }
        }
    }

    impl ReviewRunner for StubRunner {
        fn review(&mut self, _repo_dir: &Path, prompt: &str) -> Result<ReviewOutcome, MemoryError> {
            self.last_prompt = prompt.to_string();
            self.calls += 1;
            match &self.outcome {
                Ok(outcome) => Ok(outcome.clone()),
                Err(message) => Err(MemoryError::NotFound(message.clone())),
            }
        }
    }

    fn sample_request<'a>(
        issue: &'a IssueRef,
        gates: &'a [String],
        repo_dir: &'a Path,
    ) -> ReviewRequest<'a> {
        ReviewRequest {
            issue,
            pr_number: 322,
            base_branch: "main",
            head_branch: "autopilot/ironrace-ironmem-283",
            head_sha: Some("0".repeat(40)),
            dispatch_class: "documentation",
            gate_commands: gates,
            gate_green: true,
            repo_dir,
            daily_budget_usd: 25.0,
            max_unpriced_reviews_per_day: DEFAULT_MAX_UNPRICED_REVIEWS_PER_DAY,
        }
    }

    /// A real single-commit git repo on a real branch, so the head-SHA
    /// resolution is exercised against actual `git` rather than a mock. The
    /// resolution is the whole reason a review can authorize a merge, so a
    /// mock asserting we call the command we already decided to call would
    /// prove nothing.
    fn fixture_repo(branch: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            crate::autopilot::test_git::output(dir.path(), args);
        };
        run(&["init", "-q", "-b", branch]);
        std::fs::write(dir.path().join("README.md"), "hello").unwrap();
        run(&["add", "-A"]);
        run(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "init",
        ]);
        let sha = crate::autopilot::test_git::run(dir.path(), &["rev-parse", "HEAD"]);
        (dir, sha)
    }

    // ── #403: later rounds review the fix ──────────────────────────────

    /// A repo with `first` → `second` on the PR branch, and `sibling`, a
    /// commit off `first` that `second` does not contain.
    fn fix_history_repo() -> (tempfile::TempDir, String, String, String) {
        let branch = "autopilot/ironrace-ironmem-283";
        let (dir, first) = fixture_repo(branch);
        let commit = |file: &str| {
            std::fs::write(dir.path().join(file), file).unwrap();
            crate::autopilot::test_git::output(dir.path(), &["add", "-A"]);
            crate::autopilot::test_git::output(
                dir.path(),
                &[
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-qm",
                    file,
                ],
            );
            crate::autopilot::test_git::run(dir.path(), &["rev-parse", "HEAD"])
        };
        crate::autopilot::test_git::output(dir.path(), &["checkout", "-q", "-b", "other"]);
        let sibling = commit("sibling.txt");
        crate::autopilot::test_git::output(dir.path(), &["checkout", "-q", branch]);
        let second = commit("fix.txt");
        (dir, first, second, sibling)
    }

    fn needs_changes(reason: &str) -> ReviewOutcome {
        ReviewOutcome {
            verdict: Some(ReviewVerdict::NeedsChanges),
            reason: Some(reason.to_string()),
            ..passing_outcome(RiskClass::Logic)
        }
    }

    fn round_one_prompt(request: &ReviewRequest) -> String {
        super::super::review_prompt::render(&super::super::review_prompt::ReviewPromptInputs {
            issue: request.issue,
            pr_number: request.pr_number,
            base_branch: request.base_branch,
            head_branch: request.head_branch,
            dispatch_class: request.dispatch_class,
            gate_commands: request.gate_commands,
            later_round: None,
        })
    }

    /// Review `head` with `outcome`, returning the prompt the reviewer saw.
    fn review_at(
        db: &Database,
        request: &ReviewRequest,
        head: &str,
        outcome: ReviewOutcome,
    ) -> String {
        let mut runner = StubRunner::returning(outcome);
        let request = ReviewRequest {
            head_sha: Some(head.to_string()),
            ..*request
        };
        review_pr(db, &mut runner, &request).unwrap();
        runner.last_prompt
    }

    #[test]
    fn a_second_round_reads_the_fix_from_the_last_judged_head_and_quotes_the_earlier_reasons() {
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        let round_one = review_at(
            &db,
            &request,
            &first,
            needs_changes("off by one in parse_range"),
        );
        assert_eq!(
            round_one,
            round_one_prompt(&request),
            "round 1 is unchanged"
        );

        let round_two = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            round_two.contains(&format!("git diff {first}..{second}")),
            "{round_two}"
        );
        assert!(round_two.contains("> off by one in parse_range"));
        assert!(round_two.contains("LATER review round"));
    }

    #[test]
    fn a_last_judged_head_that_is_not_an_ancestor_falls_back_to_round_one() {
        // A force-push rewrote the branch: the commits since the last judged
        // head are not "the fix", so the whole PR is reviewed again.
        let (repo, _, second, sibling) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        review_at(&db, &request, &sibling, needs_changes("finding"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request));
    }

    #[test]
    fn an_unrecorded_or_unjudged_or_unchanged_head_falls_back_to_round_one() {
        let (repo, first, second, _) = fix_history_repo();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        // The last judged review recorded no head.
        let db = Database::open_in_memory().unwrap();
        let mut unrecorded = sample_record(&issue, "finding");
        unrecorded.head_sha = None;
        record_review(&db, &unrecorded).unwrap();
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request), "unrecorded head");

        // The earlier review never judged (#350): it read nothing.
        let db = Database::open_in_memory().unwrap();
        let crashed = ReviewOutcome {
            process_success: false,
            ..needs_changes("finding")
        };
        review_at(&db, &request, &first, crashed);
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(
            prompt,
            round_one_prompt(&request),
            "unjudged earlier review"
        );

        // Same head again: there is no fix to read.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &second, needs_changes("finding"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request), "unchanged head");

        // Another PR's judged review is not this PR's earlier round.
        let db = Database::open_in_memory().unwrap();
        let other_pr = ReviewRequest {
            pr_number: 999,
            head_sha: None,
            ..request
        };
        review_at(&db, &other_pr, &first, needs_changes("finding"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request), "another PR");
    }

    #[test]
    fn a_retargeted_or_unrecorded_base_falls_back_to_round_one() {
        // The head advanced from a judged one, but the PR now targets a
        // different base: the new base can expose code no round judged, so
        // the whole PR is reviewed again rather than just the fix.
        let (repo, first, second, _) = fix_history_repo();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        let retargeted = ReviewRequest {
            base_branch: "release",
            head_sha: None,
            ..request
        };

        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &first, needs_changes("finding"));
        let prompt = review_at(&db, &retargeted, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&retargeted), "retargeted base");

        // The last judged review recorded no base: it cannot vouch for one.
        let db = Database::open_in_memory().unwrap();
        let mut unrecorded = sample_record(&issue, "finding");
        unrecorded.head_sha = Some(first.clone());
        unrecorded.base_branch = None;
        record_review(&db, &unrecorded).unwrap();
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request), "unrecorded base");

        // Retargeted back: only the rounds against the current base are
        // quoted, and the last judged one must be against it.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &retargeted, &first, needs_changes("judged on release"));
        review_at(&db, &request, &first, needs_changes("judged on main"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("git diff {first}..{second}")),
            "{prompt}"
        );
        assert!(prompt.contains("> judged on main"), "{prompt}");
        assert!(!prompt.contains("judged on release"), "{prompt}");
    }

    #[test]
    fn an_earlier_round_recorded_under_another_repo_casing_is_still_this_prs() {
        // `IssueRef` keeps the caller's casing, but the lineage entity is
        // keyed on a lowercased name, so `ironrace/IronMem` and
        // `ironrace/ironmem` read each other's reviews. An exact comparison
        // of the canonical strings would drop the earlier round and review
        // the whole PR again — the same equivalence `merge.rs` applies.
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let gates = vec!["cargo test --workspace".to_string()];
        let recorded_as = IssueRef::new("ironrace/IronMem", 283);
        review_at(
            &db,
            &sample_request(&recorded_as, &gates, repo.path()),
            &first,
            needs_changes("the cap is read in two places"),
        );

        let issue = IssueRef::new("ironrace/ironmem", 283);
        let request = sample_request(&issue, &gates, repo.path());
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("git diff {first}..{second}")),
            "{prompt}"
        );
        assert!(
            prompt.contains("> the cap is read in two places"),
            "{prompt}"
        );
    }

    #[test]
    fn a_review_of_a_slug_colliding_repo_is_not_this_prs_earlier_round() {
        // `repo_slug` turns `/` into `-`, so `a-b/c` and `a/b-c` share one
        // lineage entity and read each other's reviews. A judged review of
        // the other repo's PR of the same number is not a round of this PR:
        // it is reviewed whole, and the other repo's reason is not quoted.
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let gates = vec!["cargo test --workspace".to_string()];
        let other = IssueRef::new("a-b/c", 283);
        let issue = IssueRef::new("a/b-c", 283);
        assert_eq!(
            other.entity_name(),
            issue.entity_name(),
            "the two repos must share an entity for this test to mean anything"
        );
        review_at(
            &db,
            &sample_request(&other, &gates, repo.path()),
            &first,
            needs_changes("the other repo's finding"),
        );

        let request = sample_request(&issue, &gates, repo.path());
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request));
    }

    #[test]
    fn a_last_judged_review_on_another_base_falls_back_even_after_one_on_this_base() {
        // main, then release, then main again: the most recent judged review
        // read `release`, so it cannot vouch for `main`, even though an
        // older round against `main` exists. The whole PR is reviewed again.
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        let retargeted = ReviewRequest {
            base_branch: "release",
            head_sha: None,
            ..request
        };

        review_at(&db, &request, &first, needs_changes("judged on main"));
        review_at(&db, &retargeted, &first, needs_changes("judged on release"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request));
    }

    #[test]
    fn a_base_that_differs_only_in_case_is_another_base() {
        // Git branch names are case-sensitive, so `Main` and `main` are two
        // branches. The base is compared exactly, unlike the issue, whose
        // repo name is matched ignoring case (the repo-casing test above).
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        let other_case = ReviewRequest {
            base_branch: "Main",
            head_sha: None,
            ..request
        };

        review_at(&db, &other_case, &first, needs_changes("judged on Main"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request));
    }

    #[test]
    fn an_unjudged_review_after_a_judged_one_does_not_hide_the_judged_round() {
        // The newest review of this base crashed (#350: it read nothing).
        // The last *judged* one still names the head the fix starts from.
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        review_at(&db, &request, &first, needs_changes("judged finding"));
        let crashed = ReviewOutcome {
            process_success: false,
            ..needs_changes("crashed run")
        };
        review_at(&db, &request, &second, crashed);
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("git diff {first}..{second}")),
            "{prompt}"
        );
        assert!(prompt.contains("> judged finding"), "{prompt}");
        assert!(!prompt.contains("crashed run"), "{prompt}");
    }

    #[test]
    fn an_older_review_with_no_recorded_base_is_not_quoted() {
        // A judged review from before the base was recorded cannot be tied
        // to this base, so a later round against `main` leaves it out.
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        let mut unrecorded = sample_record(&issue, "judged with no base");
        unrecorded.head_sha = Some(first.clone());
        unrecorded.base_branch = None;
        record_review(&db, &unrecorded).unwrap();
        review_at(&db, &request, &first, needs_changes("judged on main"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("git diff {first}..{second}")),
            "{prompt}"
        );
        assert!(prompt.contains("> judged on main"), "{prompt}");
        assert!(!prompt.contains("judged with no base"), "{prompt}");
    }

    #[test]
    fn a_follow_up_is_recorded_scrubbed_and_read_back() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let mut record = sample_record(&issue, "fine");
        record.outcome.follow_up = Some(format!("rename x; token {token}"));
        record_review(&db, &record).unwrap();

        let read = reviews_for_issue(&db, &issue).unwrap();
        let follow_up = read[0].follow_up.as_deref().unwrap();
        assert!(follow_up.starts_with("rename x; token "));
        assert!(
            !follow_up.contains(&token),
            "follow-up reached storage unscrubbed"
        );
    }

    fn owed_ids(db: &Database, issue: &IssueRef, pr: u64, head: &str) -> Vec<String> {
        unposted_follow_ups(db, issue, pr, head)
            .unwrap()
            .into_iter()
            .map(|owed| owed.review_drawer_id)
            .collect()
    }

    #[test]
    fn a_judged_follow_up_is_owed_until_it_is_recorded_as_posted() {
        // #408: the follow-up of a judged review of this PR at this head is
        // owed until `record_follow_up_posted` says it reached the PR, and
        // never after.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let head = "ab".repeat(20);
        let mut record = sample_record(&issue, "fine");
        record.head_sha = Some(head.clone());
        record.outcome.follow_up = Some("rename x".into());
        let recorded = record_review(&db, &record).unwrap();

        let owed = unposted_follow_ups(&db, &issue, 322, &head).unwrap();
        assert_eq!(
            owed,
            [UnpostedFollowUp {
                review_drawer_id: recorded.drawer_id.clone(),
                text: "rename x".into(),
                truncated: false,
            }]
        );
        // The head is compared as `gh` and git may spell it.
        assert_eq!(
            owed_ids(&db, &issue, 322, &head.to_uppercase()),
            std::slice::from_ref(&recorded.drawer_id)
        );

        assert!(!follow_up_posted(&db, &recorded.drawer_id).unwrap());
        record_follow_up_posted(&db, &recorded.drawer_id).unwrap();
        assert!(follow_up_posted(&db, &recorded.drawer_id).unwrap());
        assert!(owed_ids(&db, &issue, 322, &head).is_empty());
        // Writing it again is harmless, and the review itself is untouched.
        record_follow_up_posted(&db, &recorded.drawer_id).unwrap();
        assert!(owed_ids(&db, &issue, 322, &head).is_empty());
        assert_eq!(reviews_for_issue(&db, &issue).unwrap().len(), 1);
    }

    #[test]
    fn owed_follow_ups_come_back_in_write_order_when_the_clock_stepped_back() {
        // #406 meets #408: "oldest review first" is first written, not
        // earliest `recorded_at`, so a clock that stepped backwards between
        // two reviews does not post their follow-ups out of order.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let head = "ab".repeat(20);
        let with = |follow_up: &str| {
            let mut record = sample_record(&issue, "fine");
            record.head_sha = Some(head.clone());
            record.outcome.follow_up = Some(follow_up.into());
            record
        };
        let first = record_review(&db, &with("first")).unwrap();
        let second = record_review(&db, &with("second")).unwrap();
        restamp_review_for_test(&db, &first.drawer_id, "2026-01-02T00:00:00+00:00");
        restamp_review_for_test(&db, &second.drawer_id, "2026-01-01T00:00:00+00:00");

        assert_eq!(
            owed_ids(&db, &issue, 322, &head),
            [first.drawer_id, second.drawer_id]
        );
    }

    #[test]
    fn only_a_judged_non_blank_follow_up_of_this_pr_at_this_head_is_owed() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/test-ironmem", 283);
        let head = "0".repeat(40);
        let with = |follow_up: Option<&str>| {
            let mut record = sample_record(&issue, "fine");
            record.outcome.follow_up = follow_up.map(str::to_string);
            record
        };

        // Not judged: the process failed, or there was no verdict.
        let mut failed = with(Some("rename x"));
        failed.outcome.process_success = false;
        record_review(&db, &failed).unwrap();
        let mut no_verdict = with(Some("rename x"));
        no_verdict.outcome.verdict = None;
        record_review(&db, &no_verdict).unwrap();
        // Judged, with no follow-up or a blank one.
        record_review(&db, &with(None)).unwrap();
        record_review(&db, &with(Some(" \n "))).unwrap();
        // Another head, an unknown head, and another PR.
        let mut earlier = with(Some("rename x"));
        earlier.head_sha = Some("c".repeat(40));
        record_review(&db, &earlier).unwrap();
        let mut unknown = with(Some("rename x"));
        unknown.head_sha = None;
        record_review(&db, &unknown).unwrap();
        let mut other_pr = with(Some("rename x"));
        other_pr.pr_number = 999;
        let other_pr = record_review(&db, &other_pr).unwrap();
        // Another issue colliding on the same lineage entity is not this
        // issue's (`repo_slug` maps both onto one).
        let collision = IssueRef::new("ironrace-test/ironmem", 283);
        assert_eq!(collision.entity_name(), issue.entity_name());
        let mut colliding = with(Some("rename x"));
        colliding.issue = collision.clone();
        record_review(&db, &colliding).unwrap();

        assert!(owed_ids(&db, &issue, 322, &head).is_empty());
        assert_eq!(owed_ids(&db, &issue, 999, &head), [other_pr.drawer_id]);
        assert_eq!(owed_ids(&db, &collision, 322, &head).len(), 1);
    }

    #[test]
    fn a_follow_up_is_owed_whatever_case_the_repo_is_spelled_in() {
        // The lineage entity is keyed on a lowercased name, so a review
        // recorded for `ironrace/IronMem` is read back for
        // `ironrace/ironmem`; comparing the canonical issue exactly would
        // drop it and leave its follow-up unposted for ever.
        let db = Database::open_in_memory().unwrap();
        let recorded_as = IssueRef::new("ironrace/IronMem", 283);
        let advanced_as = IssueRef::new("ironrace/ironmem", 283);
        let head = "ab".repeat(20);
        let mut record = sample_record(&recorded_as, "fine");
        record.head_sha = Some(head.clone());
        record.outcome.follow_up = Some("rename x".into());
        let recorded = record_review(&db, &record).unwrap();

        assert_eq!(
            owed_ids(&db, &advanced_as, 322, &head),
            std::slice::from_ref(&recorded.drawer_id)
        );
        assert_eq!(
            owed_ids(&db, &recorded_as, 322, &head),
            std::slice::from_ref(&recorded.drawer_id)
        );
        record_follow_up_posted(&db, &recorded.drawer_id).unwrap();
        assert!(owed_ids(&db, &advanced_as, 322, &head).is_empty());
    }

    #[test]
    fn a_review_recorded_before_408_is_never_owed_its_follow_up() {
        // #403 posted inline and recorded nothing, so a review from then may
        // well have been posted already: retrying it would post it twice.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let mut record = sample_record(&issue, "fine");
        record.outcome.follow_up = Some("rename x".into());
        let recorded = record_review(&db, &record).unwrap();

        // Rewrite the stored body as #403 wrote it: no tracking field.
        let drawer = db.get_drawer(&recorded.drawer_id).unwrap().unwrap();
        let mut body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
        assert_eq!(body["follow_up_post_tracked"], true);
        body.as_object_mut()
            .unwrap()
            .remove("follow_up_post_tracked");
        db.with_transaction(|tx| {
            Database::insert_drawer_tx(
                tx,
                &recorded.drawer_id,
                &body.to_string(),
                &zero_embedding(),
                WING,
                ROOM,
                "",
                ADDED_BY,
            )
        })
        .unwrap();

        assert_eq!(
            reviews_for_issue(&db, &issue).unwrap()[0]
                .follow_up
                .as_deref(),
            Some("rename x"),
            "the review still reads back"
        );
        assert!(owed_ids(&db, &issue, 322, &"0".repeat(40)).is_empty());
    }

    #[test]
    fn a_retried_follow_up_is_one_advance_line_naming_its_review() {
        let posted = FollowUpRetry {
            review_drawer_id: "drawer-1".into(),
            comment: FollowUpComment::Posted,
        };
        assert_eq!(
            posted.advance_line(),
            "follow-up of the earlier review drawer-1: posted as a PR comment"
        );
        let failed = FollowUpRetry {
            review_drawer_id: "drawer-1".into(),
            comment: FollowUpComment::Failed {
                error: format!("HTTP 403:\r\n{}", "x".repeat(400)),
            },
        };
        let line = failed.advance_line();
        assert!(
            line.starts_with(
                "follow-up of the earlier review drawer-1: NOT posted as a PR comment (HTTP 403: x"
            ),
            "{line}"
        );
        assert!(line.ends_with("x…) — the next pass retries it"), "{line}");
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert_eq!(
            serde_json::to_value(&posted).unwrap(),
            serde_json::json!({"review_drawer_id": "drawer-1", "comment": {"status": "posted"}})
        );
    }

    fn reported_review(outcome: ReviewOutcome) -> PrReview {
        PrReview {
            assessment: None,
            dispatched: None,
            checked: false,
            evidence: None,
            issue: IssueRef::new("ironrace/ironmem", 283),
            pr_number: 322,
            decision: decide_merge(true, "logic", outcome.judgment()),
            outcome,
            record_drawer_id: Some("drawer-1".into()),
            refusal: None,
            follow_up_comment: None,
            retry: None,
            follow_up_truncated: false,
            round: None,
        }
    }

    #[test]
    fn the_text_report_prints_every_present_field_in_order() {
        // Every line the report can print, with every optional field set.
        // No real review sets them all (a refused one has no verdict); this
        // pins each line's text and their order.
        let mut review = reported_review(ReviewOutcome {
            reason: Some("fine".into()),
            follow_up: Some("rename x in foo.rs; same in bar.rs".into()),
            token_usage: Some(ReviewTokenUsage {
                input_tokens: 1200,
                cached_input_tokens: 300,
                output_tokens: 400,
            }),
            ..passing_outcome(RiskClass::Logic)
        });
        review.refusal = Some(ReviewRefusal::DailyBudgetExhausted);
        assert_eq!(
            review.text_report(),
            "Issue ironrace/ironmem#283 PR #322\n\
             \x20 reviewer: not dispatched (DailyBudgetExhausted)\n\
             \x20 verdict: Some(Pass)\n\
             \x20 diff risk class: Some(Logic)\n\
             \x20 reason: fine\n\
             \x20 follow-up (non-blocking): rename x in foo.rs; same in bar.rs\n\
             \x20 tokens: 1200 in (300 cached), 400 out — no price reported by Codex\n\
             \x20 decision: HoldForHuman(HighRiskClass { class: Logic })\n\
             \x20 recorded: drawer-1\n"
        );
    }

    #[test]
    fn the_text_report_leaves_out_every_absent_field() {
        let mut review = reported_review(ReviewOutcome {
            reason: None,
            ..passing_outcome(RiskClass::Logic)
        });
        review.record_drawer_id = None;
        let bare = "Issue ironrace/ironmem#283 PR #322\n\
                    \x20 verdict: Some(Pass)\n\
                    \x20 diff risk class: Some(Logic)\n\
                    \x20 decision: HoldForHuman(HighRiskClass { class: Logic })\n";
        assert_eq!(review.text_report(), bare);

        // The standalone `ironmem autopilot review` posts no comment, so
        // without `--json` this line is where its follow-up shows. An empty
        // or blank one prints no line.
        for empty in [None, Some(String::new()), Some("  \n ".to_string())] {
            review.outcome.follow_up = empty;
            assert_eq!(review.text_report(), bare);
        }
    }

    #[test]
    fn the_advance_lines_name_a_posted_and_a_failed_follow_up_comment() {
        let mut review = reported_review(passing_outcome(RiskClass::Logic));
        let verdict = "review: Some(Pass) / HoldForHuman(HighRiskClass { class: Logic })";
        assert_eq!(review.advance_lines(), [verdict]);

        review.follow_up_comment = Some(FollowUpComment::Posted);
        assert_eq!(
            review.advance_lines(),
            [verdict, "follow-up: posted as a PR comment"]
        );

        // A failed post does not stop the pass, so the text output has to
        // say it happened: under `--json` it is `follow_up_comment`.
        // The line names the review's drawer, because the text output prints
        // the follow-up itself nowhere.
        review.follow_up_comment = Some(FollowUpComment::Failed {
            error: "HTTP 403".into(),
        });
        assert_eq!(
            review.advance_lines(),
            [
                verdict,
                "follow-up: NOT posted as a PR comment (HTTP 403) — its text is in the review's drawer drawer-1, and the next pass retries it"
            ]
        );

        // No recorded drawer, no drawer to point at.
        review.record_drawer_id = None;
        assert_eq!(
            review.advance_lines(),
            [verdict, "follow-up: NOT posted as a PR comment (HTTP 403)"]
        );
        review.record_drawer_id = Some("drawer-1".into());

        // `gh`'s stderr can span lines and run long. The entry stays one
        // line, bounded, with the cut marked.
        review.follow_up_comment = Some(FollowUpComment::Failed {
            error: format!(
                "HTTP 403:\tforbidden\r\n  second line\x1b[0m {}",
                "x".repeat(400)
            ),
        });
        let prefix = "HTTP 403: forbidden second line [0m ";
        let error = format!(
            "{prefix}{}…",
            "x".repeat(MAX_ADVANCE_LINE_ERROR_CHARS - 1 - prefix.len())
        );
        assert_eq!(error.chars().count(), MAX_ADVANCE_LINE_ERROR_CHARS);
        assert_eq!(
            review.advance_lines(),
            [
                verdict.to_string(),
                format!(
                    "follow-up: NOT posted as a PR comment ({error}) — its text is in the review's drawer drawer-1, and the next pass retries it"
                )
            ]
        );

        // A refused review ran no reviewer, so it has no follow-up to post.
        review.follow_up_comment = None;
        review.refusal = Some(ReviewRefusal::UnpricedReviewCapReached);
        assert_eq!(
            review.advance_lines(),
            ["review: NOT dispatched (UnpricedReviewCapReached) — the merge was not attempted"]
        );
    }

    #[test]
    fn the_text_report_says_when_the_follow_up_was_cut() {
        let mut review = reported_review(ReviewOutcome {
            reason: None,
            follow_up: Some("rename x".into()),
            ..passing_outcome(RiskClass::Logic)
        });
        review.record_drawer_id = None;
        review.follow_up_truncated = true;
        assert_eq!(
            review.text_report(),
            "Issue ironrace/ironmem#283 PR #322\n\
             \x20 verdict: Some(Pass)\n\
             \x20 diff risk class: Some(Logic)\n\
             \x20 follow-up (non-blocking): rename x\n\
             \x20 follow-up was cut to 4000 characters\n\
             \x20 decision: HoldForHuman(HighRiskClass { class: Logic })\n"
        );

        // Not cut: no such line.
        review.follow_up_truncated = false;
        assert_eq!(
            review.text_report(),
            "Issue ironrace/ironmem#283 PR #322\n\
             \x20 verdict: Some(Pass)\n\
             \x20 diff risk class: Some(Logic)\n\
             \x20 follow-up (non-blocking): rename x\n\
             \x20 decision: HoldForHuman(HighRiskClass { class: Logic })\n"
        );
    }

    #[test]
    fn the_advance_lines_say_which_round_the_review_was() {
        let mut review = reported_review(passing_outcome(RiskClass::Logic));
        let verdict = "review: Some(Pass) / HoldForHuman(HighRiskClass { class: Logic })";
        review.round = Some(ReviewRound::Later {
            last_judged_head: "0123456789abcdef0123456789abcdef01234567".into(),
        });
        review.follow_up_comment = Some(FollowUpComment::Posted);
        assert_eq!(
            review.advance_lines(),
            [
                verdict,
                "round: later round (new commits read from 0123456789ab)",
                "follow-up: posted as a PR comment"
            ]
        );
        assert!(review
            .text_report()
            .contains("\n  round: later round (new commits read from 0123456789ab)\n"));

        // Every fallback has its own words, so the line says why the whole
        // PR was read.
        let reasons = [
            WholePrReason::HeadUnresolved,
            WholePrReason::NoEarlierJudgedReview,
            WholePrReason::LastJudgedBaseUnrecorded,
            WholePrReason::BaseChangedSinceLastJudged,
            WholePrReason::LastJudgedHeadUnrecorded,
            WholePrReason::SameHeadAsLastJudged,
            WholePrReason::LastJudgedHeadNotAnAncestor,
            WholePrReason::MergeSinceLastJudgedHead,
            WholePrReason::AncestryUnreadable,
        ];
        let mut seen = std::collections::HashSet::new();
        for why in reasons {
            review.round = Some(ReviewRound::Whole { why });
            let line = review.advance_lines()[1].clone();
            assert!(line.starts_with("round: whole PR ("), "{line}");
            assert!(seen.insert(line.clone()), "two reasons read alike: {line}");
        }
        review.round = Some(ReviewRound::Whole {
            why: WholePrReason::MergeSinceLastJudgedHead,
        });
        assert_eq!(
            review.advance_lines()[1],
            "round: whole PR (a merge commit lies between the last judged head and this head)"
        );
    }

    #[test]
    fn one_line_flattens_control_characters_and_marks_a_cut() {
        assert_eq!(one_line("a\nb\tc\r\n\x1b d", 80), "a b c d");
        assert_eq!(one_line("  padded  ", 80), "padded");
        assert_eq!(one_line("a\u{202E}b\u{200B}c", 80), "abc");
        assert_eq!(report_entry("a\u{202E}b\u{200B}c"), "abc");
        assert_eq!(report_entry("Bea\trer\u{7}x"), "Bea rerx");
        assert_eq!(one_line("abcde", 5), "abcde");
        assert_eq!(one_line("abcdef", 5), "abcd…");
        // Counted in characters, not bytes.
        assert_eq!(one_line("ééééé", 5), "ééééé");
        assert_eq!(one_line("éééééé", 5), "éééé…");
    }

    #[test]
    fn a_follow_up_comment_is_rendered_only_for_non_empty_text() {
        assert_eq!(render_follow_up_comment(322, None, None, false), None);
        assert_eq!(
            render_follow_up_comment(322, None, Some("  \n "), false),
            None
        );

        let body = render_follow_up_comment(
            322,
            Some(&"a".repeat(40)),
            Some("rename x in foo.rs"),
            false,
        )
        .unwrap();
        assert!(body.starts_with(super::super::blocked::AUTOPILOT_COMMENT_MARKER));
        assert!(body.contains("PR #322 at `aaaaaaaaaaaa`"));
        assert!(body.contains("```text\nrename x in foo.rs\n```"));
        assert!(body.contains("opened no issue"));
    }

    #[test]
    fn a_follow_up_comment_is_scrubbed_bounded_and_cannot_close_its_own_fence() {
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let text = format!("see ```` here, cc @someone, {token} {}", "z".repeat(10_000));
        let body = render_follow_up_comment(322, None, Some(&text), false).unwrap();
        assert!(!body.contains(&token));
        assert!(body.chars().count() <= MAX_FOLLOW_UP_COMMENT_CHARS);
        assert!(!body.contains(&"z".repeat(MAX_FOLLOW_UP_CHARS + 1)));
        // A four-backtick run in the text gets a five-backtick fence, and
        // the closing fence survives the bound (asserted with the line
        // under it at the end of this test).
        assert!(body.contains("`````text\n"));
        // The mention is inside the fence, where it notifies no one: after
        // the opening fence and before the closing one.
        let opened = body.find("`````text\n").unwrap();
        let closed = body.rfind("\n`````\n").unwrap();
        let mention = body.find("@someone").expect("the text is quoted");
        assert!(opened < mention && mention < closed, "{body}");
        assert_eq!(body.matches("@someone").count(), 1);
        // The text was cut at the comment's bound, so the body ends with
        // the closing fence and then the line that says so.
        assert!(body.ends_with("z\n`````\n\n(The follow-up was cut to 4000 characters.)\n"));
    }

    #[test]
    fn an_empty_or_blank_follow_up_parses_as_none() {
        // "No follow-up" has one spelling after the parse, so no reader has
        // to test for an empty string as well as `None`.
        for follow_up in ["", "   ", " \n\t "] {
            let message = serde_json::json!({
                "verdict": "pass",
                "risk_class": "logic",
                "reason": "r",
                "follow_up": follow_up,
            })
            .to_string();
            let parsed = parse_review_message(&message);
            assert_eq!(parsed.verdict, Some(ReviewVerdict::Pass), "{message}");
            assert_eq!(parsed.follow_up, None, "{message}");
        }
    }

    #[test]
    fn a_follow_up_ending_in_a_key_and_colon_keeps_its_closing_fence() {
        // `cache_key:` at the end of the text, then the newline and the
        // closing fence, is the shape the scrubber reads as `KEY: value`.
        // Scrubbing the assembled body redacted the fence and left the code
        // block open; only the reviewer's text is scrubbed.
        let body = render_follow_up_comment(322, None, Some("rename the map's cache_key:"), false)
            .unwrap();
        assert!(
            body.ends_with("```text\nrename the map's cache_key:\n```\n"),
            "{body}"
        );
    }

    #[test]
    fn a_follow_up_comment_names_the_head_only_when_it_is_a_commit_sha() {
        // The head comes from `gh pr list`, which nothing validates. Only a
        // full hexadecimal SHA is quoted; anything else is left out rather
        // than interpolated into the comment's markdown.
        let sha = "0123456789abcdefABCDEF0123456789abcdef01";
        let body = render_follow_up_comment(322, Some(sha), Some("x"), false).unwrap();
        assert!(body.contains("PR #322 at `0123456789ab`**"), "{body}");

        for bad in [
            "",
            "abc1234",
            "`** @someone\n# heading",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
            "0123456789abcdef0123456789abcdef0123456`",
        ] {
            let body = render_follow_up_comment(322, Some(bad), Some("x"), false).unwrap();
            assert!(
                body.contains("**Autopilot review follow-up for PR #322**\n"),
                "{bad:?}: {body}"
            );
            assert!(!body.contains("@someone"), "{bad:?}: {body}");
        }
    }

    #[test]
    fn a_follow_up_comment_says_when_the_text_was_cut() {
        // Cut here, at the comment's own bound.
        let long = "z".repeat(MAX_FOLLOW_UP_CHARS + 1);
        let body = render_follow_up_comment(322, None, Some(&long), false).unwrap();
        let marker = "\n```\n\n(The follow-up was cut to 4000 characters.)\n";
        assert!(body.ends_with(marker), "{}", &body[body.len() - 120..]);

        // Exactly at the bound nothing was cut, and nothing says so.
        let exact = "z".repeat(MAX_FOLLOW_UP_CHARS);
        let body = render_follow_up_comment(322, None, Some(&exact), false).unwrap();
        assert!(body.ends_with("z\n```\n"), "{}", &body[body.len() - 120..]);

        // Cut before it got here: the caller says so.
        let body = render_follow_up_comment(322, None, Some("short"), true).unwrap();
        assert!(body.ends_with(marker), "{body}");
    }

    #[test]
    fn a_follow_up_comment_is_worded_for_any_round() {
        // `follow_up` is accepted and posted in every round, so the comment
        // must not say the findings are in code an earlier round judged.
        let body = render_follow_up_comment(322, None, Some("x"), false).unwrap();
        assert!(
            body.contains("non-blocking findings that did not change the verdict"),
            "{body}"
        );
        assert!(!body.contains("earlier"), "{body}");
        assert!(body.contains("opened no issue"), "{body}");
    }

    #[test]
    fn a_follow_up_of_four_thousand_backticks_is_still_fenced_whole() {
        // The worst case for the body bound: the text is all backticks, so
        // each fence is one longer than the text.
        let text = "`".repeat(MAX_FOLLOW_UP_CHARS);
        let body = render_follow_up_comment(322, None, Some(&text), false).unwrap();
        let fence = "`".repeat(MAX_FOLLOW_UP_CHARS + 1);
        assert!(body.chars().count() <= MAX_FOLLOW_UP_COMMENT_CHARS);
        assert!(
            body.ends_with(&format!("{fence}text\n{text}\n{fence}\n")),
            "the closing fence was cut off"
        );
    }

    /// The PR branch after `other` was merged into it: `first` → `second` →
    /// a merge commit, which is returned.
    fn merge_other_into_the_pr_branch(repo: &Path) -> String {
        crate::autopilot::test_git::output(
            repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "Merge other into the PR branch",
                "other",
            ],
        );
        crate::autopilot::test_git::run(repo, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_merge_commit_since_the_last_judged_head_falls_back_to_round_one() {
        // The base was merged into the PR branch after the last judged
        // review. That head is an ancestor of the merge, but
        // `git diff <last>..<head>` now holds everything the merge brought
        // in, which is not the fix. The whole PR is reviewed again.
        let (repo, _, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        review_at(&db, &request, &second, needs_changes("finding"));
        let merged = merge_other_into_the_pr_branch(repo.path());
        assert!(
            crate::autopilot::worktree::commit_is_ancestor(repo.path(), &second, &merged).unwrap()
        );
        let prompt = review_at(&db, &request, &merged, passing_outcome(RiskClass::Logic));
        assert_eq!(prompt, round_one_prompt(&request));
        assert_eq!(
            reviews_for_issue(&db, &issue).unwrap()[1].round,
            Some(ReviewRound::Whole {
                why: WholePrReason::MergeSinceLastJudgedHead
            })
        );
    }

    #[test]
    fn a_third_round_reads_the_fix_from_the_second_and_quotes_both_findings_oldest_first() {
        let (repo, first, second, _) = fix_history_repo();
        std::fs::write(repo.path().join("third.txt"), "third").unwrap();
        crate::autopilot::test_git::output(repo.path(), &["add", "-A"]);
        crate::autopilot::test_git::output(
            repo.path(),
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                "third",
            ],
        );
        let third = crate::autopilot::test_git::run(repo.path(), &["rev-parse", "HEAD"]);
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        review_at(&db, &request, &first, needs_changes("round one finding"));
        review_at(&db, &request, &second, needs_changes("round two finding"));
        let prompt = review_at(&db, &request, &third, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("git diff {second}..{third}")),
            "{prompt}"
        );
        assert!(
            !prompt.contains(&format!("git diff {first}..")),
            "the fix starts at the last judged head, not the first: {prompt}"
        );
        assert!(
            prompt.contains(
                "Earlier finding 1:\n> round one finding\n\nEarlier finding 2:\n> round two finding\n"
            ),
            "{prompt}"
        );
    }

    #[test]
    fn a_push_after_a_pass_is_a_later_round_that_quotes_no_pass_reason_as_a_finding() {
        // The issue's later round follows any earlier judged review, a pass
        // included. But a pass found nothing: its reason is not a finding,
        // and the commits after it are not a fix for one.
        let (repo, first, second, _) = fix_history_repo();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        // Passed, then pushed: nothing to quote.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &first, passing_outcome(RiskClass::Logic));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("git diff {first}..{second}")),
            "{prompt}"
        );
        assert!(prompt.contains("LATER review round"), "{prompt}");
        assert!(
            prompt.contains(&format!("judged this PR at commit {first} and passed it")),
            "{prompt}"
        );
        assert!(!prompt.contains("looks correct"), "{prompt}");
        assert!(
            !prompt.contains("fix for what that review found"),
            "{prompt}"
        );
        assert!(
            prompt.contains("No earlier round asked for changes"),
            "{prompt}"
        );

        // Asked for changes, then pushed: the fix, and the finding quoted.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &first, needs_changes("off by one"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains("are the agent's fix for what that review found"),
            "{prompt}"
        );
        assert!(
            prompt.contains("Earlier finding 1:\n> off by one\n"),
            "{prompt}"
        );
        assert!(!prompt.contains("passed it"), "{prompt}");
    }

    #[test]
    fn a_later_round_after_a_pass_still_quotes_the_findings_of_rounds_before_it() {
        // needs_changes at `first`, pass at `second`, then a push. The last
        // review passed, so the new commits are not a fix; the older
        // finding is still quoted, and the pass's reason is not.
        let (repo, first, second, _) = fix_history_repo();
        let merged = merge_free_third_commit(repo.path());
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());

        review_at(&db, &request, &first, needs_changes("off by one"));
        review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        let prompt = review_at(&db, &request, &merged, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(&format!("judged this PR at commit {second} and passed it")),
            "{prompt}"
        );
        assert!(
            prompt.contains("Earlier finding 1:\n> off by one\n"),
            "{prompt}"
        );
        assert!(!prompt.contains("looks correct"), "{prompt}");
        assert!(
            !prompt.contains("fix for what that review found"),
            "{prompt}"
        );
    }

    /// One more ordinary commit on the PR branch; its SHA.
    fn merge_free_third_commit(repo: &Path) -> String {
        std::fs::write(repo.join("third.txt"), "third").unwrap();
        crate::autopilot::test_git::output(repo, &["add", "-A"]);
        crate::autopilot::test_git::output(
            repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                "third",
            ],
        );
        crate::autopilot::test_git::run(repo, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_later_round_quotes_earlier_follow_ups_so_they_are_not_posted_again() {
        let (repo, first, second, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));

        let mut outcome = needs_changes("off by one");
        outcome.follow_up = Some(format!("rename x in foo.rs\nand in bar.rs {token}"));
        review_at(&db, &request, &first, outcome);
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(
            prompt.contains(
                "Earlier follow-up 1:\n> rename x in foo.rs\n> and in bar.rs [REDACTED]\n"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains("Do not put any of them in `follow_up` again"),
            "{prompt}"
        );
        assert!(!prompt.contains(&token), "{prompt}");

        // With no earlier follow-up the prompt has no such section.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &first, needs_changes("off by one"));
        let prompt = review_at(&db, &request, &second, passing_outcome(RiskClass::Logic));
        assert!(!prompt.contains("Earlier follow-up"), "{prompt}");
        assert!(!prompt.contains("`follow_up` again"), "{prompt}");
    }

    #[test]
    fn review_pr_returns_a_scrubbed_bounded_reason_and_follow_up_and_says_what_was_cut() {
        // Scrubbed here rather than by each caller, so a caller cannot print
        // or post the reviewer's text raw by forgetting to.
        let (repo, first, _, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = ReviewRequest {
            head_sha: Some(first),
            ..sample_request(&issue, &gates, repo.path())
        };
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let outcome = ReviewOutcome {
            reason: Some(format!("reason {token}")),
            follow_up: Some(format!(
                "follow {token} {}",
                "y".repeat(MAX_LINEAGE_FIELD_CHARS)
            )),
            ..passing_outcome(RiskClass::Logic)
        };
        let review = review_pr(&db, &mut StubRunner::returning(outcome), &request).unwrap();
        assert_eq!(review.outcome.reason.as_deref(), Some("reason [REDACTED]"));
        let follow_up = review.outcome.follow_up.as_deref().unwrap();
        assert!(
            follow_up.starts_with("follow [REDACTED] yyy"),
            "{follow_up}"
        );
        assert_eq!(follow_up.chars().count(), MAX_LINEAGE_FIELD_CHARS);
        assert!(review.follow_up_truncated);

        // The stored record carries the same flags `reason` has.
        let drawer = db
            .get_drawer(review.record_drawer_id.as_deref().unwrap())
            .unwrap()
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
        assert_eq!(body["follow_up_redacted"], true, "{body}");
        assert_eq!(body["follow_up_truncated"], true, "{body}");
        assert_eq!(body["reason_truncated"], false, "{body}");

        // Nothing cut, nothing flagged.
        let review = review_pr(
            &db,
            &mut StubRunner::returning(ReviewOutcome {
                follow_up: Some("short".into()),
                ..passing_outcome(RiskClass::Logic)
            }),
            &request,
        )
        .unwrap();
        assert!(!review.follow_up_truncated);
        let drawer = db
            .get_drawer(review.record_drawer_id.as_deref().unwrap())
            .unwrap()
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
        assert_eq!(body["follow_up_redacted"], false, "{body}");
        assert_eq!(body["follow_up_truncated"], false, "{body}");
    }

    #[test]
    fn a_review_recorded_before_403_still_reads_back() {
        // The fields #403 added to the stored body are all defaulted, so a
        // drawer written before them is still a readable review.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let recorded = record_review(&db, &sample_record(&issue, "finding")).unwrap();
        let drawer = db.get_drawer(&recorded.drawer_id).unwrap().unwrap();
        let mut body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
        let object = body.as_object_mut().unwrap();
        for key in [
            "follow_up",
            "follow_up_redacted",
            "follow_up_truncated",
            "round",
        ] {
            assert!(object.remove(key).is_some(), "{key} is stored");
        }
        let old: ReviewBody = serde_json::from_value(body).unwrap();
        assert_eq!(old.follow_up, None);
        assert!(!old.follow_up_redacted && !old.follow_up_truncated);
        assert_eq!(old.round, None);
    }

    #[test]
    fn every_fallback_to_the_whole_pr_records_why_and_a_later_round_records_its_start() {
        let (repo, first, second, sibling) = fix_history_repo();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        let round_of = |db: &Database, head: &str| -> Option<ReviewRound> {
            let request = ReviewRequest {
                head_sha: Some(head.to_string()),
                ..request
            };
            let review = review_pr(
                db,
                &mut StubRunner::returning(needs_changes("finding")),
                &request,
            )
            .unwrap();
            // What the caller is told is what was stored.
            let stored = reviews_for_issue(db, &issue).unwrap();
            assert_eq!(stored.last().unwrap().round, review.round);
            review.round
        };
        let whole = |why| Some(ReviewRound::Whole { why });

        let db = Database::open_in_memory().unwrap();
        assert_eq!(
            round_of(&db, &first),
            whole(WholePrReason::NoEarlierJudgedReview)
        );
        assert_eq!(
            round_of(&db, &second),
            Some(ReviewRound::Later {
                last_judged_head: first.clone()
            })
        );
        assert_eq!(
            round_of(&db, &second),
            whole(WholePrReason::SameHeadAsLastJudged)
        );
        assert_eq!(
            round_of(&db, &sibling),
            whole(WholePrReason::LastJudgedHeadNotAnAncestor)
        );

        // A commit this checkout does not have: git cannot tell, which is
        // not the same answer as "not an ancestor".
        let db = Database::open_in_memory().unwrap();
        let mut absent = sample_record(&issue, "finding");
        absent.head_sha = Some("1".repeat(40));
        record_review(&db, &absent).unwrap();
        assert_eq!(
            round_of(&db, &second),
            whole(WholePrReason::AncestryUnreadable)
        );

        // A recorded head that is not a commit SHA never reaches git.
        for bad in ["--help", "abc1234"] {
            let db = Database::open_in_memory().unwrap();
            let mut record = sample_record(&issue, "finding");
            record.head_sha = Some(bad.to_string());
            record_review(&db, &record).unwrap();
            assert_eq!(
                round_of(&db, &second),
                whole(WholePrReason::AncestryUnreadable),
                "{bad}"
            );
        }

        let db = Database::open_in_memory().unwrap();
        let mut record = sample_record(&issue, "finding");
        record.head_sha = None;
        record_review(&db, &record).unwrap();
        assert_eq!(
            round_of(&db, &second),
            whole(WholePrReason::LastJudgedHeadUnrecorded)
        );

        let db = Database::open_in_memory().unwrap();
        let mut record = sample_record(&issue, "finding");
        record.head_sha = Some(first.clone());
        record.base_branch = None;
        record_review(&db, &record).unwrap();
        assert_eq!(
            round_of(&db, &second),
            whole(WholePrReason::LastJudgedBaseUnrecorded)
        );

        let db = Database::open_in_memory().unwrap();
        let mut record = sample_record(&issue, "finding");
        record.head_sha = Some(first.clone());
        record.base_branch = Some("release".into());
        record_review(&db, &record).unwrap();
        assert_eq!(
            round_of(&db, &second),
            whole(WholePrReason::BaseChangedSinceLastJudged)
        );
    }

    #[test]
    fn a_fallback_to_the_whole_pr_is_logged_and_a_git_failure_is_a_warning() {
        let (repo, first, second, sibling) = fix_history_repo();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        let logged = |db: &Database, head: &str| -> String {
            crate::autopilot::worktree::testing::with_captured_log(|| {
                review_at(db, &request, head, needs_changes("finding"))
            })
            .1
        };

        // Git said no: a fallback, named, and not a fault.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &sibling, needs_changes("finding"));
        let log = logged(&db, &second);
        assert!(
            log.contains("autopilot review fell back to the whole PR"),
            "{log}"
        );
        assert!(
            log.contains("the last judged head is not an ancestor of this head"),
            "{log}"
        );
        assert!(!log.contains("WARN"), "{log}");

        // Git could not say: the same fallback, and a warning with git's
        // own error, so a broken checkout is not read as a force-push.
        let db = Database::open_in_memory().unwrap();
        let mut absent = sample_record(&issue, "finding");
        absent.head_sha = Some("1".repeat(40));
        record_review(&db, &absent).unwrap();
        let log = logged(&db, &second);
        assert!(log.contains("WARN"), "{log}");
        assert!(
            log.contains("autopilot could not compare the last judged head"),
            "{log}"
        );
        assert!(log.contains("merge-base --is-ancestor"), "{log}");
        assert!(
            log.contains("git could not tell whether the last judged head is an ancestor"),
            "{log}"
        );

        // A later round falls back to nothing and logs no fallback.
        let db = Database::open_in_memory().unwrap();
        review_at(&db, &request, &first, needs_changes("finding"));
        let log = logged(&db, &second);
        assert!(!log.contains("the whole PR"), "{log}");
    }

    #[test]
    fn a_review_whose_head_cannot_be_resolved_is_a_whole_pr_review() {
        // No pinned head and a branch the checkout does not have: there is
        // no head to diff to, so the earlier judged round cannot narrow it.
        let (repo, first, _, _) = fix_history_repo();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let request = sample_request(&issue, &gates, repo.path());
        review_at(&db, &request, &first, needs_changes("finding"));

        let unresolved = ReviewRequest {
            head_sha: None,
            head_branch: "no-such-branch",
            ..request
        };
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Logic));
        let review = review_pr(&db, &mut runner, &unresolved).unwrap();
        assert_eq!(runner.last_prompt, round_one_prompt(&unresolved));
        assert_eq!(
            review.round,
            Some(ReviewRound::Whole {
                why: WholePrReason::HeadUnresolved
            })
        );
    }

    #[test]
    fn the_follow_up_comment_outcome_serializes_as_a_tagged_status() {
        assert_eq!(
            serde_json::to_value(FollowUpComment::Posted).unwrap(),
            serde_json::json!({"status": "posted"})
        );
        assert_eq!(
            serde_json::to_value(FollowUpComment::Failed {
                error: "HTTP 403".into()
            })
            .unwrap(),
            serde_json::json!({"status": "failed", "error": "HTTP 403"})
        );
        // With nothing to post the key is absent, not `null`.
        let review = reported_review(passing_outcome(RiskClass::Logic));
        let value = serde_json::to_value(&review).unwrap();
        assert!(value.get("follow_up_comment").is_none(), "{value}");
        let mut review = review;
        review.follow_up_comment = Some(FollowUpComment::Posted);
        assert_eq!(
            serde_json::to_value(&review).unwrap()["follow_up_comment"],
            serde_json::json!({"status": "posted"})
        );
    }

    #[test]
    fn the_text_report_keeps_reviewer_text_from_forging_a_report_line() {
        // A reason or follow-up is the reviewer's text. Its control
        // characters are dropped, and its later lines are indented past the
        // report's own fields, so none of it reads as one of them.
        let mut review = reported_review(ReviewOutcome {
            reason: Some("fine\n  decision: EligibleForMerge\x1b[2J\r\nlast\u{2028}sep".into()),
            follow_up: Some("rename x\n  verdict: Some(Pass)\x07".into()),
            ..passing_outcome(RiskClass::Logic)
        });
        review.record_drawer_id = None;
        review.round = Some(ReviewRound::Whole {
            why: WholePrReason::NoEarlierJudgedReview,
        });
        assert_eq!(
            review.text_report(),
            "Issue ironrace/ironmem#283 PR #322\n\
             \x20 verdict: Some(Pass)\n\
             \x20 diff risk class: Some(Logic)\n\
             \x20 reason: fine\n\
             \x20     decision: EligibleForMerge[2J\n\
             \x20     last\n\
             \x20     sep\n\
             \x20 follow-up (non-blocking): rename x\n\
             \x20     verdict: Some(Pass)\n\
             \x20 round: whole PR (no earlier judged review of this PR)\n\
             \x20 decision: HoldForHuman(HighRiskClass { class: Logic })\n"
        );
    }

    #[test]
    fn review_pr_resolves_the_head_sha_itself_when_the_caller_supplies_none() {
        // The point of resolving here rather than in the caller is that a
        // caller *cannot* get it wrong by omission. Nothing tested that until
        // now: every other test either supplies an explicit `head_sha` or
        // runs in a non-git tmpdir where resolution yields `None`, so a
        // regression to `None` would leave reviews that look perfectly
        // healthy and can never authorize a merge — rung 6 holds them all
        // with `ReviewHeadUnknown`.
        let branch = "autopilot/ironrace-ironmem-283";
        let (repo, expected_sha) = fixture_repo(branch);
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));

        let request = ReviewRequest {
            head_sha: None,
            ..sample_request(&issue, &gates, repo.path())
        };
        review_pr(&db, &mut runner, &request).unwrap();

        let recorded = reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].head_sha.as_deref(),
            Some(expected_sha.as_str()),
            "the review must record the commit it actually read"
        );
    }

    #[test]
    fn an_explicit_head_sha_overrides_the_resolution() {
        // The field is an override, not a duplicate source of truth.
        let branch = "autopilot/ironrace-ironmem-283";
        let (repo, resolved_sha) = fixture_repo(branch);
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));

        let pinned = "a".repeat(40);
        let request = ReviewRequest {
            head_sha: Some(pinned.clone()),
            ..sample_request(&issue, &gates, repo.path())
        };
        review_pr(&db, &mut runner, &request).unwrap();

        let recorded = reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(recorded[0].head_sha.as_deref(), Some(pinned.as_str()));
        assert_ne!(recorded[0].head_sha.as_deref(), Some(resolved_sha.as_str()));
    }

    #[test]
    fn an_unresolvable_head_yields_none_rather_than_a_wrong_sha() {
        // "We could not tell" must stay unknown: rung 6 fails closed on it,
        // and any fabricated value would be a merge authorization for a
        // commit nobody read.
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));

        let request = ReviewRequest {
            head_sha: None,
            ..sample_request(&issue, &gates, dir.path())
        };
        review_pr(&db, &mut runner, &request).unwrap();

        let recorded = reviews_for_issue(&db, &issue).unwrap();
        assert_eq!(recorded[0].head_sha, None);
    }

    #[test]
    fn a_clean_low_risk_review_is_recorded_and_eligible() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test --workspace".to_string()];
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));

        let review = review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        assert!(review.dispatched());
        assert!(review.decision.is_eligible());
        assert!(review.record_drawer_id.is_some());
        assert_eq!(runner.calls, 1);
        // The prompt the reviewer saw came from the approved gate config,
        // never authored separately.
        assert!(runner.last_prompt.contains("cargo test --workspace"));
    }

    #[test]
    fn a_reviewer_launch_failure_is_recorded_and_held_not_propagated() {
        // The spec's "Reviewer itself fails to run ⇒ treated as NOT
        // reviewed". Returning `Err` here would let a caller retry it into a
        // loop, and would leave no record that the PR was ever looked at.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut runner = StubRunner::failing_to_launch("no codex on PATH");

        let review = review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        assert!(
            review.dispatched(),
            "a launch failure is not a refusal — it produced a recorded, held review"
        );
        assert_eq!(review.refusal, None);
        assert_eq!(
            review.decision,
            MergeDecision::HoldForHuman(HoldReason::ReviewerDidNotRun)
        );
        assert!(review.record_drawer_id.is_some());
        // The prompt was chosen before the launch failed, and which one is
        // still reported and stored (#403).
        let whole = Some(ReviewRound::Whole {
            why: WholePrReason::NoEarlierJudgedReview,
        });
        assert_eq!(review.round, whole);
        assert_eq!(reviews_for_issue(&db, &issue).unwrap()[0].round, whole);
    }

    #[test]
    fn an_unpriced_review_is_banked_as_unpriced_never_as_free() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));

        review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        let today = super::super::today_utc();
        let ledger = super::super::budget::get_daily_spend(&db, &today)
            .unwrap()
            .expect("the review must appear on the day's ledger");
        assert_eq!(ledger.unpriced_review_count, 1);
        assert_eq!(ledger.unpriced_dispatch_count, 0);
        assert_eq!(ledger.dispatch_count, 0);
        assert_eq!(ledger.total_cost_usd, 0.0);
    }

    #[test]
    fn a_reviewer_that_never_launched_does_not_burn_an_unpriced_slot() {
        // The unpriced counter is the *only* bound on reviewer spend that
        // holds today, so charging it for an invocation that never spawned
        // would let a broken `codex` exhaust the day's reviews for free —
        // and would then report the breakage as `UnpricedReviewCapReached`,
        // destroying the "retry tomorrow vs. something is broken" split that
        // `PrReview::refusal` exists to preserve. Rung 4 draws the same line:
        // a dispatch that errored banks no cost.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut runner = StubRunner::failing_to_launch("no codex on PATH");

        for _ in 0..5 {
            let review = review_pr(
                &db,
                &mut runner,
                &sample_request(&issue, &gates, Path::new("/repo")),
            )
            .unwrap();
            assert_eq!(review.refusal, None, "a launch failure is never a refusal");
        }

        let today = super::super::today_utc();
        match super::super::budget::get_daily_spend(&db, &today).unwrap() {
            None => {}
            Some(ledger) => {
                assert_eq!(
                    ledger.unpriced_review_count, 0,
                    "a reviewer that never spawned spent nothing"
                );
                assert_eq!(ledger.unpriced_dispatch_count, 0);
                assert_eq!(ledger.dispatch_count, 0);
            }
        }
    }

    #[test]
    fn a_nonsensical_reported_price_does_not_discard_a_completed_review() {
        // A harness reporting a negative, NaN, or infinite price must not
        // turn a review that actually ran into an `Err` that throws away its
        // record and its merge decision — and must not be believed either.
        // It lands on the unpriced counter: unknown, never free.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let bogus_prices = [-1.0_f64, f64::NAN, f64::INFINITY];
        for bogus in bogus_prices {
            let mut outcome = passing_outcome(RiskClass::Documentation);
            outcome.total_cost_usd = Some(bogus);
            let mut runner = StubRunner::returning(outcome);
            let review = review_pr(
                &db,
                &mut runner,
                &sample_request(&issue, &gates, Path::new("/repo")),
            )
            .expect("a bogus price must not sink the review");
            assert!(review.record_drawer_id.is_some());
        }

        let ledger = super::super::budget::get_daily_spend(&db, &super::super::today_utc())
            .unwrap()
            .unwrap();
        assert_eq!(ledger.total_cost_usd, 0.0);
        assert_eq!(ledger.dispatch_count, 0);
        assert_eq!(
            ledger.unpriced_review_count,
            bogus_prices.len() as u32,
            "an unusable price is unknown spend, not zero spend"
        );
        assert_eq!(ledger.unpriced_dispatch_count, 0);
    }

    #[test]
    fn a_ceiling_that_cannot_bind_is_rejected_rather_than_silently_ignored() {
        // `spent_today >= NaN` is always false, so a NaN ceiling would make
        // the dollar bound vanish instead of failing closed. Same check
        // `RunConfig::validate` applies to the IC path.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));

        for bad in [f64::NAN, 0.0, -1.0, f64::INFINITY] {
            let request = ReviewRequest {
                daily_budget_usd: bad,
                ..sample_request(&issue, &gates, Path::new("/repo"))
            };
            assert!(
                review_pr(&db, &mut runner, &request).is_err(),
                "daily_budget_usd {bad} must be rejected"
            );
        }
        assert_eq!(
            runner.calls, 0,
            "no reviewer may run on an unusable ceiling"
        );
    }

    #[test]
    fn a_priced_review_is_banked_against_the_running_total() {
        // No harness reports a price today, but the accounting path must
        // already be right for the one that eventually does.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.total_cost_usd = Some(0.04);
        let mut runner = StubRunner::returning(outcome);

        review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        let today = super::super::today_utc();
        let ledger = super::super::budget::get_daily_spend(&db, &today)
            .unwrap()
            .unwrap();
        assert!((ledger.total_cost_usd - 0.04).abs() < 1e-9);
        assert_eq!(ledger.dispatch_count, 1);
        assert_eq!(ledger.unpriced_dispatch_count, 0);
        assert_eq!(ledger.unpriced_review_count, 0);
    }

    #[test]
    fn an_exhausted_daily_budget_refuses_to_dispatch_a_reviewer() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let today = super::super::today_utc();
        super::super::budget::accumulate_daily_spend(&db, &today, 25.0).unwrap();

        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));
        let review = review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        assert_eq!(runner.calls, 0, "no reviewer may run past the daily cap");
        assert!(!review.dispatched());
        assert_eq!(review.refusal, Some(ReviewRefusal::DailyBudgetExhausted));
        assert_eq!(
            review.decision,
            MergeDecision::HoldForHuman(HoldReason::ReviewerDidNotRun),
            "an unreviewed PR is held whatever the reason it went unreviewed"
        );
        // Nothing ran, so nothing is recorded: a refusal is not a review.
        assert_eq!(review.record_drawer_id, None);
        assert_eq!(
            db.get_drawers(Some(WING), Some(ROOM), usize::MAX)
                .unwrap()
                .len(),
            1,
            "only the pre-existing ledger drawer should be present"
        );
    }

    #[test]
    fn unpriced_reviews_are_bounded_by_count_because_dollars_cannot_bound_them() {
        // Regression guard for the defect rung 5's end-to-end smoke test
        // caught: six reviews had run, every one unpriced, so the ledger
        // still read $0.00 and a `--daily-budget-usd 0.01` refusal never
        // fired. A dollar ceiling is inert against an invocation that
        // reports no dollars, so the bound has to be a count.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let today = super::super::today_utc();

        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));
        for _ in 0..3 {
            let request = ReviewRequest {
                max_unpriced_reviews_per_day: 3,
                ..sample_request(&issue, &gates, Path::new("/repo"))
            };
            let review = review_pr(&db, &mut runner, &request).unwrap();
            assert!(review.dispatched());
        }

        // The dollar ledger has not moved at all — which is exactly why it
        // could never have stopped this on its own.
        assert_eq!(
            super::super::budget::get_daily_spend(&db, &today)
                .unwrap()
                .unwrap()
                .total_cost_usd,
            0.0
        );

        let request = ReviewRequest {
            max_unpriced_reviews_per_day: 3,
            ..sample_request(&issue, &gates, Path::new("/repo"))
        };
        let review = review_pr(&db, &mut runner, &request).unwrap();
        assert_eq!(runner.calls, 3, "the fourth review must not have launched");
        assert!(!review.dispatched());
        assert_eq!(
            review.refusal,
            Some(ReviewRefusal::UnpricedReviewCapReached)
        );
        assert_eq!(review.record_drawer_id, None);
        assert_eq!(
            review.decision,
            MergeDecision::HoldForHuman(HoldReason::ReviewerDidNotRun)
        );
    }

    #[test]
    fn the_review_cap_trips_on_its_own_counter_and_ignores_ic_timeouts() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let today = super::super::today_utc();
        for _ in 0..10 {
            super::super::budget::record_unpriced_dispatch(&db, &today).unwrap();
        }
        let mut runner = StubRunner::returning(passing_outcome(RiskClass::Documentation));
        for _ in 0..2 {
            let request = ReviewRequest {
                max_unpriced_reviews_per_day: 2,
                ..sample_request(&issue, &gates, Path::new("/repo"))
            };
            assert!(review_pr(&db, &mut runner, &request).unwrap().dispatched());
        }
        let request = ReviewRequest {
            max_unpriced_reviews_per_day: 2,
            ..sample_request(&issue, &gates, Path::new("/repo"))
        };
        let review = review_pr(&db, &mut runner, &request).unwrap();
        assert_eq!(
            review.refusal,
            Some(ReviewRefusal::UnpricedReviewCapReached)
        );
        let ledger = super::super::budget::get_daily_spend(&db, &today)
            .unwrap()
            .unwrap();
        assert_eq!(ledger.unpriced_review_count, 2);
        assert_eq!(ledger.unpriced_dispatch_count, 10);
    }

    #[test]
    fn a_priced_reviewer_is_still_bounded_by_the_dollar_ceiling() {
        // The count cap must not have displaced the dollar one: a harness
        // that does report a price stays bounded by spend, as the spec's
        // ledger intends.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let today = super::super::today_utc();
        super::super::budget::accumulate_daily_spend(&db, &today, 25.0).unwrap();

        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.total_cost_usd = Some(0.04);
        let mut runner = StubRunner::returning(outcome);
        let review = review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        assert_eq!(runner.calls, 0);
        assert_eq!(review.refusal, Some(ReviewRefusal::DailyBudgetExhausted));
    }

    #[test]
    fn a_needs_changes_review_still_banks_its_spend() {
        // The review cost money whatever it concluded — the same reason rung
        // 4 banks failed dispatches.
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut outcome = passing_outcome(RiskClass::Documentation);
        outcome.verdict = Some(ReviewVerdict::NeedsChanges);
        let mut runner = StubRunner::returning(outcome);

        let review = review_pr(
            &db,
            &mut runner,
            &sample_request(&issue, &gates, Path::new("/repo")),
        )
        .unwrap();

        assert_eq!(
            review.decision,
            MergeDecision::HoldForHuman(HoldReason::NeedsChanges)
        );
        let today = super::super::today_utc();
        assert_eq!(
            super::super::budget::get_daily_spend(&db, &today)
                .unwrap()
                .unwrap()
                .unpriced_review_count,
            1
        );
    }

    // ── choosing a reviewer ─────────────────────────────────────────────

    #[test]
    fn the_default_reviewer_is_muse_and_codex_is_still_reachable() {
        assert_eq!(ReviewerKind::default(), ReviewerKind::Muse);
        assert_eq!(ReviewerKind::parse("muse"), Some(ReviewerKind::Muse));
        assert_eq!(ReviewerKind::parse("codex"), Some(ReviewerKind::Codex));
        assert_eq!(ReviewerKind::parse("  CODEX "), Some(ReviewerKind::Codex));
    }

    #[test]
    fn an_unrecognized_reviewer_is_refused_rather_than_defaulted() {
        // A typo that silently ran the default would be a reviewer swap the
        // operator did not ask for and could not see in the output.
        assert_eq!(ReviewerKind::parse("codx"), None);
        assert_eq!(ReviewerKind::parse(""), None);
    }

    #[test]
    fn every_accepted_spelling_is_listed_for_the_help_text() {
        // ALL feeds both the CLI help and the error message, so a variant
        // added without a spelling here would be unreachable from the command
        // line while looking supported in code.
        for spelling in ReviewerKind::ALL {
            assert!(
                ReviewerKind::parse(spelling).is_some(),
                "ALL lists {spelling}, which parse() rejects"
            );
        }
        assert_eq!(
            ReviewerKind::ALL,
            &["muse", "codex", "codex-github", "claude"]
        );
    }

    // ── the Muse reviewer ───────────────────────────────────────────────

    /// One line of a real `muse exec --json` stream, trimmed to the fields
    /// this module reads. Shaped from Muse Code 1.3.0's own output.
    ///
    /// Built with `json!` rather than a hand-escaped literal: the first
    /// version of these tests used raw strings, and three of them asserted
    /// against JSON that was quietly malformed.
    fn muse_event(payload: serde_json::Value) -> String {
        serde_json::json!({
            "schema_version": 1,
            "sequence": 1,
            "record_type": "event",
            "payload_type": "x",
            "payload": payload,
        })
        .to_string()
    }

    fn muse_terminal_event(text: &str) -> String {
        muse_event(serde_json::json!({
            "kind": "run_terminal",
            "terminal": "completed",
            "text": text,
            "reason": serde_json::Value::Null,
        }))
    }

    #[test]
    fn the_muse_argv_names_every_flag_measured_against_the_real_binary() {
        let spec = MuseReviewSpec {
            model: None,
            prompt_path: std::path::PathBuf::from("/tmp/p.txt"),
        };
        let args = build_muse_argv(&spec, std::path::Path::new("/repo"));

        // `exec` must lead, as it must for Codex: it is the subcommand.
        assert_eq!(args[0], "exec");
        // The prompt travels as a file, so a prompt opening with `-` can
        // never be dispatched as a flag.
        let i = args.iter().position(|a| a == "--prompt-file").unwrap();
        assert_eq!(args[i + 1], "/tmp/p.txt");
        // Read-only, and nobody to answer an approval prompt.
        assert!(args.contains(&"--disable-write".to_string()));
        // The network half. Measured: without it the reviewer can reach
        // GitHub, and nothing else in this module can see a remote action.
        let i = args.iter().position(|a| a == "--sandbox-network").unwrap();
        assert_eq!(args[i + 1], "restricted");
        let i = args.iter().position(|a| a == "--approval-mode").unwrap();
        assert_eq!(args[i + 1], "never");
        // "Holds no state", enforced — Muse's spelling of `--ephemeral`.
        // Without it every review leaves a resumable session transcript on
        // disk, forever, under an unattended `advance`.
        assert!(args.contains(&"--no-session-log".to_string()));
        // The workspace root is named, not inherited from the cwd.
        let i = args.iter().position(|a| a == "--workspace").unwrap();
        assert_eq!(args[i + 1], "/repo");
        // Flags Codex has and Muse does not. Asserted because writing them by
        // analogy is exactly how this breaks: `muse exec` rejects an unknown
        // flag, and a stub accepts one silently.
        assert!(!args.contains(&"--output-schema".to_string()));
        assert!(!args.contains(&"-o".to_string()));
        assert!(!args.contains(&"-s".to_string()));
        // `--ephemeral` is spelled `--no-session-log` here, asserted above.
        // Absence of Codex's spelling is not absence of the property.
        assert!(!args.contains(&"--ephemeral".to_string()));
    }

    #[test]
    fn a_muse_model_is_passed_only_when_one_was_asked_for() {
        let spec = MuseReviewSpec {
            model: Some("some-model".into()),
            prompt_path: std::path::PathBuf::from("/tmp/p.txt"),
        };
        let args = build_muse_argv(&spec, std::path::Path::new("/repo"));
        let i = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[i + 1], "some-model");

        let spec = MuseReviewSpec {
            model: None,
            prompt_path: std::path::PathBuf::from("/tmp/p.txt"),
        };
        let args = build_muse_argv(&spec, std::path::Path::new("/repo"));
        assert!(!args.contains(&"--model".to_string()));
    }

    #[test]
    fn the_terminal_event_supplies_the_message_and_the_outcome() {
        let stream = format!(
            "muse: workspace root: /repo (cwd default)\n{}\n{}\n",
            muse_event(serde_json::json!({"kind": "run_output_delta", "text": "partial"})),
            muse_terminal_event(r#"{"verdict":"pass"}"#),
        );
        let terminal = parse_muse_terminal(&stream).unwrap();
        assert_eq!(terminal.terminal, MUSE_TERMINAL_COMPLETED);
        assert_eq!(terminal.text, r#"{"verdict":"pass"}"#);
    }

    #[test]
    fn a_human_readable_notice_does_not_discard_the_stream() {
        // Muse's own notices go to stderr on 1.3.0, but the parser must not
        // depend on that: a strict parse would reject the whole stream over
        // one line carrying no events, and report a completed review as one
        // that produced nothing.
        let stream = format!(
            "tbh: reasoning effort ultra is not available\nmuse: workspace root: /x\n{}\n",
            muse_terminal_event("ok"),
        );
        assert!(parse_muse_terminal(&stream).is_some());
    }

    #[test]
    fn a_failed_subtask_is_not_the_runs_verdict() {
        // Measured: a skill-reminder task failed while the run completed.
        // Reading task failures as the outcome would hold a PR on a failure
        // the run did not have.
        let stream = format!(
            "{}\n{}\n",
            muse_event(serde_json::json!({
                "kind": "task_lifecycle",
                "event": {"kind": "failed", "reason": "invalid run configuration"},
            })),
            muse_terminal_event("ok"),
        );
        let terminal = parse_muse_terminal(&stream).unwrap();
        assert_eq!(terminal.terminal, MUSE_TERMINAL_COMPLETED);
    }

    #[test]
    fn a_stream_with_no_terminal_event_yields_nothing() {
        let stream = format!(
            "{}\n",
            muse_event(serde_json::json!({"kind": "run_output_delta", "text": "x"})),
        );
        assert!(parse_muse_terminal(&stream).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_muse_review_that_never_reached_a_terminal_event_is_not_a_success() {
        // Exit zero is not enough. A run that ends without a `run_terminal`
        // still exits, and recording it as "ran, no verdict" would count an
        // unfinished review as a completed one — the same conflation that
        // lets an infrastructure failure read as a judgment.
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_reviewer(
            dir.path(),
            "muse-silent",
            "#!/bin/sh\necho not-json\nexit 0\n",
        );

        let outcome = run_muse_review_bounded(
            &bin,
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(!outcome.process_success);
        assert!(outcome.verdict.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_run_that_did_not_complete_loses_its_verdict_too() {
        // A run can end some other way *after* the model has printed a
        // verdict-shaped last message. Keeping that verdict while flipping
        // `process_success` is not enough: `advance`'s remediation arm reads
        // the stored `needs_changes` and re-dispatches the IC against its
        // attempt cap without consulting the flag, so an unfinished review
        // would cost a real attempt.
        let dir = tempfile::tempdir().unwrap();
        let event = muse_event(serde_json::json!({
            "kind": "run_terminal",
            "terminal": "aborted",
            "text": r#"{"verdict":"needs_changes","risk_class":"logic","reason":"a finding"}"#,
            "reason": "turn limit reached",
        }));
        let script = format!("#!/bin/sh\ncat <<'MUSEEOF'\n{event}\nMUSEEOF\nexit 0\n");
        let bin = stub_reviewer(dir.path(), "muse-aborted", &script);

        let outcome = run_muse_review_bounded(
            &bin,
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(!outcome.process_success);
        assert!(
            outcome.verdict.is_none(),
            "an unfinished run's verdict must be discarded, not merely flagged"
        );
        assert!(outcome.risk_class.is_none());
        // How it ended is still reported, so a human holding the PR can see
        // the difference between "no reply" and "stopped part-way".
        assert!(outcome
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("aborted"));
    }

    #[cfg(unix)]
    #[test]
    fn a_reviewer_that_edits_the_checkout_loses_its_verdict() {
        // Muse has no flag that makes the workspace read-only to the shell —
        // measured live on 1.3.0, a shell write goes through unprompted. So
        // the guarantee is this check, and a reviewer that writes to the tree
        // it is judging must not be able to hand back a `pass` on it.
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "t"],
        ] {
            crate::autopilot::test_git::output(repo, &args);
        }
        std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
        for args in [vec!["add", "-A"], vec!["commit", "-qm", "seed"]] {
            crate::autopilot::test_git::output(repo, &args);
        }

        let event = muse_terminal_event(
            r#"{"verdict":"pass","risk_class":"documentation","reason":"looks fine","follow_up":"rename x in foo.rs"}"#,
        );
        // The stub reports a clean PASS *and* edits the checkout, which is
        // exactly the shape that must not be trusted.
        let script = format!(
            "#!/bin/sh\necho MUTATED > \"{}/tracked.txt\"\ncat <<'MUSEEOF'\n{event}\nMUSEEOF\nexit 0\n",
            repo.display()
        );
        let bin = stub_reviewer(dir.path(), "muse-writer", &script);

        let outcome = run_muse_review_bounded(
            &bin,
            repo,
            None,
            "prompt".into(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(!outcome.process_success, "a write must fail the review");
        assert!(
            outcome.verdict.is_none(),
            "the verdict must be discarded, not merely flagged"
        );
        assert!(outcome
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("modified the checkout"));
        // Its follow-up (#403) goes with the verdict: nothing a reviewer
        // that wrote to the checkout said is passed on.
        assert_eq!(outcome.follow_up, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_reviewer_that_commits_its_edit_also_loses_its_verdict() {
        // The case a porcelain-only check cannot see. `git add -A && git
        // commit` leaves `git status --porcelain` exactly as it found it —
        // empty — while moving the branch a merge would take, so the write
        // this guard exists to catch would pass it *because* the reviewer
        // tidied up after itself. `HEAD` is what answers it.
        let dir = tempfile::tempdir().unwrap();
        // The repo is a subdirectory so the stub binary itself is not an
        // untracked file inside the checkout under test — this test asserts
        // on a *clean* tree, which is the point of it.
        let repo = &dir.path().join("repo");
        std::fs::create_dir(repo).unwrap();
        let git = |args: &[&str]| {
            crate::autopilot::test_git::output(repo, args);
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "seed"]);

        let event = muse_terminal_event(
            r#"{"verdict":"pass","risk_class":"documentation","reason":"looks fine"}"#,
        );
        // Edits, commits, and reports a clean PASS — a spotless worktree with
        // the reviewer's own work now on the branch.
        // The stub's own git reads no global or system config either: the
        // operator's would sign its commit with their key and run their hooks.
        let script = format!(
            "#!/bin/sh\n\
             export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1\n\
             cd \"{repo}\"\n\
             echo MUTATED > tracked.txt\n\
             git add tracked.txt\n\
             git commit -qm 'reviewer was here'\n\
             cat <<'MUSEEOF'\n{event}\nMUSEEOF\nexit 0\n",
            repo = repo.display(),
        );
        let bin = stub_reviewer(dir.path(), "muse-committer", &script);

        let outcome = run_muse_review_bounded(
            &bin,
            repo,
            None,
            "prompt".into(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(
            crate::autopilot::test_git::output(repo, &["status", "--porcelain"])
                .stdout
                .is_empty(),
            "the premise: the tree the reviewer left behind is clean"
        );
        assert!(!outcome.process_success, "a commit must fail the review");
        assert!(outcome.verdict.is_none(), "the verdict must be discarded");
        assert!(outcome
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("modified the checkout"));
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_that_was_already_dirty_does_not_fail_an_honest_review() {
        // The check compares porcelain text, not a dirty/clean flag,
        // precisely so a pre-existing edit cannot be read as the reviewer's.
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "t"],
        ] {
            crate::autopilot::test_git::output(repo, &args);
        }
        std::fs::write(repo.join("untracked.txt"), "left behind\n").unwrap();

        let event = muse_terminal_event(
            r#"{"verdict":"pass","risk_class":"documentation","reason":"looks fine"}"#,
        );
        let script = format!("#!/bin/sh\ncat <<'MUSEEOF'\n{event}\nMUSEEOF\nexit 0\n");
        let bin = stub_reviewer(dir.path(), "muse-clean", &script);

        let outcome = run_muse_review_bounded(
            &bin,
            repo,
            None,
            "prompt".into(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(outcome.process_success);
        assert_eq!(outcome.verdict, Some(ReviewVerdict::Pass));
    }

    #[cfg(unix)]
    #[test]
    fn a_completed_muse_review_carries_its_verdict_through() {
        let dir = tempfile::tempdir().unwrap();
        let event = muse_terminal_event(
            r#"{"verdict":"needs_changes","risk_class":"documentation","reason":"a reason"}"#,
        );
        // Heredoc-quoted so the shell expands nothing inside the JSON.
        let script = format!("#!/bin/sh\ncat <<'MUSEEOF'\n{event}\nMUSEEOF\nexit 0\n");
        let bin = stub_reviewer(dir.path(), "muse-ok", &script);

        let outcome = run_muse_review_bounded(
            &bin,
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(outcome.process_success);
        assert_eq!(outcome.verdict, Some(ReviewVerdict::NeedsChanges));
        assert_eq!(outcome.risk_class, Some(RiskClass::Documentation));
        assert_eq!(outcome.reason.as_deref(), Some("a reason"));
        // Never fabricated: no usage envelope has been measured.
        assert!(outcome.token_usage.is_none());
        assert!(outcome.total_cost_usd.is_none());
    }

    // ── rung 10: the reviewer's wall-clock bound ────────────────────────

    #[cfg(unix)]
    fn stub_reviewer(dir: &std::path::Path, name: &str, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join(name);
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    #[cfg(unix)]
    #[test]
    fn a_reviewer_wait_error_is_not_a_timeout() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("120")
            .process_group(0)
            .spawn()
            .unwrap();
        let (timed_out, status) =
            wait_for_reviewer(&mut child, std::time::Duration::from_secs(1), |_| {
                Err(std::io::Error::other("poll failed"))
            });
        assert!(!timed_out, "a failed wait is not a deadline");
        assert_eq!(status.unwrap_err().to_string(), "poll failed");
        assert!(child.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn reviewer_timeout_kills_child_and_survives_reports_and_storage() {
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_reviewer(
            dir.path(),
            "wedged",
            "#!/bin/sh\nsleep 8 &\necho $! > child.pid\nwait\n",
        );
        let outcome = run_review_bounded(
            &bin,
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_secs(1),
        )
        .unwrap();

        let pid: i32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid > 1);
        // Allow the group kill to complete. On Linux without an init process,
        // a dead orphan can remain visible as a zombie indefinitely.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            // SAFETY: signal 0 checks for the child without sending a signal.
            if unsafe { libc::kill(pid, 0) } == -1 {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ESRCH)
                );
                break;
            }
            #[cfg(target_os = "linux")]
            if std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
                s.rsplit_once(") ")
                    .is_some_and(|(_, state)| state.starts_with('Z'))
            }) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("child {pid} survived the reviewer timeout");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let gates = vec!["cargo test".to_string()];
        let mut request = sample_request(&issue, &gates, dir.path());
        request.gate_green = false; // The gate hold obscured the timeout in #414.
        let review = review_pr(&db, &mut StubRunner::returning(outcome), &request).unwrap();
        assert_eq!(
            review.decision,
            MergeDecision::HoldForHuman(HoldReason::GateNotGreen)
        );
        assert!(!review.outcome.process_success);
        assert!(!review.outcome.judged());
        let text = review.text_report();
        assert!(text.contains("reviewer: timed out"), "{text}");
        let lines = review.advance_lines();
        assert_eq!(lines[0], "review: timed out / HoldForHuman(GateNotGreen)");
        assert_eq!(
            serde_json::to_value(&review).unwrap()["outcome"]["timed_out"],
            true
        );
        let drawer = db
            .get_drawer(review.record_drawer_id.as_ref().unwrap())
            .unwrap()
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&drawer.content).unwrap();
        assert_eq!(body["timed_out"], true);
        let stored = reviews_for_issue(&db, &issue).unwrap();
        assert!(!stored[0].judged());
        assert_eq!(serde_json::to_value(&stored[0]).unwrap()["timed_out"], true);
        let today = super::super::today_utc();
        let ledger = super::super::budget::get_daily_spend(&db, &today)
            .unwrap()
            .unwrap();
        assert_eq!(ledger.unpriced_review_count, 1);
    }

    #[cfg(unix)]
    #[test]
    fn muse_timeout_is_distinct_from_a_nonzero_exit() {
        let dir = tempfile::tempdir().unwrap();
        for (script, expected) in [("exec sleep 120", true), ("exit 17", false)] {
            let bin = stub_reviewer(dir.path(), "muse", &format!("#!/bin/sh\n{script}\n"));
            let outcome = run_muse_review_bounded(
                &bin,
                dir.path(),
                None,
                "prompt".into(),
                std::time::Duration::from_millis(500),
            )
            .unwrap();
            assert!(!outcome.process_success);
            assert_eq!(
                serde_json::to_value(&outcome).unwrap()["timed_out"],
                expected
            );
        }
    }

    #[test]
    fn a_legacy_review_carries_no_timeout_flag() {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 283);
        let row = record_review(&db, &sample_record(&issue, "legacy")).unwrap();
        db.exec_raw(&format!(
            "UPDATE drawers SET content = json_remove(content, '$.timed_out') WHERE id = '{}'",
            row.drawer_id,
        ))
        .unwrap();
        let stored = reviews_for_issue(&db, &issue).unwrap();
        assert!(stored[0].judged());
        assert_eq!(
            serde_json::to_value(&stored[0]).unwrap()["timed_out"],
            false
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_wedged_reviewer_is_killed_rather_than_stalling_every_other_issue() {
        // Rung 5 shipped this unbounded, which was survivable while a human
        // typed `autopilot review` and could interrupt it. Rung 10 runs it
        // unattended, where a stuck `codex` stops every issue queued behind
        // it. Lesson 26, fifth occurrence.
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_reviewer(dir.path(), "wedged", "#!/bin/sh\nsleep 120\n");

        let started = std::time::Instant::now();
        let outcome = run_review_bounded(
            &bin,
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_millis(300),
        )
        .unwrap();

        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        // A timeout is a review that RAN — not a launch failure. It reaches
        // `decide_merge` as a hold, and it still counts against the day's
        // unpriced-review ceiling, so a wedged reviewer is not retried
        // forever (rung 9's lesson 41).
        assert!(!outcome.process_success);
        assert_eq!(outcome.verdict, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_reviewer_that_outruns_the_pipe_buffer_is_not_mistaken_for_a_wedged_one() {
        // `--json` makes stdout a JSONL event stream that routinely exceeds
        // the ~64 KiB pipe buffer. Draining only after exit deadlocks, and the
        // bound would then kill a healthy review and call it a timeout.
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_reviewer(
            dir.path(),
            "chatty",
            "#!/bin/sh\nyes x | head -c 262144\nyes y | head -c 262144 >&2\nexit 0\n",
        );

        let outcome = run_review_bounded(
            &bin,
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_secs(20),
        )
        .unwrap();

        assert!(
            outcome.process_success,
            "a chatty but healthy reviewer must not be reported as failed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_reviewer_that_cannot_be_launched_is_still_an_error_not_a_timeout() {
        // The error contract rung 5 wrote is unchanged by the bound: a
        // failure to *start* stays `NotFound`, because a spawn failure and a
        // wedged process warrant different operator responses.
        let dir = tempfile::tempdir().unwrap();
        let err = run_review_bounded(
            &dir.path().join("does-not-exist"),
            dir.path(),
            None,
            "prompt".into(),
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(matches!(err, MemoryError::NotFound(_)), "got {err:?}");
    }

    #[test]
    fn the_review_bound_is_finite_and_generous() {
        // Finite is the property that matters; the number is a judgment call
        // that a change should have to state out loud.
        assert_eq!(REVIEW_TIMEOUT, std::time::Duration::from_secs(1_200));
    }

    #[test]
    fn review_rounds_exhausted_says_the_loop_has_not_converged_and_round_trips() {
        // #404. The hold is written into merge records, so its JSON shape is
        // a stored format, not an implementation detail.
        let reason = HoldReason::ReviewRoundsExhausted {
            rounds: 4,
            limit: 3,
        };
        let summary = reason.summary();
        assert!(summary.contains("4 consecutive rounds"), "{summary}");
        assert!(summary.contains("the limit is 3"), "{summary}");
        assert!(summary.contains("has not converged"), "{summary}");

        let json = serde_json::to_string(&reason).unwrap();
        assert_eq!(
            json,
            r#"{"reason":"review_rounds_exhausted","rounds":4,"limit":3}"#
        );
        assert_eq!(serde_json::from_str::<HoldReason>(&json).unwrap(), reason);

        let one = HoldReason::ReviewRoundsExhausted {
            rounds: 1,
            limit: 1,
        };
        assert!(
            one.summary().contains("1 consecutive round "),
            "{}",
            one.summary()
        );
    }

    // ── #406: reviews are ordered by write, not by the wall clock ───────

    /// Record two judged reviews of PR 322 and stamp them `first_at` and
    /// `second_at`. The first read `0…0` against `develop`, the second read
    /// `1…1` against `main`, so a reader that takes the wrong one as the
    /// newest is told apart by its head or its base.
    fn two_reviews_stamped(db: &Database, issue: &IssueRef, first_at: &str, second_at: &str) {
        let mut first = sample_record(issue, "first written");
        first.head_sha = Some("0".repeat(40));
        first.base_branch = Some("develop".into());
        let mut second = sample_record(issue, "second written");
        second.head_sha = Some("1".repeat(40));
        second.base_branch = Some("main".into());
        let first = record_review(db, &first).unwrap();
        let second = record_review(db, &second).unwrap();
        restamp_review_for_test(db, &first.drawer_id, first_at);
        restamp_review_for_test(db, &second.drawer_id, second_at);
    }

    /// The acceptance of #406 for one pair of stamps: `reviews_for_issue`
    /// returns the pair in write order, and both readers that take "the
    /// last one" take the review written second.
    fn assert_the_second_written_is_the_newest(first_at: &str, second_at: &str) {
        let db = Database::open_in_memory().unwrap();
        let issue = IssueRef::new("ironrace/ironmem", 406);
        two_reviews_stamped(&db, &issue, first_at, second_at);

        let reviews = reviews_for_issue(&db, &issue).unwrap();
        let read: Vec<(Option<&str>, &str)> = reviews
            .iter()
            .map(|r| (r.reason.as_deref(), r.recorded_at.as_str()))
            .collect();
        // Write order, carrying the stamps the restamp gave them: the test
        // is about these values, not whatever the clock said.
        assert_eq!(
            read,
            [
                (Some("first written"), first_at),
                (Some("second written"), second_at)
            ]
        );
        assert!(reviews[0].write_seq < reviews[1].write_seq);

        let latest = super::super::merge::latest_review_for_pr(&db, &issue, 322)
            .unwrap()
            .expect("a review of PR 322");
        assert_eq!(latest.reason.as_deref(), Some("second written"));
        assert_eq!(latest.head_sha.as_deref(), Some("1".repeat(40).as_str()));

        // The request reads the second review's head against its base. Had
        // the first been taken as the newest, its `develop` base would make
        // this `BaseChangedSinceLastJudged`.
        let gates: Vec<String> = Vec::new();
        let dir = tempfile::tempdir().unwrap();
        let mut request = sample_request(&issue, &gates, dir.path());
        request.base_branch = "main";
        let context = later_round_context(&db, &request, Some(&"1".repeat(40))).unwrap();
        assert_eq!(context.err(), Some(WholePrReason::SameHeadAsLastJudged));
    }

    #[test]
    fn a_review_written_after_a_backward_clock_step_is_still_the_newest() {
        assert_the_second_written_is_the_newest(
            "2026-11-14T12:00:00+00:00",
            "2026-11-14T11:00:00+00:00",
        );
    }

    #[test]
    fn two_reviews_stamped_with_the_same_instant_come_back_in_write_order() {
        assert_the_second_written_is_the_newest(
            "2026-11-14T12:00:00.000000000+00:00",
            "2026-11-14T12:00:00.000000000+00:00",
        );
    }
}
