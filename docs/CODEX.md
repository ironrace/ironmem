# Codex Guide

## Purpose

`ironmem` gives Codex a private, local memory that persists across sessions and is shared with Claude Code — so Codex can recall what a repository contains and what was already decided instead of re-exploring it every time. This guide explains how to set that up with Codex today, what is still missing, and how to compare it against `mempalace`.

For the bounded Claude↔Codex planning protocol, see [COLLAB.md](COLLAB.md).

## Registry-Driven Hooks and Attribution

Codex is one registered harness in the `REGISTRY` constant
(`crates/ironmem/src/harness/mod.rs`). Its `HarnessSpec` entry records:

- **`id`**: `"codex"` — used as the harness slug in metrics and hook paths.
- **`binary`**: `"codex"` — the launcher binary looked up on `PATH`.
- **`rules_file`**: `"AGENTS.md"` — the target for `ironmem write-rules --harness codex`.
- **`rules_strategy`**: `"native"` — `AGENTS.md` is written with the canonical
  block directly.
- **`client_info_aliases`**: `["codex"]` — substring matched against
  `initialize.clientInfo.name` to attribute MCP sessions.
- **`env_aliases`**: `["codex"]` — accepted by `IRONMEM_HARNESS` for test overrides.
- **`additional_context_support`**: `false` — Codex has no
  `hookSpecificOutput.additionalContext` channel, so session-start memory
  injection and UserPromptSubmit context injection are Claude Code capabilities
  only. This is a capability flag in the registry, not a hard-coded prefix
  check; future harnesses that gain the channel can set this to `true`.
- **`occupancy_support`**: `true` — Codex hook output carries token counts
  that ironmem samples into `occupancy_samples`.
- **`transcript_parser`**: `Codex` — the Codex rollup format (one
  `codex-final` row per session, cached tokens subtracted from input).

Run `ironmem harnesses --format=json` to inspect the current registry at any
time. The registry also carries `grok`, `agy` (Antigravity), and `muse` rows
(`GROK.md`/`MUSE.md` via `@AGENTS.md` import, `AGENTS.md` native for `agy`;
all `write_rules_default: false`) — backing the `ironmem grok`/`ironmem
agy`/`ironmem muse` launchers, not yet default `write-rules` targets. See
[First run: one-command launchers](../README.md#first-run-one-command-launchers)
in the main README.

## Current Support Level

What works now:

- Running `ironmem` as an MCP server over stdio with non-blocking startup (<25 ms to first response)
- Read and write MCP tools
- Semantic search
- Knowledge graph tools
- Restricted vs trusted access modes
- `mine` for workspace ingestion with incremental updates
- `hook` for session-start, stop, and precompact
- `metrics` — pure calc helpers + best-effort DB sinks shared by MCP response sizing and hook occupancy sampling (see `docs/METRICS_SPEC.md`)
- Codex plugin packaging
- Automatic migrate-or-init bootstrap on first use
- Stale `bootstrap.lock` files from crashed processes are auto-cleared on next startup
- **Symbol/import graph index** — local, offline, SQLite-backed code index for Rust and
  Python sources (migration 012); accessible via `ironmem symbols …` CLI or the
  `symbol_graph_*` MCP tools (see [Symbol Graph](#symbol-import-graph) below)

What hooks currently do on `stop` / `precompact`:

- **Transcript token persistence** — the full transcript is parsed and per-turn agent token usage
  is written as `source='transcript'`, `estimated=false` rows in `token_usage`. One row per distinct
  `message.id` for Claude stream-json; one cumulative row (`codex-final`) for Codex rollouts (cached
  tokens subtracted from input per §12 2026-06-20). Idempotent: re-running the same hook input
  does not double-count. Runs under `IRONMEM_METRICS` gate only, decoupled from `allows_writes`
  (same §113 pattern as occupancy sampling). See METRICS_SPEC.md §12 2026-06-20 for the full
  accounting rules and idempotency key format.
- **Occupancy sampling** — the last assistant message's input + cache_read token counts are sampled
  into `occupancy_samples` and merged into `session_summary`. Runs under `IRONMEM_METRICS` gate,
  decoupled from `allows_writes` (issue #113).
- **Transcript review capture** — assistant messages in the transcript are scanned in reverse
  chronological order for code-review-like content (severity labels, file references, decision
  keywords). The most recent review-like assistant message is stored as a drawer in the
  `reviews/` wing so it can be recalled in future sessions. Gated by `allows_writes`.
- **Metadata diary entry** — a structured summary line is written to the diary recording the hook
  name, harness, session ID, working directory, and transcript path, plus the review room if a
  review was captured. Gated by `allows_writes`.
- **Incremental re-mine** — workspace files changed since the last hook run are re-embedded.
  Gated by `allows_writes`.

`user-prompt-submit` (Claude Code only) — occupancy sampling only (no transcript token persistence;
no real message id is available in UPS).

What does not work yet:

- Hook behavior does not yet build a rich LLM-written session summary from transcript content

## Build

From the repo root:

```bash
scripts/install-ironmem.sh
~/.ironrace/bin/ironmem setup
```

`setup` prepares the embedding model under the default model cache. On a fresh machine it may download the model.

## Git Pre-Commit Hook

This repo includes tracked Git hooks so Codex, Claude Code, and manual terminal workflows all hit the same local gates.

Enable it once per clone:

```bash
bash scripts/install-git-hooks.sh
```

The installer sets `core.hooksPath=.githooks` and writes fallback shims under
`.git/hooks/` to catch stale local hook bodies.

The hooks are diff-aware:

- collab protocol/template changes run the collab template lint
- Rust/workspace changes run fmt and clippy on commit, then workspace tests on push
- docs changes (`*.md`, any path under `docs/`) and inert config/data changes
  (`*.json`/`*.jsonc`/`*.jsonl`/`*.yaml`/`*.yml`/`*.sh`/`*.csv`, any
  path under `site/`, or any path under `benchmarks/`) skip heavy local
  gates -- *outside a harness plugin root*, no gate parses, executes, or
  otherwise inspects those formats. `benchmarks/` is inert as a whole tree,
  including its Rust source: every crate there is workspace-`exclude`d, so
  no cargo gate compiles, lints, or formats it
- `.github/` is inert for the same reason and no other: no gate reads it, so
  escalating a workflow edit would run cargo gates that cannot parse YAML.
  CI is its own backstop
- a path under a harness plugin root (`.claude-plugin/`, `.codex-plugin/`,
  `.agy-plugin/`, `.grok-plugin/`, `.muse-plugin/`, or any future `.<name>-plugin/`) is
  NOT inert, even though its content is JSON/shell/Markdown: `cargo test
  --workspace` reads `plugin.json`/`hooks.json`/`.mcp.json` and asserts
  `plugin.json`'s version matches `Cargo.toml` (`plugin_metadata.rs`),
  parses `hooks/hooks.json`'s `UserPromptSubmit` command (`hook.rs`),
  requires the plugin's `bin/ironmem-mcp.sh` and `plugin.json` to exist
  (`packaging.rs`'s `REQUIRED_ASSETS` is a fixed literal list, identical for
  every harness, never `<id>`-templated), requires `hooks/ironmem-hook.sh`
  when the registry's `plugin_ships_hooks` is `true` and forbids `hooks/` and
  `hooks.json` when it is `false` (Antigravity, whose hooks the installer
  writes), and parses review-agent Markdown
  frontmatter (`plugin_metadata.rs`'s lean-profile guard) -- so these paths
  escalate to running every gate declared for the phase, the same as any
  other gate-covered change
- any other path (including an unrecognized extension, or a
  `crates/*/migrations/*.sql` change -- `include_str!`'d into the binary and
  replayed by `cargo test`'s migration tests, so a real gate *does* catch a
  defect there) escalates to running every gate declared for the phase,
  fail-closed

### `run_git_hook.py`: collect → resolve → execute

`scripts/run_git_hook.py` is the diff-aware dispatcher both hooks delegate to.
It is only the wiring: `main(phase)` joins three layers that live in the
`scripts/git_hook/` package, each with one job and no layer reaching
backwards — the resolver never shells out, the collector never decides which
gates run, the executor never re-derives what the resolver already decided:

| Layer | Module | Entry point | Impure? | Job |
|---|---|---|---|---|
| Collect | `git_hook.collect` | `collect_pre_commit_changes()` / `collect_pre_push_changes(stdin)` | Yes — the only place the fail-closed `_run_git`/`_git_diff_paths_z` helpers are called | Turn Git's own diff output into a `ChangeSet`. Decides nothing about which gates run. |
| Resolve | `git_hook.manifest` | `resolve_gates(phase, changes)` | No — pure and total | Turn `(phase, ChangeSet)` into the tuple of `Gate`s to run, in `GATES` declaration order. No I/O, no env, no clock, no subprocess. Also owns `SURFACES`/`classify_path` and the `GATES` manifest itself. |
| Execute | `git_hook.execute` | `execute_gates(phase, changes)` | Yes — runs subprocesses | Call `resolve_gates` exactly once, then run each selected gate with a hardened `subprocess.run`, printing one line per gate (`run` / `skip (...)` / `fail (...)`) and stopping at the first non-zero exit. |

`git_hook.runtime` holds the two facts both shelling-out layers share: `ROOT`
and the `GIT_*` env scrub. `_scrub_git_env` lives there rather than with the
execution layer precisely because the collection layer must pass it too —
scrubbing only outbound gate invocations would leave the Git calls that
*decide* which gates run redirectable, which fails open.

Two constraints on this package are load-bearing and easy to undo by accident:

- **`git_hook.execute` reads `manifest.GATES` / `manifest.resolve_gates`
  through the module, never via `from ... import`.** Binding them directly
  would make `monkeypatch.setattr(manifest, "GATES", ...)` patch a name the
  executor never reads, and those tests would silently exercise the real
  manifest instead of their fixture.
- **Every module here is listed in `HOOK_EXACT_PATHS`.** A new module without
  an entry would not select the hook self-test gate, so a change to the gate
  resolver would skip the gate that validates the gate resolver.
  `test_hook_exact_paths_covers_every_git_hook_module` walks the directory
  rather than trusting the list.

One more Git call site exists outside the hardened path above: `main()`
falls back to `_pre_push_manual_upstream_changes()` when the raw pre-push
stdin text itself is empty or whitespace-only — nothing piped at all. A real
`git push`-invoked hook always pipes at least one ref-update line per the
pre-push hook contract, so this fallback is genuinely unreachable from a
real push; it exists solely for a developer running
`python3 scripts/run_git_hook.py pre-push` directly with no input.

The gate is on the raw stdin text, not on the resulting `ChangeSet.paths`
being empty — that distinction is load-bearing. `git push --delete branch`
pipes real, non-empty stdin whose lines all carry an all-zero local sha;
`collect_pre_push_changes` skips every one of them (nothing to diff for a
pure ref deletion) and returns a genuinely empty, non-`unknown` `ChangeSet`
from that real piped input. Gating on `not changes.paths` instead (as an
earlier version of this dispatcher did) would have mistaken that for the
no-stdin-at-all manual-invocation case and fired the `@{u}` fallback —
diffing `@{u}..HEAD` of the *currently checked-out* branch, a range
unrelated to the ref actually being deleted. Gating on the stdin text keeps
the fallback reachable only from genuine manual invocation.

That fallback resolves `@{u}` and diffs it through the separate, unhardened
`git()` helper, not `_run_git`/`_git_diff_paths_z`. That's deliberate, not
an oversight: it's a best-effort convenience for invocation outside Git's
stdin contract, kept unchanged from the pre-refactor fallback, and is not
part of the fail-closed contract this section otherwise describes.

#### The `ChangeSet` fail-closed interface

```python
@dataclasses.dataclass(frozen=True)
class ChangeSet:
    paths: tuple[str, ...]
    unknown: bool
    reason: str | None
```

- `paths=()` with `unknown=False` means **genuinely no changes** — nothing
  staged (pre-commit) or nothing in the pushed range (pre-push). It never
  means "collection broke."
- `unknown=True` means the collector could not determine the real change set
  — a Git subprocess call failed, pre-push stdin was malformed, a sha field
  wasn't hex, etc. `resolve_gates` treats `unknown=True` as an automatic
  escalation: **every gate declared for the phase runs**, regardless of
  `paths`. `reason` is always non-empty in this case, and `execute_gates`
  prints it first (`[git-hook] escalating: <reason>`) so a surprisingly full
  run explains itself instead of looking arbitrary.
- The subprocess boundary itself is fail-closed: `_run_git`'s success flag is
  False only when the `git` call could not be made at all (missing binary,
  undecodable output) — never based on git's own exit code, which callers
  interpret themselves — and any such failure always becomes
  `ChangeSet(unknown=True, ...)`, never a raised exception out of collection.

#### Classification table

`classify_path(path)` is pure and total (never raises, regardless of input
shape) and returns one of:

| Surface id | Predicate | Matches |
|---|---|---|
| `rust_workspace` | `is_rust_path` | `.rs` files, `Cargo.toml`/`Cargo.lock`/`build.rs`, anything under `.cargo/` — **except** anything whose leading `/`-split segment is `benchmarks`, whose crates are all workspace-`exclude`d and therefore untouched by `cargo fmt --all`/`clippy --workspace`/`test --workspace` |
| `collab_protocol` | `is_collab_protocol_path` | collab command/prompt/template files (`COLLAB_EXACT_PATHS`, `.claude-plugin/prompts/collab-turn-*`, `tests/collab_turn_templates/`) |
| `hook_self_test` | `is_hook_path` | the tracked hook scripts themselves — an exact-set membership check (`HOOK_EXACT_PATHS`), not a prefix: `.githooks/pre-commit`, `.githooks/pre-push`, `scripts/install-git-hooks.sh`, `scripts/run_git_hook.py`, `scripts/test_run_git_hook.py`, and every module in `scripts/git_hook/`. Contrast `collab_protocol` below, whose `collab-turn-*` genuinely is a prefix match. |
| `docs` | `is_docs_path` | any `.md` file, or any path whose leading `/`-split segment is `docs` — **unless** the leading segment is a harness plugin root (see below), in which case it does not match |
| `inert_config` | `is_inert_config_path` | a `.json`/`.jsonc`/`.jsonl`/`.yaml`/`.yml`/`.sh`/`.csv` file, any path whose leading `/`-split segment is `site`, or any path whose leading `/`-split segment is `benchmarks` (the whole tree: those Cargo crates are workspace-`exclude`d, so no cargo gate compiles, lints, or formats them) — **unless** the leading segment is a harness plugin root, in which case it does not match. HTML is not globally inert: the dashboard's `index.html` is compiled into the Rust binary. |
| `UNKNOWN` | *(fallback — not in `SURFACES`)* | an unsafe-shaped path, or a path that matches no declared surface |

`is_gate_covered_plugin_path` (checked first inside both `is_docs_path` and
`is_inert_config_path`) matches any path whose leading `/`-split segment has
the shape `.<name>-plugin` — `.claude-plugin`, `.codex-plugin`,
`.agy-plugin`, `.grok-plugin`, `.muse-plugin`, and any future one. Every one of those
directories' JSON, shell assets, and agent Markdown is read by `cargo test
--workspace` (`plugin_metadata.rs`'s `read_json`/
`plugin_versions_match_cargo_toml`/`claude_review_agents_advertise_lean_
profile`, `hook.rs`'s `hooks.json` parse, `packaging.rs`'s `REQUIRED_ASSETS`
existence check for the literal `bin/ironmem-mcp.sh` and `plugin.json`, plus
`hooks/ironmem-hook.sh` when `plugin_ships_hooks` is `true` and the absence
of `hooks/` and `hooks.json` when it is `false`), so a path inside one is
gate-covered, not inert, and must classify
`UNKNOWN` (escalate) instead. A look-alike segment like
`.claude-plugin-backup` does not match — the check is a whole-segment
`endswith("-plugin")`, not a substring test, so it stays classified by the
ordinary docs/inert-config rules.

`docs` and `inert_config` are declared, first-class entries in `SURFACES` —
**not a fallback** — and that distinction is the point of the feature: an
all-docs/all-inert-config, all-safe-shape change classifies cleanly and
selects only `always` gates (none exist in today's manifest), which is
cheaper and more precise than the `UNKNOWN` path. Both are declared after
every specific surface (`rust_workspace`, `collab_protocol`,
`hook_self_test`), so a path that would otherwise match one of their
generic patterns — `scripts/install-git-hooks.sh` is a `.sh` file, exactly
the kind `inert_config` matches — still classifies to the specific surface
it belongs to, because `SURFACES` is checked in declaration order and the
first match wins. `UNKNOWN` is the true fallback, returned only when a path
is unsafe-shaped (absolute, contains a `..` segment, a control byte other
than `\n`, empty, starts with `-`, or isn't even a `str`) or matches no
entry in `SURFACES` at all — and, like `changes.unknown`, it escalates
`resolve_gates` to running every gate for the phase. `crates/*/migrations/
*.sql` is a deliberate example of a path that stays `UNKNOWN`: it is
`include_str!`'d into the Rust binary and replayed by `cargo test`'s
migration tests, so a real gate does catch a defect there.

#### Byte-exact paths — why stripping is forbidden

Every Git invocation in the collection layer that returns paths uses `-z`
(NUL-delimited) output (`_default_base`'s `symbolic-ref`/`merge-base` calls
are the exceptions — they return a ref name and a sha, never a path list,
so byte-exactness doesn't apply and they don't pass `-z`). That removes
`core.quotepath` escaping at the source, and —
critically — **a newline is a legal byte inside a Git filename**: with NUL as
the only delimiter, there is no delimiter newline to strip, so one is never
stripped. `_split_nul` drops exactly one trailing empty field (`-z`'s own
output framing, not path content) and touches nothing else.

`classify_path` and every surface predicate never call `.strip()`, unquote,
or case-fold a path. Rewriting an attacker-influenced path before classifying
it would let classification disagree with what Git actually staged — matching
byte-exact means what gets classified is what Git reported, never a
cleaned-up guess at it. Unsafe shapes are rejected straight to `UNKNOWN`
(which escalates to running every gate) — **never sanitized and
reclassified**.

#### How to add a gate

Two steps, nothing else:

1. Append a `Gate(...)` entry to the `GATES` tuple in
   `scripts/git_hook/manifest.py`.
2. If the gate declares a surface that has no existing example, add one to
   `_SURFACE_EXAMPLE_PATH_FOR_TEST` in `scripts/test_run_git_hook.py`.

`test_resolve_gates_reaches_every_manifest_gate` derives its parametrized
cases directly from `GATES` — it is not a hand-maintained list of gate names.
A gate added without a matching `_SURFACE_EXAMPLE_PATH_FOR_TEST` entry fails
that test loudly with a `KeyError` naming the missing surface, rather than
silently going unexercised. `GATES` order is execution order (declaration
order) and is never sorted at runtime.

#### The argv-literal rule

`Gate.argv` entries are string literals only, e.g.
`("cargo", "clippy", "--workspace", ...)`. No caller ever interpolates a
Git- or path-derived value (a changed filename, a sha, a branch name) into a
gate's `argv`. `execute_gates` runs
`subprocess.run(list(gate.argv), shell=False, ...)` with the argv taken
verbatim from the manifest, so the set of commands the hook can ever run is
fixed at manifest-authoring time — never influenced by what's in the diff.

#### The `GIT_*` environment scrub

`execute_gates` runs every gate with `env=` built by `_scrub_git_env`, which
drops every `GIT_*`-prefixed variable except an explicit keep-list
(`GIT_ASKPASS`, `GIT_SSH`, `GIT_SSH_COMMAND`, `GIT_TERMINAL_PROMPT`,
`GIT_TRACE*`). This exists because a pre-push hook exporting
`GIT_DIR`/`GIT_INDEX_FILE`/`GIT_WORK_TREE` let a `cargo test` tempdir Git
fixture inherit them and commit into the real repository (PR #186) — those
variables redirect a child Git invocation at a *different* repo/worktree/
index, and are always stripped.

`GIT_CONFIG_*` is deliberately **not** on the keep-list. `GIT_CONFIG_COUNT` +
`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` are the documented equivalent of
`git -c <key>=<value>` for arbitrary config — including `core.worktree`, the
config equivalent of `GIT_WORK_TREE` that this same scrub strips above. A
caller could otherwise set `GIT_CONFIG_COUNT=1
GIT_CONFIG_KEY_0=core.worktree GIT_CONFIG_VALUE_0=/real/repo` and reproduce
exactly the redirection this scrub exists to prevent, through the front
door. The keep-list is an allowlist, not a denylist: anything `GIT_*`-
prefixed that isn't explicitly named or prefix-matched is dropped, including
variables not yet invented.

#### Staged deletions are in scope

`collect_pre_commit_changes` runs `git diff --cached --name-only -z` with no
`--diff-filter`. `--diff-filter=ACMRTUXB` (which would exclude deletions) is
deliberately absent — deleting a `.rs` file or `Cargo.toml` is exactly the
kind of change that should still trigger the Rust gates. This is a ratified
decision, not a lost flag.

## Manual Codex MCP Setup

Add a server entry to your Codex MCP config.

Example `~/.codex/config.toml` fragment (one in-process server per client —
always works, no other moving parts):

```toml
[mcp_servers.ironmem]
command = "/absolute/path/to/.ironrace/bin/ironmem"
args = ["serve"]

[mcp_servers.ironmem.env]
IRONMEM_MCP_MODE = "trusted"
```

If Codex shares this repo with other MCP clients (Claude Code, a dashboard,
…), point Codex at the shared daemon proxy instead so they all use one
DB/embedding-model:

```toml
[mcp_servers.ironmem]
command = "/absolute/path/to/.ironrace/bin/ironmem"
args = ["serve", "--connect", "/absolute/path/to/.ironrace-memory/hook_state/daemon.sock"]

[mcp_servers.ironmem.env]
IRONMEM_MCP_MODE = "trusted"
```

The daemon is spawned automatically on first connect (single-flight, so
multiple clients racing to start it still converge on one), and shuts itself
down after `IRONMEM_DAEMON_IDLE_SECS` (default 300s) of no connections. `ironmem
codex` already writes this form for you, and upgrades a pre-existing bare
`["serve"]` entry in place. See
[Shared Daemon Mode](../README.md#shared-daemon-mode) in the main README for
the full flag/env-var reference, the fallback guarantee, and security notes.

### Concurrent Collab Attribution

One shared daemon can host concurrent Collab sessions for different
repositories and branches. Attribution is scoped to `(repo_path, branch)`, so
only a second live session in the same scope is refused; independent repos do
not need separate daemons. Missing and ended bindings self-heal only in their
matching scope.

`CodingComplete` releases the scope's start slot while it awaits the
`collab_end` completion attestation. A `CodingFailed` session keeps its slot:
it remains resumable and cannot be stranded by a replayed start.

Use `status` to inspect bindings. `active_collab_sessions` is a deterministic,
sorted array of `{repo_path, branch, session_id}` records. The compatibility
field `active_collab_session_id` is populated only when exactly one scope is
active; it is `null` with zero or multiple scopes:

```json
{
  "active_collab_sessions": [
    {"repo_path":"/work/api","branch":"main","session_id":"sess-api"},
    {"repo_path":"/work/web","branch":"feature/ui","session_id":"sess-web"}
  ],
  "active_collab_session_id": null
}
```

Collab tool response metrics use each tool call's explicit session ID. An
unscoped call is stamped only when exactly one Collab scope is live; with
multiple scopes it is deliberately unstamped rather than attributed to the
wrong session.

**Access mode is daemon-process-global, not per-client.** `IRONMEM_MCP_MODE`
is read once, from whichever process's environment happened to spawn the
shared daemon first. Every OTHER client that later connects to that same
daemon gets that mode too, even if ITS OWN `IRONMEM_MCP_MODE` env differs —
there is currently no per-connection access-mode override. If you need
different clients to have different access modes, give them separate sockets
(`IRONMEM_DAEMON_SOCKET` or `--listen`/`--connect` pointed at distinct paths)
rather than relying on per-client env with a shared daemon. Because access
mode cannot be scoped per-client, review sub-agents get their lean tool
profile client-side instead; see `docs/REVIEW_AGENT_PROFILE.md`.

Leave `IRONMEM_DB_PATH` unset to use the shared default store
(`~/.ironrace-memory/memory.sqlite3`). Set it only when you want an isolated
store — for example a project-local path, or a Codex-only database as shown in
the isolation section below.

## Manual Validation

After registering the MCP server, validate the basics:

1. Start Codex and confirm the server appears in MCP listings.
2. Call `status`.
3. Add a small drawer with `add_drawer`.
4. Search for it with `search`.

## Shared Memory Across Harnesses

Codex and Claude Code share the **same database by default** (`~/.ironrace-memory/memory.sqlite3`). Memory written during a Claude session is immediately visible in Codex, and vice versa.

The database is kept up to date automatically through hooks:

| Hook | What happens |
|------|-------------|
| `session-start` | Bootstrap if first run. Trusted hooks mine an unindexed workspace. On the Claude Code harness, also emits a compact memory-status block via `hookSpecificOutput.additionalContext` (drawer/wing/room counts, active collab session + phase, last-diary pointer, `MEMORY_PROTOCOL`, and a line telling the model to say "ironmem tools failed to load" when no ironmem tools reached it); Codex receives no such output (silent degrade) |
| `user-prompt-submit` | Claude Code only — bounded local BM25/KG/diary recall with optional ready-daemon hybrid vector recall and context injection (see below). Codex registers no UserPromptSubmit hook |
| `stop` | Persist measured transcript token rows and occupancy samples under `IRONMEM_METRICS`; persist session summary to diary and re-mine changed files when writes are allowed. Claude Code only: after a commit, push or PR, or 5+ file edits since the last ironmem save, block the stop once and ask for a handoff drawer (`IRONMEM_HANDOFF_NUDGE=0` disables) |
| `precompact` | Persist measured transcript token rows and occupancy samples under `IRONMEM_METRICS`; snapshot pending session context and re-mine changed files when writes are allowed |

### Optional background mining

On Unix, run `scripts/install-ironmem.sh --hook-mining` for a non-plugin
Claude Code install. It adds or upgrades standard Stop and PreCompact
commands. For custom commands, prefix the program with
`IRONMEM_HOOK_MINING=1` (`true` and `yes` also work). Remove the prefix
and any inherited opt-in to turn it off. Leave `IRONMEM_MCP_MODE` unset.
Explicit `read-only` and `restricted` disable mining, while `trusted`
keeps synchronous mining. This opt-in grants no other hook writes.

The plugin defaults to `trusted`. On populated stores the background route
leaves model and index loading out of the hook. Empty stores may still
need bootstrap. The worker mines changed UTF-8 code, docs and
configuration under the hook's `cwd`. It skips ignored, binary, empty and
oversized (>512 KiB) files, hidden paths by default, common build and
dependency directories and links outside the workspace. Set
`IRONMEM_MINE_HIDDEN=1` on the hook to include hidden paths. It rejects home,
its ancestors, protected system folders and ironmem's data directory, and
hidden folders in home such as `~/.config`, except a Git repository inside
one (`~/.codex/worktrees/<name>`). If the worker cannot read an ignore file,
or one is over 1 MiB, it skips the affected directory and its contents and
reports an incomplete scan.

Each hook waits up to 250 ms to request work. One worker per store exits
when idle or after 10 minutes, with a default 60-second pause after
writes (`IRONMEM_HOOK_MINING_INTERVAL_SECS`, at most 300). Each folder gets 50,000 walk entries, a budget of 64 files, 128
chunks or 20 seconds (the first file can finish), and up to 256 removals
on complete, nonempty scans.

Later hooks continue partial runs. Check `ironmem doctor` for the last
successful run and remaining files under `hook_mining`, and the newest
mined row under `mined_rows`. Follow the indicated worker log on failures.
Use `ironmem mine <dir>` to seed a large tree or catch edits that kept the
same size and modification time.
Review file symlinks first. Manual mining follows them even when they
point outside the workspace.

### UserPromptSubmit recall (Claude Code only)

On every prompt with enough content (below), ironmem runs bounded, fail-closed
recall and injects sanitized untrusted-memory matches into `hookSpecificOutput.additionalContext`. The local
path uses FTS5/BM25, then optional KG-triple and diary recall; it never loads
the embedder. Codex registers no UserPromptSubmit hook.

Each drawer and diary line carries the drawer's `id`
(`- source="wing/room" id="..." excerpt="..."`), so `get_drawer` with that id
opens a hit whose short excerpt doesn't answer the question. This includes ids the
ChromaDB migration kept as they were (usually `drawer_<wing>_<room>_<hex>`, but
with no charset or length limit): `get_drawer`, `delete_drawer` and
`add_drawer`'s `supersedes` accept any id string. The line writes the id as a
JSON string, so decode it before passing it on. It is escaped further than the
excerpt beside it: characters that draw nothing or draw a blank (zero-width,
bidi and other format characters, variation selectors, every space but the
plain one) come as `\u` escapes, so they show on the line instead of hiding in
the id.

Ids match exactly. When an id that matches no drawer isn't 32 lowercase hex
characters, the one shape ironmem writes itself, the answer says so:
`get_drawer` (`found: false`) and `delete_drawer` (`success: false`) add a
`hint`, and `add_drawer`, for which a `supersedes` that names no drawer is an
error, ends its "predecessor drawer not found" message with the same text. A
line whose id is over 256 bytes carries no id, so one imported row can't flood
the prompt. KG triple lines are not drawers and have no id.

Recall stays quiet unless the prompt gives it something to go on:

- A prompt with fewer than two content words (`yes`, `go ahead`, `deploy`, `да`)
  skips recall entirely, KG and diary included. Function words and common replies
  don't count as content; verbs that name what a short prompt is about (`use
  pgbouncer`, `stop hook`) do. In a script written without spaces (Chinese,
  Japanese, Thai and the like) one run of at least four characters is enough.
- The current workspace's memory is preferred, in order: the checkout's, then the
  repository's, where handoffs and the main checkout's files are. The two differ
  only in a linked worktree, whose own scope also holds what was filed in the
  repository's wing, so its handoffs and decisions rank with the worktree's files
  rather than behind them. Each is every file mined from under its directory,
  whatever wing mining gave it, plus what was filed by other means in the wing named
  for that directory. Below a non-Git root a mined file's wing is its first
  directory, so `docs/a.md` in `/notes` is in wing `docs` and counts as `/notes`'
  memory, as does a Git subdirectory mined on its own. A mined file counts only
  where it was mined from: another workspace's `docs` doesn't, nor does
  `/other/notes/b.md`, though mining `/other` puts it in wing `notes`. A checkout
  nested in the directory and mined on its own, such as a linked worktree under
  `.claude/worktrees/` or a repository the parent ignores, keeps its files: they
  are its memory, not the parent's. A subdirectory
  of a Git checkout counts as the checkout when the checkout tracks a file in it; one
  it tracks nothing in, such as a project under a `$HOME` kept in Git for dotfiles,
  is its own workspace, as is any directory outside Git. `GIT_CEILING_DIRECTORIES`
  is honored. A directory named for a wing every project shares (`diary`,
  `reviews`, `autopilot`, `ironrace-memory`) doesn't own that wing.
- A workspace with memory, meaning any row that is part of it, recallable or not,
  never gets other projects' drawers. One with none does, when the prompt has at
  least three content words. With no workspace (no `cwd`), every wing is searched,
  under the same three-word bar.
- KG triples and the shared diary are not scoped by workspace: an entity the prompt
  names is recalled from any project's triples, and a matching entry in the
  `diary` wing, which every project's `diary_write` uses by default, is injected
  whichever project wrote it.
- Operational rooms (`collab-plans`, `collab-task-lists`, `collab-checkpoints`,
  `collab-drafts`, `collab-messages`, and Autopilot's `backlog-lineage`) and the
  diary entries hooks write for themselves (`Hook stop ran ...`) are never
  injected, however they were found. Code reviews the Stop hook captures stay
  recallable.
- A diary entry is injected only when its excerpt, as injected, shares at least
  two content words with the prompt, and at least three in ten of the words of
  whichever is shorter, the prompt or the excerpt, so a long prompt's common words
  aren't a match. That holds whether a search found the entry or it is among the
  newest 50 injectable entries, which are checked on every prompt.
- Text duplicated across wings, or between a search hit and a diary entry, is
  injected once: the best-ranked copy is kept and the next hit takes the other's
  slot. A dropped copy doesn't count against the diary limit.
- When the workspace path can't be resolved, or Git fails for a workspace inside a
  checkout, recall is skipped for that prompt, and a recall that fails or runs
  over the budget logs a warning rather than reading as "nothing relevant".

Known limits: the thresholds above (two content words, three to reach other
projects or to search with no workspace, the 50-entry diary scan) are fixed, not
tunables. A nested checkout is told apart from the parent only once it has been
mined on its own, and only while its `.git` is there. BM25 matches only rows
containing every word of the prompt. A non-Git subdirectory of a mined non-Git root
doesn't see the root's other files ([#388](https://github.com/ironrace/ironmem/issues/388)),
and a non-Git `$HOME` used directly as the workspace takes in everything mined
below it ([#389](https://github.com/ironrace/ironmem/issues/389)). A new
subdirectory of a checkout counts as its own workspace until a file in it is
added to Git.

Hybrid vector recall is opt-in. It only borrows a ready shared daemon over its
Unix socket. The hook never initializes, starts, or warms a daemon, and never
opens the daemon database or embedder. A missing/unready daemon, deadline,
malformed/error response, DB/lock failure, empty result, or overall hook
timeout falls back to local BM25/KG/diary recall or emits no context. The hook
exits successfully on these ordinary fallbacks.

With hybrid enabled, shared-daemon search work may continue after the hook
abandons its read. If daemon LLM reranking is enabled (`IRONMEM_RERANK`, read
by the daemon process), that work can incur reranking latency and
API/subprocess cost for each prompt — and send the prompt text to that
backend — even when the hook falls back or injects nothing.

Hybrid recall is a no-op on non-Unix platforms, and restricted
`IRONMEM_MCP_MODE` suppresses all recall injection. Fusion reuses the shared
pipeline's weighted RRF, so `IRONMEM_RRF_K` and `IRONMEM_BM25_SPARSE_THRESHOLD`
also shape the injected set; those two are process-cached rather than fresh-read.

Tunables (all fresh-read per invocation):

| Variable | Default | Semantics |
|---|---:|---|
| `IRONMEM_PROMPT_HOOK_BUDGET_MS` | `150` | Whole-hook wall-clock budget in ms; non-positive/unparseable → `150`, capped at `1000`. |
| `IRONMEM_PROMPT_RECALL_HYBRID` | off | `1`, `true`, or `yes` enables ready-daemon vector recall; other values are off. |
| `IRONMEM_PROMPT_HOOK_HYBRID_BUDGET_MS` | `60` | Hybrid vector-request budget in ms, and how long the hook waits for the answer; non-positive/unparseable → `60`, and the effective request is bounded by the outer budget/reserve. |
| `IRONMEM_PROMPT_HOOK_HYBRID_LIMIT` | `5` | Vector candidates considered; clamped to `1`–`10`. A reply with more rows than this is out of contract and ignored. |
| `IRONMEM_DAEMON_SOCKET` | `<state_dir>/daemon.sock` | Daemon borrowed for hybrid recall. Must be the socket itself (symlinks rejected); missing/non-socket → local fallback. |
| `IRONMEM_PROMPT_HOOK_MAX_HITS` | `3` | Maximum fused vector/BM25 memory excerpts injected per prompt; clamped to `1`–`3`. |
| `IRONMEM_PROMPT_HOOK_MIN_SCORE` | `0.0` | BM25 floor; higher is stricter. `0.0` allows any FTS `MATCH` result. |
| `IRONMEM_PROMPT_HOOK_SUMMARY_MAX_BYTES` | `120` | Byte cap per BM25 one-line excerpt. |
| `IRONMEM_PROMPT_HOOK_KG` | on | `0`, `false`, or `no` disables KG recall; other values use enabled default. |
| `IRONMEM_PROMPT_HOOK_KG_MAX_TRIPLES` | `3` | KG triples injected; clamped to `1`–`5`. |
| `IRONMEM_PROMPT_HOOK_DIARY` | on | `0`, `false`, or `no` disables diary recall; other values use enabled default. |
| `IRONMEM_PROMPT_HOOK_DIARY_MAX` | `1` | Diary excerpts injected, counting only entries that match the prompt; clamped to `1`–`3`. |
| `IRONMEM_PROMPT_HOOK_DIARY_LINE_BYTES` | `120` | Byte cap per diary line. |

The hook also supports `IRONMEM_CONTEXT_NOTICE` (default on; `0`, `false`, `no`,
or `off` disables context occupancy notices while keeping per-prompt recall and
occupancy metric sampling active), `IRONMEM_CONTEXT_WARN_PCT` (default `0.60`),
and `IRONMEM_CONTEXT_HANDOFF_PCT` (default `0.80`) for occupancy notices. Each must
be finite and in `0.0..=1.0`; if either is invalid, or resolved `warn >=
handoff`, the invalid value or both values respectively revert to defaults.
`IRONMEM_CONTEXT_WINDOW` (default `200000`) is the positive token denominator;
invalid/non-positive values use the default. `IRONMEM_METRICS` is the separate
metrics-write kill switch: unset/on by default, and `0`, `false`, `no`, or `off`
disable metric writes.

Incremental mining uses a SHA-256 manifest to reuse unchanged embeddings.
Trusted Stop still took a median 10.69 seconds on 2,000 unchanged files
with 40,000 seeded rows in the [baseline](BENCHMARKS.md#stop-and-precompact-latency-before-deferred-mining-418).
Background mining lets the hook return before rows arrive. The next
unfiltered search after writes can still wait for an index rebuild
([measurements](BENCHMARKS.md#background-mining-cost)).

SQLite WAL mode allows both harnesses to access the store concurrently without locking conflicts.

**Isolation:** To give a harness its own store, set `IRONMEM_DB_PATH` in its plugin config:

```toml
# Codex-only store
[mcp_servers.ironmem.env]
IRONMEM_DB_PATH = "~/.ironmem/codex.sqlite3"
```

```json
// Claude Code-only store — in .claude-plugin/.mcp.json env block
"IRONMEM_DB_PATH": "/Users/you/.ironmem/claude.sqlite3"
```

## Startup Behavior

`ironmem serve` uses a two-phase init so the harness is never left waiting at startup:

| Phase | What happens | Typical time |
|-------|-------------|--------------|
| Phase 1 | DB open + schema migration | ~50 ms |
| Phase 2 | ONNX model load + auto-bootstrap + mine (background thread) | 5–120 s |

`search` (embedding-dependent but read-shaped) returns `{"warming_up": true, "results": []}` immediately while Phase 2 is still in progress. The abeval driver polls `status` until `readiness` is `"ready"`, and aborts immediately on `"failed"` rather than waiting out its timeout. (The older `scripts/benchmark_*.py` harnesses still poll the `warming_up` bool; they remain correct on the happy path, but a terminal startup failure costs them their full poll deadline before it surfaces.) If startup fails terminally, `search` returns `isError: true` instead of the soft body — "available shortly" would be a promise the server cannot keep, and an empty result set would read as "no matches" rather than "no search". Write-shaped tools (`add_drawer`, diary writes, `code_map_write`) do NOT return that soft body — they block until readiness resolves, bounded by `Config::write_readiness_timeout()` (default 90 s, override via `IRONMEM_WRITE_READINESS_TIMEOUT_SECS`), then perform the real write, or return `isError: true` if readiness resolves failed or the timeout expires. This keeps a success-shaped tool result equivalent to "the write happened."

When ready, the default `search` response is an excerpt-plus-reference shape:
each result has a bounded query-aware `excerpt`, a stable `id`, and the
response has `content_mode: "excerpt"`. Pass `full:true` for bounded
full-content search results, subject to the existing per-field and aggregate
response caps; that response reports `content_mode: "full"`. To retrieve the
complete body, call `get_drawer` with the result's `id`.

`status` is the diagnostic endpoint and stays answerable in every state, including a failed one. `readiness` (`"ready"` / `"warming_up"` / `"failed"`) is what distinguishes "keep polling" from "this server is not coming up"; `readiness_error` carries the client-facing reason when `readiness` is `"failed"`, and is `null` otherwise. A client that sees `readiness: "failed"` must treat it as terminal and restart the server rather than keep polling.

```json
// status response during warmup
{"warming_up": true, "readiness": "warming_up", "readiness_error": null, "total_drawers": 0, ...}

// status response once ready
{"warming_up": false, "readiness": "ready", "readiness_error": null, "total_drawers": 42, ...}

// status response after a terminal startup failure — restart required
{"warming_up": true, "readiness": "failed", "readiness_error": "<reason>", "total_drawers": 0, ...}
```

Requests on a single connection are pipelined, for both the stdio transport and daemon connections, so a write parked on the readiness gate does not head-of-line block later requests on that connection. Reads may be answered out of request order; clients match responses to requests by `id`, so order is not significant.

Mutations are held to their arrival order and run one at a time per connection. The guarantee is that **no mutation executes after a mutation that was refused on the same connection**: once a write is refused for backlog overflow (more than 64 queued), later writes on that connection are refused until the backlog drains, so a refused write can never be stepped over. Reads are never refused by this rule.

A write is classified by its arguments, not just its name: `collab_recv` with `auto_ack: true` acks the messages it returns, and any collab call carrying a `handoff_token` claims the generation lease. Both count as writes for ordering and for `IRONMEM_MCP_MODE` gating — in read-only mode the mode gate lets a plain `collab_recv` through, while `auto_ack: true` is refused rather than silently downgraded. Passing the mode gate is not sufficient on its own: a session already handed off (generation > 0) cannot be read without a `handoff_token`, and presenting one is itself a write, so a read-only client can follow a session from generation 0 but cannot attach to one after a handoff.

## Operational Notes

- The binary default is `read-only` — running `ironmem serve` without setting `IRONMEM_MCP_MODE` disables all write tools. The plugin wrapper scripts default to `trusted` so plugin users are unaffected.
- `IRONMEM_MCP_MODE=trusted` enables writes (required for normal plugin use).
- `IRONMEM_MCP_MODE=read-only` disables write tools (binary default).
- `IRONMEM_MCP_MODE=restricted` disables writes and redacts sensitive returned content.
- Mining skips hidden files and directories by default. Set `IRONMEM_MINE_HIDDEN=1` only when you explicitly want dot-paths indexed.
- `IRONMEM_EMBED_MODE=noop` disables the ONNX embedder entirely (useful for process-level tests or smoke runs without the model). The noop embedder writes all-zero vectors, which are kept out of the vector index, so search over drawers it wrote is keyword-only.
- `IRONMEM_AUTO_BOOTSTRAP=0` disables the automatic bootstrap on `serve` start.
- `IRONMEM_DISABLE_MIGRATION=1` disables the first-run mempalace migration.
- `IRONMEM_WRITE_READINESS_TIMEOUT_SECS` (default `90`) — how long a
  write-shaped tool waits for readiness before returning `isError: true`.
  Clamped to a 24-hour maximum; unparseable values fall back to the default.
- `IRONMEM_DAEMON_SOCKET` overrides the shared daemon's default socket path
  (`<state_dir>/daemon.sock`, i.e. `~/.ironrace-memory/hook_state/daemon.sock`).
- `IRONMEM_DAEMON_IDLE_SECS` (default `300`) — seconds an idle shared daemon
  (zero active connections) waits before shutting itself down.
- `IRONMEM_NO_DAEMON` — set to any value other than empty/`0`/`false`/`no` to
  disable `serve --connect`'s auto-spawn (equivalent to always passing
  `--no-autospawn`); see [Shared Daemon Mode](../README.md#shared-daemon-mode).

## Codex Packaging Gap

`ironmem` now ships a `.codex-plugin/` directory with:

- `plugin.json`
- `hooks.json`
- `commands/collab.md`, the Codex `/collab` slash-command shim
- wrapper scripts for the MCP server and hooks
- Codex-specific README content
- protocol prompts under `prompts/`
- bundled collab skill dependencies under `skills/`

The shared collab skill dependencies are bundled for Claude Code under `.claude-plugin/skills/`.
`scripts/install-ironmem.sh` installs the Codex command into `$CODEX_HOME/commands`
(default `~/.codex/commands`), the Codex protocol prompts into `$CODEX_HOME/prompts`
(default `~/.codex/prompts`), the Codex skills into `$CODEX_HOME/skills`
(default `~/.codex/skills`), and the Claude copies into `$CLAUDE_HOME/skills`
(default `~/.claude/skills`). The same four skills also ship to Muse through
its managed skills store — see [docs/MUSE.md](MUSE.md).
The shared required set is:

- `iron-spec`
- `iron-plan`
- `iron-build`
- `iron-tdd`

Codex also receives `pr-review-toolkit`, which `/collab` uses during the
`CodeReviewFixGlobalPending` / `review_fix_global` turn before Codex fans
confirmed fixes out to subagents and Claude's `/ultrareview-local` audit runs.
For compact review artifacts, build the CLI with:

```bash
cargo build --features headroom-compression
```

The global review prompt attempts `ironmem review-diff --repo <repo> --base
<base> --head <head>` first, injects its output only on success, and keeps the
existing raw `git diff` as its error/feature-off/non-improving fallback. The
artifact is indexed: inspect a selected source hunk with `--expand-file <path>
--hunk <ordinal>` and continue independently reading changed source and callers.
Use repeatable `scripts/collab_baseline.py capture --review-artifact
PHASE=PATH` flags beside `ironmem report --json` to record its stable
source/artifact byte and token footer.

Existing identical files are skipped. The installer records hidden packaged
baselines under each target root's `.ironmem-bases/` directory; on later
installs it three-way merges packaged updates into locally edited skills,
agents, commands, and prompts. If no baseline exists, the target is a symlink,
or a merge conflict occurs, the local file is left unchanged and the packaged
update is written next to it as `*.ironmem-packaged` (conflict drafts use
`*.ironmem-merge-conflict`). `--skip-skills` skips this step entirely.
For Claude Code, the installer also provisions the `code-reviewer` agent used by collab's
inline review flow into `$CLAUDE_HOME/agents`.

### Codex model defaults

The bundled collab protocol uses explicit phase-based Codex routing: Luna at
`max` for implementation controllers/workers, Luna at `medium` for
exploration/docs/mechanical work, and Terra at `high` for planning and normal
review. Sol at `high` is reserved for an explicit architecture/security or
other high-risk escalation. Protocol dispatches pass the model and effort
explicitly instead of inheriting the caller's personal default.

The installer does not modify `$CODEX_HOME/config.toml` or user-defined agent
roles. Those personal settings remain available for ordinary Codex sessions;
the collab dispatcher and bundled `iron-*` skill guidance carry the repository
defaults themselves.

The hook wrapper delegates to:

```bash
ironmem hook session-start --harness codex
ironmem hook stop --harness codex
ironmem hook precompact --harness codex
```

## Install-Time Migration and Bootstrap

Current behavior:

- If the user already has `mempalace`, installation detects that state and migrates automatically
- If the user does not have `mempalace`, installation initializes a fresh store automatically
- The embedding model is prepared automatically
- The active workspace is mined automatically on first use when the plugin wrapper can infer a workspace root
- Later hook runs update memory incrementally rather than re-mining everything

## Continuous Updates

Current behavior for Codex:

- first run: bootstrap, migrate-or-init, initial mine
- `PreCompact`: save summary and ingest changed files
- `Stop`: save durable summary and ingest changed files
- later sessions: query memory first when historical context matters

## Memory Usage Guidance

`ironmem` uses a two-model flow for memory protocol rules:

- **Model A (canonical):** the source content is the
  `MEMORY_PROTOCOL` constant in `crates/ironmem/src/bootstrap.rs`, stamped as a
  managed block in `AGENTS.md`.
- **Model B (dependent):** harness-specific strategies derive dependent targets from
  the canonical rules via strategy-specific propagation (`Native`, `Import`, `Copy`).

`codex` uses Model A directly (native strategy), so the dependency file is `AGENTS.md` itself:

```bash
ironmem write-rules --harness codex
```

Codex's `AGENTS.md` after write-rules includes the canonical managed block:

```markdown
<!-- BEGIN IRONMEM MEMORY PROTOCOL -->
<!-- Managed by `ironmem write-rules`. Do not edit between these markers. -->
Before answering questions about prior work, decisions, project history, or people, check search or KG tools first. Write important durable decisions back to memory. For mutable current task/project context, use add_drawer with logical_key so the latest state overwrites stale copies instead of accumulating forever. Treat collab-plans, collab-task-lists, and collab-checkpoints as operational artifacts; prefer compact durable summaries for long-term recall and prune stale operational drawers with ironmem memory gc --dry-run before --apply.
<!-- END IRONMEM MEMORY PROTOCOL -->
```

This is explicit opt-in only; no hook or plugin path runs `write-rules` automatically.

## Memory Lifecycle

Use durable, append-only memory for decisions and facts. Use replaceable memory
for current task or project state:

- `add_drawer` without `logical_key` remains content-addressed and append-like.
- `add_drawer` with `logical_key` is key-addressed by
  wing/room/logical_key, so a later write updates the same drawer. This is the
  preferred shape for "current context" that would otherwise go stale.

Operational collab rooms are not permanent knowledge:

- `collab-checkpoints`
- `collab-plans`
- `collab-task-lists`

Run `ironmem memory gc --dry-run` to inspect stale operational drawers. Deletion
requires `ironmem memory gc --apply`. The default policy deletes checkpoint
candidates older than 60 days and unreferenced plan/task-list candidates older
than 180 days; linked plan/task-list drawers are skipped to preserve historical
collab session lookups.

## Benchmarking Against MemPalace

This repo includes a benchmark harness at `scripts/benchmark_vs_mempalace.py`.

```bash
# Full comparison (requires ~/git-repos/mempalace)
python3 scripts/benchmark_vs_mempalace.py \
  --documents 100 \
  --queries 15 \
  --runs 2 \
  --output-json /tmp/ironmem-vs-mempalace.json

# ironmem only (no mempalace required)
python3 scripts/benchmark_vs_mempalace.py --ironmem-only --documents 100 --queries 20 --runs 3

# Capture server logs for debugging startup issues
python3 scripts/benchmark_vs_mempalace.py --ironmem-only --debug-stderr
```

What is measured per backend:

| Metric | Description |
|--------|-------------|
| startup p50/p95 | Time from process spawn to `initialize` response (connect only) |
| warmup p50/p95 | Time until `status` returns `warming_up: false` (model load + bootstrap) |
| add p50/p95 | `add_drawer` latency once embedder is ready |
| search p50/p95 | `search` latency with 5-needle recall check |
| status / taxonomy / delete p50 | Auxiliary tool latency |
| search hit rate | Fraction of queries where the planted needle appears in results |
| storage (post-checkpoint) | Disk bytes after WAL TRUNCATE checkpoint |

All flags:

| Flag | Default | Description |
|------|---------|-------------|
| `--documents N` | 100 | Synthetic documents to ingest |
| `--queries N` | 20 | Searches per run |
| `--runs N` | 1 | Fresh runs per backend (storage wiped between runs) |
| `--seed N` | 42 | Dataset seed for reproducibility |
| `--ironmem-binary PATH` | `./target/debug/ironmem` | Path to ironmem binary |
| `--ironmem-model-dir PATH` | — | Override model directory |
| `--mempalace-repo PATH` | `~/git-repos/mempalace` | Path to mempalace repo |
| `--mempalace-python PATH` | current Python | Python interpreter for mempalace |
| `--ironmem-only` | false | Skip mempalace benchmark |
| `--debug-stderr` | false | Redirect server stderr to `/tmp/ironmem-*-stderr-*.log` |
| `--output-json PATH` | — | Write machine-readable results to a JSON file |
| `--keep-temp` | false | Keep temp benchmark workspace for inspection |

## Symbol/Import Graph

ironmem includes a **local, offline code index** for Rust and Python sources
(migration 012, schema v12). The index is stored in the same SQLite database as
the rest of memory — no extra process or network required.

### Supported languages (v0)

**Rust (`.rs`) and Python (`.py`) only.** Other extensions are skipped; they do
not cause errors. Supported files larger than 1 MiB are skipped with a warning.
TypeScript, JavaScript, Go, etc. are explicitly unsupported in v0.

### Persisted metadata

Only declaration metadata is stored — **no full source bodies**:

| Field | Stored? | Notes |
|-------|---------|-------|
| Symbol kind, name, qualified name | Yes | `fn`, `struct`, `class`, etc. |
| Declaration signature | Yes, ≤ 512 bytes | Declaration header with inline bodies stripped |
| Span (start line, col; end line) | Yes | |
| Visibility | Yes | `pub`, `pub(crate)`, `private`, etc. |
| Import module, symbol, alias | Yes | |
| Raw import line | Yes, ≤ 512 bytes | |
| Full source file content | **No** | Never stored |

### Edge scope (v0)

| Edge kind | Meaning |
|-----------|---------|
| `import` | file → module (from `use`/`import` statements) |
| `contains` | symbol → parent symbol (nested items) |

Cross-symbol call/reference resolution is **not available in v0** — the
`code_symbol_edges` table is created for forward-compatibility but only
`import` and `contains` edges are emitted by the indexer.

### MCP access-mode implications

| Tool | Mode requirement |
|------|-----------------|
| `symbol_graph_index` | **write-mode only** (`IRONMEM_MCP_MODE=trusted`) |
| `symbol_lookup` | read-mode allowed (ReadOnly, Restricted, Trusted) |
| `symbol_imports` | read-mode allowed |
| `symbol_neighbors` | read-mode allowed |

All read tools enforce a hard result cap of **100 items** per call to prevent
unbounded responses. Raw FS/git errors are never returned to the client;
they are `eprintln!`'d server-side and the client receives a generic
validation error.

### CLI quick-start

```bash
# Index (incremental; re-runs only changed files by content-hash)
ironmem symbols index --repo /path/to/repo

# Look up symbols
ironmem symbols lookup --repo /path/to/repo "parse_file"
ironmem symbols lookup --repo /path/to/repo --kind struct "Config"

# Imports
ironmem symbols imports --repo /path/to/repo "std::collections"

# Edges
ironmem symbols neighbors --repo /path/to/repo "src/lib.rs"

# JSON output for scripting
ironmem symbols index --json --repo /path/to/repo
```

## Benchmark Caveats

- `ironmem` uses a Rust ONNX embedding path; `mempalace` uses Python and Chroma
- The harness sets `IRONMEM_AUTO_BOOTSTRAP=0` and `IRONMEM_DISABLE_MIGRATION=1` automatically so one-time bootstrap cost is excluded from latency measurements; warmup time (model load) is tracked separately
- Storage is measured after a SQLite WAL `TRUNCATE` checkpoint for a fair comparison with Chroma-backed backends
- File mining is excluded — the benchmark targets common MCP tool surfaces only, because the two mining pipelines differ too much for a controlled comparison
- Search uses 5x overfetch (min 30 candidates) to maintain recall when needle documents are diluted by unrelated context

## Recommended Next Work

1. Extend benchmark coverage with larger datasets and repeated warm-cache runs
