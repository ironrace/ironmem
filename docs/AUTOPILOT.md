# Autopilot

Autopilot is the only IronRace subsystem that can merge to `main`
unattended. This is the operator guide: which command to run, in what
order, and what a label authorizes. For the design rationale behind these
decisions, see
`docs/iron/specs/2026-08-21-autonomous-backlog-runner-design.md`; for the
implementation, see `crates/ironmem/src/autopilot/`.

## What Autopilot is

Each tick, the Lead dispatches a single IC (implementer) into its own git
worktree against the repo's approved gate command, and records the result.
By default (`max_dispatches_per_tick = 1`) that is **one issue per tick
across every configured repo combined, not one per repo** — a five-repo Lead
still starts exactly one issue per tick unless an operator raises the limit.
Count issues, not model calls: the limit is applied as
`plan.dispatch.iter().take(max_dispatches_per_tick)`, and the single
`run_issue` it admits may spend several paid attempts inside that one tick.
The queue that slot is drawn from sorts on `resuming` first and `priority:*`
(highest first) second (`sort_candidates`), so a resumed in-flight issue
outranks every new candidate — but priority still orders the resumed issues
among themselves, not only the new work competing for the slot.
`ironmem autopilot advance` then finishes the job: it opens the pull
request the IC's push never does on its own, reviews the diff with a
fresh-context reviewer, and applies the merge decision that review
produces — merge, or hold the PR for a human.

## GitHub CLI timeouts

Autopilot gives each `GhCli` invocation 60 seconds, including output collection.
On timeout it kills the child and, on Unix, its process group. Check GitHub
before retrying a write because the server may already have accepted it.
On Unix, interrupting a CLI write with Ctrl-C, SIGTERM or SIGHUP also stops
the process group. This cannot undo a request that already reached GitHub.
A protection lookup timeout is an unreadable policy and can trigger a merge
hold. If the initial PR state or the issue labels needed for a hold cannot be
read, the pass fails before making claims about the PR or changing labels.

A timed-out label read leaves a successful gate read intact. `status --json`
exits 0 with `labels.read` set to `failed` and the timeout in `labels.error`.
There is no `--no-labels` flag. The full report stays available with a bounded wait.

## The two-command loop

Run these two commands, in this order:

```
ironmem autopilot lead --repo owner/repo=/path/to/checkout ...
ironmem autopilot advance --repo owner/repo=/path/to/checkout ...
```

`lead` reconciles in-flight work, un-blocks any `agent:blocked` issue that
has a newer human answer, supervises what is already running, dispatches
the next issue off the queue, and closes out any issue at its attempt cap
(a summary comment plus `agent:exhausted`). It starts work; it does not
finish it. An IC's
dispatch ends with a push to its branch and nothing else — no PR is opened,
no review runs, no merge decision is made.

`advance` is the other half of that same loop: it opens the pull request for
any issue whose dispatch succeeded, reviews it with the selected reviewer
(Muse by default, or `--reviewer codex`, `--reviewer claude` or `--reviewer codex-github`), and applies rung 5's
merge decision. Running `advance` before
`lead` has nothing new to advance; running `lead` without ever running
`advance` leaves every successful dispatch sitting as a pushed branch with
no open PR, forever.

`ironmem autopilot queue --repo owner/repo ...` is a free
preview: it shows what the Lead would dispatch next — the same ordering and
the same budget/concurrency/attempt-cap checks `lead` applies. Liveness may
finalize awaiting-quiet evidence; it buys no calls and changes no database state. Run it any time to see what a `lead` tick would do before
running one.

## Controller locks and local storage (upgrade requirement)

Before upgrading, move the repository (including its Git common directory)
and the ironmem database to a local disk. `lead`, `run`, `regate` and `clear-dispatch`
now refuse known remote filesystems: NFS, SMB/CIFS, 9p, Ceph and network FUSE
subtypes on Linux; non-local mounts (including macFUSE mounts) on macOS.
Linux also refuses FUSE when `/proc/self/mountinfo` cannot be read. Unknown
filesystem types are allowed on Linux; platforms other than Linux/macOS do
not currently detect remote storage. This is a host-local coordination check,
not a general storage certification. Advance also needs the issue lock for
review/merge and reports a lock failure rather than proceeding.

Each issue has a kernel `flock` under
`<git-common-dir>/ironmem/autopilot/locks/<issue-slug>-<hash>.lock`.
The Lead holds it through provisioning and dispatch; advance holds it through
review and merge; cleanup and `clear-dispatch` take it before changing state
or removing a worktree. A held lock makes the Lead leave the issue to its
owner, manual run and clear refuse, and advance skip the step or cleanup.
The refusal/report names the issue and lock path. A controller unlocks it as
soon as its step ends, so it is free at once even while that controller is
starting other processes; the kernel releases it when the holder exits or
crashes. **Never delete a lock file**, even if it looks idle: a controller
may already have opened its inode, and replacing it can allow two
controllers to hold different files for the same issue.

This excludes controllers using one clone on one host. It does not coordinate
two clones, older controllers, or hosts sharing a database. Without it,
state compare-and-set, leases and process evidence still fail closed on
uncertainty, but a controller suspended past its lease/launch window between
its last ownership check and spawn can still launch after takeover. Public
library callers of `run_issue` must hold the issue lock through provisioning
and the entire run, as the CLI does.

## Choose the implementation and review harnesses independently

See [review policy and evidence](#review-policy-and-evidence) for required credentials, tier selection and merge holds.

Claude remains the default implementation harness, and an omitted
implementation model still resolves to `claude-sonnet-5`:

```
ironmem autopilot run owner/repo 364 --title "..."
ironmem autopilot lead --repo owner/repo=/path
```

Codex is explicit, including its model:

```
ironmem autopilot run owner/repo 364 --title "..." --implementer codex --model <codex-model>
ironmem autopilot lead --repo owner/repo=/path --implementer codex --model <codex-model>
```

A Codex implementer runs unattended with `--dangerously-bypass-approvals-and-sandbox`
and `--dangerously-bypass-hook-trust`, the same trust model as the Claude
implementer's `--dangerously-skip-permissions`: it executes as the operator,
with the operator's environment, on a prompt built from the issue title and
body. Codex documents both flags for externally sandboxed automation, so run
the Lead inside such a sandbox whenever `agent:ready` issues can be written or
edited by anyone you would not hand a shell. The hook-trust bypass also means a
project hook committed by one dispatch runs at the start of every later
dispatch or resume on that branch. Only the separate Codex *reviewer* runs
`-s read-only`.

Muse Code is explicit too. Pass the model you want, for example
`muse-wonder-1.0`:

```
ironmem autopilot run owner/repo 364 --title "..." --implementer muse --model <muse-model>
ironmem autopilot lead --repo owner/repo=/path --implementer muse --model <muse-model>
```

A Muse implementer runs `muse exec` unattended with the same trust model as the
Codex and Claude implementers: as the operator, with the operator's
environment. Autopilot passes:

- `--approval-mode never`: every tool call runs without a prompt.
- `--disable-sandbox`: Muse's own sandbox is off deliberately. Measured on
  1.4.13, it did not keep writes inside the workspace and it broke SSH commit
  signing.
- `--trust-workspace`: loads the workspace's rules, hooks and skills and
  enables agent delegation, so repository content steers the agent and runs
  code unattended. Run the Lead in an external sandbox as you would for Codex.
- `--disable-request-user-input`: the agent cannot stop to ask you a question.
- `--no-foreign-personal-context`: your personal Claude Code and Codex rules do
  not leak into an unattended run.
- `--prompt-file`: the prompt is a 0600 `prompt.md`, a sibling of the
  invocation's `schema.json`.

It also sets `MUSE_NO_AUTO_UPDATE=1`, so the launcher cannot swap binaries
between invocations.

Antigravity CLI (`agy`) requires an explicit Gemini slug from `agy models`
and an authenticated local installation. For example, if that model is listed:

```
ironmem autopilot run owner/repo 364 --title "..." --implementer agy --model gemini-4-neon-low
ironmem autopilot lead --repo owner/repo=/path --implementer agy --model gemini-4-neon-low
```

Only use trusted repositories and issue content. Agy runs as the operator.
`--dangerously-skip-permissions` automatically approves tool requests with
access to local credentials and configured tools. Autopilot still requires
an approved repository gate, and PR approval rules still apply. Use an
external sandbox for confinement. `--no-server` keeps
the language server local to the supervised invocation. Autopilot sends one
private JSONL user message on stdin with slash expansion disabled. The
[headless protocol](https://antigravity.google/docs/cli/headless/) uses
`--json-schema` for the same verdict schema and process marker as other
supervised implementations.

Autopilot verifies the requested model against `init.model` and resumes the
verified `conversation_id` with `--conversation`, never the last active chat.
As with Codex, a successful implementation clears the dispatch state. Review
remediation starts a fresh conversation and resumes it on retries. Changing
the model starts a new conversation after recovery. Only a single
successful final `result.structured_output` with a matching conversation
counts. A partial result (including `finished_reason: print_timeout`) can
contain a valid verdict and report success. Autopilot treats it as an
infrastructure failure. Agy's `num_turns` accumulates over the conversation,
so the dispatch records one user turn per result. Agy has no hard turn cap,
so omit `--max-turns` and treat `--n-turns` as prompt guidance.

All harnesses reject empty models and known foreign prefixes. Only Agy
accepts `gemini-*`. Other provider aliases such as Claude's `opus` remain
valid. Supervised implementations do not launch Claude for implementation.
Lead resolves the Claude advisor only when `--advisor` is enabled.

The implementer choice is separate from `advance --reviewer muse|codex|claude|codex-github`.
Local reviewers get a fresh invocation and review context, and their
accounting remains separate from implementation dispatch accounting:

| Implementer | Muse reviewer | Codex reviewer |
|---|---|---|
| Claude | Fresh Muse review; independent of the Claude implementation session | Fresh Codex review; independent of the Claude implementation session |
| Codex | Fresh Muse review; the Codex implementation does not replace or suppress it | Fresh Codex review with separate context/session and review accounting; using the same harness does **not** by itself guarantee cross-model independence |
| Muse | Fresh Muse review with separate context/session and review accounting; the same harness does **not** by itself guarantee cross-model independence | Fresh Codex review; independent of the Muse implementation session |
| Agy | Fresh Muse review in a separate session | Fresh Codex review in a separate session |

Different harnesses need not guarantee different underlying model families;
that depends on their provider configuration. The enforced property is fresh,
independent review context and accounting, not a claim about vendor model
lineage.

### Supervised implementation bounds and accounting

Codex, Muse and Agy are *unpriced* implementers.
An *invocation* is one launch of the Codex, Muse or Agy process.

The native Codex argv was verified against `codex-cli 0.163.0`. It has no
Autopilot-supplied session name or controller session ID, and it has no native
`--max-budget-usd` or `--max-turns` flags, so Codex refuses `--max-turns` too
(`--n-turns` still appears as prompt guidance). Muse has a native step cap but
no budget flag. For all three supervised harnesses:

- `--max-budget-usd` is an error. Autopilot does not pretend the shared
  `RunConfig` field becomes native enforcement. Instead, each invocation
  checks the day's priced spend plus the default per-dispatch ceiling,
  $2.50, against the daily budget at run start. This writes no dollar
  reservation; it reserves the unpriced unit described below.
- Every invocation has an enforced wall-clock bound: the repo's approved
  `autopilot timeout` value when configured, otherwise a 1200-second backend
  fallback.
- Each invocation reserves one unit of `--max-unpriced-dispatches-per-day`
  (default 5) before it launches, including an invocation that later exits
  nonzero, times out, or produces malformed output. For supervised implementations that
  flag is the real daily dispatch cap. When it is reached the run stops as
  `UnpricedDispatchesExhausted`, paused rather than finished, before
  anything launches. The cap is checked and the unit reserved in one
  database transaction, so two Leads sharing a database cannot both take the
  last unit, and concurrent ledger writers never lose each other's updates.
  An ambiguous crash in the narrow reservation-before-spawn window can
  conservatively consume a slot even when no child can later be proved.
- Within the issue lock described above, a run writes its dispatch state only while it still holds what
  that run last wrote (or read at its start): every write is a
  compare-and-set. If two runs admit the same issue (a Codex Lead and a Muse
  Lead on one repo, or a Lead and a manual `autopilot run`), the first to
  publish its invocation wins. The other launches nothing, writes nothing,
  leaves the winner's state as it is, and fails with "another run took over
  <issue>". It looks before reserving its unpriced unit, so it rarely spends
  one; only a takeover between that look and the claim does.
- The ledger records no Codex, Muse or Agy dollars, so `--daily-budget-usd` does
  not bound them by dollars. It can still stop one: if the day's other priced
  spend (priced reviews, `--advisor` calls, Claude IC runs) plus the $2.50
  ceiling exceeds `--daily-budget-usd`, the run pauses as
  `DailyBudgetExhausted` (state `paused-daily-budget`) and the Lead's queue
  defers the issue. Neither names the flag. Only a `--daily-budget-usd` below
  $2.50 is refused at startup, with a message that names it.

Human output labels known spend and the unpriced dispatch count; JSON keeps
each Codex, Muse or Agy dispatch's `total_cost_usd` as `null`, the run total as the
known-dollar floor, and reports `unpriced_dispatches` separately. Unknown cost
is never rendered as free.

### Muse specifics

- `--max-turns` becomes `--max-model-steps`, and Autopilot passes
  `--workspace <worktree>`.
- Every invocation passes the controller's `--session-id`. Muse creates the
  session the first time and continues it headlessly after that, even after a
  kill, so a resumed run is the same conversation.
- The verdict is the `text` of the one `run_terminal` record on the requested
  session, shaped by `--output-schema`. Records on other session streams (for
  example delegated agents) are ignored.
- A missing terminal record (the process took a SIGTERM or SIGINT), or more
  than one on the requested session, is never success. Either way the run has
  no verdict, so it is an infrastructure failure: it consumes no attempt, and
  repeated ones escalate to you rather than retiring the issue. It is not a
  hold.
- What Muse does when a run exhausts `--max-model-steps` has not been
  measured live. By the code, any run without a valid verdict ends the same
  way: an infrastructure failure that consumes no attempt. Only if Muse exits
  0 with a `completed` terminal record carrying a schema-shaped verdict does
  that verdict count.
- Liveness uses the `ps` marker `--output-schema <.../schema.json>` on the
  `muse-bin-<version>` root (the launcher `exec`s it under the same PID), and
  on the `bash …/muse exec …` row the root shows before that exec, plus the
  shared process tracker. Each Muse shell tool is its own session leader,
  which the tracker follows by parent PID. Because those tools leave the
  root's process group, the group check below never sees them; the worktree
  check below is what catches a background child a short-lived tool leaves
  running.
- Muse's own lock refuses a second `exec` on a running session, and after a
  SIGKILL the lock is released (measured).
- **Session rotation.** Muse refuses to resume some sessions outright: one
  opened with a different provider (`failed to read retained session <uuid>:
  session <uuid> was created with provider <a>; refusing to resume with
  provider <b>; …`), or one whose retained state it cannot read back
  (`failed to read retained session <uuid>: …`). Such a run exits 1 with no
  terminal record, which is an infrastructure failure, so without rotation
  every later invocation would fail the same way. Autopilot reads these
  lines from the invocation's own stderr file, and only when they name the
  requested session. After two such refusals in a row (counted across runs,
  and reset by any other outcome), the next dispatch opens a fresh session
  UUID. A run whose `--model` differs from the one the session was last
  dispatched with also opens a fresh session. Either way the rotation happens
  only at a new launch, never while an invocation might still be running.
  Each refusal's reason says so and names `clear-dispatch`, which is the
  release if a fresh session is refused too (Muse's provider or configuration
  is then at fault). The fresh session loses Muse's conversation history, not
  the prior attempts, which every turn prompt carries.
- **A session still in use is never rotated over.** `session <uuid> is
  already in use` after an invocation has finished means something still
  holds the session: a stale lock, or a Muse helper the process tracker
  missed. Muse's lock is the one guard against a second implementer that
  does not rest on Autopilot's own process evidence, so a fresh session there
  could start a second Muse in the same worktree. The run records an
  infrastructure failure whose reason reads "Muse reports session <uuid>
  still in use; Autopilot won't start a new session over it; inspect for a
  leftover Muse process, then `ironmem autopilot clear-dispatch <repo> <n>`",
  stops the run there, and parks the issue as `paused-session-in-use`. A
  later run on a parked issue resumes that same session first, even with a
  different `--model`, so Muse's lock answers before anything replaces it.
  `clear-dispatch` refuses while any process still names the session with
  `--session-id`.
- `clear-dispatch` on a Muse hold deletes the dispatch state, so the next
  dispatch mints a new session UUID and starts a fresh Muse session. Lineage
  and attempt counts stand.

Restart recovery and holds otherwise follow the section below; hold and reason
messages name the harness or say "invocation".

### Supervised identity, restart recovery, and supervision limits

Codex, Muse and Agy recover the same way, under each harness's own markers and
records; where they differ, this section says so. Every `clear-dispatch`
check here applies to all three.

Session identity differs by harness. Codex assigns its own thread ID, so a
Codex session's identity comes only from the native JSONL
`thread.started.thread_id`, and a resume uses that native UUID. Muse is
handed the controller's UUID with `--session-id` (see Muse specifics), so a
Muse session's identity is that UUID: only records on that session's stream
(`stream.id`) count, and a resume passes the same UUID again. Agy assigns
a conversation UUID at `init`. Autopilot rejects a resume if its UUID differs
from `--conversation`, even when every returned event agrees on that UUID.
Recovery checks `init.model` against the original invocation's requested
model in the supervisor exit record. Only the harness that owns the
persisted state may resume it.

Public `run` and `lead` revalidate that persisted owner and the invocation's
liveness before provisioning or quarantining an issue worktree. Live or
uncertain process evidence therefore holds without moving, detaching, or
replacing the active checkout.

A Lead defers an issue whose state the other harness wrote
(`harness_mismatch`) instead of admitting it as a resume, so a leftover
state from a Claude Lead never takes a Codex Lead's dispatch slot, or the
reverse. Run the owning harness to finish it. An issue whose last run refused
because its goal condition was too long even after reduction is deferred
(`condition_too_long`) rather than resumed every tick; shorten the issue or
its gates, then release it with `autopilot clear-dispatch`. A Muse run whose
session Muse reported still in use stops after that one dispatch and is
deferred (`session_in_use`, state `paused-session-in-use`) until you find
and stop whatever holds the session, then run `autopilot clear-dispatch`.

An issue whose dispatch state this binary cannot read (corrupt, or written by a
newer ironmem for a harness it does not know) is deferred
(`dispatch_state_unreadable`) and keeps its concurrency slot, since it may be a
live invocation. `supervise` reports it as held, and `reconcile` reports it as a
hold and, while it stays unreadable, holds rather than calls an orphan any live
session or marker no readable state names. Run the ironmem that wrote it to
finish or clear it, or release it with `clear-dispatch` (see *Human recovery
paths*). The reverse is not covered: an ironmem from before Muse support cannot
read a Muse dispatch state and skips it, so its queue does not count that slot
and its `reconcile` reports the live Muse process as an orphan. Do not downgrade
below the version that supports each pending harness. For Agy, finish or
safely clear pending dispatches with a version that understands its
conversation identity and `--json-schema` marker before downgrading.

Before spawn, Autopilot creates private schema, journal, final-message,
stderr, exit, and process-identity artifacts under the repository's absolute
common Git directory. That location survives worktree quarantine and lets a
replacement controller inspect the same evidence. Canonical artifact paths
containing whitespace or U+FFFD are currently refused: the `ps` evidence
parser cannot recover an argv boundary from whitespace, and it decodes
undecodable argv bytes from unrelated processes to U+FFFD.

Restart recovery is deliberately conservative. Missing or inconsistent
kernel identity, process evidence, or trusted supervisor completion produces
`Unknown` and holds the issue for inspection. Fresh authenticated live-process
evidence wins over a stale completion record. Claude liveness reads the
registry **and** the process table: `claude agents --json` never lists a
running `claude -p` implementer, so a live Claude IC is also proved by a
process naming it with `--name <ic>`, and it reads dead only when both
sources read clean and neither names it. If `ps` is unavailable, Codex,
Muse, Agy and Claude liveness all become unknown where the registry does not
already list the session; if the Claude registry source is unavailable,
only Claude liveness does.

The `codex`, `muse` or `agy` binary is looked up on the absolute `PATH` entries only.
The harness runs in the issue worktree, so a relative entry such as `.` would
find a file in the repository being worked on. The same holds for `claude`
as the implementer and for the `codex` or `muse` reviewer, which runs in the
PR's checkout.

A spawn that fails outright (for example, `codex` missing from `PATH`) proves
no child existed, so the supervisor records that, and the invocation is an
ordinary infrastructure failure rather than a hold. So is a root that exits
before the first `ps` sample (a Muse usage error exits within tens of
milliseconds): its kernel birth is read straight after spawn, and once its
process group has drained and the worktree check below finds nothing, its
completion is recorded. Nothing sampled that run, so its verdict is never
trusted and it never counts as a successful process. What stays held is
completion that really is unproven: a controller killed by Ctrl-C while
Codex kept running in its own process group, a root that exited before even
its kernel birth could be read, an observation error mid-run, a tool still
running in Codex's process group after Codex exited that no sample caught,
or a process started during the invocation still running in the worktree
after cleanup (see the worktree check below; that one finishes by itself
once the process exits). Stop any Lead or `run` working the repo, confirm
nothing is still working on the issue, then release it with:

```
ironmem autopilot clear-dispatch owner/repo 364
```

It refuses while a fresh process table shows anything that could be the
issue's work: the invocation's marker, another Autopilot marker for the same
issue, an ambiguous `codex exec`, `agy` or `muse exec`, or the recorded root PID,
process group, or a recorded descendant. A command counts as ambiguous only when
Autopilot cannot parse its options *and* one of its words is a `schema.json`
path in Autopilot's invocation layout, which is the only shape an Autopilot
marker takes. An unrelated schema path on `codex exec`, `muse exec` or
`agy --json-schema` cannot by itself hold a dispatch. Once the supervisor
has written its completion record, a recorded PID no longer counts: cleanup already proved
that process gone, so the PID has been reused. The descendants alive at
each `ps` sample (250 ms for the first minute, 1 second after that,
and 2 seconds after five minutes) are recorded with their kernel birth, so
after a controller crash the check also sees the tools that left the group
with `setsid`, including Muse's. It cannot see a tool started after the last
sample before the crash, or one that tool left running; that part of the
confirmation is yours. A process-identity file that exists but cannot be
read also refuses. It also refuses a finished invocation that is only
waiting to be recorded (a Lead resuming the issue records it, as does
`autopilot run <repo> <issue> --implementer <codex|muse|agy> --model <model>
--title <title>`, with the harness that owns the state), unless lineage
already holds that attempt, and it deletes nothing if the state changes while
it checks. It deletes only the dispatch state; lineage, attempt counts, and
the unpriced reservation stand, the artifacts stay on disk for inspection until retention pruning,
and the next dispatch starts a fresh Codex thread, Agy conversation or Muse session. A Claude
state clears only against a readable registry that does not list its
session.

You rarely need it for finished issues: each Lead tick (except a dry run)
first releases the leftover state of any issue that already succeeded or
reached its attempt cap, once nothing of it is running and its last
invocation is in lineage, so a crash between recording an outcome and
clearing its state cannot hold a concurrency slot for ever.

The tracker recognizes direct `codex` and `agy` processes and Muse's launcher
(which `exec`s its versioned binary under the same PID). It also recognizes
`sh` or `bash` running an `agy` script with the expected invocation arguments.
For other wrappers, a marker visible only on a different native child cannot
prove that the recorded root is the invocation after restart. The process tracker authenticates and cleans ordinary tool
descendants, including observed `setsid` children (a tool is identified by
its PID, parent and kernel birth, so changing its process group while it is
being enrolled does not fail the invocation), but it is practical
supervision rather than hostile fork containment; a deliberate double-fork
escape between polls is outside its guarantee.

A process whose kernel birth is earlier than the birth of the owned parent
it appears under has ambiguous ancestry, so the sample fails closed, as it
does for a reused PID. The process is never enrolled and never signalled;
the error ends the invocation, and its cleanup signals only the processes
that did enrol. Timestamps cannot settle the question. The process may be
an outside one that only reports an owned parent: on macOS a traced process
is suspected to report its tracer as its parent, so a debugger that an
agent's tool attaches to an outside process would make that process look
like a child of an owned process. That scenario has never been reproduced.
It may also be a real child: macOS births are wall-clock time, so after a
backward clock step a child can look older than its parent. Skipping it
would let a real child and everything below it escape cleanup, so the
invocation fails instead. Equal births are still enrolled, because Linux
births are clock ticks and a fork in its parent's tick is a real child. The
guard does not cover a process that was started after the debugger and
attached at launch (wait-for-launch): its birth is later than the
debugger's, so it passes.

A tool that lives less than one sample and leaves a background child running
(`cmd &` in a short-lived shell) is the ordinary case of that escape: the
child is reparented to init before any sample can enrol it. Codex's tools
stay in its process group, so the group check catches it. Muse's do not, so
before writing the completion record the supervisor also waits while any
process qualifies: its working directory is the worktree or inside it, you
own it, the kernel started it at or after the invocation's root, and it is
neither the supervisor nor the shared daemon (or one of its children). It
rescans every 1 second for up to 15 seconds, which covers ordinary detached
helpers such as git's auto-gc. Your own shell or editor in the worktree
started earlier, so it never counts; one you open there during the run does.

If something still qualifies after 15 seconds, or the scan keeps failing,
the supervisor records the run's outcome without trusting it, together with
what it found: each process by PID and kernel birth (or the scan failure),
the user it scanned as, and the worktree it scanned. It names each
process's PID and command and holds the slot. You do not need to act. The
record becomes a trusted completion once all of these hold:

- every recorded process is gone, even one that has since left the
  worktree;
- the root and every recorded descendant are gone, and nothing remains in
  the root's process group;
- no process carries the invocation's marker;
- a fresh scan of the recorded worktree finds nothing new.

The check must run as the same user, and a kernel read that fails counts
as "still running". A later Lead tick or `autopilot run` then records the
invocation with its verdict. While it waits, the hold reason names what is
still running. The record may hold 1 MiB, as the process identity does:
tens of thousands of processes. One larger than that is never written, since
nothing could read it back, nor cut short, since recovery waits for every
process it lists; the hold reason says so, and with no record that
invocation needs `clear-dispatch` once you have confirmed nothing it
started is still working.

Any command that decides a supervised invocation's liveness may do that upgrade
as a side effect: `autopilot lead`, `autopilot queue`, `autopilot reconcile`,
`autopilot supervise`, `autopilot run`, and `clear-dispatch`. So
`clear-dispatch` on an invocation that has gone quiet upgrades it and then
refuses, because the finished invocation is now waiting to be recorded; a Lead
tick or `autopilot run` records it. `clear-dispatch` releases an awaiting
invocation by hand only while it is still held, once you have confirmed nothing
it started is still working.

macOS reads working directories from the kernel (about 1.5 ms per scan for
~600 processes) and Linux from `/proc/<pid>/cwd`. A process born before the
invocation is skipped before its directory is read. A process born during
it whose directory cannot be read fails the scan, which is retried within
the 15 seconds and then held as above. The hold records that process by PID
and kernel birth, like any other straggler, so recovery waits until that
very process is gone, even if its directory later becomes readable because
it moved out of the worktree. On a platform other than macOS and Linux no
working directory can be read at all, so every scan fails: such a hold never
finishes by itself and always needs `clear-dispatch` once you have confirmed
nothing is running. A child that `chdir`s out of the worktree before the root
exits still escapes, and a deliberate escape is outside the guarantee.

A tool that runs a setuid binary (`ps`, `top`, `sudo`) stays tracked: on
macOS the tracker reads each process's identity with `sysctl(KERN_PROC_PID)`,
which needs no privilege even for a setuid-root process (`PROC_PIDTBSDINFO`
refuses one), and Linux reads the world-readable `/proc/<pid>/stat`. Such a
process still has your real uid, so cleanup can stop and kill it like any
other. One it is not permitted to signal (for example `sudo` once it has
switched to root) is never a failure of the run and never ignored: the
supervisor records the outcome and holds completion, naming that process
and its real uid, along with anything under it in the process table, until
each is gone; recovery then finishes it with no `clear-dispatch`. What such
a process starts after that check and moves out of its tree is outside the
guarantee. The worktree check also counts a process that is yours only by real
uid (a setuid image, whose working directory cannot be read) when it was born
during the invocation and is tied to it: its parent is the invocation's root or
a process the tracker enrolled, its process group is led by one (an orphan keeps
it when Linux hands it to a `systemd --user` subreaper), it was reparented to
launchd or init, or its parent was itself born during the invocation. So an
escaped setuid tool keeps the worktree from reading quiet, while one whose
parent and group predate the invocation, such as the `login` behind a Terminal
tab you open, or a `sudo` or `top` you run from a shell you already had, is
skipped. The new-parent rule reaches any setuid process whose parent started
after the run did, and that process holds the run until it exits: a `sudo` from
a terminal opened since; a `/bin/ps` run by an `ironmem autopilot run` or Claude
session started since (a short-lived one is absorbed by the 15-second retry); or
a new tab's `login`, if the terminal app itself was relaunched mid-run.

A long-lived process cleanup cannot signal (`sudo -b …`, say) holds the
issue for as long as it runs, and `clear-dispatch` refuses while it does.
Kill it as root (`sudo kill <pid>`, the PID the hold names); the next Lead
tick or `autopilot run` then settles the invocation. One that keeps forking
while refused stops cleanup with "did not quiesce" and no exit record, so
after killing it, release that invocation with `clear-dispatch`.

The macOS runtime path is exercised. Linux-specific kernel identity and cleanup
code is covered by code/tests but has not been run end to end on a Linux host.

Cleanup never kills the shared ironmem daemon your other sessions use. A
harness's `ironmem serve --connect` MCP server may autospawn that daemon as its
own child, but the process tracker never treats it as part of an invocation. It
recognises the daemon by its exact `ironmem serve --listen <socket> [--db
<path>]` command line, listening on your configured daemon socket (`<state
dir>/daemon.sock`, or `IRONMEM_DAEMON_SOCKET`; the socket your registered MCP
servers connect to), on a process leading its own group, whose executable, as
the kernel reports it, is the same ironmem binary the controller runs. An
agent-built `target/debug/ironmem` with that command line is cleaned up like any
tool, and so is a daemon whose executable path cannot be read, or one started by
a different ironmem install than the controller's. It leaves that daemon's
children alone too, so an autospawned daemon survives the invocation and keeps
serving. A daemon on any other socket, such as one an ironmem test suite starts
on a temporary socket, is cleaned up like any other tool. So is a shared daemon
whose socket path contains whitespace, which the process table cannot parse. The
trade-off: a tool that runs your installed ironmem binary as the daemon, with
the same command line on your socket in a group of its own, escapes tracking.
That is the same class as the double-fork escape above.

A daemon autospawned this way outlives the invocation with what it
inherited from the tree that started it: the controller's environment plus
anything the harness or its MCP server entry adds (`ironmem` writes
`IRONMEM_MCP_MODE=trusted` into Codex's MCP config, for example), and the
worktree as its working directory. Its access mode is read once and holds
for every session it then serves (see the access-mode note in
`docs/CODEX.md`). Start the shared daemon from your own shell before an
unattended run if its settings must not come from that run. If your
socket path contains whitespace or is not UTF-8, the process table cannot
show it unambiguously, so the daemon is cleaned up with each invocation;
Autopilot logs a warning saying so. It also logs one when cleanup kills an
ironmem daemon on a socket other than your configured one outside the
system temp directory: that usually means your MCP registration and
Autopilot disagree about the socket.

Verification records are intentionally separated:

- On 2026-12-28, direct `agy` probes in a scratch repository verified the
  stream format, model slug, schema path in `ps` and conversation resume with
  `gemini-4-neon-low`. A timeout returned `SUCCESS` with a structured verdict
  and `finished_reason: print_timeout`. The resumed turn completed successfully.
  Public `run` and `lead` tests used a local stub. The probes did not exercise
  a live Gemini implementation, tool cleanup or controller restart.

- On 2026-10-22, native `codex-cli 0.163.0` new and resume **no-tools format
  probes** both exited 0, reused thread
  `01a16674-d173-7f53-b344-915194918f91`, and returned a valid `met` result.
  Those probes measured CLI format and resume identity; they were not
  implementation dispatches.
- A separate native timeout probe ran an actual tool child and verified that
  timed-out process-tree cleanup removed it. That was supervision validation,
  not the full implementation smoke described by a release/test report.
- On 2026-10-23, the public `autopilot run` command performed a full
  implementation dispatch through `/opt/homebrew/bin/codex` 0.163.0 with
  `gpt-6.1-sol`: it changed only `answer.txt` from `wrong` to `42`, passed the
  unchanged `make test` gate, committed and pushed the local issue branch,
  and returned strict `met`. JSON reported one dispatch with
  `total_cost_usd: null`, one unpriced dispatch, and a `$0.00` known floor.
  During the live window, public `reconcile` conservatively held the npm
  launcher/native-child identity twice rather than claiming `Adopt`; after
  trusted completion it returned an empty reconciliation and the dispatch
  state was clear. Logs and common-Git artifacts are preserved under the
  smoke directory named in the corresponding test report.

## Commit signing

This applies to every harness, Claude included. If `commit.gpgsign` is on, an
implementer that reports `met` (its "goal met" verdict) but whose commits are
not all signed has that run recorded as a failed attempt instead, because a
model can quietly pass `-c commit.gpgsign=false`.

- **What counts as unsigned.** A commit with no `gpgsig` header (or, in a
  SHA-256 repository, no `gpgsig-sha256` header). `%G?` is only used to
  catch `B`, a bad signature, such as a signed commit edited afterwards. A
  signature git cannot parse at all counts as bad too. The range is read in
  two git processes however long it is (`git cat-file --batch` for the
  headers, then one `git log --no-walk --stdin` for `%G?`). A signature git
  cannot parse fails that second read, so the range is then read one commit
  at a time and the unparseable one is named. Only git refusing a commit's
  signature as bad or incompatible blames that commit; any other failure of
  that read is the guard's. Every read passes `--no-show-signature`, so an
  operator's `log.showSignature` setting does not change the result.
- **Which commits are checked.** The commits that ship: everything on the issue
  branch (`refs/heads/<issue-branch>`, not `HEAD`, which the agent may have left
  on another checkout) and on its own remote-tracking refs
  (`refs/remotes/<remote>/<issue-branch>` for each configured remote, what was
  pushed), since the branch was cut, excluding anything already on another
  remote branch (`git log refs/heads/<issue-branch> <its remote refs> --not
  <cut> --exclude='*/<issue-branch>' --remotes`). The *cut* is the commit the
  issue branch was cut from. Commits merged or rebased in from a remote-tracking
  branch are not blamed on the agent, but local-only commits merged in are
  checked like the agent's own. An earlier dispatch's bypass stays caught after
  it is pushed, and after the local branch is reset, until a re-signed branch is
  force-pushed over it. If the issue branch no longer exists, the `met` fails:
  nothing that ships can be checked. For the same reason, the commit a success
  records (and the PR body names as green) is the issue branch's tip when the
  run ended, not `HEAD`. If that commit is unknown or no longer on the branch,
  the success is recorded without one, and `regate` can verify the current tip.
- **The cut is fixed once.** `--base` is resolved to a commit sha (SHA-1 or
  SHA-256) in your checkout and stored as `branch.<branch>.ironmemCut` before
  the issue branch is created, so a branch never exists without one. A base that
  does not resolve, or a cut that cannot be stored, is refused before any
  worktree exists. The branch is created at that sha, never at `--base` by name,
  so a `--base` that moves meanwhile cannot move the branch. The issue branch
  has no upstream, even from a remote-tracking `--base`, so it no longer tracks
  the base and a bare `git push` cannot reach the base through an upstream (with
  `push.default=upstream`, an upstream of `origin/main` would send it there).
  Other push settings (`push.default=matching` or `current`, or a
  `remote.<name>.push` refspec) can still push without naming anything, so push
  it by naming the remote and the branch, as the goal condition does (`git push
  <remote> <branch>`: the remote whose push URL (its `pushurl`, else its `url`,
  as `git remote -v` shows it) names the issue's GitHub repository, else,
  skipping any remote that pushes only to another GitHub repository, the one
  already tracking the branch, else `origin` if you have one, else the only one
  left; with none of those it names the branch only, and you push to your issue
  repository's remote). If `git worktree add` fails after making the branch, the
  branch keeps its cut and the next run reuses it; the cut is taken back only
  when no branch was made, and only while both its value and the run's own token
  (stored in `branch.<branch>.ironmemCutOwner`) still read as that run's, so a
  take-back never removes the same value another controller recorded after it.
  Once its add has made the branch, a run reads the cut back and records it
  again if another controller's take-back removed it meanwhile. A branch another
  controller creates at the same moment is never given this run's cut: the run
  stops and asks you to run again. A run never deletes a branch or worktree it
  has just created: if the new branch already holds someone else's commit, or
  its tip cannot be read back, the run stops, keeps both with their cut, and
  asks you to run again. An existing branch with no recorded cut (an older
  branch) gets the commit its reflog says it was created from, or, without that
  entry, the merge base of the branch and `--base`; never `--base` itself, which
  may have moved. That run logs a warning naming the branch, the source and the
  sha. A branch that shares no history with `--base`, or one whose merge base
  with `--base` is its own tip (merged into it, or empty) while it has commits
  on no remote (that merge base would leave the guard nothing to check), and
  that has no creation entry, is refused: record its cut with `git config
  branch.<branch>.ironmemCut <sha>`.
- **A config lock left behind blocks new branches.** Storing the cut writes
  `.git/config`. While another worktree's git holds its lock, the write is
  retried for about half a second. A lock held longer fails the run with an
  error naming the lock file and its age, or saying it was released just after
  the retries ran out, in which case simply run again. A git killed mid-write
  (an agent's `git push -u` when its dispatch times out) leaves the lock behind;
  if no git command is running in any worktree of the repo, remove it.
- **The policy is sticky.** It is enforced if `commit.gpgsign` was on when the
  issue branch was created or at any run start, or is on now. A run that sees it
  on records it on the branch (`branch.<branch>.ironmemSigning true`) and on the
  repository (`ironmem.autopilotSigning true`), once restart recovery has found
  no invocation still running (a run that holds one writes no config). It also
  records its own reading in the issue's dispatch state before each launch, so a
  controller that recovers that invocation after a crash still enforces it on
  the recovered `met`, even if another agent held `.git/config`'s lock and
  neither flag was written. That recorded reading holds only the recovered
  invocation's `met`, never a fresh dispatch, and an explicit
  `branch.<branch>.ironmemSigning false` overrides it. An invalid value (a typo
  such as `commit.gpgsign = ture`) holds a newly created branch but never sets
  the repository flag, and a run refuses to start until it is fixed, since every
  `met` it produced would be discarded. So does an invalid
  `branch.<branch>.ironmemSigning` or `ironmem.autopilotSigning` while the
  policy is off. That refusal keeps a pending invocation for the issue as it is,
  and the first run after the fix recovers it, so do not `clear-dispatch` it.
  `commit.gpgsign` lives in the `.git/config` shared by every worktree, so an
  agent on one issue can turn it off for all of them. The repository flag holds
  every issue branch to the policy anyway, including branches created after it
  was turned off.
- **Turning it off does not help.** If the agent, or anyone, turns
  `commit.gpgsign` off while either flag holds the branch, the next `met`
  fails with "commit.gpgsign was turned off, but this branch is still held to
  signing by ...", naming the flag that holds it. Only an operator can end
  enforcement, as described below.
- **A collaborator's commit is not the agent's fault.** A flagged commit is
  charged to the agent only when its committer email is this run's identity
  (`git var GIT_COMMITTER_IDENT` in the worktree, or the controller's
  `GIT_COMMITTER_EMAIL`). If every flagged commit has another committer, such as
  a human who pushed an unsigned fix to the PR branch, the `met` is still not
  accepted, but it costs no attempt and the run stops (see below), naming the
  commits and their committers. While such a commit is on the branch, a run
  refuses to start, so nothing is paid for. A long-running Lead reads the range
  again at a run's start only when a ref tip, the remotes, the cut, the policy,
  the identity or the signature programs changed since it last found it clean.
  Re-sign or drop them and push, or opt the branch out. If the identity cannot
  be read, every commit is the agent's. This relies on the implementer
  committing as you: two real Muse commits carried exactly the worktree's `git
  var GIT_COMMITTER_IDENT` (measured 2026-10-27). Codex and Agy inherit the
  same configuration, but their commit identities were not measured.
  The stop names both identities, so a mismatch shows. In a mixed range, where some flagged commits are the agent's and some a
  collaborator's, the agent's failed attempt names all of them, the
  collaborator's included, since every one would ship unsigned.
- **The repository's own signature programs never run.** `%G?` makes git run
  `gpg.program`, `gpg.ssh.program` or `gpg.x509.program` in the controller,
  and the agent can write `.git/config`. The guard pins each one with `-c` to
  your global or system value (git's default if neither sets it, or if that
  config cannot be read, for example with `$HOME` unset under launchd, which
  is logged once per process). The whole check gets 120 seconds, a run
  start's check included: the git command still running then is killed with
  its process group, which fails the guard. The guard's git never fetches
  (`GIT_NO_LAZY_FETCH=1`, `protocol.allow=never`, and `GIT_ALLOW_PROTOCOL`
  naming no protocol, which the repository's `protocol.<name>.allow` cannot
  override), so a partial clone's missing object fails the read instead of
  reaching the network through the repository's own transport config. It
  reads commits with `GIT_NO_REPLACE_OBJECTS=1`, so a `refs/replace/` ref
  cannot change what a commit reads as.
- **Trust posture.** The guard catches a lazy or accidental bypass. It does
  not stop an unconfined agent that deliberately signs with another key,
  opts its branch out, clears the cut, commits under another identity, or
  pushes its commits to another branch.

If the guard cannot accept a `met` for a reason that is not the agent's (git
fails to run or times out, `commit.gpgsign` or a signing flag reads as an
invalid value, a collaborator's unsigned commit, a recorded cut that is not a
full commit name, or one that is no longer an object `git log` can use), the
`met` is not accepted. It is recorded as an infrastructure failure, not an
attempt, so it costs the issue no attempt. An invalid policy or flag, a
collaborator's commit, or a cut that is not a commit name would meet every later
`met` too, so the run stops there with an error, before paying for another
dispatch, and keeps a Codex, Muse or Agy invocation for recovery once it is fixed (do
not `clear-dispatch` it). The error says what it keeps: Claude has no invocation
to recover, and its session is resumed. Found at a run's start, before any
dispatch, the same faults refuse the run. Any other such failure repeats through
`max_consecutive_infrastructure_failures`, like any other infrastructure
failure.

### A signing failure is a failed attempt

It counts toward the attempt cap and can end in `agent:exhausted`. The
attempt's lineage record keeps the model's own reason (its first 500
characters) as the approach and the violation once, as why it failed, so the
next turn's prompt has room to say why its `met` was refused. The violation
starts:

> commit.gpgsign is on, but commit(s) <shas> on this branch since its cut
> <sha> are unsigned or carry a bad signature. Re-sign only these commits ...

It names at most five commits, newest first, and counts the rest ("and 2
more"). It tells the agent to re-sign only those commits, never the upstream
commits merged in, as follows:

- First `git checkout <issue-branch>`, since `HEAD` may have been left
  elsewhere.
- If only the tip is flagged, run `git commit --amend --no-edit -S`.
- Otherwise, run `git rebase --exec 'git commit --amend --no-edit -S'
  <oldest-flagged>^`. This starts at the oldest flagged commit's parent, never
  at the cut, because rebasing from the cut would rewrite every upstream
  commit merged in since. It is not `--rebase-merges`, which would also
  rewrite the upstream commits on a merged-in side.
- If a merge commit is flagged or lies in that range, redo the merge (signed)
  instead of rebasing over it.
- Then `git push --force-with-lease <remote> <issue-branch>`, first to the
  remote the goal condition's push names (the one whose push URL is the issue's
  GitHub repository, else, skipping a remote that pushes only to another GitHub
  repository, one already holding the issue branch, `origin` first, else
  `origin` if configured, else the only one left), then to every other remote
  that holds the issue branch, since the guard checks each one and a remote left
  with the old commits keeps failing it. The recipe names up to three and counts
  the rest. With no remote it can name, it says `<remote>` and asks for the
  issue's repository's remote. Remote names too long for the recipe's share of
  the prompt lose detail: first the other remotes are only counted, then the
  recipe says `<remote>`.

Make sure the signing key or agent is reachable from wherever the Lead runs,
including inside an external sandbox. Otherwise every attempt fails.

### Stop the guard on one branch

The issue branch is named `autopilot/<owner>-<repo>-<issue>` (for `owner/repo`
issue 364, `autopilot/owner-repo-364`). To stop enforcing on it on purpose:

1. Turn `commit.gpgsign` off. The guard reads the effective value in the
   issue's worktree, so any config scope that applies there counts: repo,
   global or system.
2. In the repo, run `git config branch.<branch>.ironmemSigning false`. An
   explicit `false` opts that branch out of the repository flag, and out of
   the reading an interrupted run recorded in the issue's dispatch state.
   Unsetting the branch flag is not enough while `ironmem.autopilotSigning`
   is set.
3. Keep it off. Every run start records the flags again whenever the policy is
   on, so turning signing back on re-arms the guard.

To stop enforcing on every branch of the repo, do step 1, then run
`git config --unset ironmem.autopilotSigning` and unset each
`branch.<branch>.ironmemSigning`.

Do these with no Lead or `run` active on the issue. A running attempt that
started with signing on still holds the branch to it, so it fails with
"commit.gpgsign was turned off, but this branch is still held to signing by
the policy, which was on when this run started".

## Onboarding a repo

Onboard a repo before Autopilot can work its issues:

```
ironmem autopilot onboard owner/repo --path /path/to/checkout
ironmem autopilot approve owner/repo
ironmem autopilot labels owner/repo
```

`onboard` inspects the checkout's build manifests and CI configuration and
writes a **pending** gate-config proposal; it does not take effect on its
own. `approve` is the separate, explicit step that confirms it. Run them in
one sitting: a pending proposal that never gets approved leaves the repo
unable to dispatch anything, and a proposal approved long after it was
written may no longer match the checkout it was inferred from.

The gate itself is inferred, not authored by hand: which stacks a repo has
is decided by root-level build manifests (`Cargo.toml`, `package.json`,
`Makefile`, ...). **Only Rust's gate consults CI.** For a Rust repo,
`onboard` looks at the repo's own CI config to decide whether a format or
lint check is enforced at all, and takes CI's own command wherever it can be
run as written at the repo root. Where it can't — a command that isn't
plainly runnable, one CI runs outside the repo root, or two workflows
running the same tool differently — `onboard` falls back to a canonical
guess, and **always reports that on the proposal**, because the guess may be
stricter or looser than what CI actually enforces. A check CI doesn't
require to pass, or only uses to rewrite the tree, gets no gate command at
all. This is CI-*informed*, not CI-*equivalent*: a repo's first live
Autopilot run met an approved gate of `cargo test --workspace` and then
failed CI twice on `cargo fmt` and `cargo clippy`, neither of which the gate
mentioned.

**Read the pending proposal's warnings before running `approve`** — that is
the point at which a human catches an inference the CI config didn't
support.

Every other stack is inferred from the manifest alone and reads no CI config
at all: Python markers propose `pytest`, `Package.swift` proposes
`swift test`, a `package.json` with a real `scripts.test` proposes
`npm test`, and a makefile with a `test` target proposes `make test`
(`infer_python`, `infer_swift`, `infer_node`, `infer_makefile_fallback` —
only `infer_rust` is passed the CI evidence). Those gates are **test
commands only**: no format or lint check is proposed for them, and none is
warned about either. On a non-Rust repo, a proposal with no lint warnings
means no lint coverage — not that CI declined to require it.

`labels` creates the three `agent:*` labels (`agent:ready`, `agent:blocked`,
`agent:exhausted`) in the repo if they don't already exist. It is safe to
run more than once; an existing label is left untouched.

### Check what a repo has: `status`

```
ironmem autopilot status owner/repo [--json] [--db <path>] [--path <dir>]
```

`status` reports whether the repo has a gate config, the config's state
(`pending` or `approved`), its gate commands, the warnings recorded on its
proposal (`manifest_warnings`) and its `proposed_at` / `approved_at` times,
and which of the three `agent:*` labels and which `risk:*` labels the repo
has. `--path` is the directory `gh` runs in.
`--db` defaults to `IRONMEM_DB_PATH`, then `~/.ironrace-memory/memory.sqlite3`;
the report's `db` says which database answered. An `IRONMEM_DB_PATH` that is
not valid Unicode is passed over for the default without a message (#427).

It never creates, migrates or writes the database file, and it only asks `gh`
to list the repo's labels. It may leave SQLite's `-wal`/`-shm` side files next
to a WAL database. Labels are matched by name on that list (trimmed,
case-insensitive), not with `gh label list --search`, which also matches
descriptions.

| Exit status | Meaning |
|---|---|
| `0` | A report was printed. This includes a repo that is not onboarded and labels that could not be read; the report says which. |
| `1` | No report: the gate config could not be read, or the report could not be written. The error is on stderr; the causes are listed below. |
| `2` | A usage error, which includes an argument that is not valid UTF-8. An `ironmem` too old to know `status` also exits 2. |

Exit 1 has these causes. Every one but the last prints nothing on stdout.

- **The name is not a repo name.** It must be `owner/name` or
  `host/owner/name`. Each part holds only ASCII letters, digits, `.`, `_` and
  `-`, does not start with `-`, and is not made only of `.`: `owner/..` is
  refused, while `owner/.github`, `owner/a..b` and `owner/repo.` are accepted.
  A name that ends in `.git`, a host with a port and a full URL are refused
  (`gh` does not resolve the first two). An empty name is refused the same
  way, and a control character in a refused name is shown escaped (`\n`,
  `\u{1b}`). A name longer than 200 characters is refused with a message that
  gives the limit and the name's length and does not repeat the name. The
  name is checked before the database is opened. A name that starts with `-`
  is exit 1 only when `--` comes before it; without `--` it is read as a
  flag, a usage error. All commands that take repository names use this
  check, including onboarding and approval. Existing invalid names are
  never renamed automatically. Verify the repository identity, back up
  the store, and onboard and approve the canonical name in a separate
  database if a legacy key collides. Use that database consistently.
- **The database cannot be read.** A path with no file at it is
  `db not found at <path>`; the message points at `--db <path>` and
  `IRONMEM_DB_PATH`, and gives the command that creates a database Autopilot
  was never set up with: `ironmem autopilot onboard owner/repo --path . --db
  <path>`, with the name asked about, run from the repo's checkout. The
  command names the missing database with `--db` whether the path came from
  `--db`, `IRONMEM_DB_PATH` or the default, so it creates that file and no
  other. A path that names a directory is
  `<path> is a directory, not a database file`. A path that cannot be
  examined (a parent directory this user may not search, say) is
  `could not reach the database at <path>: <os error>`. A file that is there
  and cannot be opened is `could not open the database at <path>`. Any other
  SQLite failure is `could not read the database at <path>: <SQLite's error>`:
  a file that is not a database, a database without ironmem's tables, and a
  database another process holds locked all fail this way, the last with
  `database is locked` and the advice to run the command again. Each of these
  names the database by its absolute path, even when `--db` was relative.
  Reading a WAL database from a read-only directory fails when its
  `-wal`/`-shm` side files are missing, because SQLite cannot create them.
- **The database path cannot be reported exactly.** An empty path is refused
  (`the database path is empty`): an empty `--db`, or an empty
  `IRONMEM_DB_PATH` when `--db` is not given. A relative path cannot be made
  absolute when the working directory cannot be read (one that was removed,
  say); the message says to pass an absolute `--db`. A path whose absolute
  form is not valid UTF-8 is refused before it is opened: that is a default
  database under a home directory, or a relative path under a working
  directory, whose own path is not UTF-8. A `--db` argument that is itself
  not UTF-8 never gets this far: it is a usage error, exit 2.
- **The stored config does not parse.** A config is stored under a key made
  from the repo name with each `/` written as `-`, so two names that differ
  only in `/` versus `-` (`foo-bar/baz` and `foo/bar-baz`) share one key.
  Every other character that is not a letter, a digit, `.`, `_` or `-` is
  written as `-` too, and older versions accepted names such as `owner-repo`, so
  `owner/repo` shares its key with an `owner-repo` that was onboarded. The
  `repo` the stored config still holds is what says whose it is. The error
  for a config under the asked name's key depends on that `repo`:
  - It is the name asked about. The error names the repo and the database
    and gives the `onboard` and `approve` commands, with `--db`, that replace
    the config.
  - It names another repo: it has an owner and a name, or it is a name
    stored under that key (`owner-repo`, asked as `owner/repo`). The error
    names the key, the database, the parse error and that `repo`, and gives
    no command for the name asked about. When the `repo` is a name stored
    under that key, the error says not to onboard the name asked about into
    this database, because onboard refuses the mismatch; when it is also a
    name `status` accepts, the error ends with the
    `onboard` and `approve` commands that replace the config under that
    name, to be run from that repo's checkout and not the asked repo's. When
    the `repo` is not a name stored under that key (`someone/else` under the
    key of `foo/bar-baz`), no `onboard` wrote the config as it stands: the
    error says so, gives no command at all, and says to check where the
    config came from before anything replaces it.
  - It names no repo: the config is not JSON, holds no `repo` string, or
    holds one that has no owner and name (`baz`, `/repo`, `owner/`) and is
    not a name stored under that key. The error names the key and the
    database and shows the `repo` the config holds, if any. It says the
    config may belong to another repo and to check which repo was onboarded
    before replacing it. If the row holds a different `repo` string, onboard
    refuses it and the row must be investigated and repaired first. If it
    holds no string, the report gives `onboard` and `approve` commands.
- **A config that does not parse could be this repo's under another spelling
  of its name.** This is an error when no config is stored under the asked
  name's own key. It names each such config by the key it is stored under,
  gives its parse error and names the database. A config is matched by the
  `repo` it still holds, under the letter-case and host rule below. One whose
  `repo` names no owner is matched by the name in its storage key instead,
  which can also match the name of an unrelated repo, one on another host
  included: a config that is not JSON, stored for `foo-bar/baz`, makes
  `status bar/baz` exit 1, and one stored for `my-ghe/owner/repo` makes
  `status ghe/owner/repo` exit 1. The error ends with how to replace each
  config and which name to ask with afterwards. For a config whose `repo` is
  a repo name stored under that key, it is `ironmem autopilot onboard <that
  name> --path . --db <db>`, run from that repo's checkout, then `status`
  with that name: the name first asked about would be refused again, as
  another spelling of the stored one. If the row holds a `repo`
  that cannot be used to replace it under that key, investigate and repair
  the row first. If it holds no `repo` string, use `onboard` with the name
  the repo was onboarded under, which the key gives only as `gate-config:`
  followed by that name with each `/` written as `-`, then `status` with
  that name.
- **A config is stored under another spelling of the name**: one that differs
  only in letter case, or in whether it names a host. Like the error above,
  this is one only when no config is stored under the asked name's own key.
  The error names the stored name and says to ask with it. A config that is
  not under the key of the `repo` it holds (a row edited by hand: `onboard`
  stores each config under the key of its own `repo`) is not found by asking
  with that name, so for one the error names the config's `repo` and its key
  instead, gives no command, and says to find out where the row came from
  and repair or remove it by hand. A stored name is shown with any control
  character in it escaped. When a config that parses and one that does not
  both match, the config that parses is the one reported.
- **The stored config belongs to another repo name.** The config under the
  asked name's key parses, and its `repo` is not the name asked about. When
  that `repo` is a name stored under the key, the two names share it. The
  error names the key, the database and the repo the config belongs to, and
  says to use a separate database (`--db`) for one of the two. Onboard,
  approve, timeout and dispatch refuse the mismatched name; queue and advance
  report the affected issues and continue with other repos. When the `repo`
  is not a name stored under the key, no `onboard` wrote the config as it stands: the error says so and
  says to check where the config came from before anything replaces it.
  Neither error gives a command, and both show the `repo` with any control
  character in it escaped. A config under that key that does not parse and
  names another repo is refused the same way, as described above.
- **A stored gate config is filed under an id that is not its key's, and none
  is under the exact name.** A config is found by an id made from its key,
  and its row also records the key. A row whose id is not the id of the key
  it records is one Autopilot does not write (an edited or imported row,
  say). Which repo name reads such a row cannot be told from the row, so `status`
  cannot rule it out as a config of the repo asked about, whatever that
  name is. The error gives the row's id and the key it records
  (`source_file`). It gives no command, because none is known to repair
  such a row: it says to find out where the row came from, then repair or
  remove it by hand, and that it is the row with that id in the database's
  `drawers` table. A repo asked about by the exact name it was onboarded
  under is still answered.
- **The ironmem config cannot be loaded**, as for every command that loads
  it: `IRONMEM_MCP_MODE` or `IRONMEM_EMBED_MODE` holds a value it does not
  accept, or the home directory cannot be determined.
- **The report cannot be written to stdout** (a closed pipe, a full disk):
  `could not write the report to stdout: <os error>`. A stdout that was
  closed before `status` started (`>&-`) is not noticed: the report is
  discarded and the exit is 0.

`--json` prints this shape:

```json
{
  "repo": "owner/repo",
  "db": "/home/me/.ironrace-memory/memory.sqlite3",
  "onboarded": true,
  "gate_config": {
    "state": "approved",
    "gate_commands": ["cargo test --workspace"],
    "manifest_warnings": [],
    "proposed_at": "2026-09-12T18:14:25.139202+00:00",
    "approved_at": "2026-09-12T19:53:43.871249+00:00"
  },
  "labels": {
    "read": "ok",
    "agent": { "agent:blocked": true, "agent:exhausted": true, "agent:ready": true },
    "risk": ["risk:documentation", "risk:logic"]
  }
}
```

- `db` is the absolute path of the database that answered.
- `onboarded` is `true` as soon as a gate config is stored, a pending one
  included: it is `true` exactly when `gate_config` is not `null`. It says
  nothing about approval, which is `gate_config.state`, or about labels. A
  repo that was never onboarded has `"onboarded": false` and
  `"gate_config": null`.
- The name must be the one the repo was onboarded under. A name with no
  config of its own that differs from an onboarded one only in letter case,
  or in that only one of the two names a host (`github.com/owner/repo` and
  `owner/repo`), exits 1, because `gh` can read those as the same
  repository: it reads a name without a host against its default host, which
  `GH_HOST` changes. The error names the stored one, except where the exit 1
  causes above say another error is reported first. A stored name and an
  asked name with different hosts are different repositories and never
  match, so a same-named repo on another host is asked about with its host. That holds for stored names: a config
  that does not parse and holds no name is matched by its storage key, which
  can match a name on another host (see exit 1 above). When the error is
  about a host on one side only and the repo asked about is on another host,
  it is not onboarded; the error says so.
  A three-part name is read as `host/owner/name`. The characters a name may
  hold are listed under exit 1 above.
- A pending config must have `"approved_at": null`. An approved config
  must carry a nonempty approval time. If these disagree, status exits 1
  and dispatch refuses the config. Re-run `onboard`, check the proposal,
  then run `approve`. For spelling checks, status streams configurations
  from one SQLite cursor and retains only possible matches.
- `manifest_warnings` lists the problems recorded on the proposal; read them
  before running `approve`. It is empty when there are none.
- When the labels could not be read, `labels` is
  `{"read": "failed", "error": "<what failed>"}` with no `agent` or `risk`
  key. A failed read says nothing about which labels exist. That is the
  report when `gh` is missing, exits non-zero (authentication, a rate limit,
  an unknown repo), is killed by a signal, exits 0 without printing a label
  list (nothing at all, something that is not the expected JSON, or a label
  with no name), or returns more than 10,000 labels. The CLI asks for
  one extra label to detect truncation while bounding API calls and
  response size. Exactly 10,000 is a complete result. It is also the report when `--path` is missing, is not
  a directory or cannot be examined: `gh` is then not run, and the error says
  so. A `--path` that is a directory this user cannot enter is a failed read
  of another kind: `gh` is started there and the start fails, and the error
  names the directory and what the filesystem says about it. A `gh` that
  cannot be started in a directory that can be entered (one this user may
  not execute, say) is reported with the start error alone.
- `labels.error` is a plain sentence, with no `Not found:` or
  `Validation error:` in front. For a `gh` that exited non-zero it gives the
  exit code and what `gh` printed on stderr, and points at `gh auth status`.
  For a `gh` that exited 0 without a label list it says what was wrong with
  the output and adds what `gh` printed on stderr, if anything. For a list
  that may have been cut off it gives the command that checks one label,
  `gh label list --repo <repo> --search <label> --json name`.
- `labels.agent` keys are always the three lowercase names. `labels.risk`
  entries are spelled as they are on GitHub, not lowercased: a repo's
  `Risk:Logic` label is listed as `Risk:Logic`. GitHub label names are
  case-insensitive and the Lead reads them that way, so compare a `risk`
  entry case-insensitively.

When `--db` is given, the text report's `onboard` and `approve` hints end with
`--db` and the absolute path of the database that answered, so they name that
file from any directory (the `labels` hint takes no `--db`). The `onboard`
hint passes `--path .`, so it is run from the repo's checkout. The report's
last line names the database.

`/evaluate-issue` reads the gate config from this command
(`docs/EVALUATE_ISSUE.md`, Step 2). It uses the exit status, `gate_config`,
`db` and `labels`. A failed label read rules out AUTOPILOT while leaving
the gate available to GOAL.

## The label taxonomy

### `agent:*` — who may dispatch this issue

| Label | Set by | Cleared by |
|---|---|---|
| `agent:ready` | A human opting an issue in; `lead` un-blocking an answered `agent:blocked` issue; `retry` forgiving an exhausted issue | After a confirmed merge (see below) or whenever **Autopilot** applies another `agent:*` label, which it always does as an exclusive transition (`plan_exclusive` adds the target and removes the other two). GitHub enforces nothing: labels added by hand coexist, and `agent:ready` alongside `agent:blocked` reads as **Blocked** (`blocked_beats_ready`) |
| `agent:blocked` | `ironmem autopilot ask`, when a human posts a question on an issue; also `advance` (and `ironmem autopilot merge`), when rung 6's merge decision holds a PR for a human (the review-round-limit hold is applied even without `--merge`; see *The review-round limit*) — **except** a PR held only for a missing approval, which keeps `agent:ready` (see *Branch protection* below). **`lead` never applies it** — it never calls `ask_human` | `lead`, on seeing a human comment newer than its own **question-marked** comment — flips back to `agent:ready` automatically. A merge hold posts no such marker and does **not** self-resume this way; see *Human recovery paths*. |
| `agent:exhausted` | `lead`, on an issue at its attempt cap: one whose run this tick ended `AttemptCapExhausted`, or one `queue::plan_queue` deferred as `AttemptCapReached` (the deferral is how a close-out whose label write failed is retried, and how an issue stranded at its cap is reached). An issue with a recorded success is skipped: it can only be at its cap through `--remediate`, and `advance` holds that PR for a human with `agent:blocked` instead. The close-out re-reads the issue's labels and leaves it alone if a human has since moved it to `agent:blocked` or removed `agent:ready`, and re-checks the cap so a `retry` granted mid-tick is honoured. It posts the summary comment, then applies the label; idempotent, so a repeat tick posts no second comment (`a_repeat_tick_on_an_exhausted_issue_posts_no_second_summary`, #345). Also `ironmem autopilot exhaust`, typed by a human | Only `ironmem autopilot retry` — never self-resumes. Re-labeling `agent:ready` by hand leaves the cap in force, so the next `lead` tick closes the issue out again |

An issue with none of these three labels is invisible to Autopilot: it is
not dispatched until a human adds `agent:ready`.

Both `lead` and `advance` request `gh issue list --label agent:ready --state open`.
A closed issue cannot enter either queue through this listing. The normal
merge path clears the agent labels when it merges or finds a merged PR.
If a human merge closes the issue between passes, that path can miss it.

For each approved repo, `advance --merge` also checks a separate batch of
closed `agent:ready` issues, up to the same per-repo listing limit. It
removes only `agent:ready` when exactly one closing PR belongs to that repo
and GitHub confirms it merged from the issue’s Autopilot branch at the
locally recorded successful commit. It requires the issue lock, no dispatch
state and no open successor PR. It rechecks the closure and label before
editing. This cleanup leaves comments, worktrees and other labels alone.
Successful edits appear in `cleared_ready` in JSON output. Failures appear
in `problems` and can be retried on a later pass. A dry run or a pass
without `--merge` skips this cleanup.

Each pass starts with the newest matching issues. If newer closed issues
that fail the cleanup checks fill the listing limit (50 by default), older
issues can remain out of reach on every pass. Add `--max-issues-per-repo 100`
to `advance --merge`, or choose a larger value to reach the older issues.
This also increases the open-issue listing limit.

### `risk:*` — the eight classes, in two groups

`RiskClass::is_low_risk` splits the eight classes into exactly these two
groups, and nothing between them:

- **Eligible for auto-merge**, on green **and** a reviewer PASS:
  `documentation`, `dependency_bump`, `mechanical_rename`, `test_only`.
- **Always holds for a human**, regardless of reviewer verdict: `logic`,
  `protocol`, `security`, `public_api`.

**An issue carrying no `risk:*` label is `unclassified`, which fails
closed.** The merge decision compares the class the reviewer derives from
the diff against the class read from the issue's `risk:*` label — but only
once. That comparison is made, and frozen, the first time `advance` reviews
a given commit against a given base — and the label it freezes was read
earlier still. `advance` snapshots every issue's labels when it lists the
backlog at the *start* of the pass (`fetch_backlogs`, then `advance.rs:565`)
and hands that snapshot to `review_pr` as `dispatch_class`; the reviewer
never re-reads the issue. So in a pass carrying several issues, a `risk:*`
label removed while an earlier PR is being reviewed is still the label a
later PR in the same pass is measured against.
`unclassified` matches neither group at that point, so the comparison can
never succeed and the PR holds for a human.

**Relabeling the issue afterward does not revoke or grant merge eligibility.**
The stored dispatch class applies to its reviewed snapshot. A change to
the base or head commit, base branch, issue requirements or policy settings
invalidates the prior evidence. Even a small change on top of an earlier
billing commit triggers a fresh assessment of the whole diff. Legacy reviews
without a matching assessment cannot authorize a merge.

### Hosted Codex GitHub reviews

Select `--reviewer codex-github` for `review` or `advance` to use the
`chatgpt-codex-connector[bot]` review of the live PR head. The GitHub CLI
(`gh`) is required. If no completed review exists for that head, Autopilot
can post one `@codex review` comment per invocation and waits up to 20
minutes. Missing, disconnected, stale, or malformed reviews hold for a
human. Unresolved code review findings hold as needs changes, and their
details are limited by what GitHub exposes and must be checked on the PR.

The verdict comes from `code_review` in the hosted state. The hosted
reviewer provides no independent risk class, so even a clean PASS holds
for manual review and cannot authorize an automatic merge. It does not
guarantee model or session separation from implementation. It reports
neither token usage nor cost. Each hosted attempt counts toward the daily
unpriced review cap, and a missing `gh` is reported before an attempt.
A model override is not supported.

### What a later review round reads and may report (#403)

The first review of a PR reads the whole diff, `git diff <base>...<head>`.
For prompt context and follow-up delivery, a held assessment with structured votes counts as a judged round. Its objections and nonblocking findings carry forward, even when the reviewers disagree. It provides no aggregate verdict for merge or remediation.
A round set aside for a retry is not a judged round.

A review is a **later round** when the most recent judged review
of the same PR has structured votes or a recorded risk class, it used the same base branch as the one now under review,
that review's head is recorded and is an ancestor of the head now under
review in the issue's worktree, and no merge commit lies between the two.
Only the most recent judged review decides this: an older round against the
same base does not make a later round when a newer judged review read another
base. A classless hosted review also forces the next local review to read the whole PR.
That review may have passed: a push after a pass is a later round too.
A later round's prompt:

- names the last judged head and tells the reviewer to read the commits
  since it first, `git diff <last-judged-head>..<head>`, and then the whole
  PR for context. After a `needs_changes` review the prompt calls those
  commits the agent's fix. After a pass it calls them the new commits and
  says they are not a fix for anything that review found;
- asks whether those commits resolve the earlier findings (after a pass:
  whether they reopened one) and whether they add a defect of their own;
- quotes the `reason` text of the earlier judged rounds against the same
  base that returned `needs_changes`, oldest first, each scrubbed and cut to
  1,200 characters as remediation findings are (a cut is marked with a quoted
  line), and only the newest five, labelled `Earlier finding 1` onwards, and
  tells the reviewer not to report one again unless the fix failed to resolve
  it. A pass's reason is not a finding and is not quoted; nor is a round
  against another base, or one that recorded no base. When no earlier round
  asked for changes, the prompt says there is no earlier finding to check;
- quotes the `follow_up` text of those earlier rounds, whatever their
  verdict, under its own heading and the same bounds, and tells the reviewer
  not to put one in `follow_up` again, so a follow-up is not reported a
  second time. The prompt says each one is recorded for a human and may not
  have reached the PR: one recorded by the standalone `ironmem autopilot
  review`, or one whose post failed, was never posted (retrying a failed
  post is tracked in #408);
- allows a new finding in code an earlier round already judged to make the
  verdict `needs_changes` only when it is blocking: wrong results, data loss,
  a security hole or a crash. Anything else goes in the verdict's
  `follow_up` field and does not change the verdict;
- asks the reviewer, when a finding is one instance of a pattern, to name the
  pattern and list the other sites it sees.

Every quoted line starts with `> `. A carriage return or a Unicode line
separator in the quoted text starts a new quoted line, and any other control
character becomes a space, so quoted text cannot continue as an instruction.

The risk class is still taken from the **whole** PR in every round, so a fix
that only touches docs cannot reclassify a logic PR as `documentation`. The
merge decision, the attempt cap and the reviewer's read-only argv are the
same in every round.

The review falls back to the whole PR in the cases below. Any review can
also quote unanswered objections from a round that was set aside, with or
without new commits.

- no earlier review of the PR judged it;
- the head under review could not be resolved;
- the last judged review recorded no head, or no base;
- its base differs from the PR's current base (the PR was retargeted, so the
  new base can expose code no round judged);
- its head is the head under review (there are no new commits);
- its head is not an ancestor of the head under review (a force-push rewrote
  the branch);
- a merge commit lies between the two heads (the base was merged into the
  PR branch, so the diff between them holds everything the merge brought in,
  which is not the fix);
- git could not answer: the worktree lacks one of the commits, a recorded
  head is not a full commit SHA, or git failed. This one is logged as a
  warning with git's error.

Which prompt was used, and why, is recorded on the review (`round` in its
drawer) and reported: `round` under `--json`, as `{"kind": "whole", "why":
"<reason>"}` or `{"kind": "later", "last_judged_head": "<sha>"}`, and a
`round:` line in the text output of `advance` and of `ironmem autopilot
review`, such as `round: whole PR (the last judged head is not an ancestor
of this head)` or `round: later round (new commits read from <12 hex>)`. A
fallback other than "no earlier judged review" is also logged.

`follow_up` is part of the verdict schema in every round: Codex's strict
schema requires it, typed string or `null`; a Muse reply may omit it. Only
the later-round prompt asks for it, but it is accepted and posted from any
judged round. An empty or blank
`follow_up` is read as none. A `follow_up` of any other type makes the reply
no verdict. When a judged review's `follow_up` is non-empty, `advance` posts
it as a PR comment, scrubbed and cut to 4,000 characters, and opens no issue.
The comment says these are non-blocking findings that did not change the
verdict, and says so under the quoted text when the text was cut. The
review's drawer records whether the stored follow-up was redacted or cut
(`follow_up_redacted`, `follow_up_truncated`), as it does for the reason, and
the report carries `follow_up_truncated: true` when it was cut.

The comment is posted straight after the review that produced it. It is not
one comment per head: a PR retargeted to another base is reviewed again at the
same head, and that review posts its own follow-up. A failed post is reported
on the review as `follow_up_comment: {"status": "failed", ...}` under
`--json` and as one line in the text output, `follow-up: NOT posted as a PR
comment (<error>) — its text is in the review's drawer <id>, and the next
pass retries it`, and does not stop the pass. The text output does not print
the follow-up itself: read it from that drawer, or from `outcome.follow_up`
under `--json`. The error is Autopilot's own error text, which names the
command and ends with `gh`'s stderr, scrubbed. The line quotes at most 300
characters of it, on one line; `--json` carries up to 4,000. A successful
post prints `follow-up: posted as a PR comment`.

The text output also prints one `review reason (<reviewer>):` line for each
reviewer that asked for changes. If there is none, a hosted Codex objection or
a review with no verdict prints a single `review reason:` line. Each quotes at
most 300 characters. A review that must run again prints a `review incomplete`
line instead of a verdict.

#### When a follow-up is retried (#408)

A successful post is recorded against the review (a `follow-up-posted:<review
drawer id>` record beside it), and a recorded follow-up is never posted
again. Every `advance` pass that reaches an open PR — to review it or to
merge it — first posts each follow-up the PR is still owed **at its current
head**: the non-empty follow-up of a judged review of that PR at that head
with no posted record. That covers a post that failed, one a process that
died after recording its review never made, and a review recorded by the
standalone `ironmem autopilot review` command. Each is posted once, under
the issue's lock, before this pass's own review; this pass's own review
posts its follow-up as above. Such a post is reported on the issue as
`follow_up_retries: [{"review_drawer_id": ..., "comment": {"status":
"posted"}}]` under `--json` (left out when empty) and as one line in the
text output, `follow-up of the earlier review <id>: posted as a PR
comment`, or `... NOT posted as a PR comment (<error>) — the next pass
retries it`. A retried post that fails again is retried on the next pass,
for as long as the PR stays at that head; it never stops the pass. A
retried post that succeeds counts as a step against the `--max-advances` burst limit.

The head a pass lists the PR at is read before it takes the issue's lock, and
another controller can push a new head and release the lock in between. So
when a follow-up is owed, the pass reads the PR again under the lock, and
posts only if it is still the same PR at the same head. A re-read that fails
is reported as that post's failure (`NOT posted as a PR comment (<error>)`),
and the follow-up stays owed. The lock serialises controllers only: a push
from anything else between that re-read and the post is not guarded against.

Nothing is retried:

- under `--dry-run`, which posts nothing;
- once the PR's head has moved: a follow-up about an earlier head is about a
  diff the PR no longer is, and is not posted;
- for a review that did not judge (a failed reviewer process, or no
  verdict);
- for a review recorded before #408. Those carry no tracking, and #403
  posted their follow-ups inline without recording it, so retrying them
  would post a comment a second time.

The post is made first and recorded second. A process that dies between the
two, or a `gh pr comment` that fails after GitHub accepted the comment,
leaves the follow-up unrecorded, and the next pass posts it again: in that
window, and only there, a follow-up can appear twice.

The standalone `ironmem autopilot review` command posts nothing itself; the
next `advance` pass that finds the PR at the reviewed head posts its
follow-up, as above. The exception is a review that must be retried because
it has a `retry` reason (see [the review-round limit](#the-review-round-limit-404)). Its follow-up is not saved for
posting yet, so only the report shows it. Running the review again on the same
snapshot reuses the votes that were saved and settles them. If the PR or its
base changed, that follow-up is never posted. A vote reported as
`vote_not_saved` is only in that report. The command prints
the follow-up as a `follow-up (non-blocking):` entry, or as
`outcome.follow_up` under `--json`, and under it a `follow-up was cut to
4000 characters` line when the reviewer wrote more than that. In that text
output the reason and the
follow-up have their control characters removed and their later lines
indented six spaces, so reviewer text cannot be read as one of the report's
own fields.

### The review-round limit (#404)

With `--remediate`, `advance` answers a `needs_changes` review by **arming** a
fix: it stores the reviewer's findings as the issue's remediation record, and
the next `lead` tick re-dispatches the IC to address them. Once the reviewer
has asked for changes three rounds in a row on one PR (the default), `advance`
stops arming fixes and holds the PR for a person instead.

- **What counts.** The PR's judged reviews, newest first, for as long as the
  verdict is `needs_changes`. A `pass` ends the count. A review that did not
  judge (the reviewer failed to run, or returned no verdict) is skipped: it
  neither adds to the count nor ends it. A judged review still counts even if
  it was recorded without the commit it read. Each judged review counts
  separately, even at the same head: a manual re-review or a review after
  retargeting the base adds a round without requiring another fix dispatch.
  The exception is a review repeated only because the base moved, below.
  After review and focused checks, the coordinator checks for a base-only
  change on an open PR. The head, base branch name and issue requirements
  must still match. After a push, retarget or requirements change the round is
  held, as described next. A merged or closed PR reaches
  terminal reconciliation in `advance`.
- **Base-only retry.** Autopilot stores the paid evidence and reports the
  votes without counting a stale verdict or posting its follow-up. It checks
  the PR before each reviewer starts and again before the verdict counts. If
  a commit, the base branch or the issue text changed after the last vote, the
  round is held and its verdict does not count. If a vote or a check
  result could not be saved, or a reviewer or check was cut off, every review of
  that commit is held for a human until the next push.
  Until a round is fully judged, each reviewer’s latest unanswered objection or
  unverified finding goes to the next local review as context. That
  survives a new base or head, but not changed requirements, base branch or
  policy.
- **Review tier.** At one head the tier never drops, however often the base
  moves or the issue is edited. Risk that a reviewer reported counts for the
  rest of the PR, including after a push, a retarget or a change of review
  settings.
- **Unverified findings.** If a passing vote reported a correctness or
  security finding that no check confirmed or ruled out, Autopilot holds the
  PR for a human instead of retrying. The hold covers every later review of
  the PR, including after a push, until a check named in the finding settles
  it. Autopilot runs
  those checks again when there is room in the five-check limit. A finding
  that names several checks needs all of them to pass in one review, or one to
  reproduce it. A finding that names no check holds until a person merges the PR.
  A finding from a vote that asked for changes holds a later pass only at the
  same commit, since a push is the answer to it. A finding in
  the `other` category does not hold. A check is matched to a finding by name
  only (#491).
- **A PR that keeps changing.** When three reviews in a row of one head are
  set aside because the base moved or the issue was edited, the third is held
  for a human. Any change under the third counts, a push included. The hold
  reads as missing evidence, and the report says the PR or its base changed
  too often. Requeuing the issue starts a new review and a new count. Without
  `--merge` the hold is only rehearsed, like any other.
- **One round, not two.** If a review that asked for changes is repeated for
  the same head only because the base moved, and asks for changes again, the
  two count as one round toward the limit.
- **`retry`.** A review that could not be settled has a `retry` object with a
  `detail` and one of these reasons: `base_moved`, `pr_changed`, `pr_not_open`,
  `snapshot_unread` (the last GitHub read failed), `interrupted` (a check, a
  read or a write failed after a reviewer had started) or `vote_not_saved`
  (the report has the only copy of that vote). A retry on the same snapshot
  reuses saved votes.
  Standalone `review` then prints the report and exits nonzero, including
  with `--json`.
  `advance` stops the issue there and records the retry in `problems`, except
  `pr_not_open`, which the
  merge step reports as the PR's final state, and can exit successfully. Hosted
  Codex feedback is keyed to the head and may be reused. Fetch the new base
  before retrying. Each new snapshot can incur new charges under the existing
  daily and per-pass limits, even at the same head. The remediation round
  limit does not cap these retries. The final merge and remediation guards
  still recheck the snapshot because the base can move again after this read.
- **The limit.** `--max-review-rounds <N>` on `ironmem autopilot advance`.
  The default is 3 and the minimum is 1; `0` is refused. Only `advance` takes
  it, because only `advance` arms fixes; without `--remediate` it has no
  effect.
- **At the limit.** No fix is armed, and a remediation record still stored
  for the issue is cleared, so nothing is dispatched and no further fix is
  paid for. `advance` posts one comment on the **pull request**, headed
  "Autopilot: PR #<pr> is held for a human after <rounds> review round(s)".
  Under the headline it says the fix loop has not converged, lists
  ``- **Round <n>** at `<sha>`: <reason>`` under "What the reviewer said"
  (newest first, the newest ten, with a count of any older rounds left out),
  and ends with the label and how to resume. Each reason is scrubbed,
  flattened to one line, cut at 500 characters and shown as code, so reviewer
  text cannot hide or reformat the rest of the comment; a round with no
  recorded reason says so. The issue is moved to `agent:blocked`, and the hold
  is recorded with the reason `review_rounds_exhausted`. While the issue
  stays `agent:blocked`, `advance` does not pick it up again, so no second
  comment is posted.
- **Posted even without `--merge`.** Without `--merge`, `advance` rehearses
  every merge decision (runs every check, writes nothing to GitHub) except
  this hold, which it posts for real. A PR found merged or closed at the
  limit is still only rehearsed. `--dry-run` writes nothing and skips the
  limit entirely, so it shows the ordinary `needs_changes` hold and cannot
  preview this one.
- **What the pass prints.** `review rounds EXHAUSTED (<rounds> consecutive
  NEEDS CHANGES, limit <limit>) — no fix armed; the PR is held for a human`,
  and without `--merge` a `(posted for real: …)` line naming what was
  written. Under `--json` the remediation is `"arm": "round_limit_reached"`
  and the merge result has `"rehearsed": false`. Nothing reports the running
  count before the limit is reached.
- **Against the attempt cap.** The attempt cap is checked first and is
  unchanged. If a pass reaches both, the cap's hold wins: the ordinary
  `needs_changes` hold, commented on the issue rather than the PR, and only
  rehearsed without `--merge`. With the defaults (3 rounds, a cap of 5) the
  round limit comes first unless the first two fixes took five or more
  attempts between them. A hold at the attempt cap does not reset the round
  count, so after `autopilot retry` a PR that already has the limit's worth of
  consecutive `needs_changes` rounds is held at the round limit on its next
  pass; re-labeling after that hold starts the fresh count.
- **Resuming.** Remove `agent:blocked` and label the issue `agent:ready`. The
  count restarts from zero: only reviews recorded after the hold count. If the
  PR's head has not moved, the next pass arms a fix for the findings already
  on it; if a commit was pushed, the next pass reviews it first, and that
  review is round one.
- **What to do with a held PR.** Read the rounds in the comment. If one
  approach keeps failing, fix the branch yourself or close the PR.
  Re-labeling without a push gives the IC another full set of rounds on the
  same findings. A commit you push is reviewed as round one, but the PR will
  then not auto-merge, because Autopilot trusts the gate only at a commit its
  IC took green.
- **If a write fails partway.** The comment is posted first, then the label,
  then the hold is recorded. A failed label write leaves the hold unrecorded,
  so the next pass holds again and retries the label without posting the
  comment a second time. The pass reports the failure as a problem. If the
  label is applied but recording the hold fails, the issue is `agent:blocked`
  with no recorded hold, so a later re-label holds again at once, with a
  second comment, before the count can restart.

There is no "rethink" dispatch: the hold hands the approach to a person.

## Review policy and evidence

`review` and `advance` choose a tier from the full PR diff and issue requirements. The selected reviewer defaults to Muse. Set `MUSE_API_KEY`, `CODEX_API_KEY` or `ANTHROPIC_API_KEY` for each local provider you use. Every role gets a fresh session. A required Opus review needs Claude and its key even when you select Muse or Codex. The [structured review guide](autopilot-structured-review.md) describes the isolated environment.

| Tier | Required reviews | Verification and merge |
| --- | --- | --- |
| Standard | One selected reviewer | Verify correctness and security findings even on a pass. The normal merge guards still apply. |
| Thorough | Claude Opus replaces the selected reviewer, and the report names the reviewer it replaced. A completed review that raised the tier is retained. | Run focused checks. A missing check blocks approval. |
| Deep | Opus plus the selected reviewer, with two independent sessions for `--reviewer claude` | Run focused checks. A human must merge on GitHub even after unanimous passes and approval. |

For example, review a PR and rehearse its merge with the same policy.

```sh
ironmem autopilot review owner/repo 17 --pr 42 --path . --class documentation --reviewer claude --json
ironmem autopilot merge owner/repo 17 --pr 42 --path . --reviewer claude --gate-green --dry-run
ironmem autopilot advance --repo owner/repo=. --reviewer muse --focused-check checks::rollover --toolchain-bin /opt/rust/bin --remediate --merge
```

Assert `--gate-green` only for a verified green head. Standalone merge needs the checkout and the same reviewer, model and policy settings as review. It never starts reviewers. If the last review is unfinished, it stops with an error and leaves labels alone. Review and advance charge for new sessions. Use `--daily-budget-usd`, `--max-unpriced-reviews-per-day` and `--max-review-budget-usd` to limit admissions and Claude spend. Budget deferral leaves the issue ready. A missing required role cannot silently fall back to a different model.

- `--minimum-tier standard|thorough|deep` and repeated `--sensitive-path` options raise the floor. Use repository-relative paths. `--model` selects the primary reviewer model. `--opus-model` requires the supported deployment.
- `--review-timeout-secs` and `--verification-timeout-secs` default to 1200. The verification deadline covers the whole batch. Reviewers may propose up to five additional checks. Supply an absolute trusted `--toolchain-bin` with Cargo, rustc and rustdoc. [Focused checks](focused-checks.md) need an approved `cargo test` or `cargo test --workspace` gate. Repeat `--focused-check` to request more checks. They apply to every PR in that pass.
- A named test can reproduce a defect but cannot establish identical test source on the next head. For automatic replay supply a trusted temporary test such as `--focused-check '{"name":"rollover","file":{"path":"tests/rollover.rs","source":"#[test] fn rollover() { assert_eq!(days::across_midnight(), 1) }"}}'` for a project with that function. Autopilot creates the new file only in the private checkout. Check project code and test source before execution. A private checkout is not a sandbox for untrusted code.
- `--remediate` prioritizes reproduced defects in the 1,200-character brief, including location, expected and observed results, check command and outcome. For oversized findings, use the brief’s `get_drawer({"id":"..."})` reference with the IronMem MCP server to read the scrubbed report. The ID is also available as `evidence.drawer_id` in JSON. The report omits temporary test source. Review reasons are capped at 4,000 characters and mark any truncation. Later reviewers see a quoted excerpt even without MCP. Hosted comments are included whole or omitted. When the report or brief marks hosted evidence as truncated, read the original review comments on the PR. Before arming a fix, Autopilot rechecks the open PR, branch, head and full snapshot under the issue lock. The original replayable check must pass on a later head. A missing artifact requires human review. Infrastructure failures and reviewer disagreements alone never request a fix.
- The text report, `--json` evidence, stored assessment and merge record, and hold comment show tier reasons, actual and requested models, reviewed commits, verdicts, costs or unpriced status, findings, check results, missing work and decision. Hold comments are bounded. Use the stored assessment round for the full record. A satisfied evidence decision alone grants no merge authority.

### Upgrading an existing review

1. Before running `advance` or `review`, refresh the trusted checkout. For
   scheduled runs, fetch from the operator-approved remote before each pass.
   If an object is missing, use the two commit IDs printed in the error
   with `git fetch --no-tags REMOTE BASE_SHA HEAD_SHA` in that checkout.
   Replace `REMOTE` with the trusted remote. Autopilot does not choose a
   network remote from the implementation checkout. Retry once both objects
   are available.
2. A legacy verdict alone cannot authorize a merge. Run a new review using
   the same database and the intended policy. Use standalone `review` for a
   manually prepared PR. `advance` needs a ready issue, an approved gate and
   a recorded successful attempt. Resolve any hold before requeuing a blocked
   issue with `agent:ready`. Allow for reviewer charges
   and set up the required credentials and focused checks described above.
   Read the local warnings for the issue, PR and validation error or JSON
   location. Restore a damaged evidence history from a verified backup before
   retrying.
3. For standalone merge, set `--path` to the checkout mapped by `advance --repo`
   or used by `review`. Reuse the same database, reviewer, models,
   minimum tier, sensitive paths, focused checks, toolchain directory and
   verification timeout. Keep repeated options in the original order. Add
   `--gate-green` only for a verified green head.
   Rehearse with `--dry-run` and inspect the evidence before requesting a real
   merge. Check `--strategy` and `--delete-branch` before proceeding. A human
   must merge Deep PRs on GitHub.
4. A review finished under an earlier policy version is done, and paid for,
   again. What it reported still counts. `advance` does that itself. Before a
   standalone `merge`, run `review`, or the merge holds for a human.
5. A review left unfinished by an earlier version may be held for a human once,
   because its findings are now checked across every review of that head.

### Hold order and recovery

Autopilot first recognizes merged or closed PRs and enforces the review-round limit. Next it compares the latest assessment to the live snapshot and recomputes the evidence decision. A failed live snapshot read reports an error and leaves labels alone. If only the base tip moves during `advance`, the issue stays queued for a fresh assessment on the next pass, unless no check could verify a finding on a passing vote. If a pass arms a fix and the merge guard then finds the PR changed, or cannot read it, the pass withdraws that fix. The next pass arms it again if the review still applies. A fix from any pass is also withdrawn once its PR closes, merges or is replaced by another, or once every reviewer in a newer review of the same or a later commit passes it, unless the Lead has tried the fix and the later commit is not green yet (hosted Codex reviews do not count, and a fix for a defect that a check reproduced stays until the next push). If that review asks for something different, the fix gets the new findings and keeps its attempt count. In JSON these are `remediation.arm` values `withdrawn` and `refreshed`. If the Lead stopped before recording a paid attempt at a withdrawn fix, the fix is kept as ended. The next `run` for that issue records the attempt, deletes the fix and starts nothing new. `advance` waits for that before it reviews or merges, also after `remediate --clear`. A hold is only rehearsed while a fix for a defect that a check reproduced can still run. An error late in a pass is listed in `problems`, and `advanced` still shows the review, follow-ups or fix completed before it. Changes to the base can require another paid review even at the same PR head. A stale head, retarget, missing or broken evidence reference, disagreement, skipped or inconclusive verification, or a Deep human requirement holds the PR. A real hold comments once and sets `agent:blocked`, preserving `agent:exhausted`. Re-adding only `agent:ready` at the same settled snapshot reuses that assessment (unless the PR or its base changed during that review, which needs a new paid one), restores the hold without duplicate billing or comment, and does not consume another advance slot. Incomplete work may retry a missing role up to three times, counting the initial attempt. Completed roles are reused.

If stored evidence is unreadable, a new push or label change cannot repair the missing records. Stop the affected automation and preserve the current database. Recover the complete review history from a verified backup that includes all recorded reproductions and check artifacts. Verify that history before requeuing. If no complete backup exists, keep automatic merging disabled for that PR and have a human review the full change and prior findings. Never delete the assessment to reset a failing check.

A human merges Deep changes on GitHub. Autopilot tracks real Deep holds locally, including disagreement, missing evidence and inconclusive checks. The next pass checks those PRs independently of the ready and open listings. When GitHub confirms the same PR and branch merged with no open successor, `advance --merge` records the landed commit and clears the labels. It cleans up the worktree only at the tracked green head, and only once every paid attempt is recorded. Otherwise it keeps the worktree and prints how to record the attempt. If another PR is open on the branch by then, the labels and worktree are left for that PR. At any tier, if a human merged another commit, Autopilot preserves the checkout and records no green gate for the new head. A closed, unmerged PR leaves the watch list without changing labels. Reopening and requeuing the same PR restores its watch when the hold is applied again. If clearing labels fails, the next pass confirms the same PR is still merged before retrying cleanup. It neither repeats the landing comment nor attempts another merge. Standalone `merge` also recognizes an already merged PR, even if the assessment is unavailable. A blocked issue stays outside the ready listing until requeued.

For eligible assessments the green gate, successful passing aggregate, matching low-risk class, draft, head and base checks still apply. Autopilot reads branch protection and approval before mergeability and GitHub check status. Only a missing branch approval by itself leaves a ready issue ready. `advance` checks before it opens a PR, before a review, after it and just before a merge that the issue is still open and `agent:ready` and that the repository's gate is still approved. Except before it opens a PR, it also checks that this is the gate the commit passed. After you approve another gate, `advance` waits until [`regate`](#resolve-a-base-conflict-on-an-open-issue-pr), or the attempt at an armed fix, has passed it. If the commit fails it, push a fix and run `regate` again. A success recorded by an older version does not name its gate. It counts only if no gate was approved since. If a check fails, `advance` leaves the PR alone and says so in `problems`. A PR that a person merged meanwhile is still recorded. A `merge` run by hand skips this check. A real merge pins the reviewed commit with `--match-head-commit`. GitHub cannot pin the base, so Autopilot compares the full snapshot once more just before merging. A base that moves after that read is not caught. To close that gap, require branches to be up to date before merging in the branch protection rules.

## Review snapshot policy v2

`Snapshot::resolve` reads the live base branch tip, PR head and issue title
and body in one GitHub GraphQL query. Resolve again before acting on
evidence. Reuse it only on exact equality of the whole `SnapshotKey`.
This includes the repo, issue and PR numbers, base branch, base and head
commits, unique merge base, SHA-256 of the requirements, policy version
and minimum tier plus the evidence configuration digest. Both commits must exist in the local source. Missing
objects, ambiguous ancestry, unreadable inputs and an empty diff yield
`Incomplete`. Stop before dispatch in those cases.

Each Git call has a five-minute deadline (30 minutes for checkout) and a
16 MiB cap per output stream. Preflight refuses diffs over 10,000 files
or 250,000 patch lines, including headers. It never tiers a truncated diff.

Call `Snapshot::checkout` separately for each reviewer and each check. Keep
the guard alive until all descendants exit. Each copy has detached HEAD at
the pinned commit, private objects and refs, disabled hooks and no remote.
This copies history for each invocation. Budget disk space accordingly.
Submodules remain uninitialized and Git LFS pointers remain pointers. Hold
if verification requires their external content. Checkout rejects absolute
links, dangling links and links resolving outside the copy. The error names
the offending link. Reviewers and checks
still need separate process restrictions, including protection from
repository-supplied instructions, configuration and hooks. Dropping the guard
attempts removal on success and error. A forced kill, concurrent writes or
a filesystem error can leave a temporary directory. Persistent removal
failures during drop log the directory path.

The selector uses the entire merge-base-to-head diff. It checks both
names of a rename, modes, hunk headers and added and removed lines. Size
counts a rename as one file and a replacement as both removed and added
lines. Byte limits count changed line content, excluding line terminators.
The highest tier wins.

- **Standard** requires one file with at most 50 changed lines and 8 KiB of
  changed content. Candidates are Markdown, reStructuredText or AsciiDoc
  outside test and instruction paths, or a new nonempty test without
  weakening markers. A test can qualify in a `test/`, `tests/` or
  `__tests__/` directory if it is Rust or named `test_*.py`. Other
  recognized test names are `*_test.go`, `*_test.py`, `*.test.js`,
  `*.test.ts`, `*.spec.js` and `*.spec.ts`. Only documentation-to-documentation
  renames qualify by path alone. A byte-identical runtime rename may
  enable execution, for example by moving a file to `build.rs`.
- **Thorough** covers two or more files, over 50 changed lines or 8 KiB,
  runtime or ambiguous changes, recognized manifests and locks, hidden
  paths, instruction files such as `AGENTS.md`, agent, prompt, command,
  skill and fixture directories, existing test changes, potential test
  weakening, unusual modes, symlinks and submodules. Issue requirements
  containing `runtime`, `behavior change`, `weaken`, `remove assertion`,
  `disable test`, `manifest`, `lockfile` or `interacting` also set this floor.
- **Deep** covers more than 20 files, 500 changed lines or 256 KiB,
  binary or non-UTF-8 patches and sensitive markers in either path, changed
  text, hunk context, moved content or issue requirements. These include
  authentication, billing, permissions, personal data, migrations,
  concurrency and sensitive configuration such as `.env` and
  `.github/workflows/`.

The complete path, weakening and sensitive marker lists are in
`crates/ironmem/src/autopilot/tier.rs`. The case-insensitive checks can
overclassify benign text and miss project-specific names. The minimum
tier can be raised with `--minimum-tier`. Reviewer risk raises the floor to Deep for security and Thorough
for dependency bumps, logic, protocol or public API changes. Other risk
classes leave the selected tier intact. Bump the policy version when
changing these rules.

## The auto-merge envelope

A PR auto-merges only when every one of these holds:

- The repo's approved gate is green.
- The live assessment satisfies the selected tier, all required reviewers pass, and no required verification remains unresolved.
- The diff's own risk class — as the reviewer classifies it, not as the
  Lead dispatched it — is one of the four low-risk classes above.
- The reviewer's classification of the diff matches the class stored on
  the review that `advance` recorded the first time it reviewed the PR's
  current commit against its current base (see above — captured once, from
  whatever `risk:*` label the issue carried at that moment, and not re-read
  from the issue on any later pass). A mismatch always holds for a human,
  even if both classes happen to be low-risk, because a diff that
  reclassifies itself mid-flight is exactly the case fail-closed exists for.

Everything touching `logic`, `protocol`, `security`, or `public_api` opens a
PR and waits for a human regardless of what the reviewer says. In the
`advance` workflow — the only path that runs unattended — applying a
`risk:*` label is the authorization for auto-merge: the dispatch class comes
from the issue's label by way of `advance::dispatch_class`, and no flag
grants it independently of the label.

**The two standalone subcommands are the exception**, and they are operator
tools rather than part of the unattended loop.
`ironmem autopilot review --class <class>` takes the dispatch class as a
*required argument* and never reads the issue's labels, and
`ironmem autopilot merge` then decides on the class that review stored
(`merge::evaluate` hands `review.dispatch_class` to `decide_merge`) without
reading a `risk:*` label either. So a human who runs
`review --class documentation` and then `merge` can merge a PR whose issue
carries no `risk:*` label at all. The label rule bounds what Autopilot may
merge on its own; it does not bound what an operator can authorize by
typing the command.

## What spends and what is irreversible

- `--merge` (on `ironmem autopilot advance`) is the one irreversible action
  in this subsystem — it executes `gh pr merge`. It is opt-in: without it,
  `advance` still opens PRs and runs reviews, but every merge is rehearsed,
  not executed. The one merge-step outcome still written without `--merge` is
  the review-round-limit hold under `--remediate` (see *The review-round
  limit*).
- `--dry-run` (on `lead`, `advance`, `merge`, `exhaust`, `ask`) makes no
  GitHub writes — no `gh pr merge`, no label edit, no comment. That is not
  the same as writing nothing at all: `merge` still persists a rehearsal
  record to the local database (verified by
  `a_dry_run_is_recorded_as_a_dry_run`), tagged `dry_run: true` so it can
  never be read back as an executed merge. Nothing it records is visible
  outside Autopilot's own storage. A dry run may also finalise the exit
  record of an invocation that was awaiting a quiet worktree, so that
  invocation can complete on the next real run.
- `--advisor` (on `lead`), implementation dispatches, and the reviewer
  invocation `advance` runs
  both spend real money. `--advisor` is off by default; every judgment it
  makes degrades to mechanical behavior (dispatch as the fallback class,
  keep the mechanical redirect text, escalate without a drafted question)
  when it's off, refused, or fails.
- The daily budget ceiling (`--daily-budget-usd`) tracks known-price IC
  dispatches and advisor calls in one shared dollar ledger — but **it does
  not bound an unpriced reviewer, or a Codex, Muse or Agy implementer, by
  dollars**. (A Codex, Muse or Agy dispatch can still pause when other priced
  spend plus the $2.50 default ceiling exceeds it; see *Supervised
  implementation bounds and accounting*.) Muse and
  Codex reviewers report no `total_cost_usd`, so every reviewer invocation is
  banked as *unpriced* spend (`unpriced_review_count`) rather than added to
  the dollar total; a
  reviewer-only workload can run indefinitely under a `--daily-budget-usd`
  that never sees it move. What actually bounds the reviewer is
  `--max-unpriced-reviews-per-day` (default 20) — an invocation-count
  ceiling, not a spending ceiling. Do not rely on `--daily-budget-usd` to
  cap reviewer cost; size `--max-unpriced-reviews-per-day` instead.

## Resolve a base conflict on an open issue PR

When a successful issue branch conflicts with its base, a human can resolve
it without waiting for a reviewer finding or spending another IC attempt.

1. Stop other work on the issue. In the existing linked Autopilot worktree,
   fetch the PR base, merge it into the issue branch, resolve conflicts,
   commit and push. Leave the worktree clean. The new head is still unverified.
2. Inspect the pushed changes and build scripts. **Only run this on trusted
   code.** Gate commands execute as you and can access your credentials.
   The runner strips Git overrides, shell startup files, exported shell
   functions and inherited Bash options such as `noexec`.
   Use the original checkout for `--path` and the same database and worktree
   root as `lead` or `run`. For example, for issue 415 in `owner/repo`:

   ```sh
   ironmem autopilot regate owner/repo 415 --path /path/to/repo --worktree-root /path/to/worktrees
   ```

3. After success, resume `advance` as usual. If a merge hold set
   `agent:blocked`, resolve the hold and restore `agent:ready` first.
   The normal review rules still apply, including whole-PR review across
   a merge commit. `regate` neither reviews nor merges, and changes no labels.

After you approve another gate for the repo, steps 2 and 3 also let a PR that
passed the old gate go on.

`regate` takes the issue lock and requires a prior success, no outstanding
dispatch or active remediation, and exactly one open same-repo PR for the
issue branch. The linked checkout must match that PR head before and after
the gate. Each currently approved command runs in order in a separate
`/bin/bash -eo pipefail` process with output on stderr. The repo wall-clock
timeout applies per command, defaulting to one hour when unset. A failure,
timeout, changed gate, dirty checkout or moved head leaves the recorded SHA
unchanged. The command also refuses to reactivate an old remediation by
returning to its original commit. On Unix, Ctrl-C stops the running gate
process group before the issue lock is released. After another push, run
`regate` again for the new head.

## Human recovery paths

- **`agent:blocked`** resumes on its own *only* when a marked question was
  posted there, which today means `ironmem autopilot ask`: `lead` polls
  every such issue for a comment newer than that question, and flips it back
  to `agent:ready` the moment it finds one. A **merge hold** also sets
  `agent:blocked`, but posts no marked question, so this poll never resumes
  it: resolve what the hold names, then re-label the issue `agent:ready`
  (removing `agent:blocked`). The one merge hold that leaves an
  `agent:ready` issue's labels alone is a missing approval — see *Branch
  protection* below.
- **A supervisor escalation is not this round trip, and sets no label at
  all.** When an issue's attempts keep failing the same way and a redirect
  fails the same way too, `lead` posts an escalation notice
  (`render_escalation_comment`) that carries Autopilot's comment marker but
  deliberately **not** the question marker, and flips nothing: the issue
  stays as it was. Replying to it does not resume the work — the notice
  names the command that does, `ironmem autopilot supervise owner/repo
  <issue> --clear-escalation`. The reasoning is in the code: what was
  escalated is an approach the supervisor has already proved does not
  converge, so an answer is not enough to restart it.
- **`agent:exhausted`** never self-resumes. The only escape is
  `ironmem autopilot retry owner/repo <issue>`, which **forgives** attempts
  made so far rather than zeroing the attempt counter — the counter also
  numbers the attempt history an IC's prompt is built from, so resetting it
  to zero would relabel that history rather than clear it. `retry` also
  flips the issue back to `agent:ready` unless `--no-label` is passed, and
  leaves a still-`agent:blocked` issue alone rather than pulling it back
  into the queue out from under an open question — **but only when
  `agent:exhausted` is absent.** `eligibility` returns `Exhausted` on sight
  of that label, before it ever considers `agent:blocked` (labels.rs:161),
  so an issue carrying both does not trip `retry`'s blocked guard and the
  exclusive move to `agent:ready` takes the blocking label with it. The same
  exclusivity runs the other way: `ask` moves an issue to `agent:blocked`,
  which clears `agent:exhausted`. Forgiving attempts and removing labels are
  separate acts, and only the first is what `retry` promises.
- **A Codex, Muse or Agy hold** (a dispatch that restart recovery could not prove
  finished) is released with `ironmem autopilot clear-dispatch owner/repo
  <issue>`, once you have stopped any Lead or `run` on the repo and confirmed
  nothing is still working on the issue. *Supervised identity, restart
  recovery, and supervision limits* has the checks it makes.
- **An unreadable dispatch state** (deferred as `dispatch_state_unreadable`) is
  released with the same `ironmem autopilot clear-dispatch owner/repo <issue>`.
  Its harness is unknown, so it refuses while anything could be the issue's
  work: a process naming a path in the issue's Autopilot invocation directory,
  an ambiguous `codex exec`, `agy` or `muse exec`, a process table it cannot read, or
  the issue's Claude IC (`ic-<owner>-<repo>-<issue>`), either listed in Claude's
  registry or named with `--name` on a running process. An unreadable Claude
  registry alone does not refuse, since the process table settles a running
  `claude`. What the drawer still says is used too: with its invocation
  artifacts, it refuses while the recorded root, process group or a recorded
  descendant runs, or the process-identity file cannot be read; with its
  worktree, while any of your processes started since the invocation began has
  its working directory there. That includes a shell of your own opened inside
  the worktree after the run started: the refusal names its PID, so close it or
  `cd` out of the worktree and run the command again. Before you run it, still
  check that worktree for leftover processes yourself: a drawer that names
  neither cannot be checked that way. It also cannot tell whether a finished
  invocation was still waiting to be recorded, so that last attempt may go
  uncounted in lineage. The drawer is deleted only if its content is still byte
  for byte what was checked. The command prints why it could not be read and its
  raw content (secrets scrubbed, cut at 4000 characters; `--json` gives
  `reason`, `raw_content` and `raw_content_truncated`), so the evidence is not
  lost. Lineage, attempt counts and spend stand.
- **A stored cut that is no longer a commit** stops the run with this error:

  ```
  branch.<branch>.ironmemCut is `<value>`, which is not a commit in <repo>; unset it with `git config --unset branch.<branch>.ironmemCut` to record the cut again from the branch's history
  ```

  The value is quoted escaped and cut to 80 characters. Run that `git config
  --unset` in the repo. The next run records the cut again from the branch's
  reflog, or from its merge base with `--base` (see *The cut is fixed once*).
- **To stop the commit-signing guard on one branch**, follow *Stop the guard on
  one branch* under *Commit signing*.
- **`ironmem autopilot ask`** is not a manual arm of something `lead` also
  does on its own: it is the *only* caller of `ask_human` outside tests.
  Blocking an issue on a question happens when an operator types that
  command and at no other time. **`ironmem autopilot exhaust`** is
  different: `lead` closes out an issue at its attempt cap on its own, and
  the command is the manual arm of that same close-out.
- **A PR held at the review-round limit** (a comment on the PR headed
  "Autopilot: PR #<pr> is held for a human after <rounds> review round(s)"
  that lists each round) resumes when the issue is re-labeled `agent:ready`
  (removing `agent:blocked`). That starts a fresh count of rounds; see *The
  review-round limit*. To stop for good, leave it `agent:blocked` or drop
  `--remediate`.

## Branch protection

Where the PR's base branch requires an approving human review, the merge
holds as `HumanApprovalRequired` and the human is notified — Autopilot
is not the reviewer of record for that requirement and cannot satisfy it
itself. There is no bot bypass.

**Approving the pull request is all it takes to resume this.** This hold,
unlike every other merge hold, does not move the issue to `agent:blocked`:
the issue keeps `agent:ready`, so it stays in `advance`'s listing, and each
`advance --merge` pass re-reads the PR's `reviewDecision`. Once a human
approves, the next pass merges it — provided nothing else has changed, since
every other guard (the PR is open and not a draft, the review and the gate at
the current head, the base, mergeability) is still checked — with no label
edit and no comment needed. The hold comment is posted once per distinct hold;
while the approval is outstanding, later passes re-read the PR, say nothing
new, and do not spend the `--max-advances` burst limit on it. To take the
issue back instead, label it `agent:blocked`.

That holds only for an issue `advance` tracks: its repo's gate is approved
and Autopilot has recorded a successful attempt on it. A PR prepared by hand
and taken through `ironmem autopilot review` and `ironmem autopilot merge`
has no recorded success, so `advance` skips it as `NoSuccessYet` whatever its
labels. After approval, repeat the standalone merge with the original
checkout, database and review policy. Assert `--gate-green` only after
verifying the gate on the current head.

A human who **requests changes** is not an approval pending: GitHub then
reports `CHANGES_REQUESTED`, nothing in Autopilot will make the change asked
for, and the hold moves the issue to `agent:blocked` like any other, with a
fresh comment. A **transient** read — `mergeStateStatus: UNKNOWN` just after
the approval, or a protection endpoint that fails — is a different hold
(`PrNotMergeable`, `ProtectionUnknown`) and also sets `agent:blocked`, as
documented under `mergeable_state_permits`: re-label the issue `agent:ready`
once GitHub answers again.

(Before #346 this hold set `agent:blocked` like the others, and because
`agent:blocked` resumes only on a comment after a marked question, an
approval never resumed it. An issue parked that way by an older binary still
needs the manual step: make `agent:ready` its only `agent:*` label. `labels`
never rewrites an existing label, so a repo whose `agent:blocked` was created
earlier keeps the old description, which said it resumes on any newer human
comment.)

## Operational limits and retained evidence

The default Muse reviewer is **not an OS-confined read-only process**.
`--disable-write` blocks its non-shell write tools; measured shell writes can
still succeed. The post-review tracked-tree/HEAD check rejects visible checkout
changes, but cannot detect ignored-file writes or reads/writes outside the
checkout. Its private prompt and scratch directory are owner-only, and its
child environment removes `GH_TOKEN`, `GITHUB_TOKEN` and `SSH_AUTH_SOCK`.
Other inherited variables, operator files and output channels remain exposed.
This release retains that operator-equivalent trust as an explicit risk:
use the Codex read-only reviewer or an external OS sandbox when those
permissions are unacceptable for unattended review or auto-merge. These
mitigations do not close the missing-confinement finding.

Implementers intentionally retain the operator's authority and credentials
needed for commits, signing and pushes. Run only trusted issue/repository
content, or put the entire controller in an external sandbox. Process markers
are conservative liveness evidence, not authenticated executable/UID identity:
a local user who copies a marker can cause a denial of service by holding an
issue. Birth authentication is required for cleanup signals; on non-Linux
systems the documented birth-check-to-signal PID-reuse window remains.

Invocation `prompt.md`, `journal.jsonl` and `stderr.log` contain **unscrubbed**
issue/tool output, potentially secrets. They are owner-only, not protected
from another process running as the operator, and may enter repository
backups. Archive with care. Old UUID invocation directories for a finished
issue are pruned only when a later recorded outcome/release runs, once their
directory mtime is **more than 14 days** old. The currently named/just-recorded
invocation is kept; clear-dispatch itself does not erase that evidence.
Exactly 14 days, future mtimes and unreadable ages are retained (an unknown
age is warned about). This is opportunistic cleanup, not a deletion deadline.

Liveness reads can finalize an `awaiting_quiet` exit record after fresh process
and worktree checks. Consequently queue/status/reconcile and **Lead dry runs**
may finalize this evidence, despite buying no calls and writing no dispatch,
lineage, budget or GitHub state. The quiet check and record rename are not
atomic with a new process entering the worktree; this supervisor is not hostile
fork containment. Additive exit-record fields deliberately make old strict
readers hold; do not downgrade with pending invocations. Finish or clear them
using the writing version first.

Run one Lead per shared budget/concurrency domain when strict global caps
matter. The queue concurrency cap is a **plan-time** count, so simultaneous
Leads admitting different issues can exceed it. Dispatch dollar/unpriced
reservations are transactional, but review/advice admission still checks the
daily ledger before launch and records afterward: overlapping callers can
overshoot their review/advice count or dollar ceiling. Supervision updates
now serialize in an immediate transaction; external GitHub notification and
advisor calls are still outside that transaction and are not exactly-once.

Liveness performs repeated state/identity/exit reads and process-table scans
across reconcile, queue and release. Per-tick memoization and dedicated
reservation lookup indexes are deferred: a cached answer must not authorize
cleanup/adoption after state or process evidence changes. Long runs use a
slower observation cadence; quiet scans poll once per second. Kernel ownership
and birth are re-read rather than cached across quiet scans because PIDs and
credentials can change. Budget reservation lookup scans historical daily
ledgers without a lifetime cutoff so a long-held invocation's reservation is
not silently forgotten; corrupt drawers are warned and its reported count is
a lower bound.

The present harness table couples invocation recovery with unpriced budget
accounting. Adding a priced recovering harness requires separating recovery,
pricing, native budget enforcement and inherited environment capabilities;
`recovers_invocations()` alone is not a pricing contract. Public process-source
and dispatcher traits are trusted library integration seams, not hostile-input
boundaries. `Worktree` values supplied by a library caller must come from
`ensure_worktree` (absolute checkout path, valid branch and recorded cut).
Unknown/legacy dispatch labels remain readable for compatibility but the queue
defers unknown labels instead of treating them as resumable.

### Claude completion holds

When a bounded Claude dispatch exits but a descendant keeps stdout/stderr open
past the five-second drain grace (or the post-exit output cannot be read), the
run parks as `paused-completion-unproven`. It returns implementation-in-flight,
records one unpriced dispatch, and consumes no attempt. The queue defers it as
`completion_unproven`; later runs, provisioning, advance review/merge and
automatic settled-state release leave it held even if the Claude registry is
empty. Inspect and stop leftover tool processes, then explicitly run
`ironmem autopilot clear-dispatch <repo> <issue>` (it refuses while any
leftover could still be the issue's work). No signal is
sent to a possibly reused PID/group as a shortcut. This hold does not replace
the wider Claude process-observation work tracked in #368.
