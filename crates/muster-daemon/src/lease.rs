//! `flock(2)` advisory locks: the single-instance `daemon.lock` and the single-scheduler
//! `scheduler.lock` lease (ADR-0004, ADR-0007).
//!
//! The kernel releases a `flock` as soon as its holder exits (including crashes and `SIGKILL`),
//! so no stale-lock recovery is ever needed. While held, the lock file contains a one-line
//! holder description (`daemon pid 4242`) that other processes read to report who holds it.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Errors from acquiring a lock file.
#[derive(Debug, Error)]
pub enum LeaseError {
    /// Another process holds the lock.
    #[error("{} is held by {}", path.display(), holder.as_deref().unwrap_or("another process"))]
    Held {
        path: PathBuf,
        holder: Option<String>,
    },
    /// The lock file could not be opened or locked.
    #[error("cannot lock {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// An exclusively held lock file. Dropping it releases the lock.
#[derive(Debug)]
pub struct LockFile {
    file: File,
    path: PathBuf,
}

impl LockFile {
    /// Try to take an exclusive non-blocking lock on `path`, recording `holder` in the file.
    ///
    /// Returns [`LeaseError::Held`] (with the current holder's description) when another open
    /// file description holds the lock, including one in the same process.
    pub fn try_acquire(path: &Path, holder: &str) -> Result<Self, LeaseError> {
        let io_err = |source| LeaseError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_err)?;
        }
        // A lock file unlinked by a shutting-down holder between our open and lock would leave us
        // locking an orphaned inode; re-open until the locked inode is the one at `path`.
        for _ in 0..4 {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .map_err(io_err)?;
            match try_lock_past_probes(&file) {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    return Err(LeaseError::Held {
                        path: path.to_path_buf(),
                        holder: read_holder(&mut file),
                    });
                }
                Err(TryLockError::Error(e)) => return Err(io_err(e)),
            }
            let same_inode = match (fs::metadata(path), file.metadata()) {
                (Ok(on_disk), Ok(locked)) => {
                    on_disk.ino() == locked.ino() && on_disk.dev() == locked.dev()
                }
                _ => false,
            };
            if !same_inode {
                continue;
            }
            file.set_len(0).map_err(io_err)?;
            file.seek(SeekFrom::Start(0)).map_err(io_err)?;
            file.write_all(format!("{holder}\n").as_bytes())
                .map_err(io_err)?;
            file.flush().map_err(io_err)?;
            return Ok(Self {
                file,
                path: path.to_path_buf(),
            });
        }
        Err(io_err(io::Error::other(
            "lock file kept being replaced while locking",
        )))
    }

    /// Path of the lock file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Clear the holder line and release the lock, leaving the file in place.
    pub fn release(self) {
        let _ = self.file.set_len(0);
        drop(self);
    }

    /// Clear the holder line, unlink the file, then release the lock (daemon shutdown).
    ///
    /// Unlinking while still holding the lock is safe because [`LockFile::try_acquire`]
    /// re-checks that the inode it locked is still the one at the path.
    pub fn release_and_remove(self) {
        let _ = self.file.set_len(0);
        let _ = fs::remove_file(&self.path);
        drop(self);
    }
}

/// Attempts and pause for [`try_lock_past_probes`].
const PROBE_RETRIES: u32 = 5;
const PROBE_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(10);

/// Exclusive non-blocking lock that retries briefly on `WouldBlock`: [`probe`] (`muster daemon
/// status` / `stop`) takes a shared lock for an instant, and a start racing it must not report
/// a spurious "already running" (ticket 28 P-52). A real holder keeps the lock, so the last
/// attempt still answers `WouldBlock`, about 50 ms later.
fn try_lock_past_probes(file: &File) -> Result<(), TryLockError> {
    let mut attempt = 1;
    loop {
        match file.try_lock() {
            Err(TryLockError::WouldBlock) if attempt < PROBE_RETRIES => {
                attempt += 1;
                std::thread::sleep(PROBE_RETRY_PAUSE);
            }
            other => return other,
        }
    }
}

fn read_holder(file: &mut File) -> Option<String> {
    let mut text = String::new();
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_to_string(&mut text).ok()?;
    let line = text.lines().next()?.trim().to_owned();
    (!line.is_empty()).then_some(line)
}

/// Result of probing a lock file without taking it (read-only open).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockProbe {
    /// The lock file does not exist.
    Missing,
    /// Nobody holds the lock.
    Free,
    /// A process holds the lock; its recorded description when available.
    Held(Option<String>),
}

impl LockProbe {
    /// Whether some process holds the lock.
    #[must_use]
    pub fn is_held(&self) -> bool {
        matches!(self, Self::Held(_))
    }

    /// Short human description (`free`, `held by daemon pid 4242`).
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Missing | Self::Free => "free".to_owned(),
            Self::Held(Some(h)) => format!("held by {h}"),
            Self::Held(None) => "held by another process".to_owned(),
        }
    }
}

/// Probe `path` without creating or modifying it.
///
/// A free lock is taken for an instant and released immediately; a holder is never disturbed.
pub fn probe(path: &Path) -> io::Result<LockProbe> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LockProbe::Missing),
        Err(e) => return Err(e),
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            Ok(LockProbe::Free)
        }
        Err(TryLockError::WouldBlock) => Ok(LockProbe::Held(read_holder(&mut file))),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// The single-scheduler lease (`scheduler.lock`) held by the daemon or one TUI at a time.
#[derive(Debug)]
pub struct SchedulerLease {
    path: PathBuf,
    holder: String,
    lock: Option<LockFile>,
}

impl SchedulerLease {
    /// Create an unheld lease handle for `path` that records `holder` when acquired.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, holder: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            holder: holder.into(),
            lock: None,
        }
    }

    /// Try to take the lease without blocking. Returns whether it is now held.
    pub fn try_acquire(&mut self) -> Result<bool, LeaseError> {
        if self.lock.is_some() {
            return Ok(true);
        }
        match LockFile::try_acquire(&self.path, &self.holder) {
            Ok(lock) => {
                self.lock = Some(lock);
                Ok(true)
            }
            Err(LeaseError::Held { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Give the lease up (no-op when not held).
    pub fn release(&mut self) {
        if let Some(lock) = self.lock.take() {
            lock.release();
        }
    }

    /// Whether this handle currently holds the lease.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.lock.is_some()
    }

    /// Recorded holder description for this handle.
    #[must_use]
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// Path of `scheduler.lock`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SchedulerLease {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A child process spawned concurrently by another test can briefly share a just-closed
    // lock descriptor (fork before exec), so "released" is checked with a short retry.
    fn eventually(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn second_lock_in_same_process_is_refused_with_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.lock");
        let first = LockFile::try_acquire(&path, "daemon pid 1").unwrap();
        let err = LockFile::try_acquire(&path, "daemon pid 2").unwrap_err();
        match err {
            LeaseError::Held { holder, .. } => assert_eq!(holder.as_deref(), Some("daemon pid 1")),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            probe(&path).unwrap(),
            LockProbe::Held(Some("daemon pid 1".into()))
        );
        first.release();
        assert!(eventually(|| probe(&path).unwrap() == LockProbe::Free));
        let mut again = None;
        assert!(eventually(|| {
            again = LockFile::try_acquire(&path, "daemon pid 3").ok();
            again.is_some()
        }));
        let again = again.unwrap();
        again.release_and_remove();
        assert!(!path.exists());
        assert_eq!(probe(&path).unwrap(), LockProbe::Missing);
    }

    #[test]
    fn scheduler_lease_yield_and_reclaim() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scheduler.lock");
        let mut tui = SchedulerLease::new(&path, "tui pid 10");
        let mut daemon = SchedulerLease::new(&path, "daemon pid 20");
        assert!(tui.try_acquire().unwrap());
        assert!(!daemon.try_acquire().unwrap());
        tui.release();
        assert!(eventually(|| daemon.try_acquire().unwrap()));
        assert_eq!(probe(&path).unwrap().describe(), "held by daemon pid 20");
        assert!(!tui.try_acquire().unwrap());
        drop(daemon);
        assert!(eventually(|| tui.try_acquire().unwrap()));
        assert!(tui.is_held());
    }

    /// Ticket 28 P-52: `probe` (`muster daemon status` / `stop`) briefly holds a shared lock; an
    /// exclusive acquire racing it retries instead of reporting a spurious "already running".
    #[test]
    fn p52_a_probe_holding_the_shared_lock_does_not_fail_an_acquire() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.lock");
        fs::write(&path, "").unwrap();
        let probe_file = File::open(&path).unwrap();
        probe_file.lock_shared().unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let _ = probe_file.unlock();
        });
        let got = LockFile::try_acquire(&path, "daemon pid 1");
        releaser.join().unwrap();
        let lock = got.expect("acquire retries past a probe's shared lock");
        lock.release();
    }
}
