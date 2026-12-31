//! Operator-only recovery after a human updates an issue PR. No dispatch,
//! GitHub write, review decision or merge authority lives here.
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::autopilot::{
    dispatch, dispatch_state, gate_config, gh, issue_lock, lineage, remediate, status::RepoName,
    worktree, IssueRef,
};
use crate::db::schema::Database;
use crate::error::MemoryError;

fn refused(reason: &str) -> MemoryError {
    MemoryError::Validation(format!("cannot regate: {reason}"))
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Head {
    number: u64,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    is_cross_repository: bool,
}

fn open_head(
    gh: &mut dyn gh::GhRunner,
    issue: &IssueRef,
    branch: &str,
) -> Result<Head, MemoryError> {
    let out = gh.run(&gh::pr_list_fields(
        &issue.repo,
        branch,
        "open",
        "number,headRefName,headRefOid,baseRefName,isCrossRepository",
    ))?;
    let mut heads: Vec<Head> = serde_json::from_str(
        out.require_success("gh pr list for regate", gh::GhFailure::NotFound)?,
    )
    .map_err(|_| refused("expected exactly one open PR with complete head information"))?;
    gh::require_whole_pr_list(heads.len())?;
    // Anyone can open one from a fork's branch of the same name.
    heads.retain(|head| !head.is_cross_repository);
    let [head]: [Head; 1] = heads
        .try_into()
        .map_err(|_| refused("expected exactly one open PR with complete head information"))?;
    if head.number == 0
        || head.head_ref_name != branch
        || head.base_ref_name.trim().is_empty()
        || head.is_cross_repository
    {
        return Err(refused("expected a same-repository PR on the issue branch"));
    }
    worktree::CommitSha::parse(&head.head_ref_oid)?;
    Ok(head)
}

// A success SHA also ends a remediation. Never let this operation stand
// in for a dispatched fix, or write through an outstanding dispatch claim.
fn inputs(
    db: &Database,
    issue: &IssueRef,
) -> Result<(lineage::IssueStatus, gate_config::GateConfig), MemoryError> {
    let status = lineage::get_issue_status(db, issue)?
        .filter(|s| s.issue == *issue && s.best_verdict == Some(lineage::AttemptOutcome::Success))
        .ok_or_else(|| refused("no prior successful attempt for this issue"))?;
    if dispatch_state::raw_dispatch_state(db, issue)?.is_some()
        || remediate::active_remediation(db, issue)?.is_some_and(|fix| !fix.ended)
    {
        return Err(refused(
            "resolve the outstanding dispatch or armed remediation first",
        ));
    }
    let config = gate_config::get_gate_config(db, &issue.repo)?
        .filter(|c| c.state == gate_config::GateConfigState::Approved)
        .ok_or_else(|| refused("no approved gate config"))?;
    Ok((status, config))
}

/// Run the approved gate on a trusted local issue branch. The caller must
/// trust the checkout and its build scripts to execute with operator rights.
pub fn regate(
    db: &Database,
    gh: &mut dyn gh::GhRunner,
    issue: &IssueRef,
    repo: &Path,
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, MemoryError> {
    RepoName::parse(&issue.repo)?;
    let repo = worktree::resolve_repo_root(repo)?;
    let _lock = issue_lock::lock_for_run(&repo, issue)?;
    let path = worktree::worktree_path(&root.canonicalize()?, issue);
    let branch = worktree::branch_name(issue);
    let prior = db.with_transaction(|_| inputs(db, issue))?;
    let (mut status, config) = prior.clone();
    let unchanged = || {
        if cancelled() {
            return Err(refused("interrupted"));
        }
        if inputs(db, issue)? != prior {
            return Err(refused("gate config or issue state changed during regate"));
        }
        Ok(())
    };
    let head = open_head(gh, issue, &branch)?;
    worktree::check_gate_checkout(&repo, &path, &branch, &head.head_ref_oid)?;
    let limit = Duration::from_secs(config.wall_clock_timeout_secs.unwrap_or(3600));
    for (index, command) in config.gate_commands().iter().enumerate() {
        db.with_transaction(|_| unchanged())?;
        run_command(&path, command, index + 1, limit, cancelled)?;
        worktree::check_gate_checkout(&repo, &path, &branch, &head.head_ref_oid)?;
    }
    if open_head(gh, issue, &branch)? != head {
        return Err(refused("PR identity, base or head changed during regate"));
    }
    worktree::check_gate_checkout(&repo, &path, &branch, &head.head_ref_oid)?;
    status.best_commit_sha = Some(head.head_ref_oid.clone());
    db.with_immediate_transaction(|tx| {
        unchanged()?;
        let gate = gate_config::commands_sha256(config.gate_commands());
        lineage::upsert_green_status_tx(tx, &status, Some(gate))?;
        // A -> B -> A can resurrect a dormant remediation armed against A.
        // Read our own write and roll it back before Lead can see that state.
        if remediate::active_remediation(db, issue)?.is_some_and(|fix| !fix.ended) {
            return Err(refused("this head would reactivate a past remediation"));
        }
        Ok(())
    })?;
    Ok(head.head_ref_oid)
}

// Copy a filtered snapshot rather than enabling bash -p, which would
// preserve elevated credentials. Strip exported functions for nested
// shells too, including the old name=() { ... } representation.
fn gate_shell(env: impl IntoIterator<Item = (OsString, OsString)>) -> Command {
    let mut cmd = Command::new("/bin/bash");
    cmd.env_clear().envs(env.into_iter().filter(|(key, value)| {
        let name = key.to_string_lossy();
        !matches!(name.as_ref(), "SHELLOPTS" | "BASHOPTS" | "BASH_ENV" | "ENV")
            && !name.starts_with("BASH_FUNC_")
            && !value.as_encoded_bytes().starts_with(b"() {")
    }));
    crate::git_env::scrub_git_environment(&mut cmd);
    cmd.args(["-eo", "pipefail", "-c"]);
    cmd
}

fn run_command(
    path: &Path,
    script: &str,
    index: usize,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), MemoryError> {
    let mut cmd = gate_shell(std::env::vars_os());
    cmd.current_dir(path)
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::io::stderr()));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    let result = loop {
        if cancelled() {
            break Err(refused("interrupted"));
        }
        if start.elapsed() >= limit {
            break Err(refused(&format!("gate command {index} timed out")));
        }
        match dispatch::exited_unreaped(&mut child) {
            Ok(true) => break Ok(()),
            Ok(false) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => break Err(e.into()),
        }
    };
    // Keep the leader unreaped until its process group has been signalled.
    dispatch::kill_process_group(&mut child);
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(refused(&format!("gate command {index} failed ({status})")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::autopilot::regate::{gate_shell, open_head, run_command};
    use crate::autopilot::{gh, IssueRef};

    #[test]
    fn regate_ignores_forks_but_refuses_a_list_that_can_be_cut_off() {
        struct Listing(String);
        impl gh::GhRunner for Listing {
            fn run(&mut self, _: &[String]) -> Result<gh::GhOutput, crate::error::MemoryError> {
                Ok(gh::GhOutput {
                    success: true,
                    stdout: self.0.clone(),
                    stderr: String::new(),
                    code: Some(0),
                })
            }
        }
        let pr = |fork: bool| {
            serde_json::json!({
                "number": 1, "headRefName": "b", "headRefOid": "a".repeat(40),
                "baseRefName": "main", "isCrossRepository": fork,
            })
        };
        for (forks, accepted) in [(0, true), (98, true), (99, false)] {
            let mut prs = vec![pr(false)];
            prs.extend((0..forks).map(|_| pr(true)));
            let mut gh = Listing(serde_json::to_string(&prs).unwrap());
            let head = open_head(&mut gh, &IssueRef::new("o/r", 1), "b");
            assert_eq!(head.is_ok(), accepted, "{forks} forks");
        }
    }

    #[test]
    fn regate_cannot_inherit_a_noop_shell_or_overridden_command() {
        let dir = tempfile::tempdir().unwrap();
        let startup = dir.path().join("startup");
        std::fs::write(&startup, "exit 0").unwrap();
        let status = gate_shell([
            ("SHELLOPTS".into(), "noexec".into()),
            ("BASHOPTS".into(), "extglob".into()),
            ("BASH_ENV".into(), startup.clone().into_os_string()),
            ("ENV".into(), startup.into_os_string()),
            ("BASH_FUNC_false%%".into(), "() { true; }".into()),
        ])
        .arg("if false; then exit 0; fi; exit 7")
        .status()
        .unwrap();
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn regate_interrupt_kills_the_gate_group() {
        let dir = tempfile::tempdir().unwrap();
        let err = run_command(
            dir.path(),
            "(sleep 0.3; touch escaped) & touch ready; wait",
            1,
            Duration::from_secs(5),
            &|| dir.path().join("ready").exists(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("interrupted"));
        std::thread::sleep(Duration::from_millis(450));
        assert!(!dir.path().join("escaped").exists());
    }

    #[test]
    fn regate_timeout_and_pipeline_fail_closed() {
        let path = tempfile::tempdir().unwrap();
        let err = run_command(
            path.path(),
            "sleep 15",
            1,
            Duration::from_millis(100),
            &|| false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(run_command(
            path.path(),
            "false | true",
            2,
            Duration::from_secs(5),
            &|| false,
        )
        .is_err());
    }
}
