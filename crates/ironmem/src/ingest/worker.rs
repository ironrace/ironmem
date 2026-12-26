//! Dedicated process for opt-in hook mining. Never construct an App or index.
use std::env;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::thread;
use std::time::Duration;

use ironrace_embed::Embedder;

use crate::config::Config;
use crate::db::schema::Database;
use crate::error::MemoryError;
use crate::ingest::bounded::{self, Limits};
use crate::ingest::permission::{hook_mining_from_env, HookMining, MiningRoot};
use crate::ingest::queue::{Queue, WorkerLock};
use crate::ingest::status::{self, Outcome};
use crate::mcp::app::load_embedder;

const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);
const LIFETIME: Duration = Duration::from_secs(600);
/// The worker sleeps through the interval, so it must leave time to mine
/// before LIFETIME ends the process.
const MAX_INTERVAL: Duration = Duration::from_secs(300);

fn interval() -> Duration {
    let Some(value) = env::var_os("IRONMEM_HOOK_MINING_INTERVAL_SECS") else {
        return DEFAULT_INTERVAL;
    };
    match value.to_str().and_then(|v| v.trim().parse().ok()) {
        Some(seconds) if seconds > MAX_INTERVAL.as_secs() => {
            tracing::warn!("IRONMEM_HOOK_MINING_INTERVAL_SECS is over 300, using 300 seconds");
            MAX_INTERVAL
        }
        Some(seconds) => Duration::from_secs(seconds),
        None => {
            tracing::warn!("Invalid IRONMEM_HOOK_MINING_INTERVAL_SECS, using 60 seconds");
            DEFAULT_INTERVAL
        }
    }
}

/// Publish before probing so a worker exiting concurrently either sees the
/// request on its final check or has already released its lock.
#[cfg(unix)]
pub(crate) fn request(
    config: &Config,
    path: &Path,
    program: fn() -> std::io::Result<std::path::PathBuf>,
) -> Result<(), MemoryError> {
    let home = dirs::home_dir()
        .ok_or_else(|| MemoryError::Config("Cannot determine home directory".into()))?;
    let Some(root) = checked_root(config, &home, path)? else {
        return Ok(());
    };
    let queue = Queue::for_store(&config.state_dir, &config.db_path);
    queue.request(&root)?;
    if queue.worker_running()? {
        return Ok(());
    }
    spawn(config, program).inspect_err(|_| {
        // Hook output is rarely seen. Doctor reads this snapshot.
        record(
            config,
            root.as_path(),
            Outcome::Failed,
            "could not start mining worker",
        );
    })
}

#[cfg(unix)]
fn spawn(
    config: &Config,
    program: fn() -> std::io::Result<std::path::PathBuf>,
) -> Result<(), MemoryError> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(config.state_dir.join("mine-worker.log"))?;
    if log.metadata()?.len() > 1024 * 1024 {
        log.set_len(0)?;
    }
    // Inherit cwd until run() resolves relative database and model paths.
    Command::new(program()?)
        .arg("mine-worker")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .process_group(0)
        .spawn()?;
    Ok(())
}

/// Only call from the dedicated mine-worker command. Changes cwd and
/// priority, and terminates the process even if SQLite or inference hangs.
pub fn run() -> Result<(), MemoryError> {
    if !cfg!(unix) || !matches!(hook_mining_from_env(), Ok(HookMining::Background)) {
        return Ok(());
    }
    thread::Builder::new().spawn(|| {
        thread::sleep(LIFETIME);
        tracing::warn!("Mining worker reached its 10 minute limit, stopping");
        std::process::exit(1);
    })?;
    #[cfg(unix)]
    // SAFETY: PRIO_PROCESS with id zero addresses this process; no pointers.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) } != 0 {
        tracing::warn!("Could not lower mining worker priority");
    }

    let mut config = Config::load(None)?;
    config.db_path = std::path::absolute(&config.db_path)?;
    config.model_dir = std::path::absolute(&config.model_dir)?;
    config.state_dir = std::path::absolute(&config.state_dir)?;
    let home = dirs::home_dir()
        .ok_or_else(|| MemoryError::Config("Cannot determine home directory".into()))?;
    let home = std::path::absolute(home)?;
    let queue = Queue::for_store(&config.state_dir, &config.db_path);
    let mut lock = match WorkerLock::try_acquire(&queue) {
        Ok(lock) => lock,
        Err(e) => {
            for (path, _) in queue.pending()? {
                record(
                    &config,
                    &path,
                    Outcome::Failed,
                    "could not lock mining queue",
                );
            }
            return Err(e);
        }
    };
    env::set_current_dir(&config.state_dir)?;
    let interval = interval();
    let stamp = queue.last_write();
    let mut embedder = None;
    let min_delay = Duration::from_millis(250);
    let mut delay = min_delay;
    while let Some(owner) = lock {
        while queue.has_requests()? {
            match fs::metadata(&stamp) {
                Ok(meta) => {
                    let elapsed = meta.modified()?.elapsed().unwrap_or_default();
                    thread::sleep(interval.saturating_sub(elapsed));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let mut retry = false;
            for claim in queue.batch()? {
                let claim = match claim {
                    Ok(claim) => claim,
                    // One bad request must not stop the others.
                    Err(error) => {
                        if delay == min_delay {
                            tracing::warn!(%error, "Could not read a mining request, will retry");
                        }
                        retry = true;
                        continue;
                    }
                };
                let path = &claim.root;
                let limits = Limits {
                    mine_hidden: claim.mine_hidden,
                    ..Limits::default()
                };
                let result = catch_unwind(AssertUnwindSafe(|| {
                    mine(&config, &home, path, &limits, &mut embedder)
                }));
                let finished = match result {
                    Ok(Ok(Work::Finished { wrote })) => {
                        if wrote {
                            queue.mark_write()?;
                        }
                        true
                    }
                    Ok(Ok(Work::Retry)) => false,
                    Ok(Err(_)) => record(
                        &config,
                        path,
                        Outcome::Failed,
                        "could not open mining store",
                    ),
                    Err(_) => {
                        embedder = None;
                        // The panic may have happened after a commit.
                        queue.mark_write()?;
                        record(&config, path, Outcome::Failed, "workspace mining panicked")
                    }
                };
                if finished {
                    claim.acknowledge()?;
                } else {
                    // Once per backoff, not on every attempt.
                    if delay == min_delay {
                        tracing::warn!(path = %path.display(), "Workspace, store or status is unavailable, will retry");
                    }
                    retry = true;
                }
            }
            // Leave busy or unrecorded claims recoverable even if the
            // watchdog ends the worker during this backoff.
            if retry {
                thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_secs(5));
            } else {
                delay = min_delay;
            }
        }
        lock = owner.release_and_recheck(&queue)?;
    }
    Ok(())
}

enum Work {
    Finished { wrote: bool },
    Retry,
}

fn mine(
    config: &Config,
    home: &Path,
    path: &Path,
    limits: &Limits,
    embedder: &mut Option<Embedder>,
) -> Result<Work, MemoryError> {
    let root = match checked_root(config, home, path) {
        Ok(Some(root)) => root,
        Ok(None) => return Ok(Work::Finished { wrote: false }),
        Err(error) => {
            tracing::warn!(
                error = cause(&error),
                "Could not save workspace mining status"
            );
            return Ok(Work::Retry);
        }
    };
    let db = match Database::open(&config.db_path).and_then(|db| db.migrate().map(|()| db)) {
        Ok(db) => db,
        Err(error) if store_busy(&error) => return Ok(Work::Retry),
        Err(error) => {
            tracing::warn!(error = cause(&error), path = %config.db_path.display(), "Could not open mining store");
            return Err(error);
        }
    };
    let before = db.with_connection(|conn| Ok(conn.total_changes()))?;
    let started = chrono::Utc::now();
    let run = bounded::run(&db, config, &root, limits, &mut |chunks| {
        if embedder.is_none() {
            let model = load_embedder(config).map_err(|error| {
                // No document has reached the model yet, so this text is safe.
                tracing::warn!(%error, path = %config.model_dir.display(), "Could not load embedding model");
                MemoryError::NotReady("could not load embedding model".into())
            })?;
            *embedder = Some(model);
        }
        embedder
            .as_mut()
            .expect("loaded above")
            .embed_batch(chunks)
            .map_err(MemoryError::Embed)
    });
    match run {
        Ok(result) if result.outcome == Outcome::Busy => return Ok(Work::Retry),
        Err(error) => {
            // bounded may have already recorded a detailed failure. Keep
            // that snapshot, but retry if saving the failure itself failed.
            tracing::warn!(error = cause(&error), path = %path.display(), "Could not finish workspace mining");
            if !matches!(status::load(config, root.as_path()), Ok(Some(snapshot))
                if snapshot.time >= started && snapshot.outcome == Outcome::Failed)
            {
                return Ok(Work::Retry);
            }
        }
        Ok(_) => {}
    }
    let wrote = db.with_connection(|conn| Ok(conn.total_changes() != before))?;
    Ok(Work::Finished { wrote })
}

fn checked_root(
    config: &Config,
    home: &Path,
    path: &Path,
) -> Result<Option<MiningRoot>, MemoryError> {
    match MiningRoot::check(path, home, &config.state_dir) {
        Ok(root) => Ok(Some(root)),
        Err(error) => {
            // A folder which cannot be checked right now was not refused. One
            // which is gone has nothing left to mine.
            let outcome = match &error {
                MemoryError::Io(e) if e.kind() != std::io::ErrorKind::NotFound => Outcome::Failed,
                _ => Outcome::Refused,
            };
            status::record(config, path, outcome, &error.to_string())?;
            Ok(None)
        }
    }
}

fn record(config: &Config, path: &Path, outcome: Outcome, message: &str) -> bool {
    if let Err(error) = status::record(config, path, outcome, message) {
        tracing::warn!(error = cause(&error), path = %path.display(), "Could not save workspace mining status");
        return false;
    }
    true
}

fn store_busy(error: &MemoryError) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(error, MemoryError::Db(error)
        if matches!(error.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked)))
}

/// Error text for the log. Database and embedder messages can quote the
/// document being indexed, so reduce those to a kind.
fn cause(error: &MemoryError) -> String {
    match error {
        MemoryError::Db(error) => match error.sqlite_error_code() {
            Some(code) => format!("database error: {code:?}"),
            None => "database error".into(),
        },
        MemoryError::Embed(_) => "embedding error".into(),
        error => error.to_string(),
    }
}

#[cfg(unix)]
#[test]
fn unusable_folders_and_busy_stores_are_not_refusals() {
    use crate::config::{EmbedMode, McpAccessMode};
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let config = Config {
        db_path: home.path().join("memory.sqlite"),
        state_dir: home.path().join(".ironrace-memory/hook_state"),
        model_dir: home.path().join("model"),
        model_dir_explicit: true,
        mcp_access_mode: McpAccessMode::ReadOnly,
        embed_mode: EmbedMode::Noop,
    };
    fs::create_dir_all(&config.state_dir).unwrap();
    let outcome = |path: &Path| status::load(&config, path).unwrap().unwrap().outcome;
    let cycle = home.path().join("cycle");
    symlink(&cycle, &cycle).unwrap();
    assert!(checked_root(&config, home.path(), &cycle)
        .unwrap()
        .is_none());
    assert_eq!(outcome(&cycle), Outcome::Failed);
    let gone = home.path().join("gone");
    assert!(checked_root(&config, home.path(), &gone).unwrap().is_none());
    assert_eq!(outcome(&gone), Outcome::Refused);

    let root = home.path().join("project");
    fs::create_dir(&root).unwrap();
    assert!(request(&config, &root, || Err(std::io::Error::other("no program"))).is_err());
    let failed = status::load(&config, &root.canonicalize().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(failed.outcome, Outcome::Failed);
    assert!(failed.error.unwrap().contains("start mining worker"));

    let sqlite = |code| {
        let error = rusqlite::ffi::Error::new(code);
        MemoryError::Db(rusqlite::Error::SqliteFailure(error, None))
    };
    assert!(store_busy(&sqlite(rusqlite::ffi::SQLITE_BUSY)));
    assert!(!store_busy(&sqlite(rusqlite::ffi::SQLITE_CORRUPT)));
    let secret = rusqlite::Error::InvalidParameterName("document text".into());
    assert!(!cause(&MemoryError::Db(secret)).contains("document"));
    assert!(!cause(&MemoryError::Embed(anyhow::anyhow!("document text"))).contains("document"));
}

#[test]
fn worker_refusal_records_the_reason_before_opening_the_store() {
    use crate::config::{EmbedMode, McpAccessMode};

    let home = tempfile::tempdir().unwrap();
    let config = Config {
        db_path: home.path().join("memory.sqlite"),
        state_dir: home.path().join(".ironrace-memory/hook_state"),
        model_dir: home.path().join("model"),
        model_dir_explicit: true,
        mcp_access_mode: McpAccessMode::ReadOnly,
        embed_mode: EmbedMode::Noop,
    };
    fs::create_dir_all(&config.state_dir).unwrap();
    assert!(matches!(
        mine(
            &config,
            home.path(),
            home.path(),
            &Limits::default(),
            &mut None
        )
        .unwrap(),
        Work::Finished { wrote: false }
    ));
    let status = status::load(&config, home.path()).unwrap().unwrap();
    assert_eq!(status.outcome, Outcome::Refused);
    let error = status.error.unwrap();
    assert!(error.contains("home directory"), "{error}");
    assert!(!config.db_path.exists());
}
