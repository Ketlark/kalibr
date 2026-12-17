//! The per-repository finish lock of `[finish] behind_base = "catch_up"`: an OS advisory lock
//! on `<common git dir>/kalibr/finish.lock`, shared by every worktree of the repository. The
//! file only carries the lock and is never removed; the OS drops the lock when its holder dies,
//! so a killed finish never blocks the next one and there is no stale lock to clean up.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};

/// The lock held for the whole run (released on drop) and what was observed acquiring it.
pub(super) struct Queue {
    pub(super) _guard: Option<File>,
    /// Real run: milliseconds spent waiting for the lock.
    pub(super) wait_ms: Option<u64>,
    /// Dry run: whether another finish held the lock when probed. A dry run never waits.
    pub(super) busy: Option<bool>,
}

pub(super) fn acquire(common_dir: &Path, dry_run: bool) -> Result<Queue> {
    let dir = common_dir.join("kalibr");
    let path = dir.join("finish.lock");
    let io = |source| Error::WriteFile {
        path: path.clone(),
        source,
    };
    if dry_run {
        // A dry run changes nothing: no file, no directory. No file means nobody holds it.
        let file = match OpenOptions::new().read(true).open(&path) {
            Ok(file) => file,
            Err(source) if source.kind() == ErrorKind::NotFound => {
                return Ok(Queue {
                    _guard: None,
                    wait_ms: None,
                    busy: Some(false),
                });
            }
            Err(source) => return Err(io(source)),
        };
        return match file.try_lock() {
            Ok(()) => Ok(Queue {
                _guard: Some(file),
                wait_ms: None,
                busy: Some(false),
            }),
            Err(TryLockError::WouldBlock) => Ok(Queue {
                _guard: None,
                wait_ms: None,
                busy: Some(true),
            }),
            Err(TryLockError::Error(source)) => Err(io(source)),
        };
    }
    fs::create_dir_all(&dir).map_err(io)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(io)?;
    let started = Instant::now();
    file.lock().map_err(io)?;
    Ok(Queue {
        _guard: Some(file),
        wait_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
        busy: None,
    })
}
