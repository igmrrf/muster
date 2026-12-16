//! Shared runtime services for Muster: configuration loading & hot-reload,
//! secret-redacting rotating file logging, and (in later phases) background scheduling & IPC.

pub mod config;
pub mod logging;

pub use config::{ConfigLoadError, ConfigWatcher, load_all, resolve_paths};
pub use logging::{LogGuard, LoggingError, RedactingWriter, init_file_logging};
