//! The GitHub CLI surface — build-ladder rung 6.
//!
//! Every GitHub write Autopilot performs goes through `gh`, and every one of
//! them goes through this module. It is deliberately thin: argv construction
//! and response parsing, both pure and both unit-tested, behind one
//! [`GhRunner`] trait so [`super::merge`] and [`super::labels`] can be tested
//! end-to-end against a real database without touching GitHub.
//!
//! # Why `gh` and not the REST API directly
//!
//! The spec settles this: "**Auto-merge is the Lead merging that PR** via `gh
//! pr merge` after reviewer PASS + matching low-risk classification. A GitHub
//! API merge, not a local push, so the deny-list stays absolute." The deny-list
//! forbids every IC from pushing a default branch without exception; routing
//! the merge through GitHub's API rather than a local `git push` is what keeps
//! that absolute rather than "absolute except for the Lead". `gh` also carries
//! the human's existing authentication, so Autopilot never handles a token.
//!
//! # The error contract
//!
//! Mirrors [`super::run::Dispatcher`]'s and [`super::review::ReviewRunner`]'s,
//! for the same reason: a failure to **start** `gh` is
//! [`MemoryError::NotFound`], and a `gh` that ran and exited non-zero is
//! **not** an `Err` at all — it is a [`GhOutput`] with `success: false`. That
//! split is load-bearing here. "The label already exists" and "HTTP 403" both
//! arrive as a non-zero exit, and only the caller knows which of them is
//! benign; collapsing them into `Err` would make [`super::labels::ensure_labels`]
//! usable exactly once per repo.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::autopilot::dispatch;

use serde::{Deserialize, Serialize};

use super::labels::AgentLabel;
use super::IssueRef;
use crate::error::MemoryError;

/// Lowercased substrings that identify `gh label create`'s "this label is
/// already here" refusal, as opposed to a real failure.
///
/// Matched against the *lowercased* concatenation of stdout and stderr, and
/// deliberately more than one phrasing: `gh` has surfaced this as both its
/// own message and a passed-through `HTTP 422` from the API, and a future
/// version could reword either. Missing a phrasing degrades safely — the
/// label is reported as an error rather than as already-present, which is
/// noisy but never wrong in the dangerous direction.
pub(crate) const LABEL_ALREADY_EXISTS_MARKERS: [&str; 3] =
    ["already exists", "already been taken", "http 422"];

/// Lowercased substrings that identify `gh api .../protection`'s "this branch
/// has no protection rules" answer, as opposed to a real failure.
///
/// Anchored to the status phrase (`http 404`) rather than to a bare `404`:
/// this is the single place in the module where a *failed* `gh` call is
/// allowed to mean "proceed with the merge", so a `404` appearing anywhere in
/// an unrelated error — a docs URL, a request id, a rate-limit body — must not
/// be enough to unlock it.
const BRANCH_UNPROTECTED_MARKERS: [&str; 2] = ["http 404", "branch not protected"];

/// Which `MemoryError` a refused `gh` call becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GhFailure {
    /// A read whose subject could not be found.
    NotFound,
    /// A write GitHub declined.
    Refused,
}

/// One `gh` invocation's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhOutput {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    pub code: Option<i32>,
}

impl GhOutput {
    /// The stdout of a successful call, or a `MemoryError` naming what failed.
    ///
    /// One wording for one failure shape. Four call sites across this module
    /// and [`super::labels`] each hand-rolled the same
    /// `"gh X failed (exit {:?}): {}"` string, which is four places for the
    /// exit code or the stderr trim to be forgotten.
    ///
    /// `kind` picks the variant because the distinction is real: a read that
    /// cannot find its subject is [`MemoryError::NotFound`], while a refused
    /// *write* is [`MemoryError::Validation`].
    pub(crate) fn require_success(&self, what: &str, kind: GhFailure) -> Result<&str, MemoryError> {
        if self.success {
            return Ok(&self.stdout);
        }
        let msg = format!(
            "{what} failed (exit {:?}): {}",
            self.code,
            self.stderr.trim()
        );
        Err(match kind {
            GhFailure::NotFound => MemoryError::NotFound(msg),
            GhFailure::Refused => MemoryError::Validation(msg),
        })
    }

    /// Whether stdout or stderr mentions any of `markers`.
    ///
    /// `markers` must already be lowercase — the haystack is lowercased here,
    /// and a mixed-case marker would silently never match. The two constants
    /// that feed this ([`LABEL_ALREADY_EXISTS_MARKERS`] and
    /// [`BRANCH_UNPROTECTED_MARKERS`]) are both asserted lowercase by test.
    pub(crate) fn mentions_any(&self, markers: &[&str]) -> bool {
        let haystack = format!("{} {}", self.stdout, self.stderr).to_lowercase();
        markers.iter().any(|marker| haystack.contains(marker))
    }

    #[cfg(test)]
    pub(crate) fn ok(stdout: &str) -> Self {
        Self {
            stdout: stdout.to_string(),
            stderr: String::new(),
            success: true,
            code: Some(0),
        }
    }

    #[cfg(test)]
    pub(crate) fn failed(stdout: &str, stderr: &str) -> Self {
        Self {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            success: false,
            code: Some(1),
        }
    }
}

/// How the merge and label paths reach GitHub.
///
/// A trait for the same reason [`super::run::Dispatcher`] and
/// [`super::review::ReviewRunner`] are: it makes the policy layer — the merge
/// guards, the label transitions, the exhaustion summary — testable against a
/// real database without performing an irreversible GitHub write. Rung 6's
/// actions are the first in the whole ladder that a test cannot undo, so this
/// is the rung where that pattern stops being a convenience.
pub trait GhRunner {
    /// Run `gh` with `args`. A failure to **spawn** is
    /// [`MemoryError::NotFound`]; a non-zero exit is a successful call
    /// returning `success: false`. Timeouts and incomplete output are errors.
    fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError>;
}

/// Locate the `gh` binary on `PATH`, reusing `launcher`'s own binary
/// validation exactly as [`super::review::resolve_codex_binary`] does.
pub fn resolve_gh_binary() -> Result<PathBuf, MemoryError> {
    gh_binary_in(&std::env::var_os("PATH").unwrap_or_default())
}

/// `gh` on `path_var`, skipping relative entries: it runs in a checkout or
/// worktree, where a relative entry such as `.` would reach a file the
/// repository planted (merging, labelling and commenting as the operator).
fn gh_binary_in(path_var: &std::ffi::OsStr) -> Result<PathBuf, MemoryError> {
    crate::launcher::find_launcher("gh", path_var)
}

/// The real `gh`, run in a working directory.
pub struct GhCli {
    bin: PathBuf,
    cwd: PathBuf,
    timeout: Duration,
}

impl GhCli {
    /// Resolve `gh` on PATH and pin the directory it runs in.
    ///
    /// The cwd matters even though every argv passes `--repo` explicitly:
    /// `gh` reads its configuration and host resolution relative to where it
    /// runs. `--repo` is still passed everywhere so the target can never be
    /// inferred from whatever happens to be checked out — Autopilot works
    /// several repos, and a cwd-inferred target would be the one mistake in
    /// this module that merges the wrong thing.
    pub fn resolve(cwd: impl Into<PathBuf>) -> Result<Self, MemoryError> {
        Ok(Self {
            bin: resolve_gh_binary()?,
            cwd: cwd.into(),
            timeout: Duration::from_secs(60),
        })
    }
}

impl GhRunner for GhCli {
    fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
        self.run_cancellable(args, || false)
    }
}

impl GhCli {
    /// The caller owns signal handling. Kill the group and reap gh before reporting
    /// cancellation, even if a helper still holds one of the pipes.
    pub fn run_cancellable(
        &mut self,
        args: &[String],
        cancelled: impl Fn() -> bool,
    ) -> Result<GhOutput, MemoryError> {
        let interrupted = || {
            MemoryError::Validation("gh interrupted; check GitHub before retrying a write".into())
        };
        let mut command = Command::new(&self.bin);
        command
            .args(args)
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        // Check again after every ETXTBSY backoff, before retrying a write.
        let mut child = dispatch::retry_on_etxtbsy(|| {
            if cancelled() {
                Ok(None)
            } else {
                command.spawn().map(Some)
            }
        })
        .map_err(|e| {
            MemoryError::NotFound(format!(
                "failed to start {} {}: {e}",
                self.bin.display(),
                args.join(" ")
            ))
        })?
        .ok_or_else(interrupted)?;
        // Drain both pipes concurrently. A helper can outlive gh and keep
        // one open. Keep the group leader unreaped until both reach EOF.
        let started = Instant::now();
        let stdout = dispatch::drain(child.stdout.take());
        let stderr = dispatch::drain(child.stderr.take());
        loop {
            if cancelled() {
                dispatch::kill_process_group(&mut child);
                let _ = child.wait();
                return Err(interrupted());
            }
            match dispatch::exited_unreaped(&mut child) {
                Ok(true) if stdout.is_finished() && stderr.is_finished() => break,
                Ok(_) if started.elapsed() < self.timeout => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                result => {
                    dispatch::kill_process_group(&mut child);
                    let _ = child.wait();
                    result?;
                    // A write may already have reached GitHub. Do not retry here.
                    return Err(MemoryError::Validation(format!(
                        "gh timed out after {}s; check GitHub before retrying a write",
                        self.timeout.as_secs_f64()
                    )));
                }
            }
        }
        let status = child.wait()?;
        let read = |pipe| {
            dispatch::drained(pipe)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .map_err(|e| MemoryError::Validation(format!("failed to read gh output: {e}")))
        };
        Ok(GhOutput {
            stdout: read(stdout)?,
            // It ends up in reports and logs. `gh` can print a request there.
            stderr: super::scrub::scrub_credentials_and_bound(&read(stderr)?, usize::MAX).text,
            success: status.success(),
            code: status.code(),
        })
    }
}

// ── argv builders ───────────────────────────────────────────────────────
//
// All pure, all returning owned `Vec<String>` so a test can assert on the
// exact command line without running it. Every one passes `--repo` rather
// than relying on the working directory; see `GhCli::resolve`.

/// `gh label create <name> --repo R --color C --description D`.
pub fn label_create_argv(repo: &str, label: AgentLabel) -> Vec<String> {
    vec![
        "label".into(),
        "create".into(),
        label.as_str().into(),
        "--repo".into(),
        repo.into(),
        "--color".into(),
        label.color().into(),
        "--description".into(),
        label.description().into(),
    ]
}

/// `gh issue view N --repo R --json labels`.
pub fn issue_view_labels_argv(issue: &IssueRef) -> Vec<String> {
    vec![
        "issue".into(),
        "view".into(),
        issue.number.to_string(),
        "--repo".into(),
        issue.repo.clone(),
        "--json".into(),
        "labels".into(),
    ]
}

/// `gh issue view N --repo R --json title,body`.
///
/// Rung 9 only. The queue already carries every backlog issue's title and
/// body from `gh issue list`, so this exists for the one case that listing
/// cannot serve: an issue that is *in flight* rather than in a backlog, and
/// which rung 9 is about to draft a human question for.
pub fn issue_view_brief_argv(issue: &IssueRef) -> Vec<String> {
    vec![
        "issue".into(),
        "view".into(),
        issue.number.to_string(),
        "--repo".into(),
        issue.repo.clone(),
        "--json".into(),
        "title,body".into(),
    ]
}

/// One issue's title and body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct IssueBriefJson {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
}

/// Parse `gh issue view --json title,body`.
///
/// Both fields default to empty, and empty is the *degraded* value
/// everywhere it is used: rung 9's question prompt renders it as
/// "(not available)" and the drafted question is worse, rather than the call
/// failing. Rung 6's lesson 18 — schema drift degrades, it does not break.
pub fn parse_issue_brief(stdout: &str) -> Result<IssueBriefJson, MemoryError> {
    serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse `gh issue view --json`: {e}"))
    })
}

/// Read one issue's title and body.
pub fn issue_brief(gh: &mut dyn GhRunner, issue: &IssueRef) -> Result<IssueBriefJson, MemoryError> {
    let out = gh.run(&issue_view_brief_argv(issue))?;
    parse_issue_brief(out.require_success(
        &format!("gh issue view {}", issue.canonical()),
        GhFailure::NotFound,
    )?)
}

/// `gh issue edit N --repo R [--add-label L]... [--remove-label L]...`.
pub fn issue_edit_labels_argv(issue: &IssueRef, add: &[String], remove: &[String]) -> Vec<String> {
    let mut argv = vec![
        "issue".into(),
        "edit".into(),
        issue.number.to_string(),
        "--repo".into(),
        issue.repo.clone(),
    ];
    for label in add {
        argv.push("--add-label".into());
        argv.push(label.clone());
    }
    for label in remove {
        argv.push("--remove-label".into());
        argv.push(label.clone());
    }
    argv
}

/// `gh issue comment N --repo R --body <body>`.
///
/// The body is a single argv element rather than a here-doc on stdin because
/// [`GhRunner`] deliberately has no stdin channel — one input surface is one
/// thing to get wrong. Every body this module sends is rendered by
/// [`super::merge`] with a fixed literal prefix and bounded length, so it is
/// neither large enough to approach an argv limit nor able to begin with a
/// `-`. That is a property of the callers, not a guarantee of `--body`.
pub fn issue_comment_argv(issue: &IssueRef, body: &str) -> Vec<String> {
    vec![
        "issue".into(),
        "comment".into(),
        issue.number.to_string(),
        "--repo".into(),
        issue.repo.clone(),
        "--body".into(),
        body.into(),
    ]
}

/// `gh pr comment N --repo R --body <body>` (#403's follow-up comment).
///
/// Same single-argv-element body as [`issue_comment_argv`], for the same
/// reason; the one caller renders a body that starts with
/// [`super::blocked::AUTOPILOT_COMMENT_MARKER`] and is bounded. Measured
/// against `gh pr comment --help` (gh 2.x): the PR number is positional,
/// `--body` takes the text, and `--repo` is inherited.
pub fn pr_comment_argv(repo: &str, pr_number: u64, body: &str) -> Vec<String> {
    vec![
        "pr".into(),
        "comment".into(),
        pr_number.to_string(),
        "--repo".into(),
        repo.into(),
        "--body".into(),
        body.into(),
    ]
}

/// Post a comment on a pull request.
pub fn comment_on_pr(
    gh: &mut dyn GhRunner,
    repo: &str,
    pr_number: u64,
    body: &str,
) -> Result<(), MemoryError> {
    let out = gh.run(&pr_comment_argv(repo, pr_number, body))?;
    out.require_success(
        &format!("gh pr comment on {repo}#{pr_number}"),
        GhFailure::Refused,
    )?;
    Ok(())
}

/// The `--json` field list [`parse_pr_view`] expects, as one comma-separated
/// value. Named so the builder and the parser cannot drift apart.
pub const PR_VIEW_FIELDS: &str =
    "state,isDraft,mergeable,mergeStateStatus,baseRefName,headRefName,headRefOid,reviewDecision,url";

/// One read for both sides of the PR and its issue. baseRefOid can lag
/// behind a branch advance, so ask for the live target of the named ref.
pub(super) fn review_snapshot_argv(
    repo: &str,
    pr: u64,
    issue: u64,
) -> Result<Vec<String>, MemoryError> {
    super::validate_repo(repo)?;
    let parts: Vec<_> = repo.split('/').collect();
    let (host, owner, name) = match parts.as_slice() {
        [owner, name] => (None, *owner, *name),
        [host, owner, name] => (Some(*host), *owner, *name),
        _ => return Err(MemoryError::Validation("expected [host/]owner/repo".into())),
    };
    const QUERY: &str = "query($owner:String!, $name:String!, $pr:Int!, $issue:Int!) { repository(owner:$owner,name:$name) { pullRequest(number:$pr) { state baseRefName baseRef { target { oid } } headRefOid } issue(number:$issue) { title body } } }";
    let mut args = vec![
        "api".into(),
        "graphql".into(),
        "-f".into(),
        format!("query={QUERY}"),
        "-f".into(),
        format!("owner={owner}"),
        "-f".into(),
        format!("name={name}"),
        "-F".into(),
        format!("pr={pr}"),
        "-F".into(),
        format!("issue={issue}"),
    ];
    if let Some(host) = host {
        args.extend(["--hostname".into(), host.into()]);
    }
    Ok(args)
}

/// `gh pr view N --repo R --json <PR_VIEW_FIELDS>`.
pub fn pr_view_argv(repo: &str, pr_number: u64) -> Vec<String> {
    vec![
        "pr".into(),
        "view".into(),
        pr_number.to_string(),
        "--repo".into(),
        repo.into(),
        "--json".into(),
        PR_VIEW_FIELDS.into(),
    ]
}

/// How a merge is performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy {
    Squash,
    Merge,
    Rebase,
}

impl MergeStrategy {
    /// The `gh pr merge` flag selecting this strategy. `gh` requires exactly
    /// one of them and errors if none is given, so this is never optional.
    pub fn as_flag(self) -> &'static str {
        match self {
            MergeStrategy::Squash => "--squash",
            MergeStrategy::Merge => "--merge",
            MergeStrategy::Rebase => "--rebase",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MergeStrategy::Squash => "squash",
            MergeStrategy::Merge => "merge",
            MergeStrategy::Rebase => "rebase",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "squash" => Some(MergeStrategy::Squash),
            "merge" => Some(MergeStrategy::Merge),
            "rebase" => Some(MergeStrategy::Rebase),
            _ => None,
        }
    }
}

impl Default for MergeStrategy {
    /// Squash, because an Autopilot PR's intermediate commits are one IC's
    /// dispatch-by-dispatch working history — lineage already records that
    /// history in a form built for reading, and replaying it onto the default
    /// branch would be the second copy.
    fn default() -> Self {
        MergeStrategy::Squash
    }
}

/// `gh pr merge N --repo R <strategy> [--delete-branch]`.
///
/// `--match-head-commit` is passed by [`super::merge`] separately, not here,
/// because it needs the SHA the reviewer actually read; see
/// [`pr_merge_argv_at`].
pub fn pr_merge_argv(
    repo: &str,
    pr_number: u64,
    strategy: MergeStrategy,
    delete_branch: bool,
) -> Vec<String> {
    let mut argv = vec![
        "pr".into(),
        "merge".into(),
        pr_number.to_string(),
        "--repo".into(),
        repo.into(),
        strategy.as_flag().into(),
    ];
    if delete_branch {
        argv.push("--delete-branch".into());
    }
    argv
}

/// [`pr_merge_argv`] plus `--match-head-commit <sha>`.
///
/// This is the merge argv Autopilot actually uses. The flag makes GitHub
/// itself refuse the merge if the PR's head has moved since `sha`, which
/// closes the window between [`super::merge`]'s own head check and the merge
/// call: a push landing in that window would otherwise merge a commit no
/// reviewer ever read, which is the one thing the spec's goal 5 forbids
/// outright. Our own check is still performed first, because it produces a
/// hold reason a human can act on rather than a `gh` error string.
pub fn pr_merge_argv_at(
    repo: &str,
    pr_number: u64,
    strategy: MergeStrategy,
    delete_branch: bool,
    head_sha: &str,
) -> Vec<String> {
    let mut argv = pr_merge_argv(repo, pr_number, strategy, delete_branch);
    argv.push("--match-head-commit".into());
    argv.push(head_sha.into());
    argv
}

/// Percent-encode one path segment of a REST URL.
///
/// Branch names are not URL-safe. Git forbids spaces, `?` and control
/// characters in a ref, but permits `/`, `#`, `%` and most punctuation — and
/// `/` is not exotic, it is `release/1.0`, which the GitHub API requires as
/// `release%2F1.0` because the endpoint takes the branch as a single
/// segment. Interpolating raw sent a *different*, well-formed request: a `#`
/// truncates the path at the fragment, so `.../branches/a#b/protection`
/// becomes a plain "get branch" call that returns 200 with an unrelated
/// body — and every field of [`ProtectionJson`] is optional, so that body
/// parses cleanly as [`BranchProtection::NoHumanApprovalRequired`]. A
/// protected branch would read as open.
///
/// Encodes everything outside RFC 3986's unreserved set rather than a
/// hand-picked list, because the set of characters git permits and URLs
/// reserve overlaps in more places than is comfortable to enumerate.
fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `owner/name` with each half encoded as its own path segment.
///
/// `validate_repo` is deliberately permissive on character set — it rejects
/// only empty, over-long and control-character strings — so `#`, `?` and `%`
/// all reach these format strings. Encoding the branch and interpolating the
/// repo raw would leave the same truncation hole open one segment to the
/// left, and these builders are `pub`: their safety must not rest on which
/// caller happens to have validated what first.
fn encode_repo_path(repo: &str) -> String {
    match repo.split_once('/') {
        Some((owner, name)) => format!(
            "{}/{}",
            encode_path_segment(owner),
            encode_path_segment(name)
        ),
        None => encode_path_segment(repo),
    }
}

/// `gh api repos/{repo}/branches/{branch}/protection`.
pub fn branch_protection_argv(repo: &str, branch: &str) -> Vec<String> {
    vec![
        "api".into(),
        format!(
            "repos/{}/branches/{}/protection",
            encode_repo_path(repo),
            encode_path_segment(branch)
        ),
    ]
}

/// `gh api repos/{repo}/rules/branches/{branch}` — the rules that actually
/// apply to a branch, repository- and organization-level alike.
///
/// The endpoint [`branch_protection_argv`]'s does not replace but must be
/// asked alongside: a branch governed only by a **ruleset** has no classic
/// protection, so the classic endpoint 404s while the branch is in fact
/// protected. It also needs only read access to the repository, where the
/// classic one needs admin.
pub fn branch_rules_argv(repo: &str, branch: &str) -> Vec<String> {
    vec![
        "api".into(),
        format!(
            "repos/{}/rules/branches/{}",
            encode_repo_path(repo),
            encode_path_segment(branch)
        ),
        // **A list endpoint, and it pages at 30.** It returns one element
        // per *rule*, not per ruleset, and a single ruleset routinely
        // contributes a dozen (`creation`, `update`, `deletion`,
        // `non_fast_forward`, `required_signatures`, …). Two rulesets on a
        // branch clear 30 easily, and an unpaginated call would then return
        // a truncated first page in which the `pull_request` rule simply is
        // not present — indistinguishable, in shape, from a branch that
        // requires no review. That reads as `NoHumanApprovalRequired` and
        // merges into a protected branch: the exact failure this endpoint
        // was added to prevent, reintroduced one layer down.
        "--paginate".into(),
        // Without `--slurp`, `--paginate` concatenates one JSON array per
        // page back to back, which is not valid JSON. With it the pages
        // arrive as an array *of* arrays — hence `parse_branch_rules`
        // flattening rather than parsing a flat list.
        //
        // `--slurp` needs gh ≥ 2.55. An older gh rejects the flag, the call
        // fails, and `branch_rules` answers `Unknown`, which holds the PR —
        // the safe direction, and loudly enough to diagnose.
        "--slurp".into(),
    ]
}

// ── responses ───────────────────────────────────────────────────────────

/// A pull request as GitHub currently sees it.
///
/// Deserialized straight from `gh pr view --json`'s camelCase, and serialized
/// back out in snake_case for this crate's own `--json` output — hence the
/// direction-scoped `rename_all`. It previously had a field-for-field shadow
/// struct doing the rename by hand, which was a second place to forget a
/// field when the schema grows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct PrSnapshot {
    /// `OPEN`, `CLOSED` or `MERGED`, verbatim. The one required field: a
    /// response without it is not a PR view at all.
    pub state: String,
    #[serde(default)]
    pub is_draft: bool,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`, verbatim.
    #[serde(default)]
    pub mergeable: String,
    /// `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY`, `UNSTABLE`, `HAS_HOOKS`,
    /// `DRAFT` or `UNKNOWN`, verbatim.
    #[serde(default)]
    pub merge_state_status: String,
    #[serde(default)]
    pub base_ref_name: String,
    #[serde(default)]
    pub head_ref_name: String,
    /// The commit at the head of the PR right now. The single most important
    /// field in this struct: it is what a recorded review's head SHA is
    /// compared against.
    #[serde(default)]
    pub head_ref_oid: String,
    /// GitHub's own answer to *"does this PR satisfy the base branch's review
    /// requirement?"* — `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`,
    /// or empty when the base requires no review at all.
    ///
    /// The distinction [`BranchProtection`] cannot make. Protection describes
    /// the *rule*; this describes whether *this* PR meets it. Reading only
    /// the rule is why an approved PR on a protected branch would otherwise
    /// be refused forever — see [`super::merge`]'s protection guard.
    #[serde(default)]
    pub review_decision: String,
    #[serde(default)]
    pub url: String,
}

impl PrSnapshot {
    /// Whether GitHub reports this PR as carrying the approvals its base
    /// branch requires.
    ///
    /// Only the literal `APPROVED` counts. An empty string — schema drift, a
    /// `gh` too old to emit the field, a base with no requirement — is not an
    /// approval, so a merge that needs one holds.
    pub fn human_approved(&self) -> bool {
        self.review_decision.eq_ignore_ascii_case("approved")
    }
}

/// Parse `gh pr view --json <PR_VIEW_FIELDS>` output.
///
/// `state` is the only required field: every other one has a `#[serde(default)]`
/// so a `gh` that drops or renames a field yields an empty string rather than
/// an error. Empty is the safe value throughout — an empty `head_ref_oid`
/// matches no recorded review, and an empty `merge_state_status` is not
/// `CLEAN` — so a schema drift degrades to "hold for a human", never to a
/// merge.
pub fn parse_pr_view(stdout: &str) -> Result<PrSnapshot, MemoryError> {
    serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse `gh pr view --json` output: {e}"))
    })
}

/// Fetch a PR's current state.
pub fn pr_snapshot(
    gh: &mut dyn GhRunner,
    repo: &str,
    pr_number: u64,
) -> Result<PrSnapshot, MemoryError> {
    let out = gh.run(&pr_view_argv(repo, pr_number))?;
    parse_pr_view(out.require_success(
        &format!("gh pr view {pr_number} on {repo}"),
        GhFailure::NotFound,
    )?)
}

#[derive(Deserialize)]
struct IssueLabelsJson {
    #[serde(default)]
    labels: Vec<LabelJson>,
}

#[derive(Deserialize)]
struct LabelJson {
    #[serde(default)]
    name: String,
}

/// Parse `gh issue view --json labels` output into bare label names.
pub fn parse_issue_labels(stdout: &str) -> Result<Vec<String>, MemoryError> {
    let raw: IssueLabelsJson = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!(
            "could not parse `gh issue view --json labels`: {e}"
        ))
    })?;
    Ok(raw
        .labels
        .into_iter()
        .map(|l| l.name)
        .filter(|n| !n.is_empty())
        .collect())
}

/// Read an issue's current label names.
pub fn issue_labels(gh: &mut dyn GhRunner, issue: &IssueRef) -> Result<Vec<String>, MemoryError> {
    let out = gh.run(&issue_view_labels_argv(issue))?;
    parse_issue_labels(out.require_success(
        &format!("gh issue view {}", issue.canonical()),
        GhFailure::NotFound,
    )?)
}

/// Refuse an issue that is not queued for Autopilot now, whatever an earlier
/// listing said: one that closed, or that is no longer only `agent:ready`.
pub(super) fn require_ready(gh: &mut dyn GhRunner, issue: &IssueRef) -> Result<(), MemoryError> {
    #[derive(Deserialize)]
    struct Issue {
        state: String,
    }
    let mut argv = issue_view_labels_argv(issue);
    if let Some(fields) = argv.last_mut() {
        fields.push_str(",state");
    }
    let mut read = || -> Result<(Issue, Vec<String>), MemoryError> {
        let out = gh.run(&argv)?;
        let text = out.require_success(
            &format!("gh issue view {}", issue.canonical()),
            GhFailure::NotFound,
        )?;
        Ok((serde_json::from_str(text)?, parse_issue_labels(text)?))
    };
    let (now, labels) =
        read().map_err(|e| MemoryError::NotReady(format!("cannot read the issue again: {e}")))?;
    if now.state.eq_ignore_ascii_case("open") && super::labels::eligibility(&labels).is_eligible() {
        return Ok(());
    }
    Err(MemoryError::NotReady(format!(
        "{} is no longer queued for Autopilot, so its PR is left alone",
        issue.canonical()
    )))
}

/// How many labels one [`repo_labels`] read asks `gh` for.
///
/// `gh label list` fetches 30 by default. A list that comes back with this
/// many rows may have been cut off, and a cut-off list cannot prove a label
/// is absent, so [`repo_labels`] refuses it rather than report the labels it
/// did not see as missing. Allow ten times the old 1,000-label ceiling
/// while bounding response size and API calls. Ask gh to paginate through
/// one extra sentinel row so exactly 10,000 labels still count as complete.
const LABEL_LIST_LIMIT: usize = 10_001;

/// `gh label list --repo R --limit N --json name` (#420).
///
/// Deliberately no `--search`: that flag matches names *and descriptions*,
/// fuzzily (on one repo `--search "risk:"` returned `sev:critical`), so the
/// caller matches the returned names itself. Measured against
/// `gh label list --help` (gh 2.96.0): `-R/--repo`, `-L/--limit int`
/// (default 30) and `--json fields`, with `name` among the fields.
pub(super) fn label_list_argv(repo: &str) -> Vec<String> {
    vec![
        "label".into(),
        "list".into(),
        "--repo".into(),
        repo.into(),
        "--limit".into(),
        LABEL_LIST_LIMIT.to_string(),
        "--json".into(),
        "name".into(),
    ]
}

/// Parse `gh label list --json name` into bare label names, in `gh`'s order.
///
/// A row with no name (or a blank one) is an error: GitHub label names cannot
/// be empty, so a blank name means output this parser does not understand.
fn parse_label_list(stdout: &str) -> Result<Vec<String>, MemoryError> {
    let raw: Vec<LabelJson> = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse `gh label list --json name`: {e}"))
    })?;
    let names: Vec<String> = raw.into_iter().map(|label| label.name).collect();
    // `LabelJson` defaults a missing `name` to "".
    if names.iter().any(|name| name.trim().is_empty()) {
        return Err(MemoryError::Validation(
            "`gh label list --json name` returned a label with no name — the output is not \
             the expected shape, so no label can be reported missing from it"
                .into(),
        ));
    }
    Ok(names)
}

/// What a `gh label list` on `repo` that did not succeed is reported as.
///
/// Its own wording, not [`GhOutput::require_success`]'s: the exit code is
/// printed as a number, a `gh` that a signal killed (no exit code) is called
/// that, and a failure that printed nothing says so instead of ending in a
/// bare colon. The `gh auth status` pointer goes on every non-zero exit and
/// not on a signal kill: an expired or missing token is a common cause of
/// the first, and the pointer is worded as a condition ("if the cause is
/// authentication") because the exit code does not say which cause it was.
fn label_list_failure(repo: &str, out: &GhOutput) -> String {
    let said = out.stderr.trim();
    let what = format!("gh label list on {repo}");
    let auth = "if the cause is authentication, check `gh auth status`";
    match (out.code, said.is_empty()) {
        (Some(code), false) => format!("{what} failed (exit {code}): {said} — {auth}"),
        (Some(code), true) => {
            format!("{what} failed (exit {code}) and printed no error output — {auth}")
        }
        (None, false) => format!("{what} was killed by a signal: {said}"),
        (None, true) => format!("{what} was killed by a signal and printed no error output"),
    }
}

/// Read every label name defined in `repo`. A read, never a write.
///
/// Every way this can fail is an `Err`, and none of them is an empty list: a
/// `gh` that could not start, a non-zero exit (auth, rate limit, unknown
/// repo), output that is not the expected JSON (nothing at all included),
/// and a list long enough to have been truncated. The caller reports each as
/// a *failed read*; an empty `Ok` means `gh` printed an empty list (`[]`).
///
/// A `gh` that did not succeed is [`MemoryError::NotFound`], the variant
/// every refused read in this module is carried in, whatever the cause was.
pub fn repo_labels(gh: &mut dyn GhRunner, repo: &str) -> Result<Vec<String>, MemoryError> {
    let out = gh.run(&label_list_argv(repo))?;
    if !out.success {
        return Err(MemoryError::NotFound(label_list_failure(repo, &out)));
    }
    // A `gh` that exited 0 and printed something else: the error names the
    // repo and keeps what `gh` said on stderr, which is the only clue left.
    let unreadable = |reason: &str| {
        let said = match out.stderr.trim() {
            "" => String::new(),
            said => format!(" (gh also printed: {said})"),
        };
        MemoryError::Validation(format!(
            "gh label list on {repo} exited 0, but its output could not be read as a label list \
             — {reason}{said}"
        ))
    };
    if out.stdout.trim().is_empty() {
        return Err(unreadable("it printed nothing on stdout"));
    }
    let names = parse_label_list(&out.stdout).map_err(|err| match err {
        MemoryError::Validation(reason) => unreadable(&reason),
        other => other,
    })?;
    if names.len() >= LABEL_LIST_LIMIT {
        return Err(MemoryError::Validation(format!(
            "gh label list on {repo} returned {} labels, at least the limit it was asked for — \
             the list may be truncated, so `status` cannot report the labels of {repo}. To check \
             one label, run `gh label list --repo {repo} --search <label> --json name` and \
             look for its exact name in the result",
            names.len()
        )));
    }
    Ok(names)
}

/// Post a comment on an issue.
pub fn comment_on_issue(
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
    body: &str,
) -> Result<(), MemoryError> {
    let out = gh.run(&issue_comment_argv(issue, body))?;
    out.require_success(
        &format!("gh issue comment on {}", issue.canonical()),
        GhFailure::Refused,
    )?;
    Ok(())
}

/// What a base branch's protection rules say about human approval.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "protection", rename_all = "snake_case")]
pub enum BranchProtection {
    /// The branch has no protection rules, or none that require an approving
    /// review. A merge may proceed on Autopilot's own authority.
    NoHumanApprovalRequired,
    /// The branch requires an approving review — either a count of them, or
    /// a code-owner's, or both. Autopilot cannot supply one — a review it
    /// wrote would not be independent even if the API allowed it — so the PR
    /// waits.
    HumanApprovalRequired {
        required_approving_review_count: u64,
        /// A CODEOWNERS approval is required. Independent of the count: a
        /// branch can require a code owner's review with a count of zero,
        /// and keying only on the count would read that as unprotected.
        require_code_owner_reviews: bool,
        /// Whether the rule also applies to administrators. When true there
        /// is no bypass at all, which is the case for this very repository.
        enforce_admins: bool,
    },
    /// The protection rules could not be read. **Not** the same as "no
    /// protection": the commonest cause is a token without admin scope on the
    /// repo, and treating an unreadable rule as an absent one is exactly the
    /// inversion that would merge into a protected branch.
    Unknown { detail: String },
}

impl BranchProtection {
    /// Whether a merge may proceed. `Unknown` answers `false` — the whole
    /// point of the variant.
    pub fn permits_autopilot_merge(&self) -> bool {
        matches!(self, BranchProtection::NoHumanApprovalRequired)
    }
}

#[derive(Deserialize)]
struct ProtectionJson {
    #[serde(default)]
    required_pull_request_reviews: Option<RequiredReviewsJson>,
    #[serde(default)]
    enforce_admins: Option<EnabledJson>,
}

#[derive(Deserialize)]
struct RequiredReviewsJson {
    #[serde(default)]
    required_approving_review_count: u64,
    #[serde(default)]
    require_code_owner_reviews: bool,
}

#[derive(Deserialize)]
struct EnabledJson {
    #[serde(default)]
    enabled: bool,
}

/// Parse a successful `gh api .../protection` response.
pub fn parse_branch_protection(stdout: &str) -> Result<BranchProtection, MemoryError> {
    let raw: ProtectionJson = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse branch protection response: {e}"))
    })?;
    let reviews = raw.required_pull_request_reviews;
    let count = reviews
        .as_ref()
        .map(|r| r.required_approving_review_count)
        .unwrap_or(0);
    let code_owners = reviews
        .as_ref()
        .map(|r| r.require_code_owner_reviews)
        .unwrap_or(false);
    // Either condition alone requires a human. They are independent in the
    // API: a branch may require a code owner's approval with a count of
    // zero, and keying only on the count would read that as unprotected —
    // Autopilot would then attempt a merge GitHub refuses, and report the
    // accurate `HumanApprovalRequired` as a bare `MergeCommandFailed`.
    if count == 0 && !code_owners {
        return Ok(BranchProtection::NoHumanApprovalRequired);
    }
    Ok(BranchProtection::HumanApprovalRequired {
        required_approving_review_count: count,
        require_code_owner_reviews: code_owners,
        enforce_admins: raw.enforce_admins.map(|e| e.enabled).unwrap_or(false),
    })
}

/// One entry of `GET /repos/{repo}/rules/branches/{branch}`'s flat array.
#[derive(Deserialize)]
struct BranchRuleJson {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    parameters: Option<PullRequestRuleJson>,
}

/// The `parameters` of a `pull_request` rule.
///
/// **`require_code_owner_review`, singular** — the rulesets API spells it
/// differently from the classic API's `require_code_owner_reviews`, so
/// reusing [`RequiredReviewsJson`] here would deserialize a required
/// code-owner review as `false` and read a protected branch as open.
#[derive(Deserialize)]
struct PullRequestRuleJson {
    #[serde(default)]
    required_approving_review_count: u64,
    #[serde(default)]
    require_code_owner_review: bool,
}

/// Parse a successful `gh api .../rules/branches/...` response.
///
/// An empty array, or one with no `pull_request` rule, is a real answer:
/// nothing requires a human review. `enforce_admins` has no analogue here —
/// rulesets express exemptions as per-ruleset bypass actors, which this does
/// not read — so it is reported `false`, which understates the constraint and
/// never overstates Autopilot's authority.
pub fn parse_branch_rules(stdout: &str) -> Result<BranchProtection, MemoryError> {
    // `gh api --paginate --slurp` wraps each page in the outer array, so
    // this is a list of *pages*, not a list of rules. Verified against a
    // live ruleset-bearing repository: the unpaginated call returns `[…]`
    // and this one returns `[[…]]`.
    let pages: Vec<Vec<BranchRuleJson>> = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse branch rules response: {e}"))
    })?;
    let mut count = 0;
    let mut code_owners = false;
    for rule in pages.into_iter().flatten() {
        if !rule.r#type.eq_ignore_ascii_case("pull_request") {
            continue;
        }
        let Some(params) = rule.parameters else {
            continue;
        };
        // Several rulesets can apply at once; the strictest wins, which is
        // how GitHub itself composes them.
        count = count.max(params.required_approving_review_count);
        code_owners |= params.require_code_owner_review;
    }
    if count == 0 && !code_owners {
        return Ok(BranchProtection::NoHumanApprovalRequired);
    }
    Ok(BranchProtection::HumanApprovalRequired {
        required_approving_review_count: count,
        require_code_owner_reviews: code_owners,
        enforce_admins: false,
    })
}

/// Read a base branch's review requirement, from both places GitHub keeps
/// one.
///
/// # Why two endpoints, always
///
/// The classic `.../branches/{b}/protection` endpoint and the newer
/// `.../rules/branches/{b}` endpoint describe *different* mechanisms, and a
/// branch can be governed by either or both. Neither is a superset:
///
/// - Classic protection is invisible to the rules endpoint.
/// - Rulesets — repository- and organization-level — are invisible to the
///   classic endpoint, which answers `404` as though nothing protected the
///   branch.
///
/// So asking only the classic one reads a ruleset-protected branch as open,
/// and asking it *first and stopping when it answers* reads a branch with
/// status-check-only classic protection plus an approval-requiring ruleset
/// as open too. Both are the same bug. The only correct question is the
/// conjunction, and the strictest answer wins — which is how GitHub itself
/// composes them.
///
/// The classic endpoint additionally requires **admin** rights, while the
/// rules endpoint needs only read. A token without admin gets `403` from the
/// first and a perfectly good answer from the second, so a `403` must not
/// end the enquiry either: doing so stalled every PR on every poll, forever,
/// for the commonest credential configuration there is.
///
/// # What still holds
///
/// [`BranchProtection::Unknown`] whenever a requirement *might* exist and
/// could not be read: the classic endpoint failed for any reason other than
/// "no classic protection", and the rules endpoint did not independently
/// find a requirement. An unreadable answer is never "proceed".
pub fn branch_protection(
    gh: &mut dyn GhRunner,
    repo: &str,
    branch: &str,
) -> Result<BranchProtection, MemoryError> {
    // A missing executable still propagates. After spawn, timeouts and
    // incomplete responses are unreadable, just like malformed JSON.
    let classic = match classic_protection(gh, repo, branch) {
        Ok(answer) => answer,
        Err(e @ MemoryError::NotFound(_)) => return Err(e),
        Err(e) => ClassicProtection::Unreadable(format!("{repo}@{branch} protection: {e}")),
    };

    // A classic requirement is already the strictest answer available: the
    // rules endpoint can only agree, and asking it would buy nothing but an
    // API call.
    if let ClassicProtection::Answered(p @ BranchProtection::HumanApprovalRequired { .. }) =
        &classic
    {
        return Ok(p.clone());
    }

    let rules = match branch_rules(gh, repo, branch) {
        Ok(answer) => answer,
        Err(e @ MemoryError::NotFound(_)) => return Err(e),
        Err(e) => BranchProtection::Unknown {
            detail: format!("{repo}@{branch} rulesets: {e}"),
        },
    };
    if matches!(rules, BranchProtection::HumanApprovalRequired { .. }) {
        return Ok(rules);
    }

    Ok(match (classic, rules) {
        // An unreadable classic answer holds, wherever it came from. This
        // arm is unreachable today — `parse_branch_protection` never returns
        // `Unknown` — but it is what actually stops the catch-all below from
        // handing back `NoHumanApprovalRequired` if that ever changes.
        // Spelling the *permitting* arm precisely is not enough on its own,
        // because the catch-all returns `other`, and `other` can be
        // `NoHumanApprovalRequired`.
        (ClassicProtection::Answered(unknown @ BranchProtection::Unknown { .. }), _) => unknown,
        // Spelled out rather than `Answered(_)`, so the one classic answer
        // that permits a merge has to be named to get one.
        (
            ClassicProtection::Answered(BranchProtection::NoHumanApprovalRequired)
            | ClassicProtection::Absent,
            BranchProtection::NoHumanApprovalRequired,
        ) => BranchProtection::NoHumanApprovalRequired,
        // The rules endpoint could not answer either.
        (_, unknown @ BranchProtection::Unknown { .. }) => unknown,
        // The rules endpoint found nothing, but the classic one was never
        // readable — so a classic requirement may exist and be invisible to
        // us. Not "unprotected".
        (ClassicProtection::Unreadable(detail), _) => BranchProtection::Unknown { detail },
        (_, other) => other,
    })
}

/// What the classic protection endpoint said.
///
/// Three states, not two: "no classic protection exists" (`404`) and "I
/// could not read whether classic protection exists" (`403`, a network
/// failure, an unreadable body) are the same *failure* to `gh` and opposite
/// *facts* to this module.
enum ClassicProtection {
    Answered(BranchProtection),
    /// `404` — the branch has no classic protection. A real answer.
    Absent,
    Unreadable(String),
}

fn classic_protection(
    gh: &mut dyn GhRunner,
    repo: &str,
    branch: &str,
) -> Result<ClassicProtection, MemoryError> {
    let out = gh.run(&branch_protection_argv(repo, branch))?;
    if out.success {
        // Unparseable is `Unknown`, not `Err`, and the difference is the
        // whole notification path: `Unknown` becomes a hold, which comments
        // on the issue and labels it, whereas an `Err` propagates out of
        // `execute_merge` and leaves the issue with no trace that anything
        // was attempted. A human learns about every refusal from the issue
        // itself, or the refusal may as well not have happened.
        return Ok(match parse_branch_protection(&out.stdout) {
            Ok(p) => ClassicProtection::Answered(p),
            Err(e) => ClassicProtection::Unreadable(format!(
                "{repo}@{branch} protection response was unreadable: {e}"
            )),
        });
    }
    if out.mentions_any(&BRANCH_UNPROTECTED_MARKERS) {
        return Ok(ClassicProtection::Absent);
    }
    Ok(ClassicProtection::Unreadable(format!(
        "gh api branch protection for {repo}@{branch} exited {:?}: {}",
        out.code,
        out.stderr.trim()
    )))
}

/// Read the rulesets in force on a branch.
///
/// A failure here is [`BranchProtection::Unknown`]: a ruleset that cannot be
/// read may require anything.
fn branch_rules(
    gh: &mut dyn GhRunner,
    repo: &str,
    branch: &str,
) -> Result<BranchProtection, MemoryError> {
    let out = gh.run(&branch_rules_argv(repo, branch))?;
    if out.success {
        return Ok(
            parse_branch_rules(&out.stdout).unwrap_or_else(|e| BranchProtection::Unknown {
                detail: format!("{repo}@{branch} ruleset response was unreadable: {e}"),
            }),
        );
    }
    Ok(BranchProtection::Unknown {
        detail: format!(
            "the ruleset lookup for {repo}@{branch} exited {:?}: {}",
            out.code,
            out.stderr.trim()
        ),
    })
}

// ── rung 8: the two reads the Lead's queue is built from ────────────────

/// The `--json` field list [`parse_issue_list`] expects. Named for the same
/// reason [`PR_VIEW_FIELDS`] is: the builder and the parser cannot drift.
///
/// `body` is fetched here rather than with a second per-issue `gh issue view`
/// because [`super::run::IssueBrief`] needs it for the turn prompt, and one
/// list call per repo is the difference between a Lead tick costing one API
/// round trip per repo and one per *issue*.
pub const ISSUE_LIST_FIELDS: &str = "number,title,body,labels,updatedAt";

/// `gh issue list --repo R --label L --state open --json <ISSUE_LIST_FIELDS> --limit N`.
///
/// `--state open` is explicit rather than relying on `gh`'s default: a closed
/// issue that still carries `agent:ready` is not work, and depending on a CLI
/// default to exclude it puts a correctness property in someone else's
/// changelog.
pub fn issue_list_argv(repo: &str, label: &str, limit: u32) -> Vec<String> {
    issue_list_argv_in_state(repo, label, limit, "open")
}

/// `gh issue list --repo R --label L --state closed --json <ISSUE_LIST_FIELDS> --limit N`.
///
/// The counterpart `--state open` excludes by design (see [`issue_list_argv`]):
/// a closed issue is never a dispatch candidate. But a human merge closes the
/// issue (`Closes #n` in the PR body — see `advance::pr_body`) before the
/// next `--state open` listing ever runs again, so nothing revisits it to
/// clear `agent:ready`. This is the other half of that listing: it finds the
/// closed issues the open one is designed never to see, so cleanup can check
/// each one's pull request and clear the label once it confirms the PR
/// merged.
pub fn closed_labeled_issues_argv(repo: &str, label: &str, limit: u32) -> Vec<String> {
    issue_list_argv_in_state(repo, label, limit, "closed")
}

/// The shape both listings share, so the field set and the limit cannot
/// drift between the open listing dispatch reads from and the closed one
/// cleanup reads from.
fn issue_list_argv_in_state(repo: &str, label: &str, limit: u32, state: &str) -> Vec<String> {
    vec![
        "issue".into(),
        "list".into(),
        "--repo".into(),
        repo.into(),
        "--label".into(),
        label.into(),
        "--state".into(),
        state.into(),
        "--json".into(),
        ISSUE_LIST_FIELDS.into(),
        "--limit".into(),
        limit.to_string(),
    ]
}

/// One issue as `gh issue list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IssueListing {
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, deserialize_with = "label_names")]
    pub labels: Vec<String>,
    #[serde(default, rename = "updatedAt")]
    pub updated_at: String,
}

fn label_names<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Vec<LabelJson> = Vec::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .map(|l| l.name)
        .filter(|n| !n.is_empty())
        .collect())
}

/// Parse `gh issue list --json` output.
///
/// An issue numbered 0 is dropped rather than carried: GitHub never issues
/// one, so its only source is a malformed or truncated response, and a
/// `repo#0` reaching the queue would key a dispatch-state drawer that no
/// human command can name.
pub fn parse_issue_list(stdout: &str) -> Result<Vec<IssueListing>, MemoryError> {
    let listings: Vec<IssueListing> = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse `gh issue list --json`: {e}"))
    })?;
    Ok(listings.into_iter().filter(|i| i.number != 0).collect())
}

/// List one repo's issues carrying `label`.
///
/// A failure is an `Err`, never an empty list. Rung 7's lesson: an unreadable
/// collection must not degrade to an empty one — an empty backlog is a
/// confident claim that a repo has no work, and the Lead would act on it by
/// giving that repo's slots to another repo.
pub fn list_labeled_issues(
    gh: &mut dyn GhRunner,
    repo: &str,
    label: &str,
    limit: u32,
) -> Result<Vec<IssueListing>, MemoryError> {
    let out = gh.run(&issue_list_argv(repo, label, limit))?;
    parse_issue_list(out.require_success(
        &format!("gh issue list --label {label} on {repo}"),
        GhFailure::NotFound,
    )?)
}

/// List one repo's **closed** issues still carrying `label`.
///
/// The cleanup counterpart to [`list_labeled_issues`]: it exists to find the
/// issues [`issue_list_argv`]'s `--state open` is designed never to return —
/// see [`closed_labeled_issues_argv`].
pub fn list_closed_labeled_issues(
    gh: &mut dyn GhRunner,
    repo: &str,
    label: &str,
    limit: u32,
) -> Result<Vec<IssueListing>, MemoryError> {
    let out = gh.run(&closed_labeled_issues_argv(repo, label, limit))?;
    parse_issue_list(out.require_success(
        &format!("gh issue list --label {label} --state closed on {repo}"),
        GhFailure::NotFound,
    )?)
}

/// Resolve only a single, same-repository closing PR. A reference alone
/// does not establish that the PR merged or belongs to Autopilot.
pub(super) fn closed_ready_pr(
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
) -> Result<Option<u64>, MemoryError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Closure {
        number: u64,
        state: String,
        labels: Vec<LabelJson>,
        closed_by_pull_requests_references: Vec<ClosingPr>,
    }
    #[derive(Deserialize)]
    struct ClosingPr {
        number: u64,
        repository: Repository,
    }
    #[derive(Deserialize)]
    struct Repository {
        name: String,
        owner: Owner,
    }
    #[derive(Deserialize)]
    struct Owner {
        login: String,
    }

    let out = gh.run(&[
        "issue".into(),
        "view".into(),
        issue.number.to_string(),
        "--repo".into(),
        issue.repo.clone(),
        "--json".into(),
        "number,state,labels,closedByPullRequestsReferences".into(),
    ])?;
    let closure: Closure = serde_json::from_str(
        out.require_success("gh issue view for cleanup", GhFailure::NotFound)?,
    )?;
    let [pr] = closure.closed_by_pull_requests_references.as_slice() else {
        return Ok(None);
    };
    // The request selects the host. GraphQL returns just owner/name,
    // even when the configured target is host/owner/name.
    let mut parts = issue.repo.rsplit('/');
    let (Some(name), Some(owner)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    Ok((closure.number == issue.number
        && closure.state == "CLOSED"
        && closure
            .labels
            .iter()
            .any(|label| label.name == AgentLabel::Ready.as_str())
        && pr.number > 0
        && !owner.is_empty()
        && !name.is_empty()
        && owner.eq_ignore_ascii_case(&pr.repository.owner.login)
        && name.eq_ignore_ascii_case(&pr.repository.name))
    .then_some(pr.number))
}

/// The head that this repository's own PR landed at, if it is merged. A fork
/// can use an identical head branch name.
pub(super) fn landed_head(
    gh: &mut dyn GhRunner,
    repo: &str,
    number: u64,
    branch: &str,
) -> Result<Option<String>, MemoryError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Landing {
        number: u64,
        state: String,
        is_cross_repository: bool,
        head_ref_name: String,
        head_ref_oid: String,
    }
    let out = gh.run(&[
        "pr".into(),
        "view".into(),
        number.to_string(),
        "--repo".into(),
        repo.into(),
        "--json".into(),
        "number,state,isCrossRepository,headRefName,headRefOid".into(),
    ])?;
    let pr: Landing =
        serde_json::from_str(out.require_success("gh pr view for cleanup", GhFailure::NotFound)?)?;
    Ok((pr.number == number
        && pr.state == "MERGED"
        && !pr.is_cross_repository
        && pr.head_ref_name == branch
        && !pr.head_ref_oid.is_empty())
    .then_some(pr.head_ref_oid))
}

/// `gh issue view N --repo R --json comments`.
pub fn issue_comments_argv(issue: &IssueRef) -> Vec<String> {
    vec![
        "issue".into(),
        "view".into(),
        issue.number.to_string(),
        "--repo".into(),
        issue.repo.clone(),
        "--json".into(),
        "comments".into(),
    ]
}

/// One comment on an issue.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IssueComment {
    #[serde(default)]
    pub body: String,
    #[serde(default, rename = "createdAt")]
    pub created_at: String,
    #[serde(default, deserialize_with = "author_login")]
    pub author: String,
}

fn author_login<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Author {
        #[serde(default)]
        login: String,
    }
    // `author` is null on a comment from a deleted account. That is a
    // rendering detail, not a reason to fail the whole poll.
    let raw: Option<Author> = Option::deserialize(deserializer)?;
    Ok(raw.map(|a| a.login).unwrap_or_default())
}

#[derive(Deserialize)]
struct IssueCommentsJson {
    #[serde(default)]
    comments: Vec<IssueComment>,
}

/// Parse `gh issue view --json comments` output.
pub fn parse_issue_comments(stdout: &str) -> Result<Vec<IssueComment>, MemoryError> {
    let raw: IssueCommentsJson = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!(
            "could not parse `gh issue view --json comments`: {e}"
        ))
    })?;
    Ok(raw.comments)
}

/// Read an issue's comment thread, oldest first (the order `gh` returns).
pub fn issue_comments(
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
) -> Result<Vec<IssueComment>, MemoryError> {
    let out = gh.run(&issue_comments_argv(issue))?;
    parse_issue_comments(out.require_success(
        &format!("gh issue view {} --json comments", issue.canonical()),
        GhFailure::NotFound,
    )?)
}

// ── rung 10: finding the PR an IC opened ────────────────────────────────

/// How many PRs one listing reads.
const PR_LIST_LIMIT: usize = 100;

/// Fields [`pr_list_head_argv`] asks for.
///
/// `headRefOid` is the load-bearing one: rung 6 refuses a merge unless the
/// commit a review read is still the PR head, and rung 10 decides whether a
/// PR *needs* reviewing by asking whether a review exists at this SHA. A
/// listing without it could name a PR but never advance it.
pub const PR_LIST_HEAD_FIELDS: &str =
    "number,headRefName,headRefOid,baseRefName,isDraft,url,isCrossRepository";

/// `gh pr list --repo R --head B --state open --json <PR_LIST_HEAD_FIELDS>`.
///
/// `--state open` is explicit for the same reason [`issue_list_argv`] spells
/// it: a merged or closed PR on this branch is not work waiting to advance,
/// and leaning on a CLI default to say so puts a correctness property in
/// someone else's changelog.
///
/// `--limit` is 100 rather than 1. Taking the first of an unknown number
/// would turn the ambiguity [`open_pr_for_branch`] fails closed on into a
/// silent arbitrary pick — and the whole point of the read is to be certain
/// *which* PR is about to be merged.
pub fn pr_list_head_argv(repo: &str, head_branch: &str) -> Vec<String> {
    pr_list_head_argv_in_state(repo, head_branch, "open")
}

/// `gh pr list --repo R --head B --state all --json <PR_LIST_HEAD_FIELDS>`.
///
/// The complement of [`pr_list_head_argv`], and the read that makes opening a
/// pull request safe. [`PrLookup::None`] answers *"no PR is open here"*,
/// which is three different situations — nothing was ever opened, a human
/// closed one, or one merged and the issue stayed open — and only the first
/// of them may be answered by opening a new PR. Re-opening a PR a human
/// closed would overrule the human; opening a second PR for work that already
/// merged would propose an empty diff on every pass, forever.
pub fn pr_list_head_all_states_argv(repo: &str, head_branch: &str) -> Vec<String> {
    pr_list_head_argv_in_state(repo, head_branch, "all")
}

/// The shape both listings share, so `--limit` and the field set cannot drift
/// between the two reads that are compared against each other.
fn pr_list_head_argv_in_state(repo: &str, head_branch: &str, state: &str) -> Vec<String> {
    pr_list_fields(repo, head_branch, state, PR_LIST_HEAD_FIELDS)
}

pub(super) fn pr_list_fields(
    repo: &str,
    head_branch: &str,
    state: &str,
    fields: &str,
) -> Vec<String> {
    vec![
        "pr".into(),
        "list".into(),
        "--repo".into(),
        repo.into(),
        "--head".into(),
        head_branch.into(),
        "--state".into(),
        state.into(),
        "--json".into(),
        fields.into(),
        "--limit".into(),
        PR_LIST_LIMIT.to_string(),
    ]
}

/// One open PR as `gh pr list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PrForBranch {
    pub number: u64,
    #[serde(default, rename = "headRefName")]
    pub head_branch: String,
    #[serde(default, rename = "headRefOid")]
    pub head_sha: String,
    #[serde(default, rename = "baseRefName")]
    pub base_branch: String,
    #[serde(default, rename = "isDraft")]
    pub is_draft: bool,
    #[serde(default)]
    pub url: String,
}

/// Refuse a full list. Forks' PRs could have pushed this repository's own off
/// it.
pub(super) fn require_whole_pr_list(listed: usize) -> Result<(), MemoryError> {
    if listed >= PR_LIST_LIMIT {
        return Err(MemoryError::Validation(format!(
            "`gh pr list` returned {listed} PRs, so some can be missing"
        )));
    }
    Ok(())
}

/// Parse `gh pr list --json` output.
///
/// A PR numbered 0 is dropped on [`parse_issue_list`]'s reasoning: GitHub
/// never issues one, so its only source is a malformed response, and a `#0`
/// reaching [`super::merge::execute_merge`] would name a PR no human command
/// can.
///
/// A fork's PR is dropped too. Anyone can open one from a branch with the same
/// name, and Autopilot opens its own from this repository.
pub fn parse_pr_list_head(stdout: &str) -> Result<Vec<PrForBranch>, MemoryError> {
    #[derive(Deserialize)]
    struct Listed {
        #[serde(flatten)]
        pr: PrForBranch,
        #[serde(default, rename = "isCrossRepository")]
        from_fork: bool,
    }
    let prs: Vec<Listed> = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse `gh pr list --json`: {e}"))
    })?;
    require_whole_pr_list(prs.len())?;
    Ok(prs
        .into_iter()
        .filter(|listed| listed.pr.number != 0 && !listed.from_fork)
        .map(|listed| listed.pr)
        .collect())
}

/// Why [`open_pr_for_branch`] could not name exactly one PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum PrLookup {
    /// Exactly one open PR, and here it is.
    Found(PrForBranch),
    /// No open PR on this branch. Not an error: an IC that went green but
    /// never pushed, a PR a human closed, and a PR already merged all land
    /// here, and each is a fact about the world rather than a failed read.
    None,
    /// More than one open PR shares this head branch. GitHub permits it —
    /// one branch can target several bases — so it is a real state, not an
    /// impossible one.
    ///
    /// **Fails closed.** Picking one would mean the caller merges a PR it
    /// never named, and the two candidates can have different bases and
    /// therefore different blast radii.
    Ambiguous { numbers: Vec<u64> },
}

/// The open PR whose head branch is `head_branch`, if there is exactly one.
///
/// A failed *read* is an `Err`, never [`PrLookup::None`] — rung 7's lesson,
/// applied to this collection too: "no PR here" is a claim rung 10 acts on by
/// reporting the issue as stalled, and an unreadable listing must not be able
/// to make that claim.
pub fn open_pr_for_branch(
    gh: &mut dyn GhRunner,
    repo: &str,
    head_branch: &str,
) -> Result<PrLookup, MemoryError> {
    let out = gh.run(&pr_list_head_argv(repo, head_branch))?;
    let mut prs = parse_pr_list_head(out.require_success(
        &format!("gh pr list --head {head_branch} on {repo}"),
        GhFailure::NotFound,
    )?)?;

    match prs.len() {
        0 => Ok(PrLookup::None),
        1 => Ok(PrLookup::Found(prs.remove(0))),
        _ => {
            let mut numbers: Vec<u64> = prs.iter().map(|p| p.number).collect();
            numbers.sort_unstable();
            Ok(PrLookup::Ambiguous { numbers })
        }
    }
}

/// Whether an open PR other than `pr` is on this issue's branch. The issue's
/// labels, fix and worktree are then that one's.
pub(super) fn has_successor(
    gh: &mut dyn GhRunner,
    issue: &IssueRef,
    pr: u64,
) -> Result<bool, MemoryError> {
    let branch = super::worktree::branch_name(issue);
    Ok(match open_pr_for_branch(gh, &issue.repo, &branch)? {
        PrLookup::None => false,
        PrLookup::Found(open) => open.number != pr,
        PrLookup::Ambiguous { .. } => true,
    })
}

/// Every pull request ever opened on `head_branch`, open or not, oldest
/// number first.
///
/// The guard on [`create_pr`]. A failed read is an `Err` for
/// [`open_pr_for_branch`]'s reason, sharpened: this listing's *empty* answer
/// is what authorizes a GitHub write, so an unreadable one must not be able
/// to produce it. Degrading to "no PRs here" would open a duplicate PR every
/// time `gh` had a bad minute.
pub fn prs_ever_for_branch(
    gh: &mut dyn GhRunner,
    repo: &str,
    head_branch: &str,
) -> Result<Vec<PrForBranch>, MemoryError> {
    let out = gh.run(&pr_list_head_all_states_argv(repo, head_branch))?;
    let mut prs = parse_pr_list_head(out.require_success(
        &format!("gh pr list --state all --head {head_branch} on {repo}"),
        GhFailure::NotFound,
    )?)?;
    prs.sort_by_key(|p| p.number);
    Ok(prs)
}

/// `gh repo view R --json defaultBranchRef`.
///
/// The repository is **positional here and a `--repo` flag everywhere else in
/// this module**, because that is what `gh` accepts: `gh repo view --repo X`
/// is rejected outright with "unknown flag". Measured against the real binary
/// rather than assumed from the other subcommands' shape — every scripted
/// test in this file would pass either way, since a stub sees whatever argv
/// it is handed.
pub fn repo_view_default_branch_argv(repo: &str) -> Vec<String> {
    vec![
        "repo".into(),
        "view".into(),
        repo.into(),
        "--json".into(),
        "defaultBranchRef".into(),
    ]
}

#[derive(Debug, Clone, Deserialize)]
struct DefaultBranchRef {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RepoViewJson {
    #[serde(default, rename = "defaultBranchRef")]
    default_branch_ref: Option<DefaultBranchRef>,
}

/// Parse the default branch out of `gh repo view --json defaultBranchRef`.
///
/// An absent or empty name is an `Err`, never a guess. This value is the
/// **base** of a pull request Autopilot is about to open, so it decides what
/// the diff is measured against and therefore what a reviewer reads and what
/// a merge would land. Falling back to `"main"` would be right on most repos
/// and catastrophically wrong on the rest, and silently either way.
pub fn parse_default_branch(stdout: &str) -> Result<String, MemoryError> {
    let view: RepoViewJson = serde_json::from_str(stdout.trim()).map_err(|e| {
        MemoryError::Validation(format!("could not parse `gh repo view --json`: {e}"))
    })?;
    let name = view
        .default_branch_ref
        .map(|r| r.name.trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        return Err(MemoryError::NotFound(
            "`gh repo view` reported no default branch".into(),
        ));
    }
    Ok(name)
}

/// The repo's default branch, as GitHub reports it.
///
/// Asked of GitHub rather than taken from a local checkout or a stored
/// config, on rung 6's precedent for branch protection: the authoritative
/// answer lives on GitHub, and a local `HEAD` — which is what
/// [`super::lead::RepoTarget::base`] carries on an advance pass — names a
/// commit, not the branch a pull request should target.
pub fn default_branch(gh: &mut dyn GhRunner, repo: &str) -> Result<String, MemoryError> {
    let out = gh.run(&repo_view_default_branch_argv(repo))?;
    parse_default_branch(out.require_success(&format!("gh repo view {repo}"), GhFailure::NotFound)?)
}

/// Lowercased substrings identifying GitHub's "there is already a pull
/// request for this head" refusal.
///
/// Benign, and the reason is a race rather than a bug: [`create_pr`] is only
/// reached after [`prs_ever_for_branch`] answered empty, so reaching this
/// means a PR appeared between the two reads. The next pass's ordinary
/// lookup finds it.
pub(crate) const PR_ALREADY_EXISTS_MARKERS: [&str; 2] =
    ["already exists", "a pull request already exists"];

/// Lowercased substrings identifying GitHub's "this branch has nothing to
/// merge" refusal.
///
/// Two situations that are the same defect seen from different angles: the
/// branch is on the remote but level with the base (*no commits between*), or
/// it is not on the remote at all. Both mean the IC recorded a success and
/// never pushed.
///
/// **Measured, not guessed.** A `gh pr create` against a head branch that
/// does not exist returns, verbatim:
///
/// ```text
/// pull request create failed: GraphQL: Head sha can't be blank, Base sha
/// can't be blank, No commits between main and autopilot/x, Head ref must be
/// a branch (createPullRequest)
/// ```
///
/// — one message carrying all three markers. They are kept separate anyway,
/// because the *level with the base* case yields only the first.
pub(crate) const PR_NO_COMMITS_MARKERS: [&str; 3] = [
    "no commits between",
    "head ref must be a branch",
    "head sha can't be blank",
];

/// What [`create_pr`] did.
///
/// The two refusals are values rather than errors for
/// [`LABEL_ALREADY_EXISTS_MARKERS`]'s reason: both arrive as a non-zero exit
/// alongside genuine failures, and only the caller knows that one of them is
/// a lost race and the other is a report about an IC. Anything this cannot
/// name stays an `Err`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "creation", rename_all = "snake_case")]
pub enum PrCreation {
    Created {
        number: u64,
        url: String,
    },
    /// A pull request for this head already exists. See
    /// [`PR_ALREADY_EXISTS_MARKERS`].
    AlreadyExists,
    /// GitHub refused: the head branch carries nothing the base does not
    /// already have, or is not on the remote at all. See
    /// [`PR_NO_COMMITS_MARKERS`].
    BranchNotPushed {
        detail: String,
    },
}

/// `gh pr create --repo R --head H --base B --title T --body BODY`.
///
/// Every field `gh pr create` would otherwise prompt for is supplied, so the
/// call cannot block an unattended pass waiting on a terminal that is not
/// there. `--head` and `--base` are explicit for
/// [`pr_list_head_argv`]'s reason, and the base especially: `gh` would
/// otherwise infer it from the checkout's tracking configuration, which is
/// operator state rather than repo policy.
pub fn pr_create_argv(
    repo: &str,
    head_branch: &str,
    base_branch: &str,
    title: &str,
    body: &str,
) -> Vec<String> {
    vec![
        "pr".into(),
        "create".into(),
        "--repo".into(),
        repo.into(),
        "--head".into(),
        head_branch.into(),
        "--base".into(),
        base_branch.into(),
        "--title".into(),
        title.into(),
        "--body".into(),
        body.into(),
    ]
}

/// The pull request number in `gh pr create`'s output.
///
/// `gh` prints the new PR's URL, and the number is its last path segment.
/// Scanned over every whitespace-separated token rather than by assuming the
/// URL is alone on the last line, because `gh` also emits notices on stdout
/// and their placement is not a contract. A `#0` is rejected on
/// [`parse_pr_list_head`]'s reasoning.
pub fn parse_pr_create(stdout: &str) -> Option<(u64, String)> {
    stdout.split_whitespace().rev().find_map(|token| {
        let url = token.trim_end_matches(['.', ',', ')']);
        let (_, tail) = url.rsplit_once("/pull/")?;
        let number: u64 = tail.parse().ok()?;
        (number != 0).then(|| (number, url.to_string()))
    })
}

/// Open a pull request for `head_branch`.
///
/// **Callers must have established that no pull request has ever existed on
/// this branch** ([`prs_ever_for_branch`]). This function does not re-check:
/// it is the write, not the guard.
pub fn create_pr(
    gh: &mut dyn GhRunner,
    repo: &str,
    head_branch: &str,
    base_branch: &str,
    title: &str,
    body: &str,
) -> Result<PrCreation, MemoryError> {
    let out = gh.run(&pr_create_argv(repo, head_branch, base_branch, title, body))?;
    if !out.success {
        // Ordered so the lost race is recognised before the empty-diff
        // report: GitHub's "already exists" message *quotes the existing PR's
        // URL*, and that URL contains no marker of its own, but a future
        // rewording that mentioned both would otherwise be read as the
        // alarming one.
        if out.mentions_any(&PR_ALREADY_EXISTS_MARKERS) {
            return Ok(PrCreation::AlreadyExists);
        }
        if out.mentions_any(&PR_NO_COMMITS_MARKERS) {
            // Taken from whichever stream carried it. The classification
            // above reads stdout *and* stderr, so a `gh` that reported the
            // refusal on stdout would otherwise be named `BranchNotPushed`
            // with an empty `detail` — an operator told "the IC recorded a
            // success without pushing:" and then nothing.
            let detail = match out.stderr.trim() {
                "" => out.stdout.trim(),
                stderr => stderr,
            };
            return Ok(PrCreation::BranchNotPushed {
                detail: detail.to_string(),
            });
        }
        return Err(MemoryError::Validation(format!(
            "gh pr create {head_branch} -> {base_branch} on {repo} failed (exit {:?}): {}",
            out.code,
            out.stderr.trim()
        )));
    }
    match parse_pr_create(&out.stdout) {
        Some((number, url)) => Ok(PrCreation::Created { number, url }),
        // A `gh` that exited zero and printed no PR URL has created something
        // this code cannot name. Failing here rather than returning a
        // number-less success keeps every downstream step — the review, the
        // merge — addressed to a pull request that was actually identified.
        None => Err(MemoryError::Validation(format!(
            "gh pr create on {repo} succeeded but printed no pull request URL: {}",
            out.stdout.trim()
        ))),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A [`GhRunner`] that replays a fixed script and records what it was
    /// asked to run. The whole reason [`GhRunner`] is a trait.
    pub(crate) struct ScriptedGh {
        pub(crate) seen: Vec<Vec<String>>,
        responses: std::collections::VecDeque<Result<GhOutput, MemoryError>>,
    }

    impl ScriptedGh {
        pub(crate) fn new(responses: Vec<Result<GhOutput, MemoryError>>) -> Self {
            Self {
                seen: Vec::new(),
                responses: responses.into(),
            }
        }
    }

    impl GhRunner for ScriptedGh {
        fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
            self.seen.push(args.to_vec());
            self.responses.pop_front().unwrap_or_else(|| {
                panic!(
                    "ScriptedGh ran out of responses on call {}: {}",
                    self.seen.len(),
                    args.join(" ")
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::ScriptedGh;
    use super::*;

    #[test]
    fn a_cancelled_call_does_not_even_try_to_start_gh() {
        let mut cli = GhCli {
            bin: PathBuf::new(),
            cwd: PathBuf::new(),
            timeout: Duration::from_secs(60),
        };
        let error = cli.run_cancellable(&[], || true).unwrap_err();
        assert!(
            matches!(error, MemoryError::Validation(ref detail) if detail.contains("interrupted"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_stalled_gh_is_killed_even_if_a_helper_holds_the_pipe() {
        use std::time::Duration;

        for script in ["sleep 2; touch leaked", "(sleep 2; touch leaked) & exit 0"] {
            let dir = tempfile::tempdir().unwrap();
            let mut cli = GhCli {
                bin: "/bin/sh".into(),
                cwd: dir.path().into(),
                timeout: Duration::from_millis(400),
            };
            let error = cli.run(&["-c".into(), script.into()]).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("timed out"), "{message}");
            assert!(!message.contains(script));
            std::thread::sleep(Duration::from_secs(2));
            assert!(!dir.path().join("leaked").exists());
        }
    }

    /// `gh` runs in a checkout or worktree, where a relative PATH entry such
    /// as `.` would reach a file the repository planted.
    #[test]
    fn gh_is_never_found_through_a_relative_path_entry() {
        let (planted, relative) = super::super::run::planted_relative_path_entry("gh");
        let err = gh_binary_in(relative.as_os_str()).unwrap_err();
        assert!(matches!(err, MemoryError::NotFound(_)), "{err}");
        let found = gh_binary_in(planted.path().as_os_str()).unwrap();
        assert_eq!(found, planted.path().join("gh"));
    }

    // ── rung 8: the queue's two reads ───────────────────────────────────

    #[test]
    fn the_issue_list_argv_names_the_repo_the_label_and_the_open_state() {
        let argv = issue_list_argv("owner/repo", "agent:ready", 50);
        assert_eq!(argv[0], "issue");
        assert_eq!(argv[1], "list");
        assert!(argv.windows(2).any(|w| w == ["--repo", "owner/repo"]));
        assert!(argv.windows(2).any(|w| w == ["--label", "agent:ready"]));
        // Explicit, not inherited from a CLI default: a closed issue that
        // still carries `agent:ready` is not work.
        assert!(argv.windows(2).any(|w| w == ["--state", "open"]));
        assert!(argv.windows(2).any(|w| w == ["--limit", "50"]));
        assert!(argv.windows(2).any(|w| w == ["--json", ISSUE_LIST_FIELDS]));
    }

    #[test]
    fn the_closed_listing_differs_from_the_open_one_in_exactly_the_state() {
        // Same reasoning as the PR listings' pair: a drift in the field set
        // or the limit would make cleanup's closed read answer a different
        // question than dispatch's open one.
        let open = issue_list_argv("owner/repo", "agent:ready", 50);
        let closed = closed_labeled_issues_argv("owner/repo", "agent:ready", 50);
        assert_eq!(open.len(), closed.len());
        let differences: Vec<_> = open
            .iter()
            .zip(&closed)
            .filter(|(a, b)| a != b)
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(differences, vec![("open", "closed")]);
    }

    #[test]
    fn the_issue_list_field_list_covers_everything_the_parser_reads() {
        for field in ["number", "title", "body", "labels", "updatedAt"] {
            assert!(
                ISSUE_LIST_FIELDS.split(',').any(|f| f == field),
                "{field} is read by IssueListing but not requested"
            );
        }
    }

    #[test]
    fn parse_issue_list_reads_numbers_titles_bodies_and_label_names() {
        let listings = parse_issue_list(
            r#"[{"number":7,"title":"T","body":"B",
                 "labels":[{"name":"agent:ready"},{"name":"priority:high"}],
                 "updatedAt":"2026-09-02T00:00:00Z"}]"#,
        )
        .unwrap();
        assert_eq!(listings.len(), 1);
        assert_eq!(listings[0].number, 7);
        assert_eq!(listings[0].title, "T");
        assert_eq!(listings[0].body, "B");
        assert_eq!(listings[0].labels, vec!["agent:ready", "priority:high"]);
    }

    #[test]
    fn parse_issue_list_accepts_an_empty_backlog() {
        assert!(parse_issue_list("[]").unwrap().is_empty());
    }

    #[test]
    fn parse_issue_list_tolerates_missing_optional_fields() {
        // Degrades to empty strings, never to an error: a missing body is a
        // thin turn prompt, not a reason to skip a repo.
        let listings = parse_issue_list(r#"[{"number":7}]"#).unwrap();
        assert_eq!(listings[0].number, 7);
        assert!(listings[0].body.is_empty());
        assert!(listings[0].labels.is_empty());
    }

    #[test]
    fn parse_issue_list_drops_an_issue_numbered_zero() {
        // GitHub never issues one, so its only source is a malformed
        // response — and `repo#0` would key a drawer no command can name.
        let listings = parse_issue_list(r#"[{"number":0,"title":"junk"},{"number":5}]"#).unwrap();
        assert_eq!(listings.len(), 1);
        assert_eq!(listings[0].number, 5);
    }

    #[test]
    fn an_unparseable_listing_is_an_error_never_an_empty_backlog() {
        // Rung 7's lesson 21: an empty backlog is a confident claim that a
        // repo has no work, and the Lead acts on it by giving the repo's
        // slots away.
        assert!(parse_issue_list("not json").is_err());
        assert!(parse_issue_list("{}").is_err());
    }

    #[test]
    fn a_failed_listing_call_is_an_error_never_an_empty_backlog() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed("", "HTTP 403"))]);
        assert!(list_labeled_issues(&mut gh, "owner/repo", "agent:ready", 10).is_err());
    }

    #[test]
    fn list_closed_labeled_issues_sends_the_closed_argv_and_parses_the_result() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(
            r#"[{"number":403,"title":"T","body":"","labels":[{"name":"agent:ready"}],
                 "updatedAt":"2026-11-12T00:00:00Z"}]"#,
        ))]);
        let listed = list_closed_labeled_issues(&mut gh, "owner/repo", "agent:ready", 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].number, 403);
        assert_eq!(gh.seen.len(), 1);
        assert!(gh.seen[0].windows(2).any(|w| w == ["--state", "closed"]));
    }

    #[test]
    fn a_failed_closed_listing_call_is_an_error_never_an_empty_backlog() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed("", "HTTP 403"))]);
        assert!(list_closed_labeled_issues(&mut gh, "owner/repo", "agent:ready", 10).is_err());
    }

    #[test]
    fn parse_issue_comments_reads_body_author_and_creation_time_in_order() {
        let comments = parse_issue_comments(
            r#"{"comments":[
                {"author":{"login":"a"},"body":"first","createdAt":"2026-09-01T00:00:00Z"},
                {"author":{"login":"b"},"body":"second","createdAt":"2026-09-02T00:00:00Z"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].body, "first");
        assert_eq!(comments[0].author, "a");
        assert_eq!(comments[1].created_at, "2026-09-02T00:00:00Z");
    }

    #[test]
    fn a_comment_from_a_deleted_account_does_not_fail_the_whole_poll() {
        let comments =
            parse_issue_comments(r#"{"comments":[{"author":null,"body":"x","createdAt":"t"}]}"#)
                .unwrap();
        assert_eq!(comments.len(), 1);
        assert!(comments[0].author.is_empty());
    }

    #[test]
    fn an_issue_with_no_comments_parses_as_an_empty_thread() {
        assert!(parse_issue_comments(r#"{"comments":[]}"#)
            .unwrap()
            .is_empty());
        assert!(parse_issue_comments("{}").unwrap().is_empty());
    }

    fn issue() -> IssueRef {
        IssueRef::new("owner/repo", 42)
    }

    // ── argv ────────────────────────────────────────────────────────────

    #[test]
    fn every_argv_targets_the_repo_explicitly() {
        // A cwd-inferred target is the one mistake in this module that merges
        // the wrong thing.
        let argvs = vec![
            label_create_argv("owner/repo", AgentLabel::Ready),
            issue_view_labels_argv(&issue()),
            issue_edit_labels_argv(&issue(), &["agent:ready".into()], &[]),
            issue_comment_argv(&issue(), "hello"),
            pr_view_argv("owner/repo", 7),
            pr_merge_argv("owner/repo", 7, MergeStrategy::Squash, true),
        ];
        for argv in argvs {
            assert!(
                argv.contains(&"--repo".to_string()),
                "argv must name the repo: {argv:?}"
            );
            assert!(
                argv.contains(&"owner/repo".to_string()),
                "argv must name the repo: {argv:?}"
            );
        }
    }

    #[test]
    fn the_pr_view_field_list_covers_every_field_the_parser_reads() {
        // The builder and the parser drift apart silently otherwise: a field
        // dropped from the request parses as `default` rather than erroring.
        for field in [
            "state",
            "isDraft",
            "mergeable",
            "mergeStateStatus",
            "baseRefName",
            "headRefName",
            "headRefOid",
            "url",
        ] {
            assert!(
                PR_VIEW_FIELDS.split(',').any(|f| f == field),
                "{field} must be requested"
            );
        }
    }

    #[test]
    fn a_merge_argv_always_names_exactly_one_strategy() {
        for strategy in [
            MergeStrategy::Squash,
            MergeStrategy::Merge,
            MergeStrategy::Rebase,
        ] {
            let argv = pr_merge_argv("owner/repo", 7, strategy, false);
            let flags = argv
                .iter()
                .filter(|a| ["--squash", "--merge", "--rebase"].contains(&a.as_str()))
                .count();
            assert_eq!(flags, 1, "gh requires exactly one: {argv:?}");
            assert!(!argv.contains(&"--delete-branch".to_string()));
        }
    }

    #[test]
    fn the_merge_argv_pins_the_head_commit() {
        // Closes the window between our head check and the merge call: a push
        // landing in it would merge a commit no reviewer read.
        let argv = pr_merge_argv_at("owner/repo", 7, MergeStrategy::Squash, true, "abc123");
        let idx = argv
            .iter()
            .position(|a| a == "--match-head-commit")
            .expect("the head commit must be pinned");
        assert_eq!(argv[idx + 1], "abc123");
        assert!(argv.contains(&"--delete-branch".to_string()));
    }

    #[test]
    fn merge_strategy_parses_case_insensitively_and_rejects_junk() {
        assert_eq!(MergeStrategy::parse("SQUASH"), Some(MergeStrategy::Squash));
        assert_eq!(
            MergeStrategy::parse(" rebase "),
            Some(MergeStrategy::Rebase)
        );
        assert_eq!(MergeStrategy::parse("fast-forward"), None);
        assert_eq!(MergeStrategy::default(), MergeStrategy::Squash);
    }

    #[test]
    fn label_edit_argv_emits_one_flag_per_label() {
        let argv = issue_edit_labels_argv(
            &issue(),
            &["agent:exhausted".into()],
            &["agent:ready".into(), "agent:blocked".into()],
        );
        assert_eq!(
            argv.iter().filter(|a| *a == "--add-label").count(),
            1,
            "{argv:?}"
        );
        assert_eq!(
            argv.iter().filter(|a| *a == "--remove-label").count(),
            2,
            "{argv:?}"
        );
    }

    #[test]
    fn the_protection_argv_is_the_rest_path_for_the_base_branch() {
        assert_eq!(
            branch_protection_argv("owner/repo", "main"),
            vec![
                "api".to_string(),
                "repos/owner/repo/branches/main/protection".to_string()
            ]
        );
    }

    // ── parsing ─────────────────────────────────────────────────────────

    #[test]
    fn a_pr_view_response_parses_every_field() {
        let snap = parse_pr_view(
            r#"{"state":"OPEN","isDraft":false,"mergeable":"MERGEABLE",
                "mergeStateStatus":"CLEAN","baseRefName":"main",
                "headRefName":"autopilot/owner-repo-42","headRefOid":"deadbeef",
                "reviewDecision":"APPROVED",
                "url":"https://github.com/owner/repo/pull/7"}"#,
        )
        .unwrap();
        assert_eq!(snap.state, "OPEN");
        assert!(!snap.is_draft);
        assert_eq!(snap.head_ref_oid, "deadbeef");
        assert_eq!(snap.base_ref_name, "main");
        assert!(snap.human_approved());
    }

    #[test]
    fn a_missing_field_degrades_to_empty_not_to_an_error() {
        // Schema drift in `gh` must fail toward "hold", not toward a merge:
        // an empty head oid matches no recorded review and an empty merge
        // state is not CLEAN.
        let snap = parse_pr_view(r#"{"state":"OPEN"}"#).unwrap();
        assert_eq!(snap.head_ref_oid, "");
        assert_eq!(snap.merge_state_status, "");
        assert_eq!(snap.mergeable, "");
        assert!(
            !snap.human_approved(),
            "a missing reviewDecision is not an approval"
        );
    }

    #[test]
    fn only_the_literal_approved_counts_as_an_approval() {
        for decision in ["REVIEW_REQUIRED", "CHANGES_REQUESTED", ""] {
            let snap = parse_pr_view(&format!(
                r#"{{"state":"OPEN","reviewDecision":"{decision}"}}"#
            ))
            .unwrap();
            assert!(!snap.human_approved(), "{decision:?}");
        }
        let snap = parse_pr_view(r#"{"state":"OPEN","reviewDecision":"approved"}"#).unwrap();
        assert!(snap.human_approved(), "GitHub's casing is not a contract");
    }

    #[test]
    fn the_pr_view_asks_for_the_review_decision() {
        // Without the field the snapshot's `reviewDecision` is always empty,
        // and an approved PR on a protected branch would hold forever.
        assert!(
            PR_VIEW_FIELDS.contains("reviewDecision"),
            "{PR_VIEW_FIELDS}"
        );
    }

    #[test]
    fn unparseable_pr_view_output_is_an_error() {
        assert!(parse_pr_view("not json").is_err());
    }

    #[test]
    fn issue_labels_parse_to_bare_names() {
        let names = parse_issue_labels(
            r#"{"labels":[{"name":"agent:ready","color":"0e8a16"},{"name":"bug"}]}"#,
        )
        .unwrap();
        assert_eq!(names, vec!["agent:ready".to_string(), "bug".to_string()]);
    }

    #[test]
    fn an_issue_with_no_labels_parses_to_an_empty_list() {
        assert!(parse_issue_labels(r#"{"labels":[]}"#).unwrap().is_empty());
        assert!(parse_issue_labels(r#"{}"#).unwrap().is_empty());
    }

    // ── branch protection ───────────────────────────────────────────────

    #[test]
    fn a_branch_requiring_an_approval_blocks_autopilot() {
        let p = parse_branch_protection(
            r#"{"required_pull_request_reviews":{"required_approving_review_count":1},
                "enforce_admins":{"enabled":true}}"#,
        )
        .unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: true,
            }
        );
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn this_repositorys_own_protection_body_parses_as_requiring_a_human() {
        // Captured verbatim from `gh api repos/ironrace/ironmem/branches/
        // main/protection` on 2026-08-31, trimmed of the `url` fields. A
        // hand-written fixture proves the parser handles what its author
        // imagined; this proves it handles what GitHub actually sends to the
        // one repository this code has to be right about.
        let p = parse_branch_protection(
            r#"{"required_pull_request_reviews":{"dismiss_stale_reviews":true,
                "require_code_owner_reviews":false,"require_last_push_approval":false,
                "required_approving_review_count":1},
                "required_signatures":{"enabled":false},
                "enforce_admins":{"enabled":true},
                "required_linear_history":{"enabled":false},
                "allow_force_pushes":{"enabled":false},
                "allow_deletions":{"enabled":false},
                "block_creations":{"enabled":false},
                "required_conversation_resolution":{"enabled":false},
                "lock_branch":{"enabled":false},
                "allow_fork_syncing":{"enabled":false}}"#,
        )
        .unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: true,
            }
        );
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn this_repositorys_own_pr_view_body_parses_as_awaiting_a_review() {
        // Captured verbatim from `gh pr view 324 --json …` on 2026-08-31,
        // with gh 2.96.0. The state that defeated the old guard ordering:
        // BLOCKED *because* the approval is missing, not because anything is
        // wrong with the branch.
        let snap = parse_pr_view(
            r#"{"baseRefName":"main","mergeStateStatus":"BLOCKED",
                "reviewDecision":"REVIEW_REQUIRED","state":"OPEN"}"#,
        )
        .unwrap();
        assert_eq!(snap.merge_state_status, "BLOCKED");
        assert!(!snap.human_approved(), "REVIEW_REQUIRED is not an approval");
    }

    #[test]
    fn an_empty_ruleset_array_is_an_answer_not_a_failure() {
        // What `gh api repos/ironrace/ironmem/rules/branches/main` returns
        // today. Reached only when the classic endpoint 404s, but it must
        // parse rather than error when it is.
        assert_eq!(
            parse_branch_rules("[[]]").unwrap(),
            BranchProtection::NoHumanApprovalRequired
        );
    }

    #[test]
    fn protection_without_a_review_requirement_permits_a_merge() {
        let p = parse_branch_protection(
            r#"{"required_status_checks":{"strict":true},"enforce_admins":{"enabled":false}}"#,
        )
        .unwrap();
        assert_eq!(p, BranchProtection::NoHumanApprovalRequired);
        assert!(p.permits_autopilot_merge());
    }

    #[test]
    fn a_code_owner_requirement_counts_even_with_a_zero_review_count() {
        // Independent fields in the API. Keying only on the count would read
        // this branch as unprotected and turn an accurate
        // `HumanApprovalRequired` into a bare `MergeCommandFailed`.
        let p = parse_branch_protection(
            r#"{"required_pull_request_reviews":{"required_approving_review_count":0,
                "require_code_owner_reviews":true}}"#,
        )
        .unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 0,
                require_code_owner_reviews: true,
                enforce_admins: false,
            }
        );
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn a_zero_approval_requirement_is_not_a_requirement() {
        let p = parse_branch_protection(
            r#"{"required_pull_request_reviews":{"required_approving_review_count":0,
                "require_code_owner_reviews":false}}"#,
        )
        .unwrap();
        assert_eq!(p, BranchProtection::NoHumanApprovalRequired);
    }

    #[test]
    fn a_404_asks_the_rulesets_endpoint_before_concluding_anything() {
        // The classic endpoint 404s both for an unprotected branch and for
        // one protected entirely by a ruleset. Only the second endpoint
        // tells them apart.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "gh: Branch not protected (HTTP 404)")),
            Ok(GhOutput::ok("[[]]")),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert_eq!(p, BranchProtection::NoHumanApprovalRequired);
        assert_eq!(
            gh.seen[1],
            branch_rules_argv("owner/repo", "main"),
            "the 404 must be followed by the ruleset lookup"
        );
        assert_eq!(gh.seen.len(), 2);
    }

    #[test]
    fn a_ruleset_requiring_an_approval_is_protection_the_classic_endpoint_cannot_see() {
        // The finding this test exists for: a repo that adopted rulesets has
        // no classic protection, so reading the 404 as "unprotected" sent
        // Autopilot to `gh pr merge` against a branch requiring a human.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "gh: Branch not protected (HTTP 404)")),
            Ok(GhOutput::ok(
                r#"[[{"type":"creation"},
                     {"type":"pull_request","parameters":{
                         "required_approving_review_count":1,
                         "require_code_owner_review":false}}]]"#,
            )),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                // No analogue in the rulesets API — understated, never
                // overstated.
                enforce_admins: false,
            }
        );
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn a_ruleset_code_owner_requirement_is_read_from_the_singular_field_name() {
        // The rulesets API spells it `require_code_owner_review`; the
        // classic one spells it `..._reviews`. Reusing the classic parser
        // here would read a required code-owner review as `false`.
        let p = parse_branch_rules(
            r#"[[{"type":"pull_request","parameters":{
                 "required_approving_review_count":0,
                 "require_code_owner_review":true}}]]"#,
        )
        .unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 0,
                require_code_owner_reviews: true,
                enforce_admins: false,
            }
        );
    }

    #[test]
    fn rules_split_across_pages_compose_to_the_strictest_of_them() {
        let p = parse_branch_rules(
            r#"[[{"type":"pull_request","parameters":{
                     "required_approving_review_count":1,
                     "require_code_owner_review":false}}],
                 [{"type":"pull_request","parameters":{
                     "required_approving_review_count":2,
                     "require_code_owner_review":true}}]]"#,
        )
        .unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 2,
                require_code_owner_reviews: true,
                enforce_admins: false,
            }
        );
    }

    #[test]
    fn the_rules_lookup_asks_for_every_page() {
        // The endpoint returns one element per *rule*, not per ruleset, and
        // pages at 30. A truncated first page missing the `pull_request`
        // rule is shape-identical to a branch that requires no review, so an
        // unpaginated call would read a protected branch as open — the very
        // failure the ruleset lookup was added to prevent.
        let argv = branch_rules_argv("owner/repo", "main");
        assert!(argv.contains(&"--paginate".to_string()), "{argv:?}");
        assert!(
            argv.contains(&"--slurp".to_string()),
            "without --slurp the pages are concatenated into invalid JSON: {argv:?}"
        );
    }

    #[test]
    fn an_unreadable_protection_body_holds_instead_of_erroring_out() {
        // An `Err` propagates out of `execute_merge` and leaves the issue
        // with no comment, no label and no record — from the issue's point
        // of view nothing happened. `Unknown` becomes a hold, which tells
        // the human.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::ok("not json at all")),
            Ok(GhOutput::ok("[[]]")),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert!(matches!(p, BranchProtection::Unknown { .. }), "{p:?}");
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn an_unreadable_ruleset_body_holds_too() {
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "gh: Branch not protected (HTTP 404)")),
            Ok(GhOutput::ok("{}")),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert!(matches!(p, BranchProtection::Unknown { .. }), "{p:?}");
    }

    #[test]
    fn the_repo_is_encoded_into_the_path_just_as_the_branch_is() {
        // `validate_repo` is permissive on character set, so a `?` here
        // would truncate the path to `repos/owner/repo` — a plain repository
        // object, which every field of `ProtectionJson` being optional would
        // parse cleanly as "no approval required".
        let argv = branch_protection_argv("own?er/re#po", "main");
        assert_eq!(argv[1], "repos/own%3Fer/re%23po/branches/main/protection");
        assert!(!argv[1].contains('?') && !argv[1].contains('#'));
    }

    #[test]
    fn a_ruleset_lookup_that_fails_holds_rather_than_reading_as_unprotected() {
        // The classic 404 answered nothing, so an unanswered ruleset lookup
        // leaves the question genuinely open.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "gh: Branch not protected (HTTP 404)")),
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert!(matches!(p, BranchProtection::Unknown { .. }), "{p:?}");
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn a_branch_name_is_encoded_as_one_path_segment() {
        // `release/1.0` is the ordinary case: the endpoint takes the branch
        // as a single segment, so an unencoded slash addresses a different
        // resource entirely.
        assert_eq!(
            branch_protection_argv("owner/repo", "release/1.0"),
            vec![
                "api".to_string(),
                "repos/owner/repo/branches/release%2F1.0/protection".to_string()
            ]
        );
        assert_eq!(
            branch_rules_argv("owner/repo", "release/1.0")[1],
            "repos/owner/repo/rules/branches/release%2F1.0"
        );
    }

    #[test]
    fn a_fragment_character_cannot_truncate_the_protection_path() {
        // The dangerous one: an unencoded `#` ends the path at the fragment,
        // so the request becomes a plain "get branch" that answers 200 —
        // and `ProtectionJson`'s fields are all optional, so that unrelated
        // body parses as "no approval required".
        let argv = branch_protection_argv("owner/repo", "feat#1");
        assert_eq!(argv[1], "repos/owner/repo/branches/feat%231/protection");
        assert!(!argv[1].contains('#'));
    }

    #[test]
    fn an_ordinary_branch_name_is_left_alone() {
        assert_eq!(
            branch_protection_argv("owner/repo", "main")[1],
            "repos/owner/repo/branches/main/protection"
        );
    }

    #[test]
    fn the_rules_argv_is_the_rest_path_for_the_branch() {
        assert_eq!(
            branch_rules_argv("owner/repo", "main")[1],
            "repos/owner/repo/rules/branches/main"
        );
    }

    #[test]
    fn a_stray_404_in_an_unrelated_failure_does_not_unlock_a_merge() {
        // The one place a failed `gh` call means "proceed", so the match is
        // anchored to the status phrase: a request id, a docs URL or a
        // rate-limit body that merely contains the digits must still hold.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed(
                "",
                "HTTP 500: server error (request id 404abc, see https://docs.github.com/rest/404)",
            )),
            // the rules endpoint is still consulted — it needs no admin —
            // but finding no ruleset cannot vouch for the classic
            // protection we were unable to read
            Ok(GhOutput::ok("[[]]")),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert!(matches!(p, BranchProtection::Unknown { .. }), "{p:?}");
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn a_403_is_unknown_and_therefore_blocks() {
        // The inversion that would merge into a protected branch: a token
        // without admin scope cannot read protection, and "cannot read" is
        // not "not protected".
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "HTTP 403: Forbidden")),
            Ok(GhOutput::ok("[[]]")),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert!(matches!(p, BranchProtection::Unknown { .. }));
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn no_combination_of_the_two_endpoints_reads_as_open_unless_both_said_so() {
        // The safety property the whole lattice exists for, checked
        // exhaustively rather than by reading the match arms. `classic ×
        // rules`, every combination, with the one permitted route to
        // `NoHumanApprovalRequired` named explicitly.
        let requires = r#"{"required_pull_request_reviews":
            {"required_approving_review_count":1}}"#;
        let permits = r#"{"required_status_checks":{"strict":true}}"#;
        let rules_require = r#"[[{"type":"pull_request","parameters":{
            "required_approving_review_count":1,
            "require_code_owner_review":false}}]]"#;

        let classics = [
            ("answered: requires", GhOutput::ok(requires)),
            ("answered: permits", GhOutput::ok(permits)),
            ("absent (404)", GhOutput::failed("", "HTTP 404")),
            ("unreadable (403)", GhOutput::failed("", "HTTP 403")),
            ("unreadable (bad body)", GhOutput::ok("{{{")),
        ];
        let rules = [
            ("requires", GhOutput::ok(rules_require)),
            ("none", GhOutput::ok("[[]]")),
            ("unreadable", GhOutput::failed("", "HTTP 500")),
            ("bad body", GhOutput::ok("not json")),
        ];

        for (cname, c) in &classics {
            for (rname, r) in &rules {
                let mut gh = ScriptedGh::new(vec![Ok(c.clone()), Ok(r.clone())]);
                let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
                let classic_permits = *cname == "answered: permits";
                let classic_absent = *cname == "absent (404)";
                let rules_none = *rname == "none";
                let may_merge = (classic_permits || classic_absent) && rules_none;
                assert_eq!(
                    p.permits_autopilot_merge(),
                    may_merge,
                    "classic={cname}, rules={rname} gave {p:?}"
                );
            }
        }
    }

    #[test]
    fn a_403_still_consults_the_rules_endpoint_which_needs_no_admin() {
        // The classic endpoint requires admin rights. A token without them
        // gets 403 on every poll forever — so ending the enquiry there
        // stalled every PR permanently for the commonest credential setup
        // there is. The rules endpoint needs only read access and can still
        // find a requirement.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::failed("", "HTTP 403: Must have admin rights")),
            Ok(GhOutput::ok(
                r#"[[{"type":"pull_request","parameters":{
                     "required_approving_review_count":1,
                     "require_code_owner_review":false}}]]"#,
            )),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 1,
                require_code_owner_reviews: false,
                enforce_admins: false,
            },
            "an unreadable classic endpoint must not hide a ruleset requirement"
        );
    }

    #[test]
    fn classic_protection_without_a_review_requirement_still_asks_about_rulesets() {
        // A branch can carry classic protection for status checks only *and*
        // an organization ruleset requiring an approval. Stopping as soon as
        // the classic endpoint answered read that branch as open.
        let mut gh = ScriptedGh::new(vec![
            Ok(GhOutput::ok(
                r#"{"required_status_checks":{"strict":true},"enforce_admins":{"enabled":false}}"#,
            )),
            Ok(GhOutput::ok(
                r#"[[{"type":"pull_request","parameters":{
                     "required_approving_review_count":2,
                     "require_code_owner_review":false}}]]"#,
            )),
        ]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert_eq!(
            p,
            BranchProtection::HumanApprovalRequired {
                required_approving_review_count: 2,
                require_code_owner_reviews: false,
                enforce_admins: false,
            }
        );
        assert!(!p.permits_autopilot_merge());
    }

    #[test]
    fn a_classic_requirement_is_the_strictest_answer_and_costs_no_second_call() {
        // The rules endpoint can only agree with a classic requirement, so
        // asking it would buy nothing but an API call.
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(
            r#"{"required_pull_request_reviews":{"required_approving_review_count":1},
                "enforce_admins":{"enabled":true}}"#,
        ))]);
        let p = branch_protection(&mut gh, "owner/repo", "main").unwrap();
        assert!(matches!(p, BranchProtection::HumanApprovalRequired { .. }));
        assert_eq!(gh.seen.len(), 1, "{:?}", gh.seen);
    }

    #[test]
    fn a_spawn_failure_propagates_rather_than_reading_as_unprotected() {
        let mut gh = ScriptedGh::new(vec![Err(MemoryError::NotFound("no gh".into()))]);
        assert!(branch_protection(&mut gh, "owner/repo", "main").is_err());
    }

    // ── runner plumbing ─────────────────────────────────────────────────

    #[test]
    fn a_failed_pr_view_is_an_error_not_an_empty_snapshot() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed("", "no such PR"))]);
        assert!(pr_snapshot(&mut gh, "owner/repo", 7).is_err());
    }

    #[test]
    fn a_failed_comment_is_an_error() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed("", "HTTP 403"))]);
        assert!(comment_on_issue(&mut gh, &issue(), "body").is_err());
    }

    // ── the pull request nothing used to open ───────────────────────────

    #[test]
    fn the_all_states_listing_differs_from_the_open_one_in_exactly_the_state() {
        // The two are compared against each other — an empty `--state all`
        // answer is what authorizes a write after `--state open` came back
        // empty — so a drift in the field set or the limit would be comparing
        // two different questions.
        let open = pr_list_head_argv("owner/repo", "autopilot/x");
        let all = pr_list_head_all_states_argv("owner/repo", "autopilot/x");
        assert_eq!(open.len(), all.len());
        let differences: Vec<_> = open
            .iter()
            .zip(&all)
            .filter(|(a, b)| a != b)
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(differences, vec![("open", "all")]);
    }

    #[test]
    fn the_pr_create_argv_supplies_every_field_gh_would_otherwise_prompt_for() {
        // An unattended pass has no terminal. A missing `--title` or
        // `--body` makes `gh` open an editor or prompt, and the pass hangs
        // until its wall clock kills it.
        let argv = pr_create_argv("owner/repo", "autopilot/x", "main", "A title", "A body");
        assert_eq!(argv[0], "pr");
        assert_eq!(argv[1], "create");
        for (flag, value) in [
            ("--repo", "owner/repo"),
            ("--head", "autopilot/x"),
            ("--base", "main"),
            ("--title", "A title"),
            ("--body", "A body"),
        ] {
            let at = argv.iter().position(|a| a == flag).expect(flag);
            assert_eq!(argv[at + 1], value, "{flag}");
        }
    }

    #[test]
    fn the_pr_number_is_read_from_the_url_gh_prints() {
        assert_eq!(
            parse_pr_create("https://github.com/owner/repo/pull/337\n"),
            Some((337, "https://github.com/owner/repo/pull/337".to_string()))
        );
    }

    #[test]
    fn a_notice_printed_before_the_url_does_not_hide_it() {
        // `gh` prints advisories on stdout and their placement is not a
        // contract. Taking "the last line" would break on the next one.
        let stdout = "Warning: 3 uncommitted changes\nhttps://github.com/o/r/pull/12\n";
        assert_eq!(parse_pr_create(stdout).map(|(n, _)| n), Some(12));
    }

    #[test]
    fn a_pr_numbered_zero_is_not_a_pr() {
        // `parse_pr_list_head`'s rule, at the other end of the same pipe: a
        // `#0` would name a pull request no human command can address.
        assert_eq!(parse_pr_create("https://github.com/o/r/pull/0"), None);
        assert_eq!(parse_pr_create("https://github.com/o/r/pull/abc"), None);
        assert_eq!(parse_pr_create("created it"), None);
    }

    #[test]
    fn an_existing_pull_request_is_a_lost_race_not_a_failure() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed(
            "",
            "a pull request for branch \"autopilot/x\" into branch \"main\" already exists: \
             https://github.com/o/r/pull/9",
        ))]);
        let got = create_pr(&mut gh, "o/r", "autopilot/x", "main", "t", "b").unwrap();
        assert_eq!(got, PrCreation::AlreadyExists);
    }

    #[test]
    fn a_branch_that_never_reached_the_remote_is_named_as_such() {
        // The defect this whole path exists to stop being silent about: an
        // IC that recorded a success and never pushed.
        for stderr in [
            "pull request create failed: GraphQL: No commits between main and autopilot/x",
            "GraphQL: Head sha can't be blank, Head ref must be a branch (createPullRequest)",
        ] {
            let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed("", stderr))]);
            let got = create_pr(&mut gh, "o/r", "autopilot/x", "main", "t", "b").unwrap();
            assert!(
                matches!(got, PrCreation::BranchNotPushed { .. }),
                "{stderr} => {got:?}"
            );
        }
    }

    #[test]
    fn an_unrecognised_refusal_stays_an_error() {
        // The dangerous direction is a refusal read as one of the two benign
        // shapes: an HTTP 403 reported as "the IC never pushed" sends an
        // operator to read a dispatch transcript about a permissions problem.
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed(
            "",
            "HTTP 403: Resource not accessible",
        ))]);
        let err = create_pr(&mut gh, "o/r", "autopilot/x", "main", "t", "b").unwrap_err();
        assert!(err.to_string().contains("403"), "{err}");
    }

    #[test]
    fn a_success_that_names_no_pull_request_is_an_error() {
        // A number-less success would be carried forward as a step taken, and
        // every stage after this one addresses a pull request by number.
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok("done\n"))]);
        let err = create_pr(&mut gh, "o/r", "autopilot/x", "main", "t", "b").unwrap_err();
        assert!(
            err.to_string().contains("printed no pull request URL"),
            "{err}"
        );
    }

    #[test]
    fn the_pr_create_markers_are_matched_lowercased() {
        for marker in PR_ALREADY_EXISTS_MARKERS
            .iter()
            .chain(PR_NO_COMMITS_MARKERS.iter())
        {
            assert_eq!(
                *marker,
                marker.to_lowercase(),
                "markers are compared against a lowercased haystack"
            );
        }
    }

    #[test]
    fn the_repo_view_argv_names_the_repo_positionally_not_as_a_flag() {
        // `gh repo view --repo X` is rejected with "unknown flag: --repo",
        // and every other subcommand in this module takes `--repo`. No
        // scripted test can catch the difference — a stub is handed whatever
        // argv it is given — so the shape is pinned here and was measured
        // against the real binary.
        let argv = repo_view_default_branch_argv("owner/repo");
        assert_eq!(
            argv,
            ["repo", "view", "owner/repo", "--json", "defaultBranchRef"]
        );
        assert!(!argv.iter().any(|a| a == "--repo"));
    }

    #[test]
    fn the_default_branch_is_read_from_github_and_never_guessed() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(
            r#"{"defaultBranchRef":{"name":"trunk"}}"#,
        ))]);
        assert_eq!(default_branch(&mut gh, "o/r").unwrap(), "trunk");
    }

    #[test]
    fn an_absent_default_branch_is_an_error_not_main() {
        // This value is the base of a pull request, so it decides what the
        // diff is measured against and therefore what a merge would land.
        // `"main"` is right on most repos and silently catastrophic on the
        // rest.
        for stdout in [
            r#"{"defaultBranchRef":null}"#,
            r#"{"defaultBranchRef":{"name":"  "}}"#,
            r#"{}"#,
        ] {
            assert!(parse_default_branch(stdout).is_err(), "{stdout}");
        }
    }

    #[test]
    fn an_unreadable_branch_listing_never_reads_as_no_pull_requests() {
        // The empty answer authorizes a write. A `gh` outage that degraded to
        // "none here" would open a duplicate pull request on every pass.
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed("", "boom"))]);
        assert!(prs_ever_for_branch(&mut gh, "o/r", "autopilot/x").is_err());
    }

    #[test]
    fn the_already_exists_markers_are_matched_lowercased() {
        for marker in LABEL_ALREADY_EXISTS_MARKERS
            .iter()
            .chain(BRANCH_UNPROTECTED_MARKERS.iter())
        {
            assert_eq!(
                *marker,
                marker.to_lowercase(),
                "markers are compared against a lowercased haystack"
            );
        }
    }

    #[test]
    fn an_issue_brief_parses_and_degrades_to_empty_rather_than_failing() {
        let brief =
            parse_issue_brief(r#"{"title":"Fix the parser","body":"It drops rows"}"#).unwrap();
        assert_eq!(brief.title, "Fix the parser");
        assert_eq!(brief.body, "It drops rows");

        // A missing field is the *degraded* value, not an error: rung 9
        // renders an empty body as "(not available)" and drafts a worse
        // question, rather than skipping the notice a human needs.
        let brief = parse_issue_brief("{}").unwrap();
        assert!(brief.title.is_empty() && brief.body.is_empty());

        assert!(parse_issue_brief("not json").is_err());
    }

    #[test]
    fn the_issue_brief_argv_requests_exactly_the_fields_it_reads() {
        let argv = issue_view_brief_argv(&IssueRef::new("ironrace/ironmem", 42));
        assert_eq!(argv[0], "issue");
        assert_eq!(argv[1], "view");
        assert_eq!(argv[2], "42");
        assert!(argv.contains(&"title,body".to_string()));
    }

    // ── rung 10: finding the PR an IC opened ────────────────────────────

    fn pr_list_json(prs: &[(u64, &str, &str)]) -> String {
        let items: Vec<String> = prs
            .iter()
            .map(|(n, sha, base)| {
                format!(
                    r#"{{"number":{n},"headRefName":"autopilot/issue-7","headRefOid":"{sha}","baseRefName":"{base}","isDraft":false,"url":"https://github.com/owner/repo/pull/{n}"}}"#
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    fn ok(stdout: &str) -> Result<GhOutput, MemoryError> {
        Ok(GhOutput {
            stdout: stdout.into(),
            stderr: String::new(),
            success: true,
            code: Some(0),
        })
    }

    #[test]
    fn the_pr_list_argv_names_the_repo_the_head_branch_and_the_open_state() {
        let argv = pr_list_head_argv("owner/repo", "autopilot/issue-7");
        assert_eq!(argv[0], "pr");
        assert_eq!(argv[1], "list");
        assert!(argv.windows(2).any(|w| w == ["--repo", "owner/repo"]));
        assert!(argv
            .windows(2)
            .any(|w| w == ["--head", "autopilot/issue-7"]));
        // A merged or closed PR on this branch is not work waiting to
        // advance, and the exclusion must not depend on a CLI default.
        assert!(argv.windows(2).any(|w| w == ["--state", "open"]));
    }

    #[test]
    fn a_fork_pr_from_a_branch_with_the_same_name_is_not_the_issues_pr() {
        assert!(PR_LIST_HEAD_FIELDS.contains("isCrossRepository"));
        let issue = IssueRef::new("owner/repo", 17);
        let listing = |fork: bool| {
            ScriptedGh::new(vec![Ok(GhOutput::ok(&format!(
                r#"[{{"number":9,"isCrossRepository":{fork}}}]"#
            )))])
        };
        assert!(!has_successor(&mut listing(true), &issue, 5).unwrap());
        assert!(has_successor(&mut listing(false), &issue, 5).unwrap());
        assert_eq!(
            open_pr_for_branch(&mut listing(true), "owner/repo", "b").unwrap(),
            PrLookup::None
        );
        let full = vec![r#"{"number":9,"isCrossRepository":true}"#; PR_LIST_LIMIT].join(",");
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(&format!("[{full}]")))]);
        assert!(open_pr_for_branch(&mut gh, "owner/repo", "b").is_err());
    }

    #[test]
    fn the_pr_list_argv_asks_for_the_head_sha() {
        // Without it a listing can name a PR but never advance it: rung 6
        // refuses to merge a PR whose head moved since the review.
        assert!(PR_LIST_HEAD_FIELDS.contains("headRefOid"));
        let argv = pr_list_head_argv("owner/repo", "b");
        let json = argv
            .windows(2)
            .find(|w| w[0] == "--json")
            .map(|w| w[1].clone())
            .expect("--json is present");
        assert!(json.contains("headRefOid"));
    }

    #[test]
    fn the_pr_list_argv_does_not_limit_to_one() {
        // Taking the first of an unknown number turns the ambiguity this
        // read exists to detect into a silent arbitrary pick.
        let argv = pr_list_head_argv("owner/repo", "b");
        let limit = argv
            .windows(2)
            .find(|w| w[0] == "--limit")
            .map(|w| w[1].clone())
            .expect("--limit is present");
        assert_ne!(limit, "1");
    }

    #[test]
    fn one_open_pr_is_found_with_its_head_sha_and_base() {
        let mut gh = ScriptedGh::new(vec![ok(&pr_list_json(&[(42, "abc123", "main")]))]);
        let found = open_pr_for_branch(&mut gh, "owner/repo", "autopilot/issue-7").unwrap();
        match found {
            PrLookup::Found(pr) => {
                assert_eq!(pr.number, 42);
                assert_eq!(pr.head_sha, "abc123");
                assert_eq!(pr.base_branch, "main");
                assert!(!pr.is_draft);
            }
            other => panic!("expected one PR, got {other:?}"),
        }
    }

    #[test]
    fn no_open_pr_is_a_fact_not_an_error() {
        let mut gh = ScriptedGh::new(vec![ok("[]")]);
        assert_eq!(
            open_pr_for_branch(&mut gh, "owner/repo", "autopilot/issue-7").unwrap(),
            PrLookup::None
        );
    }

    #[test]
    fn two_open_prs_on_one_branch_fail_closed_rather_than_picking_one() {
        // GitHub permits it — one head branch can target several bases — and
        // the two candidates can have different blast radii. Picking either
        // would mean merging a PR the caller never named.
        let mut gh = ScriptedGh::new(vec![ok(&pr_list_json(&[
            (42, "abc123", "main"),
            (7, "abc123", "release/1.x"),
        ]))]);
        match open_pr_for_branch(&mut gh, "owner/repo", "autopilot/issue-7").unwrap() {
            PrLookup::Ambiguous { numbers } => assert_eq!(numbers, vec![7, 42]),
            other => panic!("expected ambiguity, got {other:?}"),
        }
    }

    #[test]
    fn an_unreadable_pr_listing_is_an_error_never_an_empty_one() {
        // Rung 7's lesson, applied here: "no PR on this branch" is a claim
        // rung 10 acts on, and a failed read must not be able to make it.
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput {
            stdout: String::new(),
            stderr: "gh: could not reach api.github.com".into(),
            success: false,
            code: Some(1),
        })]);
        let err = open_pr_for_branch(&mut gh, "owner/repo", "autopilot/issue-7").unwrap_err();
        assert!(matches!(err, MemoryError::NotFound(_)), "got {err:?}");
    }

    #[test]
    fn a_pr_numbered_zero_is_dropped() {
        let prs =
            parse_pr_list_head(&pr_list_json(&[(0, "abc", "main"), (5, "def", "main")])).unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 5);
    }

    #[test]
    fn unparseable_pr_list_output_is_a_validation_error() {
        let err = parse_pr_list_head("not json").unwrap_err();
        assert!(matches!(err, MemoryError::Validation(_)), "got {err:?}");
    }

    // ── #420: listing a repo's labels ───────────────────────────────────

    #[test]
    fn the_label_list_argv_names_the_repo_and_never_searches() {
        let argv = label_list_argv("owner/repo");
        assert_eq!(
            argv,
            vec![
                "label",
                "list",
                "--repo",
                "owner/repo",
                "--limit",
                "10001",
                "--json",
                "name"
            ]
        );
        // See `label_list_argv`: `--search` is fuzzy.
        assert!(!argv.iter().any(|arg| arg == "--search" || arg == "-S"));
    }

    #[test]
    fn a_label_list_parses_to_bare_names() {
        // The shape gh 2.96.0 prints for `gh label list --json name`.
        let names =
            parse_label_list(r#"[{"name":"bug"},{"name":"agent:ready"},{"name":"risk:logic"}]"#)
                .unwrap();
        assert_eq!(names, vec!["bug", "agent:ready", "risk:logic"]);
    }

    #[test]
    fn a_refused_label_list_is_an_error_not_an_empty_list() {
        // An empty list would report every label as missing. A `gh` that
        // exited non-zero has not said that.
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::failed(
            "",
            "GraphQL: Could not resolve to a Repository with the name 'owner/repo'. (repository)",
        ))]);

        let err = repo_labels(&mut gh, "owner/repo").unwrap_err();

        match &err {
            MemoryError::NotFound(message) => assert_eq!(
                message,
                "gh label list on owner/repo failed (exit 1): GraphQL: Could not resolve to a \
                 Repository with the name 'owner/repo'. (repository) — if the cause is \
                 authentication, check `gh auth status`"
            ),
            other => panic!("expected NotFound, got {other:?}"),
        }
        assert_eq!(gh.seen, vec![label_list_argv("owner/repo")]);
    }

    /// The error a `gh label list` gets when it ends with `code` and `stderr`.
    fn label_list_failure_of(code: Option<i32>, stderr: &str) -> String {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput {
            stdout: String::new(),
            stderr: stderr.to_string(),
            success: false,
            code,
        })]);
        match repo_labels(&mut gh, "owner/repo").unwrap_err() {
            MemoryError::NotFound(message) => message,
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn a_label_list_killed_by_a_signal_says_so_instead_of_printing_no_exit_code() {
        assert_eq!(
            label_list_failure_of(None, ""),
            "gh label list on owner/repo was killed by a signal and printed no error output"
        );
        assert_eq!(
            label_list_failure_of(None, "  context canceled\n"),
            "gh label list on owner/repo was killed by a signal: context canceled"
        );
    }

    #[test]
    fn a_label_list_that_fails_silently_says_it_printed_nothing() {
        assert_eq!(
            label_list_failure_of(Some(4), " \n"),
            "gh label list on owner/repo failed (exit 4) and printed no error output — if the \
             cause is authentication, check `gh auth status`"
        );
    }

    #[test]
    fn a_label_list_that_is_not_json_is_an_error() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok("not json"))]);
        let err = repo_labels(&mut gh, "owner/repo").unwrap_err();
        assert!(matches!(err, MemoryError::Validation(_)), "{err}");
    }

    #[test]
    fn a_label_list_that_cannot_be_read_names_the_repo_and_keeps_what_gh_said() {
        let exited_zero = |stdout: &str, stderr: &str| {
            let mut gh = ScriptedGh::new(vec![Ok(GhOutput {
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
                success: true,
                code: Some(0),
            })]);
            match repo_labels(&mut gh, "owner/repo").unwrap_err() {
                MemoryError::Validation(message) => message,
                other => panic!("expected Validation, got {other:?}"),
            }
        };
        let head = "gh label list on owner/repo exited 0, but its output could not be read as a \
                    label list — ";

        // Nothing on stdout is said in words, not as a JSON parser's "EOF".
        assert_eq!(
            exited_zero(" \n", ""),
            format!("{head}it printed nothing on stdout")
        );
        // What `gh` printed on stderr is the only clue there is, so it stays.
        assert_eq!(
            exited_zero("", "  warning: something changed\n"),
            format!(
                "{head}it printed nothing on stdout (gh also printed: warning: something changed)"
            )
        );
        let not_json = exited_zero("not json", "a notice");
        assert!(
            not_json.starts_with(&format!(
                "{head}could not parse `gh label list --json name`: "
            )),
            "{not_json}"
        );
        assert!(
            not_json.ends_with(" (gh also printed: a notice)"),
            "{not_json}"
        );
        let no_name = exited_zero(r#"[{"name":"bug"},{}]"#, "");
        assert!(
            no_name.starts_with(&format!(
                "{head}`gh label list --json name` returned a label with no name"
            )),
            "{no_name}"
        );
    }

    #[test]
    fn reads_through_the_old_label_boundary() {
        for n in [999, 1000, 1001] {
            let rows: Vec<_> = (0..n)
                .map(|i| serde_json::json!({"name":format!("label-{i}")}))
                .collect();
            let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(
                &serde_json::to_string(&rows).unwrap(),
            ))]);
            assert_eq!(repo_labels(&mut gh, "owner/repo").unwrap().len(), n);
        }
    }

    #[test]
    fn a_label_list_that_fills_the_limit_is_refused_as_possibly_truncated() {
        // A list cut off at the limit cannot prove a label is absent.
        let rows: Vec<String> = (0..LABEL_LIST_LIMIT)
            .map(|i| format!(r#"{{"name":"label-{i}"}}"#))
            .collect();
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(&format!("[{}]", rows.join(","))))]);

        let err = repo_labels(&mut gh, "owner/repo").unwrap_err();

        assert!(matches!(err, MemoryError::Validation(_)), "{err}");
        let message = err.to_string();
        assert!(message.contains("may be truncated"), "{message}");
        // What the reader can do: no label of this repo is reported, and one
        // can be checked by hand.
        assert!(
            message.contains("`status` cannot report the labels of owner/repo"),
            "{message}"
        );
        assert!(
            message.contains("`gh label list --repo owner/repo --search <label> --json name`"),
            "{message}"
        );
    }

    #[test]
    fn a_label_row_with_no_name_is_an_error_not_a_blank_label() {
        // GitHub label names cannot be empty, so a row without one is output
        // this parser does not understand. Returning it as "" (or dropping
        // it) would report real labels as missing.
        let err = parse_label_list(r#"[{"name":"bug"},{}]"#).unwrap_err();
        assert!(matches!(err, MemoryError::Validation(_)), "{err}");
        assert!(err.to_string().contains("no name"), "{err}");

        let err = parse_label_list(r#"[{"name":""}]"#).unwrap_err();
        assert!(matches!(err, MemoryError::Validation(_)), "{err}");

        let err = parse_label_list(r#"[{"name":"  "}]"#).unwrap_err();
        assert!(matches!(err, MemoryError::Validation(_)), "{err}");
    }

    #[test]
    fn a_label_list_one_short_of_the_limit_is_returned_whole() {
        // With the at-limit test above, this pins the boundary exactly: a
        // smaller hardcoded threshold would refuse this list.
        let rows: Vec<String> = (0..LABEL_LIST_LIMIT - 1)
            .map(|i| format!(r#"{{"name":"label-{i}"}}"#))
            .collect();
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(&format!("[{}]", rows.join(","))))]);

        let names = repo_labels(&mut gh, "owner/repo").unwrap();

        assert_eq!(names.len(), LABEL_LIST_LIMIT - 1);
        // Returned in order, with each name exactly as listed.
        assert_eq!(names.first().map(String::as_str), Some("label-0"));
        assert_eq!(
            names.last().cloned(),
            Some(format!("label-{}", LABEL_LIST_LIMIT - 2))
        );
    }

    #[test]
    fn a_repo_with_no_labels_reads_as_an_empty_list_not_a_failure() {
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok("[]\n"))]);
        assert_eq!(
            repo_labels(&mut gh, "owner/repo").unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_label_list_over_the_limit_is_refused_too() {
        let rows: Vec<String> = (0..LABEL_LIST_LIMIT + 1)
            .map(|i| format!(r#"{{"name":"label-{i}"}}"#))
            .collect();
        let mut gh = ScriptedGh::new(vec![Ok(GhOutput::ok(&format!("[{}]", rows.join(","))))]);

        let err = repo_labels(&mut gh, "owner/repo").unwrap_err();

        assert!(matches!(err, MemoryError::Validation(_)), "{err}");
        assert!(err.to_string().contains("at least the limit"), "{err}");
    }
}
