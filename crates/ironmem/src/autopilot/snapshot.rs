//! Shared preflight for the future review coordinator. No reviewer dispatch here.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::gh::{self, GhFailure, GhRunner};
use super::tier::{self, Change, Selection, Tier};
use super::IssueRef;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub minimum: Tier,
}

#[derive(Debug)]
pub struct Snapshot {
    key: SnapshotKey,
    source: Checkout,
    requirements: String,
    selection: Selection,
}

#[derive(Debug, thiserror::Error)]
pub enum Incomplete {
    #[error("missing or unreadable {0}")]
    Input(&'static str),
    #[error("git {0} failed (missing object or unreadable repository)")]
    Git(String),
    #[error("empty diff")]
    EmptyDiff,
    #[error("unreadable diff")]
    Diff,
    #[error("checkout I/O: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pr {
    base_ref_name: String,
    base_ref_oid: String,
    head_ref_oid: String,
}
#[derive(Deserialize)]
struct Requirements {
    title: String,
    body: String,
}

fn oid(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read<T: serde::de::DeserializeOwned>(
    gh: &mut dyn GhRunner,
    args: &[String],
    what: &'static str,
) -> Result<T, Incomplete> {
    let out = gh.run(args).map_err(|_| Incomplete::Input(what))?;
    let json = out
        .require_success(what, GhFailure::NotFound)
        .map_err(|_| Incomplete::Input(what))?;
    serde_json::from_str(json).map_err(|_| Incomplete::Input(what))
}

impl Snapshot {
    pub fn key(&self) -> &SnapshotKey {
        &self.key
    }
    pub fn requirements(&self) -> &str {
        &self.requirements
    }
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn resolve(
        gh: &mut dyn GhRunner,
        source: &Path,
        issue: &IssueRef,
        pr: u64,
        minimum: Tier,
    ) -> Result<Self, Incomplete> {
        let meta: Pr = read(
            gh,
            &[
                "pr".into(),
                "view".into(),
                pr.to_string(),
                "--repo".into(),
                issue.repo.clone(),
                "--json".into(),
                "baseRefName,baseRefOid,headRefOid".into(),
            ],
            "PR metadata",
        )?;
        if !oid(&meta.base_ref_oid)
            || !oid(&meta.head_ref_oid)
            || meta.base_ref_name.trim().is_empty()
        {
            return Err(Incomplete::Input("PR refs"));
        }
        let req: Requirements = read(gh, &gh::issue_view_brief_argv(issue), "issue requirements")?;
        if req.title.trim().is_empty() {
            return Err(Incomplete::Input("issue title"));
        }
        let requirements = format!("{}\n\n{}", req.title, req.body);

        let base = meta.base_ref_oid;
        let head = meta.head_ref_oid;
        // Inspect an empty index and working tree, so neither stale local
        // attributes nor PR-controlled diff drivers can hide changed lines.
        let source = Checkout::copy_objects(&source.canonicalize()?, &head, &base)?;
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
        let selection = tier::select(&parse(&diff)?, &requirements, minimum);
        let key = SnapshotKey {
            repo: issue.repo.clone(),
            issue: issue.number,
            pr,
            base_branch: meta.base_ref_name,
            base,
            head,
            merge_base,
            requirements_sha256: format!("{:x}", Sha256::digest(requirements.as_bytes())),
            policy_version: tier::POLICY_VERSION,
            minimum,
        };
        Ok(Self {
            key,
            source,
            requirements,
            selection,
        })
    }

    /// A new object store and refs per invocation. No linked worktree, shared
    /// index, copied repo configuration, remotes or template hooks.
    pub fn checkout(&self) -> Result<Checkout, Incomplete> {
        let checkout = Checkout::copy_objects(self.source.path(), &self.key.head, &self.key.base)?;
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
        git(dir, &["init", "--quiet", "--template="])?;
        git(dir, &["config", "core.hooksPath", "/dev/null"])?;
        let source = source.to_str().ok_or(Incomplete::Input("source path"))?;
        git(
            dir,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                source,
                head,
                base,
            ],
        )?;
        Ok(checkout)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Checkout {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::warn!(%error,"could not remove private review checkout");
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, Incomplete> {
    let mut cmd = Command::new("git");
    // No inherited GIT_DIR, alternate index, config injection or user hooks.
    cmd.current_dir(dir).env_clear();
    crate::git_env::scrub_git_environment(&mut cmd);
    for key in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let out = cmd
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
        ])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(Incomplete::Git(args[0].into()));
    }
    String::from_utf8(out.stdout).map_err(|_| Incomplete::Input("UTF-8 git output"))
}

/// Raw NUL-separated names are authoritative, even for renames and
/// embedded newlines. Match each record to exactly one patch in Git order.
fn parse(diff: &str) -> Result<Vec<Change>, Incomplete> {
    if diff.is_empty() {
        return Err(Incomplete::EmptyDiff);
    }
    let (raw, patch) = diff.split_once("\0\0").ok_or(Incomplete::Diff)?;
    let mut fields = raw.split('\0');
    let mut changes = Vec::new();
    while let Some(header) = fields.next() {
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
        changes.push(Change {
            paths,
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
        let mut in_hunk = false;
        for line in patches.next().ok_or(Incomplete::Diff)?.lines() {
            if line.starts_with("@@ ") {
                in_hunk = true;
            } else if !in_hunk {
                c.binary |= line.starts_with("Binary files ");
            } else if let Some(s) = line.strip_prefix('+') {
                c.added.push(s.into());
            } else if let Some(s) = line.strip_prefix('-') {
                c.removed.push(s.into());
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
