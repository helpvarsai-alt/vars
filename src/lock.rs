//! A repo-wide advisory lock, so two `vars` commands never write at once.

use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;

use crate::state::State;
use crate::{err, Error, Result};

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;

/// Held for the life of the value. Released when the file closes.
#[derive(Debug)]
pub struct RepoLock {
    _file: File,
}

impl RepoLock {
    /// Fail fast when another `vars` command holds the lock.
    pub fn acquire(state: &State) -> Result<RepoLock> {
        Self::lock(state, true)
    }

    /// Wait for the lock. Used for short snapshot writes during a run.
    pub fn acquire_wait(state: &State) -> Result<RepoLock> {
        Self::lock(state, false)
    }

    fn lock(state: &State, non_blocking: bool) -> Result<RepoLock> {
        state.ensure_dirs()?;
        let path = state.dir.join("lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let operation = if non_blocking {
            LOCK_EX | LOCK_NB
        } else {
            LOCK_EX
        };
        let rc = unsafe { flock(file.as_raw_fd(), operation) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::WouldBlock {
                return err(
                    "another vars command is running in this repo; wait for it and try again",
                );
            }
            return Err(Error::Io(e));
        }
        Ok(RepoLock { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_fails_then_succeeds_after_drop() {
        let root = std::env::temp_dir().join(format!(
            "vars-lock-{}-{}",
            std::process::id(),
            crate::util::now_unix()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = State::init(&root).unwrap().0;

        let first = RepoLock::acquire(&state).unwrap();
        let second = RepoLock::acquire(&state);
        assert!(second.is_err());
        assert!(second
            .unwrap_err()
            .to_string()
            .contains("another vars command"));
        drop(first);
        let third = RepoLock::acquire(&state);
        assert!(third.is_ok());
        std::fs::remove_dir_all(&root).ok();
    }
}
