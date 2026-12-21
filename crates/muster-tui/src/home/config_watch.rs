//! Hand edits to `config.toml` `[workspaces.<slug>]` privacy keys made while the TUI is open
//! (SPEC §5.3, §10.2).
//!
//! The TUI applies the file's `kind` / `ai` / `ai_provider` keys at start. While it runs, the
//! user may edit the file by hand. [`Model::workspace_config_check`] notices that by the file's
//! text, compares the file with the loaded workspace list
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
//!
//! "Changed" means the file's text differs from the text last compared ([`WorkspaceConfigWatch::seen`]),
//! not its modification time, so an edit that keeps the length and lands within the clock's
//! resolution is still seen. Muster's own writes ([`Model::write_config_file`]) compare the text
//! they read against that same record before they write:
//!
//! - a write over text that was compared counts its result as compared, so it does not look
//!   like a hand edit;
//! - a write over a hand edit not compared yet leaves the record alone, so the edit (now merged
//!   into the written file) is still applied on the next check;
//! - the Settings mirror does not write at all over such an edit, nor while a hand edit is being
//!   applied, because it would put the database's older values over it. It waits until the edit
//!   is applied, then writes ([`WorkspaceConfigWatch::mirror_deferred`]).
//!
//! What is left is the time between reading the file and renaming the new file over it
//! (microseconds): a hand edit saved exactly then is replaced, as with any two programs writing
//! one file without a lock.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use muster_core::config::WorkspaceConfig;

use crate::db::DbRequest;
use crate::home::persist;
use crate::home::workspace_db::WorkspaceOp;
use crate::model::{EffectCmd, Model, ToastLevel};

/// Name used for `config.toml` in messages: the full path pushed the cause out of a toast.
pub const CONFIG_LABEL: &str = "config.toml";

/// Text of `config.toml` (`None`: no such file).
pub type ConfigText = Option<String>;

/// Read `config.toml`; a missing file is `Ok(None)`.
///
/// # Errors
/// The file exists but cannot be read (short message naming `config.toml`).
pub fn read_config_text(path: &Path) -> Result<ConfigText, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {CONFIG_LABEL}: {e}")),
    }
}

/// Parse `config.toml` text (missing ⇒ defaults); errors name `config.toml:<line>:<col>`.
///
/// # Errors
/// The text does not parse or validate.
pub fn parse_config_text(text: Option<&str>) -> Result<muster_core::Config, String> {
    match text {
        None => Ok(muster_core::Config::default()),
        Some(t) => muster_core::Config::parse_toml(t, CONFIG_LABEL).map_err(|e| e.to_string()),
    }
}

/// What the TUI knows about `config.toml`'s workspace privacy keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceConfigWatch {
    /// Text of the file when it was last compared with the workspace list (`None`: never, or
    /// to be compared again).
    pub seen: Option<ConfigText>,
    /// An [`WorkspaceOp::ApplyConfig`] is with the DB worker.
    pub applying: bool,
    /// The file changed into one that does not load (the load error).
    pub invalid: Option<String>,
    /// Warnings already shown, so each one is toasted once.
    pub shown: Vec<String>,
    /// Bumped whenever a snapshot changes the workspace list: an AI request prepared under an
    /// older list is not sent.
    pub generation: u64,
    /// A Settings mirror write waits for a hand edit to be applied first; it is written on the
    /// next check that finds the file current.
    pub mirror_deferred: bool,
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

/// Outcome of comparing the file with the loaded workspace list.
enum Compared {
    Current,
    Differs(BTreeMap<String, WorkspaceConfig>),
    Invalid(String),
}

/// Result of [`Model::write_config_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigWrite {
    /// Written (or nothing to change).
    Written,
    /// Not written: the file holds a hand edit that is not applied yet.
    Deferred,
}

impl Model {
    /// Compare `config.toml`'s `[workspaces.*]` privacy keys with the loaded workspace list if
    /// the file changed since the last check, and start applying it when they differ. Returns
    /// the state and the DB request to send. When the file is current, a deferred Settings
    /// mirror write goes out.
    pub(crate) fn workspace_config_check(
        &mut self,
        now: Instant,
    ) -> (WorkspaceConfigState, Vec<EffectCmd>) {
        if self.home.paths.config_file.is_none() {
            return (WorkspaceConfigState::Current, Vec::new());
        }
        if self.home.settings.config_watch.applying {
            return (WorkspaceConfigState::Applying, Vec::new());
        }
        match self.compare_workspace_config(now) {
            Compared::Current => {
                self.retry_deferred_mirror();
                (WorkspaceConfigState::Current, Vec::new())
            }
            Compared::Invalid(msg) => (WorkspaceConfigState::Invalid(msg), Vec::new()),
            Compared::Differs(tables) => {
                self.home.settings.config_watch.applying = true;
                (
                    WorkspaceConfigState::Applying,
                    vec![EffectCmd::Db(DbRequest::Workspace(
                        WorkspaceOp::ApplyConfig(Box::new(tables)),
                    ))],
                )
            }
        }
    }

    /// Read the file and, if its text changed since the last comparison, compare it with the
    /// loaded workspace list (recording the text as compared).
    fn compare_workspace_config(&mut self, now: Instant) -> Compared {
        let Some(path) = self.home.paths.config_file.clone() else {
            return Compared::Current;
        };
        let text = match read_config_text(&path) {
            Ok(t) => t,
            Err(msg) => {
                let watch = &mut self.home.settings.config_watch;
                watch.seen = None;
                if watch.invalid.as_ref() != Some(&msg) {
                    watch.invalid = Some(msg.clone());
                    self.push_toast(
                        ToastLevel::Warn,
                        format!("{msg}: AI sends and workspace edits wait until it can be read"),
                        now,
                    );
                }
                return Compared::Invalid(msg);
            }
        };
        let watch = &mut self.home.settings.config_watch;
        if watch.seen.as_ref() == Some(&text) {
            return watch
                .invalid
                .clone()
                .map_or(Compared::Current, Compared::Invalid);
        }
        let config = match parse_config_text(text.as_deref()) {
            Ok(c) => c,
            Err(msg) => {
                watch.seen = Some(text);
                watch.invalid = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Warn,
                    "config.toml does not load: AI sends and workspace edits wait until it does"
                        .to_owned(),
                    now,
                );
                return Compared::Invalid(msg);
            }
        };
        watch.seen = Some(text);
        watch.invalid = None;
        let plan = muster_core::plan_workspace_config(&config.workspaces, &self.workspaces);
        self.toast_workspace_config_warnings(plan.warnings, now);
        if plan.updates.is_empty() {
            Compared::Current
        } else {
            Compared::Differs(config.workspaces)
        }
    }

    /// After a deferred mirror write: `true` when the unchecked change to the file leaves the
    /// privacy keys of every existing workspace's table as they were when last compared (a comment, a `[ui]` key, ...), so the
    /// mirror can write at once; the new text then counts as compared. A change to a privacy key
    /// is left for the next check to apply first.
    pub(crate) fn workspace_config_settled(&mut self, now: Instant) -> bool {
        let watch = &self.home.settings.config_watch;
        if watch.applying {
            return false;
        }
        let Some(path) = self.home.paths.config_file.clone() else {
            return false;
        };
        let Some(seen) = watch.seen.clone() else {
            // Never compared: compare with the workspace list instead.
            return match self.compare_workspace_config(now) {
                Compared::Current => true,
                Compared::Differs(_) => {
                    // Not applied here (no way to send the request): the next check applies it.
                    self.home.settings.config_watch.seen = None;
                    false
                }
                Compared::Invalid(_) => false,
            };
        };
        let Ok(text) = read_config_text(&path) else {
            return false;
        };
        // Only tables of workspaces that still exist matter: a table of a deleted workspace
        // has nothing to apply, and the mirror removes it (kept verbatim for undo).
        let slugs: Vec<String> = self.workspaces.iter().map(|w| w.slug.clone()).collect();
        let privacy = |t: Option<&str>| {
            parse_config_text(t).ok().map(|c| {
                c.workspaces
                    .into_iter()
                    .filter(|(k, _)| slugs.iter().any(|s| s.eq_ignore_ascii_case(k)))
                    .map(|(k, w)| (k, (w.kind, w.ai, w.ai_provider)))
                    .collect::<BTreeMap<_, _>>()
            })
        };
        match (privacy(seen.as_deref()), privacy(text.as_deref())) {
            (Some(before), Some(after)) if before == after => {
                self.home.settings.config_watch.seen = Some(text);
                true
            }
            _ => false,
        }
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
        if !updated.is_empty() {
            self.push_toast(
                ToastLevel::Info,
                format!("Applied config.toml edits: {}", updated.join(", ")),
                now,
            );
            // Shown after the confirmation (the newest toast is the one on screen), so a
            // warning about the applied file, such as duplicate tables, is not hidden by it.
            self.home
                .settings
                .config_watch
                .shown
                .retain(|w| !warnings.contains(w));
        }
        self.toast_workspace_config_warnings(warnings, now);
        self.retry_deferred_mirror();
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

    /// Run a write of Muster's own to `config.toml`: `edit` turns the text on disk into the new
    /// text. The text is compared with the last compared text before the edit, in the same read:
    ///
    /// - equal: the written text counts as compared, so Muster's own write is not a hand edit;
    /// - different (a hand edit not compared yet, or one being applied): the record is left
    ///   alone so the edit is still applied, and with `defer_unseen` nothing is written
    ///   ([`ConfigWrite::Deferred`]).
    ///
    /// # Errors
    /// The file cannot be read or written, or `edit` fails.
    pub(crate) fn write_config_file(
        &mut self,
        path: &Path,
        defer_unseen: bool,
        edit: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<ConfigWrite, String> {
        let watch = &self.home.settings.config_watch;
        // While a hand edit is being applied the database is behind the file.
        let seen = if watch.applying {
            None
        } else {
            watch.seen.clone()
        };
        let mut deferred = false;
        let mut compared = None;
        let out = persist::update_file(path, |text| {
            let current = seen
                .as_ref()
                .is_some_and(|s| s.as_deref().unwrap_or("") == text);
            if !current && defer_unseen {
                deferred = true;
                return Err(String::new());
            }
            let next = edit(text)?;
            if current && next != text {
                compared = Some(next.clone());
            }
            Ok(next)
        });
        if deferred {
            return Ok(ConfigWrite::Deferred);
        }
        out?;
        if let Some(next) = compared {
            self.home.settings.config_watch.seen = Some(Some(next));
        }
        Ok(ConfigWrite::Written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorCapability;
    use muster_core::{MusterConfig, Workspace, WorkspaceKind};

    #[test]
    fn read_and_parse_name_config_toml_not_the_full_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(read_config_text(&path), Ok(None));
        std::fs::write(&path, "[workspaces.acme]\nai = \"no\"\n").unwrap();
        let text = read_config_text(&path).unwrap();
        let err = parse_config_text(text.as_deref()).unwrap_err();
        assert!(err.starts_with("config.toml:2:"), "{err}");
        assert!(!err.contains(&*dir.path().to_string_lossy()), "{err}");
        assert!(parse_config_text(None).is_ok());
    }

    const T0: &str = "[workspaces.acme]\nkind = \"company\"\nai = true \n";

    /// A model with one workspace (`acme`, company, AI on) and `config.toml` holding `T0`,
    /// already compared once (as at TUI start).
    fn setup(dir: &Path) -> (Model, std::path::PathBuf) {
        let path = dir.join("config.toml");
        std::fs::write(&path, T0).unwrap();
        let mut m = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        m.home.paths.config_file = Some(path.clone());
        let mut acme = Workspace::new(
            "Acme",
            "acme",
            WorkspaceKind::Company,
            None,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        acme.ai_enabled = Some(true);
        m.workspaces = vec![acme];
        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Current);
        assert!(cmds.is_empty());
        (m, path)
    }

    fn applied_tables(cmds: &[EffectCmd]) -> BTreeMap<String, WorkspaceConfig> {
        match cmds {
            [EffectCmd::Db(DbRequest::Workspace(WorkspaceOp::ApplyConfig(t)))] => (**t).clone(),
            other => panic!("expected ApplyConfig, got {other:?}"),
        }
    }

    /// What the DB worker does for an `ApplyConfig`: the list with the file's privacy keys.
    fn apply(m: &mut Model, tables: &BTreeMap<String, WorkspaceConfig>) {
        let plan = muster_core::plan_workspace_config(tables, &m.workspaces);
        let mut next = m.workspaces.clone();
        for row in plan.updates {
            if let Some(slot) = next.iter_mut().find(|w| w.id == row.id) {
                *slot = row;
            }
        }
        let previous = std::mem::replace(&mut m.workspaces, next);
        m.after_workspaces_reload(&previous);
        m.workspace_config_applied(&["acme".to_owned()], Vec::new(), Instant::now());
    }

    fn set_mtime(path: &Path, to: std::time::SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(to)
            .unwrap();
    }

    /// R2-3 (a): a hand edit saved just before one of Muster's own writes is merged into that
    /// write, and still applied afterwards. The edit keeps the file's length and modification
    /// time, so a check by size and time (the old one) would have marked it as seen.
    #[test]
    fn hand_edit_under_muster_write_is_still_applied() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, path) = setup(dir.path());
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let edited = T0.replace("ai = true ", "ai = false");
        assert_eq!(edited.len(), T0.len());
        std::fs::write(&path, &edited).unwrap();
        set_mtime(&path, mtime);

        // Muster's own write (a Settings appearance toggle) lands over the unchecked edit.
        let out = m.write_config_file(&path, false, |text| {
            persist::set_config_value(text, &["ui", "animations"], toml_edit::Value::from(false))
        });
        assert_eq!(out, Ok(ConfigWrite::Written));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("ai = false") && text.contains("animations = false"),
            "{text}"
        );

        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Applying);
        assert_eq!(applied_tables(&cmds)["acme"].ai, Some(false));
    }

    /// Muster's own write over text it already compared is not taken for a hand edit.
    #[test]
    fn own_write_over_compared_text_is_not_a_hand_edit() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, path) = setup(dir.path());
        let out = m.write_config_file(&path, true, |text| {
            persist::set_config_value(text, &["ui", "animations"], toml_edit::Value::from(false))
        });
        assert_eq!(out, Ok(ConfigWrite::Written));
        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Current);
        assert!(cmds.is_empty());
    }

    /// R2-3 (b): a second hand edit to the same table, saved while the first is applied, is
    /// not overwritten by the mirror of the first; it is applied next, then mirrored.
    #[test]
    fn second_edit_during_apply_is_not_overwritten_by_the_mirror() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, path) = setup(dir.path());
        let t1 = T0.replace("ai = true ", "ai = false");
        std::fs::write(&path, &t1).unwrap();
        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Applying);
        let tables = applied_tables(&cmds);

        // Second edit (a mirrored key) saved while the DB worker applies the first.
        let t2 = t1.replace("kind = \"company\"", "kind = \"client\"");
        std::fs::write(&path, &t2).unwrap();
        apply(&mut m, &tables);
        assert_eq!(m.workspaces[0].ai_enabled, Some(false));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            t2,
            "the mirror did not write the older kind over the second edit"
        );
        assert!(m.home.settings.config_watch.mirror_deferred);

        // The next check applies the second edit, and the mirror then writes the result.
        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Applying);
        let tables = applied_tables(&cmds);
        assert_eq!(tables["acme"].kind.as_deref(), Some("client"));
        apply(&mut m, &tables);
        assert_eq!(m.workspaces[0].kind, WorkspaceKind::Client);
        assert!(!m.home.settings.config_watch.mirror_deferred);
        let cfg =
            muster_core::Config::parse_toml(&std::fs::read_to_string(&path).unwrap(), "c").unwrap();
        assert_eq!(cfg.workspaces["acme"].kind.as_deref(), Some("client"));
        assert_eq!(cfg.workspaces["acme"].ai, Some(false));
        let (state, _) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Current);
    }

    /// A mirror held back by an unchecked edit that changes no privacy key is written at once.
    #[test]
    fn mirror_over_an_unrelated_hand_edit_is_written_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, path) = setup(dir.path());
        std::fs::write(&path, format!("# my note\n{T0}")).unwrap();
        let mut next = m.workspaces.clone();
        next[0].kind = WorkspaceKind::Product;
        let previous = std::mem::replace(&mut m.workspaces, next);
        m.after_workspaces_reload(&previous);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# my note\n"), "{text}");
        assert!(text.contains("kind = \"product\""), "{text}");
        assert!(!m.home.settings.config_watch.mirror_deferred);
        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Current);
        assert!(cmds.is_empty());
    }

    /// R2-1 in the TUI: case-variant duplicate tables keep AI off, and the warning is the toast
    /// on screen after the file is applied (not hidden by the "Applied" confirmation).
    #[test]
    fn duplicate_tables_keep_ai_off_and_the_warning_stays_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, path) = setup(dir.path());
        std::fs::write(
            &path,
            "[workspaces.Acme]\nkind = \"company\"\nai = false\n\n\
             [workspaces.ACME]\nkind = \"company\"\nai = true\n",
        )
        .unwrap();
        let (state, cmds) = m.workspace_config_check(Instant::now());
        assert_eq!(state, WorkspaceConfigState::Applying);
        let tables = applied_tables(&cmds);
        let plan = muster_core::plan_workspace_config(&tables, &m.workspaces);
        let warnings = plan.warnings.clone();
        let mut next = m.workspaces.clone();
        next[0] = plan.updates[0].clone();
        let previous = std::mem::replace(&mut m.workspaces, next);
        m.after_workspaces_reload(&previous);
        m.workspace_config_applied(&["acme".to_owned()], warnings, Instant::now());
        assert_eq!(m.workspaces[0].ai_enabled, Some(false));
        let last = &m.toasts.last().unwrap().message;
        assert!(
            last.contains("2 tables for workspace acme, AI kept off"),
            "{last}"
        );
        // The mirror wrote into [workspaces.ACME], the table the reconcile reads first.
        let cfg =
            muster_core::Config::parse_toml(&std::fs::read_to_string(&path).unwrap(), "c").unwrap();
        assert_eq!(cfg.workspaces["ACME"].ai, Some(false));
    }
}
