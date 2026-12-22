# Structured review slots (#457)

The new Rust entry point is `autopilot::review::structured::run`. The live
CLI, prompt, review persistence and merge policy stay unchanged until #462.
The coordinator must supply a fresh disposable checkout at the specified SHA,
the issue requirements, full diff and relevant caller and test context. The
reviewer runs in an empty scratch directory and can reason only from this
material. Supply no implementation transcript, earlier verdict or session ID.

The checkout must use the same Git configuration as verification, without
global or system settings. Local filters, hidden index entries and ignored
files such as target/ cause refusal. Each Git probe has a 15 second deadline
and a 4 MiB output cap. The caller must bind the supplied evidence to the
head. The runner checks the checkout, but does not generate the diff.

Each invocation needs an explicit provider API key, requested model and
timeout. It gets private home and configuration directories, an absolute-entry
PATH from the trusted controller, and a single credential. Login profiles,
custom proxy settings and user CA variables do not carry over. Each slot
gets separate workspace, home and temporary directories. The prompt and
schema files stay outside the workspace. Muse accepts a key of up to 512
bytes over an anonymous pipe. A missing launcher,
failure, timeout, malformed response, dirty checkout or changed HEAD produces
an error. There is no fallback. A prompt is data and proposed checks are
untrusted suggestions for #459. Never execute them as commands. A pass may
carry findings that still require verification.

## Verification and limits

- A manual run exercised the compiled Rust entry point and Claude Code
  2.1.354. A test-only wrapper routed the CLI to a loopback-only
  synthetic Messages endpoint, a dummy key and no private input. The checkout
  fixture contained a marker-writing SessionStart hook and MCP server, and
  CLAUDE.md carried a sentinel. No marker appeared, the requests contained
  neither tools nor the sentinel, and the CLI returned a successful result.
  The Opus slot accepted a synthetic Opus response and rejected a Sonnet
  response with a model error. The automated Rust fixture separately
  checks flags, prompt delivery, checkout mutation and isolation with local
  executable stand-ins for all three harnesses.
- In the loopback test a synthetic Sonnet response appeared under an Opus
  billing key. Only the streamed assistant message model identifies the
  actual model here. The Opus slot pins `claude-opus-5`, matching the existing
  advisor default. A separate subscription probe returned this exact
  assistant model. A billing key such as `claude-opus-5-6` cannot verify it.
  Unknown models, aliases or version changes fail that
  slot until verified and explicitly supported. Other slots record
  `unreported` if the harness does not identify its model.
- A Codex CLI 0.179.0 loopback probe found that an ancestor project could
  inject AGENTS.md despite the user-config and rule switches. Disabling
  project documents removed the sentinel from the synthetic request.
  With shell, image, goals, browser and web search disabled, the only
  advertised tool observed was message_user. The probe supplied a custom
  local provider and exercised request construction only.
- Muse Code 1.5.1 refused startup with TMPDIR inside the workspace. A
  local echo invocation succeeded with sibling directories and the empty
  preset. Echo omitted the provider-only credential, model and schema flags.
  Echo reported that it skipped the ancestor AGENTS.md because the
  workspace was untrusted. Parent instruction discovery with the live
  provider remains unverified. Echo emitted run_usage with a null model
  before run_terminal. Codex and
  Muse terminal model fields remain provisional.
- Stop on malformed replies, duplicate terminal results and failed turns.
  A Codex reconnect notice requires a later completed turn. Muse can emit
  workspace telemetry after completion. Non-Opus slots report ambiguous
  model attribution as `unreported`. The Claude prompt supplies the schema
  with tools disabled. The parser accepts one JSON object, optionally
  fenced, and rejects positional arrays.
- Budget enforcement and failed-attempt accounting belong to #458. The
  coordinator must never infer a free attempt from missing price evidence.
  Provider stderr may contain private material and is discarded. Nonzero
  process exit status is preserved.
- No live provider model availability or authentication was verified.
  Machine-managed policy and the installed executables remain trusted.
  This isolates discovery and settings, not a malicious executable with
  access to the controller's filesystem. The checkout check detects persistent
  changes visible to Git, not a transient write later undone. The reply
  ceiling is 64 KiB and the event stream ceiling is 4 MiB.
