# Focused verification (Autopilot #459)

This is a library for the future review coordinator. The live review, advance
and merge paths are unchanged. Once wired in, a required skipped or
inconclusive check holds the PR for human review. That includes dependency
and test-only changes that might previously have merged automatically.
A reproduced finding needs remediation even if a reviewer voted pass.

## Approval and selection

The controller supplies the current approved GateConfig for the snapshot's
repo and converts a finding into a typed Check. Reviewer prose and proposed
commands are never executed. Version 1 recognizes only the complete strings
`cargo test --workspace` (preferred) and `cargo test`. Existing approvals
of these commands cover the narrowed selector without another setting.
Other repositories need operator approval of a supported whole command
through the existing gate configuration. A pending, mismatched or unsupported
gate gives Skipped. There is no shell or user-supplied argument list.

For example an approved workspace gate becomes
`cargo test --workspace --test rollover --message-format=json --no-fail-fast midnight -- --exact`.
The runner adds the target only for a new root integration test
`tests/rollover.rs`. Use a single ASCII Rust identifier for its stem
(up to 100 bytes) and a fully qualified name like `days::midnight`
(up to 256 bytes). Source is limited to 64 KiB. The tests directory must
be real and the file must be new. Workspace members with no root integration
target need an existing named test. Cargo must report exactly one test executable built from the generated source. Continuing after failure exposes
duplicate names and unrelated failures across targets.

## Provisioning and trust

Run only on a **trusted repository with trusted generated code**. A detached
snapshot clone is not a sandbox. Network access is allowed for public
dependencies. Supply an absolute, administrator-managed toolchain bin directory
containing real cargo, rustc and rustdoc binaries, with system build tools
in /usr/bin and /bin. Provision that toolchain read-only to the worker account.
No rustup shims or shared writable caches are needed. Run as a dedicated
unprivileged user without access to controller secrets. Same-user filesystem
access, network access and deliberately escaping process supervision require
external isolation. There is no disk quota imposed here.

The Unix runner clears the inherited environment, closes stdin and sets only
PATH, HOME, TMPDIR, CARGO_HOME, CARGO_TARGET_DIR, RUSTC and RUSTDOC. Private
scratch directories start cold and disappear with the checkout. The Cargo
deadline is 20 minutes or a shorter configured gate timeout. Each output
stream is capped at 1 MiB. Process group cleanup runs before reaping and
the process tracker also follows observed descendants in other groups.

## Evidence

One exact libtest result with matching summary and Cargo status can establish
Reproduced or NotReproduced. Build errors, absent or ignored tests, ambiguous
results, timeouts and cleanup failures are inconclusive. Raw output is discarded.
Store Verification as JSON with the full SnapshotKey. An absent artifact means
unreplayable, including when scrubbing would alter the command or test.
An existing named test still establishes a result on the current snapshot.
Its name and command alone cannot prove that the same test ran after a push,
even within one package. It therefore has no replay artifact. An unresolved
reproduction from such a test requires human review. Supply a generated test
when automatic replay is needed.

For replay, revalidate the saved Check under the current gate on a fresh
snapshot and compare argv and source with the original. Never execute stored
argv or reuse a verdict on a different key. The command and file are exact,
but the external toolchain and unlocked dependency versions can change.
