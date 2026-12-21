# Structured review slots (#457)

The new Rust entry point is `autopilot::review::structured::run`. The live
CLI, prompt, review persistence and merge policy stay unchanged until #462.
The coordinator must supply a fresh disposable checkout at the specified SHA,
the issue requirements, full diff and relevant caller and test context. The
reviewer runs in an empty scratch directory and can reason only from this
material. Supply no implementation transcript, earlier verdict or session ID.

Each invocation needs an explicit provider API key, requested model and
timeout. It gets private home and configuration directories, an absolute-entry
PATH from the trusted controller, and a single credential. A missing launcher,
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
  checks launch isolation, flags, prompt
  delivery and checkout mutation with a local executable stand-in.
- In the loopback test a synthetic Sonnet response appeared under an Opus
  billing key. Only the streamed assistant message model identifies the
  actual model here. The Opus slot pins `claude-opus-5`, matching the existing
  advisor default. Unknown models, aliases or version changes fail that
  slot until verified and explicitly supported. Other slots record
  `unreported` if the harness does not identify its model.
- Codex CLI 0.179.0 and Muse Code 1.5.1 flags were checked against local
  help and Codex feature names against `codex features list`. Codex runs
  ephemeral with user config ignored, hooks, plugins, apps, memories and
  shell tools disabled, and a read-only sandbox. Muse gets an empty workspace
  with no shell, writes, web tools or session log. A local Muse echo probe omitted
  provider-only key and model flags and emitted a run_usage event with a
  null model before run_terminal. Terminal model fields remain provisional. Neither provider's live event format,
  credentials nor actual hook isolation was tested against a paid service.
- No live provider model availability or authentication was verified.
  Machine-managed policy and the installed executables remain trusted.
  This isolates discovery and settings, not a malicious executable with
  access to the controller's filesystem. The checkout check detects persistent
  changes visible to Git, not a transient write later undone. The reply
  ceiling is 64 KiB and the event stream ceiling is 4 MiB.
