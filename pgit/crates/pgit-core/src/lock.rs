use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::error::{PgitError, Result};

/// RAII guard for a POSIX `flock(2)` file lock (shared or exclusive).
pub struct LockGuard {
    _file: File,
    path: PathBuf,
}

impl LockGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
impl Drop for LockGuard {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // Best-effort unlock; closing the fd also releases the flock.
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Acquire a shared (`LOCK_SH`) lock for concurrent local clones/reads.
pub fn lock_shared(lock_path: &Path) -> Result<LockGuard> {
    acquire_lock(lock_path, false)
}

/// Acquire an exclusive (`LOCK_EX`) lock for cache init, remote fetch, GC, or removal.
pub fn lock_exclusive(lock_path: &Path) -> Result<LockGuard> {
    acquire_lock(lock_path, true)
}

#[cfg(unix)]
fn acquire_lock(lock_path: &Path, exclusive: bool) -> Result<LockGuard> {
    use std::os::unix::io::AsRawFd;

    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|source| PgitError::Lock {
            path: lock_path.to_path_buf(),
            source,
        })?;

    let op = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };

    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
        if rc == 0 {
            return Ok(LockGuard {
                _file: file,
                path: lock_path.to_path_buf(),
            });
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(PgitError::Lock {
            path: lock_path.to_path_buf(),
            source: err,
        });
    }
}

#[cfg(not(unix))]
fn acquire_lock(lock_path: &Path, _exclusive: bool) -> Result<LockGuard> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|source| PgitError::Lock {
            path: lock_path.to_path_buf(),
            source,
        })?;
    Ok(LockGuard {
        _file: file,
        path: lock_path.to_path_buf(),
    })
}

/// Check if a lock file is currently exclusively held (non-blocking probe for `pgit doctor`/`status`).
#[cfg(unix)]
pub fn is_exclusively_locked(lock_path: &Path) -> bool {
    use std::os::unix::io::AsRawFd;

    let Ok(file) = OpenOptions::new().read(true).open(lock_path) else {
        return false;
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        false
    } else {
        true
    }
}

#[cfg(not(unix))]
pub fn is_exclusively_locked(_lock_path: &Path) -> bool {
    false
}
