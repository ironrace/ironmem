//! Advisory lock shared by all miners of one canonical workspace.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::error::MemoryError;

/// Closing the file releases the lock, including on process death. Never
/// unlink it, since another caller may already have the same inode open.
#[derive(Debug)]
pub struct RootLock {
    _file: File,
}

impl RootLock {
    pub fn try_acquire(state_dir: &Path, root: &Path) -> Result<Self, MemoryError> {
        Self::acquire_within(state_dir, root, Duration::ZERO)
    }

    pub fn acquire_within(
        state_dir: &Path,
        root: &Path,
        wait: Duration,
    ) -> Result<Self, MemoryError> {
        let start = Instant::now();
        let dir = state_dir.join("mine_locks");
        std::fs::create_dir_all(&dir)?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{}.lock", super::root_key(root))))?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::Error(e)) => return Err(e.into()),
                Err(TryLockError::WouldBlock) => {
                    let remaining = wait.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Err(MemoryError::MiningBusy(root.display().to_string()));
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(25)));
                }
            }
        }
    }
}
