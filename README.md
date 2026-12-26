# ironmem

[![CI](https://github.com/ironrace/ironmem/actions/workflows/ci.yml/badge.svg)](https://github.com/ironrace/ironmem/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/ironrace/ironmem)](https://github.com/ironrace/ironmem/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

**ironmem gives your AI coding agents a memory that survives the session.**
Instead of re-reading the same files and re-deriving the same context every time
you open Claude Code or Codex, ironmem keeps what was learned — decisions, file
locations, prior work — in a private local store shared across registered
harnesses.

What that means in practice:

- **Fewer repeated file reads.** Agents recall where things live and what was
  already decided, so they spend less of each session re-exploring the
  repository from scratch.
- **Local and private by default.** Everything lives in one local SQLite store
  on your machine (`~/.ironrace-memory/memory.sqlite3`). No cloud, no account,
  no Python runtime.
- **Shared across registered harnesses.** All harnesses read and write the same
  memory store. Claude Code and Codex are the two bundled defaults; the registry
  is extensible for additional harnesses. Context carried in a Claude session is
  available in Codex, and vice versa.

## When to use ironmem

Reach for ironmem when:

- You work in the same repositories across many agent sessions and keep
  re-explaining the same context.
- You switch between Claude Code and Codex and want them to share what they have
  learned.
- You want memory to stay on your machine rather than in a hosted service.

It is less useful for one-off questions, throwaway repos, or workflows where
every session genuinely starts from a blank slate.

## What it does not do yet

- It does not yet build a rich, LLM-written session summary from transcript
  content; summaries today are structured/metadata-based.
- It makes no numeric claims about exploration or token savings. See the
  [Benchmark Methodology](docs/BENCHMARKS.md) for how savings would be measured
  and the [Benchmarking](#benchmarking) harness to run it yourself.
- Install is from source or prebuilt release binaries today — there is no
  single-command package-manager install yet.

## Architecture

`ironmem` is a Rust workspace for a local AI memory backend:

- `ironrace-core`: shared HNSW vector index
- `ironrace-embed`: ONNX sentence embeddings in pure Rust
- `ironmem`: MCP server exposing semantic search plus a knowledge graph

Codex and Claude Code plugin packaging is included. See [docs/CODEX.md](docs/CODEX.md) for setup instructions.

Key docs:

- [Contributing Guide](CONTRIBUTING.md)
- [Cross-Harness Implementation Plan](IMPLEMENTATION_PLAN.md)
- [Codex Guide](docs/CODEX.md)
- [Collab Guide](docs/COLLAB.md)
- [Benchmark Methodology](docs/BENCHMARKS.md)
- [Cloudflare Pages Site](docs/CLOUDFLARE_PAGES.md)

Public site source lives in [`site/`](site/) and is configured for Cloudflare
Pages with [`wrangler.jsonc`](wrangler.jsonc).

## Contributor Hook

This repo includes tracked Git hooks for local commits and pushes.

Enable it once per clone:

```bash
bash scripts/install-git-hooks.sh
```

The installer sets `core.hooksPath=.githooks` and writes fallback shims under
`.git/hooks/` so a local clone cannot silently keep using stale hook bodies.

The hooks are diff-aware:

- collab protocol/template changes run `python3 scripts/check_collab_turn_templates.py`
- Rust/workspace changes run `cargo fmt --all -- --check` and clippy on commit, then `cargo test --workspace` on push
- docs/config-only changes that do not affect those surfaces skip heavy local gates

## Quickstart: Install and Run in 60 Seconds

Fastest path from source today:

```bash
git clone https://github.com/ironrace/ironmem.git
cd ironmem
scripts/install-ironmem.sh
~/.ironrace/bin/ironmem setup
```

Start the MCP server in trusted mode (required for write tools):

```bash
IRONMEM_MCP_MODE=trusted ~/.ironrace/bin/ironmem serve
```

Smoke-test the live stdio server without downloading the model:

```bash
python3 scripts/mcp_smoke_test.py --binary ~/.ironrace/bin/ironmem
```

Add it to Codex:

```toml
[mcp_servers.ironmem]
command = "/absolute/path/to/ironmem"
args = ["serve"]

[mcp_servers.ironmem.env]
IRONMEM_MCP_MODE = "trusted"
```

`args = ["serve"]` above is the simplest, always-supported setup: one
in-process server per client. If you attach `ironmem` to several assistants
in the same repo, `args = ["serve", "--connect", "<socket>"]` shares one
daemon/DB/embedding-model across all of them instead — see
[Shared Daemon Mode](#shared-daemon-mode). `ironmem claude`/`ironmem codex`
(and the other one-command launchers below) already write the shared-daemon
form for you.

### Use with any MCP client

ironmem's core tools — `search`, `status`, the knowledge-graph tools (`kg_query`, `kg_add`, `traverse`, …), diary reads/writes, `get_taxonomy`, and the drawer tools — speak MCP over stdio, so **any MCP-capable client works with no new code**. Cursor, Cline, Windsurf, and others accept a standard `mcpServers` block:

```json
{
  "mcpServers": {
    "ironmem": {
      "command": "/absolute/path/to/ironmem",
      "args": ["serve"],
      "env": { "IRONMEM_MCP_MODE": "trusted" }
    }
  }
}
```

Some clients want only the inner object (the value under `"ironmem"`) rather than the full `mcpServers` wrapper — adapt to your client's config format. Use an absolute path to the installed binary (`~/.ironrace/bin/ironmem`), and keep `IRONMEM_MCP_MODE` set to `trusted` if you want the write tools.

**Not available to generic clients.** The harness-driven automation listed under [Shared Memory Across Harnesses](#shared-memory-across-harnesses) — session-start memory injection, Stop/PreCompact mining, and UserPromptSubmit FTS injection — is wired into Claude Code, Codex and Antigravity (`agy`, through the hooks `scripts/install-ironmem.sh` writes) specifically. A generic MCP client still gets the full read/search/write toolset on the shared store; it just won't fire those hooks automatically, which requires first-class harness support.

Prebuilt macOS (arm64) and Linux (x86_64) binaries, with SHA-256 checksums, are attached to every [tagged release](https://github.com/ironrace/ironmem/releases).

`scripts/install-ironmem.sh` also installs Codex's `/collab` command, the
Codex collab protocol prompts, and the bundled collab skill dependencies for
both Codex and Claude Code:

- `iron-spec`
- `iron-plan`
- `iron-build`
- `iron-tdd`

It also appends ironmem's four Claude Code hooks (SessionStart,
UserPromptSubmit, Stop, PreCompact) to `$CLAUDE_HOME/settings.json`
(override the file with `CLAUDE_SETTINGS_JSON`), leaving hooks that are
already wired alone, and only when the ironmem Claude Code plugin is not
enabled. `--skip-hooks` skips the hooks and still registers the MCP server;
`--skip-wiring` skips both. Without `jq` it prints the entries to add by
hand. See [`ironmem doctor`](#ironmem-doctor)'s `hooks`
line.

Codex also receives the `pr-review-toolkit` skill used by the `/collab`
`review_fix_global` turn before Codex fans confirmed fixes out to
subagents and Claude runs `/ultrareview-local`.

Muse receives the same four skills, rendered for the `muse` harness and
installed into its managed skills store
(`$XDG_CONFIG_HOME/muse/skills`, else `~/.config/muse/skills`), where they
take precedence over the Claude/Codex copies Muse also reads. The Muse
store has no three-way merge: an upgrade overwrites the managed copies,
including any hand edits — see [docs/MUSE.md](docs/MUSE.md).

The collab workflow uses explicit Codex model defaults: Luna at `max` for
implementation, Luna at `medium` for exploration/docs/mechanical work, and
Terra at `high` for planning and normal review. Sol at `high` is reserved for
architecture/security escalation. These protocol defaults do not modify a
user's personal Codex configuration.

For Codex and Claude, existing identical files are skipped. The installer
records hidden packaged baselines under each target root's
`.ironmem-bases/` directory; on later installs it three-way merges
packaged updates into locally edited skills, agents, commands, and
prompts. If no baseline exists, the target is a symlink,
or a merge conflict occurs, the local file is left unchanged and the packaged
update is written next to it as `*.ironmem-packaged` (conflict drafts use
`*.ironmem-merge-conflict`). Use `--skip-skills` when you only want to replace
the binary or leave local copies untouched.
For Claude Code, the installer also installs the `code-reviewer` agent used by collab's inline review flow.

## First run: one-command launchers

Start an assistant with ironmem already attached — no manual MCP config:

```bash
ironmem claude .                       # launch Claude Code in the current repo
ironmem codex .                        # launch Codex in the current repo
ironmem claude . "fix the login bug"   # launch with an initial prompt
ironmem codex /path/to/repo "add tests"
ironmem agy .                          # launch Antigravity CLI (`agy`) in the current repo
ironmem grok .                         # launch Grok in the current repo (early scaffolding)
ironmem muse .                         # launch Muse Code in the current repo (early scaffolding)
```

`agy`/`grok`/`muse` onboard from the same harness registry as
`claude`/`codex` (see [Current Status](#current-status)) but are newer and
less battle-tested: Antigravity (`agy`)'s global MCP config
(`~/.gemini/config/mcp_config.json`, Claude-shaped `mcpServers`) and
interactive prompt flag (`agy -i <prompt>`) are verified live against `agy`
(and `scripts/install-ironmem.sh` registers it alongside Claude, Codex, and
Muse), while Grok's (`~/.grok/settings.json`) is a best-effort default pending
a single confirmed "the" Grok CLI MCP config convention. Muse Code shares
Claude's object-shaped `mcpServers` in `$XDG_CONFIG_HOME/muse/settings.json`
(else `~/.config/muse/settings.json`) — proven live on Muse Code 1.0.2, not the
array shape from the binary's embedded plugin-manifest docs (see
[docs/MUSE.md](docs/MUSE.md)). None of the three is a default `write-rules`
target yet (`agy` natively reads `AGENTS.md`).

Antigravity's lifecycle hooks (`SessionStart`, `PreInvocation`, `Stop`) come
from `scripts/install-ironmem.sh`, not from the plugin. When `agy` resolves
on `PATH` (set `AGY_BIN` to look for a different name; default `agy`; it is
only looked up, never run), the installer writes the `ironmem` MCP entry to
`~/.gemini/config/mcp_config.json` and an `ironmem` hook group to
`~/.gemini/config/hooks.json`, leaving other hook groups untouched. Without
`agy` it writes neither file. SessionStart and Stop get a 120 s timeout,
because a first bootstrap or a Stop-time mine of a large repo can outlast
agy's 30 s default; PreInvocation keeps that default. Each hook runs with the
`IRONMEM_MCP_MODE` set in the agy MCP entry's `env`, or, when the entry sets
none, `${IRONMEM_MCP_MODE:-trusted}` expanded when the hook runs. The mode is
written into the hook commands, so after changing it re-run the installer with
`--force-wiring`. `--skip-wiring` skips both files. A re-run without
`--force-wiring` only fills in missing events or timeouts; `--force-wiring`
replaces the three `ironmem` events when they differ from the bundled ones,
keeping the group's other keys, such as `"enabled": false`. The `.agy-plugin`
plugin ships the MCP server only, with no hooks, so hooks never fire twice.
When the installer rewrites a JSON harness config (`~/.claude.json`, Muse's
`settings.json`, Antigravity's `mcp_config.json` and `hooks.json`), it writes
through any symlinks, so a dotfile linked into another repo stays a link, and
keeps the file's mode. A config it creates starts 0600, because these files
can hold other MCP servers' tokens. A dangling or looping symlink gets a
warning and that harness is skipped; a read-only (0400) config is left
unchanged with a warning. The launchers' MCP setup writes configs the same
way, and refuses a dangling symlink rather than creating its target.
`agy` does not discover `.agy-plugin/` from the repo root, so install the
plugin from that subdirectory: `agy plugin install <checkout>/.agy-plugin`.
`gemini` is a deprecated alias of `agy`.

Each launcher:

1. Canonicalizes the repo path and validates that it exists.
2. Validates that the target assistant (`claude`, `codex`, `agy`, `grok` or
   `muse`) is on your `PATH`, and prints a clear error if it is not.
3. Ensures the ironmem MCP server is registered for that assistant
   (idempotent — existing manual setup is preserved untouched). `ironmem agy`
   registers the MCP server only; Antigravity's hooks come from the installer.
4. Warms the repo into memory on a best-effort basis (a warm failure is logged
   but does not block launch — the assistant's own MCP server bootstraps on
   `serve`).
5. **Pre-injects a compact context block** into the initial prompt when you
   pass one — relevant memory, known decisions, and per-area code-map freshness
   — so the assistant starts with context instead of exploring from scratch. The
   block is bounded to a token budget, sanitized (recalled memory is framed as
   untrusted reference text and cannot open a code fence in the prompt), and
   skipped when there is nothing relevant to add. This is best-effort: a build
   failure falls back to your bare prompt and never blocks launch.
6. Launches the assistant with the repo as its working directory.

Pre-injection is driven by your prompt (the task) and any `--area` flags:

```bash
ironmem claude . "fix the login bug" --area auth --area session
```

To preview exactly what would be injected, run the same inputs through the
context command:

```bash
ironmem context --repo . --task "fix the login bug" --area auth --area session
```

Tune or disable pre-injection:

- `--budget <tokens>` — change the context budget (default 2000).
- `--no-context` — skip pre-injection for a single launch.
- `IRONMEM_LAUNCHER_NO_CONTEXT=1` — disable pre-injection for the environment.

If you manage MCP configuration yourself, pass `--no-mcp-setup` to skip step 3:

```bash
ironmem claude . --no-mcp-setup
```

> A prompt that begins with `-` must be separated with `--`, e.g.
> `ironmem claude . -- "--version is broken"`.

The manual MCP setup path remains fully supported.

## Shared Daemon Mode

By default, each MCP client that launches `ironmem serve` gets its own
in-process server: its own DB connection, its own embedding model load, its
own memory. That is simple and always works, but N clients (Claude Code,
Codex, a dashboard, a review agent, …) attached to the same repo means N
redundant model loads and N separate connections to one database.

**Shared daemon mode** puts one `ironmem` process — one `App`, one DB
connection, one loaded embedding model — behind a Unix-domain socket, and lets
every client be a thin proxy that just pumps stdio bytes to that socket. This
is opt-in and additive: **bare `ironmem serve` (no flags) is unchanged and is
always the fallback** — nothing about existing setups breaks.

### Flags

| Flag | Meaning |
|------|---------|
| `--listen <socket>` | Run as the shared daemon: bind `<socket>`, own the single `App`, serve every connection. |
| `--connect <socket>` | Run as a thin proxy: connect to `<socket>` and pump stdin/stdout to it. No model load, no direct DB open. |
| `--no-autospawn` | With `--connect`: if no daemon is listening, fall back to in-process `serve` instead of spawning one. |

`--listen` and `--connect` are mutually exclusive. Both are Unix-only (Unix
domain sockets); on other platforms the flag is accepted and ignored, falling
straight through to in-process `serve`.

### The fallback guarantee

`--connect` never leaves a client stuck:

1. **Daemon already running** → connects and proxies. Fast, no model load.
2. **No daemon, auto-spawn enabled (default)** → single-flight-spawns exactly
   one detached `ironmem serve --listen <socket>` (even if many clients race
   to start it at once — see below), waits for it to become ready, then
   proxies.
3. **No daemon, auto-spawn disabled** (`--no-autospawn` or
   `IRONMEM_NO_DAEMON=1`) → transparently answers via in-process `serve`,
   exactly like bare `ironmem serve` would.

So a client that only ever uses `--connect` still works with zero daemon
infrastructure present — it just runs in-process, the same as today.

### Auto-spawn and single-flight

When several clients launch around the same time (e.g. Claude Code and Codex
both attached to one repo), each independently tries `--connect`, finds no
daemon, and tries to spawn one. An atomic lockfile (`<socket>.lock`) makes
exactly one of them the winner: it spawns the detached daemon and polls the
socket until it accepts connections; every other client either connects to
the (now-ready) daemon directly, or waits briefly on the lock and then
connects. A lock left behind by a crashed process is detected (its recorded
pid is dead) and safely recovered — a *live* lock is never stolen.

### Idle shutdown

The daemon tracks its active-connection count and arms an idle timer the
instant it drops to zero; any new connection disarms it immediately, even one
accepted in the same instant the timer would have fired. When idle for
`IRONMEM_DAEMON_IDLE_SECS` (default **300**, i.e. 5 minutes) with no
connections, it shuts down on its own and removes its own socket and
lockfile — no separate process manager, cron job, or `kill` required.

### Configuration (env vars)

| Variable | Default | Effect |
|----------|---------|--------|
| `IRONMEM_DAEMON_SOCKET` | `<state_dir>/daemon.sock` (i.e. `~/.ironrace-memory/hook_state/daemon.sock`) | Overrides the default socket path used when a config-derived path (rather than an explicit `--listen`/`--connect` argument) is needed. |
| `IRONMEM_DAEMON_IDLE_SECS` | `300` | Seconds of zero active connections before the daemon shuts itself down. |
| `IRONMEM_NO_DAEMON` | unset (auto-spawn **enabled**) | Any value other than empty/`0`/`false`/`no` disables auto-spawn — `--connect` then behaves as if `--no-autospawn` were passed. |

### Optional compression foundation

The `headroom-compression` Cargo feature is disabled by default. It pins
`headroom-core` from `https://github.com/headroomlabs-ai/headroom.git` at the
immutable revision `74b7ac23861944f1411d30c5394043ec0505b334`; the source
at that revision is Apache-2.0 per its [pinned upstream LICENSE](https://github.com/headroomlabs-ai/headroom/blob/74b7ac23861944f1411d30c5394043ec0505b334/LICENSE).
Build the optional artifact command when a review workflow can use it:

```bash
cargo build --features headroom-compression
```

With that build, `ironmem review-diff --repo <repo> --base <base> --head <head>`
prints a compact indexed review artifact. Review prompts use it only when it
succeeds and actually shrinks the input; errors, a feature-off build, and a
non-improving artifact fall back to the normal raw diff. Expand a selected
source hunk without retaining the entire raw diff as reviewer context:

```bash
ironmem review-diff --repo <repo> --base <base> --head <head> \
  --expand-file <path> --hunk <ordinal>
```

The artifact is an index of every source file and hunk, then the compressed
diff. The compressor splits a hunk wherever it trims context and renumbers the
pieces, so a file's body hunks do not line up with its index hunks by position
or by line numbers. Each body hunk header names the index hunk it came from,
after the closing `@@` and before any section text:

```text
review-diff source index
file: src/lib.rs
  src/lib.rs#hunk-1: @@ -7,19 +7,19 @@ fn main() {

review-diff compressed body
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -8,5 +8,5 @@ [src/lib.rs#hunk-1] fn main() {
 ...
@@ -14,5 +14,5 @@ [src/lib.rs#hunk-1] fn main() {
 ...
```

Both body hunks above expand with `--expand-file src/lib.rs --hunk 1`. The tag
is the index selector byte for byte, the same text that hunk's index entry
starts with. It is the index's rendering of the path, not Git's. The index
quotes and escapes a path only when it holds a control character, `"` or `\`
(`["line\nbreak.txt"#hunk-1]`); a path Git quotes for any other reason is
written as it is, so `é.txt`, which Git writes as `"\303\251.txt"`, is tagged
`[é.txt#hunk-1]`. The tag names the file whose `diff --git` line opens the file
section the hunk sits in. A body hunk header without a tag means no index hunk
of that file holds its lines: the compressor does not read the quoted
`diff --git` line of a path Git quotes as the start of a file, and can leave
that file's hunks, and its `rename` lines, under the file before it. The index
still lists every source hunk.

This feature currently targets review-diff ingestion; it does not compress MCP
responses, collab output, or failure logs.

### Security and permissions

- The socket is created with **owner-only permissions (`0600`)** — no other
  local user can connect.
- A stale socket file (no live listener behind it) is safely replaced on
  `--listen`; a **live** socket is never unlinked — a second `--listen` on an
  already-bound path fails loudly instead of silently displacing the running
  daemon.
- **Single writer**: the daemon confines its one `App` to a single dedicated
  thread for its entire lifetime and serializes all dispatch on that thread —
  there is no lock to reason about, and no possibility of two connections
  racing a write against the same DB connection.
- The lockfile used for single-flight auto-spawn carries only a pid (used to
  detect a dead owner) — no secrets, no credentials.

### Concurrent Collab Sessions

Shared-daemon mode supports concurrent Collab sessions. Attribution is scoped
to `(repo_path, branch)`, so different repositories and branches can coexist
through one daemon; a second live session in the same scope is refused. There
is no need to run separate daemons for independent repositories.

`CodingComplete` releases the scope's start slot before `collab_end`, so a new
live session can begin there while the completed session awaits operator
attestation. A `CodingFailed` session keeps its slot: it remains resumable and
cannot be stranded by a replayed start. Missing and ended bindings self-heal
only for their own scope.

The `status` tool reports the current bindings deterministically:

```json
{
  "active_collab_sessions": [
    {"repo_path":"/work/api","branch":"main","session_id":"sess-api"},
    {"repo_path":"/work/web","branch":"feature/ui","session_id":"sess-web"}
  ],
  "active_collab_session_id": null
}
```

`active_collab_sessions` is sorted by `repo_path`, then `branch`, then
`session_id`. The legacy `active_collab_session_id` is non-null only when
exactly one scope is active; otherwise it is `null`.

### Wiring a new harness

Registering a harness's MCP client with the shared-daemon proxy command is
the same three-element argv every harness gets, derived from the harness
registry so every install path agrees:

```json
{
  "mcpServers": {
    "ironmem": {
      "command": "/absolute/path/to/ironmem",
      "args": ["serve", "--connect", "/absolute/path/to/.ironrace-memory/hook_state/daemon.sock"]
    }
  }
}
```

```toml
# Codex-shaped TOML equivalent
[mcp_servers.ironmem]
command = "/absolute/path/to/ironmem"
args = ["serve", "--connect", "/absolute/path/to/.ironrace-memory/hook_state/daemon.sock"]

[mcp_servers.ironmem.env]
IRONMEM_MCP_MODE = "trusted"
```

`ironmem claude`, `ironmem codex`, `ironmem agy`, `ironmem grok`, and
`ironmem muse` (the last three are newer/scaffolding — see
[Current Status](#current-status))
already write this for you idempotently. A pre-existing bare `["serve"]`
entry from before this feature is upgraded in place the next time you run the
launcher; anything else you've hand-customized is left untouched. Bare
`serve` (no args) always keeps working as the fallback, so an MCP client that
doesn't know about `--connect` yet just runs in-process, same as before.

### Troubleshooting

`ironmem doctor` reports the shared daemon's reachability, the auto-spawn
setting, and — for each registered harness — whether its `ironmem` entry is
wired with the proxy command or still on the legacy bare `serve` command:

```bash
ironmem doctor
```

```
[ OK ] daemon: shared daemon reachable at /home/you/.ironrace-memory/hook_state/daemon.sock
[INFO] daemon_autospawn: daemon auto-spawn: enabled
[ OK ] harness_claude: Claude Code: ironmem MCP server registered in /home/you/.claude.json; wired with the shared-daemon proxy command
```

No daemon running is reported as `[INFO]`, never a failure — bare `serve` and
`--connect` (with auto-spawn) both work with nothing listening yet. If a
harness shows "wired with the legacy bare `serve` command", re-run its
launcher (`ironmem claude .`, `ironmem codex .`, …) to upgrade it in place.

## CLI

### `ironmem write-rules`

Stamp the canonical memory-protocol guidance into your rules files as an
idempotent, marker-delimited managed block:

```bash
# Write all default-harness rules files in the current directory. All targets are
# validated before any file is written.
ironmem write-rules

# Write a single target by filename (validated against registered harness
# rules files at runtime).
ironmem write-rules --target AGENTS.md --workspace /path/to/repo
ironmem write-rules --target CLAUDE.md --workspace /path/to/repo

# Write the rules file for a specific harness.
ironmem write-rules --harness codex   # writes AGENTS.md
ironmem write-rules --harness claude  # writes CLAUDE.md
```

`--target` and `--harness` are mutually exclusive. Both are validated at runtime
against the harness registry — only filenames registered in a harness entry are
accepted.

`ironmem write-rules` writes managed protocol text via a two-model flow:

- **Model A (source):** `MEMORY_PROTOCOL` -> canonical managed block in
  `AGENTS.md` (the single source of truth).
- **Model B (target):** canonical `AGENTS.md` -> dependent file based on the
  harness strategy (`Native`, `Import`, or `Copy`).

For Claude, `--harness claude` (or `--target CLAUDE.md`) runs both models:
it writes the canonical block into `AGENTS.md` and then writes a managed
`@AGENTS.md` block into `CLAUDE.md`. User-authored content around those managed
blocks is preserved.

Result shape:

```markdown
<!-- AGENTS.md (Model A) -->
... user content ...
<!-- BEGIN IRONMEM MEMORY PROTOCOL -->
<!-- Managed by `ironmem write-rules`. Do not edit between these markers. -->
Before answering questions about prior work, decisions, project history, or people, check search or KG tools first. Write important durable decisions back to memory. For mutable current task/project context, use add_drawer with logical_key so the latest state overwrites stale copies instead of accumulating forever. Treat collab-plans, collab-task-lists, and collab-checkpoints as operational artifacts; prefer compact durable summaries for long-term recall and prune stale operational drawers with ironmem memory gc --dry-run before --apply.
<!-- END IRONMEM MEMORY PROTOCOL -->
... user content ...
```

```markdown
<!-- CLAUDE.md (Model B - Import) -->
... user content ...
<!-- BEGIN IRONMEM MEMORY PROTOCOL -->
<!-- Managed by `ironmem write-rules`. Do not edit between these markers. -->
@AGENTS.md
<!-- END IRONMEM MEMORY PROTOCOL -->
... user content ...
```

The block is safe to re-run: it replaces only the managed region and never touches
surrounding text. **Explicit opt-in only: no hook or plugin path runs
`write-rules` for you.**

### `ironmem harnesses`

List all registered harnesses and their key attributes:

```bash
ironmem harnesses             # human-readable one line per harness
ironmem harnesses --format=json  # machine-readable, for CI/packaging scripts
```

### `ironmem doctor`

Validate a local install in one command. `doctor` reports the binary version,
database path and schema/migration status, embedding-model cache status, MCP
access mode, warmup readiness, which registered harnesses have the `ironmem`
MCP server registered (and whether they're wired with the shared-daemon proxy
command or the legacy bare `serve`), whether Claude Code's four ironmem hooks are
wired in `~/.claude/settings.json` (or supplied by the plugin) and whether its
Stop/PreCompact hooks can mine, how old the newest mined row is, and the shared
daemon's own reachability and auto-spawn configuration — see
[Troubleshooting](#troubleshooting) under Shared Daemon Mode for the daemon-
specific checks:

```bash
ironmem doctor          # human-readable diagnostics
ironmem doctor --json   # machine-readable, for scripts/CI
```

It **diagnoses only** — it never modifies your config. Each line is one of
`[ OK ]`, `[INFO]`, `[WARN]`, or `[FAIL]`. The command exits non-zero **only**
when a blocking setup failure (`[FAIL]`) is found; warnings and info lines exit 0.

**Troubleshooting flow** — if memory isn't working, run `ironmem doctor` and fix
the first `[FAIL]`:

- **`model` not found** → run `ironmem setup` to download the embedding model.
- **`model` failed checksum** → delete the model directory and re-run `ironmem setup`.
- **`model` present but unreadable** → check file permissions on the model directory.
- **`database` cannot be opened/read** → the store may be corrupt; check the path
  and that no other process holds a lock.
- **`database` schema behind** (a `[WARN]`) → harmless; migrations apply
  automatically the next time the server starts.
- **`harness_*` not registered** (a `[WARN]`) → run `scripts/install-ironmem.sh`
  to register the MCP server with Claude Code, Codex, Muse Code and/or
  Antigravity (`agy`, only when it is on `PATH`). If a
  harness config is reported **unreadable** or **malformed** (also a `[WARN]`),
  fix the file by hand (permissions/encoding, or the JSON/TOML syntax) before
  re-registering.
- **`agy_hooks`** (a `[WARN]` when `~/.gemini/config/hooks.json` has no
  `ironmem` group, a disabled one, or one missing a SessionStart,
  PreInvocation or Stop hook) → re-run `scripts/install-ironmem.sh` with `agy`
  on `PATH`; for a disabled group, remove `"enabled": false` from it.
- **`gemini_cli_legacy`** (a `[WARN]`) → an `ironmem` MCP entry the old
  `ironmem gemini` launcher left in `~/.gemini/settings.json`. Register for
  Antigravity with `ironmem agy` or the installer, then delete
  `mcpServers.ironmem` from that file.
- **`hooks` warning** (a `[WARN]`) → the plugin's four hooks (SessionStart,
  UserPromptSubmit, Stop, PreCompact) are not all wired and working. The line
  says which case it is, and the hint on the line beneath says what to do for
  that case; follow it:
  - `settings.json` does not exist, or is not a JSON object doctor can read:
    doctor reports a dangling symlink, a FIFO or other non-regular file, a
    file over 8 MiB or one that is not UTF-8 without reading it, and a
    `~/.claude` that is not a directory instead of skipping the checks.
  - Its `hooks` block is mis-shaped: `hooks` is not an object (`[]`, `false`, a
    string), or a `hooks.<event>` is not an array. The line reads `Claude Code
    hooks: cannot read the hooks in <path>: <reason>`, with a reason such as
    `hooks.Stop is not an array` or `hooks is not an object`, and `hook_mining`
    is skipped. The installer refuses such a file too, so fix it by hand first.
  - `settings.json` sets `disableAllHooks` to `true`, so Claude Code runs no
    ironmem hook unless a project's settings set it back to `false`; doctor
    reads only `~/.claude/settings.json`, and managed-policy hooks still run.
    `hook_mining` is skipped. The hint is `remove disableAllHooks from
    settings.json or set it to false`.
  - Some hooks are missing. Doctor counts a command as the hook when its
    program is `ironmem` (or the plugin's wrapper script), alone or after
    `env`, `exec`, `command`, `nohup` or `bash -c`. A hook behind `if`, `{ }`,
    `timeout`, `time`, `nice` or another wrapper reads as missing, and so does
    one with a quoted mode prefix such as `"IRONMEM_MCP_MODE=trusted" ironmem
    hook stop`: the shell does not read a quoted `NAME=value` as an assignment,
    so it looks for a program with that name. The installer reads these
    shapes the same way, with one difference: it reads a `;`, `&`, `|`, `(`,
    `)` or line break inside quotes or a comment as the start of a command, so
    it can call a hook already wired that doctor reports missing (`echo "x;
    ironmem hook stop"`), and the hint says what to do then. When a missing
    hook's entry mentions its command (`timeout 5 ironmem hook stop`), a
    further hint says not to re-run the installer if that entry does run the
    hook, since the installer would add a second copy beside it.
  - A SessionStart or UserPromptSubmit hook fails or may fail to start: its
    `IRONMEM_MCP_MODE` is invalid or cannot be judged statically, or its
    program is a full path (or `~/...`) that does not exist, is not an
    executable file or cannot be reached (`cannot be reached (not a
    directory)`), as in `Claude Code hooks: SessionStart is wired to <path>,
    which does not exist, so no memory context is loaded at session start`.
    On a non-plugin install, a command whose program or wrapper script uses
    `${CLAUDE_PLUGIN_ROOT}` (copied from the plugin's hooks.json) does not
    run either: Claude Code sets that variable only for plugin hooks
    (measured on 2.1.329), and the line says `uses ${CLAUDE_PLUGIN_ROOT}, a
    variable Claude Code sets only for plugin hooks`. A shell command that
    gives the variable a default (`${CLAUDE_PLUGIN_ROOT:-/path}`) that the
    shell expands (not in single quotes or after a backslash) runs the
    default, so doctor and the installer read it as running. A Stop or
    PreCompact that fails to start is reported on `hook_mining` instead.
  - The enabled plugin and a hand-wired entry both supply a hook, so it runs
    twice, or one copy does not start, as in `the hand-wired <Event> is wired
    to <path>, which does not exist, so only the plugin's copy runs`.

  Where hooks are affected the line names them; for a missing hook, or one that
  fails to start with no other copy running, it also says what is off without
  it, e.g. "prompt recall is off".

  Doctor reads exec-form entries too. When an entry sets `args` (an array of
  strings), Claude Code runs `command` directly with `args` as its arguments
  and no shell, and doctor reads that argument vector the same way:
  `{"command": "env", "args": ["IRONMEM_MCP_MODE=trusted",
  "/path/to/ironmem", "hook", "stop"]}` is a trusted Stop, and `{"command":
  "ironmem hook stop", "args": []}` names a program called `ironmem hook stop`,
  so it is not the hook. `exec` is a shell builtin with no program behind it,
  so an entry whose program is `exec` (or `env` running `exec`) never starts
  and reads as missing; in shell form too, `env`, `nohup` or `exec` followed
  by `exec` reads as missing, while `command exec` runs the builtin. An element holding a `${...}` placeholder counts as
  unknown until run time, and any other `$` is literal. Doctor reads a `~/`
  program as not expanded (exec form runs no shell, and the hooks docs list
  no `~` expansion), so it reports that hook as not running; writing the full
  path fixes it either way. An entry whose `args` is not an array of strings
  is skipped, and so is one whose `command` is not a string.

  Re-running `scripts/install-ironmem.sh` appends only the missing hooks and
  leaves every hook that is already wired alone, so it fixes a missing hook or
  a missing `settings.json`, and it adds back any of the four hooks you
  deleted unless you pass `--skip-hooks`, which skips the hooks and still
  registers the MCP server (`--skip-wiring` skips both). It does not fix a
  hook that fails to start or runs twice, a mis-shaped `hooks` block,
  `disableAllHooks` (it wires the hooks anyway and warns that none run), or an
  unreadable `settings.json`, which you fix by hand. A command that reaches
  the hook through `${CLAUDE_PLUGIN_ROOT}` does not count as wired: Claude
  Code leaves that variable unset for a `settings.json` hook, so the
  installer adds its own and prints a WARN naming the event; you can delete
  the copied plugin command. With
  the plugin enabled it wires nothing and warns when `settings.json` also
  hand-wires any of the four. The hooks it adds bring back session
  context and prompt recall. They leave `IRONMEM_MCP_MODE` unset. Mining is
  off by default. Use [background mining](#background-workspace-mining) for
  Stop and PreCompact or set `trusted` for synchronous mining. Check the
  environment Claude Code inherits as well as `settings.json`'s `env`. When a
  hook it leaves alone names a program by a full path (or `~/...`) that is not
  the same file as the one it installed, and no command of that hook names
  the installed program, it prints a WARN naming the event and that program
  path; a bare `ironmem` found on `PATH`, a path built with `$HOME` and a
  wrapper script run as `bash <script>` get no WARN, while the plugin's
  `ironmem-hook.sh` or `ironmem-mcp.sh` named directly as the program gets
  one. An exec-form entry whose program starts with
  `~/` gets a WARN too, even when it would expand to the installed program,
  since doctor reports it as not running; the installer still counts it as
  wired and leaves it. It writes `settings.json` once, through a temp file
  beside the file a symlink chain ends at, renamed onto it, so a symlink
  stays a symlink and a failed write leaves the old file; a hard link to the
  file is not kept.
- **`hook_mining`** checks Stop and PreCompact. For background mining,
  `[INFO]` means no complete or partial run yet. After a successful run,
  `[OK]` shows its age for this store and any files left. Oversized files
  are a note. `[WARN]` identifies failed runs, incomplete scans, files
  abandoned after three failures or all folders refused. Fix the reported
  problem, edit any abandoned file and retry. A request older than 15 minutes
  with no worker or newer result also warns. Check the indicated
  `mine-worker.log` and retry Stop or PreCompact. Unsupported platforms,
  bare hooks without the opt-in and missing hooks also warn.
  A wired hook does not mine when its
  `IRONMEM_MCP_MODE` is `read-only` or `restricted`, or is invalid (the hook
  fails to start), or when its program is a full path that does not exist or
  is not an executable file (`Stop: wired to <path>, which does not exist ->
  does not run`). When the mode cannot be judged statically, the line instead
  says the hook "may not be mined". A plugin hook whose default is overridden to
  a non-trusted mode by `settings.json` `env` or the shell also warns. The line
  also says where each hook's mode came from; a mode doctor finds only in its
  own environment applies to a Claude Code launched from that same shell.
  For non-plugin background mining use `scripts/install-ironmem.sh --hook-mining`
  with the hook mode unset. Prefixing the Stop and PreCompact commands with
  `IRONMEM_MCP_MODE=trusted` turns mining on when ironmem runs in the
  command's first simple command; a prefix reaches only that one, so for
  `cd /x && ironmem hook stop` put `export IRONMEM_MCP_MODE=trusted;` at the
  start instead (the hint says which; doctor follows `export`, `unset` and a
  plain `IRONMEM_MCP_MODE=v` earlier in the same command, but not `env -i` or
  `env -u`) (for an exec-form entry, make
  `env` the command and put `IRONMEM_MCP_MODE=trusted`, then the program,
  first in `args`; for a run inside an exec-form entry's `bash -c` string, put
  it before the ironmem command inside that string), at the cost of loading the embedding model and rebuilding
  the vector index on each run. A
  `settings.json` `env.IRONMEM_MCP_MODE` that is not a string reads as unset,
  with a hint to make it one. On the plugin path the OK lines end `(if the
  plugin's wrapper starts; doctor does not check the plugin's own files)`:
  the plugin's wrapper exits without running a hook when the `ironmem`
  binary's version differs from the plugin's `plugin.json` version (or no
  binary resolves), and doctor does not check that, so after an upgrade keep
  the binary and the plugin on the same version. The line is
  an `[INFO]` skip when the `hooks` block cannot be read (`hook mining:
  skipped (the hooks in settings.json cannot be read)`) or `disableAllHooks`
  is true (`hook mining: skipped (disableAllHooks is true in settings.json;
  see the hooks line)`).
- **`mined_rows` older than 7 days** (a `[WARN]`) → no workspace file has been
  mined in that time. Mining stores only files whose content changed, so a
  workspace you haven't edited looks the same as mining that stopped; MCP writes
  don't count. Check the `hook_mining` line. A newest row dated in the future
  warns about the system clock. With no mined row at all the line
  is an `[INFO]`. Sources include background mining, trusted Stop and PreCompact
  hooks on every run, `ironmem mine <dir>`, the `ironmem claude` and `ironmem
  codex` launchers, and, the first time for a workspace, a trusted SessionStart
  hook or a trusted MCP server start with `IRONMEM_WORKSPACE_ROOT` set.
  Known limit: no index covers this read, so it scans every drawer, once per
  `ironmem doctor` run (about 20 ms on 40,000 drawers with a warm cache).

Codex's config location honors `CODEX_HOME` (default `~/.codex/config.toml`);
Claude Code's is `~/.claude.json`; Muse Code's is `$XDG_CONFIG_HOME/muse/settings.json`,
falling back to `~/.config/muse/settings.json` when that variable is unset or
empty. Muse's entry is registered as `"mode": "optional"` so an ironmem binary
that later moves cannot abort a Muse session at startup. Antigravity's is
`~/.gemini/config/mcp_config.json`, which ignores `XDG_CONFIG_HOME`. `doctor`
reports each harness independently, so you do **not** need all of them
installed.

### `ironmem context`

Assemble a compact, bounded **task context pack** before you open a coding
session: relevant memory, known decisions, and per-area code-map freshness, all
trimmed to fit a token budget so you can paste it into a session as a starting
brief:

```bash
# Human-readable, with two code-map areas
ironmem context --repo . --task "refactor collab handoff validation" \
  --area collab --area metrics

# JSON for tooling, with an explicit token budget
ironmem context --repo . --task "explain metrics reporting" --budget 1500 --json
```

Flags:

- `--task <text>` (**required**) — task description that drives memory recall.
- `--repo <path>` (default `.`) — repository root for code-map lookup.
- `--area <name>` (repeatable) — code-map area to include. Areas are short
  names (e.g. `collab`), **not paths**; pass `--area` once per area.
- `--budget <tokens>` (default `2000`) — approximate output token budget.
  Memory hits are trimmed to fit; when any are dropped a truncation notice
  (`memory hits truncated to fit`) appears on the budget line.
- `--db <path>` — optional database path override (as with `report` / `doctor`).
- `--json` — emit JSON instead of text.

**Reading the output** — three sections:

- **Known decisions** — drawn from the knowledge graph for the requested areas.
- **Relevant memory** — semantic/lexical recall hits, each trimmed to a short
  snippet. With a small `--budget`, lower-ranked hits are dropped (the
  truncation notice fires).
- **Code maps** — per area, a **pointer** to where things live, **not** an
  authoritative fact. Always verify in source after navigating:
  - `FRESH` — none of the map's source files changed since the map was built
    (the shown SHA is the build commit, not necessarily repo `HEAD`); use it to
    navigate, then confirm in source.
  - `STALE` — the listed files changed since the map was built; re-scout that
    area first.
  - `SCOUT REQUIRED` — no usable map (missing, an invalid area name, or an
    untrustable git state); explore the area before relying on memory for it.

### Memory lifecycle

Use append-only drawers for durable decisions and facts. For mutable "current
state" context, pass `logical_key` to `add_drawer`; the same
wing/room/logical_key rewrites one stable drawer ID instead of accumulating
stale copies:

```json
{
  "content": "Current task state: auth refactor is blocked on token tests.",
  "wing": "my-project",
  "room": "current-context",
  "logical_key": "task-state"
}
```

For retained temporal history, add a successor with `supersedes` pointing to
the prior drawer. The predecessor must be a current drawer in the same
wing/room:

```json
{
  "content": "Deploy target is production.",
  "wing": "my-project",
  "room": "current-context",
  "supersedes": "9f2c…"
}
```

Normal semantic search omits superseded drawers so current context stays clear;
pass `include_superseded: true` to `search` when you need both current and
historical rows. History rows carry a `superseded_by` field naming their
successor — current rows omit it — so a mixed result set stays readable.
`get_drawer` returns `superseded_by` for any drawer.

Two behaviours are worth knowing:

- **Re-filing resurrects.** Drawer IDs derive from content (or `logical_key`)
  plus wing/room, so re-adding a superseded body lands on the same row and
  makes it current again. Reverting a decision restores it rather than writing
  into a hidden row.
- **Deleting a successor preserves the remaining lineage.** `superseded_by`
  has no foreign key, so deleting an intermediate version reconnects its
  predecessor to the surviving successor; deleting the final successor restores
  the predecessor as current instead of leaving it hidden behind a missing row.

A response may also carry `dedup_hint` (`{id, score}`), which is advisory and
non-destructive: it only points at a similar current drawer and never merges,
deletes, or hides memory. It is a bounded check, so it can miss a duplicate in
a very large room; `dedup_hint_status: "unavailable"` means the check itself
could not run, which is different from "no duplicate found".

Prune stale operational collab artifacts with a dry-run first:

```bash
ironmem memory gc --dry-run
ironmem memory gc --apply
```

Defaults are conservative: `collab-checkpoints` older than 60 days are delete
candidates; unreferenced `collab-plans` and `collab-task-lists` older than 180
days are delete candidates. Referenced plan/task-list drawers are skipped so
historical `collab_status` lookups are not broken. Durable summaries,
project facts, source-mined drawers, diary entries, and knowledge-graph facts
are not pruned by this command.

### `ironmem symbols`

Index and query a **local symbol/import graph** built from your Rust and Python sources.
The graph is stored in SQLite alongside the memory store — no network required.

**Supported languages (v0): Rust (`.rs`) and Python (`.py`) only.**
TypeScript, JavaScript, and other extensions are skipped. Supported files larger
than 1 MiB are skipped with a warning.

```bash
# Index a repo (incremental by content-hash; re-runs only changed files)
ironmem symbols index --repo .

# Force a full re-index even when content is unchanged
ironmem symbols index --repo /path/to/repo --force

# Look up function/struct/class declarations by name
ironmem symbols lookup --repo /path/to/repo "parse_file"

# Filter by kind
ironmem symbols lookup --repo /path/to/repo --kind fn "handle_"

# Find imports by file path (repo-relative) or module name
ironmem symbols imports --repo /path/to/repo "std::collections"

# Graph edges (import: file → module; contains: symbol → parent symbol)
ironmem symbols neighbors --repo /path/to/repo "src/db/schema.rs"

# All commands support --json for structured output
ironmem symbols index --json --repo /path/to/repo
ironmem symbols lookup --json --repo /path/to/repo "MyStruct"
```

**Storage note:** only declaration metadata is persisted (`signature`, `raw` import lines,
spans, kind, visibility). No full source-file bodies are ever stored.
Max snippet length is 512 bytes per field.

**Edge scope (v0):** `import` (file → module from `use`/`import` statements) and
`contains` (symbol → parent symbol for nested items). Cross-symbol call/reference
resolution is not available in v0.

The same index is also accessible via MCP tools (`symbol_graph_index`,
`symbol_lookup`, `symbol_imports`, `symbol_neighbors`) so
AI agents can query the graph without a shell.

## Current Status

- MCP server works over stdio with non-blocking startup (responds to `initialize` in <25 ms)
- Embedding and bootstrap run in a background thread; `status` reports `readiness` (`ready` / `warming_up` / `failed`) alongside the legacy `warming_up` bool
- Search, taxonomy, graph, diary, and knowledge-graph tools exist
- Automatic bootstrap runs on first server or hook start
- Direct migration from `mempalace` Chroma stores is implemented
- Workspace mining and incremental re-mining are implemented
- Codex and Claude Code plugin packaging is included, including bundled collab skill dependencies
- `~/.ironrace/bin/ironmem` is the preferred installed binary location; plugin launch scripts check there first
- Bounded Claude↔Codex collaboration protocol (v1 planning + v3 coding) is available via the `collab_*` MCP tools. Long-poll `wait_my_turn` wakes on actionable state changes and returns compact `{"unchanged": true}` only after an idle timeout — see [docs/COLLAB.md](docs/COLLAB.md)
- **Shared daemon mode** (`serve --listen`/`--connect`) lets many clients share one `App`/DB/embedding-model behind a Unix socket, with automatic single-flight spawn-on-demand and idle self-shutdown — see [Shared Daemon Mode](#shared-daemon-mode). Bare `serve` is unchanged and remains the always-available fallback.
- **Antigravity (`agy`)** is a registered harness (`ironmem agy`, `harness_agy` in `doctor`, native `.agy-plugin/` manifest + `mcp_config.json`, MCP server only, no hooks) with verified-live MCP wiring in `~/.gemini/config/mcp_config.json`, lifecycle hooks (`SessionStart`, `PreInvocation`, `Stop`) wired into `~/.gemini/config/hooks.json` by `scripts/install-ironmem.sh` when `agy` is on `PATH` (emitting Antigravity protojson `injectSteps` / `Stop` payloads), `-i <prompt>` launch arg support, and `AGENTS.md` native rules strategy — not yet a default `write-rules` target
- **Grok** is a registered harness (`ironmem grok`, `harness_grok` in `doctor`) as early scaffolding: not a default `write-rules` target yet, and its MCP config convention (`~/.grok/settings.json`) is a best-effort default rather than a confirmed one — see [First run: one-command launchers](#first-run-one-command-launchers)
- **Muse Code** is a registered harness (`ironmem muse`, `harness_muse` in `doctor`) with a proven-live config path (`$XDG_CONFIG_HOME`-aware) and object-shaped `mcpServers` writer, plus the four `iron-*` skills installed into its managed skills store — but the rest is scaffolding: it is not a default `write-rules` target, the packaged hook script is inert (nothing invokes it), and installing the repo as a plugin is unsupported — see [docs/MUSE.md](docs/MUSE.md)

## Shared Memory Across Harnesses

Codex and Claude Code read from and write to the **same database by default** (`~/.ironrace-memory/memory.sqlite3`). Memory written in a Claude session is immediately visible in Codex, and vice versa — there is one unified store.

The DB is updated automatically as you work:

- **Session start** — bootstrap runs on first use. Trusted hooks mine an unindexed workspace. In Claude Code the injected status block also tells the session to say "ironmem tools failed to load" when no ironmem tools reached it, so a rejected tool list or dead server is loud instead of a session silently working without memory
- **UserPromptSubmit** (Claude Code only) — every prompt with at least two content words triggers bounded local BM25/KG/diary recall, with drawers scoped to the current workspace (with opt-in ready-daemon hybrid vector recall; embedder never loaded by the hook) that injects sanitized untrusted-memory excerpts as `additionalContext`; see [docs/CODEX.md](docs/CODEX.md) for all prompt-recall tunables and daemon cost caveats, and [UserPromptSubmit recall](#userpromptsubmit-recall-claude-code-only) for what is and isn't recalled
- **Stop / PreCompact** — trusted hooks (the plugin default) mine changed files synchronously and can save a diary summary. Other hooks can collect metrics without loading the embedding model or index on a populated store. On an empty store, bootstrap may still load both.
- **Stop handoff nudge** (Claude Code only) — after a commit, push or PR, or 5+ file edits since the session last saved to ironmem, the Stop is blocked once with a request to save a handoff drawer (wing = the workspace's repository wing, the one prompt recall reads it from, room `handoffs`, logical_key `<branch>-handoff`), so the next session in any harness resumes from memory. At most once per 30 minutes per session, never on a stop that is already retrying; `IRONMEM_HANDOFF_NUDGE=0` (or `false`/`no`/`off`) turns it off
- **Later sessions** — the manifest lets mining reuse unchanged embeddings. A trusted hook still loads the model and builds the index on every run.

### Background workspace mining

On Unix, run `scripts/install-ironmem.sh --hook-mining` for a non-plugin
Claude Code install. It adds or upgrades standard Stop and PreCompact
commands. For custom commands, prefix the program with
`IRONMEM_HOOK_MINING=1` (`true` and `yes` also work). Remove the prefix
and any inherited opt-in to turn it off. Leave `IRONMEM_MCP_MODE` unset.
Explicit `read-only` and `restricted` disable mining, while `trusted`
keeps synchronous mining. This opt-in grants no other hook writes.

The worker scans the hook's `cwd`, even a subfolder, for changed UTF-8
source, documentation and configuration files. It skips ignored files,
hidden paths by default, build and dependency directories, empty or binary
files, targets outside the workspace and files over 512 KiB. Set
`IRONMEM_MINE_HIDDEN=1` on the hook to include hidden paths. It refuses the
home directory and its ancestors, protected system paths and the memory
data directory. It also refuses hidden folders in the home directory, such
as `~/.ssh`, `~/.config` and `~/.claude`, except a Git repository inside
one (`~/.codex/worktrees/<name>`). If the worker cannot read an ignore
file, or one is over 1 MiB, it skips the affected directory and its
contents and reports an incomplete scan.

Edits preserving both size and modification time can be missed. Run
`ironmem mine <dir>` to recheck or to seed a large checkout. Review file
symlinks first. Manual mining follows them even when they point outside
the workspace.

The hook waits up to 250 ms to queue work. One worker per store exits
when idle or after 10 minutes. After writes it normally waits 60 seconds
before another batch (`IRONMEM_HOOK_MINING_INTERVAL_SECS`, at most 300). Per folder
it walks up to 50,000 entries and budgets 64 files, 128 chunks or 20 seconds
for mining, always allowing the first file. It removes up to 256 missing
sources after a complete, nonempty scan. Later hooks continue the backlog
or retry interrupted work. A 2,000-file checkout takes at least 32 runs.
Check `ironmem doctor` for `hook_mining` and `mined_rows`. The next
unfiltered search after writes may rebuild the index
([measurements](docs/BENCHMARKS.md#background-mining-cost)).

SQLite WAL mode handles concurrent access safely when both harnesses are running at the same time.

To give a harness its own isolated store, set `IRONMEM_DB_PATH` in its plugin config:

```toml
# ~/.codex/config.toml — Codex-only store
[mcp_servers.ironmem.env]
IRONMEM_DB_PATH = "~/.ironmem/codex.sqlite3"
```

## Startup Behavior

`ironmem serve` uses a two-phase init so the harness is never left waiting at startup:

| Phase | What happens | Typical time |
|-------|-------------|--------------|
| Phase 1 | DB open + schema migration | ~50 ms |
| Phase 2 | ONNX model load + auto-bootstrap + mine (background thread) | 5–120 s |

`search` returns `{"warming_up": true, "results": []}` immediately while Phase 2 is still in progress — treat that as "retry shortly", not as "no matches". If startup fails terminally, `search` returns `isError: true` instead, rather than promising results shortly from a server that is never coming up.

When ready, `search` returns bounded query-aware `excerpt` values plus a stable
`id` reference by default, with `content_mode` set to `"excerpt"`. Pass
`full:true` for bounded full-content search results (subject to the existing
per-field and aggregate response caps), with `content_mode` set to `"full"`.
For the complete body, dereference each result's `id` with `get_drawer`.

Write-shaped tools (`add_drawer`, diary writes, `code_map_write`) never return that soft body — they block until readiness resolves, bounded by `Config::write_readiness_timeout()`, then perform the real write, or report `isError: true` if readiness resolves failed or the timeout expires. A success-shaped result therefore always means the write happened, so writes are safe to issue during warm-up. The wait is bounded by:

| Variable | Default | Effect |
|---|---|---|
| `IRONMEM_WRITE_READINESS_TIMEOUT_SECS` | `90` | How long a write-shaped tool waits for readiness before giving up and returning `isError: true`. Clamped to a 24-hour maximum; larger values are clamped and unparseable values fall back to the default. |

`status` stays answerable in every state — it is the diagnostic endpoint, so it reports a failed gate rather than erroring on it. Alongside the existing `warming_up` bool it returns:

| Field | Values | Meaning |
|---|---|---|
| `readiness` | `"ready"`, `"warming_up"`, `"failed"` | Distinguishes "keep polling" from "this server is not coming up". |
| `readiness_error` | reason string, or `null` | Client-facing reason when `readiness` is `"failed"`; `null` otherwise. |

A client that polls must treat `readiness: "failed"` as terminal — the server needs a restart — and stop polling rather than waiting for a `warming_up: false` that will never arrive.

Requests on a single connection are pipelined, for both the stdio transport and daemon connections, so a write parked on the readiness gate does not block later requests on that same connection. Reads may therefore be answered out of request order; clients match responses to requests by `id`, so order is not significant.

Mutations are held to their arrival order and run one at a time per connection. The guarantee is that **no mutation executes after a mutation that was refused on the same connection**: each write is either executed in arrival order or refused, and once one is refused for backlog overflow (more than 64 writes queued), later writes on that connection are refused too until the backlog drains. So a `delete_drawer` can never land without the `add_drawer` it was meant to follow. Reads are never refused by this rule and continue to be answered throughout.

A write is classified by its arguments, not just its name — `collab_recv` with `auto_ack: true` acks the messages it returns, and any collab call carrying a `handoff_token` claims the generation lease, so both count as writes for ordering and for `IRONMEM_MCP_MODE` gating. In read-only mode the mode gate lets a plain `collab_recv` through; only the write-triggering argument is refused.

Note that passing the mode gate is not the whole story for collab reads: a session that has already been handed off (generation > 0) requires a `handoff_token` to touch at all, and presenting one is itself a write. So a read-only client can follow a session it joined from generation 0, but cannot attach to one that has since been handed off.

## Benchmarking

Compare against a local `mempalace` checkout:

```bash
# Full comparison (requires ~/git-repos/mempalace)
python3 scripts/benchmark_vs_mempalace.py \
  --documents 100 \
  --queries 20 \
  --runs 2 \
  --output-json /tmp/ironmem-vs-mempalace.json

# ironmem only (no mempalace required)
python3 scripts/benchmark_vs_mempalace.py \
  --ironmem-only \
  --documents 100 \
  --queries 20 \
  --runs 3

# Capture server logs for debugging
python3 scripts/benchmark_vs_mempalace.py --ironmem-only --debug-stderr
```

The harness measures startup latency (connect only), warmup time (model load + bootstrap), add/search/delete/status/taxonomy latency (p50 and p95), search hit rate, and post-WAL-checkpoint storage size. File mining is excluded — the benchmark targets common MCP tool surfaces only.

Key benchmark flags:

| Flag | Description |
|------|-------------|
| `--documents N` | Synthetic documents to ingest (default: 100) |
| `--queries N` | Searches per run (default: 20) |
| `--runs N` | Fresh runs per backend (default: 1) |
| `--seed N` | Dataset seed for reproducibility (default: 42) |
| `--ironmem-only` | Skip mempalace; useful without the Python stack |
| `--debug-stderr` | Write server stderr to `/tmp/ironmem-*-stderr-*.log` |
| `--output-json PATH` | Write machine-readable results to a JSON file |
| `--keep-temp` | Keep the temporary benchmark workspace for inspection |

### Benchmark Notes

- `IRONMEM_AUTO_BOOTSTRAP=0` is set automatically by the harness so one-time bootstrap cost does not pollute latency measurements
- Warmup time (model load) is tracked separately from connect latency
- Storage is measured after a SQLite WAL `TRUNCATE` checkpoint for a fair comparison
- Search uses 5x overfetch (minimum 30 candidates) to maintain recall when needle documents are diluted by unrelated context

### LLM rerank (opt-in)

Enable a Claude Haiku rerank pass over the top-K candidates by setting:

```bash
export IRONMEM_RERANK=llm_haiku
ironmem serve
```

| Env var | Default | Effect |
|---|---|---|
| `IRONMEM_RERANK` | (unset) | Set to `llm_haiku` to enable the LLM rerank stage. Strict string-enum — `1`/`true` do NOT enable. |
| `IRONMEM_RERANK_TOP_K` | `20` | How many top candidates feed the reranker. Smaller = faster. |
| `IRONMEM_LLM_RERANK_MODEL` | `claude-haiku-4-5` | Model alias passed to `claude --model`. |
| `IRONMEM_LLM_RERANK_TIMEOUT_MS` | `5000` | Wall-clock timeout per rerank call. |
| `IRONMEM_SHRINKAGE_RERANK` | `1` | Set to `0` to disable the existing lexical shrinkage rerank (eval-only). |
| `IRONMEM_SHRINKAGE_WORD_BOUNDARY` | `1` | Set to `0` to revert the shrinkage rerank's keyword/name matcher to legacy substring behavior. Default ON: word-boundary regex match with light English suffix tolerance (s\|es\|ed\|ing\|ion\|ions). |
| `IRONMEM_LLM_RERANK_BACKEND` | `cli` | `cli` shells out to the local `claude` CLI (subscription auth, ~1-3s per call). `api` POSTs directly to `api.anthropic.com/v1/messages` (faster, billed). |
| `IRONMEM_LLM_RERANK_MAX_TOKENS` | `8` | `max_tokens` for the API backend. Pick-one prompt at `temperature=0` emits a bare integer. Ignored by `cli` backend. |
| `ANTHROPIC_API_KEY` | (unset) | Required when `IRONMEM_LLM_RERANK_BACKEND=api`. The standard convention. |
| `IRONMEM_ANTHROPIC_API_KEY` | (unset) | Scoped fallback for users who keep `ANTHROPIC_API_KEY` unset so their `claude` CLI uses subscription auth. |

Requires the local `claude` CLI on `PATH` (Claude Code subscription provides auth — no API key needed). On `claude` CLI absent or subprocess error, the search returns the un-reranked candidates and a `WARN` line is logged — graceful degradation, never an error to the caller.

Expected p95 latency with rerank enabled: ~1-3 seconds per query (subprocess startup + Haiku inference). Acceptable for opt-in; off by default.

### Preference enrichment (off by default; experimental scaffolding)

Default OFF. The pref-enrich experiment did not meet its target lift on LongMemEval; the retro was a developer-local document and is not in-tree. The infrastructure (PreferenceExtractor trait, pipeline collapse step, sentinel-prefix sibling drawers) is preserved for future synth-doc strategies.

| Variable | Default | Effect |
|---|---|---|
| `IRONMEM_PREF_ENRICH` | (unset, off) | Set to `1` to enable synthetic-preference-doc enrichment at ingest. |
| `IRONMEM_PREF_EXTRACTOR` | `regex` | `regex` (V4 pattern set) or `llm` (single-shot LLM summarize). |
| `IRONMEM_PREF_LLM_BACKEND` | `cli` | `cli` (claude subprocess) or `api` (direct ureq). |
| `IRONMEM_PREF_LLM_MODEL` | `claude-haiku-4-5` | Model alias for the LLM extractor. |
| `IRONMEM_PREF_LLM_TIMEOUT_MS` | `15000` | Wall-clock cap per LLM extraction call (capped at 60_000). |
| `IRONMEM_PREF_LLM_MAX_TOKENS` | `200` | `max_tokens` for the API backend. Ignored by `cli`. |

### Knowledge-graph fan-out caps (on by default)

Bound how many triples the KG layer serves and walks so a well-connected hub entity can't dump every relationship into MCP responses or the KG-boost loop. Both read fresh each call; the `kg_query` MCP tool also accepts a per-request `limit`.

| Variable | Default | Effect |
|---|---|---|
| `IRONMEM_KG_QUERY_LIMIT` | `50` | Max currently-valid triples `query_entity_current` returns (the `kg_query` tool and the KG-boost 1-hop fetch). Truncation is deterministic — ordered by `extracted_at DESC, id ASC`. `0` falls back to the default. |
| `IRONMEM_KG_BOOST_FANOUT` | `32` | Max distinct related entities the KG boost walks to across all mentioned entities, bounding the per-triple entity lookups a high-degree hub would otherwise trigger unbounded. `0` falls back to the default. |

### UserPromptSubmit recall (Claude Code only)

On every prompt with enough content (below), ironmem runs a bounded, fail-closed recall lookup and injects
sanitized untrusted-memory excerpts as `hookSpecificOutput.additionalContext`.
The ordinary path is local FTS5/BM25, followed by optional KG-triple and
diary recall; the embedder is never loaded. Codex registers no UserPromptSubmit
hook.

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
containing every word of the prompt (after stemming): a word with a hyphen or
an apostrophe must appear as its parts side by side, upper-case `AND`, `OR`,
`NOT` and `NEAR` are dropped rather than read as operators (unless quoted on
their own, as in `"NOT"`), and a token with no
letter or digit is ignored. A non-Git subdirectory of a mined non-Git root
doesn't see the root's other files ([#388](https://github.com/ironrace/ironmem/issues/388)),
and a non-Git `$HOME` used directly as the workspace takes in everything mined
below it ([#389](https://github.com/ironrace/ironmem/issues/389)). A new
subdirectory of a checkout counts as its own workspace until a file in it is
added to Git.

Hybrid recall is opt-in. When enabled, the hook only borrows an already-ready
shared daemon through its Unix socket for vector IDs; it never initializes,
starts, or warms a daemon and never opens the daemon's database or embedder.
Missing/unready daemon, connection or I/O deadline, malformed/error response,
empty qualifying recall, DB/lock failure, or the hook deadline all fall back to
the local BM25/KG/diary result (or emit no context). The hook abandons its
worker/read at the deadline and exits successfully; a fallback is not an error.

Operational cost: with hybrid recall enabled, each prompt may leave the
shared-daemon search work running after the hook abandons its read. If that
daemon search has LLM reranking enabled (`IRONMEM_RERANK`, read in the *daemon*
process, not the hook's), the rerank can therefore add latency and
API/subprocess cost per prompt even when the hook ultimately falls back or
injects nothing — and your prompt text reaches whatever backend that rerank is
configured to use. Keep hybrid and daemon reranking opt-in when that cost is
not desired.

Fusion of the daemon's IDs with local BM25 reuses the shared search pipeline's
weighted RRF, so `IRONMEM_RRF_K` and `IRONMEM_BM25_SPARSE_THRESHOLD` also shape
which excerpts are injected. Unlike the `IRONMEM_PROMPT_HOOK_*` knobs above,
those two are cached per process rather than re-read per prompt. Hybrid recall
is a no-op on non-Unix platforms, and restricted `IRONMEM_MCP_MODE` suppresses
all recall injection.

| Variable | Default | Effect |
|---|---|---|
| `IRONMEM_PROMPT_HOOK_BUDGET_MS` | `150` | Hard wall-clock budget for the whole hook, milliseconds. Non-positive/unparseable falls back to the default; capped at `1000`. |
| `IRONMEM_PROMPT_RECALL_HYBRID` | off | Set to `1`, `true`, or `yes` to ask a ready shared daemon for vector candidates. Other values leave hybrid recall off. No daemon is initialized or spawned by the hook. |
| `IRONMEM_PROMPT_HOOK_HYBRID_BUDGET_MS` | `60` | Maximum wall-clock time for the hybrid vector request, and how long the hook will wait for its answer. Non-positive/unparseable falls back to `60`; the effective request also cannot exceed the outer hook budget after its reserve. |
| `IRONMEM_PROMPT_HOOK_HYBRID_LIMIT` | `5` | Maximum vector candidates considered. Clamped to `1`–`10`. A daemon returning more rows than this is treated as out of contract and ignored. |
| `IRONMEM_DAEMON_SOCKET` | `<state_dir>/daemon.sock` | Which daemon the hook borrows for hybrid recall. The path must be the socket itself (a symlink is rejected); a missing or non-socket path falls back to local recall. |
| `IRONMEM_PROMPT_HOOK_MAX_HITS` | `3` | Max memory excerpts injected per prompt. Clamped to `1`–`3`. |
| `IRONMEM_PROMPT_HOOK_MIN_SCORE` | `0.0` | Minimum BM25 score a hit must clear (higher = better). `0.0` lets any FTS match through, since `MATCH` already filters relevance. |
| `IRONMEM_PROMPT_HOOK_SUMMARY_MAX_BYTES` | `120` | Byte cap for each injected one-line excerpt. |
| `IRONMEM_PROMPT_HOOK_KG` | on | Set to `0`, `false`, or `no` to disable KG-triple recall. Other values use the default (enabled). |
| `IRONMEM_PROMPT_HOOK_KG_MAX_TRIPLES` | `3` | Maximum KG triples injected per prompt. Clamped to `1`–`5`. |
| `IRONMEM_PROMPT_HOOK_DIARY` | on | Set to `0`, `false`, or `no` to disable diary recall. Other values use the default (enabled). |
| `IRONMEM_PROMPT_HOOK_DIARY_MAX` | `1` | Maximum diary excerpts injected per prompt, counting only entries that match the prompt (it used to cap the newest entries, matching or not). Clamped to `1`–`3`. |
| `IRONMEM_PROMPT_HOOK_DIARY_LINE_BYTES` | `120` | Byte cap for each injected diary line. |
| `IRONMEM_CONTEXT_NOTICE` | on | Set to `0`, `false`, `no`, or `off` to disable prompt-hook context occupancy notices while keeping per-prompt memory recall and occupancy metric sampling active. Any other value leaves notices enabled. |
| `IRONMEM_CONTEXT_WARN_PCT` | `0.60` | Context-occupancy fraction at which the hook injects a soft warning line (`>= warn`, `< handoff`). Unparseable or outside `0.0..=1.0` falls back to the default. If the resolved warn value `>=` handoff value, both revert to defaults to preserve the `warn < handoff` invariant. Occupancy uses `IRONMEM_CONTEXT_WINDOW` as the denominator. |
| `IRONMEM_CONTEXT_HANDOFF_PCT` | `0.80` | Context-occupancy fraction at which the hook injects the handoff instruction (`>= handoff`). Same parsing/clamping and `warn < handoff` invariant as above. |

### Metrics (instrumentation; on by default)

ironmem records lightweight per-call metrics (MCP response sizing + transcript occupancy) into the migration-008 tables. See `docs/METRICS_SPEC.md` (§5, §8). All writes are best-effort — a metrics failure never breaks an MCP response or a hook.

Collab tool responses use their explicit session IDs for metrics attribution.
An unscoped call is stamped only when exactly one Collab scope is live; with
multiple scopes it is deliberately unstamped rather than assigned to the wrong
session.

| Variable | Default | Effect |
|---|---|---|
| `IRONMEM_METRICS` | (unset, on) | Global kill switch. Set to `0`, `false`, `no`, or `off` to disable all metric writes. Any other value (including `1`) leaves metrics enabled. |
| `IRONMEM_CONTEXT_WINDOW` | `200000` | Occupancy denominator (tokens). Non-positive/unparseable values fall back to the default. Set to the harness's effective window for accurate `occupancy_pct`. |
| `IRONMEM_SESSION_ID` | (unset) | Override seam that pins the harness session id for `session_summary` co-keying when the MCP `initialize` request does not carry one. Primarily for testing. |
| `IRONMEM_HARNESS` | (unset) | Override seam pinning metrics harness attribution to a registered harness such as `claude`, `codex` or `agy` (`antigravity` also resolves to `agy`; `gemini` is a deprecated alias of `agy` and prints a deprecation notice), otherwise learned from `initialize.clientInfo` (a client name containing `antigravity` or `gemini` counts as `agy`). Primarily for testing. |

### MCP response compaction (off by default)

Set `IRONMEM_COMPACT_RESPONSES=1` to compact eligible MCP responses. The
current allow-list contains `search`: its homogeneous `results` array is sent
as a lossless `__compact_v1` column envelope, which consumers can expand back
to the original row array. The same opt-in trims oversized `failure_report`
log bodies while retaining the classification prefix and final actionable
lines. With the variable unset or any value other than `1`, response shapes
and failure-report length validation are unchanged.

When metrics are enabled, compacted responses record their original and
compacted JSON byte counts in `token_usage` for savings analysis.

#### Reporting

`ironmem report` renders the recorded metrics (see `docs/METRICS_SPEC.md` §10 + the §7 cost table):

```bash
ironmem report                                  # human-readable text
ironmem report --json                           # stable JSON for tooling
ironmem report --task <tag> --since 2026-06-01  # scope to one task / start date (RFC3339 or YYYY-MM-DD)
```

It surfaces tokens-to-done by task and phase, the measured-vs-estimated split, iteration counts/outcome, repeated MCP-response sizing (including top tools by collab session), and a merged-only headline. Cost is **§7-derived** (the stored provider figure is reported separately as `provider_reported_cost_usd`); `baseline_ready` / `baseline_task_count` track the Phase-6 ≥10-measured-task recording gate (§11.5).

For the response-size regression gate, use the offline capture/check helper:

```bash
python3 scripts/collab_baseline.py check \
  --baseline docs/BENCHMARKS/collab-baseline.json \
  --report docs/BENCHMARKS/fixtures/issue-212-reference-report.json
```

To capture a collab report plus review-artifact compression evidence, pass one
or more repeatable `--review-artifact PHASE=PATH` values. The artifact footer
records source/artifact bytes and estimated tokens; capture rejects malformed,
negative, or non-shrinking profiles.

```bash
python3 scripts/collab_baseline.py capture \
  --session <session-id> --output /tmp/collab-baseline.json \
  --review-artifact global_review=/tmp/global-review-diff.txt
```

It validates the report schema, requires every baseline `(harness, tool)`
distribution to be present, and fails closed on malformed p95 values or a
relative p95 increase above the baseline threshold. Review-artifact profiles
are recorded beside that report data for repeatable measurement; they are not a
workflow token or savings claim. The committed reference is MCP-response sizing
only. See
[`docs/BENCHMARKS.md`](docs/BENCHMARKS.md#mcp-response-baseline-issue-212) for
the provenance and the no-measured-phase-data limitation.

### `ironmem dashboard`

Start a **local, loopback-only, read-only** HTTP server for inspecting the
configured SQLite store in a browser — useful for debugging memory content, code
maps, collab sessions, and metrics without raw SQL:

```bash
# Start on the default port (7384) at 127.0.0.1
ironmem dashboard

# Use a specific database and an ephemeral port (prints chosen URL)
ironmem dashboard --db /path/to/memory.sqlite3 --port 0

# Emit startup metadata as JSON (url, db_path, schema_version)
ironmem dashboard --port 0 --json
```

**Security model (enforced, not advisory):**

- Binds `127.0.0.1` (loopback) by default. A non-loopback `--host` is rejected
  unless `--allow-non-loopback` is explicitly passed (a warning is printed).
- The database is opened **read-only** — the dashboard never creates, modifies,
  or migrates the file. A missing or schema-mismatched database fails fast with
  a clear message (`db not found at <path>` / `schema version mismatch: expected N, found M`).
- Only `GET` and `HEAD` requests are served; all other methods return `405`.
- List/report responses are bounded with `?limit=` (default 50, max 500).
- No authentication; keep it loopback-only on shared or networked machines.

**Endpoints served:**

| Route | Description |
|---|---|
| `GET /` | Single-page HTML dashboard (Memory / Code Maps / Sessions / Reports) |
| `GET /api/summary` | Quick headline counts (total drawers, wings, KG stats, schema version) + `model_status` warming label |
| `GET /api/memory` | Drawer list with `?wing=`, `?room=`, `?limit=` filters; `?id=<drawer_id>` returns one full drawer |
| `GET /api/code-maps` | Code-map rows with `?repo=`, `?area=`, `?limit=` filters; each row carries a `freshness` badge |
| `GET /api/sessions` | Compact collab session summaries with `?limit=` (plan refs only, no full bodies) |
| `GET /api/report` | Metrics report JSON with optional `?task=`, `?since=`, `?limit=` filters |

**Warming status (`model_status`):** `/api/summary` reports embed-model cache
readiness as `ready` / `missing` / `corrupt` / `unreadable`. This answers *"can
it embed?"* (model files present and intact) — **not** whether memory is
populated (that's `total_drawers`). The UI surfaces both so warming is never
misread as content readiness. The status is checksummed **once at startup**
(the model is hundreds of MB, so it never runs per request); restart the
dashboard to re-check after a model finishes downloading.

**Code-map freshness:** each `/api/code-maps` row carries a `freshness` badge
computed with a hybrid strategy. When the map's stored canonical worktree path
resolves, the real freshness engine runs (`git diff` against `HEAD`) and reports
`fresh` / `stale` (with changed-file count) / `rescout`. When the path is absent
(worktree not checked out here), it falls back to a build-age bucket (`fresh`
<7d / `aging` <30d / `stale`) derived from `built_at`. When the path exists but
cannot be read (permission/transient I/O error), freshness is reported as
`rescout` rather than a misleading age signal. The git diff is memoized per
`(repo, head_sha)`, so listing many areas of one repo runs at most one `git
diff` per distinct build SHA. `head_sha` is always shown for provenance.

**Remediation hints:** each section links to the real CLI command that acts on
it — `ironmem mine <dir>` and `ironmem reembed` for memory, `ironmem mine <dir>`
+ `ironmem doctor` for stale/rescout maps (there is no `code-map refresh`
subcommand), `ironmem report` for sessions/metrics, and `ironmem doctor` /
`ironmem context` for cache health. These are static text — no user-controlled
data is rendered.

### Excluded benchmark crates

These crates live under `benchmarks/` and are excluded from the Cargo workspace. They are standalone benchmark runners that never import ironmem crates at runtime.

- `benchmarks/provbench/baseline/` — §0c–§1 ProvBench LLM-as-invalidator baseline. See [benchmarks/provbench/SPEC.md](benchmarks/provbench/SPEC.md).
- `benchmarks/abeval/` — §11 A/B harness (corpus + dry-run smoke; no paid runs). See [benchmarks/abeval/README.md](benchmarks/abeval/README.md).

## Versioning

This project uses [Semantic Versioning](https://semver.org/). The canonical version is in `crates/ironmem/Cargo.toml`. Plugin JSON files (`.codex-plugin/plugin.json`, `.claude-plugin/plugin.json`) must match this version — enforced by CI. See [CHANGELOG.md](CHANGELOG.md) for release history.
