//! Read the worker's last snapshot for each workspace in this store.
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use chrono::Utc;

use crate::config::Config;
use crate::error::MemoryError;
use crate::ingest::queue::Queue;
use crate::ingest::status::{self, Outcome, RunResult};

use crate::doctor::hooks::{shown, HOOK_MINING_KEY};
use crate::doctor::{Check, CheckStatus};

pub(super) fn check(cfg: &Config, events: &[&str]) -> Check {
    let label = format!("{} background mining", events.join(" and "));
    if !cfg!(unix) {
        return Check::new(
            HOOK_MINING_KEY,
            CheckStatus::Warn,
            format!("{label}: unsupported on this platform"),
        )
        .with_hint("run ironmem mine <dir> manually");
    }
    match inspect(cfg, &label) {
        Ok(check) => check,
        Err(err) => Check::new(
            HOOK_MINING_KEY,
            CheckStatus::Warn,
            format!(
                "{label}: cannot read worker state: {}",
                shown(&err.to_string())
            ),
        )
        .with_hint(format!(
            "check permissions and the mining results in {}",
            shown(&cfg.state_dir.to_string_lossy())
        )),
    }
}

/// Every readable snapshot by root, and a note for each file that is not.
fn snapshots(cfg: &Config) -> Result<(BTreeMap<PathBuf, RunResult>, Vec<String>), MemoryError> {
    let mut results = BTreeMap::new();
    let mut unreadable = Vec::new();
    let entries = match fs::read_dir(status::dir(cfg)) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok((results, unreadable)),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") && entry.file_type()?.is_file() {
            match fs::read(&path)
                .map_err(MemoryError::from)
                .and_then(|raw| Ok(serde_json::from_slice::<RunResult>(&raw)?))
            {
                Ok(run) => {
                    results.insert(run.root.clone(), run);
                }
                Err(err) => unreadable.push(format!(
                    "cannot read {}: {}",
                    shown(&path.to_string_lossy()),
                    shown(&err.to_string())
                )),
            }
        }
    }
    unreadable.sort_unstable();
    Ok((results, unreadable))
}

fn inspect(cfg: &Config, label: &str) -> Result<Check, MemoryError> {
    let queue = Queue::for_store(&cfg.state_dir, &cfg.db_path);
    let pending = queue.pending()?;
    let (results, mut notes) = snapshots(cfg)?;
    let all_refused = results.values().all(|r| r.outcome == Outcome::Refused);
    let mut latest = None;
    let mut left = 0usize;
    let mut fixes = Vec::new();
    if !notes.is_empty() {
        fixes.push("check permissions on the named result files and retry the hook");
    }
    for run in results.values() {
        let folder = shown(&run.root.to_string_lossy());
        if matches!(run.outcome, Outcome::Complete | Outcome::Partial) {
            latest = latest.max(Some(run.time));
            left = left.saturating_add(run.files_left);
        }
        if run.oversized_count > 0 {
            let files = run
                .oversized
                .iter()
                .map(|(name, _)| shown(name))
                .collect::<Vec<_>>();
            notes.push(format!(
                "{folder}: {} over 512 KB ({})",
                run.oversized_count,
                files.join(", ")
            ));
        }
        if all_refused {
            let reason = run.error.as_deref().map(shown).unwrap_or_default();
            notes.push(format!("{folder}: refused {reason}"));
            fixes.push("run the hook in a project folder outside the memory store");
            continue;
        }
        if !run.root.is_dir() {
            continue;
        }
        // Mining works elsewhere, so this folder needs a mention but no fix.
        if run.outcome == Outcome::Refused {
            let reason = run.error.as_deref().map(shown).unwrap_or_default();
            notes.push(format!("{folder}: refused {reason}"));
        }
        if run.outcome == Outcome::Failed {
            let reason = run.error.as_deref().map(shown).unwrap_or_default();
            notes.push(format!("{folder}: failed {reason}"));
            fixes.push("check the worker log, correct the failure and retry the hook");
        }
        if run.walk_incomplete {
            notes.push(format!("{folder}: scan incomplete (possible walk limit, unreadable folders or invalid ignore rules)"));
            fixes.push("check permissions and ignore rules, or scan a smaller workspace");
        }
        if !run.given_up.is_empty() {
            notes.push(format!(
                "{folder}: gave up on {}",
                shown(&run.given_up.join(", "))
            ));
            fixes.push("fix and edit the affected files, then retry the hook");
        }
    }
    if !pending.is_empty() && !queue.worker_running()? {
        for (root, requested) in pending {
            if requested.elapsed().unwrap_or_default() > Duration::from_secs(15 * 60)
                && results
                    .get(&root)
                    .is_none_or(|run| SystemTime::from(run.time) <= requested)
            {
                notes.push(format!(
                    "{}: request over 15 minutes old with no worker running",
                    shown(&root.to_string_lossy())
                ));
                fixes.push("check the worker log and retry the hook");
            }
        }
    }
    let (mut status, mut summary) = match latest {
        Some(time) => (
            CheckStatus::Ok,
            format!(
                "{label}: last successful run {} seconds ago",
                (Utc::now() - time).num_seconds().max(0)
            ),
        ),
        None => (
            CheckStatus::Info,
            format!("{label}: no complete or partial run yet"),
        ),
    };
    if left > 0 {
        summary.push_str(&format!(", {left} files left"));
    }
    for note in notes {
        summary.push_str("; ");
        summary.push_str(&note);
    }
    if !fixes.is_empty() {
        status = CheckStatus::Warn;
        fixes.sort_unstable();
        fixes.dedup();
        let log = shown(&cfg.state_dir.join("mine-worker.log").to_string_lossy());
        return Ok(Check::new(HOOK_MINING_KEY, status, summary)
            .with_hint(format!("{} (worker log: {log})", fixes.join("; "))));
    }
    Ok(Check::new(HOOK_MINING_KEY, status, summary))
}
