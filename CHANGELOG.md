# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Optional background mining for non-plugin Claude Code hooks (#418).**
  On Unix run `scripts/install-ironmem.sh --hook-mining` with
  `IRONMEM_MCP_MODE` unset. Remove `IRONMEM_HOOK_MINING=1` from Stop and
  PreCompact and unset any inherited opt-in to disable it. Explicit modes
  take precedence. The worker mines changed source, docs and configuration
  under `cwd`, skipping ignored, binary, external and over-512-KiB files,
  and hidden paths by default. Hooks wait up to 250 ms to queue work.
  One worker per store runs up to 10 minutes with a default 60-second
  interval after writes. Each folder gets 50,000 entries, 64 files,
  128 chunks or 20 seconds of mining (the first file can finish), and up
  to 256 removals per run. Check `ironmem doctor` for `hook_mining` results
  and `mined_rows` age. See the [guide](README.md#background-workspace-mining).

### Changed

- Autopilot selects Standard, Thorough or Deep review from the full PR and issue requirements. Review and advance share independent reviewer sessions, focused checks and durable evidence. Standalone merge rechecks the same policy and live PR. Legacy verdicts alone cannot authorize a merge. Deep requires a human merge on GitHub. See [configuration and recovery](docs/AUTOPILOT.md#review-policy-and-evidence) (#455, #463).
  - If the base moves during a review, the PR changes before every reviewer has voted, or a GitHub read or write then fails, `review` prints the report with a `retry` reason and exits nonzero, with or without `--json`. Run it again. Saved votes are reused on the same snapshot. Check `advance` output for `problems` even on success. A stale verdict does not count as a remediation round.
  - Three reviews in a row set aside because the PR or its base changed are held for a human. A review repeated only for a new base does not use up a second round.
  - An interrupted review still counts as context. The next reviewer sees its unanswered objections, even after a push. The review tier never drops while the head and review settings stay the same, and risk that a reviewer reported counts for the rest of the PR.
  - A correctness or security finding on a passing vote that no check confirmed or ruled out holds for a human. The hold stays through later reviews of the PR, a push included, until its check settles it. If it names no check, a person has to merge the PR. Such a finding from a vote that asked for changes holds a later pass of the same commit only.
  - If a reviewer or check was cut off, or its result could not be saved, every review of that commit holds for a human until the next push.
  - A newly armed fix is withdrawn if the merge guard finds the PR changed or cannot read it. Any fix is withdrawn if its PR closes, merges or is replaced, or if every reviewer in a newer review of the same or a later commit passes it, hosted Codex excepted. A fix for a defect that a check reproduced stays until the next push. New findings on the same commit replace the old ones. If a paid attempt at a withdrawn fix was never recorded, the next `run` records it and starts nothing new.
  - If a person merged another commit, Autopilot keeps the worktree and records no green gate for it. It also keeps the worktree while a paid attempt is unrecorded or another PR is open on the branch.
  - Hidden characters such as soft hyphens, tag characters and variation selectors are removed from structured and hosted reviews before they are stored. A collab abandon `reason` with one is refused.
  - Autopilot compares the full PR snapshot once more just before it merges. Require up-to-date branches on GitHub to rule out a base change after that.
  - `advance` leaves a PR alone if its issue is closed or loses `agent:ready`, or if the repository's gate loses its approval, while a review runs.
  - A success records the gate it passed. After you approve another gate, `advance` waits until `autopilot regate`, or the attempt at an armed fix, has passed that one. A Claude session that was told to pass the old gate is replaced, not resumed.
  - A success is recorded for the commit its run ended at. Commits made after that are not taken as green.
  - Pull requests from forks are ignored. If GitHub lists 100 or more for an issue branch, Autopilot stops for that issue.
  - Credentials with a quoted key, as in JSON, are redacted, also in findings stored earlier.
  - Reports name the selected reviewer that Opus replaces at Thorough. `advance` prints one `review reason (<reviewer>):` line for each reviewer that asks for changes.
  - **Upgrading existing PRs.** Refresh the base and head in your trusted checkout, then run `autopilot review` again for PRs with only legacy verdicts, or whose review finished under an earlier version. For ready issues with an approved gate and a successful attempt, `advance` can review again. Budget for new reviews. Thorough and Deep require Claude Opus, `ANTHROPIC_API_KEY` and focused checks. Deep also requires a human merge on GitHub.
  - For standalone `autopilot merge`, repeat the original checkout, database, reviewer and evidence settings. Rehearse with `--dry-run` first. See the [upgrade steps](docs/AUTOPILOT.md#upgrading-an-existing-review).

- **Mining state is kept per store (#418).** Stores other than
  `~/.ironrace-memory/memory.sqlite3` used to share its mining manifests, so
  one store could skip files another had mined. Each now has its own. After
  upgrading, the first mine of a folder rechecks its files against the
  database once and re-embeds only missing or changed ones.

### Fixed

- **A folder name that is not a valid wing or room no longer stops mining
  (#418).** Names such as `x` or `日本語` now use `workspace` or `general`.

## [0.8.0] - 2026-12-21

Autopilot can now report project status, use hosted Codex reviews and
explain when a reviewer times out. This release also adds Antigravity
support and improves search and hook diagnostics. See **Changed** for
the new doctor output and Rust API changes.

### Added

- **Structured reviewers and review budgets (#457, #458).** The library
  can run independent review sessions, verify Claude Opus model evidence
  and reserve the budget for an entire round before starting a reviewer.
  Tier-based dispatch remains disabled in the live CLI until #462.
- **Optional context notices (#452).** Set `IRONMEM_CONTEXT_NOTICE=0`
  to suppress occupancy notices while keeping prompt recall enabled.

- **Autopilot review snapshots (#456).** The library now pins review
  evidence to the full PR and its requirements, prepares private checkouts
  and records review tier decisions. Live review and merge behavior is
  unchanged.

- **Hosted Codex GitHub reviews for Autopilot (#454).** Select
  `--reviewer codex-github` with `review` or `advance` to read the live PR's
  trusted Codex code review. Autopilot may post one `@codex review` comment
  per invocation and waits up to 20 minutes. Hosted attempts count toward
  the daily unpriced review cap. Clean reviews still hold for a human
  because the hosted review supplies no independent risk class.
- **`ironmem doctor` reports hooks that leave a store stale (#377).** Three
  new lines. `hooks` names any of the plugin's four Claude Code hooks missing
  from `~/.claude/settings.json` (or reports that the enabled plugin supplies
  them). It warns when a SessionStart or UserPromptSubmit hook fails or may
  fail to start (a Stop or PreCompact that fails to start is reported on
  `hook_mining`), including a hook whose program is a full path or `~/...`
  that does not exist or is not an executable file (`SessionStart is wired to
  <path>, which does not exist, so no memory context is loaded at session
  start`, hint `correct the program path in that settings.json entry, or
  remove the entry and re-run scripts/install-ironmem.sh to wire it again (the
  installer leaves an entry that is already wired as it is)`). It warns when
  the enabled ironmem plugin and hand-wired entries in `settings.json` both
  supply a hook ("so those hooks run twice"; the hint says to "remove the
  hand-wired ironmem entries from settings.json"), or one copy does not start
  (`the hand-wired <Event> is wired to <path>, which does not exist, so only
  the plugin's copy runs`). It warns when the `hooks` block is mis-shaped
  (`Claude Code hooks: cannot read the hooks in <path>: <reason>`, such as
  `hooks.Stop is not an array` or `hooks is not an object`, hint `fix hooks in
  settings.json by hand (it must be an object, and each hooks.<event> an array
  of hook groups), then re-run scripts/install-ironmem.sh, which refuses the
  file until then`), and when `settings.json` sets `disableAllHooks` to `true`
  (`Claude Code hooks: <path> sets disableAllHooks to true, so Claude Code runs
  no ironmem hook unless a project's settings set it back to false: no memory
  context is loaded at session start, prompt recall is off and no hook mines
  workspace files`, hint `remove disableAllHooks from settings.json or set it
  to false`). A hook behind a quoted mode prefix (`"IRONMEM_MCP_MODE=trusted"
  ironmem hook stop`) reads as missing, because the shell runs a program with
  that name. `hook_mining` says whether Stop/PreCompact can mine, with each
  hook's effective `IRONMEM_MCP_MODE` and where it came from (`Stop: wired to
  <path>, which does not exist -> does not run` for a missing program); it is
  skipped when the hooks cannot be read (`hook mining: skipped (the hooks in
  settings.json cannot be read)`) or are all disabled (`hook mining: skipped
  (disableAllHooks is true in settings.json; see the hooks line)`). A mode
  doctor sees only in its own environment is reported as applying to a Claude
  Code launched from that shell. `mined_rows` shows how old the newest mined
  row (a chunk of a workspace file) is and warns past 7 days, which an
  unchanged workspace also triggers; with no mined row, its hint lists
  everything that mines. Doctor reads exec-form hook entries (`args` set to an
  array of strings, which Claude Code runs with no shell) as that argument
  vector: `env`, `command` and `nohup` apply to it (`exec`, a shell builtin
  with no program, does not, so such an entry never starts and reads as
  missing; a shell-form `env exec`, `nohup exec` or `exec exec` reads as
  missing too), `bash -c` reads its string as a shell command, a `${...}`
  placeholder counts as unknown, any other `$` is literal, a `~/` program is
  read as not expanded (exec form runs no shell, and the hooks docs list no
  `~` expansion), and an entry whose `args` is anything else is skipped. The
  read-only hint for a run inside an exec-form `bash -c` string says to put
  `IRONMEM_MCP_MODE=trusted` before the ironmem command inside that string.
  When `settings.json`'s `env` sets a writing `IRONMEM_MCP_MODE`, the install
  hints say the hooks the installer wires mine. On a non-plugin install a
  command whose program or wrapper script uses `${CLAUDE_PLUGIN_ROOT}` reads
  as not running (`Stop: wired to ${CLAUDE_PLUGIN_ROOT}/hooks/ironmem-hook.sh,
  which uses ${CLAUDE_PLUGIN_ROOT}, a variable Claude Code sets only for
  plugin hooks -> does not run`), since Claude Code leaves that variable unset
  for a `settings.json` hook (measured on 2.1.329). A shell command that gives
  the variable a default that is not empty (`${CLAUDE_PLUGIN_ROOT:-/path}`,
  also `-`, `:=` and `=`) runs the default where the shell expands that use,
  so doctor and the installer read it as running. A use the shell does not
  expand (in single quotes, or with a backslash before its `$`) and an
  exec-form entry (no shell) are still read as not running.
  `export -n IRONMEM_MCP_MODE` reads as taking the mode away from the hooks
  after it, and `export -f` as leaving it alone. A program path whose
  lookup fails for another reason than not found (a file used as a
  directory, a symlink loop, a directory the user may not search) reads as
  `cannot be reached (<reason>)`. Doctor follows `export`, `unset` and a plain
  `IRONMEM_MCP_MODE=v` earlier in the same command, and reads a backslash in
  double quotes as POSIX does. When the ironmem command is not the first
  simple command of its entry (`cd /x && ironmem hook stop`), the read-only
  hint says to add `export IRONMEM_MCP_MODE=trusted;` at the start instead of
  a prefix that would not reach it. A missing hook whose entry mentions its
  command (behind `timeout`, `if` or `{ }`) gets a hint not to re-run the
  installer, which would add a second copy. A `settings.json` that is a
  dangling symlink, not a regular file (a FIFO), over 8 MiB or not UTF-8 is
  reported, not read, and so is a `~/.claude` that is not a directory; a
  non-string `env.IRONMEM_MCP_MODE` gets a hint; control characters from the
  file are escaped in doctor's lines. The plugin path's OK lines say `(if the
  plugin's wrapper starts; doctor does not check the plugin's own files)`:
  the wrapper refuses to start when the binary's version differs from the
  plugin's. A newest mined row dated in the future warns about the clock.
  Problems are warnings and never fail `doctor` (exit 0). Known limit: the
  `mined_rows` read is unindexed, a full scan of the drawers table once per
  `doctor` run.
- **`scripts/install-ironmem.sh` wires the Claude Code hooks (#377).** It now
  appends the four hooks to `$CLAUDE_HOME/settings.json` (override with
  `CLAUDE_SETTINGS_JSON`) unless the ironmem plugin is enabled. Hooks
  already wired, in shell or exec form, and all other hooks and keys are left
  alone. A shell-form command counts as
  wired when ironmem is in program position, as doctor reads it (so `echo
  ironmem hook stop` and a comment do not, and `hook --harness <v> <name>`
  and a quoted name do); unlike doctor, the installer reads an operator
  inside quotes or a comment as the start of a command. A command whose
  program or script path uses `${CLAUDE_PLUGIN_ROOT}` does not count as
  wired: Claude Code leaves that variable unset for a `settings.json` hook
  (measured on 2.1.329), so the installer adds its own and warns that the old
  entry does not run outside the plugin and can be deleted (naming only the
  event). When an already-wired
  hook names a program by a full path (or `~/...`) that is not the same file
  as the installed one, and none of its commands names the installed one, a
  WARN names the event and that program path (not the whole entry, which can
  carry a token); a bare `ironmem` on `PATH`, a `$HOME/...` path and a
  wrapper script run as `bash <script>` get none, while the plugin's
  `ironmem-hook.sh` or `ironmem-mcp.sh` named directly as the program gets
  one, as doctor checks it. An exec-form `~/` program gets a WARN (doctor
  reads it as not expanded), and is left wired. With the plugin enabled it
  wires none and warns when `settings.json` also hand-wires any of the four
  (the hook runs twice where both copies start). With `disableAllHooks` set
  to `true` it still wires them (a project's settings can set it back) and
  warns that Claude Code runs none of them instead of printing the mining
  line. `--skip-hooks` skips only the hooks (the MCP server is still
  registered); `--skip-wiring` skips both. Without `--skip-hooks`, a re-run
  adds back any of the four you deleted. Without `jq` it prints the four
  entries to add by hand, with a note to skip them when the plugin is
  enabled. If settings.json cannot be read or written, holds more than one
  JSON value, or is changed by another program while the script runs, it
  warns, wires nothing, leaves the file as it was, and the install continues.
  The merged file is written to a temp file beside the file a symlink chain
  ends at and renamed onto it, so a dotfiles symlink stays a symlink, a reader
  never sees a partial file, and a write that fails partway leaves the old
  one; a hard link to the file is not kept, and a new `settings.json` is
  created mode 0600. The warning tells invalid JSON (with jq's own error), an
  empty file, and a file that is not a JSON object with array-valued hooks
  (including `"hooks": false`) apart, and for a settings file other than
  `~/.claude/settings.json` it says `ironmem doctor` does not read that file.
  The wired hooks set no `IRONMEM_MCP_MODE`, so they run read-only and don't
  mine unless trusted reaches them (the line printed after wiring says they
  mine when the file's `env` sets it, that they do not when it sets another
  value, and otherwise that the environment Claude Code is launched with
  decides); a cheaper way to mine outside the plugin is #418. The installer's
  jq programs use only jq 1.5 builtins. The binary itself is now installed
  under a temporary name and renamed into place, so a hook that starts
  mid-install runs the old or the new whole binary, and a relative
  `IRONMEM_INSTALL_DIR` is made absolute, since hooks and MCP clients start in
  directories of their own.
- **Antigravity (`agy`) replaces the Gemini CLI harness (#435).** Gemini CLI
  is deprecated upstream in favour of Antigravity. `ironmem agy <repo>
  [prompt]` launches `agy` with ironmem attached and passes the prompt as
  `-i <prompt>`. The launcher and `doctor` use Antigravity's global MCP
  config, `~/.gemini/config/mcp_config.json`, which does not move with
  `XDG_CONFIG_HOME`. `scripts/install-ironmem.sh` wires that file and
  Antigravity's `~/.gemini/config/hooks.json` (an `ironmem` hook group for
  `SessionStart`, `PreInvocation` and `Stop`; other hook groups are left
  alone) only when `agy` resolves on `PATH`; `AGY_BIN` (default `agy`) names
  the binary it looks for. SessionStart and Stop get a 120 s timeout and
  PreInvocation keeps agy's 30 s default. The hooks run with the
  `IRONMEM_MCP_MODE` from the agy MCP entry's `env`, else
  `${IRONMEM_MCP_MODE:-trusted}` when they run; changing it later needs
  `--force-wiring`. The `.agy-plugin/` plugin ships the MCP server only, with
  no hooks, so the installer's hooks never fire twice.
- **`ironmem autopilot status <owner/repo>` (#420).** A report of a repo's
  gate config (state, gate commands, `manifest_warnings`, `proposed_at`,
  `approved_at`) and of which `agent:*` and `risk:*` labels it has, as text
  or `--json`, naming the database that answered. It never creates, migrates
  or writes the database file (SQLite may leave its `-wal`/`-shm` side files)
  and only asks `gh` to list labels. It exits 0 whenever it prints a report,
  including for a repo that is not onboarded, and 1, with no report, when the
  gate config could not be read or the report could not be written to
  stdout. Exit 1 covers a malformed repo name (a part made only of `.` is
  refused; a name over 200 characters is refused with its length and without
  being repeated), an unreadable database (a `--db` that names a directory,
  and an empty `--db` or `IRONMEM_DB_PATH`, each have a message of their
  own), and a config stored under the name asked about that does not parse.
  When no config is stored under the exact name, exit 1 also covers a stored
  config that does not parse and could be this repo's under another spelling
  of the name, a database holding 1000 or more gate configs (#426), and a
  stored gate config filed under an id that is not its key's (an edited or
  imported row, which has to be repaired or removed by hand). Two repo names
  that differ only in `/` versus `-` share one stored config: a config that
  belongs to the other name, whether or not it parses, is an error that
  names that repo and gives no `onboard` command for the name asked about,
  because running one would replace the other repo's config (#421). A name
  with no config of its own that differs from an onboarded repo's only in
  letter case, or in whether it names a host, is an error, not "not
  onboarded"; the error names the stored name unless one of the last two
  causes above is reported first. A `gh` failure is reported as a failed
  label read, not as missing labels.

### Changed

- **Rust API compatibility (#458).** Review outcomes and records gain
  `timed_out`. Older stored records default to `false`. Update exhaustive
  matches for `ReviewRefusal::ReservationExpired`. The daily ledger now
  contains private reservation state, so external code can no longer build
  `BudgetLedgerEntry` with a struct literal. The deprecated Codex aliases
  remain available through 0.8.x, with removal planned for 0.9.0.

- **Breaking: `gemini` is now a deprecated alias of the `agy` harness
  (#435).** The `doctor` key `harness_gemini` is now `harness_agy`, so a
  script reading `ironmem doctor --json` must read the new key, and
  `.gemini-plugin/` is replaced by `.agy-plugin/`. `doctor` gains two keys:
  `agy_hooks`, which warns when `~/.gemini/config/hooks.json` has no
  `ironmem` group, a disabled one, or one missing a SessionStart,
  PreInvocation or Stop hook, and `gemini_cli_legacy`, which warns about an
  `ironmem` entry the old `ironmem gemini` launcher left in
  `~/.gemini/settings.json`. `--harness gemini`, `IRONMEM_HARNESS=gemini`
  and a hidden `ironmem gemini` resolve to `agy` and print a deprecation
  notice, and an MCP client whose name contains `gemini` is attributed to
  `agy`. The bare name `agy` is matched only as an exact `--harness` or
  `IRONMEM_HARNESS` value, not inside a client name.
- **`/evaluate-issue` reads the gate config with `ironmem autopilot status`
  (#420).** It needs an `ironmem` on `PATH` that has `status`, and reports a
  failed read without one. Its `onboard` and `approve` fix lines carry
  `--db '<db>'`, the database the report named; a pending config has a fix
  line of its own; a failed read gets neither command; and the check before
  a phase-2 GOAL is `ironmem autopilot status <owner>/<repo> --db '<db>'`,
  which the user runs. When a phase-2 remainder is lost to a missing
  prerequisite or a failed read, the router says so under *Why*.
- **Autopilot retries a review follow-up that was never posted (#408).** A
  successful follow-up comment is now recorded against its review, and every
  `advance` pass that reaches an open PR first posts each follow-up the PR is
  still owed at its current head: one whose `gh pr comment` failed, one a
  process that died after recording its review never posted, and one recorded
  by the standalone `ironmem autopilot review`. Each is posted once and never
  again once recorded; a post that fails is retried on the next pass while the
  head is unchanged, and never stops the pass. The PR is read again under the
  issue's lock before any owed follow-up is posted, so a head another
  controller pushed after the pass first listed the PR gets no follow-up about
  the head before it. Not retried: under `--dry-run`, after the head moves, for an unjudged review, and for a review recorded
  before this release, whose follow-up may already have been posted.
  `advance --json` gains `follow_up_retries` on each issue (left out when
  empty), and the text output gains a `follow-up of the earlier review <id>:`
  line. The failed-post line now ends `, and the next pass retries it`. A
  process that dies after posting but before recording, or a `gh` failure
  after GitHub accepted the comment, can post that follow-up a second time.
- **Autopilot stops a fix loop that is not converging (#404).** With
  `advance --remediate`, three consecutive `needs_changes` reviews of one PR
  now hold it for a person instead of arming another fix dispatch: one
  comment on the PR lists each round's reason, the issue moves to
  `agent:blocked`, and nothing is dispatched. The hold is posted with or
  without `--merge`; only `--dry-run` suppresses it. `--max-review-rounds
  <N>` on `advance` sets the limit (default 3, at least 1). Re-labeling the
  issue `agent:ready` starts a fresh count. `advance --json` and
  `merge --json` gain a `rehearsed` field on the merge result. `--json` also
  gains the values `"arm": "round_limit_reached"` and
  `"reason": "review_rounds_exhausted"`, and stored merge records gain
  `"reason": "review_rounds_exhausted"`. An existing `--remediate` cron picks
  up the default of 3: the first pass after the upgrade that reaches a PR
  with three or more consecutive `needs_changes` reviews, the latest at its
  current head, holds it, and clears the issue's armed fix, if any, so the
  Lead does not dispatch it. A PR whose head has moved since its last review
  is reviewed first, and held if that review asks for changes. A cron without
  `--merge` now posts that hold too. Pass `--max-review-rounds <N>` to raise
  the limit. Raising it allows more judged reviews before the hold; it does
  not disable the round limit. Reviews at the same head count separately,
  including manual re-reviews and reviews after a base retarget.
  `autopilot retry` restores the attempt budget but not the round count. Do
  not downgrade while a round-limit hold is stored: older binaries cannot
  read an issue's merge records once one exists. Once the issue is re-labeled
  `agent:ready`, an older `advance` reports it as a problem on every pass
  while its PR is open (under `--remediate` it can arm a fix first), and an
  older `ironmem autopilot merge` or `advance --merge` can merge the PR and
  then fail before recording the merge or clearing its labels.
- **Later Autopilot review rounds review the fix (#403).** Once a review of a PR
  has judged it, the next review's prompt names that review's head and tells the
  reviewer to read `git diff <last-judged-head>..<head>` first, asks whether
  those commits resolve the earlier findings and whether they add a defect, and
  quotes the reasons of the earlier rounds against the current base that asked
  for changes (scrubbed, 1,200 characters each with a cut marked, the newest
  five) with an instruction not to repeat them unless the fix failed. A push
  after a pass is a later round too: its prompt calls the commits new rather
  than a fix, and quotes no pass's reason as a finding. Earlier rounds'
  follow-ups are quoted under their own heading so they are not reported, and
  posted, again. A new finding in already-judged code changes the verdict only
  when it is blocking (wrong results, data loss, a security hole, a crash);
  anything else goes in a new verdict field, `follow_up`, which is accepted in
  every round and which `advance` posts as a scrubbed, bounded PR comment, at
  most one per judged review and never retried; the comment says when the text
  was cut. Its text output now says whether that comment was posted or failed,
  and on a failure names the review's drawer, where the follow-up text is. The
  reviewer is also asked to name a finding's pattern and list its other sites.
  The risk class is still taken from the whole PR. The first round's prompt is
  unchanged, and a later round falls back to it when the head under review
  cannot be resolved, when the last judged head is unrecorded, is the same
  head again, or is not an ancestor of the current head, when a merge commit
  lies between the two (the base was merged into the PR branch), when that
  review's base is unrecorded or differs from the PR's current base (a
  retargeted PR), or when git cannot tell. Which prompt a review was given, and
  why, is stored on the review and reported as `round` under `--json` and as a
  `round:` line in the text output of `advance` and `review`; a fallback is
  logged, and a git failure is a warning. The standalone `ironmem autopilot
  review` prints the follow-up in its text output as well as under `--json`,
  with control characters removed from the reviewer's text and its later lines
  indented. `REVIEW_VERDICT_JSON_SCHEMA` now requires `follow_up`, typed
  `["string","null"]`; a reply without it still parses, an empty or blank one
  is read as none, and one with any other type is no verdict. The stored
  review records `follow_up_redacted` and `follow_up_truncated`.

- **Prompt recall lines carry the drawer id (#376).** Each drawer and diary line
  the `user-prompt-submit` hook injects now reads
  `- source="wing/room" id="..." excerpt="..."`, and the block's header says
  `get_drawer` opens it, so an agent can read the whole drawer instead of
  searching again. `get_drawer`, `delete_drawer` and `add_drawer`'s `supersedes`
  now accept any id string, not just 16/32-char hex, because the ChromaDB
  migration keeps source ids verbatim with no charset or length limit
  (`drawer_<wing>_<room>_<hex>` is the usual shape), so an imported drawer can
  be opened, deleted and superseded. An id that matches no row is a miss:
  `found: false` from `get_drawer`, `success: false` from `delete_drawer`, and
  a "predecessor drawer not found" error from `add_drawer`, which cannot
  supersede a drawer that isn't there. When that id isn't 32 lowercase hex
  characters, the one shape ironmem writes itself, the two misses carry a
  `hint` that ids match exactly and the error ends with the same text, since a
  shortened id such as the 8 characters the session-start line prints used to
  be refused for its shape. The id is written as a JSON string and never
  shortened, and it is escaped further than the excerpt beside it: every
  control, format, private-use and unassigned character, every space but the
  plain one, every character Unicode marks as drawn as nothing (variation
  selectors, Hangul fillers) and the backticks of a code fence become `\u`
  escapes, so they show on the line instead of hiding in the id, and the id
  still decodes exactly. An id over 256 bytes is left off its line, which keeps
  its source and excerpt, so one imported row can't flood the prompt.
  On a fixed five-prompt fixture, one of whose ids is a 209-byte import, the
  injected text grew from 1,700 to 2,398 bytes.
- **Search's keyword leg ignores upper-case `AND`, `OR`, `NOT` and `NEAR`
  (#377).** Unless quoted on their own (`"NOT"`), they are dropped from the
  query, so `a OR b` requires both words and `a NOT b` requires `b` too;
  lower-case forms stay ordinary words.

### Fixed

- **Reviewer timeouts (#414, #458).** `autopilot review` and `advance`
  distinguish a reviewer stopped at the 20-minute limit from one that
  exited unsuccessfully. Text, JSON and the stored record show the timeout.
  Run `advance` again to retry within the existing attempt and budget limits.
- **Review locations (#416).** The scrubber preserves conventional
  repository-relative Rust source paths in findings and remediation
  instructions while redacting credentials and home-directory paths.

- **`scripts/install-ironmem.sh` no longer replaces a symlinked config or
  changes its mode (#435).** A JSON harness config it rewrites
  (`~/.claude.json`, Muse's `settings.json`, Antigravity's `mcp_config.json`
  and `hooks.json`) is written through its symlinks, so the link survives,
  and keeps its existing mode; before, the rewrite replaced the link with a
  plain file and left it 0600. A config the installer creates starts 0600,
  because these files can hold other MCP servers' tokens. A dangling or
  looping symlinked config gets a warning and that harness is skipped, and a
  read-only (0400) config is left unchanged with a warning. The launchers'
  own config writer (`ironmem agy` / `ironmem claude` / `ironmem codex` MCP
  setup) now does the same: it writes a symlinked config's target in place
  with its mode kept, and refuses a dangling link instead of creating its
  target.
- **A tool that changes its process group while Autopilot enrols it no longer
  fails the invocation (#403).** The process tracker reads a new descendant
  from the kernel twice and refused it if anything differed, the process
  group included, so a tool that called `setsid` or `setpgid` between the two
  reads failed the invocation with "invocation descendant kernel identity
  changed during authentication". That failed
  `timeout_kills_tool_in_a_separate_process_group` on a CI runner. A
  descendant is now identified by its PID, parent and kernel birth, and is
  enrolled with the later group; a changed birth or parent is still refused.

- KG boost and the prompt hook's KG recall now match entities whose names
  contain punctuation or a non-ASCII capital (#378). An entity such as
  `iron-build`, `kg_boost`, `Node.js` or `Émile` could never match a query,
  even one containing that exact string. A punctuated name matches only
  where it appears as written, as a whole word: `c++` is not matched by a
  bare `c` or by `abc++`, nor `iron-build` by `iron build`. In a query no
  letter or digit may touch a name, punctuated or plain, so `c++` is not
  matched by `C++17`. Curly quotes and typographic hyphens (with the figure
  dash, the en dash and the minus sign, but not the em dash) count as their
  ASCII forms in the query, the entity name and the drawer text: `O’Brien`
  names `O'Brien`. A combining mark is part of the word it continues, so a
  decomposed `café` is no longer read as the entity `cafe`. A mark that
  follows a symbol, such as the variation selector of an emoji, continues
  no word, so a name written straight after an emoji matches. KG boost
  raises a drawer for a punctuated name only when the drawer mentions it as
  a whole word: a query naming `c++` does not boost a drawer about `abc++`.
  A plain name boosts any drawer that contains it, as before, so `cat`
  boosts a drawer about `cats` and also one about a `category`. An entity
  row whose name is not text is skipped with a warning, in the query scan
  and when a triple points at it; such a triple used to fail the search.
- An Autopilot issue lock is free the moment its holder drops it (#402). It
  was released by closing its file, which frees a `flock` only once every
  copy of the descriptor is closed, and a process being started on another
  thread of the same program holds a copy until its exec. A program that
  took the lock again in that moment found it held: `advance` skipped the
  issue for the pass, and `clear-dispatch` refused, naming a running
  controller. This was seen in the parallel test suite; the
  `ironmem autopilot` commands are not known to start a process while
  another thread drops a lock. The lock is now unlocked explicitly before
  its file is closed, and an unlock that fails is logged as a warning.
- **Search no longer drops its keyword leg for hyphenated queries (#377).** A
  query containing `non-plugin`, `read-only` or an id like `handoff-issue-377`
  was rejected by FTS5, which read the `-` as a column filter, and the
  rejection was silently scored as zero keyword hits. Each token is now
  quoted, so a hyphenated word matches as a phrase (`non` then `plugin`,
  adjacent). A token with no letter or digit is dropped.
- **Wing/room-scoped search scores the drawers in its scope directly (#377).**
  Scope was applied after taking the top vector candidates across every wing,
  so a scoped search could come back empty while matching drawers existed. The
  vector leg of a scoped search now reads the scope's drawers and ranks them
  by exact cosine similarity to the query instead of filtering the global top
  vector results. The search response's `total_candidates` now counts the
  in-scope vector candidates (at most the overfetch) instead of the global
  ones. A query embedding with no usable norm (a NaN or infinite value, or a
  norm that overflows) gets no vector candidates and a warning; an all-zero
  one, which the noop embedder gives, still scores every in-scope drawer 0
  (#430 tracks changing that). A scoped search no longer rebuilds the vector
  index after a write, since it does not read it. Known limit: the cost is
  linear in the scope on every scoped search (every in-scope row is read and
  scored; an 18k-drawer room is about 56 MB of reads), though only the best
  candidates are held in memory. With PRF on, the scope's vectors are held
  for the search so the expanded query does not read them again.
- **Drawers stored without a real embedding are no longer in the vector index
  (#377).** Autopilot backlog-lineage and collab session rows are stored with
  an all-zero vector, which matched every query perfectly and pushed real
  results out of the vector leg. They are left out of the index. Autopilot
  backlog-lineage rows and collab plans and task lists are still found by
  keyword search; collab messages were never keyword-indexed and are read by
  id. Everything the noop embedder (`IRONMEM_EMBED_MODE=noop`) writes is an
  all-zero vector too, so search over a store it wrote is keyword-only.
  A damaged stored embedding (a NaN or infinite value, or a norm that
  overflows or underflows) is now logged: as one warning per index build, with
  the count and the first five drawer ids, and as a warning naming the drawer
  when one is added to the index; an all-zero one is not warned about, by the
  index or by `add_drawer`'s near-duplicate check. An index build whose read
  of the table fails partway (busy, I/O) now fails instead of installing the
  rows read so far as the whole index. A
  scoped search logs one warning, naming the wing and room, with the count of
  in-scope rows it skips as malformed: an undecodable blob, a length other
  than the query's, a NaN, infinite, overflowing or underflowing norm, or a
  similarity that is not finite. An all-zero row is skipped silently.

## [0.7.0] - 2026-11-09

### Changed

- **The Stop hook's handoff nudge names the wing prompt recall reads.** A
  project inside a Git work tree that tracks none of its files, or one behind
  `GIT_CEILING_DIRECTORIES`, was asked to save its handoff in the parent
  repository's wing, which its own prompt recall no longer reads once it has
  mined memory. The nudge now resolves the workspace as recall does.
- **Prompt recall injects less noise (#375).** The `user-prompt-submit` hook
  skips prompts with fewer than two content words, such as `yes`, `go ahead` or
  `да`. It prefers the current workspace's memory, its checkout's and then its
  repository's, and places a mined file by the path it was mined from rather than
  the wing mining gave it. A workspace with memory no longer gets other projects'
  drawers; one with none does only on a prompt with at least three content words,
  as does a prompt with no workspace. A linked worktree recalls its repository's
  filed rows, such as handoffs and decisions, alongside its own files, and a
  checkout nested in another's directory and mined on its own is not the parent's
  memory. A project inside a Git work tree that tracks none of its files (a dotfiles
  `$HOME`) is its own workspace, and `GIT_CEILING_DIRECTORIES` is honored. KG
  triples and the shared `diary` wing are still recalled from every project.
  Operational collab rooms, Autopilot's `backlog-lineage` and the hooks' own
  diary rows are no longer injected; reviews the Stop hook captures still are. A
  diary entry appears only when its excerpt matches the prompt, however it was
  found, so `IRONMEM_PROMPT_HOOK_DIARY_MAX` now caps matching entries rather than
  the newest ones. Text duplicated across wings or diary entries is injected once.
  Schema migration 023 adds two indexes for these per-prompt reads.
- **Breaking storage requirement:** Autopilot `lead`, `run` and
  `clear-dispatch` refuse known remote repository common directories and
  databases. Move both to local disk before upgrading. Linux FUSE whose
  subtype cannot be read is refused too. See `docs/AUTOPILOT.md` for platform
  limits and recovery.
- **Breaking Rust API changes:** `clear_dispatch` returns the untagged
  `Cleared` enum; Rust `codex_artifacts` fields on `ClearedDispatch`,
  `DispatchState` and `DispatchSpec` are now `invocation_artifacts` (the
  serialized `codex_artifacts` key stays stable). `DispatchOutcome` adds
  `session_refusal`. Snapshot `Available` variants cannot be constructed
  externally; `HarnessSnapshots` and `SharedDaemon` fields are crate-private.
  Use the snapshot/daemon collection APIs. Deprecated Codex aliases are
  scheduled for removal in **0.9.0**.
- Pending invocation exit records have additive strict fields that older
  readers reject and hold. Finish or clear pending runs with this version
  before downgrading. Journals/prompts/stderr retain raw tool output; old,
  unnamed invocation directories are opportunistically pruned after 14 days,
  keeping the named/current invocation. This is not a guaranteed deletion time.

- **A new Autopilot issue branch has no upstream.** Before, an issue branch
  cut from a remote-tracking `--base` such as `origin/main` tracked it, so
  with `push.default=upstream` a bare `git push` from the issue branch went to
  `main`. Now the branch is created at the resolved sha with `--no-track`, so
  it no longer tracks the base and a bare `git push` cannot reach the base
  through an upstream; other push settings (`push.default=matching` or
  `current`, a `remote.<name>.push` refspec) can still push without naming
  anything. Push an issue branch by naming the remote and the branch (`git
  push <remote> <branch>`); the implementer's goal condition now says so,
  naming the remote whose push URL is the issue's GitHub repository, else
  (skipping any remote that pushes only to another GitHub repository) the one
  already tracking the branch, else `origin` if configured, else the only one
  left, and no remote when none of those applies; a run warns, naming the
  remotes, when none pushes to the issue's repository but some push to
  another. Existing branches keep whatever upstream they have; remove it with
  `git branch --unset-upstream <branch>`.
- **Existing setups with `commit.gpgsign` on now get a failed attempt when an
  implementer's commits are unsigned, for Claude as well as Codex and Muse.**
  Before, such a run could succeed. Make sure the signing key or agent is
  reachable from wherever the Lead runs. To stop the check on one issue
  branch, turn `commit.gpgsign` off, then run `git config
  branch.<branch>.ironmemSigning false` in the repo. To stop it on every
  branch, turn `commit.gpgsign` off, then unset the repository-wide
  `ironmem.autopilotSigning` and each branch's `ironmemSigning`. See
  "Commit signing" in `docs/AUTOPILOT.md`.
- **An operator's own `codex exec` or `muse exec --output-schema` session no
  longer stalls Autopilot.** A `ps` row now counts as an ambiguous Autopilot
  invocation only when it carries an Autopilot-shaped marker path.
- **A dispatch into an invocation directory that already has a process
  identity is refused** instead of spawning a second process into it.
- **The Codex and Muse implementers skip relative `PATH` entries** (such as
  `.`) when finding their binary. They run in the issue worktree, where a
  relative entry would find a file in the repository being worked on. So do
  the Claude implementer and the Codex and Muse reviewers.
- **Resuming an issue branch with no recorded cut now records the commit the
  branch was created from** (from its reflog, or else its merge base with
  `--base`), and refuses the run if neither can be found or that merge base
  is the branch's own tip while it has unpushed commits. A new branch's cut
  is recorded before the branch is created, with the creating run's own token
  in `branch.<branch>.ironmemCutOwner`. It is never taken back from a branch
  that exists, nor when another controller has recorded the same value since,
  and a run whose cut was taken back while its add made the branch records
  it again, so a branch is not left without one. A held-lock error now names
  the lock file and its age. Cut and signing-flag writes run git in the C
  locale, so a held lock is recognised in any locale, and SHA-256
  repositories can provision issue worktrees.
- **Library: `Worktree::cut` is a `CommitSha`**, a full commit object name
  (40 or 64 hex digits) checked where it is made, instead of a `String`. It
  derefs to `str`.
- **Library: supervised-CLI types renamed.** `CodexArtifacts` is now
  `InvocationArtifacts`, `CodexRecovery` is `InvocationRecovery`,
  `CodexDispatcher` is `CliDispatcher::resolve(Implementer::Codex)` (the old
  type and its argument-free `resolve()` remain as a deprecated wrapper),
  `registry::TwoHarnessMonitor` is now `HarnessProcessMonitor`, and
  the `codex_process` module is `process_tree`, where `parse_codex_processes`,
  `CodexProcessSnapshot`, `CodexProcessSource` and `UnixCodexProcesses` are
  `parse_processes`, `ProcessSnapshot`, `ProcessSource` and `UnixProcesses`.
  The old names stay, deprecated, until 0.9.0. These changes have no alias
  and break a caller at compile time: the `codex_artifacts` field of
  `DispatchSpec`, `DispatchState` and `ClearedDispatch` is
  `invocation_artifacts` (the stored and `--json` key is still
  `codex_artifacts`); `HarnessSnapshots::codex` is `processes`; `Worktree` has
  a new required field, `cut`; `TurnPromptInputs` has a new required field,
  `remote` (an `Option<&str>`: the remote the goal condition's push names,
  `None` for none); `DispatchState` has new required fields `session_model`,
  `resume_refusals` and `signing_held`, and `DispatchOutcome` a new required
  field `session_refusal`; `BudgetLedgerEntry` has a new field
  `spend_reservations` (reserved ceilings are now recorded per issue, so
  one its controller died holding is released by the next run); the new `Implementer::Muse` variant breaks
  exhaustive matches on `Implementer`; `dispatch_state`'s
  `upsert_dispatch_state_if_unchanged`, `dispatch_state_is` and
  `clear_dispatch_state_if_unchanged` are removed (the claim
  compare-and-set functions replace them); `codex_dispatch`'s supervision moved to `invocation`,
  where `prepare_artifacts`, `has_launch_failure_record`,
  `has_valid_exit_record` and `recover_artifacts` keep their names,
  `run_codex` is `run_supervised`, and `run_codex_bounded`, `read_artifacts`
  and `dispatch_timeout` are no longer public; and `codex_dispatch` no longer
  exports `CODEX_DISPATCH_TIMEOUT_SECS`, `CODEX_VERDICT_JSON_SCHEMA` or
  `build_argv`.
- **GitHub releases now carry their version's `CHANGELOG.md` section as the
  description.** Until now the release workflow published every release with
  an empty body. `scripts/release_notes.py` extracts the tag's
  `## [X.Y.Z]` section, and a tag without one fails before the builds start.
  A section over GitHub's 125,000-character limit is cut at a line and links
  to the full CHANGELOG.

### Added

- **Muse Code as an Autopilot implementer (#366).** `autopilot run` and
  `autopilot lead` take `--implementer muse`, alongside `claude` (still the
  default) and `codex`. Muse runs supervised like Codex: an unpriced
  reservation per invocation (`--max-unpriced-dispatches-per-day` is its
  daily dispatch cap), restart recovery that holds rather than re-dispatching
  while a run might still be alive, and `clear-dispatch` support. Its session
  continues headlessly across invocations, and `--max-turns` becomes
  `--max-model-steps`. A session Muse refuses to resume (two refusals in a
  row: a cross-provider resume, or retained state it cannot read), or one
  last used with a different `--model`, is replaced with a fresh one at the
  next launch rather than failing every invocation until `clear-dispatch`. A
  session Muse reports still in use is never replaced: the run stops after
  that one dispatch, parks the issue as `paused-session-in-use` (deferred by
  the queue as `session_in_use`), and says to look for a leftover Muse
  process and then run `clear-dispatch`. A later run, even with a different
  `--model`, probes that same session first, and `clear-dispatch` refuses
  while a process still names it. **Downgrade note:** an ironmem from before
  this release cannot read a Muse dispatch state and skips it, so its queue
  undercounts the concurrency cap and its `reconcile` reports the live Muse
  process as an orphan. Do not downgrade while any Muse dispatch state
  exists; let it finish, or `clear-dispatch` it, first.
- **Commit-signing guard for every harness (#366).** With `commit.gpgsign`
  on, a run that reports success but left unsigned commits on the issue
  branch now counts as a failed attempt, with a reason naming the commits.
  Turning signing off during a run, or from another issue's worktree, does
  not get around it. A run whose `commit.gpgsign` holds an invalid value
  refuses to start rather than paying for a dispatch it would discard, and
  keeps any pending invocation for recovery once the value is fixed; a value
  made invalid during a run stops it after that one dispatch. An unsigned
  commit someone else committed (a collaborator's push) is never accepted
  but costs the agent no attempt, and no run starts while one is there. The
  guard reads a branch of any length in two git processes, falling back to
  one read per commit only when a signature cannot be parsed, never runs a
  signature program set in the repository's own config, never fetches (not
  even through a protocol the repository's config allows), ignores
  `refs/replace/` refs, and gives the whole check 120 seconds, a run start's
  check included. A recorded cut that is not a commit name refuses the run at
  its start.
- **Codex and Muse supervision waits for a quiet worktree (#366).** A
  short-lived tool's background child, reparented out of the tracked tree,
  no longer gets a trusted completion while it still runs in the worktree.
  The supervisor waits up to 15 seconds, then holds, and a later Lead tick
  or `autopilot run` finishes the invocation once nothing it started
  remains, with no `clear-dispatch`. The process-identity file now records
  live descendants with their kernel birth. **Upgrade note:** do not
  downgrade the ironmem binary while a Codex or Muse invocation is in
  flight. An older binary cannot read the new identity format and treats
  it as "nothing running" in `clear-dispatch`.

### Fixed

- **The bundled SQLite is upgraded to 3.54 to fix RUSTSEC-2026-0459.** SQLite
  before 3.54.0 could return uninitialized page-cache memory when it opened a
  database together with a `-wal` file whose page size differed from the
  database's. `rusqlite` moves from 0.32 to 0.41, which bundles SQLite 3.54
  through `libsqlite3-sys` 0.39.
  The two benchmark workspaces that link SQLite, `benchmarks/abeval` and
  `benchmarks/provbench/phase1`, are separate Cargo workspaces with their own
  lockfiles and were still on `rusqlite` 0.31; both move to 0.41 as well, a
  move that needs no source change. `benchmarks/provbench/baseline`'s lockfile
  moves `h2`, `quinn-proto`, `rustls`, `rustls-webpki` and `webpki-roots` to
  their patched releases, and `rand` from 0.9 to 0.10 with the new
  `quinn-proto`.
  The other advisories in the five benchmark lockfiles are cleared too.
  `benchmarks/provbench/labeler` and `phase1` move `gix` from 0.66 to 0.77,
  which fixes RUSTSEC-2025-0140 (`gix-date`) and RUSTSEC-2025-0021
  (`gix-features`) and replaces the unsound `faster-hex` 0.9
  (RUSTSEC-2026-0306); the one call that changed is
  `Tree::lookup_entry_by_path`, which no longer takes a scratch buffer. All
  five lockfiles take `anyhow` 1.0.104 (RUSTSEC-2026-0190), `baseline` takes
  `tokio` 1.54.1 (RUSTSEC-2026-0386), and `labeler` and `phase1` take `memmap2`
  0.9.12 (RUSTSEC-2026-0186). `baseline` drops its `indicatif` dependency,
  which none of its code used and which brought in the unmaintained
  `number_prefix` (RUSTSEC-2025-0119). `cargo audit` now reports no
  vulnerability and no warning for any of the five; the one advisory the root
  `.cargo/audit.toml` ignore list hides in them is RUSTSEC-2024-0436 (`paste`,
  a proc-macro that `statrs` reaches through `nalgebra` and `simba`), in
  `baseline`, `phase1` and `scoring`, and the list's comment now names that
  chain. CI's Security Audit job audits each benchmark lockfile as well as
  the root one; it read only the root one before.
  Three checks in those workspaces that were already failing are repaired:
  `cargo fmt --check` over four of `abeval`'s test files, a clippy
  `manual_ok_err` in a `phase1` test, and `phase1`'s `load_roundtrip` test,
  which read gitignored corpus files absent from a fresh checkout and now reads
  committed fixtures in the labeler's output formats.
  The optional `headroom-compression` feature's `headroom-core` git dependency
  moves from commit `5bd2266f` to `74b7ac23`, the first upstream commit on
  `rusqlite` 0.41: only one crate in a build may link SQLite, so the old pin
  kept the whole workspace on 0.32 even with the feature off.
  The new pin changes what a `--features headroom-compression` build does in
  two ways. The compressor now splits a hunk wherever it trims context and
  renumbers each piece, so the hunks in an `ironmem review-diff` artifact's
  body no longer match its index one for one: the third body hunk of a file
  need not be index hunk 3. Each body hunk header therefore carries the
  selector of the index hunk it came from, after the closing `@@` and before
  any section text, as in `@@ -8,5 +8,5 @@ [src/lib.rs#hunk-1]`; `--expand-file
  <path> --hunk <N>` opens that hunk. A body hunk with no source hunk to name
  is left untagged. The feature build also compiles `tree-sitter`, eight
  `tree-sitter` grammar crates and `tree-sitter-language`, none of which the
  old pin needed. CI now runs the review-diff tests with the feature on, so a
  later pin move fails there if it changes what those tests assert about their
  fixtures' bodies: the hunk headers and tags, the file section each hunk sits
  in, and the changed lines. A change to the compressor's output that leaves
  those alone still passes.

- Claude implementer liveness in the queue, `supervise` and `reconcile`
  now reads the process table as well as the `claude agents` registry,
  which never lists a running `claude -p` IC (#368). A Claude IC reads
  alive when either source names it (`--name <ic>` in `ps`), dead only
  when both read clean, and unknown otherwise.

- Autopilot `advance` now reads the same latest review for a PR as the
  merge decision (#348), and only a review that judged its head — reviewer
  process succeeded, verdict present — counts as having reviewed it (#350).
  A failed review is retried, bounded by the attempt cap, after which the
  merge decision holds for a human instead of billing another review.

- Autopilot records the base each issue branch is cut from at dispatch
  time (Lead and manual `run`), and `advance` opens the pull request
  against that recorded base instead of assuming the repo's default
  branch (#338). A recorded base that is not a branch (a SHA or tag)
  stalls with a new `BaseNotBranch` reason rather than silently opening
  the wrong diff; issues dispatched before the recording keep the
  default-branch fallback.

- A Claude dispatch that ran zero turns (e.g. the `/goal` command itself
  was rejected) now rotates to a fresh session instead of claiming the
  never-started one (#342). A killed or crashed zero-turn dispatch still
  resumes. `autopilot clear-dispatch` — the supported way to clear a
  paused dispatch state — now reports the session and turn count it
  discards, alongside the lineage it keeps.
- A Claude post-exit drain/read failure now writes a durable
  `paused-completion-unproven` operator hold instead of automatically retrying
  beside a tool child still running. Queue/provisioning/review/merge/release
  respect the hold; explicit `clear-dispatch` releases it after the operator
  stops leftovers (and refuses while any remain). The public error enum adds
  `DispatchUnsettled`.

- Per-issue kernel locks coordinate Lead/run, review/merge and cleanup within
  one clone/host. Held locks skip/refuse with their path; kernel exit releases
  them. Never unlink lock files. Remote/shared-clone and suspension limits are
  documented in `docs/AUTOPILOT.md`.
- Dispatch drains have a five-second post-exit bound; executable resolution
  fails closed and refreshes vanished paths. Budget reservations deduplicate
  retries and validate stored amounts. Unknown dispatch phases defer.
- Reviewer scratch/prompts are private; reviewer credentials are removed from
  the child environment. HTTP Basic credentials are scrubbed from summaries.
  Muse reviewer OS confinement remains an explicit risk in `docs/AUTOPILOT.md`.
- Supervision read/update operations are transactional; busy immediate COMMITs
  retry without replaying mutations. Process enrolment uses a parent index,
  identity comparisons use sets, long-run observation slows down, and teardown
  polls back off. Authentication captures remain fresh.


- **More git lookups ignore an inherited `GIT_DIR` reliably.** The session
  hooks' workspace branch and repository-name lookup and `ironmem review-diff`
  now use the shared git scrub, which removes the repository-selecting
  variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_CONFIG_*` and the rest)
  unconditionally rather than only those set when the command was built. The
  symbol-graph indexer's worktree check and HEAD read did not scrub git's
  environment at all, so an inherited `GIT_DIR` could make the check accept a
  directory that is not a git worktree and record another repository's HEAD
  for the index (the indexer always walks the directory it was given); they
  now scrub too.
- **Linux: a process whose main thread has exited is no longer missed.** A
  process whose main thread called `pthread_exit` while another thread runs
  shows `Zl` in `ps`, and its `/proc/<pid>/cwd` is gone, yet it still runs.
  Released Linux builds read that `ps` row as a zombie, so cleanup could not
  enrol it, or its children through it, once its main thread had exited;
  `verify_gone` and the process-group drain did not wait for it; and the
  quiet-worktree scan skipped it, so completion could be trusted while it
  still worked. Cleanup, `verify_gone`, the group drain and the quiet scan now
  count it as running and hold for it: the scan reads a live thread's working
  directory, and cleanup waits until SIGSTOP has reached every live thread.
- **The daily unpriced cap and the budget ledger hold under concurrent
  Leads.** Every ledger update now reads and writes in one `BEGIN IMMEDIATE`
  transaction, so two Leads (or a Lead and a reviewer) sharing a database no
  longer lose each other's update or fail with `database is locked`. Codex
  and Muse check `--max-unpriced-dispatches-per-day` in the same transaction
  that reserves the invocation, so two Leads racing for the last unit launch
  one invocation, not two.
- **Two runs that admit the same issue no longer both launch an
  implementer.** Every dispatch-state write is now a compare-and-set against
  what the run last wrote, so of a Codex Lead and a Muse Lead (or a Lead and
  a manual `autopilot run`) racing for one fresh issue, the second launches
  nothing and leaves the first's state alone. Before, it overwrote that
  state, and the first invocation, named by no state, lost its slot while
  still running.
- **A dispatch state the queue cannot read holds its concurrency slot.** One
  that is corrupt, or that a newer ironmem wrote for a harness this one does
  not know, was skipped, so a Lead could dispatch past its cap. It now keeps
  its slot and defers its issue (`dispatch_state_unreadable`), and
  `clear-dispatch` releases it once a fresh process table shows nothing that
  could be the issue's work (using the artifacts and worktree the drawer
  still names, if any), printing why it could not be read and its raw
  content (secrets scrubbed, bounded). A Claude dispatch state carrying Codex
  or Muse invocation artifacts is refused where it is written and where it is
  read. **Library:** `clear::clear_dispatch` now returns `clear::Cleared`, an
  untagged enum of the existing `ClearedDispatch` and the new
  `ClearedUnreadable`, so a readable state's `--json` output is unchanged.
- **Codex and Muse implementers no longer kill the shared ironmem daemon at
  cleanup.** A harness's ironmem MCP server can autospawn the daemon as its
  own child; the process tracker now never treats the daemon on the
  operator's configured socket, or its children, as part of an invocation,
  so it survives and keeps serving. A versioned install (`ironmem-0.9`) is
  recognised too. When the daemon cannot be recognised (a socket path with
  whitespace, or an unresolvable executable), or cleanup kills a daemon on a
  socket other than the configured one outside the temp directory, a
  warning now says so. A daemon caught between its fork and exec is no
  longer left in the invocation's process record, where it could hold the
  issue for as long as it ran.
- **An agent's tool that runs a setuid binary no longer tears its run
  down.** On macOS the tracker read every descendant with
  `PROC_PIDTBSDINFO`, which refuses a process running `ps`, `top` or `sudo`
  (EPERM), so the run was killed and held for `clear-dispatch`. It now
  reads `sysctl(KERN_PROC_PID)`, which needs no privilege. A descendant
  cleanup may not signal is held as evidence, recorded, until it is gone.
  The worktree check also counts a process that is yours only by real uid (a
  setuid image) when it was born during the invocation and is tied to it: its
  parent or its process group is the invocation's, it was reparented to launchd
  or init (or, on Linux, its group survives a hand-off to a `systemd --user`
  subreaper), or its parent was itself born during the invocation. So an escaped
  setuid tool keeps the run held, while a Terminal tab's `login`, or a `sudo` or
  `top` you run from a shell you already had, does not.
- **A Codex or Muse run that fails within milliseconds is no longer held
  for `clear-dispatch`.** A root that exits before the first process sample
  (a Muse usage error, or "session in use") is recorded once its process
  group has drained and the worktree is quiet, as an infrastructure failure
  that is never `met`; a Muse session refusal on its stderr is still read.
  Muse's launcher phase (`bash …/muse exec …`, before it execs the binary)
  now counts as the invocation's own process, and a Muse journal may grow
  to 64 MiB (Codex keeps 16 MiB) before the run is stopped.
- **`autopilot lead` now closes out an issue at its attempt cap (#345).**
  Before, a tick whose run ended `AttemptCapExhausted` wrote nothing, so
  the issue kept `agent:ready` with no comment. The queue deferred it on
  every later tick, so it was stuck, and GitHub showed it as ready and
  waiting. The tick now posts rung 6's summary comment and applies
  `agent:exhausted`, both for a run that ends at the cap and for an issue
  the queue defers as `AttemptCapReached`. That second case retries a
  close-out whose label write failed and reaches issues already stranded at
  their cap. A repeat tick posts no second comment. A `--remediate` issue
  that runs out of attempts is still left for `advance`'s human hold. `lead --dry-run` reports
  the close-out and writes nothing. The lead report gains an `exhausted`
  field. The summary comment now names `ironmem autopilot retry <repo>
  <issue>` as the way back: re-labeling `agent:ready` by hand leaves the cap
  in force.
- **Unpriced Codex reviews no longer stop IC dispatching.** Reviews now
  bank to a new `unpriced_review_count` ledger field (bounded by
  `--max-unpriced-reviews-per-day`, default 20) instead of the shared
  `unpriced_dispatch_count`, which now counts only timed-out IC
  dispatches, fix/remediation runs included (bounded by the new
  `autopilot run`/`autopilot lead --max-unpriced-dispatches-per-day`,
  default 5). Five reviews previously exhausted the IC headroom and
  every dispatch ended `UnpricedDispatchesExhausted`. Existing ledger
  drawers stay compatible: the new field defaults to 0 and old fields
  are preserved. Queue/Lead output now shows all unpriced counts
  (dispatches, reviews, advisor calls) and marks the day's total as a
  floor when any is non-zero. Note: reviews banked before this change
  remain inside `unpriced_dispatch_count` until the day rolls over, so
  the old headroom effect can persist for the rest of the merge day —
  conservative, and gone at midnight UTC.
- **A remediation gets its own attempt budget (#344).** A re-dispatch armed
  by a reviewer's NEEDS CHANGES used to get only the attempts the original
  work had left: #339 went green on attempt 2 of 5 and its remediation ran
  out after the remaining 3, and an issue that went green on its last
  attempt was never armed at all (`remediation EXHAUSTED`, PR held for a
  human). The queue, the run loop and `advance --remediate` now count a
  remediation's attempts from the issue's first success, against the same
  `--attempt-cap`. Every round of review shares that one allowance, so the
  loop still halts; a re-arm for a new commit or `remediate --clear` does
  not reset it, and `autopilot retry` does. `remediation EXHAUSTED` output
  and the `cap_reached` JSON report that count (new `attempts_charged`
  field). On upgrade, an issue whose remediation was exhausted under the old
  counter is charged afresh from its first success, so once a human
  re-labels it `agent:ready` it may get the rest of that cap without an
  `autopilot retry`.
- **A Claude run's first launch needs a readable process table.** A
  Claude run checks `ps` for a process naming its IC before its first
  launch (and a readable Claude registry only when adopting another
  run's claim), so a host where `ps` cannot be read holds Claude
  issues instead of launching. The Codex reviewer now receives its prompt on stdin
  (`review::build_argv` ends in `-`), as the Codex implementer does.
  The day's dollar total includes in-flight dispatch reservations, so
  it can read higher than the settled spend while a dispatch runs.

## [0.6.0] - 2026-10-17

### Added

- **Claude Code sessions now ask for a handoff after real work, and say so
  when ironmem's tools failed to load.** The `stop` hook blocks the stop once
  after a commit, push or PR, or 5+ file edits since the session last saved
  to ironmem, asking for a handoff drawer (wing = repository name, shared by
  its worktrees; room `handoffs`; logical_key `<branch>-handoff`) so the next
  session in any harness resumes from memory. It reads only the transcript
  lines appended since the previous stop, nudges at most once per 30 minutes
  per session, always lets a retrying stop (`stop_hook_active`) through, and
  fails open. A save clears the counted work only once its result shows it
  succeeded, so a rejected write still gets the nudge. `IRONMEM_HANDOFF_NUDGE=0` turns it off. The `session-start`
  context now always ends with a line telling the model to say "ironmem tools
  failed to load" when no ironmem tools reached it — the failure mode behind
  two weeks of sessions silently saving nothing when Claude Code rejected
  `get_drawer`'s schema.

- **Muse gets the `iron-*` skills: `skills/` now renders a `muse` harness
  into `.muse-plugin/skills/`, and `install-ironmem.sh` installs all four
  into Muse's managed skills store on upgrade.** Without the install, the
  `iron-*` skills resolve to the Claude/Codex copies Muse also reads —
  Claude-flavored bodies naming tools Muse does not have. The Muse
  vocabulary is `write_todos` tracking, Workflow
  `agent(model, effort)` dispatch (the only Muse dispatch path that
  accepts per-call routing; `subagent_spawn` inherits the parent route),
  and `git worktree` workspaces, with tiers resolving to one `muse-spark`
  model family on an effort dial (`cheap`/`low` through `frontier`/`max`).
  The installer goes through `muse skills install --scope user --force`
  per skill — the store owns the write, so there is no `.ironmem-bases`
  snapshot and no three-way merge: an upgrade overwrites the managed
  copies, including hand edits. Managed copies take precedence over the
  foreign Claude/Codex copies, and a missing `muse` binary warns with the
  manual commands instead of failing. `.muse-plugin/plugin.json` is now
  the native manifest shape and validates clean under
  `muse plugins validate`; installing the repo itself as a plugin remains
  unsupported (the package exceeds the install entry limit).
- **`/collab review` refuses up front when the copilot's lease cannot be
  taken, instead of burning a `codex exec` to find out (#299, closes #283).**
  A dispatched `codex exec` is `join <session_id>` with no token, so past
  generation 0 it is admitted only through a daemon that already holds the
  claim — and the `codex exec` in #283's field note exited 0 in under a
  minute having done nothing. `collab_status`'s `<agent>_lease` block gains
  one derived field, `tokenless_admitted` (`generation == 0 || this server's
  cached generation == generation`), which is the verdict a dispatch actually
  needs: `claimable` reads `true` with a token pending that the dispatch
  cannot present and `false` once that token is claimed, i.e. exactly when
  the dispatch would succeed. The Claude dispatcher's Codex handoff now runs
  a lease pre-flight on that field before selecting a prompt or launching
  anything, and refuses with the one remedy the same read admits in the
  reported state — nothing on a sealed session; `force_reissue` plus a
  daemon-side claim on `collab_wait_my_turn` when `reclaimable`; the token
  a repeat `force_reissue` echoes when one is pending unclaimed;
  `collab_end { abandon: true }` when idle past `dead_session_secs`;
  otherwise the remaining wait — with no side effects, and the Claude
  `join` refuses a `--pilot` / `--implementer` mutation on the same read.
  The Codex shim consumes the same field before `collab_wait_my_turn`. The
  verdict is per server process, so both surfaces state the precondition
  it rests on: the shared-daemon wiring (`serve --connect <same socket>` in
  both harnesses, which `ironmem doctor` reports), not the bare `serve` the
  checked-in plugin manifests register. The field is computed by the
  generation guard's own predicate (`tokenless_admitted` in
  `mcp/tools/handoff.rs`), not a copy of it. Neither surface re-derives it,
  and `scripts/check_collab_turn_templates.py` now pins the pre-flight's
  presence and anchor, its position ahead of the launch, its remedies'
  admissibility (never a plain `collab_end`), the dispatch-row count, and
  the absence of the literal `generation > 0 AND handoff_pending == false`
  spelling on either surface. No tool and no schema property were added;
  the `tools/list` surface is unchanged.

- **Autopilot rung 6: `ironmem autopilot merge` executes the merge decision,
  and `autopilot exhaust` closes out an issue that cannot converge.** Rung 5
  answered *"may this merge?"* and deliberately stopped there. Rung 6 is that
  answer's only consumer, and it does the three things the design's data flow
  puts after the review: merge the PR via `gh pr merge` on a clean pass;
  otherwise leave it open, labeled and with a human notified; and, on hitting
  the per-issue attempt cap, post a summary of everything tried and flip the
  issue to `agent:exhausted`.

  Three new modules. `autopilot::gh` is the one place every GitHub write goes
  through — argv construction and response parsing, both pure, behind a
  `GhRunner` trait so the whole policy layer is tested without performing an
  irreversible GitHub action. `autopilot::labels` implements the design's
  three `agent:*` labels and the thing that makes them worth having: their
  resume semantics differ, `agent:exhausted` never self-resumes, and the two
  stop states outrank `agent:ready` so a stale label can never restart work a
  human meant to stop. That guarantee is enforced where it is easiest to
  break: a held merge labels the issue `agent:blocked`, which *does* resume on
  a human comment — so an issue already carrying `agent:exhausted` is left
  untouched rather than moved to the resuming label, and the comment says so
  rather than naming a label it did not apply. `autopilot::merge` holds the
  merge authority itself.

  `execute_merge` **re-derives** rung 5's decision rather than replaying the
  stored one, so there is exactly one implementation of the merge guard in
  the codebase and so `gate_green` is read as the present-tense fact it is —
  a pass recorded when the gate was green says nothing about a gate that has
  since gone red. On top of rung 5's five guards it adds five more, all about
  the world between the review and the merge: the review must be for *this*
  PR (a pass on PR #10 is not a pass on PR #12), it must name the commit it
  read and that commit must still be the PR's head, the PR must be open and
  mergeable and not a draft, and the base branch must permit the merge. The
  merge itself passes `--match-head-commit`, so GitHub refuses too if the
  head moves in the window between the check and the call.

  That last guard settles a question the ladder had left open: the design
  names the Lead as sole merge authority, but a repository whose default
  branch requires an approving review — this one, with `enforce_admins` on
  and therefore no admin bypass — makes that claim false. Rung 6 resolves it
  by asking rather than assuming, in two halves that have to be asked
  together. **Does the branch require an approval?** — read from the classic
  protection rules *and* from the rulesets in force, since rulesets are
  invisible to the classic endpoint (which answers `404`, indistinguishable
  from "unprotected") and classic protection is invisible to the rules
  endpoint. Both are always consulted and the strictest answer wins.
  **Does this PR have one?** — read from GitHub's own `reviewDecision`.
  Protection describes the *branch*: it still says an approval is required
  after one has been given, so answering only the first question refuses an
  approved PR forever. The guard runs before the mergeability check, because
  GitHub reports `mergeStateStatus: BLOCKED` for a PR whose only problem is
  the missing approval.

  Protection that cannot be *read* holds, because a token without admin scope
  cannot distinguish "unprotected" from "I am not allowed to know", and
  treating the second as the first is exactly the inversion that merges into a
  protected branch. That token is also why the rules endpoint is tried even
  when the classic one refuses: it needs only read access, so a `403` no
  longer stalls every PR forever. A required CODEOWNERS approval counts as a
  required human review even when the approving-review *count* is zero — the
  two are independent fields, and reading only the count would turn an
  accurate `HumanApprovalRequired` into a bare `MergeCommandFailed` after a
  merge GitHub was always going to refuse.

  Reviews now record the commit SHA they read and the base branch they read
  it against (`#[serde(default)]`, so every review written before this rung
  reads back as `None` — which holds, rather than reading as "nothing
  changed"), which is what lets a PR retargeted after its review be caught
  rather than merged against a diff nobody read. A hold is commented on once
  per *distinct* reason, so a poll loop cannot bury an issue that is waiting
  on a human in identical notifications. Merge attempts are persisted as a
  seventh append-only drawer kind with a `has_merge` edge, so a hold and a
  later merge of the same PR are two facts: the audit trail for the only
  irreversible thing Autopilot does. Both `merge` and `exhaust` take
  `--dry-run`, which runs every check and every read and writes nothing.

- **Autopilot rung 5: `ironmem autopilot review` decides whether a PR may
  auto-merge.** Rung 4 could carry an issue to a green branch and an open PR,
  but nothing read the diff — and the design is explicit that "no change
  reaches the default branch without either a human or an independent
  fresh-context reviewer having read the diff." The new `autopilot::review`
  module dispatches that reviewer: a short-lived, sandboxed-read-only,
  cross-model **Codex** invocation (`codex exec -s read-only --ephemeral`)
  that does the two merge-time jobs the design assigns it — re-classify the
  diff's risk, and review it — and returns a schema-forced
  `pass`/`needs_changes` verdict alongside the class it derived.

  The result is a single `decide_merge` function, which is the only way to
  reach "may merge". Four separate rows of the design's error table end at
  "no merge", and all four are guards there: the reviewer failed to run
  (infrastructure failure never becomes implicit approval), it produced no
  schema-valid verdict, it returned `needs_changes`, or the diff's own class
  is one that always waits for a human. A fifth guard is the double
  classification: if the class derived from the diff disagrees with the
  Lead's dispatch-time class — *including* when the dispatch-time class was
  never a recognized class at all, which is what `--class`'s default
  `unclassified` produces — the PR is held. `--gate-green` is likewise an
  opt-in assertion rather than a `--gate-red` opt-out, so a caller who
  forgets it gets a hold rather than a merge.

  Rung 5 only *decides*. Executing the decision — `gh pr merge`, the label
  flips, the human notification — is rung 6's, because merge authority is
  the Lead's alone.

  Two things about the Codex harness are worth naming, because both are the
  opposite of what the IC dispatch path does:

  - **The verdict schema is passed as a file path, not inline.** Rung 0
    measured `claude --json-schema <path>` failing with "not valid JSON";
    `codex exec --output-schema` documents the exact opposite. Same
    guarantee, two opposite spellings.
  - **Codex reports token counts and no dollar figure**, and `codex exec` has
    no `--max-budget-usd` equivalent. Banking `0.0` for a reviewer would make
    the daily ledger quietly wrong in the one direction that matters, so the
    ledger gained a distinct `unpriced_dispatch_count`: a non-zero value
    means `total_cost_usd` is a floor, not a total. The reviewer's token
    usage is persisted with its review record so a later rung can price it
    retroactively. The consequence, stated rather than hidden: the day can
    overshoot the budget by at most one reviewer invocation, which is the
    precise property rung 4 eliminated for ICs and which the harness choice
    reintroduces here.

  Review records are append-only, one drawer per review with a `has_review`
  knowledge-graph edge and a `reviews_for_issue` traversal to read them
  back — the same shape (and the same `logical_key` hazard) as attempt
  lineage, because reviews repeat: a `needs_changes` and a later `pass` on
  the same PR are two facts, not one overwritten one. Review reasons quote
  the diff, so they are scrubbed and length-bounded on the write path.

- **Autopilot rung 4: `ironmem autopilot run` drives one issue end to end.**
  Rungs 1–3 built the storage shapes, the dispatch primitive, and the
  approved gate config; nothing yet *consumed* a dispatch's result. The new
  `autopilot::run` module is that consumer. It loops dispatches against one
  issue — opening a session with `--session-id` and resuming it with
  `--resume` thereafter — and for each result banks `total_cost_usd` to the
  daily ledger, records an append-only lineage attempt, advances the
  cross-dispatch attempt counter in the issue-status drawer, and updates the
  crash-safe dispatch-state drawer. `autopilot::worktree` provisions the
  per-issue git worktree the loop dispatches into, on its own
  `autopilot/<repo>-<issue>` branch, quarantining (never deleting) a dirty
  checkout left behind by a dead IC.

  Three behaviors are worth calling out because they are policy, not
  plumbing:

  - **Infrastructure failures never consume an attempt**, per the design's
    error table — but they are now bounded separately by a consecutive-failure
    cap, because exempting them from the attempt cap otherwise leaves nothing
    to stop the loop from retrying a wedged configuration forever while
    billing the ledger on every pass.
  - **`--max-turns` must clear `--n-turns` by at least 4.** Rung 2 measured a
    dispatch that completed its work correctly and still returned
    `is_error: true` with no verdict at all, because the CLI's hard turn cap
    fired before the goal loop's own evaluated stop. The two are coupled, and
    the config now refuses a pairing that would reproduce that.
  - **A dispatch is refused when its own `--max-budget-usd` ceiling could
    carry the day past the daily cap**, rather than stopping once the cap has
    already been passed — so the day's spend is bounded by the cap by
    construction instead of overshooting it by up to one dispatch.

  A repo whose gate config is missing or still `pending` is refused before a
  worktree or branch is created for it, and an issue at its attempt cap never
  self-resumes — only a human re-running it after re-labeling does.

### Changed

- **The autopilot Reviewer runs on Muse by default, and is switchable with
  `--reviewer muse|codex` (#350).** The Codex subscription the spec's routing
  assumed ended on 2026-09-15. The routing's
  stated *reason* survives the swap — Muse is as cross-model with respect to a
  Claude IC as Codex was — but one guarantee does not: `codex exec
  --output-schema` forced the verdict's shape, `muse exec` has no equivalent,
  so the shape is now stated in the Reviewer's prompt and
  `parse_review_message` refuses anything else. Fail-closed either way: a
  non-conforming reply is `HoldReason::NoVerdict`, which holds the PR for a
  human, never a guessed verdict. `CodexReviewer` is kept and still correct
  for anyone with `codex` on `PATH` — `--reviewer codex` selects it on both
  `autopilot review` and `autopilot advance`, and `ReviewerKind` carries the
  table of what each harness guarantees, because they do not guarantee the
  same things. An unrecognized value is refused, naming the valid spellings,
  rather than falling back to the default: a typo'd `--reviewer codx` that
  quietly ran Muse would be a reviewer swap the operator did not ask for and
  could not see.

  Two properties of `muse exec` were measured rather than assumed, and both
  changed the code. `--approval-mode never` does **not** deny tool calls — a
  reviewer whose tools were denied would answer from the prompt alone, report
  `completed`, and hand back a verdict indistinguishable from one that had
  read the diff. And **no Muse flag makes the workspace read-only to the
  shell**: `--disable-write` stops only the non-shell write tools, and a live
  run wrote to the checkout unprompted. So the spec's read-only property is
  enforced after the fact — `run_muse_review_bounded` snapshots the checkout's
  `git status --porcelain` *and* its `HEAD` before and after the run, and
  discards the verdict of any reviewer that changed either. Both halves are
  needed: a reviewer that commits what it wrote leaves the porcelain output it
  started from while moving the branch a merge would take. `--no-session-log`
  carries over `--ephemeral`'s "holds no state", which is otherwise a
  resumable session transcript per review, forever, under an unattended
  `autopilot advance`.

  A review counts as having run only if the stream carried a `run_terminal`
  saying `completed`, and a run that said anything else **loses its verdict**
  rather than keeping one beside a false `process_success`. A run can end some
  other way after the model has already printed a verdict-shaped last message,
  and the stored row is read without that flag: `advance --remediate` arms an
  IC re-dispatch off a stored `needs_changes` alone, so an unfinished review
  would otherwise cost a real attempt against the cap.

  `--sandbox-network restricted` carries over the *network* half of
  `codex exec -s read-only`, which `--approval-mode never` does not supply and
  the checkout comparison above cannot see: without it, a reviewer running
  `git push`, `gh pr merge` or `gh pr comment` was stopped only by the prompt
  telling it not to. Measured in a live tool-calling run —
  `git status --porcelain` still exits 0, while `curl https://example.com`
  exits 6 and `git ls-remote https://github.com/...` exits 128, both "Could
  not resolve host". The refusal arrives as **DNS failure, not a typed
  denial**, so nothing expects a permission message; and since `gh pr diff`
  cannot work under it either, the review prompt now names only the local
  `git diff`.

- **`initialize` now negotiates the MCP protocol version instead of always
  answering with a hardcoded one (#275).** Every `initialize` call used to get
  back `"2024-11-05"` no matter what the client requested — a silent,
  incorrect success for any client actually running a newer or older
  revision. The handshake now checks the requested `protocolVersion` against
  the server's supported list (`"2024-11-05"` through the current
  `"2026-07-28"`) and echoes it back when it's supported. A client that asks
  for a version outside that list now gets a `-32022` JSON-RPC error instead
  of a false success, with a structured `data` payload naming the `requested`
  version and the full `supported` list so a client can react
  programmatically rather than parse an error string. A `protocolVersion`
  that isn't a JSON string (e.g. a bare number) is rejected separately, with
  `-32602`. A client that omits `protocolVersion` entirely still negotiates
  the old default, `"2024-11-05"`, so already-deployed callers that never
  sent the field keep working exactly as before.

- **Session-id resolution from `initialize` params now checks `_meta` before
  the legacy top-level fields — the reverse of the previous order (#275).**
  `_meta.sessionId` / `_meta.session_id` are now tried first, falling back to
  the legacy top-level `sessionId` / `session_id` only if neither is present
  and usable. This is a **behavior change** for any client that sends a
  session id in both places with different values: the `_meta`-supplied value
  now wins where the legacy top-level value used to. A candidate that is
  merely present but unusable — not a string, or one that sanitizes to the
  reserved `"unknown"` value — no longer short-circuits resolution; it falls
  through to the next candidate instead, so a malformed `_meta.sessionId`
  can't defeat a perfectly good legacy field.

- **The duplicate-session refusal now recommends a remedy the server will
  actually accept (#297).** `collab_start` / `collab_start_code_review`
  previously told every caller to "call `collab_end` on it", which the server
  rejects in exactly the coding-active phases where a wedged session is most
  likely to be sitting — a guard recommending an action that cannot work. The
  message is now phase-dependent and is generated from the same predicates the
  `collab_end` handler gates on, so the two cannot drift apart again: an
  endable phase gets `/collab join` or a plain end (naming the current-owner
  restriction where `PlanClaudeFinalizePending` imposes one), a non-endable
  phase is told plainly that a plain end is rejected there, and an
  unrecognized phase falls to the conservative wording rather than claiming
  anything about endability. Each arm also spells the abandon call out in full
  — `session_id` and `agent` included, not just the `abandon`/`reason` pair —
  because a caller who copied the short form got a `session_id` refusal
  instead of the rescue the message promised. **Naming the recipe is not a
  verdict that the session is dead**, and the surfaces that read these
  refusals now say so: `/collab` reports a wedged duplicate and asks the
  operator before abandoning anything, and the Codex plan-draft prompt — a
  one-shot background agent with nobody to ask — never sends `collab_end` at
  all.

- **`collab_set_implementer` is now restricted to the session's current pilot
  (#264).** The tool previously gated only on phase, so either agent could
  rebind the implementer; it now runs the same caller-identity check as
  `collab_set_pilot`, before the phase gate, and rejects with
  `collab_set_implementer refused: caller '<agent>' is not the pilot of this
  session; only the current pilot '<pilot>' may reassign the implementer`. A
  copilot that needs the implementer changed must ask the pilot to make the
  call. Like `collab_set_pilot`, the check is caller-*asserted*: it stops an
  honest client from taking a turn it does not own, and is not process-bound
  authentication. Both `/collab` command templates now check the current pilot
  before attempting the call rather than letting the server refuse it.
  `collab_start` and `collab_start_code_review` additionally reject non-string
  `pilot`/`implementer` values (including explicit `null`) instead of silently
  falling back to the `claude` default, and a new session's `current_owner` is
  seeded from the resolved pilot rather than hardcoded to `claude`. See
  § Authorization / Phase / Ownership Matrix in `docs/COLLAB.md`.

- **Two breaking changes to the `ironmem` library surface (#297).**
  `Database::collab_end_session` is **removed**: every caller now ends a
  session inside a transaction it already holds, via
  `ironmem::collab::queue::end_session`, so the standalone connection-level
  wrapper had no remaining in-tree user and keeping it would have offered a
  second way to end a session outside the transaction the staleness predicate
  is evaluated in. That same `queue::end_session` now returns
  `Result<SessionEndOutcome, MemoryError>` rather than `Result<(), MemoryError>`
  — the abandon and plain-end paths both need to distinguish "ended it" from
  "it was already ended", and discarding the value now trips `#[must_use]`.
  Both items are `pub` and therefore API, even though the only in-tree callers
  are tests; no deprecation shim is provided, because the crate is consumed by
  this repository's own binaries and MCP server rather than published for
  out-of-tree use. `Database::mark_task_outcome_done` likewise returns a
  `TaskOutcomeAttestation` instead of `()`: a 0-row UPDATE — metrics disabled
  when the task started, or a row under a different `task_tag` — used to be
  indistinguishable from a recorded attestation at every call site, and for
  the abandon arm it is permanent, since the seal leaves no surface able to
  re-attest the session. Attestation stays best-effort and still never fails
  a turn; the two failures are now warned separately instead of one of them
  being invisible to its caller.

### Added

- **New `server/discover` RPC lets a client learn what the server supports
  before ever calling `initialize` (#275).** It returns the server's
  supported protocol versions, capabilities, and identity, and requires no
  prior handshake. The response shape follows the real MCP `2026-07-28`
  `DiscoverResult` wire schema rather than an ad hoc guess: `resultType:
  "complete"`, a `supportedVersions` array (not `protocolVersions`), server
  identity nested under `_meta['io.modelcontextprotocol/serverInfo']` rather
  than a top-level `serverInfo` field, and the spec-mandated caching hints —
  `ttlMs` and `cacheScope` — since this response is identical for every
  caller and is set to a one-hour TTL with `cacheScope: "public"`.

- **`session_handoff` can recover a session whose generation holder died
  (#298).** New `force_reissue: true` mints a handoff token without holding
  the generation lease, for a lease-holder process that is gone and cannot
  mint a successor token itself. It requires write access
  (`IRONMEM_MCP_MODE=trusted`), `generation > 0`, and no activity across the
  session for `COLLAB_DEAD_SESSION_SECS` — the last two checked inside the
  write transaction — and is refused outright in the three human-gated
  phases (`PlanLocked`, `CodingComplete`, `CodingFailed`) where a live
  process can legitimately go quiet for arbitrarily long while waiting on a
  person, so staleness alone cannot tell "wedged" from "waiting." Schema
  goes **v21 -> v22** (migration 022), adding `pending_handoff_forced_token`
  to `collab_actor_generations`: the staleness check on an already-pending
  token is narrowed — excluding exactly one term, this agent's own
  `pending_handoff_issued_at`, so a caller's own retry is not refused for
  liveness it just created; `pending_handoff_claimed_at` and the counterpart
  agent's lease are never excluded — only when that token was minted by this
  same forced path; a pending token from a normal,
  lease-authenticated mint still gets the full check, which is what stops a
  third process taking a live incumbent's in-flight token. Unknown
  provenance (a pre-022 row, or any path that forgets to set the flag) fails
  closed to the full check. The reissue does **not** advance the
  generation — only the successor's claim does, which is what preserves the
  anti-resurrection property from #91. `collab_status` also gains a
  per-agent `<agent>_lease` block reporting a derived `claimable` /
  `reclaimable` verdict, so an operator can tell "usable right now" from
  "usable only via the dead-lease repair" without invoking the mutating call
  to find out.

  Four further narrowings, each closing a way the feature answered a question
  it had not actually asked:

  - **A forced reissue no longer blocks `collab_end { abandon: true }`.**
    Minting stamps `pending_handoff_issued_at`, and the abandon gate counts
    lease writes as activity — so one rescue attempt made its own session read
    live and locked the terminal remedy out for a further six hours, which is
    exactly the remedy an operator reaches for when the rescue did not take.
    The abandon gate now drops a `pending_handoff_issued_at` whose stored
    provenance names the token pending there, for either agent. A *claim*, and
    a token minted through the ordinary generation-authenticated path, both
    still count — those are a live process taking or handing over the lease.
    `docs/COLLAB.md` called the two remedies alternatives rather than a
    sequence; now they are, in both directions.
  - **A degraded staleness read is refused.** An activity timestamp that is
    present but unparseable coalesces to epoch, i.e. maximally idle, i.e.
    dead — a silent degrade pointing the dangerous way. `force_reissue` now
    refuses it, naming the count, because it evicts on the strength of that
    read. `collab_end { abandon: true }` deliberately still proceeds (refusing
    would strand exactly the corrupted rows that need the rescue), and
    `collab_status` gains `activity_degraded` so the two answers are
    distinguishable before either call.
  - **`reclaimable` consults the phase gate and the degraded-read check.** A
    stale session parked in `PlanLocked`, `CodingComplete` or `CodingFailed`
    read `reclaimable: true` while `force_reissue` refused it unconditionally
    — and those are precisely the phases that legitimately sit idle past six
    hours. The verdict now reads `false` there, derived from the gate's own
    predicate rather than from a copy of it. The seal and write access remain
    outside the verdict, for the reasons `docs/COLLAB.md` gives.
  - **Refused forced reissues are audited.** Every refusal writes a
    `session_handoff.force_reissue_refused` WAL row naming the gate that held.
    Auditing only the grants left a process probing this gate — once a minute,
    for a day, waiting for the incumbent to fall quiet — invisible, so the
    attempt that finally succeeded read as a first attempt. The write-access
    refusal is operator-log only: answering it with a database write would be
    writing on behalf of a request refused for lack of write access.

  A row this build cannot parse (a `phase` written by a newer ironmem, or
  hand-repaired) is now refused with a message naming
  `collab_end { abandon: true }` — which reads that row without parsing it —
  rather than with an opaque column-conversion error. And `collab_status`
  composes the session row, the orphan count, the staleness pair, and both
  lease rows in one transaction, so the `<agent>_lease` verdict can no longer
  be computed across a torn snapshot.

  `session_handoff` responses now carry **`reused`** — `false` when the call
  minted the token it is handing back, `true` when it found one already
  pending and echoed it. The server recorded this in the audit row and the
  operator log and returned it to nobody, so the one party that has to act on
  the answer was the only one without it: "I hold a fresh token" and "somebody
  else was mid-handoff and I was handed theirs" call for different next moves.
  Present on both paths, unlike `forced_reissue` — an ordinary pre-claim retry
  reuses too. The retry's *token* is byte-identical as always; the response is
  not, and this field is the difference.

  `collab_end { abandon: true }`'s liveness refusal now renders the terms it
  weighed from the snapshot the gate evaluated, sharing one renderer with
  `session_handoff`'s. It carried a hand-written list ending "and its handoff
  lease", which stopped being true when the abandon gate began dropping
  forced-rescue stamps — a refusal naming a signal it does not weigh, to the
  caller deciding whether to wait six more hours.

  **Known gap, deliberately deferred.** `Database::migrate()` has no guard
  against opening a database whose `schema_version` is *newer* than this
  binary's `LATEST_SCHEMA_VERSION` — the migration ladder only ever checks
  `current_version < N` and never the reverse, so an older binary opening a
  newer-schema database silently runs zero migrations and proceeds against
  columns it does not know about, rather than refusing with a clear
  version-mismatch error. The two-binary-versions-against-one-database
  topology this PR's own migration 022 documents (and that `force_reissue`
  exists partly to recover from) is exactly the shape that would trigger it.
  Left out of this PR's scope; tracked here so it is not silently
  rediscovered at the next migration.

- **`collab_status` reports the staleness the abandon gate evaluates (#297).**
  New `last_activity` (Unix epoch seconds), `idle_secs`, and
  `dead_session_secs` fields, read through the same paired `session_staleness`
  snapshot `collab_end`'s abandon arm gates on. Until now the precondition
  every surface told callers to check — "no activity for 6 hours" — was
  answerable only by invoking the irreversible operation and reading the
  refusal, or by reading the session record's `updated_at`, which is the wrong
  signal: a long `CodeImplementPending` batch files checkpoints without
  touching the session row, so `updated_at` alone reports a live batch as hours
  idle. The duplicate-session refusal, `/collab`, and the Codex plan-draft
  prompt now all point at `idle_secs` instead. Being over the threshold makes a
  session *abandonable*, never provably dead — `PlanLocked` and
  `CodingComplete` are human-gated and can sit healthy and silent much longer.

- **`collab_end` can abandon a demonstrably dead collab session (#297).**
  A session wedged in a coding-active phase previously had no exit at all: the
  start slot reserves `(repo_path, branch)` for as long as the session stays
  open, and a session stuck mid-recovery with a dead generation lease could
  satisfy neither plain `collab_end`'s phase allowlist nor its lease check —
  the field case sat wedged for three days. `collab_end` now accepts
  `{"abandon": true, "reason": "..."}` (both newly advertised in the tool's
  input schema, so the arm is discoverable rather than folklore), ends the
  session from **any** phase, and seals it with `coding_failure = "abandoned:
  <reason>"`, a Terminal classification that no `collab_resume` can undo. The
  response carries `abandoned: true` so a real abandon is distinguishable from
  a plain end.

  **What holds it back is staleness, and only staleness.** Abandon is refused
  unless the session has shown no activity for the new
  `COLLAB_DEAD_SESSION_SECS` (21,600s / 6 hours), measured as the newest of
  four sources — the session row, its checkpoint, its messages, and its
  handoff lease — because each of them can advance alone: a long batch turn
  files checkpoints without touching the session row, and the recovery path
  (`session_handoff` and a successor's token claim) writes nothing but the
  lease row, so a session actively being rescued must not read dead. The
  threshold is deliberately generous: the false positive is destructive and
  unrecoverable, the false negative costs a wait. The check runs **inside the
  write transaction that ends the session**, so there is no read-then-write
  window for activity to land in, and the refusal names both the elapsed idle
  seconds and the seconds remaining.

  Abandon skips exactly two things relative to a plain end — the generation
  lease and the phase allowlist — and nothing else. The lease is skipped
  because ending a session leaves no live turn for anyone to seize, and
  refusing a supplied `handoff_token` would be actively hostile to the one
  operator most likely to send one; the token is accepted and ignored. The
  `PlanClaudeFinalizePending` current-owner check is still enforced, so
  staleness never becomes a way for the counterpart to seal a session
  mid-turn. `reason` is required, capped, and refused if it carries control,
  line-separator, bidi-override, or zero-width/invisible-format characters,
  because it is echoed back in every later refusal for that session and an
  agent reads a server refusal as authoritative output; the same characters are
  now stripped again on the way *out*, since a database that ran an earlier
  ironmem can hold an `abandoned:` row written before the prefix was reserved
  against caller input, and the echo is capped at 240 characters — the
  attribution bounds the echo's format, the cap bounds its volume, and only the
  second stops an agent-composed paragraph of directive prose from being
  replayed as server output on every later call (the full text stays on
  `collab_status`). Abandon spends no recovery attempt — it is not a
  recovery, and the write touches `coding_failure` alone rather than
  round-tripping the whole row. It also survives a `phase` column no build
  recognises, which is exactly the row the duplicate-session guard's
  unrecognized-phase arm sends callers here for.

  **A repeat abandon is refused, not a no-op** — the one end shape that is not
  idempotent, so the first epitaph can never be overwritten. That has a retry
  cost worth planning around: a caller whose response was lost is told the
  operation failed. Only an abandoned session's refusal carries the
  `caller-supplied abandon reason follows` clause, which is how a retrying
  caller tells "my seal is in place" from "someone else ended it". See § "The
  `collab_end` abandon contract" in `docs/COLLAB.md`, including who is expected
  to call it, and the permission-allowlist note: MCP grants are per tool name,
  so an existing `mcp__ironmem__collab_end` allowance now confers the abandon
  arm too and is worth re-reviewing.

- **Schema-enforced collab checkpoints and a head-consistency gate on
  `implementation_done` (#273).** Schema goes **v19 -> v21** (migrations 020
  and 021), adding a `collab_checkpoints` table that stores one row per
  session: reporting agent, status, `task_id`, `completed_task_ids`,
  `head_sha`, `gates_sha`/`gates_result`, and (for operator-attested rewrites)
  `attested_by`/`acknowledged_divergence`/`attestation_check`. A new
  `collab_checkpoint` MCP tool writes and upserts this row. `implementation_done`
  now hard-gates on `require_checkpoint_proof`: every task id the accepted task
  list declares must be covered by `completed_task_ids`, and the checkpoint's
  `head_sha` must equal the head the call reports, with gates recorded green at
  that same sha, before the call is admitted. The comparison against **live**
  git HEAD is a separate layer, on the `session_handoff` and `collab_resume`
  paths and at the checkpoint write — which is also where an operator
  attestation's `acknowledged_divergence` is resolved against the repository
  and labelled `verified` / `verified_without_span` /
  `unverified_repo_unreadable`. The legacy convention of
  recording batch progress in an `add_drawer` note is retired in favor of this
  schema-enforced record; `collab_status`, `collab_resume`, and the
  `session_handoff` block all render the checkpoint's state. See
  `docs/COLLAB.md` for the full checkpoint/attestation semantics.

- **Opt-in hybrid prompt recall (#235).** The UserPromptSubmit hook can ask an
  already-running shared daemon for vector candidates over its Unix socket and
  fuse them with local BM25 through weighted RRF. Off by default; enable with
  `IRONMEM_PROMPT_RECALL_HYBRID`, budget it with
  `IRONMEM_PROMPT_HOOK_HYBRID_BUDGET_MS` (default `60`), and cap candidates
  with `IRONMEM_PROMPT_HOOK_HYBRID_LIMIT` (default `5`, clamped `1`–`10`). The
  hook never initializes, spawns, or warms a daemon and never loads an
  embedder; the request runs on an abandonable worker with its own absolute
  deadline, and every failure falls back to the byte-identical local
  BM25/KG/diary result. Vector IDs are filtered against locally fetched drawers
  before fusion, so a daemon serving another database cannot consume injection
  slots.

### Fixed

- **`get_drawer` no longer advertises a top-level `anyOf`, so Claude Code
  loads the ironmem tool list again.** The schema's `anyOf` (id, or wing +
  logical_key) made Claude Code reject the whole listing ("fetching tools
  failed"), so every ironmem tool vanished from Claude sessions while Codex
  and Muse kept working. `handle_get_drawer` already enforces the rule; it is
  now pinned by tests, and a guard test fails any tool whose `inputSchema`
  has a top-level `anyOf`/`oneOf`/`allOf`.

- **Read-only hooks no longer load the embedder and vector index, and no
  longer mine.** A `session-start`, `stop` or `precompact` hook without write
  access (`ironmem hook` with `IRONMEM_MCP_MODE` unset or `read-only`, the
  default for hand-registered hook commands; the plugin's hooks run
  `trusted` and are unchanged) only records metrics and reads counts, yet
  built the full `App` — ONNX model plus an HNSW rebuild over every drawer,
  about 5 s on a 49k-drawer store — on every Stop. It now opens the database
  only (an empty store still gets the full `App`, since bootstrap may migrate
  into it), so a hook wrapped in a short timeout finishes instead of being
  killed mid-write. Read-only hooks also stop mining the
  `IRONMEM_WORKSPACE_ROOT` workspace: a `None` root fell back to that
  variable, so the content-write gate leaked. `mine_directory` and the
  ChromaDB migration now refuse an `App` whose embedder is not ready, instead
  of storing all-zero vectors no search can match.

- **Autopilot: `onboard` inferred a gate narrower than CI, so "the approved
  gate passes" was satisfiable by code CI rejects (#334).** Inference read
  build manifests, which name a stack's *test* command and say nothing about
  the checks a repo is actually judged by: this repo onboarded as
  `cargo test --workspace` alone while its CI also runs
  `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`. The first live Autopilot run paid for the
  gap — PR #332 met its gate and then failed CI twice, on a rustfmt violation
  and a real `too_many_arguments` lint — and the implementer could not have
  known, because by design it is told the gate condition and nothing else. A
  recognized stack now contributes **check commands alongside its test
  command**, ordered checks-first so a formatting violation costs seconds
  rather than a full suite run.

  The check a Rust repo gets is **the one its own CI runs**, taken verbatim
  wherever that command can be executed as written *and* means what it
  appears to mean — a `cargo fmt --all` with no `--check` (an auto-format
  workflow) rewrites the tree and always exits 0, a `cargo clippy … || true`
  is advisory (unless its fallback exits non-zero, which re-fails the step), a
  `continue-on-error:` step or job is not required to pass, and
  a `working-directory:` step — or one whose shell has `cd`'d, on the same line
  or an earlier line of the same `run:` block — does not run at the repo root.
  None of those become a gate command as written.

  Two cases get **no command for that check at all**, not even the canonical
  one. A tool CI only ever *rewrites* with (`cargo fmt --all`, `cargo clippy
  --fix`): fixing your formatting for you is not evidence the repo is checked
  for it, and it is the repo least likely to pass a strict `--check`. And a
  check CI does not require to pass — a `continue-on-error:` step or job, or
  the `|| true` spelling of the same thing: a repo marks its lint job advisory
  precisely because it is not clean yet, so proposing anything there would
  hand the strictest possible gate to the one repo that certainly cannot pass
  it. A job's `continue-on-error:` covers that job and not its siblings.

  Where two workflows run the same tool differently *and a gate could take
  either*, neither is chosen: nothing here reads `on:` triggers, `if:`
  conditions or required-check status, so the disagreement is reported
  instead. Where only one is takeable it is adopted and the disagreement is
  still reported, since the takeable one may be the nightly workflow's
  stricter command. Taking CI's own command is the faithful thing to propose,
  and it is one the repo can satisfy — CI is presumed to run it on merge to
  the default branch, presumed rather than verified, which is among the
  reasons the result is a proposal a human approves. Where CI's text cannot be
  taken — a `${{ }}` expression only a runner resolves, an absolute toolchain
  path, an environment prefix, a command that does not run at the repo root — a canonical command (`cargo fmt --all -- --check`,
  `cargo clippy … -- -D warnings`, `--workspace` tracking the same
  `[workspace]` detection as the test command) is proposed instead, and the
  proposal says which workflow it came from and that it may be stricter than
  what CI enforces. Checks are added **only where CI shows the tool runs at
  all**: proposing them unconditionally would repeat the mistake this module
  already refuses for an Xcode `-scheme` guess, since a repo that has never
  been clippy-clean would be onboarded into a gate that can never go green.
  With no evidence, inference is byte-for-byte what it was before.

  New `autopilot::ci_evidence` is the bounded reader behind this — `run:`
  steps out of `.github/workflows/*.yml`, with no anchors, matrices, job
  graph or expression resolution, and no claim to know which jobs are
  required — a check that runs only on a schedule or behind an `if:` reads
  exactly like one that runs on every merge. It does read enough YAML not to
  fabricate: a plain `run:` scalar wrapped onto a second line is joined
  (reading only the first would adopt a clippy without its `-- -D warnings`,
  which passes on every warning), a folded `run: >-` block is joined the way
  YAML joins it *including* leaving a more-indented line alone, a `run:` under
  `with:` or `defaults:` is an argument rather than a command, and
  `RUSTFLAGS="-D warnings" cargo clippy …` is recognised as a clippy
  invocation rather than disappearing on the quoted value's space. That the
  blind spots are symmetric is part of why a proposal is
  something a human approves rather than something that takes effect. A folded
  `run: >-` block is joined the way YAML joins it, because
  reading its lines separately would adopt a *truncated* command — `cargo
  clippy --all-targets` without the `-- -D warnings` on the next line — as the
  gate, which is this defect over again. A tool enforced only through a
  third-party action or an indirection like `make lint` stays invisible, and
  such a repo onboards exactly as before. CI config that exists and cannot be read now **warns**
  rather than reading as "no CI" — a silently skipped workflow is precisely
  how a gate ends up narrower than CI — and that warning is folded into the
  error on the paths where no proposal is written at all. Re-onboarding also
  warns when a per-dispatch wall-clock bound is carried forward onto a gate
  whose commands changed: the bound was calibrated against dispatch durations
  for a narrower gate, and nothing else in the proposal would say so. What it
  was calibrated against is now recorded on the config (`set_wall_clock_timeout`
  stores the commands in force), so the warning survives a second re-onboard
  rather than comparing against whatever was proposed last; approving
  re-calibrates it, since a human approving a gate is saying the bound is right
  for that gate. `autopilot approve` now prints the commands it approved and
  any warnings they carried — it is the decision point, and it had been
  consuming warnings it never showed anyone. A stored config that cannot be
  deserialized is reported rather than silently replaced, since replacing it
  destroys both the bound and the evidence it ever existed.

- **Autopilot: `agent:exhausted` could not actually be recovered, so the
  documented human retry was a no-op.** The spec is explicit that the label
  "never self-resumes" and that "only a human re-labeling it retries", but the
  label governs *selection* while the cap is enforced somewhere else entirely —
  against `cumulative_attempt_n` in the issue-status drawer, which is
  cumulative across runs and which nothing anywhere reset: not `blocked`, not
  `labels`, not `autopilot exhaust`, and there was no reset command. A human
  who did exactly what the spec says got the issue selected and then handed
  straight back as `AttemptCapExhausted` without a dispatch, on every tick,
  forever. The only escape was raising `--attempt-cap`, a global knob standing
  in for a per-issue intent, which lifts the ceiling for every other issue at
  the same time. New `autopilot retry <repo> <issue>` records a **retry grant**
  and moves the issue back to `agent:ready`, in that order — `agent:ready` is
  what makes the Lead pick an issue up, so flipping the label first would
  advertise an issue that still refuses to dispatch. The grant *forgives*
  attempts rather than zeroing the counter, because that counter is also the
  **numbering** for attempt records: zeroing it would hand a re-dispatched
  implementer two different `attempt 1` lines and degrade exactly the history
  the turn prompt exists to convey, at the moment it matters most. The cap is
  now read as attempts *since the last human retry*, both numbers survive, and
  a grant is idempotent so an operator repeating a command they were unsure had
  landed does not buy a second budget. A grant deliberately touches only the
  attempt cap: an escalation, an outstanding `agent:blocked` question and a
  recorded success are different stop states with their own recovery paths, and
  a run still stops for those, which is reported rather than silently widened.

- **Autopilot: a session whose goal loop had concluded was resumed, and could
  only no-op.** The cause under the attempt-burning bug below, found by reading
  the first live run's two transcripts side by side. Into a *new* session,
  `-p "/goal …"` arrives as a plain slash command and installs the
  session-scoped Stop hook that sequences the turn loop. Into a `--resume`d
  one it is replayed as a local command behind a "DO NOT respond to these
  messages … unless the user explicitly asks" caveat and arms no hook, so the
  model correctly obeys the caveat, answers "No response requested", and the
  process exits having run no turns. Resuming past a verdict is therefore not
  merely wasteful, it cannot work: the goal loop that drives the turns is
  precisely what is missing. `run_issue` now rotates to a fresh session uuid
  whenever a dispatch returned a verdict — a verdict *is* the goal loop's
  evaluated stop, so returning one is what spends the hook. A dispatch that
  returned none (killed on the wall-clock bound, cut off by `--max-turns`, or
  crashed) left the hook armed mid-goal and is still resumed, which is the
  majority case and the "~5% marginal cost" continuation `--resume` was chosen
  for. The replacement uuid is written to the dispatch-state drawer *unclaimed*
  before it is used, so a Lead that crashes in between opens it with
  `--session-id` rather than resuming a session that never existed. What a
  fresh session loses is in-context history, not knowledge: prior attempts and
  their failure reasons already travel in the next turn prompt.

- **Autopilot: `N` and `--max-turns` were treated as the same unit, so the
  default hard cap killed real work.** `N` counts *goal* turns, one evaluator
  round each; the CLI's `--max-turns` counts every tool-call round trip, of
  which one goal turn spends many. The relation was additive
  (`max_turns = n_turns + 6`), which held only because rung 2's probe task was
  trivial enough for a goal turn to cost about one tool call. On the first live
  run `--n-turns 6` derived `--max-turns 12`, while the implementer spent 64
  tool calls in twelve minutes merely reading code before its first edit: every
  dispatch was killed roughly four minutes in, mid-edit, returning
  `is_error: true` with no verdict, and three in a row ended the run without a
  single gate execution. The relation is now multiplicative —
  `DEFAULT_TOOL_TURNS_PER_GOAL_TURN` (50) applied per goal turn, with
  `MIN_TOOL_TURNS_PER_GOAL_TURN` (10) as the validated floor — so the exact
  pairing that broke is refused where it is made, with a message naming the
  unit confusion rather than only the number. The default is deliberately
  generous: `--max-turns` is a runaway backstop, and `--max-budget-usd` and the
  repo's wall-clock bound are what should bind first, because an operator set
  those on purpose. `autopilot lead` also gains `--max-turns`, which previously
  only `autopilot run` exposed, so the ceiling can be set without dropping out
  of the Lead.

- **Autopilot: a dispatch that did nothing at all burned one of the issue's
  attempts.** Found on the subsystem's first live run (issue #285). `--resume`
  into a session whose `/goal` loop had already concluded exchanged one
  "continue" prompt for one "no response requested" and exited cleanly in
  about six seconds — `num_turns: 0`, `total_cost_usd: 0.0`, `is_error: false`,
  exit zero, no verdict. `run::classify` read that as the spec's anti-stall row
  ("Returns control with the goal still set … it counts as an attempt"), which
  has no floor, so four such dispatches burned four of the issue's five
  attempts in 25 seconds and drove the run to `AttemptCapExhausted` — retiring
  an issue whose branch was in fact complete and gate-green. Any resume that
  no-ops destroyed an issue's whole attempt budget in under half a minute.
  `classify` now reads a dispatch carrying **no verdict, no turns and no
  spend** as an `InfrastructureFailure`: it consumes no attempt and is bounded
  instead by `max_consecutive_infrastructure_failures`, which is the right
  escalation because a resume that no-ops is a wedged session — an operator's
  fix — rather than a failing approach. Both readings are required and neither
  suffices alone: a `0.0` cost can mean *unknown* rather than *free* (exactly
  what it means for a killed dispatch, whose arm stays deliberately above the
  new floor so a timeout is still diagnosed as a timeout and still counts
  against the unpriced-dispatch ceiling), and a turnless dispatch that was
  nonetheless billed did engage the model and is a real, if short, attempt.
  The underlying cause — resuming a concluded goal session does not re-arm the
  goal — is untouched here; this is the guard that stops it costing an issue.

- **Test harness: `call_tool` silently accepted refused tool calls.** A tool
  refusal comes back as an `isError: true` success response carrying
  `{"error": ...}`, not as the JSON-RPC `error` field — which the sibling
  helper `call_tool_expect_error` documents and `call_tool` did not check. Any
  call site that did not go on to assert something about the shape of what it
  got passed silently on a refused call, and a *setup* step is exactly the call
  site that asserts nothing. Found in practice: a `collab_recv` fixture passing
  `agent` where the tool wants `receiver` refused with "receiver is required",
  and the test carried on to a wrong conclusion about the next call. `call_tool`
  now fails the test and names the alternative helper; the nine existing call
  sites that deliberately expected a refusal moved to `call_tool_expect_error`.

- **A sealed collab session stays readable after a handoff (#297).** The write
  seal on an abandoned session left its message queue unreachable in exactly
  the case abandon exists for — a successor that claimed the generation lease
  and then died. A tokenless `collab_recv` was answered by the lease guard
  ("present a `session_handoff` token"), a token-bearing one is a write and hit
  the seal, and `session_handoff` is sealed too, so no fresh token could be
  minted. Read-only calls on an **ended** session now skip the lease guard, for
  the same reason the abandon arm may bypass it: the lease stops a stale
  process from *acting*, and an ended session leaves no live turn to seize. A
  tokenless `collab_wait_my_turn` likewise settles with `session_ended: true`
  rather than erroring, so a successor's wait loop exits instead of stranding.
  Mutating shapes (`auto_ack`, a presented `handoff_token`) stay refused on any
  ended session, abandoned or not.

- **The abandon refusal no longer overflows on a corrupted activity stamp
  (#297).** `collab_checkpoints.updated_at` is `INTEGER NOT NULL` with no range
  CHECK, so a hand-repaired row can hold a timestamp far in the future; the
  "seconds remaining" arithmetic in the still-live refusal was plain
  subtraction over an intentionally-saturating value, which panicked under
  debug assertions and wrapped to a nonsensical negative under release ones. It
  now saturates and clamps at zero. Relatedly, an activity timestamp SQLite
  cannot parse — restored from a dump in another format, or hand-repaired —
  still degrades toward "dead" as before, but now warns rather than doing it
  silently, since that single predicate authorizes an irreversible operation.

- **A repeat `collab_end` is now literally a no-op (#297).** `docs/COLLAB.md`
  has always specified a second `collab_end` on an already-ended session as a
  no-op success, and the handler did return the same response — but it got
  there by doing the work again. Endedness is now read first, before any write,
  and the handler returns early, which closes three things a call specified to
  do nothing was still doing: it appended a second `collab_end` WAL audit row;
  it re-attested the metrics outcome, which could flip a `CodingComplete`
  session's recorded outcome back from `abandoned` to `merged` if
  `collab_end` were called again after an abandon; and it claimed a supplied
  `handoff_token`. That last one is a security fix rather than a tidiness one:
  `ensure_actor_generation_current` runs before anything on the plain path can
  decline, so a no-op call was burning a one-time recovery credential and
  advancing the generation lease. The docs promise the *end* is a no-op; they
  grant no entitlement to spend a lease. The wire response is byte-identical
  either way, so no caller can tell which case it hit.

- **The `abandoned:` reservation now covers every spelling that renders as it
  (#297).** `failure_report` refused a `coding_failure` beginning with a
  byte-exact `abandoned:` after trimming whitespace, so `Abandoned:`,
  `ABANDONED:` and `\u{200b}abandoned:` were all accepted and stored — rows
  indistinguishable, to a human reading `collab_status` or a handoff block,
  from an epitaph only `collab_end`'s abandon arm may write. The check now
  folds ASCII case and removes the invisible-format characters
  (`sanitize::is_forgeable_invisible`, shared with the abandon `reason`
  filter) before comparing. The read side — the epitaph `ensure_active`
  replays into refusals — stays byte-exact, because there the exactness is the
  point.

- **Smaller corrections on the same gate (#297).** The abandon recipe printed
  in every refusal spelled its agent placeholder `"claude|codex"`, which
  `require_agent` rejects — a caller copying the rescue verbatim got a second
  refusal from the message meant to unblock it; it now reads
  `"<claude or codex>"`. The owner-check refusals interpolate the session's
  phase instead of naming `PlanClaudeFinalizePending` in text, so adding a
  second owner-gated phase cannot make them misreport which rule fired. An
  unparseable `phase` column — the one case the duplicate-session guard
  tolerates rather than propagating — now logs a warning, so the underlying
  data-integrity problem is recoverable after the fact instead of only ever
  surfacing as "this phase could not be identified". The operator-facing
  staleness threshold derives its "N hours" from `COLLAB_DEAD_SESSION_SECS`
  rather than restating "6 hours". And a read-only call on a sealed session
  (`collab_recv` without `auto_ack`, a tokenless `collab_wait_my_turn`) no
  longer re-binds the process-scoped metrics attribution cell that the abandon
  had just cleared.

### Documentation

- Documented all UserPromptSubmit recall knobs, defaults, clamps, opt-in and
  fallback behavior, ready-daemon-only hybrid semantics, and the possibility
  of shared-daemon LLM reranking work and cost continuing after hook fallback.

## [0.5.1] - 2026-07-29

### Added

- **Drawer supersession and advisory dedup hints (#211).** Schema **v17** adds
  `drawers.superseded_by` plus a partial `(wing, room) WHERE superseded_by IS
  NULL` index. `add_drawer` accepts `supersedes` (a current drawer in the same
  wing/room) and marks the predecessor inside the same transaction; the body is
  retained and still retrievable by ID. `search` accepts `include_superseded`
  (default `false`) and labels history rows with `superseded_by`; `get_drawer`
  returns `superseded_by` for any drawer. `add_drawer` responses may carry an
  advisory `dedup_hint` (`{id, score}`), and `dedup_hint_status: "unavailable"`
  when the check could not run. Supersession refuses collab-referenced and
  synthetic enrichment drawers, rejects a successor that is itself superseded
  (which would hide an entire lineage), reconnects a predecessor to its
  surviving successor (or restores it when the final successor is deleted),
  and treats re-filing a superseded body as a
  resurrection rather than a durable-but-hidden write.

### Fixed

- **Scoped BM25 search returned no lexical results (#211).** All three
  wing/room-scoped FTS5 branches referenced the table through an alias, which
  FTS5 rejects for `MATCH`/`bm25()`; the failure was swallowed at `debug` level
  and silently degraded scoped search to vector-only. The room-only branch also
  bound three parameters against SQL referencing `?4`. Both are fixed and
  covered for all four wing/room combinations, and a prepare failure that is
  not a missing FTS table now propagates instead of looking like zero hits.

- **Deterministic `/collab` MCP-response distributions and offline baseline gate
  (#212).** `ironmem report --json` now exposes p50/p95/max response-size
  distributions for every harness/tool group. `scripts/collab_baseline.py`
  captures and checks a committed JSON baseline without a live model or network;
  malformed schemas, missing groups, and p95 regressions fail closed. The
  committed reference is explicitly MCP-response sizing only because the
  available real session had no measured non-MCP collab token rows.

- **Uniform lean MCP profile for review sub-agents (#189).** Read-only review
  agents (`/ultrareview-local` lenses, `pr-review-toolkit` reviewers) now share
  one canonical tool profile — `Read`/`Grep`/`Glob`/`Bash`, no `mcp__ironmem__*`
  tools — documented in `docs/REVIEW_AGENT_PROFILE.md`. Claude Code enforces it
  per-agent via `tools:` frontmatter (the `code-reviewer` agent no longer
  inherits the full memory surface), guarded by a `plugin_metadata` regression
  test. Codex/Grok/Gemini, whose MCP surface is global rather than per-agent,
  rely on the reviewer-brief guard plus #190's thin proxies so the attached
  surface stays cheap.
- **Shared-daemon mode for `ironmem serve` (#190).** `serve --listen <socket>`
  runs as a long-lived daemon binding a Unix socket; `serve --connect <socket>`
  is a thin proxy that pumps bytes between the harness's stdio and that
  daemon, starting in milliseconds regardless of daemon startup cost. If no
  daemon is listening, `--connect` single-flight auto-spawns one under an
  atomic lockfile (`<socket>.lock`) so many clients launched at once converge
  on exactly one shared daemon and one shared database, instead of one
  `ironmem` process per client. Falls back transparently to the original
  in-process stdio server when `--no-autospawn` is set (or
  `IRONMEM_NO_DAEMON` is truthy) and no daemon is reachable. New env vars:
  `IRONMEM_DAEMON_SOCKET` (override the default `<state_dir>/daemon.sock`),
  `IRONMEM_DAEMON_IDLE_SECS` (override the 300s idle-shutdown window), and
  `IRONMEM_NO_DAEMON` (disable auto-spawn). `ironmem doctor` gained a daemon
  health probe and per-harness proxy-wiring checks.
- **`IRONMEM_WRITE_READINESS_TIMEOUT_SECS` env var.** Bounds how long a
  write-shaped MCP tool waits for startup readiness before giving up and
  returning `isError: true`. Defaults to 90s — generous enough to cover a cold
  ONNX model load plus bootstrap, short enough that a wedged startup surfaces
  as an error rather than an indefinite hang. Clamped to a 24-hour maximum;
  unparseable values fall back to the default.
- **`ironmem grok` / `ironmem gemini` launchers.** Registry-backed launchers
  for Grok CLI and Gemini CLI alongside the existing Claude/Codex launchers,
  all registering the shared-daemon proxy command by default.
- **Fresh MCP registrations now default to the shared-daemon proxy command**
  (`serve --connect <socket>`) instead of bare `serve`, for Claude, Codex,
  Gemini, and Grok. A pre-existing bare `["serve"]` entry from before this
  change is upgraded in place on the next registration; anything else
  (already-upgraded or hand-customized) is left untouched. Bare `serve`
  itself remains a fully-supported fallback.

### Changed

- **Breaking: `collab_status` returns plan and task-list references only
  (#207).** `verbose:true` no longer inlines accepted plan bodies; plan refs
  now carry `{drawer_id, hash, plan_file_path}` so bridge workers verify the
  approved file directly. `include_task_list:true` now returns the compact
  `{drawer_id, hash}` reference instead of task-list JSON; callers load the
  manifest through `get_drawer` and verify its hash.
- **Breaking: `search` response shape changed (#213).** The default response
  changed from `content` to `excerpt` + `content_mode`, with a stable `id`
  reference. Migrate by passing `full:true` for bounded full-content search
  results (subject to existing per-field and aggregate response caps), or by
  calling `get_drawer` with the result `id` for the complete body.
- **`AGENTS.md` is now canonical for harness rules.** `ironmem write-rules`
  treats `AGENTS.md` as the single source of truth and fans dependent harness
  files out from it via registry-backed `Native`/`Import`/`Copy` strategies.
  Note the migration behavior: selecting a non-native target (e.g.
  `--target CLAUDE.md` or `--harness claude`) also creates/updates `AGENTS.md`
  and rewrites the managed block in the dependent file down to an `@AGENTS.md`
  pointer. User content outside the managed markers is preserved; content
  *inside* the block is migrated.
- **Partial multi-file writes are now surfaced.** When a fan-out write fails
  after the canonical file was already written, the error names both the failed
  file and the already-updated files and prompts a re-run to reconcile, instead
  of discarding the partial-state report.

### Fixed

- **Write-shaped MCP tools no longer silently discard writes during warm-up.**
  `add_drawer`, `diary_write`, and `code_map_write` previously returned the same
  soft `{"warming_up": true}` body as `search` while startup was still in
  progress. That body is success-shaped, so a client saw an OK result for a
  write that never happened, and the memory was simply lost — the failure mode
  the flaky `daemon_autospawn_race` test was surfacing. These tools now block on
  a readiness gate and then perform the real write, or return `isError: true` if
  readiness resolves failed or the wait times out. A success-shaped result is
  once again equivalent to "the write happened." Requests that do not depend on
  readiness at all — unknown tool, mode rejection, malformed arguments — are
  still rejected up front rather than waiting out the timeout first.
- **Startup readiness now has a terminal failed state, and reads report it
  honestly.** Readiness was a bool, so a server that failed terminally at
  startup was indistinguishable from one still warming up: `search` kept
  returning an empty result set with "results will be available shortly", and a
  client following the documented poll-until-`warming_up: false` loop would spin
  forever against a server that was never coming up. Readiness is now a
  three-state gate (pending / ready / failed, first resolution wins) — `search`
  returns `isError: true` on a failed gate instead of the soft body, and
  `status`, which stays answerable in every state because it is the diagnostic
  endpoint, gained `readiness` (`"ready"` / `"warming_up"` / `"failed"`) and
  `readiness_error` alongside the retained `warming_up` bool. Startup error
  detail is sanitized into a client-facing reason rather than forwarded raw.
- **A warm-up write no longer head-of-line blocks later requests on the same
  connection.** Requests on a single connection are now pipelined, for both the
  stdio transport and daemon connections, so a write parked on the readiness
  gate no longer stalls every subsequent request behind it for the full
  readiness timeout — reads stay serviceable while a write waits. Responses may
  arrive out of request order; JSON-RPC 2.0 permits this and clients match
  responses to requests by `id`. Waiters park without consuming a blocking-pool
  thread each, so many concurrent parked writes cannot starve the runtime.
- **Writes hidden behind read-shaped tool names are now classified as writes.**
  Whether a call mutates is decided from its ARGUMENTS, not just its tool name.
  `collab_recv` with `auto_ack: true` acks every message it returns, and any
  collab call carrying a `handoff_token` claims the generation lease — both
  persist state while being named like queries. The two had different
  consequences, and only one was a mode-gating hole:
  - `auto_ack: true` was genuinely permitted under `IRONMEM_MCP_MODE=read-only`
    and wrote there. That bypass is now closed.
  - `handoff_token` was already refused in read-only mode by the guard in
    `ensure_actor_generation_current`, so there was **no** mode bypass to fix.
    What it did escape was the per-connection ordering barrier: classified as a
    read, a lease claim could overtake a write still parked on the readiness
    gate.

  Both are now gated and ordered as the writes they are. Plain `collab_recv`
  remains a read; only the write-triggering argument is refused, and refused
  explicitly rather than silently downgraded.
- **Overflowing the write backlog no longer breaks write ordering.** When more
  than 64 writes were queued on one connection the overflowing write was
  rejected, but writes arriving behind it still ran — so a `delete_drawer` could
  land without the `add_drawer` it was meant to follow, the exact inversion the
  ordering barrier exists to prevent. A rejection now blocks that connection's
  later writes until the backlog drains, making the documented guarantee literal:
  no mutation executes after a mutation that was refused. Reads are never
  refused by this rule and keep being answered throughout. The two refusals
  carry distinct messages so a client can tell which write broke its sequence.
- **A `collab_wait_my_turn` long poll no longer freezes the whole daemon.**
  The tool polls for up to 60 seconds, and it did so with `std::thread::sleep`
  inside the synchronous dispatch path — which, as the daemon's own design notes
  state, "stalls this thread, and with it every connection, for its duration."
  One agent waiting its turn therefore blocked every other connected client for
  up to a minute, violating the "dispatch is short" assumption the daemon's
  lock-free single-owner model is built on. The generation claim and each
  snapshot read remain short synchronous steps, but the wait between them is now
  asynchronous and yields the thread, so unrelated requests are served while an
  agent waits. Timing out is measured from when the request arrived, so queueing
  no longer extends the client's requested timeout.

## [0.5.0] - 2026-07-07

### Added

- **Memory lifecycle management.** Added `ironmem memory gc` with dry-run and
  apply modes for pruning stale operational/collab drawers while preserving
  referenced plan/task artifacts. The retention policy deletes old unreferenced
  operational drawers conservatively and reports planned actions as JSON for
  automation.
- **Mutable current-context drawers.** `add_drawer` now accepts a
  `logical_key`, allowing agents to overwrite durable "current context" notes
  instead of accumulating stale copies forever.
- **Shared memory protocol guidance.** Updated Codex, Claude, README, and
  project-agent docs so both harnesses proactively use ironmem for prior-work
  recall and write back durable summaries in the right memory surface.
- **`/ultrareview-local` hardened for bug-catching.** The orchestrator now
  captures the full diff text up front (including untracked files via
  `git add -N` in local mode), greps diff *content* — not just filenames — for
  conditional-agent triggers, and adds two new conditional lenses: a
  concurrency reviewer (races, TOCTOU, non-atomic read-modify-write,
  non-idempotent retries) and a performance reviewer (N+1, unbounded queries).
  Every agent brief now carries a shared output contract requiring a concrete
  failure scenario for CRITICAL/HIGH findings and a >80% confidence floor, plus
  a blast-radius requirement (verify callers of changed public symbols, with
  ironmem symbol-graph tools when available). A new adversarial verification
  phase (5.5) dispatches parallel verifiers that try to refute each
  CRITICAL/HIGH before it can drive the verdict; refuted findings are reported,
  not silently dropped. PR-mode validation now refuses to run tests when the
  working tree isn't at the PR head. Core agents gained matching modes:
  `code-reviewer` and `architect` get explicit diff-review modes (bug hunting
  instead of plan alignment / system design; `architect` gains read-only Bash
  so it can compute the diff), and `security-reviewer` gets multi-ecosystem
  scanners (`cargo audit`, `pip-audit`, `bandit`, `govulncheck`, `gitleaks`)
  and an explicit read-only rule under review commands.
- **Install script now bundles the full `/collab` review surface.**
  `scripts/install-ironmem.sh` installs `/ultrareview-local` (previously only a
  preflight warning pointed at a separate plugin) plus its three core review
  agents (`security-reviewer`, `architect`, `doc-reviewer`) alongside the
  existing `code-reviewer`. It also installs the eight `collab-turn-*.md`
  worker prompt templates to `~/.claude/prompts/`, and `/collab` now resolves
  templates repo-relative first with a fallback to that installed copy — so
  `/collab` can run against repos other than an ironrace-memory checkout. The
  `/ultrareview-local` preflight warning is removed as obsolete.

### Fixed

- **Linux CI runner stability.** GitHub Actions Linux jobs now pin
  `ubuntu-24.04` instead of the moving `ubuntu-latest` alias, and Linux-only
  steps key off `runner.os`.
- **Prompt-hook test flake.** Prompt-hook tests that depend on environment
  tunables now serialize those tunables before asserting deterministic recall
  output, fixing the intermittent Linux failure seen before this release.
- **`/collab` final review no longer re-runs the full gate suite after a
  successful push.** `CodeReviewFinalPending` now performs a cheap
  pushed-head proof (clean worktree, `HEAD == last_head_sha`, and local HEAD
  equal to upstream/origin) and uses the successful `review_local` push as gate
  evidence for that exact commit. If proof fails, the worker blocks for
  branch-drift triage instead of burning another full lint/typecheck/test/build
  cycle.
- **`/collab start` no longer records `main`/`master`/`trunk` as the
  session's branch.** The `branch` field is fixed at `collab_start` time
  with no update API. Previously, if `start` ran from the default branch
  (or a detached HEAD) — e.g. the user branches off manually right after
  starting the session — every later turn that trusts
  `collab_status.branch`, including Codex's pre-send harness
  (`git checkout <branch>; git reset --hard <last_head_sha>`), would check
  out and hard-reset local `main` to the session head, and the next push
  would land straight on `main`, bypassing PR review entirely. This is
  exactly what happened in a live session: Codex's global review turn pushed
  an unreviewed 10-commit security-hardening branch directly to `origin/main`
  with no PR. `start` now checks the current branch first: if it's already
  something other than `main`/`master`/`trunk` (e.g. from `using-git-worktrees`,
  or the user branched manually), it's used as-is — no redundant branch or
  worktree. Otherwise, `start` derives a `collab/<task-slug>` branch name
  (deduplicated against existing local/remote refs) and creates it inside a
  new **isolated git worktree** (same directory-selection convention as the
  `using-git-worktrees` skill: `.worktrees/` preferred, `CLAUDE.md`
  preference, else default — never an interactive ask), so the session's
  git operations can never collide with whatever the user's own terminal has
  checked out. The session's lifecycle ends at `CodingComplete`, before a
  human merges the PR, so collab can't observe the merge and never cleans
  the worktree up automatically; the terminal-phase report to the user now
  names the worktree path and points at the `engineering:git-worktree-manager`
  skill's `worktree_cleanup.py` (or `git worktree remove <path>`) as the
  manual follow-up once the PR merges. Fixed in lockstep across
  `docs/COLLAB.md`, `.claude-plugin/commands/collab.md`, and
  `.codex-plugin/prompts/collab.md`.

## [0.4.0] - 2026-06-22

### Changed

- Collab planning now skips the extra post-review planning loop: Claude merges
  the two blind drafts, Codex gets exactly one plan-review pass, then Claude
  asks for human approval only on the final Superpowers task plan. The
  PlanLocked bridge now parses that approved plan mechanically into `task_list`
  entries, and every task must be timeboxed to 20 minutes or less.
- **`ironrace-rerank` 0.3.4 → 0.4.0 (breaking, workspace-internal):**
  `LlmClient::call` now returns `Result<LlmResponse>` instead of
  `Result<String>`. `LlmResponse` carries the assistant `text` plus token
  `usage`, `cost_usd`, `model`, an `estimated` flag, and `prompt_chars`. New
  public types: `Usage`, `LlmResponse`, `RerankScoreResult`, `RerankScoreError`;
  `RerankerScorer::score_pairs` now returns `RerankScoreResult`. Both backends
  (`ClaudeCliClient`, `AnthropicApiClient`) parse real token counts (the CLI
  falls back to a chars/4 estimate, flagged `estimated`).
- CI now keeps `ironrace.dev` and the README in sync when user-facing features
  land, via a drift guard (issue #160).

### Added

- **`ironmem doctor` setup diagnostics (issue #142):** a new diagnose-only CLI
  command that validates the local install in one shot. It reports binary
  version, database path + schema/migration status, embedding-model cache
  status, MCP access mode, warmup readiness, and which harnesses (Claude Code
  via `~/.claude.json`, Codex via `$CODEX_HOME/config.toml`) have the `ironmem`
  MCP server registered — without requiring either to be installed. Each line is
  `[ OK ]`/`[INFO]`/`[WARN]`/`[FAIL]`; the command distinguishes blocking errors
  from warnings and exits non-zero **only** on a blocking setup failure.
  Supports `--json` for toolable output and never modifies user config. New
  public APIs: `ironmem::doctor` module, `Database::schema_version()` +
  `db::schema::LATEST_SCHEMA_VERSION`, and `ironrace_embed::embedder::{model_status, ModelStatus}`.
- **UserPromptSubmit FTS-injection hook (Claude Code):** a new `user-prompt-submit`
  hook runs an FTS/BM25-only drawer search on **every** prompt and injects up to 3
  sanitized one-line untrusted-memory excerpts via
  `HookResponse.hookSpecificOutput.additionalContext`, under a hard wall-clock
  `IRONMEM_PROMPT_HOOK_BUDGET_MS` budget (default 150 ms, capped 1000). The embedder
  is **never** loaded (no `App` construction); on overrun, lock contention,
  missing/empty prompt, or no qualifying hit it emits nothing and exits 0
  (fail-closed). Claude-Code-only — Codex registers no UserPromptSubmit hook and
  restricted mode injects nothing. Four new tunables: `IRONMEM_PROMPT_HOOK_BUDGET_MS`,
  `IRONMEM_PROMPT_HOOK_MAX_HITS` (default 3, clamped 1–3),
  `IRONMEM_PROMPT_HOOK_MIN_SCORE` (default 0.0), and
  `IRONMEM_PROMPT_HOOK_SUMMARY_MAX_BYTES` (default 120). New public DB API
  `Database::open_with_busy_timeout` opens an existing DB with a caller-bounded
  busy timeout and no migration for this latency-critical path.
- **SessionStart `additionalContext` injection (Claude Code):** the `session-start`
  hook now emits a compact memory-status block via
  `HookResponse.hookSpecificOutput.additionalContext` — drawer/wing/room counts
  (top-N by count), the active collab session + phase (read from the DB), a
  last-diary pointer (date + short id only, never the body), and
  `MEMORY_PROTOCOL` — so the model starts each session aware of memory instead of
  relying on a `status` call. Claude-Code-only; under `--harness codex` the field
  is omitted (silent degrade). New public type `HookSpecificOutput` and a new
  optional `HookResponse.hook_specific_output` field (omitted from JSON when
  absent, so existing hook output is unchanged). The block is capped (~400 tokens)
  with `MEMORY_PROTOCOL` given a reserved budget so it is always present.
- `ironmem report [--task <tag>] [--since <date>] [--json]` — renders METRICS_SPEC §10 (tokens-to-done by task/phase, measured-vs-estimated split, iteration counts/outcome, merged-only headline) with §7-derived cost; baseline-recording gate for Phase 6 (§11.5). The `status` MCP tool gains a one-line metrics summary.
- `ironmem` now records a `token_usage` row per real LLM call at the
  preference-extraction (`source = "pref_extract"`) and LLM-rerank
  (`source = "llm_rerank"`) call sites, via
  `db::metrics::new_token_usage_from_llm`. Usage is preserved even when a
  rerank answer fails to parse. Inserts are non-fatal — a recording failure
  logs a warning and never breaks `add_drawer`/`search`. Context columns
  (session/collab/phase/task) are intentionally left `None` pending a later
  attribution pass.
- **Local symbol/import graph index for code-aware retrieval (issue #148, PR #168):**
  a SQLite-backed graph (migration 012: `code_index_files`, `code_symbols`,
  `code_imports`, `code_symbol_edges`) over a git worktree. A regex/heuristic v0
  parser extracts Rust (`use/mod/fn/struct/enum/trait/impl/const/static/type/macro_rules!`)
  and Python (`import`, `from..import`, `def`/`async def`, `class`) declarations,
  each carrying `language`, `kind`, span, and `confidence`. The indexer is
  incremental (content-hash: new/changed/`--force` → reparse; unchanged → skip;
  absent → purge), fully offline, and persists only bounded declaration metadata
  (signatures/imports truncated to `MAX_SNIPPET_LEN`, never full source). New CLI
  `ironmem symbols index|lookup|imports|neighbors` and four MCP tools
  (`symbol_graph_index` write-gated; `symbol_lookup`/`symbol_imports`/`symbol_neighbors`
  read-mode), with path-safety hardening (out-of-repo/traversal rejected,
  repo-relative forward-slash paths, generic client-facing FS/git errors).
- **Local read-only dashboard (issue #149):** `ironmem dashboard` serves a local
  web view of memory drawers, code maps, and context-savings — with embed-model
  warming status, per-row code-map freshness badges, and per-section CLI
  remediation hints.
- **One-command Claude and Codex launchers (issue #143):** `ironmem claude` /
  `ironmem codex` subcommands that canonicalize the repo, idempotently register
  the `ironmem` MCP server for the target harness, warm the embedder, and launch
  the CLI.
- **Launcher context pre-injection (issue #147):** launcher-managed sessions get a
  compact memory/code-map context pack injected up front, behind a disclaimer
  header, with untrusted pack text sanitized (control-char/newline stripping,
  code-fence neutralization) and a context-truncation warning.
- **Task context packs (issue #144):** `ironmem` assembles per-task context packs
  backed by memory drawers and lazy code maps.
- **Product-facing exploration-savings summary (issue #145):** `ironmem report`
  gains a product-facing exploration value summary, with honest one-sided-sample
  handling.
- **Documentation:** benchmark methodology + first context-savings baseline
  (issue #146); using ironmem with any MCP client — Cursor, Cline, Windsurf
  (issue #159).

### Performance

- **Shrinkage rerank compile-once + lowercase hoisting** (`search/rerank.rs`):
  each query token's word-boundary matcher is now compiled exactly once and
  reused for both the IDF df-count and per-candidate scoring (previously
  recompiled per token in `idf_filter` *and* rebuilt in `shrinkage_rerank`),
  and each candidate document is lowercased once up front instead of
  token×candidate times. Quoted-phrase lowercasing is hoisted out of the
  per-candidate loop. Measured on a synthetic 200-candidate set (500 iters):
  release median **1035µs → 582µs (−44%)**, debug median
  **14302µs → 8532µs (−40%)**. Behavior unchanged — all existing search
  tests stay green. Closes the in-code `TODO(perf)`. (#85)

## [0.3.4] - 2026-06-04

### Changed

- Codex `/collab` now runs `/pr-review-toolkit:review-pr` during the
  `CodeReviewFixGlobalPending` / `review_fix_global` turn as the final
  Codex review pass before Claude's `/ultrareview-local` audit. The
  installer now bundles `pr-review-toolkit` as a Codex-only skill
  dependency for fresh `/collab` installs.

### Fixed

- docs(collab): document `CodeImplementPending+codex` batch dispatch with
  `model_reasoning_effort=xhigh` and the working `codex exec -c` override
  form.
- Fixed invalid YAML in `.github/workflows/ci.yml` caused by partially
  quoted absolute-path cargo commands, which made CI runs fail before
  scheduling any jobs.

## [0.3.3] - 2026-05-28

### Added

- New `collab_set_implementer` MCP tool lets an existing collab session
  reassign the v3 batch implementer during planning or active
  `CodeImplementPending`. When reassigned during `CodeImplementPending`,
  the server also moves `current_owner` to the selected implementer so
  `/collab join --implementer=<claude|codex> <session_id>` can hand off
  an in-progress batch cleanly.

### Changed

- Claude and Codex `/collab join` prompts now accept
  `--implementer=claude|codex`, resume from the newest ironmem
  `collab-checkpoints` entry, inspect git/code state, and scan the plan
  before continuing already-started implementation work.
- `/collab review` shortcut prompts now recover branch context from
  ironmem checkpoints and referenced writing-plans docs when available,
  then scan the code/diff before Codex performs the global review.

## [0.3.2] - 2026-05-28

### Changed

- Collab v3 implementation prompts now require durable ironmem
  `collab-checkpoints` entries during `CodeImplementPending`, letting a
  fresh Claude or Codex session resume from the last task boundary after
  token exhaustion or another mid-batch stop.
- Claude and Codex `/collab` prompt surfaces now search the checkpoint
  room before implementation work and resume from `next_task_id`, a
  started task, or `batch_complete` instead of depending on transcript
  context.

## [0.3.1] - 2026-05-28

### Added

- `scripts/install-ironmem.sh` now installs the four `/collab` dependencies
  fresh users were previously missing: the `/collab` command file
  (`~/.claude/commands/collab.md`), the Codex `/collab` and
  `collab-batch-impl` prompts (`~/.codex/prompts/`), the `ironmem` MCP
  server registration in `~/.claude.json` (via `jq`) and
  `~/.codex/config.toml` (appended block), and a preflight warning when
  `~/.claude/commands/ultrareview-local.md` is absent (it is not bundled
  with ironmem but is invoked by `/collab`'s `CodeReviewLocalPending`
  phase).
- New install flags: `--skip-wiring` and `--force-wiring`. `--skip-skills`
  / `--force-skills` now also cover the new command and prompt installs.

### Notes

- Hooks remain unmanaged by `install-ironmem.sh`: the bundled
  `.claude-plugin/hooks/ironmem-hook.sh` requires a plugin-tree layout
  this script does not produce, and the binary-direct hook entries in
  `~/.claude/settings.json` (calling `ironmem hook …` directly) are the
  supported wiring. `/collab` itself does not depend on the diary /
  auto-mining hooks.

## [0.3.0] - 2026-05-27

### Changed

- **Collab v1 planning gates reworked (prompt-layer only; no Rust /
  state-machine change).** Blind `draft` now sends autonomously — Codex
  starts grinding immediately on the owner-flip instead of waiting on a
  user think-time gate. The first `canonical` synthesis at
  `PlanSynthesisPending` with `review_round == 0` is now the user gate
  (Plan Mode + approval), since it is the first artifact that combines
  both drafts. Revision-round canonicals (`review_round >= 1`,
  re-entered on `request_changes`) run autonomously; the user's next
  gate is `final`. The v1 `final` gate and the v3 `final_review` PR
  gate are unchanged. Gating is prompt-enforced via the existing
  `review_round` field on `CollabSession` — server semantics are
  untouched.

- **Adjacent doc cleanups folded into the same change:** moved the
  72-line timing-instrumentation block from the runtime command file
  to the spec (inverts cross-reference; trims invocation tokens);
  rewrote four sections in `docs/COLLAB.md` still describing the old
  two-terminal model (§ Autonomous Planning Loop, § Prompt Templates,
  § Worked Example, top-of-doc bullets + Runtime Model ASCII);
  demoted § "Codex handoff via MCP" into a Fallback subsection merged
  under § Background `codex exec` dispatch; fixed stale
  `mcp__codex__codex` primary-dispatch references; recorded the
  `/ultrareview-local` anti-removal decision as `kept` under the
  existing overlap-audit clause.

### Added

- **ProvBench Plan A.2 — Python post-commit classification pipeline
  (2026-05-19, SPEC §11 row 2026-05-19).** Full per-commit Python
  classification replaces the Plan A.1 short-circuit that routed every
  changed Python file directly to `NeedsRevalidation`. Key changes:

  - **`is_python_path` short-circuit removed.** The Plan A.1 guard that
    bypassed per-fact matching for all Python-path facts is gone. Python
    facts now flow through the full replay loop.

  - **`classify_python_against_commit` dispatch.** `replay::classify_commit`
    detects `PostAst::Python(_)` and routes to a dedicated Python
    classification function rather than the Rust path.

  - **`matching_post_fact_python` — 5-arm matcher:**
    - `FunctionSignature` — body-hash compare + cross-file move via
      `lookup_python` 4-variant fallback.
    - `Field` — exact `qualified_path` lookup; absent → `NeedsRevalidation`.
    - `PublicSymbol` — `CommitSymbolIndex::lookup_python` with
      single-underscore-leaf filter (`_foo` does NOT match a public `foo`).
    - `TestAssertion` — ordinal end-to-end via `push_test_assertion_facts`;
      same ordinal pairing semantics as the Rust path.
    - `DocClaim` — stub, returns `None` (Python DocClaim is v1.4+ work).

  - **`PublicSymbol` single-underscore-leaf filter.** Applied symmetrically
    in `CommitSymbolIndex` index building (Python entries) and in
    `matching_post_fact_python` matching.

  - **`lookup_python` 4-variant fallback routing.**
    `ExactAtOriginalPath` → `UniqueFallbackAtPath` → `AmbiguousFallback`
    → `Absent`. Unique-but-no-body-hash cases route to `NeedsRevalidation`
    (not `Stale_Symbol_Renamed`).

  - **`RenameCandidate::new_python`** uses `.` splitting for
    qualified-name decomposition (not Rust's `::` splitter).

  - **Flask H3 (R3 dominance) closeable at the labeler layer.** The v1.2b
    held-out findings' H3 finding is now closeable; held-out re-run to
    confirm is the follow-up PR.

## [0.2.1] - 2026-05-17

### Changed

- **Collab v3 phase reorder — Codex global review precedes Claude local
  audit (2026-05-17, PR #56).** Forward-only protocol change.
  New phase sequence: `CodeImplementPending` →
  `CodeReviewFixGlobalPending` (Codex; reviews the raw post-implementation
  diff with no Claude pre-clean) → `CodeReviewLocalPending` (Claude;
  audits Codex's commits via `/ultrareview-local`, fixes
  CRITICAL/HIGH/MEDIUM inline) → `CodeReviewFinalPending` (Claude; PR
  creation) → `CodingComplete`. Wire-observable through
  `collab_status.phase` transitions.
  (A) State-machine match arms rewired in
  `crates/ironmem/src/collab/state_machine/mod.rs`; topic-to-event
  names unchanged. Owners per phase unchanged; positions in sequence
  change.
  (B) Pre-send harness reset rules scoped by harness owner: Claude
  resets to `last_head_sha` before `review_local` (Codex's only push
  in v3); skips reset before `task_list`, `implementation_done`, and
  `final_review`. Codex keeps its receive-side reset before
  `review_fix_global` (syncs to whatever Claude pushed at
  `implementation_done`).
  (C) `/ultrareview-local` role shifts to audit-of-Codex; anti-removal
  guardrail updated. Severity threshold for inline fixes extended to
  CRITICAL/HIGH/MEDIUM (was CRITICAL/HIGH).
  (D) Codex prompt framing updated: Codex sees the raw post-implementation
  diff, no Claude pre-clean. The next-receiving-side gate after Codex's
  `review_fix_global` is `CodeReviewLocalPending`, not
  `CodeReviewFinalPending`.
  (E) Shortcut ancestry validation extended in
  `crates/ironmem/src/mcp/tools/collab_session.rs` to fire at both
  `(CodeReviewFixGlobalPending, CodeReviewFixGlobal)` AND
  `(CodeReviewLocalPending, ReviewLocal)` when `task_list.is_none()`.
  New test `test_shortcut_review_local_ancestry_enforced` enforces
  branch-drift rejection.
  (F) **Deployment requirement** — operationally explicit: pause / avoid
  starting new coding-phase collab sessions while existing
  coding-active sessions are drained or aborted before rollout. No
  protocol-version migration; sessions surviving deploy follow new
  semantics from their stored phase forward.

- **Collab protocol — docs/prompts alignment with server enforcement
  (2026-05-16, PR #55).** Three doc/prompt-only changes; no Rust source touched
  (server behavior unchanged):
  (A) `docs/COLLAB.md`, `.claude-plugin/commands/collab.md`, and
  `.codex-plugin/prompts/collab.md` now name the
  `MAX_REVIEW_ROUNDS = 2` cap explicitly and cite
  `crates/ironmem/src/collab/state_machine/mod.rs:28` — Codex gets at
  most two v1 plan-review rounds, then the server force-finalizes to
  `PlanClaudeFinalizePending` regardless of verdict.
  (B) Timing-event names are now stable base identifiers with phase +
  round detail in structured `phase=<phase> round=<N>` key=value
  fields. `t4_phase_advanced_to_<phase>` is renamed to
  `t4_phase_advanced` (phase moves into `phase=`). Old suffix-shaped
  names (`<event>_round<N>`, `<event>_to_<phase>`) are documented as
  legacy artifacts and must not be emitted by current dispatchers;
  historical logs are not rewritten. Consumers of
  `/tmp/collab-eval-${session_id}.log` parsing on event-name suffix
  must switch to parsing the structured key=value fields.
  (C) Claude's dispatcher polling loop documents a bounded backoff
  curve for Codex-owned background phases — 10s default → 20s after
  60s of no progress → 30s after 300s (cap), reset on phase advance /
  new stdout / bg process exit / bg process error or signal. 600s
  hang detection unchanged. Scope: Codex bg phases only; does NOT
  affect Plan Mode idle gaps.
  Also documents two anti-removal guardrails:
  `/ultrareview-local`'s code-quality lens requires a written overlap
  audit before removal; SDD reviewer model-pinning recommendations
  belong in the SDD skill itself once pinning support exists, not in
  the collab protocol spec.

### Added

- **ProvBench §9.4 held-out evaluation — Round 1 (serde-rs/serde @
  T₀ `65e1a507`, v1.0.130).** First held-out evaluation of phase1
  v1.1 against a repo the rules were never tuned on (SPEC §13.2
  pre-registered, leakage-clean). Result: **FAIL §8 #3** — valid
  retention WLB 0.9062 < 0.95 required; pilot was 0.9716 (−6.5pp
  drop). §8 #4 latency p50 = 14 ms (PASS) and §8 #5 stale recall
  WLB = 0.9391 (PASS) generalize cleanly. Per-rule confusion
  attributes the §8 #3 miss to R4 (`span_hash_changed` line-presence
  probe): held-out false-Stale on GT=Valid is 162 vs pilot 17 (10×
  pilot rate). Per SPEC §10 no in-round retuning; SPEC §11 row
  records the FAIL. A future v1.2 with retuned R4 would re-run the
  leakage clock against pallets/flask (Round 2; pre-registered).
  Findings:
  `benchmarks/provbench/results/serde-heldout-2026-05-15-findings.md`.
- **ProvBench v1.2a — R4 Field-kind guard relaxation (ripgrep pilot,
  2026-05-15).** Phase1 `rule_set_version v1.2` (phase1 git SHA
  `97cef97`): R4 `span_hash_changed` `MIN_PROBE_NONWS_LEN` length
  floor dropped for `kind = "Field"` (single match arm relaxed in
  `phase1/src/rules/r4_span_hash_changed.rs`; all other kinds
  unchanged). Re-run on the ripgrep Phase 0c canary subset clears
  v1.1's pilot SPEC §8 thresholds verbatim (WLB valid 0.9729, p50
  2 ms, WLB stale 0.9537) with three v1.2a acceptance gates also
  cleared: §8 verbatim, no regression vs v1.1, Field false-Valid
  count `0` ≤ v1.1 + 20 slack. §10 admission consumed on ripgrep;
  no held-out evidence produced this round. Findings:
  `benchmarks/provbench/results/ripgrep-pilot-2026-05-15-v1.2a-findings.md`.
- **ProvBench v1.2b — Python labeler bring-up (Plan A, PR #50;
  merged at `c623298`).** Workspace-excluded `provbench-labeler`
  extended to label Python repos via `tree-sitter-python 0.25`
  (SPEC §13.1 pin). Pure-Rust extension; `tree-sitter` scope walker
  + lexical import graph (`resolve::python::PythonResolver`) — no
  Python runtime in ironmem. Same fact schema as Rust path
  (FunctionSignature, Field, PublicSymbol, TestAssertion;
  `DocClaim` for Python is a documented stub). Rust ripgrep canary
  byte-identical pre/post (SHA `d8de2d2a…` stripped of
  `labeler_git_sha`). Determinism enforced by new
  `tests/determinism_python.rs` (fixture, default-run) and
  `tests/determinism_flask.rs` (`#[ignore]`, full pallets/flask at
  T₀). Spot-check material (n=200, seed `0xC0DEBABEDEADBEEF`) at
  `benchmarks/provbench/results/python-labeler-2026-05-15-spotcheck.csv`.
- **ProvBench v1.2b — Python replay short-circuit fix (Plan A.1,
  PR #52; merged at `800d108`).** Plan A's Task 12 routed Python
  `Fact::FunctionSignature` through `push_observed_facts`
  (defaulting `function_signature_disambiguator: None`), then
  `replay/mod.rs` built `RustAst` for every fact-source path
  including `.py` files — `tree-sitter-rust` silently produced a
  garbled tree on Python, and `match_post.rs:60`'s `expect()` on
  the Rust-only disambiguator panicked during replay. Plan A's
  `#[ignore]` flask determinism test missed it (T₀-only, empty
  replay). Fix filters `post_asts` by `Language::for_path` (Rust
  paths only get `RustAst::parse`) and short-circuits non-byte-
  identical Python paths to `Label::NeedsRevalidation`. New
  `tests/python_replay_changed_file.rs` enforces the contract.
  Rust ripgrep canary remains byte-identical
  (`d8de2d2a…`).
- **ProvBench §9.4 held-out evaluation — Round 2 (pallets/flask @
  T₀ `2f0c62f5`, 2.0.0).** First Python held-out round. Labeler
  `800d108…` (Plan A.1) + phase1 `97cef97` (v1.2) on flask T₀
  with replay HEAD `9fcd34c9…` (T₀+401 first-parent commits).
  Stratified subset n=4,000 (vs serde's 12,820 — flask is fact-
  poor). Verdict **PASS-PASS-FAIL**: §8 #3 valid retention WLB
  `0.9981` (PASS; v1.2 R4 relaxation generalizes from pilot to
  Python — a stronger result than serde Round 1's FAIL); §8 #4
  latency p50 `0` ms (PASS vacuously — `wall_ms` not populated in
  predictions for this round; hygiene flag for v1.2c); §8 #5
  stale recall WLB `0.0` (FAIL — **structural**: Plan A.1 labeler
  emits 2,000 Valid + 2,000 NeedsRevalidation + 0 Stale_* ground
  truth on Python, so `stale_detection` recall collapses to 0/0
  by Wilson convention). The §8 #5 FAIL is uninformative about
  phase1's actual stale-detection ability on Python; v1.2c needs
  either labeler refinement (Stale_* emission on changed Python)
  or a corpus with pre-built Stale_* ground truth, or extending
  phase1 to emit a NeedsRevalidation decision. §10 attestation
  cleared 8/8. SPEC §11 row at SPEC.md:185. Findings:
  `benchmarks/provbench/results/flask-heldout-2026-05-15-findings.md`.
- **ProvBench v1.2b — SPEC §9.1 Python labeler spot-check PASS
  (PR #54; 2026-05-16).** First Python labeler-quality gate cleared
  at WLB 98.12% (200/200 agreements, same threshold as the Rust
  labeler's 2026-05-13 gate). New
  `benchmarks/provbench/autofilter_python.py` provides reusable
  labeler-independent triage for future Python rounds.

## [0.2.0] - 2026-05-14

### Added

- **provbench-phase1** (Phase 1): new workspace-excluded crate
  implementing the rules-based structural invalidator
  (`rule_set_version v1.0` → `v1.1`, frozen at phase1 git SHA
  `ccfc901be171`). 7-rule chain (`source_file_missing`,
  `blob_identical`, `symbol_missing`, `span_hash_changed`,
  `whitespace_or_comment_only`, `doc_claim`, `rename_candidate`),
  deterministic single-repo HEAD-only replay, per-rule confusion +
  audit trail in `rule_traces.jsonl`. Pilot v1.1 clears SPEC §8 #3 /
  #4 / #5 on the ripgrep Phase 0c canary (n=4,387; WLB valid 0.9716,
  p50 2 ms, WLB stale 0.9537).
- **provbench-scoring**: shared SPEC §7 math crate (Wilson intervals,
  three-way confusion, F1, Cohen κ bootstrap) split out of baseline
  so phase1 and baseline both consume the same scorer. `compare`
  subcommand produces side-by-side `metrics.json` with deltas.
- **provbench-baseline** (Phase 0c): new workspace-excluded crate
  implementing the LLM-as-invalidator baseline against
  `claude-sonnet-4-6` snapshot 2026-05-09 per SPEC §6.1. Three
  subcommands (`sample`, `run`, `score`). Operational $25 budget cap
  (preflight + live abort) under the spec's immutable $250 ceiling.
  Stratified sampler, atomic checkpointing, `--resume`, schema-derived
  preflight estimator, prompt caching at the static prefix,
  parse-error addendum retry, §7.1 three-way metrics + §9.2
  LLM-validator agreement with Wilson intervals + Cohen κ bootstrap.
- **provbench-labeler**: two new subcommands `emit-facts` and
  `emit-diffs` to produce the JSON artifacts consumed by the baseline
  runner.
- **provbench-labeler — `spotcheck --seed <u64>` (2026-05-12).** The
  stratified sampler now accepts an optional seed (decimal or `0x`-
  prefixed hex) so post-merge / anti-tuning validation runs can draw a
  fresh sample against a regenerated corpus. Omitting `--seed` uses
  the new `DEFAULT_SEED` public constant
  (`0xC0DEBABEDEADBEEF`, the historical value), preserving
  byte-identical replay for resuming an in-progress reviewer CSV. The
  CLI echoes the resolved seed and writes a `<out>.meta.json` sidecar
  recording `{corpus, seed, n, labeler_git_sha}` so the on-disk
  spot-check artifact is self-describing. The SPEC §9.1 acceptance
  gate must continue to use `DEFAULT_SEED`.
- `ironmem --version` and MCP `serverInfo.version` carry the
  git-describe suffix for in-development builds and drop it cleanly
  on a tagged commit.

### Changed

- **Breaking (wire):** MCP tool ids dropped the `ironmem_` prefix
  now that the server id itself is `ironmem`. For example,
  `ironmem_search` → `search`, `ironmem_collab_start` →
  `collab_start`. Clients invoking tools as `mcp__ironmem__ironmem_*`
  must update to `mcp__ironmem__*`.
- Renamed workspace crate `ironrace-memory` → `ironmem` and MCP
  server id → `ironmem`. The on-disk data directory
  `~/.ironrace-memory/` is preserved for user-data backcompat.
- `AgreementReport`'s `per_class` + `per_stale_subtype` moved
  `HashMap` → `BTreeMap` so byte-stable JSON serialization is
  structural, not platform-luck.
- `Database::migrate()` wraps the version-gated section in
  `BEGIN IMMEDIATE` so concurrent openers can't race
  `ALTER TABLE ADD COLUMN`.
- CI: macOS rustup-init shim workaround pinned via absolute-path
  cargo invocation; deterministic across all runner images.
- **ProvBench labeler — Phase 0b hardening pass 3 (2026-05-12).**
  Four labeling-correctness clusters fixed; SPEC v1 is unchanged:
  (A) visibility narrowing (`pub(crate)` / `pub(super)` / `pub(in path)` /
  private) is now classified as `StaleSourceChanged` per SPEC §5 rule
  ordering rather than `NeedsRevalidation`;
  (B) replay symbol resolution is commit-tree-local — `CommitSymbolIndex`
  built via tree-sitter per commit, eliminating the runtime RA dependency
  (RA tooling pin and `tests/replay_ra.rs` retained for future cross-crate
  / macro-expanded work);
  (C) rename detection requires a typed `RenameCandidate` with matching
  `kind` + `container` and a T₀-presence check to prevent false positives
  from pre-existing same-named symbols;
  (D) doc-claim matching is relocation-tolerant — post-state lookup uses
  `qualified_name` rather than byte-offset hash so claims that move lines
  are still matched correctly.
- **ProvBench labeler — Phase 0b hardening pass 2 (2026-05-09).**
  Deterministic `fact_id`s via pure-string path normalization (no
  `pwd`-sensitive canonicalization), fail-closed behavior on
  rust-analyzer indexing timeout, explicit invalid-UTF-8 error in the
  doc-claim extractor (no more silent zero-fact corpus on a corrupted
  README), structured CSV via the `csv` crate for the spot-check sample,
  and pinned `linux-x86_64` tooling hashes for the `ubuntu-latest` GitHub
  runner so CI matches the canonical `aarch64-darwin` freeze
  environment.

### Fixed

- **ProvBench labeler — Phase 0b hardening pass 5 (2026-05-13).**
  Three structural fixes addressing the post-pass-4 spot-check
  findings (`benchmarks/provbench/spotcheck/2026-05-13-post-pass4-findings.md`):
  (1) `FunctionSignature` post-commit pairing now uses a private
  replay-time disambiguator keyed on `(qualified_name,
  cfg_attribute_set, impl_receiver_type)` with a zero-based ordinal
  tiebreaker, mirroring pass-4's `TestAssertion` ordinal fix. When a
  T₀ fact's specific cfg/impl variant is deleted at a later commit
  while same-qualified-name survivors exist in other variants, the
  row routes to `NeedsRevalidation` (gray area for LLM follow-up)
  instead of mis-pairing against a survivor's span/hash and emitting
  `StaleSourceChanged`. ~9 sample rows fix.
  (2) `PublicSymbol` bare `pub use` re-exports (including
  `pub use … Original as Alias`) now preserve public-surface
  continuity → `Valid`, even when the post declaration span hashes
  differently from a T₀ definition span. Restricted-visibility uses
  (`pub(crate) use`, `pub(super) use`, `pub(in …) use`) remain
  narrowed → `StaleSourceChanged` via the pass-3 visibility-narrowing
  path. Glob re-exports (`pub use path::*;`) remain out of scope.
  ~2 sample rows fix.
  (3) `Fact::Field` post-commit matching now consults a private
  file-local `same_file_leaf_elsewhere` helper. When the T₀ field's
  exact `qualified_path` no longer resolves but the same leaf name
  appears in another struct or enum-variant in the same file, the
  row routes to `NeedsRevalidation` (file-local restructure gray
  area). Cross-file field-leaf tracking is intentionally not
  extended into `CommitSymbolIndex`. ~3 sample rows fix.
  The `Fact` enum, JSONL schema, and `fact_id` format are all
  byte-stable across this pass. `sample-eaf82d2.csv` remains the
  diagnostic ground-truth for the pass-4 gate FAIL; SPEC §9.1
  acceptance requires a freshly regenerated corpus + new-seed sample
  post-merge.

- **ProvBench labeler — Phase 0b hardening pass 4 (2026-05-13).**
  Two structural fixes addressing the post-pass-3 spot-check findings
  (`benchmarks/provbench/spotcheck/2026-05-12-post-pass3-findings.md`):
  (1) `TestAssertion` post-commit pairing was matching by `test_fn`
  alone via `find_map`, returning the first assertion in the
  post-commit test fn for every T₀ fact in that fn. Non-first
  assertions in a multi-assertion `#[test]` body silently routed to
  `StaleSourceChanged` even in byte-identical files. Pairing now uses
  `(test_fn, zero-based ordinal)` via a private replay-time
  disambiguator on `ObservedFact`; the `Fact` enum, JSONL schema, and
  `fact_id` format are byte-stable. Blast radius across the ripgrep
  pilot corpus before this fix: 80.7% of `TestAssertion` fact_ids
  (667/827) were subject to misclassification.
  (2) Added a SPEC §5 byte-identical-file structural guardrail in
  `Replay::run_inner` step 3: when a fact's source path is
  byte-identical between T₀ and `commit_sha`, every fact at that path
  classifies `Valid` without invoking per-fact matching, symbol
  resolution, rename detection, or whitespace/comment diffing.
  Defense-in-depth: catches per-fact-matcher ambiguity for all five
  fact kinds (including `DocClaim` on byte-identical markdown), and
  structurally covers the lone `FunctionSignature::is_hidden` outlier
  from the pre-merge sample without chasing its per-fact root cause.
  `sample-e96c9fe.csv` was drawn against the buggy corpus and is
  diagnostic-only; the SPEC §9.1 acceptance gate must be re-run on a
  freshly regenerated corpus drawn with a NEW seed.

## [0.1.0] - 2026-04-15

### Added

- MCP server (`ironmem serve`) with JSON-RPC 2.0 over stdio
- Semantic search via HNSW index (all-MiniLM-L6-v2 ONNX embeddings, 384-dim)
- Knowledge graph with temporal triples — add, query, invalidate, timeline
- Memory graph traversal — BFS, tunnel detection, graph stats
- Diary read/write with wing-scoped entries
- Drawer CRUD — add, delete, list wings/rooms, full taxonomy
- Incremental workspace mining (`ironmem mine`) with SHA-256 manifest cache
- ChromaDB/mempalace migration (`ironmem migrate --from <path>`)
- Auto-bootstrap on first `serve` or `hook` — migrate-or-init + initial mine; disable with `IRONMEM_AUTO_BOOTSTRAP=0`
- `IRONMEM_WORKSPACE_ROOT` to pin the auto-mine target without passing it on the command line
- `IRONMEM_MIGRATE_FROM` to point migration at a custom ChromaDB store path
- `IRONMEM_DB_PATH`, `IRONMEM_MODEL_DIR`, `IRONMEM_MCP_MODE` for runtime config overrides
- Hook support for Claude Code and Codex: `session-start`, `stop`, `precompact`
- Three MCP access modes: `trusted`, `read-only`, `restricted`
- Input sanitization and content length limits on all write paths
- WAL audit log with automatic 30-day pruning
- SHA-256 checksum verification on model download
- Plugin packaging for Claude Code (`.claude-plugin/`)
- Plugin packaging for Codex (`.codex-plugin/`)
- Memory protocol guidance returned from `ironmem_status` and surfaced in plugin `defaultPrompt`
- Non-blocking startup: DB opens in Phase 1 (<50 ms); ONNX model loads in a background thread with `warming_up` status flag
- Embedder hot-swap on first tool call after background init completes
- `IRONMEM_EMBED_MODE=noop` for smoke tests and CI without the ONNX model
- `IRONMEM_DISABLE_MIGRATION=1` to skip first-run mempalace migration
- Stale `bootstrap.lock` auto-recovery on startup
- MCP smoke test script (`scripts/mcp_smoke_test.py`)
- Tag-triggered release workflow with macOS and Linux binary archives
- Integration tests: MCP protocol contract, plugin metadata validation, mining end-to-end, bootstrap races, migration corruption/idempotency

### Changed

- Search overfetch increased from 3x to 5x (minimum 30 candidates)
- Mining skips hidden files and directories by default; set `IRONMEM_MINE_HIDDEN=1` to index dot-paths
- Bootstrap no longer infers workspace from `cwd`; explicit roots required for auto-mining
- `serve` fails closed on bootstrap errors instead of starting with partial initialization
- Re-mining replaces a file's drawers transactionally after embeddings are computed
- Migration from ChromaDB imports drawers and knowledge-graph data transactionally
- Hook session summaries land in the same diary stream as normal diary writes

### Fixed

- Sanitized `cwd` and `transcript_path` values before hook diary persistence
- Rejected system directory prefixes for mining and migration inputs
- Removed `.env` from the mining allowlist
- Added bounded SQLite busy retries during startup schema work
- Serialized env-var-mutating bootstrap tests to prevent race conditions

### Removed

- `properties` field from the `entities` table and `Entity` struct
