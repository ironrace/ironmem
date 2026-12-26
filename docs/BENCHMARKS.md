# ironmem Benchmark Methodology

This document explains **how ironmem measures whether it helps real coding
workflows**, so any public claim is reproducible and confidence-qualified. It is
a reader-facing summary; the frozen measurement contract is
[`docs/METRICS_SPEC.md`](METRICS_SPEC.md) and is the source of truth for every
counter, unit, and reporting query. Nothing here changes metric semantics — when
this doc and the spec disagree, the spec wins.

> **Status today:** ironmem makes **no headline savings claim**. The A/B
> experiment that would produce one has not yet collected enough data (see
> [Current baseline status](#current-baseline-status)). This page documents the
> method and the bar evidence must clear *before* a number is published.

---

## The thesis we are testing

> ironmem + planning discipline reaches **merged-and-passing** with **fewer
> rework loops** and **lower total tokens per task** than superpowers-alone, and
> stays smart in long sessions because durable server-side state makes `/clear`
> cheap. ([METRICS_SPEC §1.1](METRICS_SPEC.md))

The claim is falsifiable: the A/B protocol below either shows a
confidence-qualified reduction for the ironmem arm, or it does not — and a null
or negative result is reported as written.

---

## Corpus selection

Tasks come from **real, repo-scoped backlog work**, never synthetic puzzles, so
that "done" means the same thing it means in production.

- **8–12 tasks**, each a single PR-sized unit of comparable size
  ([METRICS_SPEC §11.1](METRICS_SPEC.md)).
- The corpus is **frozen before any arm runs**; its content hash is recorded in
  the freezing PR body / merge tag, never embedded in the corpus file.
- Each task pins a `base_commit`, ≥1 acceptance criterion, and ≥1 gate command.
  `abeval validate` enforces the reference *shape*; corpus *authenticity* (each
  task is genuine backlog, not a toy) is verified manually at PR review.
- Frozen corpus + format:
  [`benchmarks/abeval/corpus/tasks.jsonl`](../benchmarks/abeval/README.md#corpus-format).

A second, narrower benchmark — the latency/recall harness in the README
[`## Benchmarking`](../README.md#benchmarking) section
(`scripts/benchmark_vs_mempalace.py`) — measures MCP tool-surface latency, search
hit rate, and storage size against a local `mempalace` checkout. It is about
*engine performance*, not the workflow thesis, and is reported separately.

---

## Harness setup

The A/B experiment runs each task under **two isolated arms**
([METRICS_SPEC §11.2](METRICS_SPEC.md)):

| Arm           | Setup                                                                 |
|---------------|-----------------------------------------------------------------------|
| `ironmem`     | ironmem installed + `/collab` planning discipline + worker dispatch.  |
| `superpowers` | superpowers skills alone — no ironmem server-side state, no `/collab`. |

The `superpowers` arm is isolated by **environment, not by prompt wording**: its
spawned CLI runs with `--strict-mcp-config` and an empty `--mcp-config`, so it
loads zero MCP servers and physically cannot reach ironmem's search, knowledge
graph, or drawers even if it tried (the prompt prohibitions are
belt-and-suspenders). Each task × arm runs in its own git worktree; `main` is
never mutated. Full harness contract:
[`benchmarks/abeval/README.md`](../benchmarks/abeval/README.md).

---

## Token accounting

The primary metric is **tokens-to-done per task** — the total tokens consumed to
take one task from start to done, attributed to that task and decomposed by phase
([METRICS_SPEC §2.1, §3](METRICS_SPEC.md)):

```
tokens_to_done(task) = Σ (input + output
                          + cache_creation_input + cache_read_input)
```

- **Phases.** Every token row is bucketed `planning` / `impl` / `review` /
  `rework`, keyed off the collab session's server-side `Phase` (never a reused
  message topic string). More planning/review tokens that *reduce* rework tokens
  is the thesis succeeding, not waste.
- **Claude side** is summed from a `claude -p --output-format stream-json`
  transcript, deduplicated per `message.id`, so subagent sessions are counted
  (the single-envelope `usage` block undercounts subagent-heavy turns).
- **Codex side** subtracts cached input before summing
  (`input = input_tokens − cached_input_tokens`), because Codex's `input_tokens`
  includes cache reads; a literal field copy would inflate Codex tokens by ~85%.
  Codex tokens count toward `tokens_to_done` but Codex cost is left unpriced —
  it is a different provider ([METRICS_SPEC §7.2, §12 2026-06-17](METRICS_SPEC.md)).

### Measured vs estimated

Token counts come from a real `usage` object whenever one exists. When none is
available, a row may be estimated as `ceil(chars / 4)` and flagged
`estimated = 1` ([METRICS_SPEC §6](METRICS_SPEC.md)). The contract:

- **Estimated tokens never enter a headline number.** Headline deltas are
  computed from measured rows only (`estimated = 0`), or the measured and
  estimated splits are reported separately — an estimate is never silently summed
  into a measured total.
- `ironmem report` always surfaces the measured-vs-estimated split, so a reader
  can see how much of any number is real.

This separation exists because a benchmark that mixes measured and estimated
numbers drifts toward whatever the estimate says.

---

## Quality gates

"Done" is an outcome, not a self-assessment.

- In production, a task is **done iff its PR is merged AND CI is green** on the
  merge commit ([METRICS_SPEC §2.2](METRICS_SPEC.md)). Closed-without-merge and
  abandoned tasks are excluded from headline averages and reported separately
  *with their spend*, so "cheap because it gave up" can never look like "cheap
  because it was efficient".
- For the abeval harness, the **done proxy** is measured, never asserted by the
  agent: the arm's agent process completed without error **and** the task's
  frozen `gates` (`cargo test --workspace` + `cargo clippy … -D warnings`) pass
  in the produced workspace ([METRICS_SPEC §12, 2026-06-16](METRICS_SPEC.md)). A
  failed agent or a red gate is not headline-eligible.
- **Goodhart guards** ([METRICS_SPEC §9](METRICS_SPEC.md)): per-call counters are
  diagnostics, never targets; planning/review tokens are not waste; occupancy is
  a health signal, not a score to minimize; non-completion is never cheap.

---

## Sample-size requirements

A headline delta is published **only** when the evidence clears this bar
([METRICS_SPEC §11.3](METRICS_SPEC.md)):

- **≥ 8** merged + CI-green tasks **per arm** of live evidence. Smoke / dry-run
  output (`evidence_class: "smoke"`) is explicitly non-headline.
- Deltas are reported **confidence-qualified** — a confidence interval, or at
  minimum `n` plus spread — never a bare point estimate.
- The three reported deltas: (1) tokens-to-done per task, (2) rework loops
  (`review_rounds + fix_commits`), (3) merged-rate.

---

## Current baseline status

**No headline savings number is published yet, because the ≥8-per-arm bar is not
met.** The only local live evidence to date is a single-task
(`abeval-01-issue-95`, ironmem arm) smoke-validation run — `n = 1`, which the
§11.3 reporting floor correctly refuses as non-headline. The matched
`superpowers` arm at scale has not been run.

What is still needed before a first baseline can be published:

- A cost-approved live A/B campaign producing **≥ 8 merged + CI-green tasks per
  arm** across the frozen corpus.
- Both arms summed and reported confidence-qualified via `abeval report`.

The in-repo A/B analysis artifact (issue #98) currently records a verdict of
**INDETERMINATE** for exactly this reason — the floor is unmet — and that is
reported honestly rather than rounded up to a claim. This page will link a first
baseline here once the data exists.

## MCP response baseline (issue 212)

Issue 212 adds a deterministic, response-size-only reference artifact:
[`collab-baseline.json`](BENCHMARKS/collab-baseline.json) is captured from the
real merged session `66ad33ba-3854-4b32-8ce9-e39a5f2a23fd` (PR #195), and its
frozen `ironmem report --json` input is
[`issue-212-reference-report.json`](BENCHMARKS/fixtures/issue-212-reference-report.json).
It contains 56 recorded MCP-response rows across 13 `(harness, tool)` groups.
The gate allows a 20% relative increase in each group's nearest-rank p95
`output_tokens`; a missing baseline group fails the check.

This is not a per-phase workflow-token baseline. The reference session has no
measured non-MCP token rows, so `phase_totals` is intentionally `{}` and the
MCP response values remain estimated response-size proxies. They must not be
used as tokens-to-done or savings claims. Capture a new artifact only from a
report with genuinely recorded rows:

```bash
python3 scripts/collab_baseline.py capture \
  --session <collab-session-id> \
  --ironmem-bin ./target/debug/ironmem \
  --output docs/BENCHMARKS/collab-baseline.json \
  --codex-prompt implementation=.codex-plugin/prompts/collab-batch-impl.md
python3 scripts/collab_baseline.py check \
  --baseline docs/BENCHMARKS/collab-baseline.json \
  --report docs/BENCHMARKS/fixtures/issue-212-reference-report.json
```

The CI check consumes only the committed JSON fixture and baseline; it does
not start a model, load the embedder, or use the network.

---

## Reproduce it yourself

The A/B harness is dry-run by default (no network, no model, no agent spawn). A
real run is paid and reached only with **both** `--execute-live` and an explicit
cost-approval opt-in ([`benchmarks/abeval/README.md`](../benchmarks/abeval/README.md#cost-approval-rule-and-fail-closed-live-path)).

```bash
# Validate the frozen corpus and print its content hash.
cargo run --manifest-path benchmarks/abeval/Cargo.toml -- validate

# Dry-run one task through both arms (smoke, non-headline).
cargo run --manifest-path benchmarks/abeval/Cargo.toml -- run \
  --task abeval-01-issue-95 --arms both --dry-run --out /tmp/abeval-run

# Summarize a run / metrics file and enforce the §11.3 headline gate.
cargo run --manifest-path benchmarks/abeval/Cargo.toml -- report --run /tmp/abeval-run
cargo run --manifest-path benchmarks/abeval/Cargo.toml -- report \
  --metrics benchmarks/abeval/fixtures/live_8_per_arm.json

# Aggregate a batched live campaign (≥8/arm) into one gated report.
cargo run --manifest-path benchmarks/abeval/Cargo.toml -- report --metrics-dir /tmp/abeval-campaign
```

**Raw output locations.** A run writes per-task artifacts under
`<out>/<task_id>/`: `run_meta.json` (arms, dry-run flag, evidence_class, per-arm
usage), `ironmem/usage.json`, `superpowers/usage.json`, and — for approved live
runs — `<out>/<task_id>/live_metrics.json` (`evidence_class: "live"`, consumable
by `report --metrics`). Production session token rows land in the local SQLite
store and are surfaced by `ironmem report` (text and `--json`).

The engine latency/recall benchmark is reproduced separately; see the README
[`## Benchmarking`](../README.md#benchmarking) section.

---

## Cross-references

- [`docs/METRICS_SPEC.md`](METRICS_SPEC.md) — the frozen measurement contract
  (token accounting §2, phases §3, estimation §6, cost §7, occupancy §8,
  Goodhart guards §9, reporting SQL §10, A/B protocol §11).
- [`benchmarks/abeval/README.md`](../benchmarks/abeval/README.md) — the A/B
  harness, corpus format, runner commands, and cost-approval rule.
- [`README.md` `## Benchmarking`](../README.md#benchmarking) — the engine
  latency/recall harness.

---

## Stop and PreCompact latency before deferred mining (#418)

```sh
cargo test --release -p ironmem --test hook_mining_cost hook_mining_cost -- --ignored --nocapture --test-threads=1
```

Measured on 2026-12-26 at `5d06d42d` (0.8.0), Apple M5, 32 GiB, macOS
27.2.1, rustc 1.97.1. The [harness](../crates/ironmem/tests/hook_mining_cost.rs)
uses the installed BGE base English v1.5 model (435,811,539-byte ONNX file)
in `~/.ironrace/models/bge-base-en-v1.5`. Missing model or tokenizer files
skip real rows with a diagnostic. No downloads. Noop omits model work but
still indexes the seeded vectors.

Each sample times a fresh Claude Code hook process from spawn through exit.
Children start with a cleared environment, temporary home, database, socket
path and workspace, metrics and migration disabled, and no transcript.
Each Markdown file fits one chunk. Starting stores contain 1,000 or 40,000
nonzero 768-dimensional vectors (seed 418). Setup and database checks fall
outside the timer. First means the workspace has never been mined. Later
runs reuse the mined store and either leave all files intact or rewrite
five before each Stop. OS caches were left warm between runs.

**Stop wall time in milliseconds.** Cells show median / p95 / maximum for
20 samples when the first took under one second, median / maximum for five
otherwise. First runs at 2,000 files are single observations.

| Files / seed rows | Embedding | Access | First | Unchanged | Five changed |
|---|---|---|---:|---:|---:|
| 100 / 1k | Real | Trusted | 2277.87 / 2341.22 | 1605.95 / 1736.85 | 1609.01 / 1705.82 |
| 100 / 1k | Real | Read-only | 11.58 / 18.23 / 397.80 | 11.51 / 12.61 / 15.88 | 11.47 / 12.37 / 12.39 |
| 100 / 1k | Noop | Trusted | 653.98 / 772.42 / 1035.92 | 577.77 / 698.34 / 846.76 | 574.38 / 719.05 / 774.12 |
| 100 / 1k | Noop | Read-only | 10.93 / 12.60 / 12.83 | 11.40 / 12.11 / 361.67 | 13.37 / 21.76 / 32.76 |
| 2000 / 40k | Real | Trusted | 78877.91 | 10692.83 / 11116.17 | 11266.03 / 11971.51 |
| 2000 / 40k | Real | Read-only | 39.17 | 11.67 / 12.44 / 17.20 | 12.00 / 12.47 / 13.89 |
| 2000 / 40k | Noop | Trusted | 61139.05 | 9677.40 / 9856.11 | 9774.86 / 10249.27 |
| 2000 / 40k | Noop | Read-only | 35.14 | 11.49 / 13.03 / 14.23 | 11.95 / 12.90 / 13.85 |

PreCompact spot checks on 100 unchanged files (one each, trusted versus
read-only) took 1676.66 versus 11.73 ms with real embeddings and 663.81
versus 10.67 ms with noop.

An earlier 0.8.0 observation on 100 files recorded 8803 ms for the first
real trusted Stop, 1647 ms warm and 19 ms read-only. This run reproduced
the warm delay but had a much shorter first mine. The earlier inputs and
cache state were uncontrolled across runs. At 40k seeded rows even noop
took 9.68 seconds on unchanged files. These end-to-end timings alone
cannot separate index construction, scanning, and database work.

### Stage timings and dispatch choice (#418)

On the same host and model, using the release binary at `e7e79228` with
the new Unix-only test, run the stage measurements separately.

```sh
cargo test --release -p ironmem --test hook_mining_cost hook_stage_cost -- --ignored --nocapture --test-threads=1
```

**Choose a detached worker.** From a small parent before loading any
model or index, constructing and spawning the real `ironmem --version`
command with its own process group and null streams took 0.37 / 1.09 /
1.19 ms (median / p95 / maximum, 20 samples). The p95 is below the
60 ms added startup budget. Waiting for and verifying exit happened
outside the timer. This measures launch overhead only.

The daemon uses `serve --listen` with auto-bootstrap disabled and the same
temporary paths and cleared environment as the hooks. Search probes open
fresh Unix sockets directly. Each idle or busy client measurement launches
a separate `ironmem serve --no-autospawn --connect <socket>` process
and includes startup, the initialize request
and reply, and clean exit. After warm-up, an external SQLite connection replaces
one seeded drawer with a nonzero vector and verifies that the vector
generation advanced. The first unfiltered `search` for `Benchmark context`
(limit five) pays the rebuild cost. A second client issues `initialize`
100 ms into that outstanding search. The next search runs after both
complete. Idle measurements use the same `initialize` call before the write.

| Seed rows | Samples | Idle client | Client during rebuild | First search | Next search |
|---|---:|---:|---:|---:|---:|
| 1k | 20 | 6.07 / 6.38 / 6.62 | 440.91 / 465.77 / 479.22 | 545.15 / 570.00 / 583.32 | 7.56 / 8.40 / 11.95 |
| 40k | 5 | 6.85 / 8.09 | 9811.41 / 10262.11 | 9915.40 / 10366.13 | 51.99 / 56.62 |

Times are milliseconds, median / p95 / maximum for 20 samples and
median / maximum for five. **Allow 60 seconds between runs that write.**
The slowest first search at 40k took 10366.13 ms, well above the 250 ms
threshold for choosing a delay over zero. Spacing writes limits rebuild
frequency. It leaves the first reader exposed to the full rebuild.

The stage test uses a separate seeded store. Open includes migration and
WAL pruning. Vector loading includes cloning for HNSW, built with
`ef_construction=100`. The walk collects file paths. A separate pass reads
each short Markdown file and hashes it with SHA-256. The first seven stages
are single observations. The last two show median / p95 / maximum over 20 replacements after one initial
insert. Each file contributes one chunk to `embed_batch` and one SQLite
transaction deleting by source path and inserting the new drawer.

| Files / rows | Open | Checksum | Load model | Load vectors | Build HNSW | Walk | Read/hash | Embed chunk | Replace file |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 100 / 1k | 0.49 | 780.98 | 187.55 | 1.67 | 549.44 | 5.90 | 0.87 | 5.87 / 7.19 / 7.53 | 1.06 / 1.23 / 1.44 |
| 2000 / 40k | 0.50 | 884.05 | 178.22 | 125.51 | 9426.55 | 4.49 | 32.07 | 5.70 / 6.14 / 8.99 | 26.23 / 28.14 / 30.16 |

The estimates below sum the first seven stages and add the median embed
and replacement costs per changed file. Noop drops the model and embed
terms. First mine uses replacement cost as a proxy for inserting each
file into a growing store. Cells show estimated milliseconds and signed
difference from the trusted Stop measurements above.

| Files / rows | Embedding | First | Unchanged | Five changed |
|---|---|---:|---:|---:|
| 100 / 1k | Real | 2219.90 (−2.5%) | 1526.90 (−4.9%) | 1561.55 (−2.9%) |
| 100 / 1k | Noop | 664.37 (+1.6%) | 558.37 (−3.4%) | 563.67 (−1.9%) |
| 2000 / 40k | Real | 74511.39 (−5.5%) | 10651.39 (−0.4%) | 10811.04 (−4.0%) |
| 2000 / 40k | Noop | 62049.12 (+1.5%) | 9589.12 (−0.9%) | 9720.27 (−0.6%) |

All twelve estimates fall within 15%. The stage test omits process
startup and teardown, manifest bookkeeping and previously mined vectors
on repeat runs. At 40k, rebuilding HNSW alone takes 9.43 seconds even
when no file has changed. The release stage command passed one test in
182.40 seconds, with three filtered out.

## Background mining cost

```sh
cargo test --release -p ironmem --test hook_mining_cost background_cost -- --ignored --nocapture --test-threads=1
```

Measured 2026-12-26 on the same Apple M5, 32 GiB, macOS 27.2.1,
rustc 1.97.1 and installed BGE model as the [baseline](#stop-and-precompact-latency-before-deferred-mining-418).
The release binary was built from `23950dfd` with the new harness. Each
fixture has its own temporary home, workspace, store and socket. The hook
receives no transcript. Real background Stops populate each workspace
in batches before the repeated measurements. The benchmark alone sets
`IRONMEM_HOOK_MINING_INTERVAL_SECS=0` to measure work without the default
60-second cooldown. In normal use that wait can delay rows, even if the
hook has already returned.

**Stop wall time in milliseconds.** For each of 20 repetitions the
read-only control runs first on the same fixture. Added time is background
p95 minus control p95. Negative values can reflect ordering and noise.
The trusted medians come from the earlier baseline.

| Files / seed rows | Edits | Trusted median | Read-only p95 | Background median / p95 / max | Added p95 |
|---|---|---:|---:|---:|---:|
| 100 / 1k | None | 1605.95 | 11.98 | 10.47 / 11.28 / 11.29 | −0.70 |
| 100 / 1k | Five | 1609.01 | 15.16 | 10.86 / 11.98 / 12.10 | −3.18 |
| 2000 / 40k | None | 10692.83 | 14.40 | 11.27 / 12.17 / 13.79 | −2.23 |
| 2000 / 40k | Five | 11266.03 | 19.15 | 11.26 / 14.31 / 15.57 | −4.84 |

All four added p95 values fit the 60 ms budget. On unchanged files,
PreCompact took 10.38 versus 11.13 ms at 100 files and 11.06 versus
12.05 ms at 2,000 files (background versus read-only, one sample each).

**Worker completion and search wall time in milliseconds.** Completion
runs from the start of the background Stop through a final status snapshot
and worker lock release, polled every 3 ms. This gives an upper bound for
arrival of all five changes. The harness checks mined row counts and five
contents after each trial. Search is the next unfiltered query to a warm
daemon on that store. Cells show median / p95 / max for 20 runs, except
the 40k searches, which show median / max for the first five trials.

| Files / seed rows | Edits | Completion | Search |
|---|---|---:|---:|
| 100 / 1k | None | 19.50 / 20.39 / 20.42 | 7.20 / 11.29 / 12.29 |
| 100 / 1k | Five | 1009.87 / 1115.55 / 1293.73 | 644.82 / 708.15 / 774.64 |
| 2000 / 40k | None | 38.14 / 39.28 / 45.46 | 56.06 / 68.71 |
| 2000 / 40k | Five | 1184.16 / 1312.26 / 1662.88 | 16129.63 / 17205.18 |

The slowest first search after changes at 40k exceeded the 250 ms threshold
for dropping the cooldown. Keep the 60-second default. A warm daemon still
rebuilds its index after writes.

**Worker resources on macOS.** For one additional sample per case, the
harness holds the worker lock while Stop queues the request, releases it,
then launches the same `mine-worker` under `/usr/bin/time -l`. Times are
CPU seconds. The zero readings were below the tool's display resolution.
RSS is the maximum resident set in bytes. These samples exclude the daemon
and hook.

| Files / seed rows | Edits | User | System | Peak RSS |
|---|---|---:|---:|---:|
| 100 / 1k | None | 0.00 | 0.00 | 14,286,848 |
| 100 / 1k | Five | 0.91 | 0.11 | 1,080,164,352 |
| 2000 / 40k | None | 0.00 | 0.01 | 16,433,152 |
| 2000 / 40k | Five | 1.05 | 0.21 | 1,081,114,624 |

The first background Stop took 648.90 ms for 100 files and 46.76 ms
for 2,000 files. The first 64 rows were confirmed by 10,812.97 ms and
4,381.05 ms respectively (one sample each). The 648.90 ms wall time exceeds
250 ms. That timeout covers only the request inside the hook, so these
measurements cannot isolate the cause of the outlier.
