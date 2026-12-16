//! XDG Base Directory path resolution (pure, zero I/O).

use std::path::{Path, PathBuf};
use thiserror::Error;

const APP_DIR_NAME: &str = "muster";

/// Errors returned while resolving Muster's XDG directories.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PathError {
    /// Neither the XDG variable nor `HOME` was set.
    #[error("unable to resolve {kind} directory: neither {xdg_var} nor HOME is set")]
    MissingHomeDir {
        /// Human-readable directory role (`config`, `data`, or `state`).
        kind: &'static str,
        /// The corresponding XDG environment variable name.
        xdg_var: &'static str,
    },
}

/// Resolved XDG directory roots for Muster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusterPaths {
    /// Configuration root (`$XDG_CONFIG_HOME/muster` or `~/.config/muster`).
    pub config_dir: PathBuf,
    /// Data root (`$XDG_DATA_HOME/muster` or `~/.local/share/muster`).
    pub data_dir: PathBuf,
    /// State root (`$XDG_STATE_HOME/muster` or `~/.local/state/muster`).
    pub state_dir: PathBuf,
}

impl MusterPaths {
    /// Resolve XDG directories from explicit environment variable values without performing I/O.
    ///
    /// Empty strings are treated as unset per the XDG Base Directory Specification.
    pub fn from_env_vars(
        xdg_config_home: Option<&str>,
        xdg_data_home: Option<&str>,
        xdg_state_home: Option<&str>,
        home: Option<&str>,
    ) -> Result<Self, PathError> {
        let home = non_empty(home);

        let config_dir = resolve_xdg_dir(
            non_empty(xdg_config_home),
            home,
            &[".config"],
            "config",
            "XDG_CONFIG_HOME",
        )?;
        let data_dir = resolve_xdg_dir(
            non_empty(xdg_data_home),
            home,
            &[".local", "share"],
            "data",
            "XDG_DATA_HOME",
        )?;
        let state_dir = resolve_xdg_dir(
            non_empty(xdg_state_home),
            home,
            &[".local", "state"],
            "state",
            "XDG_STATE_HOME",
        )?;

        Ok(Self {
            config_dir,
            data_dir,
            state_dir,
        })
    }

    /// Construct paths rooted at explicit directories (useful in tests).
    pub fn from_roots(
        config_dir: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        state_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            config_dir: config_dir.into(),
            data_dir: data_dir.into(),
            state_dir: state_dir.into(),
        }
    }

    /// Path to `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Path to `home.toml`.
    pub fn home_file(&self) -> PathBuf {
        self.config_dir.join("home.toml")
    }

    /// Path to `keys.toml`.
    pub fn keys_file(&self) -> PathBuf {
        self.config_dir.join("keys.toml")
    }

    /// Path to `feeds.toml`.
    pub fn feeds_file(&self) -> PathBuf {
        self.config_dir.join("feeds.toml")
    }

    /// Directory containing user theme TOML files.
    pub fn themes_dir(&self) -> PathBuf {
        self.config_dir.join("themes")
    }

    /// Path to the primary SQLite database (`muster.db`).
    pub fn db_file(&self) -> PathBuf {
        self.data_dir.join("muster.db")
    }

    /// Directory for rotating log files.
    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    /// Path to the daemon Unix domain socket.
    pub fn socket_file(&self) -> PathBuf {
        self.state_dir.join("muster.sock")
    }

    /// Path to the single-daemon advisory lock file.
    pub fn daemon_lock_file(&self) -> PathBuf {
        self.state_dir.join("daemon.lock")
    }

    /// Path to the single-scheduler advisory lock file.
    pub fn scheduler_lock_file(&self) -> PathBuf {
        self.state_dir.join("scheduler.lock")
    }

    /// Return the config directory as a [`Path`].
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.trim().is_empty())
}

fn resolve_xdg_dir(
    xdg_value: Option<&str>,
    home: Option<&str>,
    fallback_segments: &[&str],
    kind: &'static str,
    xdg_var: &'static str,
) -> Result<PathBuf, PathError> {
    if let Some(dir) = xdg_value {
        return Ok(PathBuf::from(dir).join(APP_DIR_NAME));
    }

    let Some(home_dir) = home else {
        return Err(PathError::MissingHomeDir { kind, xdg_var });
    };

    let mut path = PathBuf::from(home_dir);
    for segment in fallback_segments {
        path.push(segment);
    }
    path.push(APP_DIR_NAME);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_home_when_xdg_unset() {
        let paths = MusterPaths::from_env_vars(None, None, None, Some("/home/tester")).unwrap();
        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/tester/.config/muster")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("/home/tester/.local/share/muster")
        );
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/home/tester/.local/state/muster")
        );
        assert_eq!(
            paths.config_file(),
            PathBuf::from("/home/tester/.config/muster/config.toml")
        );
        assert_eq!(
            paths.home_file(),
            PathBuf::from("/home/tester/.config/muster/home.toml")
        );
        assert_eq!(
            paths.keys_file(),
            PathBuf::from("/home/tester/.config/muster/keys.toml")
        );
        assert_eq!(
            paths.feeds_file(),
            PathBuf::from("/home/tester/.config/muster/feeds.toml")
        );
        assert_eq!(
            paths.db_file(),
            PathBuf::from("/home/tester/.local/share/muster/muster.db")
        );
        assert_eq!(
            paths.logs_dir(),
            PathBuf::from("/home/tester/.local/state/muster/logs")
        );
        assert_eq!(
            paths.socket_file(),
            PathBuf::from("/home/tester/.local/state/muster/muster.sock")
        );
    }

    #[test]
    fn respects_xdg_overrides() {
        let paths = MusterPaths::from_env_vars(
            Some("/tmp/xdg-cfg"),
            Some("/tmp/xdg-data"),
            Some("/tmp/xdg-state"),
            None,
        )
        .unwrap();
        assert_eq!(paths.config_dir, PathBuf::from("/tmp/xdg-cfg/muster"));
        assert_eq!(paths.data_dir, PathBuf::from("/tmp/xdg-data/muster"));
        assert_eq!(paths.state_dir, PathBuf::from("/tmp/xdg-state/muster"));
    }

    #[test]
    fn empty_xdg_vars_fall_back_to_home() {
        let paths =
            MusterPaths::from_env_vars(Some(""), Some("   "), None, Some("/Users/dev")).unwrap();
        assert_eq!(paths.config_dir, PathBuf::from("/Users/dev/.config/muster"));
        assert_eq!(
            paths.data_dir,
            PathBuf::from("/Users/dev/.local/share/muster")
        );
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/Users/dev/.local/state/muster")
        );
    }

    #[test]
    fn errors_when_both_xdg_and_home_missing() {
        let err = MusterPaths::from_env_vars(None, None, None, None).unwrap_err();
        assert_eq!(
            err,
            PathError::MissingHomeDir {
                kind: "config",
                xdg_var: "XDG_CONFIG_HOME",
            }
        );
    }
}
