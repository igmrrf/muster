//! Filesystem configuration loader, XDG environment resolution, and `notify`-based hot-reload watcher.

use muster_core::{
    Config, ConfigError, FeedsConfig, HomeConfig, KeysConfig, MusterConfig, MusterPaths, PathError,
};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Errors returned while resolving paths, reading config files, or watching for reloads.
#[derive(Debug, Error)]
pub enum ConfigLoadError {
    /// Failed to resolve XDG directories.
    #[error(transparent)]
    Path(#[from] PathError),

    /// Failed to read a configuration file from disk.
    #[error("failed to read `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Failed to parse or validate a configuration file.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// Failed to initialize or register a filesystem watcher.
    #[error("failed to watch config directory `{path}`: {source}")]
    Watch {
        path: PathBuf,
        #[source]
        source: notify::Error,
    },
}

/// Resolve [`MusterPaths`] from the current process environment (`XDG_*` with `HOME` fallbacks).
pub fn resolve_paths() -> Result<MusterPaths, ConfigLoadError> {
    let xdg_config = env::var("XDG_CONFIG_HOME").ok();
    let xdg_data = env::var("XDG_DATA_HOME").ok();
    let xdg_state = env::var("XDG_STATE_HOME").ok();
    let home = env::var("HOME").ok();

    Ok(MusterPaths::from_env_vars(
        xdg_config.as_deref(),
        xdg_data.as_deref(),
        xdg_state.as_deref(),
        home.as_deref(),
    )?)
}

/// Load `config.toml`, `home.toml`, `keys.toml`, and `feeds.toml` from `paths`.
///
/// Missing files cleanly resolve to their valid default structs without error.
/// Existing files with invalid TOML or failed validation return structured [`ConfigError`]
/// diagnostics including file path and line context, except `home.toml`, which falls back to
/// [`HomeConfig::default`] (logged) so a broken dashboard layout never prevents launch.
pub fn load_all(paths: &MusterPaths) -> Result<MusterConfig, ConfigLoadError> {
    Ok(MusterConfig {
        config: load_config(&paths.config_file())?,
        // An invalid home.toml must never block launch: the TUI re-reads it leniently and shows
        // the default layout with a warning (`muster doctor` still reports the error).
        home: load_home_config(&paths.home_file()).unwrap_or_else(|err| {
            tracing::warn!(%err, "home.toml invalid; using the default Home layout");
            HomeConfig::default()
        }),
        keys: load_keys_config(&paths.keys_file())?,
        feeds: load_feeds_config(&paths.feeds_file())?,
    })
}

/// Load `config.toml`, falling back to [`Config::default`] when the file does not exist.
pub fn load_config(path: &Path) -> Result<Config, ConfigLoadError> {
    match read_optional(path)? {
        Some(content) => Ok(Config::parse_toml(&content, path.display().to_string())?),
        None => Ok(Config::default()),
    }
}

/// Apply the hand-written `[workspaces.<slug>]` privacy keys (`kind`, `ai`, `ai_provider`) in
/// `config.toml` to the existing workspace rows in `store` (SPEC §5.3, §10.2).
///
/// Every process that can send workspace data to an AI provider runs this after opening the
/// database and before building a request: the CLI bootstrap, the TUI at start, and the
/// background AI triggers whenever `config.toml` changed. A missing file changes nothing. A file
/// that does not parse changes nothing either (the command that loads it reports the error), so a
/// typo never widens AI access. Returns the values that were not applied, as warnings, which are
/// also logged.
pub fn reconcile_workspace_config(
    paths: &MusterPaths,
    store: &mut muster_store::Store,
) -> Vec<String> {
    let config = match load_config(&paths.config_file()) {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!(%err, "config.toml unreadable; workspace privacy keys not applied");
            return Vec::new();
        }
    };
    reconcile_workspace_tables(&config, store)
}

/// [`reconcile_workspace_config`] for an already parsed `config.toml`.
pub fn reconcile_workspace_tables(config: &Config, store: &mut muster_store::Store) -> Vec<String> {
    match muster_store::apply_workspace_config(store, &config.workspaces, jiff::Timestamp::now()) {
        Ok(report) => {
            if !report.updated.is_empty() {
                tracing::info!(
                    workspaces = ?report.updated,
                    "applied hand-edited [workspaces.*] privacy keys from config.toml"
                );
            }
            for w in &report.warnings {
                tracing::warn!("{w}");
            }
            report.warnings
        }
        Err(err) => {
            tracing::warn!(%err, "could not apply [workspaces.*] privacy keys from config.toml");
            vec![format!(
                "config.toml [workspaces.*] privacy keys not applied: {err}"
            )]
        }
    }
}

/// Load `home.toml`, falling back to [`HomeConfig::default`] when the file does not exist.
pub fn load_home_config(path: &Path) -> Result<HomeConfig, ConfigLoadError> {
    match read_optional(path)? {
        Some(content) => Ok(HomeConfig::parse_toml(
            &content,
            path.display().to_string(),
        )?),
        None => Ok(HomeConfig::default()),
    }
}

/// Load `keys.toml`, falling back to [`KeysConfig::default`] when the file does not exist.
pub fn load_keys_config(path: &Path) -> Result<KeysConfig, ConfigLoadError> {
    match read_optional(path)? {
        Some(content) => Ok(KeysConfig::parse_toml(
            &content,
            path.display().to_string(),
        )?),
        None => Ok(KeysConfig::default()),
    }
}

/// Load `feeds.toml`, falling back to [`FeedsConfig::default`] when the file does not exist.
pub fn load_feeds_config(path: &Path) -> Result<FeedsConfig, ConfigLoadError> {
    match read_optional(path)? {
        Some(content) => Ok(FeedsConfig::parse_toml(
            &content,
            path.display().to_string(),
        )?),
        None => Ok(FeedsConfig::default()),
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, ConfigLoadError> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigLoadError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Active `notify` filesystem watcher monitoring Muster's configuration directory for TOML changes.
///
/// Dropping this handle stops watching cleanly.
pub struct ConfigWatcher {
    _watcher: RecommendedWatcher,
    watched_dir: PathBuf,
}

impl ConfigWatcher {
    /// Watch `config_dir` (non-recursively) and invoke `on_change` whenever a `.toml` file
    /// is created, modified, or removed.
    ///
    /// Creates `config_dir` if it does not yet exist so hot-reload works from a fresh install.
    pub fn watch<F>(config_dir: impl AsRef<Path>, mut on_change: F) -> Result<Self, ConfigLoadError>
    where
        F: FnMut(Vec<PathBuf>) + Send + 'static,
    {
        let dir = config_dir.as_ref().to_path_buf();
        if !dir.exists() {
            fs::create_dir_all(&dir).map_err(|source| ConfigLoadError::Io {
                path: dir.clone(),
                source,
            })?;
        }

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(event) = res {
                let is_relevant = matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                );
                if !is_relevant {
                    return;
                }
                let toml_paths: Vec<PathBuf> = event
                    .paths
                    .into_iter()
                    .filter(|p| p.extension().is_some_and(|ext| ext == "toml"))
                    .collect();
                if !toml_paths.is_empty() {
                    on_change(toml_paths);
                }
            }
        })
        .map_err(|source| ConfigLoadError::Watch {
            path: dir.clone(),
            source,
        })?;

        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|source| ConfigLoadError::Watch {
                path: dir.clone(),
                source,
            })?;

        Ok(Self {
            _watcher: watcher,
            watched_dir: dir,
        })
    }

    /// Directory currently being watched.
    pub fn watched_dir(&self) -> &Path {
        &self.watched_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::config::UiPreset;
    use std::sync::mpsc;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn missing_files_load_valid_defaults() {
        let tmp = TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("config"),
            tmp.path().join("data"),
            tmp.path().join("state"),
        );

        let loaded = load_all(&paths).unwrap();
        assert_eq!(loaded, MusterConfig::default());
    }

    #[test]
    fn invalid_toml_returns_structured_diagnostic_with_path_and_line() {
        let tmp = TempDir::new().unwrap();
        let cfg_dir = tmp.path().join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.toml");
        fs::write(
            &cfg_path,
            "[ui]\npreset = \"rail\"\nanimations = not_a_bool\n",
        )
        .unwrap();

        let paths =
            MusterPaths::from_roots(&cfg_dir, tmp.path().join("data"), tmp.path().join("state"));

        let err = load_all(&paths).unwrap_err();
        match &err {
            ConfigLoadError::Config(ConfigError::Parse { path, line, .. }) => {
                assert_eq!(path, &cfg_path.display().to_string());
                assert_eq!(*line, Some(3));
            }
            other => panic!("expected ConfigError::Parse, got {other:?}"),
        }
        assert!(err.to_string().contains(":3:"));
    }

    #[test]
    fn invalid_home_toml_never_blocks_load_all() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MusterPaths::from_roots(
            dir.path().join("config"),
            dir.path().join("data"),
            dir.path().join("state"),
        );
        std::fs::create_dir_all(paths.config_dir()).unwrap();
        std::fs::write(paths.home_file(), "[[page]]\nname = \"\"\n").unwrap();
        let cfg = load_all(&paths).unwrap();
        assert_eq!(cfg.home, HomeConfig::default());
        // The strict per-file loader still reports the problem (for `muster doctor`).
        assert!(load_home_config(&paths.home_file()).is_err());
    }

    #[test]
    fn loads_valid_custom_config_file() {
        let tmp = TempDir::new().unwrap();
        let cfg_dir = tmp.path().join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("config.toml"), "[ui]\npreset = \"bento\"\n").unwrap();

        let paths =
            MusterPaths::from_roots(&cfg_dir, tmp.path().join("data"), tmp.path().join("state"));

        let loaded = load_all(&paths).unwrap();
        assert_eq!(loaded.config.ui.preset, UiPreset::Bento);
        assert_eq!(loaded.config.ui.theme, "dusk");
    }

    #[test]
    fn config_watcher_detects_toml_change() {
        let tmp = TempDir::new().unwrap();
        let cfg_dir = tmp.path().join("config");
        let (tx, rx) = mpsc::channel();

        let _watcher = ConfigWatcher::watch(&cfg_dir, move |changed| {
            let _ = tx.send(changed);
        })
        .unwrap();

        let target = cfg_dir.join("config.toml");
        fs::write(&target, "[ui]\npreset = \"cockpit\"\n").unwrap();

        let changed = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("expected notify event for config.toml");
        assert!(
            changed
                .iter()
                .any(|p| p.file_name().is_some_and(|n| n == "config.toml"))
        );
    }
}
