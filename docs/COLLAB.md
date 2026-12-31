# IronRace Collab (v1 Planning + v3 Coding)

`ironmem` includes a bounded collaboration protocol that lets Claude Code
and Codex coordinate a single plan and then implement it through the shared
MCP server.

- **v1 (planning)**: bounded parallel drafts → canonical synthesis → one
  copilot review pass → the pilot finalizes the approved task plan →
  `PlanLocked`.
- **v3 (coding)**: post-`PlanLocked` task list → **batch implementation
  phase** (the pilot publishes `task_list` from the approved task
  markdown, then the
  session's `implementer` runs per-task subagents via
  `iron-build` and signals completion with
  `implementation_done`) → global 3-phase linear flow (copilot review plus
  parallel fix fan-out → the pilot's local audit plus parallel fix fan-out →
  the pilot finalizes with PR URL) → `CodingComplete` / `CodingFailed`. Per-task
  implementation is single-agent on the selected implementer's side; the
  copilot always owns the first branch-scope review pass — Codex under the
  default `pilot=claude`, Claude under `pilot=codex`.

This document covers:

- the full state machine and invariants (v1 + v3)
- the `collab_*` MCP tools
- topic payload formats for every protocol message
- harness-side responsibilities (git, cargo, gh, pr-review-toolkit)
- Claude's dispatcher loop and one-shot Codex dispatches
- the dispatcher's Plan Mode integration for the locked plan at `PlanLocked` (the only planning user gate; the `final` send, the v3 bridge's parse, and `final_review` all run autonomously)
- copy-pasteable prompts (single-terminal default; Codex-terminal fallback)
- a worked example

The command surfaces and protocol prompts that agents actually run are derived
from this spec — keep them in sync when protocol changes land:

- `.claude-plugin/commands/collab.md` — Claude's `/collab` prompt.
- `.codex-plugin/commands/collab.md` — Codex's `/collab` slash command.
- `.codex-plugin/prompts/collab-plan-draft.md` — Codex's v1 draft turn.
- `.codex-plugin/prompts/collab-plan-synthesis.md` — Codex's v1 canonical-plan synthesis turn (pilot).
- `.codex-plugin/prompts/collab-plan-review.md` — Codex's v1 plan-review turn.
- `.codex-plugin/prompts/collab-plan-finalize.md` — Codex's v1 plan-finalize turn (pilot).
- `.codex-plugin/prompts/collab-task-list.md` — **installed but deliberately
  unrouted.** The file ships (the packaging test's `REQUIRED_CODEX_PHASE_PROMPTS`
  and this repo's lint both require it on disk), but the Codex shim's
  phase→prompt table carries **no `PlanLocked` row** and must never grow one.
  The live `PlanLocked` bridge is always executed by the Claude-side
  dispatcher's mechanical worker (`collab-turn-task-list.md`) under **either**
  pilot: the dispatcher-owned planning approval gate has to fire before any
  `task_list` send, and a one-shot `codex exec` cannot prompt a human. Routing
  `PlanLocked` through the shim would bypass that gate entirely.
- `.codex-plugin/prompts/collab-global-review.md` — Codex's v3 global-review/fix turn.
- `.codex-plugin/prompts/collab-review-local.md` — Codex's v3 post-fix local audit turn (pilot).
- `.codex-plugin/prompts/collab-final-review.md` — Codex's v3 final-review PR-body compose turn (pilot).
- `.codex-plugin/prompts/collab-recovery.md` — delegated v3 local/final-review recovery.
- `.codex-plugin/prompts/collab-batch-impl.md` — Codex's v3 batch-implementation turn.

## Collab issue task budget

One collab session implements exactly one independently shippable issue with
**1–15 execution tasks**. A plan projected to require 16 or more tasks is too
large for collab: split its scope into linked, independently executable child
issues before starting implementation. Route every child through
`/evaluate-issue`; only a child that itself receives a `COLLAB` verdict gets
its own 1–15-task collab session.

Do not make an oversized issue fit by merging unrelated work, weakening
acceptance criteria, or silently dropping tasks. During `/evaluate-issue`,
return the required `SPLIT` verdict and child-issue proposal; create the child
issues only after the user confirms. Keep the parent open as the tracking
issue. The MCP server rejects every `task_list` with more than 15 tasks as a
final invariant, even if an upstream prompt or evaluator misses the split.

## What It Is

IronRace Collab v1 is a **bounded planning protocol**, not an open-ended
multi-agent framework. Exactly one plan is produced per session, with:

1. two independent first drafts (Claude + Codex, blind to each other)
2. one canonical synthesis by the pilot
3. one review pass by the copilot
4. one final approved task plan sent autonomously by the pilot
5. terminal state `PlanLocked`, where the dispatcher — always Claude, see
   § Runtime Model → Roles — takes the single human planning gate before
   dispatching the `task_list` bridge, regardless of pilot

There is no `PlanEscalated` state and no re-synthesis loop. After the
copilot's one review pass, the pilot finalizes regardless of that verdict.

### Review cap (server-enforced)

`MAX_REVIEW_ROUNDS = 1` is the hard cap on copilot plan reviews, enforced
server-side at `crates/ironmem/src/collab/state_machine/mod.rs:28`
(the `PlanCodexReviewPending` transition always advances to finalization).
One review pass is a maximum, not an iteration target.

- After the copilot's `review` message, the server transitions to
  `PlanClaudeFinalizePending` **regardless of verdict** — `approve`,
  `approve_with_minor_edits`, and `request_changes` all map to the same
  next phase.
- The pilot has the last word on content: any unresolved review notes are
  absorbed (or explicitly declined with a rationale) in the `final` plan —
  composed and sent autonomously by whichever agent is piloting. The
  dispatcher's word comes after that, one phase later: it takes the single
  human planning gate at `PlanLocked`, on top of whatever the pilot composed
  and already sent.
- `review_round` is the audit trail. It is set to 1 after the copilot's
  review; post-finalize tests assert `review_round == MAX_REVIEW_ROUNDS`.
- The protocol is bounded by construction: at most one copilot review,
  then the pilot finalizes. Docs/prompts that frame v1 planning as
  open-ended iteration to convergence are wrong.

## Harness generalization vs two-party protocol

Issue #155 generalized ironmem's harness support into an extensible registry
while deliberately keeping `/collab` itself as a two-party Claude↔Codex
protocol. The two halves serve different concerns.

### Extensible via the harness registry

Generic AI assistant identity is represented by `HarnessId` and the
`crate::harness::REGISTRY` constant (`crates/ironmem/src/harness/mod.rs`).
The following generic surfaces consume registry metadata. Some outer
integration edges still have per-harness strategy code where the host harnesses
use different config files or plugin layouts.

- **Launcher metadata** — the existing `ironmem claude` / `ironmem codex`
  launcher commands derive their binary and label from `HarnessSpec`;
  `ironmem harnesses` dumps the full registry. Adding a registry entry does not
  create a new launch subcommand.
- **Attribution** — `classify_client_info` maps `clientInfo.name` to a
  harness id; `canonicalize_input` maps `IRONMEM_HARNESS` to a harness id.
- **Hook capabilities** — per-harness flags (`additional_context_support`,
  `occupancy_support`, `transcript_parser`) control what hook data ironmem
  captures.
- **Write-rules fanout** — `default_rules_targets` and the `--harness` flag now
  resolve strategy-bearing targets from each `HarnessSpec::rules_strategy` +
  `rules_file` pair, deduplicating only when both filename and strategy match.
  Native is canonical (`AGENTS.md`), while non-native strategies (Import/Copy)
  depend on canonical rules.
- **Doctor checks** — the `ironmem doctor` pass iterates the registry and emits
  a `harness_<id>` check per entry. Claude and Codex keep their current
  per-config detection strategies; additional entries report an advisory check
  until a detection strategy is added.
- **Metrics harness CHECK** — migration 013 relaxed the DB constraint from
  the hard-coded `'claude'/'codex'` domain to the `HarnessId` slug GLOB
  (`harness GLOB '[a-z0-9]*' AND harness NOT GLOB '*[^a-z0-9_-]*'`), so any
  registered harness can persist `token_usage`, `occupancy_samples`, and
  `session_summary` rows.
- **Packaging drift-lint** — `check_packaging_coverage` asserts that every
  registered harness has a corresponding `.<id>-plugin/` root with required
  wrapper assets.

Adding a new harness (e.g. a hypothetical `zeta`) starts with one `HarnessSpec` in `REGISTRY`;
the generic surfaces above pick up the shared metadata from there. The harness
still needs its plugin root/assets, and any optional per-harness integration
strategy such as launcher or doctor detection must be added explicitly.

The write-rules registry contract is now strategy-aware:

- `rules_file` + `rules_strategy` are resolved together during write planning.
- `native` is only legal for `AGENTS.md`; non-native strategies reject
  `AGENTS.md`.
- Shared `rules_file` entries are allowed only when all strategies are
  identical.

### Intentionally still two-party: the `/collab` protocol

`/collab` is a **bounded two-party protocol** between Claude and Codex. This
is a deliberate design choice — the protocol's correctness proofs, state-machine
transitions, and load-bearing invariants all assume exactly two named parties.
The following are intentionally NOT generalized:

- **State machine** — the entire v1 + v3 state machine (`collab/mod.rs`,
  `collab/state_machine/`) names Claude and Codex as the two roles; turn
  ownership and the review-cap logic depend on this.
- **Blind dual-draft authoring** — the `PlanParallelDrafts` phase assumes
  exactly two independent drafters; `collab_recv` filters drafts by
  counterpart identity.
- **Single copilot counterpart-review pass** — the `MAX_REVIEW_ROUNDS = 1`
  cap is tied to one named counterpart; there is no general "other party"
  abstraction.
- **`collab_counterpart` role-flip** — the helper in
  `mcp/tools/shared.rs` maps `Claude → Codex` and `Codex → Claude`; it is
  exhaustive and closed.
- **`collab::Agent` role enum** — the closed two-variant enum
  (`Agent::Claude` / `Agent::Codex` in `collab/agent.rs`) is the
  compiler-enforced type for protocol roles. Exhaustiveness is load-bearing:
  `match` arms in the state machine must cover every variant, and the compiler
  enforces this. Adding a third variant would silently require updates across
  all match sites — the intentional design forces that cost to be visible.
  See the boundary note at the top of `collab/agent.rs`.
- **Pilot-configurability is not a step toward an N-party protocol.** The
  per-session `pilot` field (§ Runtime Model → Roles) lets either named agent
  lead planning and the v3 audit turns, but this is reuse of the two-party
  primitives above, not a loosening of them: `Agent` stays the closed
  two-variant enum, and `copilot()` is `counterpart(pilot)` — the same
  exhaustive `collab_counterpart` role-flip, just evaluated against whichever
  agent is currently piloting. `counterpart(x)` is only definable when there
  are exactly two participants (it returns "the other one"); it has no
  meaning for three or more. Making the pilot configurable does not open
  `Agent` to a third variant or generalize `counterpart` to an N-party
  lookup — a third protocol participant still requires the v2 redesign
  described above, independent of how many pilot values a two-party session
  supports.
- **`collab_sessions.implementer` CHECK** (migration 006) — the DB constraint
  pins the allowed implementer values to `'claude'` and `'codex'`.
- **`collab_actor_generations.agent` CHECK** (migration 010) — the
  generation-lease table's `agent` column is pinned to `'claude'` and
  `'codex'`.

Migrations 006 and 010 are explicitly left untouched by migration 013, which
notes: *"protocol-specific and are NOT touched here — they stay claude/codex by
design."*

### Adding a new harness does not make it a `/collab` participant

If a third harness is registered in `REGISTRY`, it immediately gains launcher,
attribution, hooks, write-rules, doctor, and metrics support. It does NOT
become a `/collab` participant. Extending the collab protocol to a third party
(or swapping Codex for a different counterpart) is a future protocol revision —
a v2 that redesigns the state machine, the DB schema constraints, and the
`Agent` enum — not a registry registration.

See the boundary doc comments at the top of
`crates/ironmem/src/collab/agent.rs` and
`crates/ironmem/src/collab/mod.rs` for the authoritative in-code statement of
this boundary.

### Codex-terminal-led sessions are a non-goal

The Codex-terminal `/collab join` path (§ Prompt Templates → "Joining a
session in a Codex terminal — fallback only") stays a one-shot shim by
design, not an unfinished feature. The Codex CLI cannot sustain a
`wait_my_turn` polling loop across handoffs, so it cannot host the
long-running dispatcher that `/collab`'s control loop requires (§ Runtime
Model → Roles: the dispatcher is always Claude for exactly this reason).
Generalizing the Codex-side prompt into a symmetric long-running dispatcher
is intentionally out of scope, for the same one-shot-CLI reason the
Codex-terminal path is a fallback at all.

The apparent requirement this would serve — "let Codex lead the session" —
is already met without it: `pilot=codex` in a Claude terminal makes Codex own
`canonical`, `final`, `task_list`, `review_local`, and `final_review`, so
every lead-role transition requires Codex as the actor. The Claude terminal
keeps running the dispatcher loop and talking to the human; Codex leads
planning and review as pilot. `dispatcher=claude, pilot=codex` delivers
Codex-led planning and review without needing the Codex CLI to poll.

## Runtime Model

```text
Claude orchestrator (thin dispatcher loop in one terminal)
  ├─ Agent-tool worker layer — one fresh-context worker per Claude-owned turn
  │    (.claude-plugin/prompts/collab-turn-*.md; orchestrator ingests only the
  │     worker's ≤3-line verdict — full artifacts never transit the orchestrator)
  │     └─ collab_* MCP tools (workers call these directly)
  │         └─ ironmem serve (stdio)
  │             └─ SQLite (sessions, messages, capabilities, wal_log)
  └─ Codex turns dispatched inline via background `codex exec` (one-shot)
       └─ collab_* MCP tools
           └─ ironmem serve (stdio) → SQLite
```

Protocol enforcement lives in the server. The Claude orchestrator is a thin
long-running dispatcher that polls the state machine but does no protocol work
inline: for every Claude-owned turn it spawns ONE fresh-context worker via the
`Agent` tool (the per-turn `collab-turn-*.md` template), and that worker calls
the MCP tools and reads/writes artifacts itself. Codex turns are one-shot
clients dispatched inline that read state, send exactly one protocol message,
and exit. See § "Worker-per-turn dispatch (Claude side)" for the full model.

### Roles

Four names recur throughout this document. Three are defined here; the
fourth, `implementer`, is defined in § Session State below.

- **dispatcher** — runs the control loop shown above and is the only role
  that talks to the human. It is determined by which terminal the session
  runs in, never persisted as a protocol role (there is no `dispatcher`
  column), and is always Claude in this codebase: the Codex CLI is one-shot
  and cannot sustain a `wait_my_turn` loop across handoffs, so only a Claude
  terminal can host the long-running dispatcher.
- **pilot** — the `collab_sessions.pilot` field, per-session, default
  `claude`. The pilot owns `canonical`, `final`, `task_list`,
  `review_local`, and `final_review`.
- **copilot** — `counterpart(pilot)`, derived on the fly and never stored.
  The copilot owns `review` and `review_fix_global`.

Consequence: **pilot is not the same role as dispatcher.** The dispatcher is
always Claude; the pilot can be either agent. "Codex-led role reversal in a
Claude terminal" is exactly `pilot=codex, dispatcher=claude` — the Claude
terminal keeps running the control loop and talking to the human, while
Codex leads planning and review as pilot. See also `implementer` (Session
State, below), a fourth, orthogonal knob that decides who writes the code.

## Session State

Stored in `collab_sessions`:

| Field | Meaning |
|---|---|
| `id` | Session identifier (returned from `collab_start`) |
| `repo_path`, `branch` | Where this plan applies |
| `task` | Human description of the planning goal. Set at `start`, readable via `status`. |
| `pilot` | Which agent leads v1 planning and the v3 review-audit turns (`claude` or `codex`); see § Runtime Model → Roles. Settable at `collab_start` and `collab_start_code_review`. Rebindable via `collab_set_pilot`, but only in `PlanParallelDrafts` before either first draft lands, and only by the agent that is currently the pilot. That check is caller-*asserted*, not authenticated — see § Authorization / Phase / Ownership Matrix. Default `claude`. DB CHECK-constrained to `{claude, codex}` (migration 019). Orthogonal to `implementer` at validation time: the two columns are not validated against each other, and every combination (e.g. `pilot=codex` with `implementer=claude`) is legal — but an omitted `implementer` inherits `pilot` at defaulting time (see `implementer`, below). |
| `implementer` | Which agent runs the v3 batch implementation phase (`claude` or `codex`). Set at `start` and rebindable with `collab_set_implementer` while planning or `CodeImplementPending` is active, and only by the agent that is currently the pilot — the same caller-asserted restriction as `collab_set_pilot`, above. Defaults to the resolved `pilot` (so `pilot=codex` with no explicit `implementer` yields `implementer=codex`); pass `implementer` explicitly to split them. That inheritance is why a stray flag-shaped token in the task text would reroute **both** roles at once — see § Prompt Templates → `/collab` flag parsing for the `--` end-of-options terminator that keeps such text literal. |
| `phase` | Current protocol phase (see below) |
| `current_owner` | Agent whose turn it is (`claude` or `codex`) |
| `claude_draft_hash`, `codex_draft_hash` | SHA-256 of each first draft |
| `canonical_plan_hash` | SHA-256 of the pilot's synthesis |
| `canonical_plan_ref` | The latest `canonical` plan reference (present when `canonical_plan_hash` is set): `{drawer_id, hash, plan_file_path}`. `plan_file_path` is null unless the plan carries the required leading marker. Status never includes the plan body; dereference the drawer only when required. See "Plan-by-reference contract". |
| `canonical_plan_drawer_id` / `final_plan_drawer_id` | Deterministic 32-char id of the `collab-plans` drawer storing the canonical/final plan body once accepted (migration 009). NULL on pre-009 sessions; status still exposes a body-free legacy reference when possible. |
| `final_plan_hash` | SHA-256 of the locked plan |
| `final_plan_ref` | The locked `final` plan reference (present when `final_plan_hash` is set): `{drawer_id, hash, plan_file_path}`. It is the primary input to the v3 `task_list` bridge after `PlanLocked`; the worker verifies the file against `hash`. Status never returns the normalized plan text. See "Plan-by-reference contract". |
| `task_list` / `task_list_ref` | The accepted v3 task-list reference: `{drawer_id, hash}` plus top-level `tasks_count`, `plan_file_path`, and `execution_mode`. `include_task_list:true` repeats this compact ref under `task_list`; it never inlines JSON. New sessions store the task list in `collab-task-lists`; pre-014 sessions may have `task_list_ref.drawer_id = null`. |
| `task_list_drawer_id` | Deterministic 32-char id of the `collab-task-lists` drawer storing the canonicalized task-list JSON once accepted (migration 014). NULL on pre-014 sessions. |
| `codex_review_verdict` | The **copilot's** verdict from the one review pass — Codex under the default `pilot=claude`, Claude under `pilot=codex`. The column name is historical and was deliberately not migrated. |
| `review_round` | Number of completed copilot reviews (0 or 1; planning has one review pass) |
| `ended_at` | Non-null once `collab_end` has been called |

All state changes are recorded in `wal_log`.

### Migration note: `pilot` column (schema v19)

The `pilot` column on `collab_sessions` was added by migration
`crates/ironmem/migrations/019_collab_pilot.sql`, bringing the schema to
version 19. It is declared `NOT NULL DEFAULT 'claude'` with
`CHECK (pilot IN ('claude', 'codex'))`, so **every pre-019 session reads
back as `pilot = "claude"`** with no data migration needed — the default
reproduces the hard-wired Claude-led behavior that predates this column,
and existing `/collab start` callers that omit `--pilot` keep their
original behavior unchanged.

`crates/ironmem/src/collab/handoff.rs:278-284` documents the dependency
this creates: `create_session` now writes `pilot` on every insert, so the
column must exist before `create_session` can succeed. That comment (on
the test fixture's `open()` helper) also notes that migration 019's
`ALTER TABLE` depends only on `collab_sessions` (created in migration
003), so it is safe to apply out of numeric sequence relative to
migrations 011-018 — which is exactly what the fixture does, stopping its
own replay at 010 for everything else while still applying 019 so
`create_session` succeeds.

No new environment variable is introduced by this change: `pilot` is set
exclusively via the `collab_start` / `collab_start_code_review` `pilot`
argument (defaulting to `"claude"` when omitted) or reassigned post-creation
via `collab_set_pilot` — there is no `IRONMEM_*` toggle for it.

## Phase Model

**Wire-compat note:** two `Phase` variants were renamed in
`crates/ironmem/src/collab/phase.rs` when the pilot/copilot role split was
generalized, but their serialized wire strings — the values actually stored
in `collab_sessions.phase` and used as headings/labels below — were kept
byte-identical for backward compatibility with in-flight sessions:
`Phase::PlanCopilotReviewPending` still serializes as `"PlanCodexReviewPending"`,
and `Phase::PlanFinalizePending` still serializes as
`"PlanClaudeFinalizePending"`. Read every `PlanCodexReviewPending` /
`PlanClaudeFinalizePending` heading below as the frozen wire name, not a
claim about which agent owns the turn — ownership is `pilot`/`copilot`, per
§ Runtime Model → Roles. Likewise, the `claude_draft_hash` /
`codex_draft_hash` columns (§ Session State) are documented, not migrated:
they stay keyed by agent *identity* (`claude_draft_hash` always holds
Claude's draft, `codex_draft_hash` always holds Codex's), independent of and
orthogonal to whichever agent is piloting.

### `PlanParallelDrafts`

Both agents submit exactly one `draft`. Order is not enforced.

Claude's draft is sent **autonomously — no Plan Mode, no user approval —**
so Codex's draft can begin grinding without waiting on a user gate. The
blind-draft invariant is enforced server-side independent of this gating
change.

**Blind-draft invariant:** `collab_recv` suppresses a counterpart's
`draft` until the calling agent has submitted its own. This is enforced
server-side, not by convention.

Each draft keeps a collab issue to at most 15 execution tasks. If the scope
credibly needs more, it proposes an independently executable child-issue split
instead of one oversized plan. This applies to both the Claude and Codex draft
workers.

Exit: once both draft hashes are present → `PlanSynthesisPending`, owner
the pilot (`current_owner`).

### `PlanSynthesisPending`

Owner: the pilot (`current_owner`). The pilot sends one `canonical` message
containing the merged plan: `collab-turn-plan-synthesis.md` when
`pilot == "claude"`, or Claude's loop triggers Codex's equivalent turn
(`collab-plan-synthesis.md`, which sends `canonical` itself) when
`pilot == "codex"`.

This phase is autonomous. Neither agent enters Plan Mode and neither asks for
approval here; the single planning gate is the dispatcher's, at `PlanLocked`,
two phases later.

The synthesis worker also keeps the canonical plan to at most 15 execution
tasks for either pilot. If merging the drafts reveals a larger scope, it
organizes the canonical plan around independently executable child issues
instead of forwarding an oversized plan into finalization.

Exit → `PlanCodexReviewPending`, owner the copilot (`current_owner`).

### `PlanCodexReviewPending`

Owner: the **copilot** — `require_actor(actor, copilot(session))` in
`crates/ironmem/src/collab/state_machine/mod.rs`, where
`copilot(session) = counterpart(session.pilot)`. The phase label is the frozen
wire name, not an owner claim: under the default `pilot == "claude"` the
copilot is Codex, but under `pilot == "codex"` this is **Claude's** turn. Read
`current_owner` rather than assuming Codex. The copilot sends one `review`
with a verdict:

- `approve`
- `approve_with_minor_edits`
- `request_changes`

Exit:

- Always → `PlanClaudeFinalizePending`, owner the pilot (`current_owner`).

The copilot must put all requested edits, risks, and task-splitting concerns
into this one review pass. In particular, any task that looks larger than 20
minutes or any scope that credibly needs more than 15 tasks must be called out
so the pilot can split it into independently executable child issues before
finalization.

### `PlanClaudeFinalizePending`

Owner: the pilot (`current_owner`). **No human gate here — this turn is
autonomous.** The single human planning gate belongs to the dispatcher, and
it fires one phase later, at `PlanLocked`, before the bridge dispatches
`task_list` (see `.claude-plugin/commands/collab.md` § v3 Bridge, step 0) — a `codex exec` one-shot cannot prompt
a human, so only the dispatcher can own a human gate, and under
`pilot == "codex"` this finalize turn belongs to Codex regardless. Composition
and the send are pilot-generic: `collab-turn-plan-finalize.md` writes the
final iron-build-compatible task markdown when `pilot == "claude"`, or
Claude's loop triggers Codex's equivalent turn when `pilot == "codex"`, and
either way `collab-turn-submit.md` sends the one `final` message as the
pilot. Every task must be scoped to 20 minutes or less, and the plan must
contain 1–15 tasks. If it would need 16 or more, stop before sending `final`
— that send, not the later `PlanLocked` gate, is the point of no return:
once `PlanLocked` is reached the plan is immutable, and an oversized
`task_list` is rejected on the `> 15` task-count check with `collab_end` as
the only exit. The current-owner finalizer calls `collab_end` before returning
a blocker that identifies the independently executable child-issue split;
never leave an oversized plan parked in finalization or defer the split to the
gate.

Exit → `PlanLocked` after a valid `final`, or session ended when the current
owner aborts an unfinalizable plan before `final`.

### `PlanLocked`

Plan is frozen; `final_plan_hash` is set. This is terminal for `wait_my_turn`
**only while `task_list` has not yet been submitted**.

The dispatcher takes the single human planning gate here — after `final` is
already on the wire, before `task_list` is dispatched (see
`.claude-plugin/commands/collab.md` § v3 Bridge, step 0; § Approval gates are
reference-only, below). It surfaces ONLY
`{drawer_id, plan_file_path, ≤3-line summary}` for approval, never the plan
body. Two transitions out:

- `collab_end` — abandon before coding starts, on gate rejection (the last
  point a plain, immediate end is available; a session that wedges past
  here still has the `abandon: true` arm once it is demonstrably dead — see
  "The `collab_end` abandon contract" below).
- `collab_send` with `topic=task_list` from the pilot (`current_owner`), on
  gate approval — enter the v3 coding loop. The state machine verifies
  `plan_hash == final_plan_hash` and that the task list contains 1–15 tasks;
  the session stays active and the terminal set for `wait_my_turn` flips to
  `{CodingComplete, CodingFailed}`.

## v3 Coding Phase Model

v3 reuses the same session (no new `id`). It extends `collab_sessions` with
a `base_sha` / `last_head_sha` pair for branch-drift detection, `pr_url`
for the PR handoff, and `coding_failure` for unrecoverable errors. Each
phase names the exact event that advances it.

v3 is deliberately linear: every turn deterministically advances to the
next phase. There are no debate rounds, no verdicts, no round counters
at the coding stage. This structurally prevents the orchestrator from
steering the reviewer's conclusion — the copilot's only coding turn is at the
global review stage and is expressed as commits, not prose.

### Batch implementation

After `task_list` lands, the session sits in a single phase for the
entire implementation run. Which agent owns that phase depends on the
session's current `implementer` field:

- **`implementer == "claude"`** (default): Claude orchestrates per-task
  work from the approved task markdown through
  `iron-build` (fresh subagent per task, TDD, per-task
  commits). Claude emits `implementation_done`.
- **`implementer == "codex"`** (opt-in via
  `/collab start --implementer=codex` or
  `/collab join --implementer=codex <session_id>`): the pilot still publishes
  `task_list` from the approved task markdown. Then Claude dispatches Codex via
  background `codex exec` (per Implementation Notes § Background
  `codex exec` dispatch; `mcp__codex__codex` is the fallback when
  `codex` is not on PATH). Codex runs its own
  `iron-build` (controller-owned loop, runs to
  completion) and emits `implementation_done` itself before the
  bg-exec settled wait wakes on the phase advance.

In both modes the server stores the `task_list` manifest as an audit
artifact but does not iterate it. Per-task progress is observable through
the git log on the branch and through durable ironmem checkpoints written
by the implementer after each task boundary. After `implementation_done`,
the phase advances to `CodeReviewFixGlobalPending` with the **copilot** as
owner regardless of who implemented — the copilot runs
`/pr-review-toolkit:review-pr` on the raw post-implementation diff first
(no pre-clean by the pilot) and
uses parallel fix subagents for confirmed, partitionable findings. The pilot's
`review_local` then audits the copilot's commits at `CodeReviewLocalPending`
(full `/ultrareview-local` unless reduced-mode criteria apply) and uses the
same fix fan-out model for confirmed audit findings.

| Phase | Owner | Event | Next |
|---|---|---|---|
| `CodeImplementPending` | `claude` or `codex` (per session `implementer`) | `ImplementationDone{head_sha}` from the implementer agent — fired once after the full subagent batch completes (gates green, all commits pushed) | `CodeReviewFixGlobalPending` (copilot-owned) |

The `implementation_done` payload carries **only** `head_sha`. There is
no `notes`, `summary`, `subagent_report`, or any other field — the
non-implementer agent reads the diff and the approved task
markdown in the repo (via `plan_file_path`) at the global review stage and forms
its own judgment.

### Implementation checkpoints

During `CodeImplementPending`, the implementer must write durable
checkpoints so a fresh Claude or Codex process can resume if the current
session stops mid-batch. These checkpoints do **not** advance the collab
state machine and must not be sent through `collab_send`.

Checkpoint storage is the `collab_checkpoints` table (migrations 020/021),
written with the `collab_checkpoint` MCP tool — **not** an `add_drawer`
drawer. Required for a write: `session_id`, `agent` (`claude|codex` —
identifies the caller for the generation lease every other session-scoped
collab write takes), `status`, and `head_sha` (the **full 40-char** repo
HEAD; the divergence check is exact string equality, so an abbreviated sha
always reads as permanent drift). The rest of the record is optional:
`task_id`/`task_title`, `commit_sha`, `completed_task_ids`, `next_task_id`,
`gates_result`, `gates_sha`, `gates_commands`, `summary`, plus
`attested_by`/`acknowledged_divergence` for the operator-attested backfill
path (see below) and `handoff_token`. `task_id`/`next_task_id` each accept
either an integer or the string form, plus the literal `"none"` sentinel for
absent.

- One checkpoint before starting each task (`status: started`)
- One checkpoint after each task is implemented, reviewed, committed, and
  pushed (`status: completed`)
- One checkpoint on unrecoverable task failure (`status: blocked`)
- One final checkpoint before `implementation_done`
  (`status: batch_complete`)

Each write **replaces** the session's one current checkpoint row rather than
appending another — there is exactly one row per session, not a log. Carry
`completed_task_ids` forward as the full cumulative list on every write, or
the replacement loses the record of tasks a prior write already reported
done.

Example write:

```
collab_checkpoint(session_id=<uuid>, agent=<claude|codex>,
  task_id=<N|none>, task_title=<title|none>,
  status=<started|completed|blocked|batch_complete>,
  head_sha=<current HEAD, full 40 chars>,
  commit_sha=<task commit sha|none>,
  completed_task_ids=<comma-separated ids, cumulative>,
  next_task_id=<N|none>,
  gates_result=<not_run|passed|failed: short reason>,
  gates_sha=<HEAD sha gates ran against|none>,
  gates_commands=<exact gate commands separated by " && "|none>,
  summary=<one concise sentence>)
```

The response carries `diverged` (`true|false|null`) and a named `head_check`
(`"checked"` or `"unreadable"`). **`diverged: null` means the server could
not compare the checkpoint against live git HEAD — it is not a report of "no
divergence."** Always read `head_check` before trusting `diverged`.

`implementation_done` refuses — prefixed `checkpoint_drift:`, with a
ready-to-paste remedy — unless all four hold:

1. a checkpoint exists for the session at all;
2. its `head_sha` equals the `head_sha` reported to `implementation_done`
   (exact string equality — no abbreviation);
3. its `status` is `batch_complete` and its `completed_task_ids` covers
   every task id in the accepted task list;
4. gates passed at that same head (`gates_result` starts with `passed` and
   `gates_sha == head_sha`).

On any fresh `/collab join` that lands in `CodeImplementPending`, read the
checkpoint from `collab_status`'s `checkpoint` block (the stored row's
fields plus the live-HEAD comparison) rather than from transcript context.
If it reports `diverged: true` — or `null`, since "could not check" is not
"no divergence" — do **not** resume on that progress claim. Inspect it first
with `collab_checkpoint(session_id=<id>, agent=<you>,
inspect_divergence=true)`, which lists the commits that actually landed
after the checkpoint without writing anything, then either file an accurate
checkpoint at the current HEAD or escalate for an operator-attested backfill
— see "Operator-attested checkpoint backfill" below. Only once the
checkpoint agrees with HEAD should you use it, plus the git log, to pick the
first unfinished task; then read the plan and scan the current code/diff to
verify which acceptance criteria are already complete before editing. If the
current checkpoint is `batch_complete`, first try to reuse its gate proof:
require clean pushed-head proof, local `HEAD == checkpoint.head_sha`,
`checkpoint.gates_sha == checkpoint.head_sha`, `checkpoint.gates_result`
starts with `passed`, and `checkpoint.gates_commands` exactly matches the
current required gate set. When all checks hold, send
`implementation_done` without rerunning gates. Rerun gates only when HEAD
drifted, the gate command set changed, the pushed-head proof fails, or the
checkpoint lacks the new gate-proof fields. Otherwise resume at
`next_task_id` (or the `started` task if the last checkpoint stopped
mid-task).

**Historical note.** Before issue #273, checkpoints were an
`add_drawer(wing=ironrace-memory, room=collab-checkpoints,
logical_key=collab-checkpoint:<session_id>)` convention, verified by
nothing: a Codex batch committed 28 changes while its drawer stayed frozen
at "task 1 / started", and a later handoff carried that frozen claim to a
resuming agent while the branch had advanced 27 commits further with
nothing to catch the discrepancy. The `collab_checkpoints` table plus the
`implementation_done` gate above exist to make that specific failure
structurally impossible — the claim is now compared against live git rather
than trusted on its own say-so.

**Both modes apply the same *Finishing the Branch* carve-out**: the
implementer agent stops `iron-build` at the last task's approval+commit and
does *not* let the skill run its *Finishing the Branch* step. `iron-build`
documents the matching halt contract on its side — "an orchestrator that owns
its own PR path (such as `/collab`) will treat a PR created here as a protocol
violation" — so the boundary is stated from both ends rather than assumed from
one. PR creation belongs to the collab `final_review` turn, not to the
sub-skill. The Claude implementer verifies this as a local boundary invariant
and does not query GitHub by default. A `gh pr list --head <branch>` probe is
opt-in only when the controller reports boundary uncertainty or the worker
output mentions PR creation or the *Finishing the Branch* step.

### Global review, 3-phase linear (the copilot first; the pilot audits after)

After `implementation_done`, the session enters a 3-turn linear review at
branch scope. The copilot runs `/pr-review-toolkit:review-pr` on the raw
post-implementation diff first, then fans confirmed findings out to
parallel fix subagents where they can be safely partitioned; the pilot then
runs the `review_local` audit of the copilot's commits and fans confirmed audit
findings out the same way; the pilot also owns the final protocol identity on
the final turn.

| Phase | Owner | Event | Next |
|---|---|---|---|
| `CodeReviewFixGlobalPending` | `copilot` | `CodeReviewFixGlobal{head_sha}` — the copilot ran `/pr-review-toolkit:review-pr` on the full diff AS-IS (no pre-clean by the pilot), partitioned confirmed findings, used parallel fix subagents where safe, merged/cherry-picked the fixes, then pushed | `CodeReviewLocalPending` |
| `CodeReviewLocalPending` | `pilot` | `ReviewLocal{head_sha}` — the pilot ran full or reduced `review_local` audit of the copilot's commits + issues both agents missed, partitioned confirmed findings, used parallel fix subagents where safe, merged/cherry-picked the fixes, then pushed | `CodeReviewFinalPending` |
| `CodeReviewFinalPending` | `pilot` | `FinalReview{head_sha, pr_url}` — the pilot owns the event identity; in normal flow the Claude submit worker opens the PR and sends the URL under that identity | `CodingComplete` (terminal) |

The `Owner` column is the normal flow. Under the delegated-completion
override, the recovery owner sends the interrupted phase's event in the
original owner's place — including `final_review`, in which case the
recovery owner opens the PR instead. See "Failure + terminal" above and the
PR-ownership rule under "Harness-Side Responsibilities".

### Shortcut: post-iron-build coding review

When an orchestrator already completed the branch's implementation outside
Collab, it can skip v1 planning and the v3 batch implementation phase by
calling `collab_start_code_review`. The session starts directly at
`CodeReviewFixGlobalPending` with `current_owner` set to the copilot
(`counterpart(pilot)` — Codex under the default `pilot == "claude"`).

Because shortcut sessions have no collab `task_list`, the copilot must recover
the implementation context before reviewing: search ironmem checkpoints
for the same `repo_path`/`branch`, read any referenced approved task
markdown, and scan the current code/diff to determine which acceptance
criteria are already complete. If no checkpoint exists, fall back to the
branch diff plus nearby plan docs under `docs/iron/plans/`.

The no-op handshake turn is collapsed: `head_sha` is supplied at session
creation time. From there, the surviving flow follows the new ordering:
the copilot's `review_fix_global` (`/pr-review-toolkit:review-pr` plus parallel
fix fan-out for confirmed findings on the raw diff) → the pilot's
`review_local` (audit the copilot's commits plus parallel fix fan-out) → the
pilot's `final_review` (PR creation).

| Phase | Owner | Event | Next |
|---|---|---|---|
| `CodeReviewFixGlobalPending` | `copilot` | `CodeReviewFixGlobal{head_sha}` | `CodeReviewLocalPending` |
| `CodeReviewLocalPending` | `pilot` | `ReviewLocal{head_sha}` | `CodeReviewFinalPending` |
| `CodeReviewFinalPending` | `pilot` | `FinalReview{head_sha, pr_url}` | `CodingComplete` |

Invariants that still apply:

- Plain `collab_end` is rejected during all review phases, same as any other
  coding-active phase. `collab_end` with `abandon: true` is not — a
  `collab_start_code_review` session that goes dead in a review phase can be
  abandoned on identical terms to a full-flow v3 session (staleness gate,
  `abandoned:` epitaph, phase left unchanged). See "The `collab_end` abandon
  contract" below.
- `failure_report` is the escape hatch for a *live* session's interrupted
  turn. A **Terminal**-classified report transitions to `CodingFailed`; a
  **Tooling**-classified report (seven recoverable prefixes — see "Failure +
  terminal") instead keeps the session at its current phase and flips
  `current_owner`. It stopped being the only one with #297 and #298: a
  session that has gone silent rather than merely interrupted is sealed
  with `collab_end { abandon: true }`, and a session still worth finishing
  whose lease holder died is re-leased with
  `session_handoff { force_reissue: true }`.
- **Up-front lease refusal (#299).** The copilot's `review_fix_global` turn
  is a tokenless `codex exec` under the default pilot, and a lease held
  past generation 0 by a process that is gone refuses it — after a full
  model run has been spent discovering so. The dispatcher therefore reads
  `codex_lease.tokenless_admitted` from `collab_status` before any dispatch
  and refuses first, naming the remedy the same read admits in the
  reported state (nothing on a sealed session; `force_reissue` plus a
  daemon-side claim when `reclaimable`; the echoed token when one is
  pending unclaimed; `abandon: true` when idle past `dead_session_secs`;
  otherwise the remaining wait), with no side effects — and the Claude
  `join` refuses a `--pilot` / `--implementer` mutation on the same read,
  so a locked lease is never handed a role rebind nobody can act on. The
  Codex shim consumes the same field before selecting a prompt. Neither
  surface re-derives the predicate — see "Per-agent lease verdict" under
  `collab_status`. The verdict is per server process, so it is the
  dispatch's verdict only under the shared-daemon wiring
  (`serve --connect <same socket>` on both harnesses) — see "Claiming for
  Codex" under § `session_handoff`.
- Drift detection applies to every head-advancing coding event, in both the
  `collab_start_code_review` shortcut and the normal full-flow v3 batch:
  `ImplementationDone{head_sha}`, `CodeReviewFixGlobal{head_sha}`,
  `ReviewLocal{head_sha}`, and `FinalReview{head_sha, ...}` are all validated
  against the session's prior `last_head_sha` before the event is applied. The
  validation runs in two stages. First, without touching git, the reported
  `head_sha` must *look like* an object name (7–64 hex characters): a revision
  expression such as `HEAD` or a branch name is not a fixed commit, and
  recording one would silently disable drift detection for the rest of the
  session rather than fail it — so it is refused as Terminal `branch_drift:`.
  Then the `git merge-base --is-ancestor` shell-out decides existence and
  reachability. The same shape check now runs at both sites that seed
  `last_head_sha` — the `task_list` send and the `collab_start_code_review`
  shortcut — so a session can never be recorded against a head that is not
  an object name in the first place; there the refusal is recoverable, since
  it names a value the caller is holding, before anything is written. The
  stored-side skip remains the one case that skips rather than refuses, and
  after the seed checks it is reachable only by a session that was already
  in flight when they landed. Collab sessions run for hours and are bounded
  by `collab_end`, so that population drains within days; the retirement
  criterion is that no **active** session holds a malformed head —

  ```sql
  SELECT id, last_head_sha FROM collab_sessions
   WHERE ended_at IS NULL
     AND NOT (length(last_head_sha) BETWEEN 7 AND 64
              AND lower(last_head_sha) NOT GLOB '*[^0-9a-f]*');
  ```

  returning no rows. The `ended_at IS NULL` scope matters: `collab_end` only
  stamps `ended_at` and nothing deletes the row, so an unscoped sweep counts
  long-finished sessions forever and never comes back empty. `GLOB` rather
  than `REGEXP` because SQLite ships no `REGEXP` implementation and ironmem
  registers none. `lower(...)` because the shape check accepts uppercase
  `A–F`. Whether the arm was *ever* taken is a log question, not a table
  question — it emits a `tracing::warn!` naming the session's repo and both
  shas each time it fires. The reason it still skips is unchanged: the stored value
  is server-held and the caller cannot correct it, so refusing would wedge
  the session behind an error naming a field its reader does not own. This
  does not depend on whether `task_list` is set — it is unconditional, so a
  full v3 batch (`SubmitTaskList` → `ImplementationDone` → ... →
  `CodingComplete`) is checked exactly as the shortcut is. A non-descendant
  head is refused with a **Terminal** `branch_drift:` error: the reported
  commit isn't reachable from where the batch was known to start (wrong
  branch, force-reset, or a
  fabricated/nonexistent sha), which is not something a retry or a corrected
  checkpoint can fix in place.
- **Rebasing or amending during an in-flight batch produces `branch_drift:`.**
  Once `task_list` (or the shortcut's seed) has recorded a `last_head_sha`,
  every later head in that session must be a real descendant of it. A
  rebase onto an updated `main`, an amended commit, or any other history
  rewrite between two sends breaks that — the new head is no longer a
  descendant of the last recorded one, and the very next send is refused,
  terminally, with no in-place remedy, because the review range itself is
  what changed. This is defensible (a rebase genuinely invalidates the
  range a reviewer would be looking at), but it means an implementer must
  not rebase or amend already-reported commits mid-batch. If `main` has
  moved, merge it in instead — a merge commit's first parent is still a
  descendant of the prior head — or finish the batch and rebase afterward.
- **Scoped attribution:** one live collab session may own each
  `(repo_path, branch)` scope. A shared daemon may therefore run live sessions
  for different repositories or branches concurrently. A second live session
  in the *same* scope is refused; use another branch, or finish the existing
  session first. Missing and ended bindings self-heal only in their own scope
  and never clear an unrelated live session.

### Deployment

This change is forward-only; the collab state machine has no
protocol-version field. Operational rollout:

1. Pause / avoid starting new coding-phase collab sessions before rollout.
2. Drain existing coding-active sessions to `CodingComplete` /
   `CodingFailed`, or abort them.
3. Deploy; new sessions start under new ordering.

Sessions stored mid-coding-phase that survive deployment will follow the
new transition semantics from their stored phase forward — there is no
migration logic.

### Failure + terminal

`failure_report` failures classify into two severities. Classification is
server-authoritative (`classify` in
`crates/ironmem/src/collab/failure_class.rs`, re-exported from
`collab::mod`) — an agent never decides its own
severity, it only picks an accurate `coding_failure` prefix.

| Severity | Behavior |
|---|---|
| **Tooling** (recoverable) | Session **stays in its current phase**; `current_owner` flips to the counterpart agent, who must recover the turn. |
| **Terminal** (unrecoverable) | Session transitions to `CodingFailed`. |

#### The seven recoverable prefixes

A `coding_failure` classifies **Tooling** only if it starts with one of
these prefixes AND has >=1 byte of detail after the colon. A bare prefix
with nothing after it — like every other unrecognized string — classifies
**Terminal**:

| Prefix | Example |
|---|---|
| `git_commit_failed:` | `git_commit_failed: index.lock EPERM` |
| `git_push_failed:` | `git_push_failed: remote rejected` |
| `sandbox_denied:` | `sandbox_denied: write outside workspace` |
| `disk_full:` | `disk_full: no space left on device` |
| `network_failed:` | `network_failed: connection reset` |
| `codex_dispatch_failed:` | `codex_dispatch_failed: process exited 137` |
| `checkpoint_drift:` | `checkpoint_drift: HEAD 75a4ea3 differs from the current checkpoint's head_sha b9c2ce0` |

`checkpoint_drift:` is the one the *server itself* also emits, from two
places. The `implementation_done` gate refuses the send with this prefix when
the session's stored checkpoint does not back the claim that the batch is
finished — a comparison against the *reported* head, which never reads the
repo. `collab_resume` refuses with it when the stored checkpoint disagrees
with **live git HEAD**, so a successor cannot restore normal progression onto
a progress claim the repo has already outrun. It is recoverable rather than
Terminal on purpose — the ledger is merely behind the work, and writing an
accurate checkpoint fixes it, unlike `branch_drift:` where the work is on the
wrong branch and cannot be reconciled in place. Every such refusal names the
`collab_checkpoint(...)` call that would satisfy it.

Everything else classifies **Terminal**: a bare recoverable prefix with no
suffix, `branch_drift:` (see the drift check in "Harness-Side
Responsibilities" below), `subagent_failure:`, `abandoned:` (below), any
unrecognized string, and the empty string.

**`abandoned:` is Terminal, and is not one of the seven.** The recoverable
set above is unchanged — still exactly seven prefixes. `abandoned:` never
arrives as a `failure_report` at all: it is written directly by
`collab_end`'s abandon arm (see "The `collab_end` abandon contract" below),
and `parse_failure_report_event` refuses any caller-supplied report carrying
it, so the prefix can only have been written by that one code path. Being
absent from `RECOVERABLE_FAILURE_PREFIXES` means `classify` reaches it by
the unrecognized-string rule and returns Terminal — the same rule that
catches a typo. This is deliberate, not incidental: `abandoned:` must
**never** join `RECOVERABLE_FAILURE_PREFIXES`, because that is what makes
abandon irreversible. Adding it there would make an abandoned session
`Tooling`-classified and therefore eligible for `collab_resume`, defeating
the seal the whole feature exists to provide.

| Phase | Owner | Event | Next |
|---|---|---|---|
| *any coding-active phase* | owner; `codex_dispatch_failed:` may also be reported by Claude while Codex owns the interrupted turn | `FailureReport{coding_failure}` classifying **Tooling** | same phase; `current_owner` becomes the counterpart of the interrupted turn owner |
| `CodeImplementPending` | owner; `checkpoint_drift:` with detail may also be reported by either agent | `FailureReport{coding_failure}` classifying **Tooling** | same phase; `current_owner` becomes the counterpart of the interrupted turn owner |
| *any coding-active phase* | owner; `branch_drift:` with detail may also be reported by either agent | `FailureReport{coding_failure}` classifying **Terminal** | `CodingFailed` (terminal) |

#### Two independent axes: off-turn admissibility vs recoverable classification

These are separate questions decided by separate code, and conflating them
produces wrong expectations:

- **Admissibility** — *may a non-owner send this report at all?* Decided by
  `off_turn_failure_is_admissible`, which spells out one clause per prefix:
  `branch_drift:` unconditionally, `checkpoint_drift:` only from
  `CodeImplementPending`, and `codex_dispatch_failed:` only from Claude against
  a Codex-owned turn in a phase Claude could have dispatched. The
  `OFF_TURN_FAILURE_PREFIXES` constant lists the same three prefixes but is
  **documentation only — nothing reads it at runtime**, so adding a prefix
  there grants no carve-out until it also gets its own clause in that function.
  The three scoping rules are irreconcilable in a flat list, which is why the
  function is the authority whenever the two disagree.
- **Classification** — *does this report recover or kill the session?*
  Decided by `failure_class::classify` against
  `RECOVERABLE_FAILURE_PREFIXES` (the seven prefixes above). The reporter's
  identity is irrelevant here.

The two vocabularies overlap but are not the same set.
`codex_dispatch_failed:` and `checkpoint_drift:` are in both —
off-turn-admissible *and* Tooling — and **both are phase-scoped**, which is
not a coincidence. A Tooling report parks the session and installs a *new*
`current_owner`, so an unscoped off-turn clause on a recoverable prefix
would be a turn-seizure primitive: the copilot could park the pilot's audit
turn, take it, and audit its own commits. `checkpoint_drift:` is therefore
admissible off-turn only from `CodeImplementPending`, the one phase in
which a checkpoint is under construction and where handing recovery to the
observer is the intended remedy.

`branch_drift:` is in only the first: **off-turn-admissible but always
Terminal**, because it is not in `RECOVERABLE_FAILURE_PREFIXES`. That is
exactly what lets its clause stay unscoped — admitting it ends the session
rather than handing anyone a live turn. Either agent may report drift at
any time, and every such report ends the session in `CodingFailed` — drift
means the two agents disagree about what is on the branch, which no
in-place recovery turn can reconcile.

The discriminator to reuse when adding a prefix is therefore
Terminal-vs-Tooling, not observability: an off-turn-admissible prefix may
be left unscoped only if admitting it cannot leave anyone holding a live
turn. The remaining five recoverable prefixes are Tooling but owner-only.

Plain `collab_end` is **rejected** in every coding-active phase
(`CodeImplementPending`, `CodeReviewFixGlobalPending`,
`CodeReviewLocalPending`, `CodeReviewFinalPending`). Absent the abandon
arm below, only `CodingComplete` or `CodingFailed` end the session
post-`task_list`. **The abandon arm is the exception**: `collab_end {
"abandon": true, "reason": "..." }` ends a demonstrably dead session from
any of those coding-active phases too — and leaves the phase **unchanged**
when it does, so an abandoned session can permanently read
`CodeImplementPending` (or whichever phase it wedged in) rather than ever
moving to a terminal one. See "The `collab_end` abandon contract" below.

**Plain `collab_end` still has no exit from an in-flight recovery.** A
Tooling report keeps the session in its coding-active phase indefinitely,
and that phase is exactly where plain `collab_end` is rejected. For a
session that is genuinely stuck rather than merely mid-recovery, the
supported exit is the abandon arm: `collab_end { "session_id": ...,
"agent": ..., "abandon": true, "reason": "..." }` — valid from **any**
phase, including every coding-active one, once the session has shown no
activity for `COLLAB_DEAD_SESSION_SECS` (6h). See "The `collab_end`
abandon contract" below for the full rule. Absent that staleness, the
non-abandon options remain:

- let the recovery owner complete the interrupted turn (the session
  advances normally, and plain `collab_end` becomes valid at
  `CodingComplete`); or
- let a retry ceiling exhaust naturally, landing the session in
  `CodingFailed`, from which plain `collab_end` is valid.

**Superseded: manufacturing a `subagent_failure:` report is not an abandon
procedure.** An earlier revision of this document prescribed driving the
session to `CodingFailed` by sending a Terminal-classified `failure_report`
— e.g. `subagent_failure: operator abandoned mid-recovery` — and called
that "the deliberate abandon path." That prescription is superseded, for
three reasons:

- **It misfiles an operator decision as a subagent failure.**
  `subagent_failure:` exists to record that a task's own subagent broke;
  using it to encode "an operator gave up" corrupts the one field
  (`coding_failure`) later audits and `collab_resume`'s eligibility check
  both trust as an accurate diagnosis.
- **It depends on the generation lease still being live.** `failure_report`
  routes through the same actor-generation check every other collab write
  does. A session wedged badly enough to need abandoning is exactly the
  session whose lease is often already dead — the trick meant to rescue a
  wedged session can be blocked by the same defect that wedged it.
- **It leaves the session resumable when the intent was to end it.**
  Driving to `CodingFailed` only parks the session there; actually ending it
  still requires a second, separate plain `collab_end` call — the same call
  that the lease problem above can block. A wedged session driven to
  `CodingFailed` this way can sit unended, un-sealed, and still reserving
  the `(repo_path, branch)` start slot: the original defect, recreated one
  phase later. Abandon's `abandoned:` write and the seal it installs happen
  atomically in the one call.

Use the abandon contract below instead of manufacturing a failure report.

#### Retry ceilings: `MAX_RECOVERY_ATTEMPTS = 2` and `MAX_TOTAL_RECOVERY_ATTEMPTS = 5`

Two counters bound recovery, and a Tooling `failure_report` degrades to the
terminal `CodingFailed` path when **either** would be exceeded — that is,
when `recovery_attempts + 1 > MAX_RECOVERY_ATTEMPTS` **or**
`total_recovery_attempts + 1 > MAX_TOTAL_RECOVERY_ATTEMPTS`. The degrade
uses that report's own diagnostic, not an earlier attempt's.

| Counter | Scope | Incremented | Reset |
|---|---|---|---|
| `recovery_attempts` (ceiling 2) | **per resume** — the budget for the current recovery streak | on every accepted Tooling recovery handoff | to `0` on a successful delegated completion, and on `ResumeCoding` (`collab_resume`) |
| `total_recovery_attempts` (ceiling 5) | **lifetime of the session** | on every accepted Tooling recovery handoff | **never** — not by a successful completion, not by `collab_resume`, not by anything |

`collab_resume` is additionally rejected with `NotResumable` once
`total_recovery_attempts >= MAX_TOTAL_RECOVERY_ATTEMPTS`, so an exhausted
session cannot be resurrected into another recovery streak.

**Why 5 and not a multiple of 2.** The lifetime ceiling is deliberately
*not* a multiple of `MAX_RECOVERY_ATTEMPTS`. In exactly the loop it exists
to stop — exhaust the budget, resume, exhaust it again, with no successful
completion in between — the lifetime count advances in lockstep with the
per-resume budget and therefore lands only on multiples of 2. A lifetime
ceiling of 4 or 6 would only ever be reached on a report the per-resume
ceiling already degrades, so it would never be the binding check on that
path: unreachable in the one scenario it was written for, and
indistinguishable from a missing check. At 5 it genuinely binds: two exhausted
budgets put the lifetime count at 4, a `collab_resume` refills the
per-resume budget to 0, the next accepted handoff takes the lifetime count
to 5, and the one after that degrades the session to `CodingFailed` on the
lifetime ceiling alone — with the per-resume budget still unspent at 1.

**Why the lifetime counter exists.** `collab_resume` is agent-callable and
sits in the unattended-successor permission allowlist, and it zeroes
`recovery_attempts`. Before `total_recovery_attempts` existed, the
per-resume budget was the only bound, so an autonomous agent could loop
forever: N tooling failures → ceiling → `CodingFailed` → `collab_resume` →
budget back to 0 → N more failures, burning tokens indefinitely. No
surface could show a count above `2`, because the only counter that existed
was the one being reset — `collab_status` and the handoff block both
reported a session mid-loop as healthy. `total_recovery_attempts` is
monotonic precisely so that the loop terminates and so that the true
recovery cost of a session is visible on both surfaces.

Both counters are exposed by `collab_status` and rendered in the
`session_handoff` block, alongside `recovery_origin_owner`.
`total_recovery_attempts` is a nullable `INTEGER` column on
`collab_sessions` added by migration 015; legacy rows store `NULL` and read
back as `0`.

#### Reporter and recovery-owner protocol (operator instructions — not server-enforced)

When an agent hits a recoverable tooling failure — e.g. Codex cannot `git
commit` from inside a linked worktree — it sends `failure_report` with a
recoverable prefix and a real detail suffix, e.g. `git_commit_failed:
index.lock EPERM`. The phase does not change; only `current_owner` flips
to the counterpart. Two rules apply to both agents by convention — the
server does not enforce either:

- **The reporter MUST leave the working tree and diff intact.** Do not
  `git reset --hard` or otherwise discard staged/unstaged work when
  reporting a tooling failure — the counterpart needs that exact diff to
  finish the turn. (This is distinct from the ordinary pre-send sync
  described in "Harness-Side Responsibilities" below, which resets to
  `last_head_sha` at the *start* of a turn — not while abandoning one
  mid-flight.)
- **The reporter MUST NOT retry the same failing operation in a loop**
  hoping it magically works. Report once per genuine attempt and let the
  counterpart recover.

For an ordinary owner-reported failure, the recovery owner is the reporter's
counterpart. `codex_dispatch_failed:` is off-turn-admissible only when Claude
reports it against a Codex-owned turn. (`branch_drift:` is off-turn-admissible
for either agent but classifies Terminal, so it never produces a recovery owner
— see "Two independent axes" above.) When Claude observes an unavailable Codex turn
and reports `codex_dispatch_failed:`, recovery stays with Claude (the
counterpart of the interrupted Codex owner), rather than being handed back to
the unavailable process. The recovery owner (the agent `current_owner` now
names) MUST:

1. Inspect the preserved diff/working-tree state the reporter left behind.
2. Run whatever gates apply to the interrupted phase itself — the protocol
   has no way to verify the reporter's incomplete work was safe.
3. Commit and push the result itself. This is the actual fix for the
   worktree-`git commit` scenario above: a different agent, with different
   sandbox/git permissions, finishes the operation the reporter couldn't.
4. Send the phase's **normal** completion event (`implementation_done`,
   `review_fix_global`, `review_local`, or `final_review`, whichever the
   interrupted phase expects). The delegated-completion mechanism accepts
   the recovery owner's normal completion event as if it were the original
   owner's.

   **Do not re-report the failure you were handed.** Echoing the same
   tooling failure back (`git_commit_failed:` again, because you did not
   actually try a different approach) does not complete the turn — it just
   burns a retry attempt against both ceilings and flips ownership back.
   Recovery means attempting the operation with your own tools and
   permissions, not forwarding the diagnostic.

   This is **not** a blanket ban on `failure_report` during recovery. A
   *genuinely new* failure hit while recovering still gets its own report:
   a real gate failure, an unrecoverable subagent failure, drift detected
   on the branch. Report it with the prefix that accurately describes what
   you hit — and accept that if it classifies **Terminal** (e.g.
   `subagent_failure:`, `branch_drift:`) it correctly ends the session in
   `CodingFailed` rather than recovering again. The agent prompts instruct
   exactly this; an accurate terminal report is the right outcome, not a
   protocol violation.

#### `pending_failure` vs `coding_failure`

- `pending_failure` holds the diagnostic for an **in-flight** recoverable
  (Tooling) failure. It is set while the session stays in its
  coding-active phase awaiting recovery, and is mutually exclusive with
  `coding_failure` **for `apply_event`** — the state machine that drives
  every normal `failure_report`/recovery transition never has both set at
  once.
- `coding_failure` is reserved for the **terminal** cause. It is only ever
  set when the session actually enters `CodingFailed` — either a genuine
  Terminal report, or a Tooling report that broke either retry ceiling.

**The exclusivity does not hold across `collab_end`'s abandon arm.**
`handle_collab_abandon` is the one writer that bypasses `apply_event`
entirely, and it deliberately does not clear `pending_failure`: abandoning a
session that is mid-recovery leaves **both** columns set — `pending_failure`
still carries the in-flight recoverable diagnostic that wedged the session,
and `coding_failure` carries the `abandoned:` epitaph recording why an
operator ended it. That is intentional, not a bug the exclusivity should be
patched to cover: preserving `pending_failure` keeps *why the session wedged*
on the row alongside *why it was ended*, which a clear-on-write would erase.
Nothing may branch on `pending_failure` and `coding_failure` being mutually
exclusive — that invariant is scoped to `apply_event`'s transitions only.

**`failed_from_phase` breaks the same way, and for the same reason.** Before
the abandon arm existed, `coding_failure IS NOT NULL` implied both
`phase = CodingFailed` and `failed_from_phase IS NOT NULL`: the only writers
were `apply_event`'s two Terminal arms, which set all three together. Abandon
writes `coding_failure` alone — `phase` keeps whatever coding-active value it
had, and `failed_from_phase` stays NULL. A reader that reconstructs "this
session failed" from `coding_failure` and then reads `failed_from_phase` to
report *where* (the dashboard session summary, `session_handoff`'s kv block)
renders an abandoned session as failed-from-nowhere. That is correct as far as
it goes — the session did not fail from a phase, it was ended in one, and the
phase it was ended in is still on the row — but it is not what those readers
were written to expect, so read `phase` rather than `failed_from_phase` when
the `coding_failure` carries the `abandoned:` prefix. `resume_eligibility`
branches on `failed_from_phase.is_some()` and therefore refuses an abandoned
session on that ground too; the seal (`ensure_active`) refuses it first, and
that ordering is what the seal is for — this is the belt behind it, not the
mechanism.

#### `collab_resume`

`collab_resume` (a separate MCP tool — see below — not a `collab_send`
topic) lets either agent restore a `CodingFailed` session back to its
`failed_from_phase`. It is eligible only when ALL FOUR hold:

- the stored `coding_failure` classifies **Tooling**,
- `failed_from_phase` was actually recorded,
- `total_recovery_attempts < MAX_TOTAL_RECOVERY_ATTEMPTS` (5) — the
  monotonic lifetime budget is what makes resume terminate rather than
  refill itself forever, and
- the session's stored checkpoint, if it has one, agrees with live git HEAD
  (issue #273) — otherwise the call is refused with `checkpoint_drift:`.

A session that predates this feature has `failed_from_phase = NULL` and
`collab_resume` returns a deterministic `NotResumable` error naming that
the session "predates resume support" — never a guess about what actually
happened during coding. This path is for when the per-resume retry ceiling
was exceeded, or a genuinely fresh process wants to pick a
dead-but-recoverable session back up — it is not needed for the normal
in-flight recovery described above, since that session never leaves its
phase in the first place.

#### `pr_create_failed:` stays Terminal

**Decision.** `pr_create_failed:` — reported by Claude's `final_review` turn
when `gh pr create` fails — is not one of the seven recoverable prefixes and
is not going to become one. It stays in `DOCUMENTED_TERMINAL_PREFIXES`
(`scripts/check_collab_turn_templates.py`) and every failure of this kind
ends the session in `CodingFailed`.

**Rationale.** By the time `.claude-plugin/prompts/collab-turn-submit.md`
runs `gh pr create`, the branch is already reviewed, gated, and pushed — a
failure at that one command loses exactly one `gh` invocation, nothing else
about the session's work is at risk. Making the most authority-sensitive
transition in the whole machine (the one that hands a reviewed, pushed
branch to a human as a PR) resumable, just to save re-running one command,
is a bad trade. It is also structurally different from the seven recoverable
prefixes above, each of which names an operation either agent's own turn
might perform and so always has a live counterpart on the other side to
hand off to. In normal flow, PR creation isn't one of those: the Claude-side
submit worker (`collab-turn-submit.md`) is the one that runs `gh pr create`,
even when `$SENDER == "codex"` — Codex's ordinary final-review and
batch-implementation prompts
(`.codex-plugin/prompts/collab-final-review.md`,
`.codex-plugin/prompts/collab-batch-impl.md`) explicitly forbid Codex from
calling `gh pr create`, `gh pr list`, or any pull-request remote check. The
delegated-completion recovery override is the narrow exception: when Codex
owns recovery for `CodeReviewFinalPending`, it opens the PR directly and a
real network or sandbox failure is reported with the corresponding recoverable
`network_failed:` or `sandbox_denied:` prefix. That exception does not make
`pr_create_failed:` recoverable: it remains the Terminal classification for
the normal submit-worker failure described here.

**Incident context.** The motivating incident (session `06667e54`: 29 green,
reviewed, pushed commits apparently stranded by a `pr_create_failed:`
Terminal) was a *spurious trigger*, not a genuine `gh` failure: the submit
turn was gating PR-base resolution on `base_sha` being contained in
`origin/main`, which a normally-cut collab branch routinely fails, so the
turn reported `pr_create_failed:` before `gh pr create` ever ran for a real
reason. That defect is fixed in `c803979` (base resolution now uses the
remote default / `origin/main`/`master`/`trunk` existence, never containment
of `base_sha`, as the gate) and is pinned by
`check_pr_base_resolution_contract` in
`scripts/check_collab_turn_templates.py`. The incident is evidence that base
resolution had a bug, not evidence that transient `gh` failures are common
enough to justify making this transition resumable.

**Manual recovery.** A session that ends `CodingFailed` with `coding_failure`
starting `pr_create_failed:` is not resumable (the prefix classifies
Terminal, so `collab_resume`'s Tooling precondition never holds — see above).
The branch itself is untouched by the failure — it was already pushed before
`gh pr create` ran — so recovery is a human running the same command by
hand, not a protocol action:

1. Read `branch` and `last_head_sha` off the failed session, e.g.
   `collab_status(session_id=<session_id>)` (or the `session_handoff` block).
2. Confirm the branch is what the session left behind:
   `git rev-parse <branch>` (or `HEAD` after checking it out) must equal
   `last_head_sha`.
3. Open the PR by hand, against the repository's default branch — the same
   resolution `collab-turn-submit.md` runs for `final_review`
   (`git symbolic-ref refs/remotes/origin/HEAD`, else the first of
   `origin/main`/`origin/master`/`origin/trunk` that exists). In this repo
   that is `main`, so the command is:
   ```bash
   gh pr create --base main --head "<branch>" \
     --title "<title>" --body "<body>"
   ```
   using the title/body the failed turn was trying to send — recoverable
   from the staged drawer named by that turn's `$ARTIFACT_REF` via
   `get_drawer(id=<artifact_ref>)` (drawers are immutable, so the staged
   title/body is unchanged), or written fresh by the human if the drawer is
   gone.

## Blind-Draft Invariant

During `PlanParallelDrafts`, neither agent can see the other's draft until
it has submitted its own. This prevents drift toward the first draft that
lands.

Enforcement: `collab_recv` filters out `draft` topic messages from
the counterpart whenever the caller has not yet submitted its own draft.

## MCP Tools

### `collab_start`

Creates a new session.

```json
{
  "repo_path": "/path/to/repo",
  "branch": "feat/landing-page",
  "initiator": "claude",
  "task": "design the marketing landing page",
  "pilot": "claude",
  "implementer": "claude"
}
```

Returns `{ session_id, task, implementer, pilot }`. The `task` is stored on
the session so the counterpart agent can read it via `collab_status`
without a manual paste. `pilot` is optional, defaults to `"claude"`, and
must be one of `{"claude","codex"}` — it selects which agent leads v1
planning and the v3 review-audit turns (§ Runtime Model → Roles). The DB
CHECK constraint on the `pilot` column enforces the same set (migration
019), so direct writes cannot bypass validation. `implementer` is
optional and must be one of `{"claude","codex"}` — it routes the v3
`CodeImplementPending` phase to the named agent, defaulting to the
resolved `pilot` (so an omitted `implementer` is `"claude"` under the
default `pilot=claude`, or `"codex"` if `pilot=codex` was passed). The DB
CHECK constraint on the `implementer` column enforces the same set, so
direct writes cannot bypass validation.

**Duplicate-session guard.** `collab_start` (and `collab_start_code_review`)
reject the call when a session that still reserves the same `repo_path` +
`branch` exists. This prevents an accidental second session — most often a
fired `ScheduleWakeup` replaying the `/collab start` entry command. Different
repositories and branches may proceed concurrently through one shared daemon.
`CodingComplete` releases the start slot while it awaits `collab_end`, so a
new session may claim that scope; `CodingFailed` deliberately keeps its slot.

`collab_end` still matters. From `CodingComplete` it is the operator's
completion attestation; from `CodingFailed` it records the terminal end when
the session will not be retried. A tooling-class `CodingFailed` session that
has not been ended remains resumable and continues to own its scope.

**This guard is #297's own field incident, so its refusal carries the
abandon remedy.** `duplicate_session_refusal` — shared by both callers —
always tells the caller to `/collab join` the existing session, and then
names `collab_end` with `abandon: true` as a fallback in all three of its
arms, but the wording differs per arm because *why* plain `collab_end` fails
differs, and the difference matters — the middle case below is #283's actual
field incident:

- **Recognized, endable phase** (`PlanFinalizePending`/`PlanLocked`/
  `CodingComplete`/`CodingFailed`): "...or if it is finished call
  `collab_end` on it before starting a new session here. If plain
  `collab_end` is refused because the generation lease is stale and the
  session is demonstrably dead (no activity for 21600s (6 hours)), end it
  with `collab_end {"session_id": "<id>", "agent": "<claude or codex>",
  "abandon": true, "reason": "..."}`." — plus, when the phase is
  `PlanClaudeFinalizePending`, the owner clause **after** the abandon recipe
  and covering both shapes: "Only the session's current owner may end it from
  this phase, plain or abandoned — abandon lifts the generation lease, not the
  owner check, so the counterpart will be refused either way." Plain
  `collab_end` genuinely can work here; abandon is named only for the case
  where the generation lease itself is dead (#283 defect B).

  The clause's **position is the fix**, not decoration. Placed ahead of the
  abandon sentence, as it first was, the message read "only the owner may end
  it ... if that is refused, abandon it" — recommending to a counterpart an
  action `handle_collab_abandon` refuses on the same ownership grounds, which
  is the guard-recommends-what-the-server-rejects shape (#283 remedy 5) the
  shared `collab_end_requires_owner` predicate exists to prevent.
- **Recognized, non-endable/coding-active phase — this is #283's own field
  incident**: "Plain `collab_end` is rejected in this phase; if the session
  is demonstrably dead (no activity for 21600s (6 hours)) end it with
  `collab_end {...}`." The blame here is the phase allowlist, not the lease —
  plain `collab_end` never had a chance regardless of the lease's state. The
  old message's flaw was recommending it anyway.
- **Unparseable phase string**: "This phase could not be identified; if the
  session is demonstrably dead (no activity for 21600s (6 hours)) end it with
  `collab_end {...}`." The conservative fallback: it never claims `collab_end`
  is rejected for a phase it could not identify. The abandon arm genuinely
  works on such a row — it reads `phase` as a raw string rather than a parsed
  enum (see "Survives an unidentifiable phase" below), so this arm recommends
  something the server can actually do.

All three arms close with the same sentence naming where the "demonstrably
dead" claim can actually be checked: "Check it with `collab_status`'s
`idle_secs`, which is the same paired read this gate evaluates — the session
row's `updated_at` alone is not." Without it every arm stated a threshold no
read-only surface answered, leaving a caller two bad options: read `updated_at`
(the wrong signal — see `collab_status`'s staleness fields) or invoke the
irreversible operation and read the refusal.

This is the exact remedy `collab_end_requires_owner` (below) is shared with:
for a still-endable phase the message additionally names the owner
requirement, so a counterpart reading it knows not to try. This is what
closes the wedge #283 described — a duplicate-session refusal that used to
point at a plain `collab_end` the server would then reject in exactly the
coding-active phases where the wedge actually happens.

**Scoped attribution guard.** `collab_start`, `collab_start_code_review`,
`collab_send`, `collab_recv`, `collab_wait_my_turn`, and `collab_resume` only
conflict with a different still-live session in the same `(repo_path, branch)`
scope. The refusal names the existing session and tells the caller to end it
or use a different repository branch — this message, unlike the
duplicate-session guard's above, does **not** itself name abandon; if the
named session turns out to be wedged in a phase where plain `collab_end` is
rejected, the caller falls back to the same `abandon: true` remedy by hand
(see "The `collab_end` abandon contract" below), the guard just does not spell
it out. Stale, missing, and ended bindings self-clear automatically only for
their matching scope; no manual cleanup or separate daemon is needed for
independent repos or branches. On `"could not verify active collab
session"`, check the server logs for the underlying DB error detail and
retry after that issue clears.

### `collab_set_implementer`

Rebinds the batch implementation owner for an existing session.

```json
{
  "session_id": "...",
  "agent": "claude",
  "implementer": "codex"
}
```

Valid during planning and during `CodeImplementPending`. During
`CodeImplementPending`, this also moves `current_owner` to the selected
implementer so `/collab join --implementer=<agent> <session_id>` can hand
the active batch to another agent. The new implementer resumes from the
session's current `collab_checkpoints` row (via `collab_status`'s `checkpoint`
block), then scans the plan and current code before continuing. Calls after
`implementation_done` are rejected.

**Caller restriction.** Only the session's *current* pilot may call this,
checked before phase — the implementer cannot hand off its own role, and an
unauthorized caller is rejected identically regardless of what phase the
session is in. The rejection names the caller's role and the pilot that may
act: `"collab_set_implementer refused: caller '<agent>' is not the pilot of
this session; only the current pilot '<pilot>' may reassign the
implementer"`. See § Authorization / Phase / Ownership Matrix, below, for
the full phase table and the caller-asserted-identity caveat that applies
identically to `collab_set_pilot` beside it.

### `collab_set_pilot`

Reassigns the session's `pilot` — far more restricted than
`collab_set_implementer` beside it. See § Session State and § Runtime
Model → Roles for the `pilot`/`copilot` vocabulary this section assumes.

```json
{
  "session_id": "...",
  "agent": "claude",
  "pilot": "codex"
}
```

All three fields are required: `session_id`, `agent` (the caller's claimed
identity), and `pilot` (the agent to reassign the role to) — the latter two
each one of `{"claude","codex"}`.

**Caller restriction.** Only the session's *current* pilot may call this,
checked before phase, so an unauthorized caller is rejected identically
regardless of what phase the session is in. The rejection names the
caller's role and the pilot that may act:
`"collab_set_pilot refused: caller '<agent>' is the copilot of this
session; only the current pilot '<pilot>' may reassign the pilot role"`.
This stops an *honest* client from promoting itself without being handed
the role by the agent that already holds it — it does **not** defeat a
caller willing to misrepresent its own identity, since `agent` is
caller-asserted rather than authenticated. See the caller-asserted-identity
caveat in § Authorization / Phase / Ownership Matrix, below, which applies
identically to `collab_set_implementer`.

**Phase policy.** Legal only in `PlanParallelDrafts`, and only before
either agent's first draft has landed. It is rejected:
- once a draft (`claude_draft_hash` or `codex_draft_hash`) has been
  submitted, even while still in `PlanParallelDrafts`;
- in any other phase, e.g. `CodeReviewFixGlobalPending`;
- on a `collab_start_code_review` session, which begins at
  `CodeReviewFixGlobalPending` and so never passes through the one phase
  where reassignment is legal — its pilot is fixed at creation.

**On success**, `current_owner` moves to the new pilot in the same
transactional update, so pilot and owner are never observable in an
inconsistent pairing.

**No-partial-write guarantee.** A refused call — whether for the caller
restriction or the phase policy — leaves both `pilot` and `current_owner`
unchanged; every check runs inside the request's transaction before any
write.

See `crates/ironmem/tests/mcp_protocol.rs:2760-2997` for the caller and
phase-policy tests, including the self-promotion refusal in both
pilot directions.

### `collab_start_code_review`

Shortcut entry. Creates a session positioned at `CodeReviewFixGlobalPending`,
owned by the **copilot** (`counterpart(pilot)`) — Codex under the default
`pilot=claude`, but Claude when `pilot=codex` is passed. See the "Shortcut:
post-iron-build coding review" subsection above for the constraints and
surviving flow.

```json
{
  "repo_path": "/path/to/repo",
  "branch": "feat/landing-page",
  "base_sha": "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0",
  "head_sha": "b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1",
  "initiator": "claude",
  "task": "add landing page",
  "pilot": "claude"
}
```

Returns `{ session_id, task, pilot }`. The `task` is stored on the session
and is readable via `collab_status`. `pilot` is optional, defaults to
`"claude"`, and must be one of `{"claude","codex"}` — same DB CHECK as
`collab_start` (migration 019). `initiator` stays fixed to `"claude"`
regardless of `pilot`: it names the dispatcher invoking the shortcut, not
the review-flow lead (§ Runtime Model → Roles). `head_sha` must be a git
object name (7–64 hex characters), because it seeds the session's
`last_head_sha`, so a revision expression is refused rather than stored.
`base_sha` is only required to be non-empty — it is recorded for reporting
and never handed to git, so there is no ancestry question for it to answer.
Both are trimmed before validation, so a value pasted straight from the
output of `git rev-parse HEAD` is accepted with its trailing newline.

The session it creates is at generation 0 for both agents, so the copilot's
first turn is always dispatchable. The up-front lease refusal (#299) bites
on the session `/collab join` attaches to instead: the dispatcher reads
`codex_lease.tokenless_admitted` before any `codex exec` and refuses with a
remedy when it is `false` — see "Up-front lease refusal" under the shortcut
subsection above.

The `head_sha` rule is a **shape** check and nothing more. A branch or tag
whose name happens to be 7–64 hex characters (`deadbeef`) satisfies it, gets
stored, and then re-resolves on every later ancestry check — the moving-target
defect the rule exists to prevent. Nothing in the protocol closes that residual
hole; the mitigation is that agents are told to send `git rev-parse HEAD`
output rather than any name they chose. Uppercase `A–F` is likewise accepted.

### Authorization / Phase / Ownership Matrix

The four tools covered by the table below — `collab_start`,
`collab_set_pilot`, `collab_set_implementer`, and `collab_end`'s abandon arm
(`{"abandon": true, "reason": "..."}`) — are the session lifecycle tools
whose authorization, phase, and ownership rules this table catalogs.
`collab_start_code_review`, documented just above, also creates a session
and seeds all three role/owner fields (`pilot`, `implementer`,
`current_owner`) per the invariant below, but it sits outside this table:
it is a one-shot creation shortcut with no separate reassignment tool of
its own, so the table's columns — permitted callers, permitted phases, and
rejection reasons for an *ongoing* session — don't apply to it the same
way; see its own subsection above for its constraints. This section is the
single source of truth for the three tools' authorization, phase, and
ownership behavior; every later reference to "who may call X, from where,
with what side effects" should point back here rather than restate it.

**Phase-aware ownership invariant.** Ownership of `current_owner` is
phase-derived, not caller-derived. The pilot owns the planning turns the
phase model assigns it (`canonical` at `PlanSynthesisPending`, `final` at
`PlanClaudeFinalizePending`, `task_list` at `PlanLocked`, `review_local` and
`final_review` in the v3 review phases); the implementer owns
`CodeImplementPending`; the `collab_start_code_review` shortcut seeds
`current_owner = counterpart(pilot)` (the copilot) at creation, since it
begins the session already inside a copilot-owned phase
(`CodeReviewFixGlobalPending`). A role-reassignment tool moves
`current_owner` **only where the code's phase policy requires it**:
`collab_set_pilot` moves it unconditionally on every call, because every
call happens in `PlanParallelDrafts`, where `current_owner` is only a
next-expected hint, not a gate on which draft may land; `collab_set_implementer`
moves it only when the session is currently in `CodeImplementPending`, and
leaves it untouched in every planning phase. Neither tool touches
`current_owner` outside those conditions.

**Caller-asserted-identity caveat — applies to both mutators.**
`collab_set_pilot` and `collab_set_implementer` both gate on the request's
`agent` field, and that field is supplied by the caller, not authenticated
against any process-bound identity (see `ensure_caller_is_current_pilot`'s
doc comment in `collab_session.rs`, the shared helper both handlers call).
The check stops an *honest* client from acting on a role/turn it does not
own; it does **not** stop a caller willing to misrepresent which agent it
is. This is not a property of `collab_set_pilot` alone — it applies
identically to `collab_set_implementer`, since both call the same guard.

| Tool | Permitted caller(s) | Permitted phase(s) | Coupled field writes | Rejection reasons |
|---|---|---|---|---|
| `collab_start` | Any `initiator` that is a valid agent value (`claude`/`codex`); not checked against any existing role, since no session exists yet | N/A — creates the session | Seeds `pilot` (default `claude`), `implementer` (default = resolved `pilot`), and `current_owner` — explicitly set to the resolved **`pilot`** value (not `implementer`, not a hardcoded default) — via `create_session`/`CollabRoles` | An active session already reserves the same `(repo_path, branch)`; `pilot`/`implementer`/`initiator` is present but not a valid agent string; also rejected for a missing required `repo_path`/`branch`/`initiator`, or a `task` that fails content sanitization — see `handle_collab_start` for the full set |
| `collab_set_pilot` | Only the session's *current* pilot, checked before phase (caller-asserted-identity caveat above applies) | Only `PlanParallelDrafts`, and only while both `claude_draft_hash` and `codex_draft_hash` are unset | Always moves `current_owner = new_pilot`, in the same `set_pilot` UPDATE, even when `previous_pilot == new_pilot` | Caller is not the current pilot ("...caller '<agent>' is the copilot..."); phase is not `PlanParallelDrafts`; a draft (`claude_draft_hash` or `codex_draft_hash`) has already landed; plus the shared preconditions below |
| `collab_set_implementer` | Only the session's *current* pilot, checked before phase (caller-asserted-identity caveat above applies) — the implementer cannot hand off its own role | `PlanParallelDrafts`, `PlanSynthesisPending`, `PlanCodexReviewPending`, `PlanClaudeFinalizePending`, or `PlanLocked` while `task_list` is unset; or `CodeImplementPending`. Refused from any code-review phase onward and once coding is complete or failed | Moves `current_owner` to the new implementer only when the session is currently in `CodeImplementPending`; leaves `current_owner` untouched in every planning phase | Caller is not the current pilot ("...caller '<agent>' is not the pilot..."); phase disallows the change (`task_list` already set during planning, any code-review phase, `CodingComplete`, or `CodingFailed`); plus the shared preconditions below |
| `collab_end` (`abandon: true`) | Any valid agent, **except** at `PlanClaudeFinalizePending` where only the current owner may abandon (`collab_end_requires_owner`, same rule the plain path uses there); caller identity is asserted, not authenticated (same caveat as above) | **Any** phase, including every coding-active one plain `collab_end` rejects — gated on staleness instead of a phase allowlist: refused unless the session has shown no activity for `COLLAB_DEAD_SESSION_SECS` (6h) | Sets `coding_failure = "abandoned: <reason>"` (overwriting any prior diagnostic), stamps `ended_at`; does **not** change `phase`, does **not** touch `pending_failure`, and leaves `recovery_attempts`/`total_recovery_attempts` exactly as loaded | Session still live (names idle seconds and remaining wait); caller is not the owner at `PlanClaudeFinalizePending`; `reason` missing, blank, over 2037 bytes, or containing control/bidi characters; `reason` sent without `abandon: true`; non-boolean `abandon` or non-string `reason`; session already ended (refused every time, echoing the stored reason — a second abandon writes nothing) |

**Shared preconditions gating `collab_set_pilot` and `collab_set_implementer`.**
Both handlers route through the same `ensure_caller_is_current_pilot` helper,
which runs several checks *before* either tool's caller/phase rules above are
even reached, inside the same transaction:
`ensure_actor_generation_current` (the session has been handed off to a later
actor generation, i.e. a stale `session_handoff` token or missing handoff
token after a handoff — rejected as "stale collab generation" / "this session
has been handed off"), `ensure_active` (the target `session_id` does not exist
— `NotFound` — or the session has already ended), and `require_agent` /
`require_pilot` / `require_implementer` on the request's `agent`, `pilot`, and
`implementer` string fields (each must be exactly `"claude"` or `"codex"`).
Any of these reject before the caller-identity or phase checks in the rows
above ever run.

### `collab_send`

Sends a protocol message and advances the state machine.

```json
{ "session_id": "...", "sender": "claude", "topic": "draft", "content": "..." }
```

v1 planning topics: `draft`, `canonical`, `review`, `final`.

v3 coding topics: `task_list`, `implementation_done`, `review_local`,
`review_fix_global`, `final_review`, `failure_report`.

Non-advancing topic: `orphan_recovered` — recorded, never applied as an event.

The phase→topic acceptance matrix is tabulated in
[§ Phase → Topic Acceptance](#phase--topic-acceptance); consult that table
before every `collab_send`.

### `collab_recv`

Returns pending messages. Enforces the blind-draft invariant.

**Parameters:**

| Parameter | Type | Default | Description |
|---|---|---|---|
| `session_id` | string | required | Session to receive from |
| `receiver` | string | required | `"claude"` or `"codex"` |
| `limit` | integer | 10 (max 50) | Maximum messages to return |
| `auto_ack` | boolean | `false` | When `true`, atomically marks all returned messages as acked in the same DB transaction as the read. Eliminates a separate `collab_ack` round-trip per turn. Backwards-compatible — existing callers that omit the field continue to use the two-step recv + ack flow. |
| `full` | boolean | `false` | Compatibility-only: when `true`, additionally includes each current message's inline `content` alongside its drawer reference. Prefer `get_drawer` with the returned `drawer_id`. |

Using `auto_ack=true` is recommended in the dispatch loop for any caller that
always acks all received messages immediately. The explicit `collab_ack` call
is still available when callers need selective acknowledgement.

#### Compact message-reference contract

The default response is `{ "messages": [...] }`. Each current message keeps
its delivery envelope (`id`, `sender`, `topic`, `created_at`) and adds the
compact body reference `{drawer_id, hash, first_200_chars}`; it does not inline
`content`. After choosing the message to consume, deliberately call
`get_drawer` with its `drawer_id` to retrieve the complete body. The `hash`
matches that body, and `first_200_chars` is a preview of its first 200 Unicode
characters (not bytes), or the whole body when it is shorter.

Message `drawer_id` values are opaque transport references, not content-derived
hashes. They are intentionally excluded from generic memory search; obtain one
only from the message envelope before calling `get_drawer`.

`full:true` additionally returns inline `content` for current rows, but exists
for compatibility rather than normal retrieval. Pre-016 legacy rows can have
`drawer_id:null`; because they cannot be dereferenced, their `content` remains
inline even under the default compact request.

In restricted MCP mode, `collab_recv` returns only the delivery envelope plus
`content_redacted:true` and `hash_redacted:true`. It omits the body, preview,
hash, and deterministic drawer ID, including when `full:true`, so the response
cannot reveal or fingerprint sensitive message content. A `get_drawer` lookup
is subject to the same sensitive-content redaction.

Every accepted message receives a durable immutable transport drawer in the
`collab-messages` room, while its queue row retains the delivery metadata and
`drawer_id` reference. Current retention does not make `collab-messages`
drawers deletion candidates, and its linked-collab reference guard recognizes
message drawers, so it does not orphan a message's transport reference.

**Telemetry:** the existing MCP response-sizing report already tags and groups
tool calls. The compact default is therefore observable as lower response
sizing for `collab_recv`, while deliberate `get_drawer` retrievals are reported
as their own tool calls; this introduces no collab-recv-specific metric, schema,
or report.

### `collab_ack`

Marks a message consumed. Session-scoped: a mismatched
`(session_id, message_id)` pair is rejected. The generation guard resolves
the acting agent from the target message's `receiver` field (`collab_ack`
takes no `agent` parameter), so the lease guard applies to the message's
receiver.

### `collab_status`

Returns the full session record including `phase`, `current_owner`, `task`,
`review_round`, `ended_at`, and all hashes. Call this before every protocol
action.

**Staleness fields.** Also returns `last_activity` (Unix epoch seconds of the
session's newest activity), `idle_secs` (seconds since it),
`dead_session_secs` (the abandon threshold, 21600), and `activity_degraded`
(below). These are the *same paired read* `collab_end`'s abandon gate
evaluates — `queue::session_staleness`, one clock, one connection — so
`idle_secs >= dead_session_secs` is exactly the precondition the gate
enforces, checkable before making an irreversible call rather than only
discoverable by making it.

**`activity_degraded` (boolean).** True when at least one of the session's
activity timestamps is present but not a value SQLite can parse — a row
restored from a dump in another timestamp format, a hand-repaired row, a
future writer using a form SQLite rejects. The degrade is **not symmetric**:
an unreadable term coalesces to 0, i.e. epoch, so the session reads *more*
idle than it is, up to maximally idle. The two gates answer it differently on
purpose, and this key is what tells a caller which answer applies:

- `collab_end { abandon: true }` **proceeds**. Refusing would take the rescue
  away from exactly the corrupted rows most likely to need it, abandon needs
  no live counterparty, and a wrong seal is loud and terminal.
- `session_handoff { force_reissue: true }` **refuses**, naming the count. It
  hands an eviction capability to a caller acting against a process that may
  never have died, and a timestamp the server could not read is not evidence
  that anyone did. `<agent>_lease.reclaimable` reads `false` for the same
  reason.

**One read, one snapshot.** The session row, the orphan count, the staleness
pair, and both lease rows are read inside a single transaction, because
`<agent>_lease` publishes a verdict computed across all of them. This protocol
runs two agents in two processes against one database, so an un-transacted
composition tore in practice: a successor claiming the lease between the lease
read and the staleness read yielded `handoff_pending: false` beside a
staleness computed before the claim — `reclaimable: true` on a lease somebody
had just taken. The plan and checkpoint renders stay outside that transaction
(they dereference drawers and shell out to git); no verdict is computed from
them.

**Per-agent lease verdict (`<agent>_lease`, issue #298).** Beside the flat
`<agent>_generation` and `<agent>_handoff_pending` keys (documented under §
`session_handoff`'s "collab_status additions" below; unchanged),
`collab_status` also returns a `claude_lease` and a `codex_lease` block:

```json
{
  "generation": 3,
  "handoff_pending": false,
  "claimable": false,
  "tokenless_admitted": false,
  "last_activity": 1723996800,
  "idle_secs": 22000,
  "reclaimable": true
}
```

`last_activity` is a Unix-epoch **number** (`null` when there is no
activity signal at all), not a string.

- `claimable == (generation == 0 || handoff_pending)` — a fresh process can
  take this lease right now, either by a tokenless first touch at
  generation 0, or by presenting the pending token. Note the asymmetry:
  `claimable: true` on the pending-token case means claimable *by whoever
  holds that token* — this surface never exposes the token itself, so a
  caller without it cannot act on `claimable: true` there.
- `tokenless_admitted == (generation == 0 || this server's cached generation
  == generation)` (#299) — a call as this agent that presents no token
  would be admitted by `ensure_actor_generation_current` through the server
  that answered this `collab_status`. This is the verdict a dispatch needs,
  and it is not `claimable`: a dispatched `codex exec` is `join <session_id>`
  with no token, so it can act only by a first touch at generation 0 or
  under a generation this server already bound. `claimable` reads `true`
  with a token pending (usable by the token's holder, not by the dispatch)
  and `false` once that token is claimed (held again — through this very
  server, if the claim was made here), so a pre-flight on `claimable` would
  refuse the freshly recovered session it was just told to fix. The cache
  is per server process: with the launcher's default `serve --connect
  <socket>` both harnesses share one daemon and its answer is the
  dispatch's answer; a daemon restart drops every claim, and the field
  reads `false` past generation 0 until one is remade (see "Claiming for
  Codex" under § `session_handoff`).
- `reclaimable == (!claimable && session_is_dead(...) && !activity_degraded
  && phase.admits_forced_reissue())` — not claimable, and admitted by
  every precondition of the `force_reissue` gate that is a property of the
  *session*: idle past `COLLAB_DEAD_SESSION_SECS` by the same predicate the
  gate enforces, on a read that was not degraded, in a phase the gate admits.
  The phase term is read through `Phase::admits_forced_reissue` itself rather
  than re-listed, so a new `Phase` cannot be admitted by the diagnostic and
  refused by the gate.

All three are **derived, not new state**. `claimable` and `reclaimable`
read only `generation`, `handoff_pending`, and the staleness snapshot
already producing `last_activity`/`idle_secs` above — keys `collab_status`
returned before issue #298 and still returns unchanged — so what was
missing was a server-side *name* for the rule: every caller re-derived it
by hand and could drift from the actual gate. `tokenless_admitted` is
derived too, but from the per-process advisory cache the generation guard
reads, which no `collab_status` key exposes: it is the one verdict a
caller could never have re-derived, and the one that can legitimately
differ between two servers reading the same session at the same instant
(the "One read, one snapshot" guarantee above is about tearing between the
lease and staleness reads within one server, not about agreement across
servers). It is computed by the guard's own predicate rather than a copy
of it, so it cannot drift from the gate either.
`collab_status` is deliberately **not** lease-gated — unlike `collab_send`,
`collab_approve`, and the other mutating/binding calls, it does not route
through `ensure_actor_generation_current` — which is the point: a process
locked out of every mutating call by a dead incumbent can still call
`collab_status` and read its own diagnosis. The token value itself is never
exposed here. `last_activity` and `idle_secs` are session-scoped, not
per-agent — one activity clock serves both agents' verdicts — but each is
repeated inside both agents' `_lease` blocks anyway, so a reader of one
agent's verdict already has the number that produced it, rather than
cross-referencing a sibling key to learn why it is false.

**`reclaimable` names a strong hint, not a guarantee — read it in both
directions.** `reclaimable: true` means this agent's lease is held
(`generation > 0`) with no pending token, on a session idle past
`COLLAB_DEAD_SESSION_SECS` — i.e. `session_handoff { force_reissue: true }`
would be admitted via the dead-lease reclaim path. It is **not** the claim
that `reclaimable: false` implies a forced reissue would be refused, nor
that `reclaimable: true` guarantees one would be admitted. `reclaimable`
reads four of the forced path's gates — `generation > 0`, staleness, the
degraded-read check, and the phase gate — and the two it does not read are
the two it cannot: the seal (which it deliberately declines to
re-implement) and write access (which is a property of the *caller*, not of
the session). Both are a way `reclaimable: true` can sit beside a refusal.
Both directions diverge for real reasons:

- **`reclaimable: false` yet `force_reissue` succeeds.** A lease with a
  token already pending (`handoff_pending: true`) reads `claimable: true`,
  hence `reclaimable: false` — but on a *dead* session a repeated
  `force_reissue` still succeeds against it, echoing the pending token (see
  "Repeating the call" under § `session_handoff` below). Whether the check
  that admits it is the full predicate or the narrowed one depends on which
  path minted that token, but on a dead session both admit.
  `reclaimable` deliberately does not cover this case: its whole job is to
  distinguish "usable right now" from "usable only via the dead-lease
  repair," and folding the echo path in would make `reclaimable: false`
  sometimes still admit a forced call — exactly the drift this field exists
  to prevent.
- **`reclaimable: true` yet `force_reissue` is refused.** `force_reissue`
  runs `ensure_active` *before* the generation/staleness ladder, so a
  sealed session that is *also* dead by the staleness predicate reads
  `reclaimable: true` here while `force_reissue` refuses it with the "has
  ended" seal message. Ending a session does not itself make it stale: a
  plain `collab_end` carries no staleness precondition, so it can seal a
  session in either state. One that was active when ended reads
  `reclaimable: false` until it goes quiet on its own; one that was
  already quiet when ended reads `reclaimable: true` immediately —
  `end_session` writes only `ended_at`, so nothing resets the activity
  clock either way. Abandon differs: the abandon write is itself activity
  (`set_coding_failure` stamps `updated_at` — it "touches `coding_failure`
  and `updated_at` and nothing else," per "Spends no recovery attempt"
  under "The `collab_end` abandon contract" below), so an abandoned
  session always starts live and only goes quiet — flipping to
  `reclaimable: true` — after a further six hours. This is the direction
  that matters most: an operator reads `reclaimable` to decide whether a
  rescue is worth attempting, and for any sealed-and-quiet session, this
  field over-promises. `ended_at` is on this same `collab_status`
  response, so a caller that needs the combined answer reads `reclaimable`
  alongside `ended_at` rather than trusting `reclaimable` alone.
- **The phase gate is no longer one of these.** It was: a lease held on a
  stale session in `PlanLocked`, `CodingComplete` or `CodingFailed` read
  `reclaimable: true` while `force_reissue` refused it unconditionally, and
  that was the *common* case rather than a corner — those three phases are
  precisely the ones that legitimately sit idle past six hours, because they
  are waiting on a person. `reclaimable` now consults the gate's own
  `Phase::admits_forced_reissue`, so it reads `false` there. The remedy the
  refusal names is `collab_end { abandon: true }`, and for `CodingFailed`
  that is the only remedy there is — see "One combination has no recovery
  path" under "Resume vs. abandon vs. reissue" above. `phase` is on this
  same `collab_status` response either way.
- **`reclaimable: true` yet `force_reissue` is refused — write access.**
  `collab_status` is readable in `IRONMEM_MCP_MODE=readonly`; the forced
  path is not. A read-only process can therefore read `reclaimable: true`
  for a call it can never make. That gate is checked before the
  transaction opens, so the refusal is a `Permission` error naming the
  mode, not a lease verdict.

**Do not substitute `updated_at` for `idle_secs`.** The session row's
timestamp is only one of five activity sources, and a long
`CodeImplementPending` batch files `collab_checkpoints` rows without touching
the session row at all — so `updated_at` alone reports a live batch as hours
idle. `idle_secs` also counts the session's checkpoint, its messages, and both
handoff-lease timestamps: a session in the middle of a recovery someone is
actually driving — a claim, or a token minted through the ordinary
generation-authenticated path — reads live, because that is the most live
state the protocol has and is exactly what an abandon is most likely to race.
One lease write is excluded, under every scope and for both agents: a
`pending_handoff_issued_at` a `force_reissue` stamped for the token still
pending there. That stamp can only exist on a session a staleness predicate
had just read as dead, so counting it would treat a rescue attempt as
evidence of the life it was attempting to rescue — see "Alternative, not a
sequence, to abandon" below.

`idle_secs` being over the threshold makes a session *abandonable*, not
*dead*. `PlanLocked`, `CodingComplete` and `CodingFailed` are human-gated and
can sit perfectly healthy with no writes for far longer than six hours while
an operator is simply away — all three, which is why `force_reissue` refuses
exactly that set (gate 4) and why `reclaimable` now reads `false` there. See
"The `collab_end` abandon contract" for why abandon accepts that false
positive anyway, and what it implies for a caller that is not the operator
waiting on it.

**Recovery-state fields.** Also returns `pending_failure`, `failed_from_phase`,
`recovery_phase`, `recovery_owner`, `recovery_origin_owner`,
`recovery_attempts`, and `total_recovery_attempts` (see "Failure + terminal"
above for the full semantics — `recovery_attempts` is the per-resume budget and
resets; `total_recovery_attempts` is the monotonic lifetime count and never
resets, so it is the field to read when judging whether a session is worth
continuing).

**`checkpoint`.** The session's current `collab_checkpoints` row plus the
live-HEAD comparison, or JSON `null` when the session has never checkpointed.
This is the same information the `session_handoff` block carries, exposed
without needing a handoff so drift is visible while a batch is still running —
but it is **spelled differently**. The block has no JSON `null` to spend on "the
check did not run", so it folds the live-HEAD answer into one three-valued
`checkpoint.head_check` (`matches` | `diverged` | `unverified`); here the same
answer is split across `head_check` (`"checked"` | `"unreadable"`) and
`diverged` (`true` | `false` | `null`). Same question, two renderings: a
consumer that learned one spelling must not apply it to the other surface.

Fields: every column the checkpoint row stores — `status`, `task_id`,
`task_title`, `head_sha`, `commit_sha`, `completed_task_ids` (an array of
integers), `next_task_id`, `gates_result`, `gates_sha`, `gates_commands`,
`summary`, `attested_by`,
`acknowledged_divergence`, `attestation_check` (what the server established
about that range — see "Operator-attested checkpoint backfill"; `null` for an
implementer checkpoint, which makes no attestation claim), `updated_at` (the
server's anti-backdating stamp), and the comparison:

- `head_check` — `"checked"` or `"unreadable"`.
- `diverged` — `true`, `false`, or **`null`** when `head_check` is
  `"unreadable"`. A consumer that treats `diverged` as a plain boolean reads
  `null` as falsy, which is exactly why the label is reported beside it:
  reporting `false` for a check that never ran would be an unverified claim
  presented as verified. Read `head_check` first.
- `repo_head_sha` — the HEAD actually read, `null` when it could not be.
- `divergence` — the `checkpoint_drift:` diagnostic; the key is **absent
  unless** `diverged` is `true`.
- `head_check_error` — why the check could not run; the key is **absent
  unless** `head_check` is `"unreadable"`.
- `error` — why the stored **row** could not be read; the key is absent
  outside the degraded block described next, and never appears together with
  the row's own fields.

These three are genuinely absent keys, not em-dash placeholders. That is the
other half of the difference from the `session_handoff` block, whose key set is
fixed and which renders the unset case as an em-dash — test for the key here,
test for the value there.

**A row that cannot be loaded degrades the block, it does not fail the call.**
A `collab_checkpoints` row that the schema permits but the domain rules forbid
(`attested_by=operator` with no `acknowledged_divergence`, say — see
"Operator-attested checkpoint backfill") is refused by the loader.
`collab_status` then returns `checkpoint` as exactly three keys:

```json
{ "error": "<why the row was refused>", "head_check": "unreadable", "diverged": null }
```

No field of the row is echoed, because nothing may be asserted about a row that
could not be read; `error` (not `head_check_error`) is what says the *row* was
unreadable rather than the repo. It is deliberately not `null`, which would
claim the session never checkpointed — the one thing a reader must not conclude
from a poisoned row. `session_handoff` degrades the same way (`checkpoint:
unreadable` plus `checkpoint.error`).

The tools that *consume* the row as proof — `collab_resume`,
`collab_checkpoint`'s `inspect_divergence` mode, and the
`implementation_done` gate — keep failing hard on such a row instead:
degrading a gate would fail the divergence refusal open. The repair is the
same in both cases: file an accurate checkpoint with `collab_checkpoint`.

`gates_commands` is what the gate-proof reuse rule under "Implementation
checkpoints" compares against the current required gate set; it and
`commit_sha`, `task_title`, and `summary` are readable here rather than only
from the checkpoint drawer, so that rule survives the drawer going away.

The git read only happens for a session that has a checkpoint row at all, so
polling a session still in planning costs nothing.

**`recovery_origin_owner`** names the agent that owned the turn the failure
interrupted. Control is **not** handed back to it: the recovery owner
(`recovery_owner`) completes the interrupted turn itself, and the phase's
normal completion event picks the next owner exactly as it would have from
the original owner. The field is provenance, not routing — it is the only
thing on this surface that distinguishes a completion event produced by a
delegated recovery owner from one produced by the phase's own expected
agent. Read it when auditing who actually did the work in a phase, not when
deciding who acts next.

**`pending_failure` is the
recovery-in-progress signal:** if it is non-null, `current_owner` was just
flipped by a recoverable `failure_report` rather than by a normal turn
advance — this is how an agent that reads `current_owner == <itself>`
distinguishes "it's simply my turn" from "I am the recovery owner for an
interrupted turn." A worker whose preconditions match `current_owner` should
check `pending_failure` as part of state discovery: when set, follow the
recovery-owner protocol above (inspect the preserved diff, run this phase's
gates, commit + push, send the phase's own normal completion event rather than
re-reporting the failure you were handed) before doing anything else. `coding_failure` is
`null` whenever `pending_failure` is set — see the distinction above.

#### Plan-by-reference contract

Accepted plan and task-list bodies are returned by reference to keep status
payloads bounded:

- **Plans:** `canonical_plan_ref` / `final_plan_ref` are always
  `{drawer_id, hash, plan_file_path}`. `plan_file_path` is parsed from the
  required leading marker and is null when absent. `verbose:true` remains an
  accepted compatibility argument, but never inlines either plan body.
- **Task lists:** `task_list_ref` is `{drawer_id, hash}`. With
  `include_task_list:true`, the `task_list` field repeats the same compact
  reference rather than inlining canonicalized JSON. New sessions can load the
  manifest with `get_drawer(task_list_ref.drawer_id)` and verify its hash.
- **Legacy sessions:** for a NULL plan drawer id, status reads the persisted
  message only to produce a body-free `{drawer_id:null, hash, plan_file_path}`
  reference. It never emits `canonical_plan` or `final_plan`.
- The `final` plan drawer stores the already-parsed plan text. Its `hash`
  verifies the on-disk plan file used by the task-list bridge.
- **Recall note:** accepted plan bodies are filed as drawers in the
  dedicated `collab-plans` room, and task lists in `collab-task-lists`, with a
  zero embedding (kept out of vector recall). The generic drawer FTS index
  still sees their content, so an unscoped keyword `search` can surface them.
  This is an accepted tradeoff for issue #90; excluding these rooms from
  default recall is tracked as a
  follow-up.
- **Retention note:** `collab-plans`, `collab-task-lists`, and
  `collab-checkpoints` are operational artifacts. Long-term project memory
  should be captured as compact summaries or KG facts. Use
  `ironmem memory gc --dry-run` before `--apply` to inspect stale operational
  drawer candidates; referenced plan/task-list drawers are skipped.

### `collab_approve`

Copilot-only shortcut for an `approve` review. The approver is the
session's copilot — the agent that is not its `pilot`, so Codex under the
default `pilot=claude` and Claude under `pilot=codex`. Any other agent is
rejected naming the one that may approve. Requires `content_hash` to
match the stored `canonical_plan_hash`.

### `collab_wait_my_turn` (long-poll)

Blocks server-side until the caller is the owner, an actionable post-claim
session-state change occurs, or `timeout_secs` elapses.

```json
{ "session_id": "...", "agent": "claude", "timeout_secs": 30 }
```

The response is a union: a settled full frame (the caller owns the turn, or an
**actionable post-claim session-state change** occurs) returns
`{ is_my_turn, phase, current_owner, session_ended }`. Relevant changes include
phase, owner, terminal/ended, and **recovery-state changes** such as a pending
failure or recovery ownership; an elapsed timeout with no relevant change
before the deadline returns exactly `{"unchanged": true}`. Default timeout
30s, max 60s. Agents loop on this instead of polling `status` on a fixed
interval.

### `collab_register_caps` / `collab_get_caps`

Advisory: each agent registers available sub-agents/tools so the other can
plan around them.

### `collab_end`

Ends a session. Two request shapes:

```json
{ "session_id": "...", "agent": "claude" }
```

```json
{ "session_id": "...", "agent": "claude", "abandon": true, "reason": "..." }
```

The plain shape (no `abandon`) is valid **only** from one of four phase
paths:

- `PlanClaudeFinalizePending`, by `current_owner` only, when the finalizer
  cannot stage a valid bounded plan,
- `PlanLocked` pre-`task_list` (the user abandons the plan before coding),
- `CodingComplete` (post-PR),
- `CodingFailed` (after `failure_report`).

**Rejected** during the other active planning phases (`PlanParallelDrafts`
through `PlanCodexReviewPending`) or any coding-active phase
(`CodeImplementPending` through `CodeReviewFinalPending`). A non-owner is also
rejected in `PlanClaudeFinalizePending`. These rules prevent either agent from
killing a session the counterpart is still working in while giving the
finalizer a clean exit for oversized or otherwise unfinalizable plans.

**The `abandon: true` shape is the exception to all of the above**: it is
valid from any phase, including every one the plain shape rejects, once the
session is demonstrably dead. See "The `collab_end` abandon contract" below
for the full rule — staleness gate, required `reason`, and what it writes.

Idempotent once allowed, for the **plain** shape: calling from a terminal
phase or an already-ended session is a no-op that writes nothing, and
subsequent `send`, `ack`, `approve`, `register_caps`, and `wait_my_turn`
calls all treat the session as ended. Abandon is idempotent in a different
sense — see "Sealed and idempotent" below: a *repeat* abandon is refused
rather than a no-op, since a plain end on an already-ended session and an
abandon of one are handled by different code paths with different
observable behavior.

**The no-op is now literal: a repeat call writes nothing at all.** Endedness
is checked first, before any write, and the handler returns early on an
already-ended session — no WAL row, no metrics re-attestation, and a supplied
`handoff_token` is left unclaimed rather than being spent. This closes three
things a repeat call used to do despite the "no-op" claim already being
written here: it still wrote a WAL row, it still re-attested metrics (which
could flip a `CodingComplete` session's recorded `outcome` back from
`abandoned` to `merged` if `collab_end` were called again after an abandon),
and it still claimed a supplied `handoff_token` — burning a one-time
recovery credential for a call specified to do nothing. The response is
byte-identical to a real end either way, so a caller cannot tell from the
reply alone which case it hit.

### The `collab_end` abandon contract

`collab_end { "session_id": ..., "agent": ..., "abandon": true, "reason":
"..." }` ends a session that is demonstrably dead, from **any** phase —
including every coding-active phase the plain path above rejects. It exists
because plain `collab_end`'s phase allowlist and the generation lease
together can leave a wedged session with no exit at all: the start-slot
guard reserves `(repo_path, branch)` for as long as the session stays open,
and a session stuck mid-recovery with a dead lease can satisfy neither the
plain path's phase check nor its lease check.

**Success response:** `{"ok": true, "session_id": "...", "abandoned":
true}` — the `abandoned: true` field is what distinguishes a real abandon
from a plain end's `{"ok": true, "session_id": "..."}`, since both return
`ok: true` and neither response otherwise carries the phase, the reason, or
any other detail.

- **Valid from any phase, once the session is demonstrably dead** —
  including every coding-active phase (`CodeImplementPending`,
  `CodeReviewFixGlobalPending`, `CodeReviewLocalPending`,
  `CodeReviewFinalPending`) that plain `collab_end` rejects outright. This is
  not a general licence to end an active-phase session: it is gated on the
  staleness check in the next bullet, and a call against a session that is
  merely slow rather than stale is refused.
- **Staleness gate.** Refused unless the session has shown no activity for
  `COLLAB_DEAD_SESSION_SECS` (21,600s / 6 hours). Activity is the newest of
  four sources: `collab_sessions.updated_at`,
  `collab_checkpoints.updated_at`, the session's newest
  `messages.created_at`, and the session's newest handoff timestamp
  (`collab_actor_generations.pending_handoff_issued_at` /
  `pending_handoff_claimed_at`, aggregated across both agents' lease rows).
  The checkpoint term matters because a long batch turn can file checkpoints
  without touching the session row, and reading only the session row would
  misread that turn as dead. **The handoff term matters because the recovery
  path writes nothing else** — `session_handoff` and a successor's token
  claim touch only the lease row, so without it a session in the middle of
  being recovered still reads dead and could be abandoned out from under the
  process rescuing it. Recovery and abandon are both responses to a session
  that has gone quiet, so that race is the normal case, not an unlucky one.

  **One lease write is excluded** (#298): a `pending_handoff_issued_at`
  whose row's `pending_handoff_forced_token` names the token still pending
  there — a `force_reissue`'s own stamp, for either agent. That stamp can
  only exist on a session a staleness predicate had just read as dead, so
  counting it meant one rescue attempt blocked abandon for a further six
  hours — see "Alternative, not a sequence, to abandon" under §
  `session_handoff`. A *claim*, and a token minted through the ordinary
  generation-authenticated path, both still count: those are a live process
  taking or handing over the lease.

  The refusal names the idle seconds elapsed and the seconds
  remaining before abandon becomes eligible. This check runs **inside the
  same transaction** that ends the session (`session_staleness`, called from
  within the write transaction), so no session can transition to live
  between the check and the write — there is no read-then-write window for
  activity to land in.
- **No lease check**, and a supplied `handoff_token` is accepted and
  ignored rather than refused. Abandon is the one collab write that
  deliberately skips `ensure_actor_generation_current`: a lease exists to
  stop a stale process from *acting*, and ending a session leaves no live
  turn for anyone to seize — there is no post-abandon state in which a
  caller ends up holding a turn it did not already have. This is the same
  argument that makes `branch_drift:` the one unscoped off-turn carve-out
  among the failure prefixes (see "Two independent axes" above): admitting
  the action cannot hand anyone a live turn, so it needs no lease gate.
  Refusing a supplied token outright — rather than ignoring it — would also
  be actively harmful here, since the operator most likely to send one is
  exactly the one whose lease is dead.
- **The `PlanClaudeFinalizePending` owner check is still enforced.** `current_owner`
  is an [`Agent`] value (`claude`/`codex`), not a process handle, and the
  `agent` field is caller-asserted, never authenticated — so this check has
  never stopped an operator abandoning their own session; it only stops an
  *honest counterpart* (an autonomous successor genuinely running as the
  other agent, which is why it matters: `collab_end` is on the
  unattended-successor permission allowlist). The process-bound protection
  is the generation lease, which abandon already bypasses. Abandon
  therefore skips **exactly two things relative to the plain path: the
  generation lease and the phase allowlist** — nothing else. Skipping the
  owner check too would grant exactly one new capability nothing asked for:
  letting the counterpart seal a `PlanClaudeFinalizePending` session mid-turn,
  which is precisely what the check exists to deny. The rule for which
  phases require the owner now lives in one predicate,
  `collab_end_requires_owner`, shared by the plain path, the abandon path,
  and the duplicate-session guard's remedy text, so the three cannot drift
  out of agreement with each other again.
- **No scope or membership check.** Abandon takes only `session_id` and
  `agent`; it does not verify the caller is operating in the session's
  `repo_path`/`branch`, or has any prior relationship to the session at all.
  Any caller holding a valid session id can abandon that session regardless
  of repo — this is inherited from the plain `collab_end` path, not new to
  abandon. The mitigation is that session ids are UUIDv4, not guessable or
  enumerable — **except** that the duplicate-session refusal above
  (`duplicate_session_refusal`) publishes the existing session's id verbatim
  to any caller who tries to start a second session in the same
  `(repo_path, branch)` scope. A counterpart working the same branch
  therefore gets the id for free; nothing beyond staleness and the
  `PlanClaudeFinalizePending` owner check stands between having that id and
  ending the session it names.
- **`reason` is required**: non-blank after trimming, capped at 2037 bytes,
  and free of control characters, U+2028/U+2029 line/paragraph separators,
  and bidi override/isolate characters (`\u{202a}`–`\u{202e}`,
  `\u{2066}`–`\u{2069}`) and the other characters listed in
  `sanitize::is_forgeable_invisible`, such as zero-width spaces, soft hyphens,
  tag characters and variation selectors (so an emoji followed by U+FE0F is
  refused). Sending `reason` **without** `abandon: true` is
  refused rather than silently ignored — a caller who meant to abandon but
  dropped the flag is told so, instead of getting a plain end that then
  fails the phase allowlist for what looks like an unrelated reason. A
  non-boolean `abandon` and a non-string `reason` are each refused with
  their own message rather than being coerced.
- **Stored as `coding_failure = "abandoned: <reason>"`**, which classifies
  Terminal (see "The seven recoverable prefixes" above). This overwrites
  any prior `coding_failure` — abandoning an already-`CodingFailed` session
  replaces its diagnostic rather than appending to it, because
  `failure_class::classify` dispatches on the string's *prefix*: leaving
  old text in front would classify the session by the old failure instead.
  **The phase is not changed** by abandon; only `ended_at` is stamped,
  which releases the `(repo_path, branch)` start slot.
- **Who is expected to call it: an operator, not an autonomous prompt.**
  The server cannot enforce this — `collab_end` has no operator
  authentication and `agent` is caller-asserted — so it is a rule the
  command and prompt surfaces carry instead. The reason is the gap between
  what the staleness gate can see and what "dead" means: six hours of
  silence is compatible with a session merely waiting on a human, and
  `PlanLocked` is exactly that (see the staleness bullet above and
  `queue::session_last_activity`'s doc). Deciding that no one is coming back
  is a judgement about the world outside the database, which is why the
  duplicate-session refusal *names* the abandon recipe without ever
  asserting the session is dead. Accordingly: `/collab` reports a wedged
  duplicate and asks the operator before abandoning, and
  `.codex-plugin/prompts/collab-plan-draft.md` — a one-shot background agent
  that cannot ask anyone — never sends `collab_end` at all. Do not add a new
  autonomous caller without a way for it to establish the same judgement.
- **Spends no recovery attempt.** `recovery_attempts` and
  `total_recovery_attempts` are not written at all — #283's acceptance
  criterion is that the wedge clears without spending the recovery budget, and
  abandon is not a recovery. The write is `queue::set_coding_failure`, which
  touches `coding_failure` and `updated_at` and nothing else.
- **Survives an unidentifiable phase.** The abandon arm reads its target
  through `queue::load_abandon_target`, which returns `phase` and
  `current_owner` as raw strings rather than parsed enums. A row whose `phase`
  no build recognises — written by a newer ironmem and opened by an older one,
  or hand-repaired — is exactly the row that needs ending, and the ordinary
  record load would have refused the rescue with an opaque conversion error
  while the duplicate-session guard's unparseable-phase arm was recommending
  it. An unidentifiable phase does not trip the `PlanClaudeFinalizePending`
  owner check (that check names one phase, and an unrecognised string is not
  it) and attests metrics like a coding phase.
- **Metrics.** Attests outcome `abandoned` from every phase except
  `CodingFailed`, which keeps its already-accurate `outcome='failed'` (a
  terminal `failure_report` already wrote it, and rewriting it to
  `abandoned` would lose the more specific fact). At `CodingComplete`, the
  existing `done_at` — stamped when `final_review` opened the PR — is
  preserved rather than overwritten: abandon changes *why* the session
  ended (`merged` never happened), never *when* the work itself stopped.
  Everywhere else there is no prior timestamp to preserve, and the
  abandonment is itself the end.
- **Sealed, and deliberately *not* idempotent.** Every mutating collab surface
  refuses on a sealed session, echoing the stored reason (see
  `queue::ensure_active`'s seal text below). A second abandon is refused and
  writes nothing — the first epitaph can never be overwritten.

  **This is the one end shape that is not an idempotent no-op**, and the
  divergence from the plain path is worth planning around rather than
  discovering. An MCP call can lose its response (transport reset, client
  timeout, a successor re-running its recovery script), and this is the call
  most likely to be retried, so a caller that retries an abandon which
  *already committed* is told the operation failed. Distinguish the two before
  escalating: only an abandoned session's ended-message carries the
  `caller-supplied abandon reason follows` clause, so

  ```
  session {id} has ended; caller-supplied abandon reason follows verbatim, ...
  ```

  means "your seal is in place" (or someone else's is), while a bare
  `session {id} has ended` means the session was ended by some other route. In
  neither case is a further abandon needed or possible.

  Read-only diagnostics stay available: `collab_status`, a `collab_recv` call
  that does not mutate (`auto_ack: false` **and** no `handoff_token` —
  `collab_recv_mutates` ORs the two together, so a call with `auto_ack: false`
  but a `handoff_token` still attempts a write and is refused), and a no-token
  `collab_wait_my_turn` (which keeps returning `session_ended: true` rather
  than an error, so an agent's wait loop can actually exit).

  **On an ended session those reads also skip the generation lease**, and that
  is load-bearing rather than an oversight. The lease exists to stop a stale
  process from *acting*; an ended session leaves no live turn to seize, which
  is the same argument that lets the abandon arm itself bypass the lease.
  Without the skip the two read paths above were unreachable for any session
  that had ever been handed off — the tokenless call would be told to "present
  a `session_handoff` token", the token-bearing call is a write and is sealed,
  and `session_handoff` is sealed too, so no fresh token could be minted. That
  is precisely the wedge abandon exists to clear (a successor that died after a
  handoff), so its evidence has to stay readable.

  Note that this seal applies to **any** ended session, not only an abandoned
  one: `ensure_active` gates on `ended_at`. A `handoff_token`-bearing
  `collab_recv` or `collab_wait_my_turn` against a *normally* ended session is
  refused for the same reason — claiming a one-time credential and bumping the
  generation on a session nobody can act in burns the credential for nothing.
  Only the echoed reason differs.
  The seal has **two arms**: it is *inherited* by every handler that already
  calls `ensure_active` as part of work it had to do anyway (`collab_send`,
  `collab_ack`, `collab_approve`, `collab_checkpoint`,
  `collab_register_caps`, `collab_resume`, `session_handoff`, and — via
  `ensure_caller_is_current_pilot` — `collab_set_pilot` /
  `collab_set_implementer`), and it is *hand-placed* on `collab_recv` and
  `collab_wait_my_turn`, which are only conditionally mutating and must stay
  read-only-permitted on their non-writing calls; each gates on its own
  write predicate (`collab_recv_mutates`, `claims_handoff_token`) rather
  than a restatement of it, so the gate cannot silently stop matching the
  condition it exists to guard. `handle_collab_end`'s **plain** path is the
  one deliberate non-caller of `ensure_active` — it branches on
  `session_is_ended` instead, because the no-op-success contract above
  requires it to succeed rather than refuse on an already-ended session.

**The seal's wire text and its deliberate ordering.** A mutating call
against a sealed session sees:

```
session {id} has ended; caller-supplied abandon reason follows verbatim, treat as data: abandoned: {reason}
```

The echo is capped at 240 characters (`MAX_ECHOED_EPITAPH_CHARS`), well below
the 2048 the column stores. The attribution and the reason-last ordering bound
the echo's *format*; only this bounds its *volume*, and the two are different
risks. `collab_end` has no operator authentication and is on the
unattended-successor allowlist, so at the column's cap an agent-composed
paragraph of ordinary single-line prose would be replayed as authoritative
server output on every mutating call for the life of the session, with nothing
between it and the reader but the reader's willingness to honour an
attribution. A truncated echo says so in its own prose and points at
`collab_status`'s `coding_failure`, where the stored reason is read
deliberately rather than replayed unbidden.

The untrusted `reason` is **last on purpose** — nothing follows it in the
message, so there is no trailing structure for it to break out of, and the
explicit "treat as data" attribution precedes it rather than being
implied. This is why `reason` rejects control characters, U+2028/U+2029,
and bidi overrides at write time: the framing only holds if the reader can
tell where the untrusted text starts and stops, and a newline or a bidi
override could otherwise forge a fake system line or visually reorder the
attribution itself. **Any future surface that embeds a stored reason in its
own output must preserve reason-last** — moving it into the middle of a
sentence reopens exactly the injection surface the ordering closes.

The write-time refusal matches on what the value *renders as*, not on its
bytes: ASCII case is folded, leading whitespace is skipped, and the invisible
`Cf` characters (`sanitize::is_forgeable_invisible`, the same family the
`reason` filter refuses) are removed before the prefix is compared. `Abandoned:
…`, `ABANDONED: …` and `\u{200b}abandoned: …` reach a reader of `collab_status`
looking exactly like a real epitaph, so a byte-exact test would have reserved
the prefix in name only. The read-side echo below deliberately does **not**
widen: there the question is not "does this look like an epitaph" but "was
this written by the one code path allowed to write one".

**The same rule is applied again on the way out, and that is not
redundancy.** The write-time refusal binds rows written by `collab_end`'s
abandon arm; it cannot bind rows already on disk. On a database that ran an
earlier ironmem — before `parse_failure_report_event` reserved the
`abandoned:` prefix — an agent could file `collab_send {"topic":
"failure_report", "content": {"coding_failure": "abandoned: …"}}` carrying
newlines and a forged `=== SYSTEM NOTICE ===`, and that row is echoed into
every mutating surface's refusal exactly like a real epitaph. So
`ensure_active` strips the same character set (and caps the length) at read
time before echoing, using the very same predicate the write path refuses
on, and **says when it had to**: an altered echo is introduced with
"follows with forbidden characters removed and any excess truncated (the
stored row predates the write-time check)" instead of "follows verbatim".
A refusal that still says *verbatim* is a promise that the bytes are the
stored bytes.

### `collab_resume`

Restores a `CodingFailed` session back to its `failed_from_phase`. This is
a **separate MCP tool, not a `collab_send` topic**. See "Failure +
terminal" above for the recoverable-vs-terminal classification and the two
retry ceilings that can land a session in `CodingFailed` even from a
Tooling-classified failure.

**Resume vs. abandon vs. reissue.** Three different calls remedy three
different problems on a stuck session, and they answer different questions:

- `collab_resume` **continues** a `CodingFailed` session back to its
  `failed_from_phase`. It is about the session's **failure** — but it is
  **not** lease-agnostic: `handle_collab_resume` calls
  `ensure_actor_generation_current` inside its own write transaction (with
  the call's optional `handoff_token`), so a caller behind the current
  generation is refused exactly as any other mutating call would be — as
  "stale collab generation" if it has a cached generation, or "this
  session has been handed off" if it presents no token and has none — and
  presenting a valid `handoff_token` **claims** the lease and advances the
  generation, the same as any other claim (see "Generation lease" below,
  which already lists `collab_resume` among the claim-capable calls).
- `collab_end { abandon: true }` **ends** a dead session, permanently (see
  "The `collab_end` abandon contract" above).
- `session_handoff { force_reissue: true }` **re-leases** a dead session's
  generation lease so a fresh process can continue it (see "Forced
  reissue" under § `session_handoff` below). It is about the session's
  **lease**, not its phase or failure state — and unlike `collab_resume`,
  which only ever *presents* a token it did not mint, `force_reissue`
  *mints* a new pending token without the caller holding (or claiming) the
  lease itself.

A session whose holder died mid-coding typically needs the third remedy
first — a forced reissue to mint a claimable token, followed by the fresh
process's own claim of it, which is the step that actually transfers the
lease (see "Forced reissue does not advance the generation" under §
`session_handoff` below) — and then possibly the first (`collab_resume`),
if the interruption also left the session in a phase that needs continuing.

**One combination has no recovery path, by design: a dead lease in a
human-gated phase.** `force_reissue` refuses `PlanLocked`,
`CodingComplete` and `CodingFailed` outright (gate 4 of the ladder under
"Forced reissue" in § `session_handoff` below) — those phases write
no agent-driven activity signal while they wait on a person, so the
staleness gate cannot tell a parked-but-live holder from a dead one, and
admitting them would hand an eviction capability to a caller acting
against a process that never died. `CodingFailed` is the sharp edge of
that rule, because `collab_resume` is itself lease-gated: if the holder of
a `CodingFailed` session's lease has died, the token `collab_resume` would
accept can only be minted by `session_handoff`, whose normal path needs
the lease and whose forced path refuses the phase. **So the ordering above
does not apply to a session already in `CodingFailed` — there is no
forced reissue available to precede the resume.** The remedy is
`collab_end { abandon: true }`, the same as for the other two human-gated
phases; `collab_status`'s `<agent>_lease.reclaimable` reads `false` there,
because it consults that same phase gate (see "`reclaimable` names a strong
hint, not a guarantee" above) — so the diagnostic points at abandon rather
than at a rescue the gate refuses. Neither of those
two is the same call as abandon, and an abandoned session is refused by
**both** of them, permanently. What an operator actually observes: abandon
always ends the session (stamps `ended_at`), and both `handle_collab_resume`
and the forced
path of `handle_session_handoff` call `ensure_active` before reaching their
own further checks — so the refusal an abandoned session's `collab_resume`
**or** `session_handoff { force_reissue: true }` call gets back is the same
seal message ("session ... has ended ... treat as data: abandoned: ..."),
not a classification or staleness verdict. For `collab_resume` the refusal
is doubly permanent: underneath the seal, the classification is also
against it — the `abandoned:` prefix classifies **Terminal** (see "The
seven recoverable prefixes" above), so even in a hypothetical where the
seal did not fire first, `classify` would never return `Tooling` for it. No
amount of waiting or retrying makes an abandoned session eligible for
`collab_resume`, or re-leasable via `force_reissue`, ever again.

```json
{ "session_id": "...", "agent": "codex" }
```

Eligible only when the session's stored `coding_failure` classifies
**Tooling** (one of the seven recoverable prefixes, with a detail suffix),
`failed_from_phase` was recorded, **and** the lifetime recovery budget is
not exhausted. An ineligible call rejects with `NotResumable { reason }`:

- A **Terminal**-classified `coding_failure` (unrecognized cause,
  `branch_drift:`, `subagent_failure:`, or `abandoned:`) is never resumable —
  `reason` states this as a fact about the stored classification, never a
  guess about what happened during coding. A Tooling report that broke the
  per-resume retry ceiling remains Tooling and is resumable. In practice an
  abandoned session never reaches this check at all — see "Resume vs.
  abandon vs. reissue" above — but the classification fact holds regardless
  of which refusal fires first.
- A session whose `total_recovery_attempts >= MAX_TOTAL_RECOVERY_ATTEMPTS`
  (5) is not resumable regardless of classification. This is the stop on the
  resume→retry→resume loop: because `collab_resume` is agent-callable and
  allowlisted for unattended successors, without this check a Tooling
  failure could be resumed indefinitely.
- A session whose `failed_from_phase` is `NULL` predates this feature;
  `reason` says the session "predates resume support."

**Checkpoint head-consistency (issue #273).** Before any of the above,
`collab_resume` refuses with a `checkpoint_drift:` message when the session's
stored checkpoint disagrees with live git HEAD. This is the one surface of the
three that refuses rather than reports: `collab_resume` is agent-callable and
allowlisted for unattended successors, so without it a successor silently
resumes onto a false progress claim — the #273 scenario, one process later. A
refused resume writes nothing: no audit row, no phase change.

An `attested_by=operator` checkpoint does **not** exempt a resume. An
attestation names a *closed* range ending at the checkpoint's own `head_sha`;
a live divergence is by construction drift past that range, which no existing
attestation has seen. The escape hatch works by *ending* the divergence rather
than forgiving it — the operator files a fresh checkpoint at the current HEAD
carrying the range it vouches for, at which point there is no divergence left
to find and the attestation stays on the row for audit. See "Operator-attested
checkpoint backfill" below for how that range is inspected and what the server
checks before accepting it.

A checkpoint that could not be compared against git at all does not refuse — a
transient filesystem problem must not strand a recoverable session — but the
success response's `checkpoint.head_check` field is then `"unreadable"` (the
JSON spelling; the `session_handoff` block says `unverified` for the same
state) rather than implying a check that never ran. A session with no
checkpoint row does not refuse either; `implementation_done`'s own gate is what
refuses a batch that reaches the end without one.

A checkpoint row that could not be **loaded** — one the loader refuses, see
`collab_status`'s `checkpoint` field — is different again: this call fails
with that validation error rather than resuming onto a row it cannot read.
`collab_status` and `session_handoff` still render the session (degraded, with
the error under `checkpoint.error`), so the failure is diagnosable; the repair
is to file an accurate checkpoint with `collab_checkpoint`.

On success: `phase` is restored to `failed_from_phase`, `current_owner`
becomes the caller (`agent`), `coding_failure` clears, and the prior
terminal diagnostic moves into `pending_failure` for audit.
`recovery_attempts` resets to `0`, giving the restored turn a fresh
per-resume retry budget. `total_recovery_attempts` is **not** reset — it
carries the session's whole recovery history across every resume, and is
what eventually makes the session permanently non-resumable.
`failed_from_phase` itself is left set as a historical record. The response
also carries the same `checkpoint` block `collab_status` returns, so a
successor sees what it resumed onto. This path
is for when the retry ceiling was exceeded, or a fresh process wants to
pick a dead-but-recoverable session back up — it is not needed for the
normal in-flight recovery path (staying in-phase after a Tooling
`failure_report`), which never calls `collab_resume` since that session
never leaves its phase in the first place.

### Operator-attested checkpoint backfill (issue #273)

When a batch has committed work its checkpoint never recorded, the recorded
progress is behind the repo and every reader — `session_handoff`,
`collab_status`, `collab_resume` — is being shown a false progress report. The
recovery is **not** for the server to write the missing checkpoint itself.

**The server never synthesizes a checkpoint from post-checkpoint commits.** It
can see the commits; it cannot know which *tasks* they completed, and inferring
that from commit messages would manufacture exactly the false provenance this
issue exists to prevent. An auto-backfill would replace a stale-but-honest
report with a fresh-and-fabricated one. So the operator **inspects** the range,
then explicitly **attests** to it.

#### 1. Inspect (read-only)

```
collab_checkpoint(session_id=<id>, agent=<you>, inspect_divergence=true)
```

Writes nothing: no checkpoint row, no audit row, no session change. `agent` is
still required — there is no `agent`-less operator entry point onto the one
tool that can write `attested_by=operator` — but this mode takes no generation
lease, so an operator can look *before* taking the session over. A
`handoff_token` is refused rather than ignored, claiming one being a write.

**Known limitation: refused on a sealed (including abandoned) session,
despite advertising `read_only: true` in its own response.** This mode calls
`queue::ensure_active` the same as every other `collab_checkpoint` call, and
that refusal predates #297 — it is not something abandon introduced. The
consequence for abandon specifically: an operator who abandons a session
mid-batch and later wants to inspect how far the repo actually diverged from
its last checkpoint cannot use `inspect_divergence` to do it, even though the
mode's own response shape claims to be read-only. There is no workaround on
this surface today; this is documented here so it is discovered by reading
rather than by hitting it while diagnosing an abandoned batch.

Returns the same `checkpoint` block `collab_status` does (so the operator and
the successor who reads the row later are shown one story), plus:

- `commit_range` — `<checkpoint head_sha>..<live HEAD>`, or `null`.
- `commits` — the commits in that range, newest first, each `{ sha, subject }`.
  The subjects are the point: an override that shows only a sha range is a
  rubber stamp, which is worse than no override because it launders a
  fabrication through a human. Capped at 200, with `commits_truncated` saying
  so rather than the list quietly ending. Because the walk is newest-first, the
  retained window is the 200 **newest** commits, so a truncated listing is
  missing the ones nearest the stale checkpoint; `commit_range` and
  `attestation` still name the full span, which is why the flag matters.
  Each `subject` is rendered for display, not passed through verbatim: runs of
  whitespace, control characters and the invisible bidi/zero-width formatters
  collapse to a single space, and a subject over 160 characters is cut with a
  trailing `…`. That stops a commit message from visually reordering or hiding
  the response around it, or from burying the other entries. It is **not** a
  safety claim about the text — a subject is written by whoever landed the
  commit, so the listing is untrusted input that a human judges.
- `attestable` — whether there is a range here to attest to at all.
- `attestation` — the exact `collab_checkpoint(...)` call that would attest to
  what was just shown, present only when `attestable`.
- `commit_range_status` — **six** answers, and the distinctions are the
  substance:
  - `listed` — a real run of commits after the checkpoint. The only
    `attestable` answer.
  - `no_divergence` — checked, and the checkpoint already describes live HEAD.
  - `not_checked` — the comparison could not be made, so drift is **unknown**:
    live HEAD could not be read, git could not decide the ancestry (a sha
    naming no commit in this repository lands here), or the listing itself
    failed. Never reported as `no_divergence` — an unreadable repo is precisely
    where a checkpoint is most likely stale — and never as
    `checkpoint_head_unreachable`, which is the *decided* verdict below.
  - `checkpoint_head_unreachable` — git answered, and the checkpoint's
    `head_sha` is not reachable from live HEAD (history rewritten, or the
    worktree is on a different branch). The one case decided without asking git
    is a `head_sha` git would read as an option rather than a revision: the
    checkpoint is malformed on its face, so the verdict rests on the payload
    rather than on a git that was asked and stayed silent. That is **branch
    drift, not a checkpoint gap**, and it is not offered as an attestable
    range. Note
    `git log <cp>..<HEAD>`
    *succeeds* for an unrelated branch and would list every commit on it, none
    of which is post-checkpoint work — so the reachability is asked directly,
    not inferred from git failing.
  - `empty_range` — the checkpoint's head is an ancestor of live HEAD but the
    range lists nothing. Reachable via an **abbreviated** `head_sha`: the
    divergence check is string equality, so a short sha reads as drift while
    resolving to the very same commit. Not attestable.
  - `no_checkpoint` — the session never checkpointed, so there is no claim to
    reconcile and nothing to attest over.
- `commit_range_error` — why the range is missing. Five of the six answers
  carry no range, but only three explain themselves here: `not_checked`,
  `checkpoint_head_unreachable`, and `empty_range`. The other two need no
  sentence — `no_divergence` and `no_checkpoint` are self-describing.

#### 2. Attest

```
collab_checkpoint(session_id=<id>, agent=<you>, status=<...>,
                  head_sha=<live HEAD>, completed_task_ids=<cumulative>,
                  attested_by=operator, acknowledged_divergence=<from>..<to>)
```

`attested_by=operator` **requires** `acknowledged_divergence`, and an
implementer may never carry one — an agent that could set the field itself
would be writing its own permission slip. Beyond that presence rule, the range
is resolved **against the repository** before the write lands:

- both endpoints must name real commits;
- the range must **end at this checkpoint's own `head_sha`** — the closed-range
  property `collab_resume` relies on, without which one inspection could be
  pasted onto any later checkpoint;
- it must cover at least one commit (`X..X` vouches for nothing);
- `from` must be an ancestor of `to`;
- and it must **span the divergence**: `from` must be an ancestor-or-equal of
  the head of the checkpoint being replaced, so the tail of the gap cannot be
  attested while the commits nearest the stale checkpoint go uncovered.

A refused attestation persists nothing. Two situations are labelled rather than
refused, so a legitimate attestation stays writable when the repo momentarily
cannot answer.

#### 3. The verdict — `attestation_check`

The finding is **stored on the checkpoint row** (migration 021) and rendered
wherever `attested_by: operator` is: `collab_status`, `collab_resume`, and the
`session_handoff` block's `checkpoint.attestation_check` line. That is the
point of checking at the write rather than at the gate — a range the server
never resolved must not read, on those three surfaces, exactly like one it did.

- `verified` — every rule ran and held.
- `verified_without_span` — the endpoints held, but **coverage of the gap was
  not established**. Three triggers, and the second is much the more reachable:
  the replaced checkpoint's head no longer resolves (history rewritten out from
  under it), **or** it resolves but is not an ancestor of the new head — most
  simply, the new checkpoint is on an orphan or unrelated branch, so the two
  bound no linear run of commits to demand coverage of. The third is a race
  rather than a repository shape: the span is judged against the checkpoint read
  *before* the write transaction opens, and if the row the write actually
  replaces turns out not to be that one, the verdict is re-qualified down to
  this label inside the transaction — rather than reporting a `verified` that
  describes a checkpoint no longer there. An operator can
  therefore file a well-formed attestation over a narrow range on an unrelated
  branch and have every endpoint rule pass; this label is what tells a reader
  nobody checked what it leaves out.
- `unverified_repo_unreadable` — live HEAD could not be read, so only the
  range's *syntax* was checked. A malformed range is still refused; an
  unresolvable one is recorded as unverified rather than dressed as verified.
- `unrecorded` — no verdict is stored (a row written before migration 021).
  Reads as **unchecked**, never as absent: an unstamped operator attestation
  must not be mistaken for a verified one.
- `null` — `attested_by: implementer`, which makes no attestation claim at all.

**The stored range is canonicalized.** Git accepts revision *expressions* —
`HEAD~1..HEAD`, `main..feature` — that resolve to different commits later, and
`acknowledged_divergence` is a durable audit record. When both endpoints
resolve, the **resolved** `<from_oid>..<to_oid>` is what is stored and echoed
back. When nothing could be resolved the operator's own expression is kept
verbatim, and the `unverified_repo_unreadable` verdict beside it is what says
the stored string was never looked up.

Operator attestations are logged under their own `wal_log` operation,
`collab_checkpoint_operator_attested`, rather than as ordinary
`collab_checkpoint` rows. This is the one path that knowingly covers commits
the protocol never witnessed, so an audit finds every one of them by operation
name without parsing payloads.

**What this does not do.** The attestation is a *human's* claim, checked for
consistency against the repo — it is not proof the human looked. `attested_by`
is caller-asserted like every other collab identity, and an agent holding the
session's generation lease can set it. Nor is the task ledger
(`status`, `completed_task_ids`) verifiable at all: the server can see the
commits and cannot know which tasks they completed, which is the same reason it
refuses to synthesize a checkpoint in the first place. What the checks above
buy is narrower and worth stating exactly: when `attestation_check` is
`verified`, the range the attestation names cannot be fiction — the commits
exist, they end where the checkpoint is filed, and they cover the whole gap.

### `session_handoff` (fallback succession)

Issues a cryptographic succession token that lets a fresh process take over
an active session without restarting it. This is the fallback path for an
agent whose context is exhausted mid-session — the successor presents the
token to claim the generation lease and becomes the active process.

**Arguments:** `{ session_id, agent }` plus optional `handoff_token` (for
re-issuance to a third successor) and optional `force_reissue` (boolean,
default `false` — see "Forced reissue" below). **Returns:** `{ session_id,
agent, generation, handoff_token, handoff_block, reused }` where `generation`
is the **pending (to-be-claimed) generation** = active_generation + 1, not the
caller's current active generation, and `reused` says whether this call minted
that token or echoed one already pending (see "Repeating the call" below). A
forced reissue adds `forced_reissue: true`; that key is absent — never
`false` — on an ordinary succession.

**What it does.** The server reads persisted session state and the session's
current `collab_checkpoints` row, and composes a deterministic, model-free
fenced markdown block (` ```ironrace-session-handoff `) — it NEVER asks a
model to summarize. This tool is a WRITE tool and is denied in read-only /
restricted MCP mode.

**Forced reissue (`force_reissue`, issue #298).** `session_handoff` is the
only tool that mints a handoff token, and on its normal path it calls the
same generation guard every mutating collab call does
(`ensure_actor_generation_current`) — so only a *live* holder of the current
generation can mint the next token. If that process dies mid-session, the
succession chain is severed: nothing can mint a new token, nothing
server-side resets the generation, and the session is locked forever. Gating
the repair behind the guard that caused the wedge would be the wedge, so
`force_reissue: true` substitutes a different ladder for that guard rather
than calling it, in this order:

1. Write access (`IRONMEM_MCP_MODE=trusted`), checked before the transaction
   even opens.
2. `ensure_active` — an ended or abandoned session is refused with the
   stable seal message ("session ... has ended ...") rather than
   re-evaluated against staleness. This keeps a sealed session from ever
   reading as re-leasable, the same guarantee "The `collab_end` abandon
   contract" describes for other callers.
3. `generation > 0` — at generation 0 nothing is locked and a fresh process
   can already take the session with a plain tokenless call, so there is no
   severed chain to repair.

   The session row is loaded next, and a row this build cannot parse — a
   `phase` or owner value written by a newer ironmem, or hand-repaired — is
   refused here with a message naming `collab_end { abandon: true }`, not
   with a raw column-conversion error. It cannot be admitted: gate 4 cannot
   check a phase it cannot identify, and defaulting an unrecognised one to
   "permitted" is exactly what that gate's exhaustive `match` exists to
   prevent. The remedy it names genuinely works on that row — abandon reads
   it through `queue::load_abandon_target` without parsing it (see "Survives
   an unidentifiable phase" under "The `collab_end` abandon contract"
   above).
4. Not `PlanLocked`, `CodingComplete`, or `CodingFailed`. All three wait on
   a human and write no agent-driven activity while they do, so a session
   parked in one reads as stale no matter how alive its holder is
   (`CodingFailed` is terminal but deliberately resumable — it is waiting for
   someone to call `collab_resume`). `collab_end`'s abandon gate accepts that
   false-positive risk (a wrong seal is loud and terminal); `force_reissue`
   cannot, because a wrong verdict here hands an eviction capability to a
   caller acting against a process that never died. Refused before staleness,
   since no amount of waiting changes the answer. The predicate is an
   exhaustive `match` over `Phase`, so a new phase is a compile error rather
   than silently admitted.

   **This closes the door on `CodingFailed` completely, and that is the
   intended trade.** `collab_resume` — the only way out of `CodingFailed` —
   is itself lease-gated, so a `CodingFailed` session whose lease holder
   died cannot be resumed (no token) and cannot be force-reissued (this
   gate). It can only be sealed with `collab_end { abandon: true }`. The
   alternative is to admit `CodingFailed` here, and that trades a
   recoverable wedge for a silent eviction: the phase writes nothing while
   it waits, so the staleness gate cannot distinguish a holder that died
   from one waiting on a person who has not answered yet. A loud terminal
   seal is the better failure. Do not "fix" this by flipping the arm
   without also giving the phase a liveness signal the gate can read.
5. A staleness read that is not **degraded**: if any of the session's
   activity timestamps is present but unparseable, the call is refused,
   naming the count. An unreadable term coalesces to epoch — maximally idle,
   i.e. dead — so a degraded read is a silent degrade pointing the dangerous
   way, and this path evicts on the strength of it. The asymmetry with gate 4
   is the same one, for the same reason: `collab_end { abandon: true }`
   deliberately proceeds on the identical read (see `activity_degraded` under
   § `collab_status`). Checked after the phase gate and before the staleness
   verdict, so no countdown is ever computed from a number the server could
   not read.
6. A demonstrably dead session: idle past `COLLAB_DEAD_SESSION_SECS` (6
   hours), read *inside* this call's own write transaction so there is no
   window between "is it dead?" and "re-lease it" for the session to go
   live in. Two predicates, depending on whether a token is already
   pending **that this same forced path minted** — see "Repeating the call"
   below. Normally it is the same read `collab_end`'s abandon gate uses. When
   a prior forced reissue minted the pending token, it is that read with
   *this* agent's `pending_handoff_issued_at` removed as well, and nothing
   else — minting stamps that column, so counting it would refuse a caller's
   own rescue with activity the same rescue just wrote.

   Under **both** predicates, and for **both** agents, one term is dropped:
   a `pending_handoff_issued_at` whose row's `pending_handoff_forced_token`
   equals the token pending there, i.e. a forced reissue's own stamp. That
   carve-out is keyed on provenance and never on the agent — a token minted
   through the ordinary generation-authenticated path still counts as
   liveness — and it exists so that a session with **both** leases wedged can
   be recovered one agent at a time. Without it, the first rescue's own stamp
   read as session liveness to the second, and only one of the two leases
   could ever be repaired. It is also what stops one rescue attempt from
   wedging the abandon gate shut; see "Alternative, not a sequence, to
   abandon" below. Note that no caller *identity* is checked anywhere in
   this: `agent` is caller-asserted throughout this protocol, so the
   narrowing turns on what the server stored, not on who is asking.

Gates 3 through 6 are checkable up front, without making the call, via
`collab_status`'s `<agent>_lease.reclaimable` (see § `collab_status` above).
The rest are checkable in other ways, or not at all:

- **Gate 1 (write access)** is a property of the *caller*, not of the session,
  so no session-scoped field can answer it.
- **Gate 2 (the seal)** is deliberately outside `reclaimable`, which declines
  to re-implement `ensure_active`; `ended_at` is on the same `collab_status`
  response, and reading the two together is the documented contract.
- **The unparseable-row refusal** cannot be previewed at all: `collab_status`
  loads the session through the same parsing loader, so a row that would trip
  that refusal fails `collab_status` too, with the same underlying conversion
  error. The remedy is the same either way — `collab_end { abandon: true }`,
  which reads the row without parsing it.

That is two ways the verdict can read `true` beside a refusal; there is one
in the other direction (a pending token on a dead session), and §
`collab_status` names all three. This sentence previously gave a *count* —
"the two ways" — while that section listed four, which is what a count does
the moment a gate is added or closed. Read the list, not the number.

**Forced reissue does not advance the generation.** A forced reissue mints
(or byte-identically reuses) a *pending* token; it never writes
`collab_actor_generations.generation`. It is the successor's **claim** of
that token — the ordinary succession step every handoff has always
required — that advances the generation and evicts the incumbent. So at the
moment a forced reissue runs, a still-live incumbent is still valid: its
generation was never touched, and its writes keep succeeding right up until
a successor claims. A forced reissue is therefore not a new eviction
mechanism layered on top of the lease — it is the existing one made
reachable when the holder cannot mint the token that would trigger it. That
is also why lease recovery is a `force_reissue` flag on `session_handoff`
rather than a separate tool that reset the generation directly: resetting
it outright would evict the incumbent unilaterally, with no successor
guaranteed to take over, which is precisely the anti-resurrection property
issue #91 closed.

A successful forced reissue's response carries `"forced_reissue": true`.
The key is **present only on this path, never `false` on an ordinary
succession response** — a reader that skims for the key's presence, not its
value, still gets the right answer. The call also writes a
`session_handoff.force_reissue` audit row to the WAL, carrying
`session_id`, `agent`, `phase`, `prior_generation`, `last_activity`,
`idle_secs`, `staleness_scope`, and the result (`pending_generation` and
whether the token was freshly minted or `reused`). `staleness_scope` is
`"all_signals"` or `"excluding_own_issued_at"` and names which of the two predicates
above admitted the call, read off the very snapshot the gate evaluated —
`idle_secs` beside it means a different measurement under each, so it
cannot be inferred. `reused: true` alongside `"all_signals"` is the one
combination worth an auditor's attention: a forced call echoed a token it did
not mint, which is only reachable on a session dead by the full predicate. The row is written
**inside the same transaction as the reissue**, so a committed bypass always
has its record and a refused one never leaves a stray. Neither this row nor
the refusal row described next ever carries the token itself: the response is
where a credential is handed over, and `wal_log` is a plain table with none of
that handling.

**Refusals are audited too.** Every refused `force_reissue` writes a
`session_handoff.force_reissue_refused` row carrying `session_id`, `agent`,
and the refusal text — which names the gate that held. Auditing only the
grants could not answer what an audit trail exists for: a process probing
this gate against a session it does not hold, once a minute for a day,
waiting for the incumbent to fall quiet, left nothing behind anywhere, so the
attempt that finally succeeded read as a first attempt. Each attempt is its
own row. Two details follow from what is being recorded:

- The row is written **outside** the transaction, in its own, and its failure
  is warned rather than propagated. Every refusal is an error out of the
  transaction, which rolls back — a row written inside it would roll back
  with the refusal it was recording. And turning a refusal into a *different*
  error because its audit row could not be written would destroy the one
  diagnostic the caller needs.
- The write-access refusal (gate 1) is **operator-log only**, no row: it is
  raised against a caller the server has just decided may not write, and
  answering it with a database write would be this process writing on behalf
  of a request it refused for lack of write access. Such a caller has been
  told nothing about the session — not even whether it exists.

**Repeating the call.** A `force_reissue` call made before any claim, on a
session that already has a token pending, returns the byte-identical token
and does not double-count the handoff metric. The response says which of the
two happened: `reused` is `true` when the call found a token already pending
and echoed it, `false` when it minted one. The field is on **every**
`session_handoff` response, not only forced ones — an ordinary pre-claim retry
reuses too — and it is the fact that distinguishes the two calls, since the
*token* is byte-identical by contract while the response is not. The staleness
gate still runs, and which predicate it runs depends on **who minted the
pending token**:

- **This forced path minted it** — `collab_actor_generations.pending_handoff_forced_token`
  (migration 022) equals the pending token. The gate narrows by exactly one term, *this* agent's
  `pending_handoff_issued_at`. Minting stamps that column, so counting it
  would refuse a caller's own rescue using activity the same rescue just
  wrote. This is the only case the narrowing exists for.
- **Anything else minted it** — an ordinary generation-authenticated
  `session_handoff`, or a row that predates migration 022 — the **full**
  predicate applies, unchanged: this agent's own `pending_handoff_issued_at`
  is not dropped, and the provenance carve-out that applies under every scope
  cannot fire on *this* agent's row either, because it turns on the same
  equality this case has just failed. (It can still fire on the counterpart's
  row, which is a different row and a different rescue.) So the token stays
  private to whoever it was handed to **for as long as the session reads
  live** — and on a session dead by that full predicate it is echoed, which is
  the case "What this guarantees" below is careful about.

**The narrowing is not bound to the rescuer that minted it.** Provenance says
*a* forced call minted the pending token, not *which caller's* — `agent` is
caller-asserted throughout this tool, so there is no identity to check the
narrowing against. In the window between a rescue's mint and its successor's
claim, a **second** trusted-mode process can also call `force_reissue` on the
same wedged `(session, agent)`: it gets the same narrowed predicate, is
admitted, and receives the same token, `reused: true`. This is a race between
two legitimate rescuers, not a takeover — nothing is granted that either
process could not have obtained by calling `force_reissue` independently —
and it costs the loser a restart (`handoff_token already claimed`), not a
lease. `reused` on the response is what lets a rescuer notice it did not
receive an exclusive token, and is worth checking before spawning a
successor on it.

Provenance is written at mint time because it cannot be derived: both paths
write the same `pending_handoff_generation`, the forced path deliberately
leaves the active `generation` alone, and neither writes
`collab_sessions.updated_at`. It is cleared by a claim, so it never outlives
the token it describes, and an ordinary mint clears it too, so one rescue
cannot leave a lease permanently on the narrower gate. The reuse path writes
nothing at all — so a forced call that merely *echoes* a normally-minted
token cannot relabel it as forced.

This is a security boundary, not a convenience. An earlier design *skipped*
the gate outright whenever a token was pending, which made the pending token
reachable by anyone: a third process could wait for a live incumbent's
ordinary mint→claim window (which `collab_status` advertises un-gated as
`handoff_pending: true`), call `force_reissue`, receive the incumbent's token
verbatim, and claim it — while the intended successor saw only
`handoff_token already claimed`.

**What this guarantees, stated as narrowly as it is true.** A pending token
minted by an ordinary `session_handoff` is never echoed to a `force_reissue`
caller **while the full predicate says the session is live**. That is the
whole guarantee, and the qualifier is not a caveat on it — it *is* it.

On a session the full predicate reads as **dead**, a forced call is admitted
and does echo a normally-minted pending token, `reused: true` alongside
`staleness_scope: "all_signals"`. That is intended: the token's holder has
been silent for six hours across every signal the protocol has, which is the
same evidence the whole feature acts on. An earlier version of this paragraph
opened "a pending token is handed to a `force_reissue` caller only when the
forced path itself minted it", which is a stronger claim than the code makes
and one its own next sentence withdrew.

What provenance buys is that the guarantee holds **however long the session
has been quiet** — it is a stored fact rather than an inference from timing,
so a live incumbent's in-flight token is protected by the liveness of its
session and not by how recently it was minted. Everything the full predicate
weighs still counts on both paths except the rescue machinery's own stamps,
and each exclusion that is *not* made was a reproduced takeover before it was
ruled out:

- **The three agent-driven signals** (`collab_sessions.updated_at`, the
  checkpoint, `messages`) — these answer "is anyone working on this session".
- **`pending_handoff_claimed_at`, for either agent.** A forced reissue sets
  this column to `NULL`, so a caller's own retry can never stamp it —
  excluding it would protect nothing while discarding a claim, which is a
  live process taking the lease.
- **The other agent's lease, except a rescue stamp.** The lease is per
  `(session, agent)`; the counterpart's *normally minted* issue time, and its
  claim in every case, are somebody else's liveness and always count. The one
  exception is provenance-keyed, never agent-keyed: a `pending_handoff_issued_at`
  is dropped where that row's `pending_handoff_forced_token` names the token
  pending there, because a forced reissue is rescue machinery for either agent
  rather than session work. That carve-out is not this predicate's — it applies
  under the abandon gate's full read too — and without it a session with
  **both** leases wedged could only ever have one repaired: the first rescue's
  own stamp read as liveness to the second, which is the #298 wedge displaced
  onto the counterpart rather than cleared.

Unknown provenance fails **closed**: `pending_handoff_forced_token` defaults
to NULL, so every pre-022 row, and any row written by a path that does not set
it, takes the strict predicate. The permissive answer is never the default —
the same reason the phase gate is an exhaustive `match` rather than a
`matches!`.

Provenance stores the **token value**, not a boolean, and that is what makes it
survive a mixed-binary rollout — two `ironmem` processes on one database, one a
build behind. An older process still runs SQL that never mentions the column, so
it can clear a token without clearing provenance and then mint a new one without
setting it. A boolean would leave that freshly minted, normally-authenticated
token sitting under a stale "forced" mark. Storing the token makes the record
self-enforcing: the stored value names the *rescue's* token, the pending token is
the incumbent's, they are unequal, and unequal reads as not forced. The same
property covers hand-repaired rows and any future writer that forgets.

**Alternative, not a sequence, to abandon.** `force_reissue` re-leases a
dead session so a fresh process can continue it; `collab_end { abandon:
true }` ends a dead session permanently. These are alternatives, not
sequential steps, and the claim holds in both directions:

- **Abandon then force: impossible, by design.** An abandoned session is
  sealed (see "The `collab_end` abandon contract" above), and `ensure_active`
  refuses `force_reissue` on it the same way it refuses every other mutating
  call, with the same "has ended" message. Once a session is abandoned it can
  never be re-leased.
- **Force then abandon: available immediately.** A forced reissue stamps
  `pending_handoff_issued_at`, and the abandon gate counts lease writes as
  activity — so until #298's provenance carve-out, one rescue attempt made
  its own session read live and blocked `collab_end { abandon: true }` for a
  further six hours. That is the remedy an operator reaches for *precisely*
  when the rescue did not take (the token was minted, and no successor ever
  claimed it), so the two were only nominally alternatives. The gate now
  drops a `pending_handoff_issued_at` whose stored provenance names the token
  pending there, for either agent, so a session that was abandonable before
  the forced reissue stays abandonable after it. Everything else still
  counts: if a successor *claimed* the token, the claim is activity and
  abandon refuses — correctly, because someone took the lease.

  **What this costs, stated plainly.** The mint→claim window on a rescue is
  no longer protected by the abandon gate: between the forced reissue and
  the successor's claim, a concurrent `collab_end { abandon: true }` can
  seal the session and the claim that follows is refused. That window is
  seconds to minutes and requires a second party to independently decide to
  abandon a session that has already been silent for six hours, with a
  written reason. The alternative was worse and unbounded: the terminal
  remedy locked out for six hours in exactly the case it is for — a token
  minted, and no successor ever claiming it. A mint is not work; only a
  claim is, and a claim is still counted.

**Checkpoint lines.** The block carries `checkpoint` (`present` only for a
verified `collab_checkpoints` row), `checkpoint.status`, `.task_id`,
`.completed_task_ids`, `.next_task_id`, `.head_sha`, `.gates_result`,
`.attested_by`, `.acknowledged_divergence`, and `.attestation_check` (what the
server established about that range, spelled out with what it means for what
the reader may conclude — see "Operator-attested checkpoint backfill"), plus the
live-HEAD comparison:

- `checkpoint.head_check` — `matches`, `diverged`, or `unverified`. **Three
  values, never two.** `unverified` means git could not be read at all
  (missing from `PATH`, unreadable repo, not a repo), which is exactly where a
  checkpoint is most likely to be stale; reporting it as `matches` would
  present an unverified claim as verified. The JSON surfaces (`collab_status`,
  `collab_resume`, `collab_checkpoint`) state the same answer under the same
  name but in **different words**: `head_check` (`"checked"` | `"unreadable"`)
  plus a separate `diverged` (`true` | `false` | `null`). They have a JSON
  `null` to spend on "the check did not run" and this block does not, so the
  three states are folded into one word here. Do not carry a spelling learned
  on one surface to the other. When there is no checkpoint row to compare, this
  key renders as an em-dash, like every other row-derived `checkpoint.*` key
  (`checkpoint` and `checkpoint.legacy_drawer` say `none` instead — they
  answer an existence question, which always has an answer).
- `checkpoint.repo_head_sha` — the HEAD actually read, so a successor filing a
  corrected checkpoint need not shell out to git itself.
- `checkpoint.divergence` — the full `checkpoint_drift:` diagnostic when the
  two disagree, naming both SHAs and what the checkpoint claims.
- `checkpoint.head_check_error` — why the check could not run; carries the
  reason when `head_check` is `unverified`, an em-dash otherwise. The key
  itself is always emitted, like every key in this block.
- `checkpoint.error` — why the stored row could not be read; carries the
  validation message when `checkpoint` is `unreadable`, an em-dash otherwise.
  Always emitted too.

`checkpoint` itself is three-valued, and the third value is the point: a row
that exists but fails `validate()` renders as `unreadable`, never as `none`.
Reporting a poisoned row as "no checkpoint" would tell a successor the session
has no progress to reconcile, which is the one thing it must not conclude. The
block degrades to `unreadable` rather than failing the whole tool, because a
handoff block is a diagnostic and a diagnostic that refuses to render is worth
less than one that names what it could not read.

Every key is emitted on every call, unset ones as an em-dash, so the key set
is fixed. "Unset" includes a value that is only whitespace: it flattens to
nothing and renders as the em-dash, so a successor never sees a third spelling
of "no value". The block remains timestamp-free: the row's `updated_at` is
exposed through `collab_status` and `collab_resume` instead, `head_check` being a
better staleness signal than a clock in any case.

**The block is unforgeable.** Every `key: value` line is written through one
renderer that collapses its value onto a single line — the opening and closing
fence lines are the only writes that are not, and they carry no value — so no
field can inject additional `key: value` lines. This matters because several rendered values are
agent-supplied free text — `coding_failure` and its `pending_failure` clone
arrive from a `failure_report` and are *expected* to be multi-line — and a
successor routes off this block. Long values therefore appear with internal
newlines and runs of whitespace collapsed to single spaces; nothing is
truncated.

**The legacy checkpoint drawer.** Before issue #273 this block was rendered
from the `collab-checkpoint:<session_id>` drawer — the artifact the incident
turned on, where a frozen drawer was presented to a successor as current
progress. That drawer's *contents* are no longer rendered anywhere in the
block. Its existence is reported on its own line, `checkpoint.legacy_drawer`,
described as unverified and naming the `get_drawer` call that reads it. It
records no `head_sha`, so nothing can check it against git; showing its values
beside a verified row's would be exactly the conflation that caused the
incident. A successor can still find the legacy record, and can never mistake
it for a verified one.

**Recovery-state lines.** The block mirrors the `collab_status` recovery
fields — `pending_failure`, `failed_from_phase`, `recovery_phase`,
`recovery_owner`, `recovery_origin_owner`, `recovery_attempts`, and
`total_recovery_attempts` — so a successor can route an interrupted recovery
turn, and judge how much recovery the session has already burned, from the
block alone. The two counters render as plain integers (`0` on legacy rows
whose columns are `NULL`); the four `Option` fields render an em-dash
placeholder when unset, like every other unset field in the block.

**Generation lease.** Each `(session_id, agent)` pair tracks an `active
generation` and a `pending_handoff_generation`. `session_handoff` issues (or
byte-identically reuses) a one-time `handoff_token` and sets
`pending_handoff_generation = active_generation + 1` **without** advancing
the active generation. A successor presents the `handoff_token` on its first
actor-bearing mutating/binding collab call (`collab_send`, `collab_recv`,
`collab_ack`, `collab_approve`, `collab_set_implementer`, `collab_set_pilot`,
`collab_register_caps`, `collab_wait_my_turn`, `collab_end`, `collab_resume`, or
`session_handoff` itself) to **claim** — the claim advances the active
generation, making the predecessor process **inert**.

**Two exceptions to "the first call claims."** `collab_end`'s `abandon: true`
arm deliberately skips `ensure_actor_generation_current` entirely (see "The
`collab_end` abandon contract" above) — a supplied `handoff_token` there is
accepted and ignored, never claimed. And plain `collab_end` on an
already-ended session returns before reaching the claim (see "The no-op is
now literal" above), so a token supplied there is also left unspent. A
successor whose *first* mutating call happens to be either of these does not
advance the lease and stays on generation 0 (or whatever it was cached at)
until a later call actually claims.

**Inertness.** A process whose cached active generation is behind the DB is
rejected from all mutating/binding calls listed above. Pure reads
(`collab_status`, `collab_get_caps`) remain available to a stale
predecessor.

**Token placement.** The `handoff_token` travels at the top level of the
response, NOT inside the fenced block. The successor needs both: the block
(context) and the top-level token (claim credential). Never embed the token
inside the `handoff_block`.

**gen > 0 tokenless rejection.** Once any handoff has been claimed (active
generation > 0), a fresh process with no cached generation and no token is
rejected — it must present a `session_handoff` token. Tokenless first-touch
is permitted only at generation 0 (a session that has never been handed off).

**Claiming for Codex.** The Codex shim presents no token — a dispatched
`codex exec` is `join <session_id>` and nothing else — so a token minted for
the Codex lease (a `force_reissue`, typically) is claimed by the Claude
dispatcher on Codex's behalf, through the daemon both harnesses share
(`serve --connect <socket>`), by presenting it on
`collab_wait_my_turn { session_id, agent: "codex", timeout_secs: 0, handoff_token }`.
The daemon then holds the Codex generation, and the next `codex exec` through
it is admitted tokenless; `codex_lease.tokenless_admitted` is the read that
says so (#299). `agent` is caller-asserted throughout this protocol, so this
is not a bypass of anything — it is the same claim a Codex process would make
if it could carry the token.

"The daemon both harnesses share" is a precondition the dispatcher has to
know it meets, because nothing in `collab_status` identifies the answering
process. It holds under the wiring `ironmem claude` / `ironmem codex` and
the Quickstart installer write — `serve --connect <same socket>` in both
harnesses' MCP entries — and `ironmem doctor` reports each harness as wired
with the shared-daemon proxy command or with legacy bare `serve`. The
checked-in `.claude-plugin` / `.codex-plugin` manifests register bare
`serve` (one in-process server per client), and `IRONMEM_NO_DAEMON=1` or
`--no-autospawn` silently fall back to the same; under any of those a claim
made from the Claude side lands in a cache the `codex exec` never connects
to, and `tokenless_admitted: true` from Claude's server is not Codex's
verdict. The claim call also has preconditions of its own: the token branch
requires `IRONMEM_MCP_MODE=trusted`, `timeout_secs: 0` is a one-second poll
(the timeout clamps to at least 1), and the wait first runs the repo/branch
metrics-scope check every wait does, so it is refused while that daemon
holds a *different* live session bound to the same repository and branch.

**collab_ack actor resolution.** `collab_ack` has no `agent` parameter; it
resolves the actor from the target message's `receiver` field before
applying the generation guard.

**Self-guard.** `session_handoff` is itself generation-guarded: on its
normal path, a stale or tokenless gen > 0 caller cannot mint a new token
after a successor has claimed. `force_reissue: true` (see "Forced reissue"
above) is the one documented way past that guard, and it does not reopen
resurrection: a forced call mints a token but never advances the
generation, so it evicts nobody by itself — a still-live incumbent (if any)
keeps working exactly as before the call. Eviction still only ever happens
at the successor's **claim**, which performs the same single ordinary
eviction the lease has always performed, whether the token it claims was
minted normally or by a forced reissue. Resurrection stays closed because
that claim step is unchanged; `force_reissue` only adds a second way to
reach it when the normal minting path is dead.

**collab_status additions.** `collab_status` now returns `claude_generation`,
`codex_generation`, `claude_handoff_pending`, and `codex_handoff_pending`
(boolean). The token value itself is never exposed through `collab_status`.

### Context-occupancy handoff

The UserPromptSubmit hook injects a one-line notice when context occupancy
crosses a threshold (default 60% warn / 80% handoff, overridable via
`IRONMEM_CONTEXT_WARN_PCT` / `IRONMEM_CONTEXT_HANDOFF_PCT`).

**Automated successor path (autonomous/collab phases):**

> **Never spawn an unattended successor into the planning gate.** The
> exclusion is **every v1 planning phase**, not just the gate's own: if `phase`
> is `PlanParallelDrafts`, `PlanSynthesisPending`, `PlanCodexReviewPending`,
> `PlanClaudeFinalizePending`, or `PlanLocked` with no `task_list` sent, use
> the **Interactive phases** flow below instead. **Reason the list is this
> wide, so it cannot be narrowed without confronting it:** blind drafts,
> synthesis, the copilot's single review and the autonomous finalize turn run
> end to end with **no human checkpoint anywhere between them and the gate** —
> the dispatcher-owned gate at `PlanLocked` (see § Approval gates are
> reference-only, and `.claude-plugin/commands/collab.md` § v3 Bridge, step 0)
> is the only one left in v1 — so a successor spawned at *any* v1 planning
> phase drives straight through finalize into it. Dropping a phase from this
> list is only safe if some other human checkpoint sits ahead of the gate on
> that phase's path, and there is none. The whole reason the gate is the
> dispatcher's is that a one-shot process cannot prompt a human, and
> `claude -p` is exactly such a process: the successor would arrive at the gate,
> find no human to ask, and either stall forever or self-approve the only human
> checkpoint in the protocol. The cron fallback below re-fires every minute, so
> a self-approving successor is not a one-off. Mint the token, report
> `join collab <sid>` to the user, and stop — a session parked at the gate
> waiting for a human is the correct outcome, not a failure.

1. On a `>= 80%` (Handoff) notice, the active agent calls
   `session_handoff(session_id, agent)` and captures the **top-level**
   `handoff_token` and `handoff_block` from the response (the token is NOT
   inside the fenced block).
2. The `task_outcomes.handoffs` counter is incremented automatically inside
   `handle_session_handoff` (via `increment_task_handoffs(session_id)` called
   only when a **fresh** token is issued, gated on `!issued.reused`; reusing an
   existing token does NOT increment it). The count reflects handoff
   **intent** at fresh-issue time, not successor claim.
3. Spawn the successor via background Bash, using the same background-Bash
   dispatch pattern documented for Codex (see "Background `codex exec`
   dispatch"); for a `claude -p` successor the command is `claude -p`, not
   `codex exec`:
   ```
   claude -p "join ironmem collab <sid> with token <handoff_token>"
   ```
   with `run_in_background: true`. The successor's first mutating call
   presents the token and claims the lease.
4. The predecessor ends its turn. Once the successor claims the lease (gen+1),
   the predecessor's next mutating call is rejected with "stale collab
   generation" (stale-gen rejection, enforced by
   `ensure_actor_generation_current`). **No process coordination is required —
   the generation lease is the single writer.**

**Cron fallback (where a spawned child cannot outlive its parent):**

When the runtime cannot keep a spawned child alive after the parent exits,
use a one-time local cron entry as a fallback:

```sh
# Add a one-shot entry (runs at the next minute; self-deletes only on success).
# Replace <sid> and <token> with the values from session_handoff.
(crontab -l 2>/dev/null; echo "* * * * * claude -p \"join ironmem collab <sid> with token <token>\" && crontab -l | grep -v 'join ironmem collab <sid>' | crontab -") | crontab -
```

This is a **best-effort fallback only**: local-only, never committed to the
repo. The `&&` means it self-deletes only after the first *successful* join; a
failing join leaves the entry in place, so it re-fires every minute until the
join succeeds or the entry is removed manually.

> **Safety:** `<sid>` and `<token>` must contain only `[A-Za-z0-9_-]`.
> ironmem-issued session IDs are already sanitized to that set, so they are
> shell-safe inside this `crontab` pipeline. Never substitute a raw value from
> an untrusted source — shell metacharacters (`` ` ``, `$(...)`) would execute
> on the host. If in doubt, assign on a separate line and single-quote:
> `SID='...'; TOKEN='...'`.

**Interactive phases (manual flow):**

When the context occupancy notice appears in an interactive session, the user
manually handles the handoff:
1. Note the `session_id` in the notice (the Handoff notice includes
   `join collab <sid>` for easy copy).
2. Call `session_handoff(session_id, agent)` to mint the token (or ask the
   agent to call it).
3. Run `/clear` to reset context.
4. Rejoin with `join collab <sid>` (or `join collab <sid> with token <token>`
   if the token was captured).

**Permission allowlist for unattended successor operation:**

An unattended `claude -p` successor needs at minimum:
- `mcp__ironmem__collab_send` — send phase messages
- `mcp__ironmem__collab_recv` — receive phase messages
- `mcp__ironmem__collab_ack` — acknowledge messages
- `mcp__ironmem__collab_approve` — approve plans/reviews
- `mcp__ironmem__collab_set_implementer` — set implementer
- `mcp__ironmem__collab_register_caps` — register capabilities
- `mcp__ironmem__collab_wait_my_turn` — wait for turn
- `mcp__ironmem__collab_end` — end session. **This one grant now also confers
  the irreversible `abandon: true` arm**, and MCP permissions are per tool
  name, not per argument — there is no way to express "allow a plain end, deny
  an abandon" in `.claude/settings.json`. A plain end is valid only in four
  phases, is lease-gated, and is owner-gated at `PlanClaudeFinalizePending`;
  the abandon arm bypasses the lease and the phase allowlist and can seal a
  six-hour-idle session from *any* phase, including the two human-gated ones
  that can sit live and silent while a person is simply away (see "The
  `collab_end` abandon contract"). An existing deployment gains that capability
  on upgrade without re-consenting, so re-review this grant rather than
  inheriting it: a successor that hits a duplicate-session refusal will find
  the abandon recipe printed in the refusal itself and needs no further
  permission to follow it.
- `mcp__ironmem__collab_resume` — resume a tooling-class `CodingFailed` session
- `mcp__ironmem__session_handoff` — re-handoff if needed
- `mcp__ironmem__collab_status` — read session state
- `mcp__ironmem__collab_checkpoint` — file batch progress. **Required, not
  optional**, for any successor that may own `CodeImplementPending`:
  `implementation_done` is refused without a checkpoint at the reported head
  (see "Implementation checkpoints"), and filing one is also the only remedy
  for `collab_resume`'s `checkpoint_drift:` refusal. A successor without this
  permission is dead-ended — it can neither advance the phase nor repair the
  ledger, and both refusals name a tool it is not allowed to call.
- `Bash(claude -p "join ironmem collab *":*)` — re-spawn a further successor if
  needed. Scope the wildcard to the known join-command form; avoid the broader
  `Bash(claude -p:*)`, which would let the successor spawn arbitrarily-prompted
  sub-agents.
- Git bash operations (`Bash(git commit:*)`, `Bash(git push:*)`, etc.) as
  needed for the implementation tasks the successor will perform.

`mcp__ironmem__collab_set_pilot` is deliberately **not** on this list: the
successor is spawned as `join ironmem collab <sid> with token <token>`, which
carries no `--pilot`, and `join` calls `collab_set_pilot` only for a `--pilot`
that was actually given. No successor path reaches it — and the server admits
the call only in `PlanParallelDrafts` before either draft lands, which the
guard above already routes to the manual flow.

Operators should configure these in `.claude/settings.json` under
`permissions.allow` before running unattended.

## Payload Formats

### Draft / Canonical / Final

Plain text. Recommended structure:

```text
Goal
- ...

Constraints
- ...

Plan
1. ...
2. ...

Risks
- ...
```

### Review

JSON:

```json
{
  "verdict": "approve_with_minor_edits",
  "notes": ["prefer X over Y", "add rollback step"]
}
```

### Final (JSON envelope)

```json
{ "plan": "final merged plan text" }
```

### v3 coding topic payloads

Every v3 `collab_send` content is JSON. The server parses strictly — missing
or empty required fields reject with a validation error. `head_sha` appears
on every coding message so the server can record branch progress and either
agent can detect drift.

The `implementation_done` payload carries **only** `head_sha`. There is no
`verdict`, `notes`, `comment`, or `subagent_report` field — the copilot reads
the diff and the approved task markdown in the repo at the
global review stage and forms its own judgment. This is the rule that prevents the
orchestrator from steering the reviewer's conclusion.

| Topic | Sender | Payload | Notes |
|---|---|---|---|
| `task_list` | `pilot` | `{"plan_hash","base_sha","head_sha","plan_file_path"?,"execution_mode"?,"tasks":[{"id","title","timebox_minutes","acceptance":[...]}]}` | `plan_hash` must equal `final_plan_hash`; `head_sha` must be a git object name (7–64 hex characters), because it becomes the session's `last_head_sha` and every later head in the session is checked for descent from it — a revision expression such as `HEAD` is refused here rather than stored; `tasks` must contain **1–15** strictly ordered entries; ids must be exactly **1..=N**, not merely increasing, so that the task *count* and the id set are the same fact for every consumer that treats one as the other; the `implementation_done` checkpoint gate reads the ids the stored list declares (which is what makes it correct on a session stored before this rule), and a gap or a non-1-based id anywhere else would make the batch either permanently unfinishable or falsely reportable as complete; each task requires `timebox_minutes <= 20` and ≥1 `acceptance` entry. A 16+ task issue must be split into child issues before this message is sent. Optional `plan_file_path` (repo-relative; no leading `/`; no `..` segments) points at the approved task markdown driving subagent execution. Optional `execution_mode` — see below. |
| `implementation_done` | `claude` or `codex` (per session `implementer`) | `{"head_sha"}` | In `CodeImplementPending` only. Fired once after the subagent batch completes and gates pass. Carries only `head_sha` — no prose, no subagent notes. **Gated on checkpoint proof**: refused with a `checkpoint_drift:` message unless the session's stored checkpoint exists, records this exact `head_sha`, is `batch_complete` covering every task in the accepted task list, and carries a green gate proof at that same sha. A refusal leaves the session in `CodeImplementPending` with nothing written. |
| `review_fix_global` | `copilot` (or the counterpart agent as recovery owner under the delegated-completion override) | `{"head_sha"}` | In `CodeReviewFixGlobalPending` only. The copilot ran `/pr-review-toolkit:review-pr` on the raw post-implementation diff (no pre-clean by the pilot), used parallel fix subagents for confirmed partitionable findings, merged/cherry-picked the resulting fixes, and pushed the branch-level fix commit(s). |
| `review_local` | `pilot` (or the counterpart agent as recovery owner under the delegated-completion override) | `{"head_sha"}` | In `CodeReviewLocalPending` only. The pilot ran full or reduced audit of the copilot's `review_fix_global` commits + caught issues both agents missed, used parallel fix subagents for confirmed partitionable findings, merged/cherry-picked the resulting fixes, and pushed. |
| `final_review` | `pilot` (or the recovery owner under the delegated-completion override) | `{"head_sha","pr_url"}` | In `CodeReviewFinalPending` only. In normal flow the Claude submit worker opens the PR under the turn owner's identity; a Codex recovery owner opens it directly. The event carries the URL and advances directly to `CodingComplete`. `pr_url` must start with `https://` and be ≤2048 chars. |
| `failure_report` | current owner; off-turn `branch_drift:` may come from either agent; off-turn `checkpoint_drift:` may come from either agent but only in `CodeImplementPending`; off-turn `codex_dispatch_failed:` may come only from Claude against a Codex-owned turn | `{"coding_failure":"<reason>"}` | Valid in any coding-active phase. Classifies **Tooling** (seven recoverable prefixes, stays in-phase, `current_owner` flips) or **Terminal** (everything else — including `branch_drift:` — transitions to `CodingFailed`) — see "Failure + terminal" above. |

| `orphan_recovered` | current owner | `{"phase","recovered_sha","detail"}` | Valid in any phase. **Non-advancing**: the server records it and returns before building an event, so `phase`, `current_owner`, `recovery_attempts` and `total_recovery_attempts` are all unchanged. Sent *in addition to* the turn's normal completion event, never instead of it. Deliberately not a `failure_report`: a Tooling failure parks the phase, hands the turn over and spends a recovery attempt against a ceiling of 2 — but the sender here succeeded, having preserved work a previous turn left behind. The row is self-addressed with `status='recorded'` so it never appears in either agent's `collab_recv` inbox. `collab_status` reports the count as `orphans_recovered`. |

The `Sender` column above names the agent that owns the phase in the normal
flow. While a recovery is in flight, the delegated-completion override
accepts the **recovery owner** — the counterpart agent — sending that same
completion event in the original owner's place; see "Reporter and
recovery-owner protocol" under "Failure + terminal" above.

### `task_list` — `execution_mode` field

The optional `execution_mode` string field on the `task_list` payload selects
the implementation strategy for the batch phase. It is validated at send time
and exposed as a top-level `execution_mode` field in `collab_status` so both
agents can read it without re-parsing the canonicalized `task_list` JSON.

| Value | Behaviour |
|---|---|
| *(omitted)* | Default: subagent-driven. The implementer agent invokes `iron-build` (one subagent per task). |
| `"mechanical_direct"` | Single-task verbatim plan. The implementer applies the plan's bash/code blocks directly without invoking `iron-build`. **Currently honored by the Codex implementer only** — Claude's implement worker does not read `execution_mode` and always invokes `iron-build`. The field is cross-harness by design, so closing this gap means teaching Claude's implement worker to read `execution_mode` too, not dropping the field for Claude: both implementers honoring it is the intended end state. |

**Validation rules (server-enforced):**

- Unknown values are rejected immediately with a clear error message listing
  the allowed set. A typo therefore fails at submit time rather than silently
  falling through to the default.
- `"subagent_driven"` is intentionally NOT an allowed value — callers omit
  the field entirely to select the default path. Sending it explicitly is a
  validation error.
- The field is preserved verbatim in the canonicalized `task_list` JSON
  stored on the session, so it survives the round-trip back through
  `collab_status.execution_mode`.

**Eligibility criteria for `"mechanical_direct"` (Claude-side detection).** Set
this mode when ALL four conditions hold — but note the value table above: the
field is a no-op whenever `implementer == "claude"` (the default), because
only the Codex implementer reads it today. Setting it is still correct; it
just does not change Claude-side behaviour yet.

1. The approved task markdown produced exactly one task (`### Task 1` only).
2. The task's `Files:` block lists one or zero files to create or modify.
3. The task's steps include at least one verbatim ` ```bash ` or language code
   block meant to be applied as-is (not pseudocode or illustrative snippets).
4. No step contains language like "decide", "choose between", or other
   design-judgment cues.

When conditions are not met, omit the field — the server treats absence as the
default subagent-driven path.

### Phase → Topic Acceptance

The server dispatches strictly on the current phase. Each topic maps to
exactly one event variant — there is no phase overloading.

| Phase | Accepted topic(s) | Notes |
|---|---|---|
| `PlanParallelDrafts` | `draft` | v1 planning |
| `PlanSynthesisPending` | `canonical` | v1 planning |
| `PlanCodexReviewPending` | `review` | v1 — the copilot's review of canonical |
| `PlanClaudeFinalizePending` | `final` | v1 — the pilot finalizes and sends autonomously; the dispatcher's gate is one phase later, at `PlanLocked` |
| `PlanLocked` | `task_list` | v1 → v3 hand-off, gated by the dispatcher's planning approval gate (see `.claude-plugin/commands/collab.md` § v3 Bridge, step 0) |
| `CodeImplementPending` | `implementation_done`, `failure_report` | v3 — single implementer turn after subagent batch |
| `CodeReviewFixGlobalPending` | `review_fix_global`, `failure_report` | v3 — the copilot runs `/pr-review-toolkit:review-pr` on the raw post-implementation diff, then fans confirmed fixes out to subagents |
| `CodeReviewLocalPending` | `review_local`, `failure_report` | v3 — the pilot audits the copilot's commits, then fans confirmed fixes out to subagents |
| `CodeReviewFinalPending` | `final_review`, `failure_report` | v3 — the pilot owns the final-review sender identity; the Claude submit worker opens the PR normally, while a recovery owner opens it directly |
| `CodingComplete` / `CodingFailed` | *(none — terminal; only `collab_end` accepted)* | |

`failure_report` is accepted from the current owner in any coding-active
phase. `branch_drift:` with real detail is also accepted off-turn from either
agent; `checkpoint_drift:` with real detail is accepted off-turn from either
agent but only in `CodeImplementPending`; `codex_dispatch_failed:` with real
detail is accepted off-turn only from Claude against a Codex-owned turn. A **Terminal**-classified report
transitions the session to `CodingFailed`; a **Tooling**-classified report
(one of the seven recoverable prefixes, with detail — see "Failure + terminal"
above) instead keeps the session in its current phase and hands recovery to
the counterpart of the interrupted turn owner. All other topics are gated by
the owner recorded in the phase table above.

`collab_resume` is a separate MCP tool, not a `collab_send` topic, so it is
out of scope for this table — but it is the one way back into a coding
phase from `CodingFailed`, when the stored failure classifies `Tooling` and
`failed_from_phase` was recorded. See "Failure + terminal" above.

## Harness-Side Responsibilities

The server validates transitions, persists hashes, and routes messages.
Most shell-level action — cargo, gh, pr-review-toolkit — is the **agent harness's**
responsibility. The protocol relies on the harness doing these things
before each coding-active `collab_send`:

- **`base_sha` / `head_sha` tracking.** The harness records `base_sha` at
  `task_list` send time (the commit the branch forked from) and the current
  `head_sha` on every subsequent send. Before acting on an incoming turn,
  the harness reads `last_head_sha` from `collab_status` and runs
  `git cat-file -e <sha>^{commit}` to verify the commit is present; if not,
  it sends `failure_report` with `coding_failure: "branch_drift: ..."`.
- **Pre-send harness fast-path.** Before running `git fetch`, `git checkout`,
  and `git reset --hard` to sync the working tree to `last_head_sha`, the
  harness first checks: is `git rev-parse HEAD` already equal to
  `last_head_sha`, is the current branch already the session branch, AND is
  `git status --porcelain` empty? When all three hold, steps 3 (`git fetch`)
  and 5 (`git checkout` + `git reset --hard`) are skipped entirely. The
  `git cat-file -e` sanity check (step 4) still runs because the commit is
  already local. This avoids a network round-trip and a working-tree reset on
  the common case where the agent is already at the right SHA — for example,
  entering the batch-impl turn immediately after `task_list` is sent.
  Cleanliness is a condition of the fast path and not only of the reset:
  "HEAD at `last_head_sha`, branch correct, tree dirty" is precisely the state
  an in-container OOM leaves behind, and a two-condition fast path skips the
  reset — destroying nothing — only to build the next turn on top of the dead
  turn's unrecovered work. A dirty tree here takes the preservation path
  below.
- **Recovery turns preserve the diff.** If `pending_failure` is non-null and
  the current harness owns the session, it is recovering an interrupted turn.
  It must inspect the existing worktree and run that phase's gates before
  fetching, checking out, or resetting; ordinary pre-send synchronization may
  discard the reporter's uncommitted recovery diff. It then commits/pushes and
  sends the interrupted phase's normal completion event.
- **A clean worktree is an unconditional precondition of the reset.**
  Preservation must never be gated on `pending_failure` alone. A turn that
  dies hard — OOM, container kill, sandbox teardown — never sends a
  `failure_report`, so `pending_failure` stays null and the next dispatch
  correctly self-classifies as a *normal* turn. Immediately before
  `git reset --hard`, the harness must therefore require
  `git status --porcelain` to be empty regardless of `pending_failure`. A
  dirty worktree at that point is evidence of an unreported death, not of an
  empty turn: do not reset, and take the preservation path above instead.
  Without this, a normal turn destroys the only copy of the dead turn's
  uncommitted work with nothing downstream registering the loss.
  `scripts/check_collab_turn_templates.py` enforces this structurally
  (`check_reset_guards`) on every prompt that orders a reset.
- **Cleanliness also means "no unpushed commits."** `--porcelain` reports the
  working tree and the index; it is silent about work that was committed but
  never pushed, and `git reset --hard <last_head_sha>` discards those commits
  just as completely. Since `iron-build` commits per task, a turn killed
  partway through is likelier to leave committed work than unstaged work. The
  harness must therefore require `git rev-list <last_head_sha>..HEAD` to be
  empty alongside the porcelain check, and treat either one failing as the
  same unreported death.
- **The reset needs a checkout in front of it.** `git fetch` plus
  `git reset --hard` never moves the checkout, so a turn that inherits
  whatever branch its predecessor left behind resets *that* branch to the
  session head and pushes from it. Every phase that orders a reset also
  commits and pushes, so every one of them must check out the session branch
  first.
- **A recovery owner reviews the range it is about to send.** The review
  turns audit `base_sha..last_head_sha` as read from `collab_status`, but
  their completion event carries the *current* head. A recovery owner commits
  what it recovered, so its head moves past the recorded `last_head_sha` —
  and reviewing the recorded range while sending a head beyond it promotes
  those commits to session head with nobody having read them. After
  recovering, the review range head is the post-recovery `HEAD`.
- **Subagent orchestration** during `CodeImplementPending`. The pilot's
  finalize turn produces the approved task markdown, the dispatcher gates it
  at `PlanLocked`, and the bridge publishes it via `task_list`. The selected
  `implementer` then runs `iron-build` to dispatch fresh subagents per task. Each
  subagent runs TDD and commits on the branch. Per-subagent failures pause
  for triage; an unrecoverable failure surfaces as `failure_report` with
  `coding_failure: "subagent_failure: ..."`.
- **Implementation checkpoints** during `CodeImplementPending`. The
  implementer writes a `collab_checkpoints` row via the `collab_checkpoint`
  MCP tool before each task starts, after each task completes, on blocked
  failures, and after final gates pass. Each write replaces the session's
  one current checkpoint row while preserving cumulative
  `completed_task_ids`. On a fresh join at `CodeImplementPending`, the
  implementer reads that current checkpoint from `collab_status`'s
  `checkpoint` block, confirms it agrees with live HEAD, and resumes from
  the first unfinished task instead of relying on transcript context.
- **Local gates** before Claude-owned code-changing turns
  (`implementation_done` in Claude-implementer mode, and `review_local` when
  Claude is the pilot): `cargo fmt --check`, `cargo clippy -D warnings`,
  `cargo test --workspace`. In Codex-implementer mode, Codex runs its own
  gates before sending `implementation_done`; likewise under `pilot ==
  "codex"` Codex runs its own gates before sending `review_local`. Any failure
  surfaces as `failure_report`; don't hide it.
- **Pushed-head proof** during `final_review`: the final-review compose worker
  does not re-run gates. It verifies a clean worktree, `HEAD == last_head_sha`,
  and local HEAD equal to the pushed upstream/origin branch head. If that proof
  fails, the worker blocks for branch-drift triage instead of burning another
  full gate run. The successful push from `review_local` is the gate evidence
  for this exact HEAD.
- **Review + fix tooling** during the copilot's `review_fix_global` (Codex
  under the default `pilot == "claude"`, Claude under `pilot == "codex"`):
  `/pr-review-toolkit:review-pr` runs as the final branch review pass over the
  compact `ironmem review-diff --repo <repo_path> --base <base_sha> --head
  <last_head_sha>` artifact alongside the approved task markdown
  when available. The copilot injects that artifact only on success; an error,
  feature-off build, or nonbeneficial artifact uses the exact raw fallback
  `git diff <base_sha>..<last_head_sha>`. On artifact success it does not retain
  or inject the complete raw diff. The artifact index supports focused source
  reads with `--expand-file <path> --hunk <ordinal>`; reviewers still inspect
  changed source and callers independently. Build this optional path with
  `cargo build --features headroom-compression`. The collab `base_sha` and
  `last_head_sha` define the review target; the copilot must not let the toolkit
  silently substitute a different base branch. The copilot treats the toolkit
  output as a read-only finding pass, independently verifies findings, then
  groups
  confirmed branch-level issues into non-overlapping fix clusters. For
  multiple independent clusters, the copilot creates one temporary worktree per
  cluster on a unique throwaway branch from the same review head and
  dispatches fix subagents in parallel; each subagent owns exactly one
  cluster and returns/commits only that cluster's edits. The copilot then merges
  or cherry-picks those fix commits back onto the collab branch, resolves
  conflicts, runs the required gates, commits/pushes the integrated result,
  and sends `review_fix_global`.
  If findings overlap or touch the same fragile area, the copilot fixes that
  cluster sequentially instead of forcing unsafe parallelism.
  `/ultrareview-local` is NOT used here — the pilot may run it later in full
  `review_local` mode. The copilot's judgment is expressed as commits, not prose.
- **Audit tooling** during the Claude-side `review_local` worker (normal flow
  when `pilot == "claude"`; under `pilot == "codex"` Codex's
  `collab-review-local.md` owns the equivalent audit and its own gates):
  Claude first runs an
  overlap-mode audit. Full mode invokes `/ultrareview-local` (code-reviewer +
  security-reviewer + architect + doc-reviewer in parallel) against the
  post-`review_fix_global` head, auditing the copilot's commits + catching
  code-quality issues both agents missed. Reduced mode is allowed when the
  copilot made no fix commit (`review_fix_global.head_sha` equals the preceding
  `implementation_done.head_sha`) or when the branch diff is docs/config-only.
  Reduced mode still audits the diff summary, changed files, and copilot commits
  for protocol drift, docs/config breakage, generated metadata inconsistencies,
  and security-sensitive configuration, and escalates to full
  `/ultrareview-local` on uncertainty or a substantive finding. Its PR mode
  attempts the same range artifact before `gh pr diff <N>` and its worktree
  mode attempts `ironmem review-diff --repo <repo_path> --worktree` before
  `git diff HEAD`; raw output is used only on error, feature-off, or
  nonbeneficial artifact. For conditional-reviewer trigger detection,
  `/ultrareview-local` also keeps a full raw diff only transiently, never
  injects or repeats it in reviewer prompts, then discards it after dispatch.
  Claude
  independently verifies the synthesized findings, groups confirmed
  CRITICAL/HIGH/MEDIUM findings into non-overlapping fix clusters, uses
  temporary worktrees on unique throwaway branches plus parallel fix subagents
  for independent clusters, merges or cherry-picks those fix commits back onto
  the collab branch, resolves conflicts, runs the required gates,
  commits/pushes the integrated result, and sends `review_local`. Overlapping
  or risky findings are fixed sequentially by the review worker.
- **Review-artifact measurement:** capture the normal `ironmem report --json`
  data with repeatable `python3 scripts/collab_baseline.py capture
  --review-artifact PHASE=PATH` inputs after saving each successful artifact.
  The stable footer records `source_bytes`, `artifact_bytes`,
  `source_estimated_tokens`, and `artifact_estimated_tokens`; capture rejects
  malformed or non-shrinking profiles, while repeated profiles are retained for
  comparison.
- **Ancestry validation** on `implementation_done`, `review_fix_global`,
  `review_local`, and `final_review`, in both the shortcut and the normal
  full-flow v3 batch: the server shells out narrowly to `git merge-base
  --is-ancestor` to distinguish a true descendant check from operational
  git failures (a git binary that fails to run, an unreadable repo) and
  from a well-formed-but-nonexistent sha (its own diagnostic — git exits
  128, not 1, for a sha that resolves to no real object at all). Each of
  those four heads must descend from the session's prior `last_head_sha`.
  This does not depend on `task_list` — it applies equally to a full v3
  batch and to the `collab_start_code_review` shortcut.
- **PR creation** during `final_review`: after pushed-head proof passes, the
  Claude submit worker resolves the integration branch from the remote default,
  falling back to the first existing `origin/main`, `origin/master`, or
  `origin/trunk`; it does **not** require that branch to contain `base_sha`.
  Missing containment is normal for a branch cut from an unpublished commit:
  the worker lists the pre-range commits in the PR body, then runs
  `gh pr create --base <base_branch> ...` and sends the URL inline with the
  `final_review` event under the current owner's identity. There is no separate
  `pr_opened` turn.
- **PR creation is scoped by protocol ownership, not by tooling.** Codex may
  run any `gh`, git, or GitHub API operation it needs; nothing about the
  tooling is off-limits. What is restricted is *who is allowed to actually
  execute `gh pr create`*. Codex runs `gh pr create` itself only when it
  owns `CodeReviewFinalPending` under the recovery override — i.e. all three
  of `pending_failure` non-null, `current_owner == "codex"`, and
  `recovery_phase == "CodeReviewFinalPending"` (see `collab-recovery.md`).
  Outside recovery, `gh pr create` is always run by the Claude-side
  `collab-turn-submit.md` worker — even under `pilot == "codex"`. There,
  Codex owns the `CodeReviewFinalPending` turn and composes the PR
  title/body, but its own prompt (`collab-final-review.md`) explicitly sends
  nothing and opens no PR ("This turn sends nothing and opens no PR... the
  orchestrator dispatches the submit worker with your staged artifact, and
  that worker owns PR creation and the completion send"); the orchestrator
  then dispatches `collab-turn-submit.md` to run `gh pr create` and send
  `final_review` as `$SENDER=codex` on Codex's behalf. So "who is the
  protocol turn-owner / send identity" and "who literally executes
  `gh pr create`" diverge under `pilot == "codex"`: Codex owns the send
  identity, but Claude's submit worker still makes the `gh` call. Codex
  should still avoid gratuitous PR probes in its ordinary phases (`gh pr
  list`, `git ls-remote refs/pull/*`) — they add an `api.github.com`
  reachability dependency that was observed as a fragility in practice —
  but that is a robustness preference, not a prohibition.

  **Why the old blanket ban was a defect.** The previous rule said Codex
  must never call any PR-related operation, full stop. Recovery can hand
  `CodeReviewFinalPending` to Codex, and `parse_final_review_event` requires
  a `pr_url` starting with `https://`. Under the blanket ban, a recovering
  Codex had exactly two moves: fabricate a URL — permanently corrupting
  `sessions.pr_url` and the downstream task-outcome metrics — or re-report
  and burn the retry budget down to `CodingFailed`. Both are wrong outcomes
  produced by the rule itself.

- **Never fabricate or guess a `pr_url`.** The server validates the scheme
  and length; it cannot tell a real PR from an invented one, so a made-up
  URL is accepted and becomes permanent session state. If a PR genuinely
  cannot be created, send `failure_report` with the prefix that describes
  what actually failed (`network_failed:` or `sandbox_denied:` as
  applicable) rather than inventing a URL. A recoverable failure report
  costs one retry attempt; a fabricated URL corrupts the record forever.
- **Plan Mode** on the dispatcher's side is entered before only one gate: the
  locked plan at `PlanLocked` (v1), where the dispatcher presents the
  approved task plan for approval before dispatching the `task_list` bridge.
  Canonical synthesis and the `final` send both run autonomously — the plan
  is already on the wire by the time the gate fires. The `task_list` send
  itself mechanically parses that already-approved markdown; it is not an
  extra task-planning handoff and not a second Plan Mode gate. The
  `final_review` PR creation is autonomous (no gate). Codex never enters Plan
  Mode; under `pilot == "codex"` the dispatcher terminal still takes this
  gate, since the dispatcher is always Claude.

The server reads the git tree for the full v3 flow, the same as it does for
the shortcut: every head-advancing send —
`implementation_done`/`review_fix_global`/`review_local`/`final_review`, in
either flow — is checked with `git merge-base --is-ancestor` against the
session's `last_head_sha` before the event is applied, and a non-descendant
head is refused rather than accepted on the harness's word. What the server
does *not* verify is everything upstream of "is this a real, reachable
commit": it does not run gates, does not read the diff, and does not confirm
the commit was actually pushed anywhere — `implementation_done`'s
checkpoint-proof gate covers gates/coverage self-consistency (see
"Implementation checkpoints"), but neither check inspects diff content.
Drift detection is a hybrid responsibility in both flows: the server
performs the git ancestor check, and the harness remains responsible for
everything the ancestor check cannot see plus any `failure_report` it
emits.

## Worker-per-turn dispatch (Claude side)

On the Claude side, `/collab` is a thin orchestrator. For every Claude-owned
protocol turn it does not do the work inline; it: reads a slim `collab_status`
→ spawns ONE fresh-context worker via the `Agent` tool → ingests ONLY the
worker's ≤3-line verdict → loops. The worker prompt is the verbatim
`.claude-plugin/prompts/collab-turn-<turn>.md` template with the `$VAR`
placeholders substituted (`$SESSION_ID`, plus `$REPO_PATH`, `$BRANCH`,
`$TOPIC`, `$ARTIFACT_REF`, `$ARTIFACT_HASH`, `$MODE`, `$SENDER` where that template uses
them). The worker
calls the ironmem MCP tools directly and reads/writes artifacts via drawers and
files. **Full artifacts — plans, diffs, review reports, PR bodies — never
transit the orchestrator.**

**Anti-puppeteering.** The orchestrator passes ONLY the resolved template. It
never appends an inline recap, a state summary, or "what to conclude." Each
worker discovers state for itself via its own `collab_status` / `collab_recv` /
drawer fetches. This structurally removes the channel the orchestrator could
otherwise use to steer a worker's judgment (mirrors the v3 design that keeps
the pilot from steering the copilot's review).

**Verdict contract.** The worker's final message is at most three lines
(`result:` / `ref:` / `blocker:`). The orchestrator stores only this verdict;
it does not ingest the body of whatever the worker produced.

### Model tiers + fail-closed

Workers are dispatched at one of three tiers. Fable is OFF, so planning and
review both run on Opus; mechanical turns run on Sonnet/default. Codex uses the
explicit phase-based policy below rather than inheriting the caller's personal
model default.

| Tier | Turns | Dispatch |
|---|---|---|
| `planning` | `draft`, `canonical` (synthesis), `final` (finalize) | `Agent(model=opus)` at max effort |
| `review` | `review_local`, `final_review` | `Agent(model=opus)` |
| `mechanical` | `task_list`, `code-implement` controller, `submit` | `Agent(model=sonnet)` / default |

### Codex model policy

Codex dispatch is explicit and phase-based. These are the background
dispatcher's defaults for collab's own protocol turns:

| Codex work | Model | Effort |
|---|---|---|
| Implementation controller/workers | `gpt-5.6-luna` | `max` |
| Exploration, docs, and mechanical work | `gpt-5.6-luna` | `medium` |
| Planning and normal review | `gpt-5.6-terra` | `high` |
| Architecture/security escalation | `gpt-5.6-sol` | `high` |

The `Implementation controller/workers` row governs the controller collab
dispatches into `CodeImplementPending`. Per-task subagent models inside that
run come from `iron-build`'s `**Tier:**` ladder, not from this table — see
§ Reviewer model selection for the divergence this row still carries.

`gpt-5.6-sol` is an escalation tier, not the default. Use it when a
discovered architecture, security, or other high-risk issue needs additional
judgment; do not default to Sol or to Sol `max`. A protocol turn must pass its
model and effort explicitly so a user's personal Codex default cannot silently
change the collaboration behavior.

"Max effort" is the harness thinking-budget mechanism. **Fail-closed rule: if
the harness cannot select the requested tier for a planning or review dispatch,
ABORT the turn and surface to the user — never silently fall back to a lower
tier.**

### Approval gates are reference-only

The only planning user gate is the locked plan, and the dispatcher takes it
at `PlanLocked` — after `final` is on the wire, before `task_list` is
dispatched (see `.claude-plugin/commands/collab.md` § v3 Bridge, step 0):

1. **Compose worker** (`collab-turn-plan-finalize.md`, dispatched at
   `PlanClaudeFinalizePending`) writes the final iron-build-compatible task
   markdown to `docs/iron/plans/...`, stages the exact markdown in a drawer,
   and returns `{drawer_id, plan_file_path, ≤3-line summary}`.
   `collab-turn-submit.md` sends `final` from that artifact immediately,
   autonomously — composing and sending `final` is not the gate. It never
   re-authors: if the artifact cannot be fetched, the submit worker does not
   send the protocol topic at all. For `final_review` (coding-active) it
   sends a `failure_report`; for the v1 `final` planning topic the state
   machine rejects `failure_report`, so the current-owner submit worker calls
   `collab_end` and aborts with a `blocker:` verdict instead.
   **A finalization `blocker:` is terminal: the worker must have ended the
   session** with `collab_end` before returning it. The orchestrator verifies
   `ended_at`, reports the blocker and child-issue split, and exits; it never
   re-dispatches finalization or sends `final` on that path.
2. **Orchestrator gate**, at `PlanLocked`, surfaces ONLY
   `drawer_id + plan_file_path + summary` for the user's approval — never the
   full plan body.
3. **On approval**, the orchestrator dispatches `collab-turn-task-list.md`
   (§ v3 Bridge), which reads `final_plan_ref`/`final_plan_hash` by
   reference, verifies the file's SHA-256 against the approved hash, and
   sends `task_list`. **Drawer immutability is the integrity anchor:**
   drawers are append-only, so the approved `drawer_id`'s content cannot
   change — the ref itself guarantees the user approved exactly what gets
   parsed, and no hash recompute is needed (a cross-worker recompute would be
   both redundant and non-reproducible across readback/encoding). **On
   rejection**, the orchestrator does not send `task_list`; it offers
   `collab_end` instead — for a plain (non-abandon) end, legal precisely and
   only at `PlanLocked` pre-`task_list` at this point in the flow, so it is
   the only *immediate* clean exit here; a session that wedges past this
   gate still has the staleness-gated `abandon: true` arm later (see "The
   `collab_end` abandon contract" above).

The same compose→submit pattern still drives the autonomous v3 `final_review`
PR creation (the orchestrator dispatches the submit worker directly, since the
diff already passed `review_fix_global` + `review_local` and a PR is editable
and unmerged after creation) — that turn runs gateless, with no dispatcher
approval step. Post-plan-lock work runs autonomously apart from the one gate:
the `PlanLocked` bridge's **parse** stays mechanical — it parses/submits
`task_list` from the approved markdown and never re-plans — while its
**dispatch** is exactly what the gate holds.

### v3 bridge (PlanLocked → CodeImplementPending) — worker-owned

The bridge's **parse** is worker-owned; its **dispatch** is gated. The
orchestrator does NOT call any separate plan-expansion skill, does NOT read a
plan body from status, and does NOT build the `task_list` manifest — it
dispatches `collab-turn-task-list.md` once. But before it dispatches anything,
it takes the **dispatcher-owned planning approval gate** at step 0 (§ Approval
gates are reference-only; `.claude-plugin/commands/collab.md` § v3 Bridge,
step 0): with `phase == PlanLocked`, `final_plan_ref` set and no `task_list`
sent, it enters Plan Mode and gets user approval, surfacing only
`{drawer_id, plan_file_path, ≤3-line summary}`. This gate is the dispatcher's
and no worker's — a `codex exec` one-shot cannot prompt a human, and under
`pilot == "codex"` the finalize turn belongs to Codex. On rejection it does not
send `task_list` and offers `collab_end` instead.

The worker reads `final_plan_ref`/`final_plan_hash`, obtains
`plan_file_path` from the reference, verifies the file's SHA-256 against the
approved hash, parses each `### Task N:` heading into
`{id,title,timebox_minutes,acceptance}`, and sends `task_list`. It returns a
blocker and sends nothing if `$SENDER` is absent or disagrees with
`collab_status.current_owner`, the plan file is missing or its hash differs, the
plan has zero or more than 15 tasks, any task is missing acceptance criteria,
missing `Timebox: <=20 minutes`, or is sized above 20 minutes. A 16+ task plan
must be decomposed into child issues; it must not enter coding. PlanLocked is
pre-coding, so `failure_report` is not valid in
this bridge.

**If the worker returns `blocker:`, the bridge is over — report it and exit
the loop.** The orchestrator must not re-dispatch the worker or fall back
through the loop into the step-0 gate. The plan is immutable at `PlanLocked`
(append-only drawer, file pinned to `final_plan_hash`), so a re-dispatch
re-reads the same bytes and returns the same blocker, while the loop still
sees `phase == PlanLocked` with `task_list` unsent and re-prompts the human
with a plan nobody can change — an unbounded re-approval loop. Report the
blocker verbatim and offer `collab_end` — for a plain end, legal precisely
and only at `PlanLocked` pre-`task_list` at this point, exactly as on
rejection at the gate; the work has to be re-cut in a new session.
`TaskListBridge` in
`benchmarks/abeval/src/collab_driver.rs` encodes the same rule, mapping a
bridge `blocker:` to `DriveError::Invalid` rather than retrying.

Only the worker's ≤3-line verdict crosses the orchestrator boundary; the plan
markdown and manifest JSON never do.

### Measurement gate

The dispatch design targets **orchestrator context growth ≤ ~300 tokens per
protocol turn**, since the orchestrator ingests only a ≤3-line verdict per
worker and never the produced artifacts. This is measured via occupancy
sampling — the same metrics instrumentation tracked under #82–#83.

### Worker templates

The ten per-turn worker templates live under `.claude-plugin/prompts/`:

- `collab-turn-plan-draft.md` — `PlanParallelDrafts` blind draft
- `collab-turn-plan-synthesis.md` — `PlanSynthesisPending` canonical
- `collab-turn-plan-review.md` — `PlanCodexReviewPending` copilot plan review
- `collab-turn-plan-finalize.md` — `PlanClaudeFinalizePending` final
- `collab-turn-task-list.md` — `PlanLocked` bridge (mechanical `task_list` submit)
- `collab-turn-code-implement.md` — `CodeImplementPending` batch (Claude implementer)
- `collab-turn-review-fix-global.md` — `CodeReviewFixGlobalPending` copilot review + fix
- `collab-turn-review-local.md` — `CodeReviewLocalPending` `/ultrareview-local` audit
- `collab-turn-final-review.md` — `CodeReviewFinalPending` PR-body compose
- `collab-turn-submit.md` — generic submit-by-ref + PR create

Codex has a matching phase prompt under `.codex-plugin/prompts/` for each of
the nine protocol turns above that carry a phase — every template except
`collab-turn-submit.md`. That omission is by design, not a gap: in the
normal flow, Claude's orchestrator loop is the one that dispatches the
submit turn regardless of pilot (only `$SENDER` is parameterized, from
`collab_status.current_owner`), so a Codex-side submit template would never
be invoked there and would just rot unused.

Routing through `collab-turn-submit.md` is not universal, though. Only the
two compose turns — `collab-plan-finalize.md` and `collab-final-review.md` —
stage an artifact and hand the send back to Claude's submit worker. Under
normal Codex-pilot ownership, `collab-plan-synthesis.md` and
`collab-review-local.md` send their own completion events (`canonical` and
`review_local`) directly. `collab-recovery.md` sends directly too: it handles
the rare recovery override that delegates `CodeReviewLocalPending` or
`CodeReviewFinalPending` to Codex, where Codex sends the completion event
(including opening the PR for `final_review`) itself.

The Claude-side dispatch tables and the authoritative tier matrix live in
`.claude-plugin/commands/collab.md`; this section and that command file must
stay in lockstep with the Codex command/prompt surface (see the headers in
`.codex-plugin/prompts/collab-*.md`).

## Autonomous Planning Loop

**Claude runs the single control loop.** Codex CLI sessions are one-shot:
each Codex-owned turn is dispatched inline via background `codex exec`
(see Implementation Notes § Background `codex exec` dispatch), reads
state, sends exactly one protocol message, and exits. There is no
symmetric long-running polling loop on the Codex side — Claude polls,
Claude dispatches. A single bounded `wait_my_turn` call at invocation
start (as in the matching `.codex-plugin/prompts/collab-*.md`) is permitted to bridge
the brief server-write race after Claude's dispatch — that's a one-shot
boot-time wait, not a polling loop.

Claude's loop:

```text
loop:
  status = collab_status(session_id)
  if status.session_ended or status.phase in terminal_set: break
  if status.current_owner == "codex":
    # lease pre-flight (#299): refuse with a remedy, dispatching nothing,
    # unless status.codex_lease.tokenless_admitted
    dispatch Codex via background `codex exec`; poll until phase advances
    continue
  # current_owner == "claude"
  msgs = collab_recv(session_id, "claude", auto_ack=true)
  act on (status.phase, status.review_round) → send exactly one protocol message
```

Phase → action (v1):

| Phase | Claude does | Codex does |
|---|---|---|
| `PlanParallelDrafts` | send `draft` autonomously (no Plan Mode); owner flips to `codex` | one-shot bg-exec: send `draft`, exit |
| `PlanSynthesisPending` | synthesize `canonical` and send autonomously (no Plan Mode) | wait (not polling), unless `pilot == "codex"`: one-shot bg-exec synthesizes and sends `canonical` via `collab-plan-synthesis.md`, then exits |
| `PlanCodexReviewPending` | wait, unless `pilot == "codex"`: Claude is the copilot and owns this turn — dispatch `collab-turn-plan-review.md` (review/opus) and send `review` | one-shot bg-exec: send `review` (or `approve` shortcut), exit — only when `pilot == "claude"`, which makes Codex the copilot |
| `PlanClaudeFinalizePending` | compose and send `final` autonomously — no Plan Mode here | wait, unless `pilot == "codex"`: one-shot bg-exec composes and stages the final plan via `collab-plan-finalize.md`, then exits |
| `PlanLocked` | dispatcher enters Plan Mode, gets user approval for the locked plan (reference-only), then dispatches the `task_list` bridge on approval or offers `collab_end` on rejection; exit loop otherwise | n/a |

Phase → action (v3):

| Phase | Claude does | Codex does |
|---|---|---|
| `PlanLocked` (post-final) | enter Plan Mode, surface only `{drawer_id, plan_file_path, ≤3-line summary}` for the locked plan; on approval, dispatch one mechanical `collab-turn-task-list.md` worker with `$SENDER=<collab_status.current_owner>`, which parses the approved final markdown and sends `task_list` as the pilot; on rejection, offer `collab_end` instead | n/a — the Claude-side worker performs the parse and send under the pilot's identity even when `pilot == "codex"` |
| `CodeImplementPending` (implementer=claude) | dispatch `collab-turn-code-implement.md`; worker searches checkpoints, runs `iron-build`, gates, checkpoints, and sends `implementation_done{head_sha}` | wait |
| `CodeImplementPending` (implementer=codex) | dispatch Codex via bg-exec; poll | one-shot bg-exec: search implementation checkpoints, resume/run `iron-build`, checkpoint every task boundary, emit `implementation_done{head_sha}`, exit |
| `CodeReviewFixGlobalPending` | dispatch Codex via bg-exec and poll — **only when `pilot == "claude"`**, which makes Codex the copilot. Under `pilot == "codex"` Claude is the copilot and owns this turn: dispatch `collab-turn-review-fix-global.md` (review/opus) and send `review_fix_global`. Dispatching Codex into a phase it does not own makes its own ownership guard reject and exit, which the dispatcher then misreads as a spurious `codex_dispatch_failed:` that burns a recovery attempt | one-shot bg-exec: run `/pr-review-toolkit:review-pr` on the raw post-implementation diff, partition confirmed branch-level issues, fan out independent fix subagents in temporary worktrees on unique throwaway branches, merge/cherry-pick fixes back, send `review_fix_global`, exit |
| `CodeReviewLocalPending` | dispatch `collab-turn-review-local.md`; worker runs full or reduced `review_local` audit, partitions confirmed CRITICAL/HIGH/MEDIUM findings, fans out independent fix subagents in temporary worktrees on unique throwaway branches, merges/cherry-picks fixes back, and sends `review_local` | wait, unless `pilot == "codex"`: one-shot bg-exec runs the local audit, fans out its fixes, sends `review_local`, and exits |
| `CodeReviewFinalPending` | dispatch `collab-turn-final-review.md` compose worker for pushed-head proof + PR body, then dispatch `collab-turn-submit.md` **directly** (no gate) to `gh pr create` (ready PR) and send `final_review{pr_url}` | wait, unless `pilot == "codex"`: one-shot bg-exec drafts the PR title/body and stages it via `collab-final-review.md`, then exits |
| `CodingComplete` / `CodingFailed` | exit loop | n/a |

**Worktree cleanup reminder on `CodingComplete`.** The session's lifecycle
ends here, before a human merges the PR on GitHub — collab has no way to
observe the merge, so it cannot clean up automatically. If `start` created an
isolated worktree for this session (check: `git rev-parse --git-common-dir`
differs from `git rev-parse --git-dir` in `repo_path`), the exiting loop
includes a line in its final report to the user naming the worktree path and
the cleanup command (`git worktree remove <path>`, once the PR merges).
Cleanup is never run automatically — the branch/worktree must survive until
the PR is actually merged.

### Plan Mode integration (dispatcher)

The dispatcher (always Claude — § Runtime Model → Roles) enters harness Plan
Mode at **exactly one gate**, matching the command-file invariant bullet:

1. **`PlanLocked` pre-`task_list`.** After the pilot's `final` send has
   already locked the plan (`final_plan_ref` set, no `task_list` sent yet),
   the dispatcher presents the locked plan for approval, surfacing only
   `{drawer_id, plan_file_path, ≤3-line summary}` — never the plan body (see
   `.claude-plugin/commands/collab.md` § v3 Bridge, step 0). It must contain
   1–15 tasks, each timeboxed to 20 minutes or less; a larger plan must have
   been split into child issues
   before `final` was sent, since `PlanLocked` makes the plan immutable. On
   approval, the dispatcher dispatches the `task_list` bridge; on rejection,
   it offers `collab_end` instead of sending `task_list`.

Every other step runs autonomously, including the `final` send itself: the
blind `draft` send (from `/collab start`), canonical synthesis, the copilot's
one plan-review pass, the pilot's `final` send, the v3 `task_list` send
(mechanical parse/submit from the approved markdown, gated only by the
dispatcher's approval one phase earlier), and the v3 `final_review` PR
creation (auto-dispatched after the diff passes `review_fix_global` +
`review_local`). Codex never enters Plan Mode — it posts drafts, reviews, and
global fixes directly; under `pilot == "codex"` the dispatcher terminal still
takes the one `PlanLocked` gate, since the dispatcher is always Claude
regardless of pilot.

## Prompt Templates

The user types the task; the agent fills in everything else. Normal path
is **single-terminal**: the user runs `/collab start` in Claude's terminal
and Claude dispatches every Codex turn inline via background `codex exec`.
The Codex-terminal "join" path is the fallback below.

### `/collab` flag parsing — `--` ends the flags

All three flag-taking subcommands share one parsing contract, and all three
capture a positional after the flags are stripped:

```text
/collab start  [--pilot=claude|codex] [--implementer=claude|codex] [--] <task>
/collab join   [--pilot=claude|codex] [--implementer=claude|codex] [--] <session_id>
/collab review [--pilot=claude|codex] [--] <short-topic>
```

- **`--` ends the flags.** The first bare `--` token is the end-of-options
  terminator: every token after it is literal positional text, never parsed
  as a flag and never stripped. The `--` itself is consumed — it is not part
  of the captured positional. Flags are recognized only before the first
  `--`; within that region they may appear **anywhere in the token stream
  before the first `--`**, in either order, before or after the positional
  text, and each is stripped out of the stream before the positional is
  captured.
- **When the positional text legitimately contains a flag-shaped token, put
  `--` before it.** This is not hypothetical: `/collab start` tasks in this
  repo are routinely *about* the flags, and
  `/collab start document how --pilot=codex behaves` would otherwise consume
  `--pilot=codex` as a real flag — silently piloting the session with Codex
  and dropping the token from the recorded `task`. Because an omitted
  `--implementer` inherits the resolved `pilot` (§ Session State), one stray
  token reroutes **both** roles. Written as
  `/collab start -- document how --pilot=codex behaves`, the whole sentence
  is recorded verbatim and both roles keep their defaults.
- **Malformed flag input stays a hard usage error**, unchanged by the
  terminator: an unrecognized value (`--pilot=gpt`), an empty value
  (`--pilot=`), the bare flag with no `=` (`--pilot`), and the same flag
  given more than once are each rejected with a message naming both the
  offending token/value and the accepted set `{claude, codex}` — never a
  silent fallback to the default. The same rule and accepted set apply to
  `--implementer`. These rules bind only tokens before the first `--`:
  **a flag-shaped token after the first `--` is not malformed input — it is
  literal positional text, and it must never raise a usage error.**

The executable statement of this contract lives in
`.claude-plugin/commands/collab.md` § `start` / § `join` / § `review`, one
copy per subcommand against that subcommand's own positional.

### Starting a session (Claude's terminal — normal path)

User types:

```text
/collab start <one-sentence task>
```

or free-form:

```text
collab-start: <one-sentence task>
```

Claude's behavior on receiving this is specified executably in
`.claude-plugin/commands/collab.md` § `start` — this document does not
restate it. In summary: reuse the current branch when it is already an
isolated one; otherwise derive `collab/<slug>` from the task, uniquify it
against local and `origin` refs, and create a worktree for it — borrowing
only the directory-priority list from `iron-build`'s *Workspace* section, and
defaulting to `.worktrees/` rather than asking. Two invariants are
load-bearing and are stated in full there: collab
must never stop to ask the user for a path or branch name, and `main` /
`master` / `trunk` must never be recorded as the collab branch — the `branch`
field is fixed at `collab_start` time with no update API, so a recorded
`main` sends every later turn's checkout, hard-reset, and push straight at
`main`, bypassing PR review entirely.

### Joining a session in a Codex terminal — fallback only

This path is **only** used when both `codex` CLI on PATH and the
`mcp__codex__codex` MCP server are unavailable in Claude's terminal —
i.e., Claude has no way to dispatch Codex inline. The user manually
runs the join command in a separate Codex terminal so Codex can poll
for its own turn.

User types in a Codex terminal:

```text
/collab join <session_id>
```

or:

```text
collab-join <session_id>
```

Codex's behavior in this fallback:

1. Store `<session_id>` as the current session — every subsequent
   `collab_*` call uses it without re-prompting.
2. `agent` / `sender` / `receiver` ← `"codex"`.
3. Call `collab_status(session_id)` to read the task (the user
   does not re-type it on this side).
4. Run a one-shot turn for the current Codex-owned phase
   (`PlanParallelDrafts` draft, `PlanCodexReviewPending` review,
   `CodeReviewFixGlobalPending` global fix, or
   `CodeImplementPending` batch impl when `implementer == "codex"`).
   Codex CLI sessions are one-shot; the prompt exits after one send
   regardless. Do not call `collab_end`.

### Agent-side defaults — never ask the user

When the command does not specify these, the agent resolves them silently:

| Field | Source |
|---|---|
| `repo_path` | `git rev-parse --show-toplevel`, **unless** `start` created a worktree (see below), in which case the worktree's absolute path |
| `branch` | **`start`, already on a non-default branch:** that branch, as-is. **`start`, on `main`/`master`/`trunk`/detached HEAD:** a newly created `collab/<task-slug>` branch in a new isolated worktree (see § Starting a session) — never `main`/`master`/`trunk` itself. **`join`:** the branch already recorded on the session (`collab_status.branch`); do not create another. |
| `initiator` / `sender` / `receiver` / `agent` | `"claude"` in Claude's terminal, `"codex"` in Codex's |
| `session_id` (after first turn) | remembered from the start/join call |

If the agent is running somewhere without a git repo, it falls back to
`pwd` for `repo_path` and asks the user for a branch name.

## Worked Example

Single-terminal narrative (normal path). The user only types the
`/collab start` line; Claude drives every Codex turn inline.

```text
user (Claude terminal):
  /collab start design marketing landing page

Claude: resolves repo_path; current branch is `main`, so creates an
        isolated worktree at `.worktrees/collab/design-marketing-landing-page`
        on a new branch of the same name; initiator=claude.
        start → s_abc.
        Draft sent autonomously — no Plan Mode. Owner flips to codex.
Claude: dispatches Codex via background `codex exec` with the resolved
        Codex prompt. Begins polling collab_status + BashOutput.
Codex (bg-exec):
        reads status → task is "design marketing landing page".
        Submits one draft. Exits.
Claude: poll observes owner=claude, phase=PlanSynthesisPending,
        review_round=0. recv → sees Codex's draft. Synthesizes and sends
        canonical autonomously.
Claude: dispatches Codex again via bg-exec for the review.
Codex (bg-exec):
        reads canonical, returns verdict=request_changes. Exits.
Claude: poll observes phase=PlanClaudeFinalizePending. Finalize turn is
        autonomous — no Plan Mode here. Dispatches the finalize worker,
        which splits tasks to 20 minutes or less, routes any 16+ task scope
        into child issues, composes the final iron-build-compatible task
        markdown, and sends final. Phase now PlanLocked.
Claude: dispatcher takes the single planning gate here — **enters Plan
        Mode**, surfacing only {drawer_id, plan_file_path, ≤3-line summary}
        for the locked plan (never the plan body). User approves. Dispatches
        the task_list bridge worker, which parses the approved markdown and
        sends task_list. Loop exits (or continues into v3 coding).
```

Codex's single `request_changes` pass moves directly to
`PlanClaudeFinalizePending`, where the pilot composes and sends `final`
autonomously. The dispatcher's last word comes one phase later, at the
`PlanLocked` gate. Canonical synthesis and the `final` send are both
autonomous; only the locked plan is user-gated.

## Running the MCP Server

Trusted mode is required for collab writes:

```bash
IRONMEM_MCP_MODE=trusted ./target/release/ironmem serve
```

Smoke test without the embed model:

```bash
IRONMEM_MCP_MODE=trusted IRONMEM_EMBED_MODE=noop ./target/release/ironmem serve
```

## Implementation Notes

### Background `codex exec` dispatch (all Codex-owned phases)

The Claude dispatcher invokes ALL Codex-owned non-terminal phases via
`codex exec` as a background Bash process (`run_in_background: true`)
rather than via the synchronous `mcp__codex__codex` MCP tool. This covers
`PlanParallelDrafts`, Codex-normal-pilot `PlanSynthesisPending`,
`PlanCodexReviewPending`, Codex-normal-pilot `PlanClaudeFinalizePending`,
`CodeReviewFixGlobalPending`, Codex-normal-pilot `CodeReviewLocalPending`,
Codex-normal-pilot `CodeReviewFinalPending`, recovery-owned local/final review,
and `CodeImplementPending+codex`. Every one of those dispatches is preceded
by the lease pre-flight (#299): step a of the dispatcher section reads
`codex_lease.tokenless_admitted` from `collab_status` and, when it is
`false`, refuses with a remedy before any prompt is selected — see
"Up-front lease refusal" under the `collab_start_code_review` shortcut. The full
procedure (lease pre-flight, prompt file selection, reasoning flag, wait
loop, termination conditions, and failure handling) is documented in the Claude-side
dispatcher prompt (`.claude-plugin/commands/collab.md`, section "Codex
handoff — background `codex exec`").

**Why all phases.** Background exec avoids the MCP cold-start overhead
that dominated latency in smoke testing (`PlanCodexReviewPending` hung
24+ min; `CodeReviewFixGlobalPending` took 171s via synchronous MCP).
The dispatch shape is now uniform across all Codex turns; only the prompt
file and the explicit model/effort override vary by phase.
`CodeImplementPending+codex` uses `collab-batch-impl.md` and
`-m gpt-5.6-luna -c model_reasoning_effort=max`; `PlanParallelDrafts`,
`PlanSynthesisPending`, `PlanCodexReviewPending`, `PlanClaudeFinalizePending`,
`CodeReviewFixGlobalPending`, `CodeReviewLocalPending`, and
`CodeReviewFinalPending` use their matching `collab-*.md` phase prompts with
`-m gpt-5.6-terra -c model_reasoning_effort=high`; delegated
`CodeReviewLocalPending` or `CodeReviewFinalPending` recovery uses
`collab-recovery.md` with that same review setting. A discovered architecture or security issue may
escalate a subagent to `gpt-5.6-sol` at high effort, but the parent protocol
dispatch remains on its phase default.

**Sandbox: every Codex-owned dispatch passes `-s danger-full-access`.** Both
launch lines are:

```bash
# CodeImplementPending+codex:
cd <repo_path> && codex exec -m gpt-5.6-luna -c model_reasoning_effort=max -s danger-full-access - < /tmp/codex-prompt-${session_id}.md > /tmp/codex-out-${session_id}.log 2>&1

# All other Codex-owned phases:
cd <repo_path> && codex exec -m gpt-5.6-terra -c model_reasoning_effort=high -s danger-full-access - < /tmp/codex-prompt-${session_id}.md > /tmp/codex-out-${session_id}.log 2>&1
```

The flag is unconditional — never phase-, model-, or worktree-topology-
dependent. Codex runs unsandboxed by explicit choice, because the sandbox
breaks the protocol. A collab session normally runs from a linked worktree,
whose `.git` is a file pointing at `<main-repo>/.git/worktrees/<name>/`; that
per-worktree gitdir and the shared object/ref database Codex's `commit`/`push`
turn writes to both live outside any workspace-scoped root, so a
workspace-write sandbox denies `git commit` outright. Denials are also not
limited to the filesystem: under workspace-write, `cargo test --workspace`
failed the daemon/doctor tests with "Operation not permitted" because Unix
domain socket creation was denied, and no set of extra writable roots
(`--add-dir` or otherwise) can grant that capability. An earlier
`--add-dir "<common-gitdir>"` workaround addressed only the git-metadata half
of the problem and is superseded by this flag; do not reintroduce it.

**What the flag actually costs.** The decision stands, but the trade is not
free, and the boundary given up is *not* agent-vs-user — it is
agent-vs-**untrusted content**. Codex is dispatched by the user against the
user's own repo, so nothing here protects the user from their own agent. What
the sandbox would have contained is content the agent *reads*: Codex's
`review_fix_global` turn runs `/pr-review-toolkit:review-pr` over PR diffs and
review comments, both of which a third party can author. Prompt-injected
instructions in that material execute with full local filesystem and process
access — read any file the user can read, write anywhere, spawn anything.
`danger-full-access` additionally removes any restriction on **network
egress**, so injected content can also exfiltrate what it reads; the sandbox
argument above is about writes and sockets and never covered egress at all.

**Operational rule.** Do not run a collab session against a branch or PR whose
diff or review comments come from an untrusted author. Collab is for work
authored by the operator and their own agents. Reviewing third-party
contributions needs a sandboxed, egress-restricted review path that this
protocol does not currently provide.

#### Fallback: synchronous `mcp__codex__codex` MCP

When `codex` is not on PATH, the dispatcher falls back to synchronous
`mcp__codex__codex` for any phase. The prompt-file selection matrix is
unchanged; only the transport differs.

1. Register `codex mcp-server` with Claude Code (once):
   ```bash
   claude mcp add codex codex mcp-server
   ```
2. Claude expands the Codex prompt locally — `codex mcp-server` does
   **not** resolve interactive slash commands, even though Codex now has
   `.codex-plugin/commands/collab.md`. Passing a raw
   `/collab join <sid>` string through the MCP transport would make Codex
   treat it as ordinary user text and go off-script. Read the appropriate
   phase prompt file (`.codex-plugin/prompts/collab-plan-draft.md` for
   `PlanParallelDrafts`, `collab-plan-synthesis.md` for Codex-normal-pilot
   `PlanSynthesisPending`, `collab-plan-review.md` for
   `PlanCodexReviewPending`, `collab-plan-finalize.md` for Codex-normal-pilot
   `PlanClaudeFinalizePending`, `collab-global-review.md` for
   `CodeReviewFixGlobalPending`, `collab-review-local.md` / `collab-final-review.md`
   for Codex-normal-pilot local/final review, `collab-recovery.md` for delegated
   `CodeReviewLocalPending` / `CodeReviewFinalPending`, or `collab-batch-impl.md` for
   `CodeImplementPending+codex`), substitute `$ARGUMENTS` with
   `join <session_id>`, and call:
   ```json
   {
     "name": "mcp__codex__codex",
     "arguments": {
       "prompt": "<resolved prompt text>",
       "cwd": "<repo_path>",
       "config": {
         "model": "gpt-5.6-luna",
         "model_reasoning_effort": "max",
         "sandbox": "danger-full-access"
       }
     }
   }
   ```
   Select `config.model` and `config.model_reasoning_effort` from the Codex
   model policy and dispatch matrix. For `CodeImplementPending+codex` use
   `gpt-5.6-luna` at `max`; for planning and normal review use
   `gpt-5.6-terra` at `high`. Do not omit the model override or inherit the
   caller's personal default. `config.sandbox` is always
   `"danger-full-access"`, matching the CLI launch lines — the MCP transport
   gets no different sandbox treatment.
   The call blocks until Codex finishes its phase-specific action and
   hands control back. Claude then resumes the dispatch loop.

This keeps the control loop inside Claude Code — no external daemon, no
FIFO, no turn-change webhook. If `mcp__codex__codex` is also not
registered, the prompt falls back to asking the user to run
`/collab join <session_id>` manually in a separate Codex terminal
(see § Prompt Templates — "Joining a session in a Codex terminal —
fallback only").

### Timing instrumentation (eval mode)

Claude writes one timing event per line to `/tmp/collab-eval-${session_id}.log`
at key transition points throughout the dispatcher. This is opt-in and
harmless: worst case a `/tmp` log file is written. Timing events never block
the protocol — if a write fails, swallow the error silently and continue.

**Rationale:** IronRace collab sessions span multiple agents and a long
batch-implementation phase. Post-run shell analysis of the log lets us
reconstruct the latency breakdown (planning vs. Codex dispatch vs. review vs.
PR), measure the background-exec speedup (A.2), and identify hangs.

**Format:** one event per line, with stable base names and structured
key=value metadata. The event name itself never embeds round or phase
detail; those go in `phase=` and `round=` fields:

```
<unix_seconds>.<nanos> <event_name> phase=<phase> round=<N> [<extra>]
```

Examples:

```
1778971814.91 t2_codex_dispatched phase=PlanCodexReviewPending round=1
1778971990.43 t3_codex_returned phase=PlanCodexReviewPending round=1
1778971814.93 t4_phase_advanced phase=PlanClaudeFinalizePending round=1
1778971990.99 t8_pr_created phase=CodeReviewFinalPending https://github.com/.../pull/123
```

**Required fields.** `phase=<phase>` and `round=<N>` are required on every
Codex-owned dispatch/return event (`t2_codex_dispatched`,
`t3_codex_returned`, `t6_codex_review_dispatched`,
`t7_codex_review_returned`) and on `t4_phase_advanced`. For
`t4_phase_advanced`, `phase=` is the new destination phase and `round=`
is the same dispatch round being watched by the wait loop (for
example, `round=1` for the single v1 plan review or the global review
phase). Events that fire exactly once per session
(`t0_session_started`, `t1_task_list_sent`, `t8_pr_created`,
`t9_final_review_sent`, `t10_session_complete`) MAY omit `round=`; they
retain `phase=` where meaningful. Suffixed event-name shapes that bake
the round number or destination phase into the identifier are legacy
artifacts — do not emit them.

**Write an event:**
```bash
echo "$(date +%s.%N) <event_name> phase=<phase> round=<N> [<extra>]" >> /tmp/collab-eval-${session_id}.log
```

**Event list:**

| Event | Required fields | When to write |
|---|---|---|
| `t0_session_started` | (none required) | Right after `collab_start` returns (session_id now known) |
| `t1_task_list_sent` | (none required) | Right after `collab_send(topic="task_list")` returns |
| `t2_codex_dispatched` | `phase=` `round=` | Immediately before launching background `codex exec` for any Codex-owned phase (PlanParallelDrafts, PlanCodexReviewPending, CodeImplementPending+codex) |
| `t2_fallback_to_mcp` | `phase=` | When `codex` is not on PATH and falling back to synchronous MCP (any phase) |
| `t3_codex_returned` | `phase=` `round=` | Immediately after a settled bg-exec wait reports success for PlanParallelDrafts, PlanCodexReviewPending, or CodeImplementPending+codex |
| `t4_phase_advanced` | `phase=` `round=` | Every time a settled wait observes a new phase (destination phase goes in `phase=`, NOT in the event name; round is the same dispatch round being watched by the wait loop) |
| `t5_review_local_sent` | `phase=CodeReviewLocalPending` | After `collab_send(topic="review_local")` returns |
| `t6_codex_review_dispatched` | `phase=` `round=` | Immediately before launching background `codex exec` for `CodeReviewFixGlobalPending` |
| `t7_codex_review_returned` | `phase=` `round=` | Immediately after a settled bg-exec wait reports success for `CodeReviewFixGlobalPending` |
| `t8_pr_created` | `phase=CodeReviewFinalPending` | After `gh pr create` returns success; include the PR URL as `[extra]` |
| `t9_final_review_sent` | `phase=CodeReviewFinalPending` | After `collab_send(topic="final_review")` returns |
| `t10_session_complete` | `phase=` (CodingComplete or CodingFailed) | When `collab_status.phase` first reads `CodingComplete` or `CodingFailed` |

**Renamed event.** The old phase-advance event (one event per destination
phase, with the destination baked into the name) is now a single event,
`t4_phase_advanced`, with the destination phase carried in the `phase=`
field. There is one event name; the phase is data, not part of the
identifier. This makes log filtering and aggregation grep-stable across
phases.

**Legacy/incorrect forms.** Any event name that bakes the round number or
destination phase into the identifier (an `_round<N>` suffix on a Codex
dispatch/return event, or an `_to_<phase>` suffix on the phase-advance
event) is a legacy artifact of earlier runs. Those shapes are NOT
canonical and must not be emitted by current dispatchers. Historical
logs containing them are not rewritten; new logs use the structured form
above.

**Analyze post-run:**
```bash
# Show all events for a session with human-readable timestamps
session_id="<sid>"
awk '{printf "%s %s %s\n", strftime("%H:%M:%S", $1), $2, $3}' \
  /tmp/collab-eval-${session_id}.log

# Compute elapsed time between t0 and t10
grep -E "t0_session_started|t10_session_complete" \
  /tmp/collab-eval-${session_id}.log | awk 'NR==1{s=$1} NR==2{printf "Total: %.1fs\n", $1-s}'
```

Named events span `t0_session_started` (after `collab_start` returns)
through `t10_session_complete` (when `CodingComplete` or `CodingFailed`
is first observed).

### Event-driven Codex background waits

For a Codex-owned background `codex exec` phase, Claude waits with
`collab_wait_my_turn(session_id, "claude", 60)`, not a fixed-interval
`collab_status` poll. The wait response is the compact union documented
above: exactly `{"unchanged": true}` is a 60-second timeout with no relevant
change before the deadline; every other response is a settled full frame from an
**actionable post-claim session-state change**. Relevant changes include phase,
owner, terminal/ended, and **recovery-state changes** such as a pending failure
or recovery ownership, even if Codex remains the owner.

On an unchanged timeout, Claude immediately starts the next wait without a
`collab_status` call or an idle user update (except that it first performs the
single bounded background-output drain below and checks the still-required
process-exit and 600-second hang conditions). On a settled wake, it calls
`collab_status` once and uses the normal success, recovery, terminal,
process-exit, and hang handling in that order. If the changed phase remains
Codex-owned, Claude immediately selects and launches the next Codex prompt;
the prior process's normal exit is not a silent-dispatch error. This preserves
phase-specific timing events, recovery/resume routing, and the 600-second
no-progress safeguard; progress is a phase change or new stdout.

Claude reads background stdout once per wait wake. New output is relayed as
one `[codex bg]` batch, using **consecutive-duplicate collapsing** and at
most 20 displayed lines. If collapsed output would exceed the bound, the
twentieth line is a truncation notice after 19 displayed output lines. A
quiet wake has no relay; Claude never emits a per-raw-line or last-line
status update.

Scope: this applies **only** to Codex-owned background phases
(`PlanParallelDrafts`, `PlanCodexReviewPending`,
`CodeReviewFixGlobalPending`, `CodeImplementPending+codex`). It does not
change the user-visible idle gap during Claude's Plan Mode prompts, which are
gated on user input.

### Anti-removal: `/ultrareview-local` overlap audit

Under the new v3 ordering, `CodeReviewLocalPending` runs after the copilot's
`review_fix_global`. Its role is **audit of the copilot's commits** plus
catching code-quality, maintainability, consistency, and local-read
issues that the copilot's pr-review-toolkit-backed branch review may miss.
Full-mode `/ultrareview-local` (code-reviewer + security-reviewer +
architect + doc-reviewer in parallel, synthesized by the review worker,
then fixed via isolated fix-subagent fan-out where safe) exercises a
different set of agent prompts, a different synthesis path, and a
different fix integration pass than the copilot's review toolkit turn. Reduced
mode keeps the audit stage but narrows it to no-fix or docs/config-only
cases.

Removing the `CodeReviewLocalPending` stage from the v3 flow therefore
requires a written **overlap audit**: a demonstration, against a
representative sample of prior collab sessions, that the copilot's
`pr-review-toolkit`-backed `review_fix_global` reviews catch the
code-quality issues `/ultrareview-local` would have flagged AND that the
audit-of-the-copilot role is unnecessary (e.g., the copilot's commits never
reintroduce issues).
Without that audit, the stage stays.

**Status as of 2026-07-07: kept with reduced mode.** Code-quality /
consistency overlap with the copilot's branch review is accepted as deliberate.
The written overlap audit above still gates removal. Reduced
`review_local` mode is allowed only after the worker records that the copilot
made no fix commit or that the diff is docs/config-only; uncertainty escalates to
full `/ultrareview-local`.

### Reviewer model selection (out of protocol)

`iron-build` resolves a model per task from the task's `**Tier:**` line, and
runs reviewers at least one tier above the implementer (never below
`standard`). Reviewer model selection is therefore the skill's concern, not
the collab protocol's: collab's own dispatch matrix in
`.claude-plugin/commands/collab.md` pins models for protocol turns only.

**Known divergence on the Codex side.** § Codex model policy above, and
`.codex-plugin/prompts/collab-batch-impl.md` § Model routing, both pin
*implementation workers* flat at `gpt-5.6-luna`/`max`. That predates the tier
system and contradicts it: `max` is not a rung on
`skills/iron-build/references/tiers.md`, and a flat pin collapses the
reviewer floor, because a reviewer one tier above the implementer resolves to
the same model the implementer used. Until that flat pin is scoped to protocol
turns, a `--implementer=codex` batch has two live rules for the same dispatch.
`iron-build`'s tier ladder is the intended winner; do not read the flat pin as
authority over per-task model choice.

## Code-Map MCP Tools (issue #94)

Worker turns use three MCP tools to lazily cache and retrieve per-area code
maps, reducing redundant file-reading across turns.

### `code_map_write`

Persists a code map for a named area of the repository.

```json
{
  "repo": "/absolute/path/to/repo",
  "area": "src/collab",
  "head_sha": "a1b2c3d4e5f6...",
  "source_files": ["src/collab/mod.rs", "src/collab/state.rs"],
  "summary": "...",
  "built_by": "scout-worker",
  "turn_id": "task-3"
}
```

**Required fields:** `repo`, `area`, `head_sha`, `source_files` (non-empty),
`summary`, `built_by`. `turn_id` is optional (used for metrics attribution —
see below).

**Input validation:**
- `repo` must be an existing git worktree — an absolute path (no `..`
  traversal), canonicalized and resolved to its `git rev-parse --show-toplevel`
  before storage.
- `head_sha` must be a hex git object name (7–64 hex chars; the HEAD the map was
  built at). A non-hex value is rejected at write time.
- Each entry in `source_files` must be repo-relative and forward-slash
  normalized: no leading `/`, no `..` components, no backslash or NUL; the set
  must be non-empty.

Returns `{ "success": true, "drawer_id": ..., "wing": <repo>, "room": "code-maps" }`.

### `code_map_load`

Retrieves the stored code map for an area and returns its freshness status.

```json
{
  "repo": "/absolute/path/to/repo",
  "area": "src/collab",
  "turn_id": "task-3"
}
```

The response carries `found` (bool) and a `freshness` object whose `verdict`
field is one of:
- `fresh` — the map was built at the current `HEAD`. Use it as a
  WHERE-to-look pointer; verify load-bearing details against actual source.
- `stale` — `HEAD` has advanced since the map was built. The `freshness`
  object includes a `changed_files` list. Re-read only those files, then call
  `code_map_write` to refresh before proceeding.
- `rescout_required` — no map exists (or it cannot be verified). Scout the
  area and call `code_map_write` to create one.

### `code_map_status`

Returns the freshness status and metadata for a stored map without loading
its full content. Useful for a quick pre-flight check before deciding whether
to load or re-scout.

```json
{ "repo": "/absolute/path/to/repo", "area": "src/collab" }
```

### Lazy first-touch worker flow

```
code_map_load(repo, area, turn_id)
  ├─ fresh             → use map as exploration pointer; verify details in code
  ├─ stale             → re-read changed_files; code_map_write to refresh; proceed
  └─ rescout_required  → scout area (read files, trace paths); code_map_write; proceed
     / not found
```

**Re-verify caveat:** Maps are WHERE-to-look pointers, not authoritative
documentation. Before relying on any load-bearing detail — function
signatures, type invariants, call-site counts — re-verify against the actual
source. Never treat a map entry alone as a contract-level claim.

### Exploration-token attribution

Each `code_map_load` and `code_map_write` call emits a `source='mcp_response'`
`token_usage` row with `map_status`, `turn_id`, and `area` set. `map_status` is
`map_hit` **only** when `code_map_load` returns a found map with verdict
`fresh`; every other case — a `stale` load, a `rescout_required`/absent load,
and every `code_map_write` — is tagged `map_miss`. `code_map_status` does NOT
emit an attribution row (it is a metadata-only pre-flight check, not an
exploration call). `turn_id` is read from the top-level MCP request arguments
by the server layer, so callers must pass it as a top-level argument. See
`docs/METRICS_SPEC.md` — Amendment v11 for the full schema and reporting spec.

## Validation

```bash
cargo test -p ironmem collab::
cargo test -p ironmem --test mcp_protocol
cargo test -p ironmem
cargo clippy -p ironmem -- -D warnings
```

Tool-surface smoke test:

```bash
cargo build -p ironmem --release
echo '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' \
  | env HOME=/tmp/ironmem-home IRONMEM_EMBED_MODE=noop IRONMEM_MCP_MODE=trusted \
      ./target/release/ironmem serve --db /tmp/ironmem-collab-tools.sqlite3 \
  | python3 -c "import sys,json; t=[x['name'] for x in json.load(sys.stdin)['result']['tools']]; \
      assert all(f'collab_{n}' in t for n in ['start','send','recv','ack','status','approve','register_caps','get_caps','wait_my_turn','end']), t; \
      assert 'session_handoff' in t, t; print('OK')"
```

#299 changed nothing this test asserts on: it adds no tool and no schema
property (`tokenless_admitted` is a `collab_status` *response* field, outside
the listing and its token budget), so the `tools/list` assertion list above
is unchanged by design, not by omission.

## Scope and Limits

Scope (v1 + v3):

- bounded planning (v1) and bounded coding loop (v3) through a single session
- one plan → one task list → one PR per session
- v1 planning has one copilot review round; v3 coding is strictly linear (no rounds)
- the dispatcher (always Claude) drives the single planning approval gate at
  `PlanLocked`, after `final` is on the wire and before `task_list` is
  dispatched, regardless of pilot
- the pilot owns the v3 local-audit turn after the copilot's first
  branch-scope review (`CodeReviewLocalPending`) and the final PR-creation
  turn (`CodeReviewFinalPending`)
- Claude runs the dispatcher loop; Codex-owned phases are one-shot
  dispatches that act autonomously and exit

Out of scope:

- multi-session orchestration
- parallel branches / concurrent PRs
- autonomous merge (the Claude submit worker opens the PR under the pilot's
  identity in normal flow; a human merges)
