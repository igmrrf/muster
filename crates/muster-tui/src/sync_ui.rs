//! Sync surfaces in the TUI (SPEC §9.4): the status-bar pill, the single healthy → error
//! toast, and the **Settings → Sync** recovery panel (`,` → Sync).
//!
//! Health comes from SQLite with every snapshot ([`muster_store::SyncRepo::health`]), so the
//! pill and panel reflect writes made by the daemon, another TUI or `muster sync` alike. Panel
//! actions (`r` retry, `R` retry all, `d` discard, `enter` inspect, `1` / `2` keep local /
//! remote on a conflict) go through the DB worker ([`DbRequest::Sync`]) and persist; retries
//! then request an immediate flush from the scheduler owner (daemon or lease-holding TUI).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use muster_store::{OutboxOp, Resolution, Store, SyncConflict, SyncHealth, SyncRepo};
use muster_sync::status::{PillState, ToastTracker, pill_state};

use crate::daemon_link::LinkCmd;
use crate::db::{DbRequest, DbResponse, load_snapshot};
use crate::model::{EffectCmd, Model, ToastLevel};

/// Sync UI state kept on the model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncUiState {
    /// Last persisted health (accounts, open outbox ops, conflicts).
    pub health: SyncHealth,
    /// A sync this TUI requested is in flight (`↻ Syncing`).
    pub running: bool,
    /// One toast per healthy → error transition.
    pub tracker: ToastTracker,
    /// Selected row in the panel list (conflicts first, then outbox ops).
    pub row: usize,
    /// `enter`: show the selected row's details.
    pub inspect: bool,
    /// Last wall-clock second a countdown repaint was requested.
    pub last_second: i64,
}

/// One selectable row of the Sync panel list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelRow<'a> {
    Conflict(&'a SyncConflict),
    Op(&'a OutboxOp),
}

/// Panel action persisted by the DB worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncPanelOp {
    Retry(String),
    RetryAll,
    Discard(String),
    Resolve { id: String, keep_local: bool },
}

impl Model {
    /// Current pill state (hidden when healthy).
    #[must_use]
    pub fn sync_pill(&self) -> PillState {
        pill_state(&self.sync.health, self.now_timestamp(), self.sync.running)
    }

    /// Install fresh health from a snapshot; toasts once on a healthy → error transition.
    pub(crate) fn apply_sync_health(&mut self, health: SyncHealth) {
        self.sync.health = health;
        let rows = self.sync_rows().len();
        self.sync.row = self.sync.row.min(rows.saturating_sub(1));
        if rows == 0 {
            self.sync.inspect = false;
        }
        let pill = self.sync_pill();
        if let Some(msg) = self.sync.tracker.observe(&pill) {
            let level = if matches!(pill, PillState::RateLimited { .. }) {
                ToastLevel::Warn
            } else {
                ToastLevel::Error
            };
            self.push_toast(level, msg, Instant::now());
        }
    }

    /// Keep countdowns live: redraw once per second while a rate-limit window or a retry
    /// countdown is visible (otherwise the idle TUI would not repaint the status bar).
    pub(crate) fn sync_tick(&mut self) {
        let second = self.now_timestamp().as_second();
        let countdown_visible = matches!(self.sync_pill(), PillState::RateLimited { .. })
            || (self.screen == crate::model::Screen::Settings
                && self.home.settings.tab == crate::home::settings::SettingsTab::Sync
                && !self.sync.health.ops.is_empty());
        if countdown_visible && self.sync.last_second != second {
            self.sync.last_second = second;
            self.dirty = true;
        }
    }

    /// Panel rows: open conflicts first, then open outbox ops (oldest first).
    #[must_use]
    pub fn sync_rows(&self) -> Vec<PanelRow<'_>> {
        self.sync
            .health
            .conflicts
            .iter()
            .map(PanelRow::Conflict)
            .chain(self.sync.health.ops.iter().map(PanelRow::Op))
            .collect()
    }

    /// Plain text of one panel row for the Settings `/` search (kind, task, summary / error).
    #[must_use]
    pub fn sync_row_search_text(&self, row: &PanelRow<'_>) -> String {
        let task = |entity_id: &str| {
            muster_core::TaskId::parse(entity_id)
                .ok()
                .and_then(|id| self.task_by_id(id))
                .map_or_else(
                    || entity_id.to_owned(),
                    |t| format!("#{} {}", t.display_id.get(), self.display_text(&t.title)),
                )
        };
        match row {
            PanelRow::Conflict(c) => format!(
                "conflict {} {} {}",
                c.provider,
                task(&c.entity_id),
                c.summary
            ),
            PanelRow::Op(o) => format!(
                "{} {} {} {} {}",
                match o.status {
                    muster_store::OutboxStatus::Failed => "failed",
                    muster_store::OutboxStatus::InFlight => "sending",
                    _ => "pending",
                },
                o.provider,
                o.operation,
                task(&o.entity_id),
                o.last_error.as_deref().unwrap_or("")
            ),
        }
    }

    /// Ask the scheduler owner (daemon or this TUI's in-process scheduler) to sync now.
    pub(crate) fn request_sync(&mut self, full: bool) -> EffectCmd {
        self.sync.running = true;
        self.dirty = true;
        EffectCmd::Daemon(LinkCmd::Sync {
            provider: None,
            full,
        })
    }

    /// A requested sync finished (`Ok(summary)` / `Err(message)`).
    pub(crate) fn sync_done(
        &mut self,
        result: Result<String, String>,
        now: Instant,
    ) -> Vec<EffectCmd> {
        self.sync.running = false;
        self.dirty = true;
        if let Err(err) = result {
            self.push_toast(ToastLevel::Warn, format!("Sync: {err}"), now);
        }
        vec![EffectCmd::Db(DbRequest::CheckDataVersion(
            self.data_version,
        ))]
    }

    /// A panel action was persisted.
    pub(crate) fn sync_panel_applied(
        &mut self,
        message: String,
        flush: bool,
        now: Instant,
    ) -> Vec<EffectCmd> {
        self.push_toast(ToastLevel::Success, message, now);
        if flush {
            vec![self.request_sync(false)]
        } else {
            Vec::new()
        }
    }

    /// Keys of the Sync tab (`None` lets Settings / global bindings run).
    pub(crate) fn sync_panel_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        let rows = self.sync_rows().len();
        let selected = self.sync_rows().get(self.sync.row).copied();
        let op = |op: SyncPanelOp| vec![EffectCmd::Db(DbRequest::Sync(op))];
        let cmds = match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.sync.row = (self.sync.row + 1).min(rows.saturating_sub(1));
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.sync.row = self.sync.row.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Enter => {
                if rows > 0 {
                    self.sync.inspect = !self.sync.inspect;
                }
                Vec::new()
            }
            KeyCode::Esc if self.sync.inspect => {
                self.sync.inspect = false;
                Vec::new()
            }
            KeyCode::Char('R') => op(SyncPanelOp::RetryAll),
            KeyCode::Char('r') => match selected {
                Some(PanelRow::Op(o)) => op(SyncPanelOp::Retry(o.id.clone())),
                Some(PanelRow::Conflict(_)) => {
                    self.push_toast(
                        ToastLevel::Info,
                        "Conflicts need 1 (keep local) or 2 (keep remote)",
                        now,
                    );
                    Vec::new()
                }
                None => {
                    self.push_toast(ToastLevel::Info, "Outbox is empty", now);
                    Vec::new()
                }
            },
            KeyCode::Char('d') => match selected {
                Some(PanelRow::Op(o)) => op(SyncPanelOp::Discard(o.id.clone())),
                _ => Vec::new(),
            },
            KeyCode::Char(c @ ('1' | '2')) => match selected {
                Some(PanelRow::Conflict(cf)) => op(SyncPanelOp::Resolve {
                    id: cf.id.clone(),
                    keep_local: c == '1',
                }),
                _ => Vec::new(),
            },
            _ => return None,
        };
        self.dirty = true;
        Some(cmds)
    }
}

/// DB worker side of [`DbRequest::Sync`].
pub(crate) fn handle_sync_op(store: &mut Store, op: SyncPanelOp) -> anyhow::Result<DbResponse> {
    let now = jiff::Timestamp::now();
    let conn = store.connection();
    let (message, flush) = match op {
        SyncPanelOp::Retry(id) => {
            if SyncRepo::retry_op(conn, &id, now)? {
                ("Retrying outbox op".to_owned(), true)
            } else {
                ("Op is no longer queued".to_owned(), false)
            }
        }
        SyncPanelOp::RetryAll => {
            let n = SyncRepo::retry_all(conn, now)?;
            (format!("Retrying {n} outbox op(s)"), true)
        }
        SyncPanelOp::Discard(id) => {
            if SyncRepo::discard_op(conn, &id)? {
                ("Discarded outbox op".to_owned(), false)
            } else {
                ("Op is no longer queued".to_owned(), false)
            }
        }
        SyncPanelOp::Resolve { id, keep_local } => {
            let resolution = if keep_local {
                Resolution::KeepLocal
            } else {
                Resolution::KeepRemote
            };
            if SyncRepo::resolve_conflict(conn, &id, resolution, now)? {
                if keep_local {
                    ("Kept local change; pushing it again".to_owned(), true)
                } else {
                    ("Kept remote; local change dropped".to_owned(), false)
                }
            } else {
                ("Conflict already resolved".to_owned(), false)
            }
        }
    };
    Ok(DbResponse::SyncPanel {
        snapshot: load_snapshot(store)?,
        message,
        flush,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorCapability;
    use crossterm::event::KeyModifiers;
    use jiff::Timestamp;
    use muster_core::MusterConfig;
    use muster_store::{AccountSettings, AuthState, NewOutboxOp};

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn store_with_ops() -> (Store, Vec<String>) {
        let mut store = Store::open_in_memory().unwrap();
        store.seed_defaults(Timestamp::now()).unwrap();
        let conn = store.connection();
        SyncRepo::upsert_account(
            conn,
            &AccountSettings {
                provider: "fixture".into(),
                account_id: "a".into(),
                label: None,
                enabled: true,
                push_status: true,
                push_worklogs: false,
            },
            Timestamp::now(),
        )
        .unwrap();
        let mut ids = Vec::new();
        for i in 0..2 {
            ids.push(
                SyncRepo::enqueue(
                    conn,
                    &NewOutboxOp {
                        provider: "fixture".into(),
                        account_id: Some("a".into()),
                        entity_type: "task".into(),
                        entity_id: format!("t{i}"),
                        operation: "status".into(),
                        payload: serde_json::json!({"to": "done"}),
                    },
                    Timestamp::now(),
                )
                .unwrap(),
            );
        }
        SyncRepo::mark_failed(conn, &ids[0], "HTTP 404", false, Timestamp::now()).unwrap();
        (store, ids)
    }

    #[test]
    fn panel_actions_persist_against_sqlite() {
        let (mut store, ids) = store_with_ops();
        let resp = handle_sync_op(&mut store, SyncPanelOp::Retry(ids[0].clone())).unwrap();
        let DbResponse::SyncPanel {
            snapshot, flush, ..
        } = resp
        else {
            panic!()
        };
        assert!(flush);
        assert_eq!(snapshot.sync.failed, 0);
        assert_eq!(snapshot.sync.pending, 2);
        handle_sync_op(&mut store, SyncPanelOp::Discard(ids[1].clone())).unwrap();
        assert!(
            SyncRepo::get_op(store.connection(), &ids[1])
                .unwrap()
                .is_none()
        );
        SyncRepo::mark_failed(store.connection(), &ids[0], "x", false, Timestamp::now()).unwrap();
        SyncRepo::set_auth_state(
            store.connection(),
            "fixture",
            "a",
            AuthState::Expired,
            Some("401"),
            Timestamp::now(),
        )
        .unwrap();
        let DbResponse::SyncPanel {
            snapshot, message, ..
        } = handle_sync_op(&mut store, SyncPanelOp::RetryAll).unwrap()
        else {
            panic!()
        };
        assert_eq!(message, "Retrying 1 outbox op(s)");
        assert_eq!(snapshot.sync.accounts[0].auth_state, AuthState::Unknown);
    }

    #[test]
    fn keys_map_to_panel_ops_and_single_toast() {
        let (store, ids) = store_with_ops();
        let health = SyncRepo::health(store.connection()).unwrap();
        let mut m = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        m.apply_sync_health(SyncHealth::default());
        m.toasts.clear();
        m.apply_sync_health(health.clone());
        assert_eq!(m.toasts.len(), 1, "healthy -> error toasts once");
        m.apply_sync_health(health.clone());
        assert_eq!(m.toasts.len(), 1, "staying in error does not toast again");
        let now = Instant::now();
        let one = |cmds: Vec<EffectCmd>| -> SyncPanelOp {
            match cmds.as_slice() {
                [EffectCmd::Db(DbRequest::Sync(op))] => op.clone(),
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(
            one(m.sync_panel_key(key(KeyCode::Char('r')), now).unwrap()),
            SyncPanelOp::Retry(ids[0].clone())
        );
        m.sync_panel_key(key(KeyCode::Char('j')), now);
        assert_eq!(
            one(m.sync_panel_key(key(KeyCode::Char('d')), now).unwrap()),
            SyncPanelOp::Discard(ids[1].clone())
        );
        assert_eq!(
            one(m.sync_panel_key(key(KeyCode::Char('R')), now).unwrap()),
            SyncPanelOp::RetryAll
        );
        m.sync_panel_key(key(KeyCode::Enter), now);
        assert!(m.sync.inspect);
        assert!(m.sync_panel_key(key(KeyCode::Char('x')), now).is_none());
        let cmds = m.sync_panel_applied("ok".into(), true, now);
        assert!(matches!(
            cmds.as_slice(),
            [EffectCmd::Daemon(LinkCmd::Sync {
                provider: None,
                full: false
            })]
        ));
        assert!(m.sync.running);
        assert_eq!(m.sync_pill(), PillState::Errors(1));
    }

    #[test]
    fn rate_limit_countdown_repaints_each_second() {
        let mut m = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let now = Timestamp::now();
        let mut health = SyncHealth::default();
        let (store, _) = store_with_ops();
        let mut acct = SyncRepo::list_accounts(store.connection())
            .unwrap()
            .remove(0);
        acct.rate_limited_until = Some(
            now.checked_add(jiff::SignedDuration::from_secs(60))
                .unwrap(),
        );
        health.accounts = vec![acct];
        m.apply_sync_health(health);
        m.dirty = false;
        m.sync_tick();
        assert!(m.dirty, "rate-limited pill repaints");
        // Same second again: no extra repaint.
        m.dirty = false;
        let second = m.sync.last_second;
        m.sync_tick();
        if m.now_timestamp().as_second() == second {
            assert!(!m.dirty);
        }
    }
}
