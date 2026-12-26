//! Private, per-store snapshots. Never persist raw embedder or database errors:
//! they can include the text of the document being indexed.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::MemoryError;
use crate::ingest::root_key;

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Complete,
    Partial,
    Busy,
    Refused,
    #[default]
    Failed,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct RunResult {
    pub root: PathBuf,
    pub time: DateTime<Utc>,
    pub outcome: Outcome,
    pub files: usize,
    pub chunks: usize,
    pub removed: usize,
    pub files_left: usize,
    pub walk_incomplete: bool,
    pub oversized_count: usize,
    pub oversized: Vec<(String, u64)>,
    pub given_up: Vec<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub(super) failures: BTreeMap<String, Failure>,
    /// Sources whose database transaction might be newer than the manifest.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) unconfirmed: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Failure {
    pub hash: String,
    pub attempts: u8,
}

pub(crate) fn store_key(db_path: &Path) -> String {
    root_key(db_path)
}

pub(crate) fn dir(config: &Config) -> PathBuf {
    config
        .state_dir
        .join("mine_status")
        .join(store_key(&config.db_path))
}

fn path(config: &Config, root: &Path) -> PathBuf {
    dir(config).join(format!("{}.json", root_key(root)))
}

pub(crate) fn load(config: &Config, root: &Path) -> Result<Option<RunResult>, MemoryError> {
    match fs::read(path(config, root)) {
        Ok(raw) => Ok(Some(serde_json::from_slice(&raw)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl RunResult {
    pub(super) fn start(config: &Config, root: &Path) -> Result<Self, MemoryError> {
        let last = load(config, root)?.unwrap_or_default();
        Ok(Self {
            root: root.to_owned(),
            failures: last.failures,
            unconfirmed: last.unconfirmed,
            ..Self::default()
        })
    }

    pub(super) fn save(&mut self, config: &Config) -> Result<(), MemoryError> {
        self.time = Utc::now();
        let dest = path(config, &self.root);
        fs::create_dir_all(dir(config))?;
        let temp = dest.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            self.time.timestamp_nanos_opt().unwrap_or_default()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let raw = serde_json::to_vec(self)?;
        let mut file = options.open(&temp)?;
        if let Err(e) = file.write_all(&raw).and_then(|_| fs::rename(&temp, dest)) {
            let _ = fs::remove_file(&temp);
            return Err(e.into());
        }
        Ok(())
    }
}

/// For worker failures and refusals before a scan. Pass only a safe diagnostic.
pub(crate) fn record(
    config: &Config,
    root: &Path,
    outcome: Outcome,
    error: &str,
) -> Result<(), MemoryError> {
    let mut result = RunResult::start(config, root)?;
    result.outcome = outcome;
    result.error = Some(error.to_owned());
    result.save(config)
}
