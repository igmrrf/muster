//! Hand edits to `config.toml` `[workspaces.<slug>]` privacy keys made while the TUI is open
//! (SPEC §5.3, §10.2).
//!
//! The TUI applies the file's `kind` / `ai` / `ai_provider` keys at start. While it runs, the
//! user may edit the file by hand. [`Model::workspace_config_check`] notices that by the file's
//! modification time and length, compares the file with the loaded workspace list
//! ([`muster_core::plan_workspace_config`]), and, when they differ, has the DB worker apply the
//! file ([`WorkspaceOp::ApplyConfig`]). It runs:
//!
//! - every 2 s with the database poll, so Settings shows a hand edit within a moment;
//! - before a Settings → Workspaces write, which is refused while the file is being applied (or
//!   does not load), so the mirror never writes the stale database value over the hand edit;
//! - before an interactive AI request is sent, which is refused the same way. A request
//!   prepared before the workspace list changed is refused too ([`WorkspaceConfigWatch::generation`]).
//!
//! A file that does not load blocks both until it loads again: its intended privacy keys are
//! unknown, so neither the old values nor a guess are used.

use std::path::Path;
use std::time::{Instant, SystemTime};

use crate::db::DbRequest;
use crate::home::workspace_db::WorkspaceOp;
use crate::model::{EffectCmd, Model, ToastLevel};

/// Modification time and length of `config.toml` (`None`: no such file).
pub type ConfigStamp = Option<(Option<SystemTime>, u64)>;

/// Current [`ConfigStamp`] of `path`.
#[must_use]
pub fn config_stamp(path: &Path) -> ConfigStamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.modified().ok(), m.len()))
}

/// What the TUI knows about `config.toml`'s workspace privacy keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceConfigWatch {
    /// Stamp of the file when it was last compared with the workspace list (`None`: never).
    pub seen: Option<ConfigStamp>,
    /// An [`WorkspaceOp::ApplyConfig`] is with the DB worker.
    pub applying: bool,
    /// The file changed into one that does not load (the load error).
    pub invalid: Option<String>,
    /// Warnings already shown, so each one is toasted once.
    pub shown: Vec<String>,
    /// Bumped whenever a snapshot changes the workspace list: an AI request prepared under an
    /// older list is not sent.
    pub generation: u64,
}

/// Result of [`Model::workspace_config_check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceConfigState {
    /// The loaded workspace list already matches the file.
    Current,
    /// The file differs and is being applied: wait for the next snapshot.
    Applying,
    /// The file does not load (the error).
    Invalid(String),
}

impl Model {
    /// Compare `config.toml`'s `[workspaces.*]` privacy keys with the loaded workspace list if
    /// the file changed since the last check, and start applying it when they differ. Returns
    /// the state and the DB request to send.
    pub(crate) fn workspace_config_check(
        &mut self,
        now: Instant,
    ) -> (WorkspaceConfigState, Vec<EffectCmd>) {
        let Some(path) = self.home.paths.config_file.clone() else {
            return (WorkspaceConfigState::Current, Vec::new());
        };
        let watch = &mut self.home.settings.config_watch;
        if watch.applying {
            return (WorkspaceConfigState::Applying, Vec::new());
        }
        let stamp = config_stamp(&path);
        if watch.seen == Some(stamp) {
            let state = watch
                .invalid
                .clone()
                .map_or(WorkspaceConfigState::Current, WorkspaceConfigState::Invalid);
            return (state, Vec::new());
        }
        watch.seen = Some(stamp);
        let config = match muster_daemon::config::load_config(&path) {
            Ok(c) => c,
            Err(err) => {
                let msg = err.to_string();
                watch.invalid = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Warn,
                    "config.toml does not load: AI sends and workspace edits wait until it does"
                        .to_owned(),
                    now,
                );
                return (WorkspaceConfigState::Invalid(msg), Vec::new());
            }
        };
        watch.invalid = None;
        let plan = muster_core::plan_workspace_config(&config.workspaces, &self.workspaces);
        self.toast_workspace_config_warnings(plan.warnings, now);
        if plan.updates.is_empty() {
            return (WorkspaceConfigState::Current, Vec::new());
        }
        self.home.settings.config_watch.applying = true;
        (
            WorkspaceConfigState::Applying,
            vec![EffectCmd::Db(DbRequest::Workspace(
                WorkspaceOp::ApplyConfig(Box::new(config.workspaces)),
            ))],
        )
    }

    /// Toast the reconcile warnings not shown yet (each once per session).
    pub(crate) fn toast_workspace_config_warnings(&mut self, warnings: Vec<String>, now: Instant) {
        for w in warnings {
            if !self.home.settings.config_watch.shown.contains(&w) {
                self.home.settings.config_watch.shown.push(w.clone());
                self.push_toast(ToastLevel::Warn, w, now);
            }
        }
    }

    /// The DB worker applied a hand-edited `config.toml` ([`WorkspaceOp::ApplyConfig`]).
    pub(crate) fn workspace_config_applied(
        &mut self,
        updated: &[String],
        warnings: Vec<String>,
        now: Instant,
    ) {
        self.home.settings.config_watch.applying = false;
        self.toast_workspace_config_warnings(warnings, now);
        if !updated.is_empty() {
            self.push_toast(
                ToastLevel::Info,
                format!("Applied config.toml edits: {}", updated.join(", ")),
                now,
            );
        }
        self.dirty = true;
    }

    /// The DB worker failed while applying the file: check it again on the next poll.
    pub(crate) fn workspace_config_failed(&mut self) {
        let watch = &mut self.home.settings.config_watch;
        if watch.applying {
            watch.applying = false;
            watch.seen = None;
        }
    }

    /// Run a write of Muster's own to `config.toml` (`write`). When the file was unchanged since
    /// the last check before the write, the written file counts as checked, so Muster's own
    /// write does not look like a hand edit; an unseen hand edit is still checked afterwards.
    pub(crate) fn write_config_file<T>(&mut self, path: &Path, write: impl FnOnce() -> T) -> T {
        let before = config_stamp(path);
        let out = write();
        let watch = &mut self.home.settings.config_watch;
        if watch.seen == Some(before) && !watch.applying {
            watch.seen = Some(config_stamp(path));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_changes_with_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(config_stamp(&path), None);
        std::fs::write(&path, "a = 1\n").unwrap();
        let one = config_stamp(&path);
        assert!(one.is_some());
        std::fs::write(&path, "a = 12\n").unwrap();
        assert_ne!(config_stamp(&path), one, "length differs");
    }
}
