//! Rotating file logging via `tracing` with automatic secret redaction.

use muster_core::SecretString;
use muster_core::secret::REDACTED;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use thiserror::Error;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// Errors returned while initializing file logging.
#[derive(Debug, Error)]
pub enum LoggingError {
    /// Failed to create the log directory.
    #[error("failed to create log directory `{path}`: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to install the global tracing subscriber.
    #[error("failed to initialize tracing subscriber: {0}")]
    Subscriber(String),
}

/// Guard keeping the non-blocking rotating log writer alive.
///
/// Hold this guard for the lifetime of the process so buffered log records flush on exit.
pub struct LogGuard {
    _worker_guard: WorkerGuard,
    logs_dir: PathBuf,
}

impl LogGuard {
    /// Directory where rotating log files are written.
    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }
}

/// An [`io::Write`] adapter that redacts any known secret values before forwarding bytes.
pub struct RedactingWriter<W> {
    inner: W,
    secrets: Arc<Vec<SecretString>>,
}

impl<W> RedactingWriter<W> {
    /// Wrap `inner` so any occurrence of a non-empty secret in `secrets` is replaced with `[REDACTED]`.
    pub fn new(inner: W, secrets: Arc<Vec<SecretString>>) -> Self {
        Self { inner, secrets }
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut text = String::from_utf8_lossy(buf).into_owned();
        for secret in self.secrets.iter() {
            let raw = secret.expose();
            if !raw.is_empty() && text.contains(raw) {
                text = text.replace(raw, REDACTED);
            }
        }
        self.inner.write_all(text.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// [`MakeWriter`] wrapper that produces a [`RedactingWriter`] for every log event.
#[derive(Clone)]
pub struct RedactingMakeWriter<M> {
    inner: M,
    secrets: Arc<Vec<SecretString>>,
}

impl<M> RedactingMakeWriter<M> {
    /// Wrap a [`MakeWriter`] with secret redaction.
    pub fn new(inner: M, secrets: Vec<SecretString>) -> Self {
        Self {
            inner,
            secrets: Arc::new(secrets),
        }
    }
}

impl<'a, M> MakeWriter<'a> for RedactingMakeWriter<M>
where
    M: MakeWriter<'a>,
{
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter::new(self.inner.make_writer(), Arc::clone(&self.secrets))
    }
}

/// Initialize daily rotating file logging in `logs_dir` (`~/.local/state/muster/logs/`).
///
/// Any secret registered in `secrets` is automatically scrubbed to `[REDACTED]` before
/// being written to disk.
pub fn init_file_logging(
    logs_dir: impl AsRef<Path>,
    secrets: Vec<SecretString>,
) -> Result<LogGuard, LoggingError> {
    let dir = logs_dir.as_ref().to_path_buf();
    fs::create_dir_all(&dir).map_err(|source| LoggingError::CreateDir {
        path: dir.clone(),
        source,
    })?;

    let file_appender = tracing_appender::rolling::daily(&dir, "muster.log");
    let (non_blocking, worker_guard) = tracing_appender::non_blocking(file_appender);
    let make_writer = RedactingMakeWriter::new(non_blocking, secrets);

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_ansi(false)
        .with_writer(make_writer)
        .try_init()
        .map_err(|err| LoggingError::Subscriber(err.to_string()))?;

    Ok(LogGuard {
        _worker_guard: worker_guard,
        logs_dir: dir,
    })
}

/// Append one `level` line for `target` to today's `muster.log` in `logs_dir` at once, on the
/// calling thread. For a message that must reach the disk right before `process::exit`: the
/// non-blocking writer behind [`init_file_logging`] would drop it (its worker never flushes).
pub fn append_log_line_sync(
    logs_dir: &Path,
    level: &str,
    target: &str,
    message: &str,
) -> io::Result<()> {
    fs::create_dir_all(logs_dir)?;
    let mut file = tracing_appender::rolling::daily(logs_dir, "muster.log");
    let line = format!("{}  {level} {target}: {message}\n", jiff::Timestamp::now());
    file.write_all(line.as_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;
    use tracing::info;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    struct BufGuard(Arc<Mutex<Vec<u8>>>);

    impl Write for BufGuard {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for SharedBuf {
        type Writer = BufGuard;

        fn make_writer(&'a self) -> Self::Writer {
            BufGuard(Arc::clone(&self.0))
        }
    }

    #[test]
    fn redacting_writer_scrubs_secrets_from_tracing_output() {
        let raw_secret = "sk-live-987654321-do-not-log";
        let secret = SecretString::new(raw_secret);
        let buf = SharedBuf::default();
        let make_writer = RedactingMakeWriter::new(buf.clone(), vec![secret.clone()]);

        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(make_writer)
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            info!(token = %secret, raw_leak = raw_secret, "auth check");
        });

        let output = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(output.contains(REDACTED));
        assert!(!output.contains(raw_secret));
    }

    #[test]
    fn rotating_appender_writes_redacted_file_in_logs_dir() {
        let tmp = TempDir::new().unwrap();
        let logs_dir = tmp.path().join("logs");
        fs::create_dir_all(&logs_dir).unwrap();

        let file_appender = tracing_appender::rolling::daily(&logs_dir, "muster.log");
        let secret = SecretString::new("ghp_example_secret_token");
        let make_writer = RedactingMakeWriter::new(file_appender, vec![secret]);

        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(make_writer)
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            info!("booting with ghp_example_secret_token");
        });

        let entries: Vec<PathBuf> = fs::read_dir(&logs_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|d| d.path()))
            .collect();
        assert_eq!(entries.len(), 1);
        let contents = fs::read_to_string(&entries[0]).unwrap();
        assert!(contents.contains(REDACTED));
        assert!(!contents.contains("ghp_example_secret_token"));
    }
}
