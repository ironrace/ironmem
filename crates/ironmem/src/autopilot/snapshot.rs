//! Shared preflight for live review and merge. No reviewer dispatch here.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::gh::{self, GhRunner};
use super::tier::{self, Change, Selection, Tier};
use super::worktree::{bounded_stderr, snapshot_git};
use super::IssueRef;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Evidence is reusable only on equality of this entire identity.
pub struct SnapshotKey {
    pub repo: String,
    pub issue: u64,
    pub pr: u64,
    pub base_branch: String,
    pub base: String,
    pub head: String,
    pub merge_base: String,
    pub requirements_sha256: String,
    pub policy_version: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub policy_sha256: String,
    pub minimum: Tier,
}

impl SnapshotKey {
    /// Whether the base tip differs and nothing else does, apart from the
    /// merge base that follows from it.
    pub(super) fn only_base_changed(&self, live: &Self) -> bool {
        let mut updated = self.clone();
        updated.base.clone_from(&live.base);
        updated.merge_base.clone_from(&live.merge_base);
        self.base != live.base && &updated == live
    }

    /// Whether a review of `newer` only repeats one of this: the head, issue
    /// text and settings are the same, and the base or the policy version
    /// moved on.
    pub(super) fn is_repeated_by(&self, newer: &Self) -> bool {
        self.head == newer.head
            && self.same_review_scope(newer)
            && (self.base != newer.base || self.policy_version != newer.policy_version)
    }

    /// Whether this is the same PR, base branch, requirements and settings,
    /// whatever commits the base and head are at. The policy version does not
    /// count.
    pub(super) fn same_review_scope(&self, live: &Self) -> bool {
        self.requirements_sha256 == live.requirements_sha256 && self.same_head_policy(live, false)
    }

    /// Whether this is the same PR head, base branch and settings, whatever the
    /// base tip, the issue text and the policy version are.
    pub(super) fn same_head(&self, live: &Self) -> bool {
        self.same_head_policy(live, true)
    }

    /// Whether this is the same PR head. What a review reported or lost about a
    /// commit does not depend on the review settings or the base branch.
    pub(super) fn same_commit(&self, live: &Self) -> bool {
        self.head == live.head
    }

    fn same_head_policy(&self, live: &Self, same_head: bool) -> bool {
        if same_head && self.head != live.head {
            return false;
        }
        let mut updated = self.clone();
        updated.base.clone_from(&live.base);
        updated.merge_base.clone_from(&live.merge_base);
        updated.head.clone_from(&live.head);
        updated
            .requirements_sha256
            .clone_from(&live.requirements_sha256);
        // An upgrade does not answer what an earlier round reported.
        updated.policy_version = live.policy_version;
        &updated == live
    }
}

#[derive(Debug)]
/// A resolved PR and its private object repository, removed on drop.
pub struct Snapshot {
    key: SnapshotKey,
    state: PrState,
    objects: Checkout,
    requirements: String,
    selection: Selection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrState {
    Open,
    Closed,
    Merged,
}

/// How the live PR compares with a snapshot taken earlier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Live {
    Unchanged,
    /// Only the base tip moved.
    BaseMoved,
    /// The head, base branch or requirements changed.
    Changed,
    NotOpen,
}

#[derive(Debug, thiserror::Error)]
/// Do not dispatch or reuse evidence when preflight fails.
pub enum Incomplete {
    #[error("missing or unreadable {0}")]
    Input(&'static str),
    #[error("GitHub snapshot: {0}")]
    GitHub(String),
    #[error("{0}")]
    Git(String),
    #[error("symlink {0:?} must resolve inside the checkout")]
    UnsafeLink(String),
    #[error("empty diff")]
    EmptyDiff,
    #[error("unreadable diff")]
    Diff,
    #[error("snapshot I/O: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pr {
    state: String,
    base_ref_name: String,
    /// Null once the base branch is deleted.
    base_ref: Option<BaseRef>,
    head_ref_oid: String,
}
impl Pr {
    fn parsed_state(&self) -> Result<PrState, Incomplete> {
        match self.state.as_str() {
            "OPEN" => Ok(PrState::Open),
            "CLOSED" => Ok(PrState::Closed),
            "MERGED" => Ok(PrState::Merged),
            _ => Err(Incomplete::Input("PR state")),
        }
    }

    fn validated_base(&self) -> Result<String, Incomplete> {
        let base = &self
            .base_ref
            .as_ref()
            .ok_or(Incomplete::Input("PR base"))?
            .target
            .oid;
        if !oid(base) || !oid(&self.head_ref_oid) || self.base_ref_name.trim().is_empty() {
            return Err(Incomplete::Input("PR refs"));
        }
        Ok(base.clone())
    }
}

#[derive(Deserialize)]
struct Requirements {
    title: String,
    body: String,
}

fn requirements_digest(requirements: &str) -> String {
    format!("{:x}", Sha256::digest(requirements.as_bytes()))
}

fn oid(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct BaseRef {
    target: Target,
}
#[derive(Deserialize)]
struct Target {
    oid: String,
}
#[derive(Deserialize)]
struct Response {
    data: Data,
    errors: Option<serde_json::Value>,
}
#[derive(Deserialize)]
struct Data {
    repository: Repository,
}
#[derive(Deserialize)]
struct Repository {
    #[serde(rename = "pullRequest")]
    pr: Pr,
    issue: Requirements,
}

fn read(gh: &mut dyn GhRunner, issue: &IssueRef, pr: u64) -> Result<Repository, Incomplete> {
    let out = gh::review_snapshot_argv(&issue.repo, pr, issue.number)
        .and_then(|args| gh.run(&args))
        .map_err(|e| Incomplete::GitHub(bounded_stderr(e.to_string().as_bytes())))?;
    if !out.success {
        return Err(Incomplete::GitHub(format!(
            "exit {:?}: {}",
            out.code,
            bounded_stderr(out.stderr.as_bytes())
        )));
    }
    let response: Response = serde_json::from_str(&out.stdout).map_err(|e| {
        Incomplete::GitHub(format!("invalid response at {}:{}", e.line(), e.column()))
    })?;
    if response.errors.is_some() {
        return Err(Incomplete::GitHub("partial GraphQL response".into()));
    }
    Ok(response.data.repository)
}

impl Snapshot {
    /// Read the PR again and say how it compares with this snapshot. A human
    /// merge can itself move the base, so a PR that is no longer open is
    /// always [`Live::NotOpen`], never a reason to review it again.
    pub(super) fn live(&self, gh: &mut dyn GhRunner, issue: &IssueRef) -> Result<Live, Incomplete> {
        let Repository { pr, issue: req } = read(gh, issue, self.key.pr)?;
        if pr.parsed_state()? != PrState::Open {
            return Ok(Live::NotOpen);
        }
        let base = pr.validated_base()?;
        let mut live = self.key.clone();
        live.base_branch = pr.base_ref_name;
        live.head = pr.head_ref_oid;
        live.base = base;
        live.requirements_sha256 = requirements_digest(&format!("{}\n\n{}", req.title, req.body));
        Ok(if live == self.key {
            Live::Unchanged
        } else if self.key.only_base_changed(&live) {
            Live::BaseMoved
        } else {
            Live::Changed
        })
    }

    /// Whether the PR was open when this snapshot was read.
    pub(super) fn is_open(&self) -> bool {
        self.state == PrState::Open
    }

    /// Identity of the exact evidence reviewed.
    pub fn key(&self) -> &SnapshotKey {
        &self.key
    }
    /// Title and body used for the requirements digest.
    pub fn requirements(&self) -> &str {
        &self.requirements
    }
    /// Initial tier and recorded reasons before reviewer escalation.
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// Read live PR and issue metadata once. Both commits must exist in the local source repository. Any missing evidence fails preflight.
    pub fn resolve(
        gh: &mut dyn GhRunner,
        source: &Path,
        issue: &IssueRef,
        pr: u64,
        minimum: Tier,
    ) -> Result<Self, Incomplete> {
        Self::resolve_with_policy(gh, source, issue, pr, minimum, &[], String::new())
    }

    pub(super) fn resolve_with_policy(
        gh: &mut dyn GhRunner,
        source: &Path,
        issue: &IssueRef,
        pr: u64,
        minimum: Tier,
        sensitive_paths: &[String],
        policy_sha256: String,
    ) -> Result<Self, Incomplete> {
        let Repository {
            pr: meta,
            issue: req,
        } = read(gh, issue, pr)?;
        let base = meta.validated_base()?;
        if req.title.trim().is_empty() {
            return Err(Incomplete::Input("issue title"));
        }
        let requirements = format!("{}\n\n{}", req.title, req.body);

        let state = meta.parsed_state()?;
        let head = meta.head_ref_oid;
        // Inspect an empty index and working tree, so neither stale local
        // attributes nor PR-controlled diff drivers can hide changed lines.
        let source = Checkout::copy_objects(&source.canonicalize()?, &head, &base)
            .map_err(|error| match error {
                Incomplete::Git(_) => Incomplete::Git(format!(
                    "Cannot copy the exact PR commits. In the approved checkout run `git fetch --no-tags REMOTE {base} {head}` with REMOTE set to the trusted repository remote, then retry."
                )),
                other => other,
            })?;
        let merge_base = git(source.path(), &["merge-base", "--all", &base, &head])?
            .trim()
            .to_owned();
        if !oid(&merge_base) {
            return Err(Incomplete::Input("unique merge base"));
        }
        let diff = git(
            source.path(),
            &[
                "diff",
                "--raw",
                "-z",
                "--patch",
                "-U0",
                "--find-renames",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--submodule=short",
                &merge_base,
                &head,
                "--",
            ],
        )?;
        let mut changes = parse(&diff)?;
        // Even partial renames can move sensitive lines outside the hunks.
        // Over the broad-impact limit, Deep is already mandatory. Avoid
        // spawning a git process per rename on large repository moves.
        if changes.len() <= tier::THOROUGH_MAX_FILES {
            for change in changes.iter_mut().filter(|c| c.paths.len() == 2) {
                if !change.gitlink && !change.binary {
                    let blob = git(
                        source.path(),
                        &["cat-file", "blob", &format!("{head}:{}", change.paths[1])],
                    )?;
                    change.binary = blob.contains(['\0', '�']);
                    change.sensitive_context = tier::sensitive(&blob);
                }
            }
        }
        let mut selection = tier::select(&changes, &requirements, minimum);
        for path in changes.iter().flat_map(|c| &c.paths) {
            if sensitive_paths
                .iter()
                .any(|p| Path::new(path).starts_with(p.trim_start_matches("./")))
            {
                selection.record(
                    Tier::Deep,
                    "configured sensitive path",
                    std::slice::from_ref(path),
                );
            }
        }
        let key = SnapshotKey {
            repo: issue.repo.to_ascii_lowercase(),
            issue: issue.number,
            pr,
            base_branch: meta.base_ref_name,
            base,
            head,
            merge_base,
            requirements_sha256: requirements_digest(&requirements),
            policy_version: tier::POLICY_VERSION,
            policy_sha256,
            minimum,
        };
        Ok(Self {
            key,
            state,
            objects: source,
            requirements,
            selection,
        })
    }

    /// Use the same private refs and diff restrictions as tier selection.
    pub(super) fn patch(&self, from: &str) -> Result<String, Incomplete> {
        git(
            self.objects.path(),
            &[
                "diff",
                "-U20",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--submodule=short",
                from,
                &self.key.head,
                "--",
            ],
        )
    }

    /// The reviewer cannot open the checkout. Supplement the complete patch
    /// with bounded reference excerpts for symbols visible in its hunks.
    /// Search committed blobs only, using fixed strings and no textconv.
    pub(super) fn references(&self, patch: &str) -> Result<String, Incomplete> {
        let declaration = regex::Regex::new(r"^\s*(?:(?:pub(?:\(crate\))?|export|public|private|static|async|unsafe|const|open|internal|final)\s+)*(?:fn|func|def|function|fun|struct|enum|class|trait|interface|type)\s+([A-Za-z_][A-Za-z0-9_]{2,99})\s*[({:<\[=]")
            .expect("static declaration pattern");
        let mut names = std::collections::BTreeSet::new();
        for line in patch
            .lines()
            .filter_map(|line| line.strip_prefix(['+', '-', ' ']))
        {
            for capture in declaration.captures_iter(line) {
                if matches!(
                    &capture[1],
                    "new" | "run" | "main" | "get" | "set" | "default" | "from" | "test"
                ) {
                    continue;
                }
                names.insert(capture[1].to_owned());
                if names.len() == 32 {
                    break;
                }
            }
            if names.len() == 32 {
                break;
            }
        }
        if names.is_empty() {
            return Ok(String::new());
        }
        let mut args = vec![
            "grep",
            "-I",
            "--no-color",
            "--no-textconv",
            "-F",
            "-w",
            "-n",
            "-C",
            "3",
        ];
        for name in &names {
            args.extend(["-e", name.as_str()]);
        }
        args.extend([self.key.head.as_str(), "--"]);
        // Optional context is bounded independently. The complete PR patch
        // above still fails closed on overflow or any Git failure.
        let mut excerpt = git(self.objects.path(), &args)
            .unwrap_or_else(|_| "[reference excerpts unavailable or truncated]".into());
        if excerpt.len() > 128 * 1024 {
            excerpt.truncate(excerpt.floor_char_boundary(128 * 1024));
            excerpt.push_str("\n[reference excerpts truncated]");
        }
        Ok(excerpt)
    }

    /// A new object store and refs per invocation. No linked worktree, shared
    /// index, copied repo configuration, remotes or template hooks.
    pub fn checkout(&self) -> Result<Checkout, Incomplete> {
        let checkout = Checkout::copy_objects(self.objects.path(), &self.key.head, &self.key.base)?;
        let dir = checkout.path();
        git(
            dir,
            &[
                "checkout",
                "--quiet",
                "--detach",
                "--no-recurse-submodules",
                &self.key.head,
            ],
        )?;
        // A reviewer opening an absolute symlink could mutate the source tree.
        let root = dir.canonicalize()?;
        let index = git(dir, &["ls-files", "--stage", "-z"])?;
        for record in index.split_terminator('\0') {
            let (mode, name) = record
                .split_once('\t')
                .ok_or(Incomplete::Input("index record"))?;
            if mode.starts_with("120000 ") {
                if name.contains('�') {
                    return Err(Incomplete::Input("symlink name"));
                }
                let link = root.join(name);
                if !link.read_link().is_ok_and(|target| target.is_relative())
                    || !link
                        .canonicalize()
                        .is_ok_and(|target| target.starts_with(&root))
                {
                    return Err(Incomplete::UnsafeLink(name.into()));
                }
            }
        }
        Ok(checkout)
    }
}

/// Keep this guard alive for the whole reviewer or check invocation.
#[derive(Debug)]
pub struct Checkout(PathBuf);
impl Checkout {
    fn copy_objects(source: &Path, head: &str, base: &str) -> Result<Self, Incomplete> {
        let root = std::env::temp_dir().join(format!("ironmem-review-{}", Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&root)?;
        let checkout = Checkout(root);
        let dir = checkout.path();
        git(
            dir,
            &["init", "--quiet", "--template=", "--object-format=sha1"],
        )?;
        git(dir, &["config", "core.hooksPath", "/dev/null"])?;
        let source = source.to_str().ok_or(Incomplete::Input("source path"))?;
        git(
            dir,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-auto-maintenance",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                source,
                head,
                base,
            ],
        )?;
        if dir.join(".git/shallow").exists() {
            return Err(Incomplete::Input("complete history"));
        }
        Ok(checkout)
    }

    /// Root of the detached copy. Valid only for this guard's lifetime.
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Checkout {
    fn drop(&mut self) {
        for attempt in 0..3 {
            match fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) if attempt == 2 => {
                    tracing::warn!(%error,path=%self.0.display(),"could not remove private review checkout")
                }
                Err(_) => {
                    #[cfg(unix)]
                    repair_dirs(&self.0);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
}

// Only repair directory permissions, never files or symlink targets.
#[cfg(unix)]
fn repair_dirs(path: &Path) {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let Ok(dir) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
    else {
        return;
    };
    let _ = dir.set_permissions(fs::Permissions::from_mode(0o700));
    if let Ok(entries) = path.read_dir() {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                repair_dirs(&entry.path());
            }
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, Incomplete> {
    let mut cmd = Command::new(crate::launcher::cached_launcher("git"));
    // No inherited GIT_DIR, alternate index, config injection or user hooks.
    cmd.current_dir(dir).env_clear();
    crate::git_env::scrub_git_environment(&mut cmd);
    for key in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    // File transport only. Ignore system attributes and replace refs and
    // never fetch missing objects from an implementation remote.
    cmd.env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ]);
    snapshot_git(cmd, dir, args)
        .map_err(|e| Incomplete::Git(bounded_stderr(e.to_string().as_bytes())))
}

/// Raw NUL-separated names are authoritative, even for renames and
/// embedded newlines. Git emits two patches (delete and add) for a type change.
fn parse(diff: &str) -> Result<Vec<Change>, Incomplete> {
    if diff.is_empty() {
        return Err(Incomplete::EmptyDiff);
    }
    let (raw, patch) = diff.split_once("\0\0").ok_or(Incomplete::Diff)?;
    let mut fields = raw.split('\0');
    let mut changes = Vec::new();
    let mut line_count = 0;
    while let Some(header) = fields.next() {
        if changes.len() >= 10_000 {
            return Err(Incomplete::Input("diff exceeds 10000 files"));
        }
        let fields_header: Vec<_> = header
            .strip_prefix(':')
            .ok_or(Incomplete::Diff)?
            .split_ascii_whitespace()
            .collect();
        let [old, new, _, _, status] = fields_header[..] else {
            return Err(Incomplete::Diff);
        };
        let mut paths = vec![fields.next().ok_or(Incomplete::Diff)?.to_owned()];
        if status.starts_with(['R', 'C']) {
            paths.push(fields.next().ok_or(Incomplete::Diff)?.to_owned());
        }
        if paths.iter().any(String::is_empty) {
            return Err(Incomplete::Diff);
        }
        changes.push(Change {
            type_change: status == "T",
            binary: paths.iter().any(|p| p.contains('�')),
            paths,
            gitlink: new == "160000",
            unusual_mode: [old, new]
                .iter()
                .any(|m| !matches!(*m, "100644" | "000000")),
            exact_rename: status == "R100",
            new_file: status == "A",
            ..Default::default()
        });
    }
    let mut patches = patch
        .strip_prefix("diff --git ")
        .ok_or(Incomplete::Diff)?
        .split("\ndiff --git ");
    for c in &mut changes {
        for _ in 0..if c.type_change { 2 } else { 1 } {
            let mut in_hunk = false;
            let patch = patches.next().ok_or(Incomplete::Diff)?;
            c.binary |= patch.contains('�');
            for line in patch.lines() {
                line_count += 1;
                if line_count > 250_000 {
                    return Err(Incomplete::Input("diff exceeds 250000 patch lines"));
                }
                if line.starts_with("@@ ") {
                    in_hunk = true;
                    c.sensitive_context |= tier::sensitive(line);
                } else if !in_hunk {
                    c.binary |= line.starts_with("Binary files ");
                } else if let Some(s) = line.strip_prefix('+') {
                    c.added.push(s.into());
                } else if let Some(s) = line.strip_prefix('-') {
                    c.removed.push(s.into());
                }
            }
        }
    }
    if patches.next().is_some() {
        return Err(Incomplete::Diff);
    }
    Ok(changes)
}

#[cfg(test)]
mod tests;
