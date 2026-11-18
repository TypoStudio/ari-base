//! One process per app data directory.
//!
//! `tauri-plugin-single-instance` already stops a second launch from putting up a second tray icon,
//! but it works by talking to the running instance over IPC. It cannot see a process that is no
//! longer the "instance" in that sense — one left behind by a crashed update, a copy of the binary
//! started from a terminal, a second build pointed at the same data directory. Those would open the
//! same SQLite file and the same outbox, and two writers of one command queue produce duplicates.
//!
//! An advisory lock on a file the OS releases when the process dies is the cheap answer: the lock
//! is held for as long as the `Lock` value (and therefore the file descriptor) lives, and a killed
//! process leaves nothing to clean up.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use fs2::FileExt;

use super::StorageError;

/// The lock file's name inside the app data directory.
pub const LOCK_FILE_NAME: &str = "relay.lock";

/// An exclusive advisory lock, held until dropped.
#[derive(Debug)]
pub struct Lock {
    file: File,
    path: PathBuf,
}

impl Lock {
    /// Takes the lock, or reports `AlreadyRunning` if another process (or another `Lock` in this
    /// one — `flock` conflicts between separate open file descriptions) already holds it.
    pub fn acquire(path: &Path) -> Result<Lock, StorageError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| StorageError::Io {
                path: path.to_path_buf(),
                source: e,
            })?;

        FileExt::try_lock_exclusive(&file).map_err(|_| StorageError::AlreadyRunning {
            path: path.to_path_buf(),
        })?;

        Ok(Lock {
            file,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file would release it anyway; unlocking explicitly makes the intent readable
        // and covers the case where the descriptor outlives this value through a clone.
        let _ = FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_acquire_is_refused_while_the_first_is_held() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(LOCK_FILE_NAME);

        let first = Lock::acquire(&path).expect("first lock");
        let second = Lock::acquire(&path);
        assert!(
            matches!(second, Err(StorageError::AlreadyRunning { .. })),
            "second acquire should report AlreadyRunning, got {second:?}"
        );

        // Once the first is gone the lock is free again, which is what makes a restart work after
        // the previous process exits.
        drop(first);
        Lock::acquire(&path).expect("lock is free after the holder drops");
    }
}
