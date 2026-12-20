//! Calendar sync persistence (SPEC §8.2; ticket 17): mirrored Google / ICS calendars and their
//! events, the workspace -> account binding, and the 0..1 task time-block links.
//!
//! The sync engine writes calendars, events, links and bindings directly (operational mirror
//! state, outside the undo history). User writes reach this module through two hooks:
//!
//! - [`on_task_written`] (called by `TasksRepo::create` / `update`): a task time block that is
//!   created, moved, resized, renamed, completed, reopened, unscheduled, trashed, restored,
//!   cancelled or moved to another workspace queues one `upsert_time_block` push for the bound
//!   account (an already pending push is touched instead, restarting the debounce, so rapid
//!   nudges coalesce into one request). Moving a scheduled task to a workspace on another
//!   account also queues a `delete_time_block` for the old event (future blocks only).
//! - [`guard_event_edit`] / [`on_event_written`] (called by `EventsRepo`): edits of read-only
//!   events (ICS, read-only calendars, invites the user does not organise) are refused; edits
//!   of the user's own Google events queue an `upsert_event` / `delete_event` push.

use std::collections::HashSet;

use jiff::Timestamp;
use muster_core::{
    AuditActor, DomainError, Event, EventAttendee, EventId, EventStatus, EventTransparency, Task,
    TaskId, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::StoreError;
use crate::repo::plan_blocks::OUTBOX_OP_TIME_BLOCK;
use crate::repo::sync::{NewOutboxOp, SyncRepo};
use crate::repo::{BatchTx, ts_from_sql, ts_to_sql};

/// Provider id of Google Calendar.
pub const PROVIDER_GOOGLE: &str = "google";
/// Provider id of read-only ICS URL subscriptions.
pub const PROVIDER_ICS: &str = "ics";
/// Outbox operation: delete a task's time-block event on an account the task left.
pub const OP_DELETE_TIME_BLOCK: &str = "delete_time_block";
/// Outbox operation: create / update a plain (non-task) event the user organises.
pub const OP_UPSERT_EVENT: &str = "upsert_event";
/// Outbox operation: delete a plain event the user organises.
pub const OP_DELETE_EVENT: &str = "delete_event";

/// One mirrored calendar (`calendars` row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarRow {
    /// Local id (`google:<account>:<remote id>` / `ics:<account>`).
    pub id: String,
    pub workspace_id: WorkspaceId,
    pub provider: String,
    pub account_id: Option<String>,
    /// Remote calendar id (Google) or subscription id (ICS).
    pub external_id: String,
    pub name: String,
    pub color: Option<String>,
    pub is_primary: bool,
    pub read_only: bool,
    pub enabled: bool,
    pub visible: bool,
    pub blocks_planner: bool,
    /// Google `accessRole` (`owner`, `writer`, `reader`, `freeBusyReader`).
    pub access_role: Option<String>,
    pub sync_token: Option<String>,
}

/// Workspace -> account binding (`calendar_bindings` row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarBinding {
    pub workspace_id: WorkspaceId,
    pub provider: String,
    pub account_id: String,
    /// Resolved local calendar id (`None` until the account's first pull).
    pub calendar_id: Option<String>,
    /// `muster`, `primary` or a remote calendar id.
    pub target: String,
}

/// A task's time-block event (`calendar_task_blocks` row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBlockLink {
    pub task_id: TaskId,
    pub provider: String,
    pub account_id: String,
    pub calendar_id: String,
    pub external_calendar_id: String,
    pub event_id: String,
    pub etag: Option<String>,
    pub start: Timestamp,
    pub end: Timestamp,
    pub summary: String,
}

/// A remote event as mirrored into `events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEvent {
    pub calendar_id: String,
    pub workspace_id: WorkspaceId,
    pub provider_id: String,
    pub etag: Option<String>,
    pub title: String,
    pub start: Timestamp,
    pub end: Timestamp,
    pub all_day: bool,
    pub location: Option<String>,
    pub meet_url: Option<String>,
    pub attendees: Vec<EventAttendee>,
    pub status: EventStatus,
    pub transparency: EventTransparency,
    pub organizer_self: bool,
    pub visible: bool,
    pub blocks_planner: bool,
}

/// What a plain-event push needs to know about the event's calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventSyncMeta {
    pub calendar_id: String,
    pub provider: Option<String>,
    pub account_id: Option<String>,
    pub external_calendar_id: Option<String>,
    pub calendar_read_only: bool,
    pub organizer_self: bool,
}

const CAL_COLS: &str = "id, workspace_id, provider, account_id, external_id, name, color,
    is_primary, read_only, enabled, visible, blocks_planner, access_role, sync_token";

fn map_calendar(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CalendarRow, StoreError>> {
    let ws: String = r.get(1)?;
    let workspace_id = match WorkspaceId::parse(&ws) {
        Ok(w) => w,
        Err(e) => return Ok(Err(e.into())),
    };
    let flag = |i: usize| -> rusqlite::Result<bool> { Ok(r.get::<_, i64>(i)? != 0) };
    Ok(Ok(CalendarRow {
        id: r.get(0)?,
        workspace_id,
        provider: r.get(2)?,
        account_id: r.get(3)?,
        external_id: r.get(4)?,
        name: r.get(5)?,
        color: r.get(6)?,
        is_primary: flag(7)?,
        read_only: flag(8)?,
        enabled: flag(9)?,
        visible: flag(10)?,
        blocks_planner: flag(11)?,
        access_role: r.get(12)?,
        sync_token: r.get(13)?,
    }))
}

const LINK_COLS: &str = "task_id, provider, account_id, calendar_id, external_calendar_id,
    event_id, etag, start_at, end_at, summary";

fn map_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<[Option<String>; 10]> {
    let mut out: [Option<String>; 10] = Default::default();
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = r.get(i)?;
    }
    Ok(out)
}

fn finish_link(raw: [Option<String>; 10]) -> Result<TaskBlockLink, StoreError> {
    let [
        task,
        provider,
        account,
        cal,
        ext,
        event,
        etag,
        start,
        end,
        summary,
    ] = raw;
    Ok(TaskBlockLink {
        task_id: TaskId::parse(task.as_deref().unwrap_or_default())?,
        provider: provider.unwrap_or_default(),
        account_id: account.unwrap_or_default(),
        calendar_id: cal.unwrap_or_default(),
        external_calendar_id: ext.unwrap_or_default(),
        event_id: event.unwrap_or_default(),
        etag,
        start: ts_from_sql(
            start.as_deref().unwrap_or_default(),
            "calendar_task_blocks.start_at",
        )?,
        end: ts_from_sql(
            end.as_deref().unwrap_or_default(),
            "calendar_task_blocks.end_at",
        )?,
        summary: summary.unwrap_or_default(),
    })
}

fn status_sql(s: EventStatus) -> &'static str {
    match s {
        EventStatus::Confirmed => "confirmed",
        EventStatus::Tentative => "tentative",
        EventStatus::Cancelled => "cancelled",
    }
}

fn transparency_sql(t: EventTransparency) -> &'static str {
    match t {
        EventTransparency::Opaque => "opaque",
        EventTransparency::Transparent => "transparent",
    }
}

/// Repository for calendar sync mirror state.
pub struct CalendarSyncRepo;

impl CalendarSyncRepo {
    // ---------------------------------------------------------------- calendars

    /// Insert or update a calendar (keeps its stored `sync_token`; a calendar that becomes
    /// enabled again starts from a fresh full sync). Returns `false` when another row of the
    /// same account already mirrors the remote calendar (it is skipped).
    pub fn upsert_calendar(
        conn: &Connection,
        cal: &CalendarRow,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let taken: Option<String> = conn
            .query_row(
                "SELECT id FROM calendars WHERE provider = ?1 AND external_id = ?2 AND id <> ?3
                   AND IFNULL(account_id, '') = IFNULL(?4, '');",
                params![cal.provider, cal.external_id, cal.id, cal.account_id],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Ok(false);
        }
        let was_enabled: Option<i64> = conn
            .query_row(
                "SELECT enabled FROM calendars WHERE id = ?1;",
                params![cal.id],
                |r| r.get(0),
            )
            .optional()?;
        conn.execute(
            "INSERT INTO calendars (id, workspace_id, provider, account_id, external_id, name,
                 color, is_primary, read_only, enabled, visible, blocks_planner, access_role,
                 updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT (id) DO UPDATE SET
                 workspace_id = excluded.workspace_id, account_id = excluded.account_id,
                 name = excluded.name, color = excluded.color,
                 is_primary = excluded.is_primary, read_only = excluded.read_only,
                 enabled = excluded.enabled, visible = excluded.visible,
                 blocks_planner = excluded.blocks_planner, access_role = excluded.access_role,
                 updated_at = excluded.updated_at;",
            params![
                cal.id,
                cal.workspace_id.to_string(),
                cal.provider,
                cal.account_id,
                cal.external_id,
                cal.name,
                cal.color,
                i64::from(cal.is_primary),
                i64::from(cal.read_only),
                i64::from(cal.enabled),
                i64::from(cal.visible),
                i64::from(cal.blocks_planner),
                cal.access_role,
                ts_to_sql(now),
            ],
        )?;
        if was_enabled == Some(0) && cal.enabled {
            Self::set_sync_token(conn, &cal.id, None)?;
        }
        // Flags are copied onto the events so read paths need no join.
        conn.execute(
            "UPDATE events SET visible = ?2, blocks_planner = ?3, workspace_id = ?4
             WHERE calendar_id = ?1
               AND (visible <> ?2 OR blocks_planner <> ?3 OR workspace_id <> ?4);",
            params![
                cal.id,
                i64::from(cal.visible),
                i64::from(cal.blocks_planner),
                cal.workspace_id.to_string()
            ],
        )?;
        Ok(true)
    }

    /// Every mirrored (Google / ICS) calendar, by provider, account and name.
    pub fn list_calendars(conn: &Connection) -> Result<Vec<CalendarRow>, StoreError> {
        let sql = format!(
            "SELECT {CAL_COLS} FROM calendars WHERE provider IN ('google', 'ics')
             ORDER BY provider, account_id, is_primary DESC, name;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_calendar)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Calendars of one account.
    pub fn calendars_for_account(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Vec<CalendarRow>, StoreError> {
        Ok(Self::list_calendars(conn)?
            .into_iter()
            .filter(|c| c.provider == provider && c.account_id.as_deref() == Some(account_id))
            .collect())
    }

    /// One calendar by local id.
    pub fn get_calendar(conn: &Connection, id: &str) -> Result<Option<CalendarRow>, StoreError> {
        let sql = format!("SELECT {CAL_COLS} FROM calendars WHERE id = ?1;");
        conn.query_row(&sql, params![id], map_calendar)
            .optional()?
            .transpose()
    }

    /// Store (or clear) a calendar's incremental `syncToken`.
    pub fn set_sync_token(
        conn: &Connection,
        id: &str,
        token: Option<&str>,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE calendars SET sync_token = ?2 WHERE id = ?1;",
            params![id, token],
        )?;
        Ok(())
    }

    /// Drop every mirrored event of a calendar (disabled calendar, `410 Gone`, ICS refresh).
    pub fn clear_calendar_events(conn: &Connection, id: &str) -> Result<usize, StoreError> {
        Ok(conn.execute("DELETE FROM events WHERE calendar_id = ?1;", params![id])?)
    }

    /// Remove a calendar and its events (no longer listed remotely / account removed).
    pub fn delete_calendar(conn: &Connection, id: &str) -> Result<(), StoreError> {
        Self::clear_calendar_events(conn, id)?;
        conn.execute("DELETE FROM calendars WHERE id = ?1;", params![id])?;
        conn.execute(
            "UPDATE calendar_bindings SET calendar_id = NULL WHERE calendar_id = ?1;",
            params![id],
        )?;
        Ok(())
    }

    /// Delete mirrored calendars of `provider` whose account is not in `keep`.
    pub fn retain_accounts(
        conn: &Connection,
        provider: &str,
        keep: &[String],
    ) -> Result<usize, StoreError> {
        let mut n = 0;
        let cals: Vec<CalendarRow> = Self::list_calendars(conn)?
            .into_iter()
            .filter(|c| {
                c.provider == provider && !c.account_id.as_ref().is_some_and(|a| keep.contains(a))
            })
            .collect();
        for c in cals {
            Self::delete_calendar(conn, &c.id)?;
            n += 1;
        }
        let mut stmt =
            conn.prepare("SELECT DISTINCT account_id FROM calendar_bindings WHERE provider = ?1;")?;
        let bound: Vec<String> = stmt
            .query_map(params![provider], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for a in bound.iter().filter(|a| !keep.contains(a)) {
            conn.execute(
                "DELETE FROM calendar_bindings WHERE provider = ?1 AND account_id = ?2;",
                params![provider, a],
            )?;
        }
        Ok(n)
    }

    // ------------------------------------------------------------------ events

    /// Insert or update a mirrored remote event, keyed by `(calendar_id, provider_id)`.
    pub fn upsert_remote_event(
        conn: &Connection,
        ev: &RemoteEvent,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let attendees = serde_json::to_string(&ev.attendees)?;
        conn.execute(
            "INSERT INTO events (id, workspace_id, calendar_id, provider_id, etag, title,
                 start_at, end_at, all_day, location, meet_url, attendees_json, status,
                 transparency, blocks_planner, linked_task_id, updated_at, visible,
                 organizer_self)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, NULL,
                     ?16, ?17, ?18)
             ON CONFLICT (calendar_id, provider_id) DO UPDATE SET
                 workspace_id = excluded.workspace_id, etag = excluded.etag,
                 title = excluded.title, start_at = excluded.start_at, end_at = excluded.end_at,
                 all_day = excluded.all_day, location = excluded.location,
                 meet_url = excluded.meet_url, attendees_json = excluded.attendees_json,
                 status = excluded.status, transparency = excluded.transparency,
                 blocks_planner = excluded.blocks_planner, updated_at = excluded.updated_at,
                 visible = excluded.visible, organizer_self = excluded.organizer_self;",
            params![
                EventId::new().to_string(),
                ev.workspace_id.to_string(),
                ev.calendar_id,
                ev.provider_id,
                ev.etag,
                ev.title,
                ts_to_sql(ev.start),
                ts_to_sql(ev.end),
                i64::from(ev.all_day),
                ev.location,
                ev.meet_url,
                attendees,
                status_sql(ev.status),
                transparency_sql(ev.transparency),
                i64::from(ev.blocks_planner),
                ts_to_sql(now),
                i64::from(ev.visible),
                i64::from(ev.organizer_self),
            ],
        )?;
        Ok(())
    }

    /// Delete one mirrored event (remote delete / cancelled).
    pub fn delete_remote_event(
        conn: &Connection,
        calendar_id: &str,
        provider_id: &str,
    ) -> Result<bool, StoreError> {
        Ok(conn.execute(
            "DELETE FROM events WHERE calendar_id = ?1 AND provider_id = ?2;",
            params![calendar_id, provider_id],
        )? > 0)
    }

    /// Remote ids of a calendar's mirrored events (full-resync sweep).
    pub fn remote_ids(conn: &Connection, calendar_id: &str) -> Result<HashSet<String>, StoreError> {
        let mut stmt = conn.prepare("SELECT provider_id FROM events WHERE calendar_id = ?1;")?;
        let rows = stmt.query_map(params![calendar_id], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Local event id and etag of a mirrored event.
    pub fn find_event(
        conn: &Connection,
        calendar_id: &str,
        provider_id: &str,
    ) -> Result<Option<(EventId, Option<String>)>, StoreError> {
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT id, etag FROM events WHERE calendar_id = ?1 AND provider_id = ?2;",
                params![calendar_id, provider_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(id, etag)| Ok((EventId::parse(&id)?, etag)))
            .transpose()
    }

    /// Record the remote id / etag a plain-event push received.
    pub fn set_event_remote(
        conn: &Connection,
        id: EventId,
        provider_id: &str,
        etag: Option<&str>,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE events SET provider_id = ?2, etag = ?3 WHERE id = ?1;",
            params![id.to_string(), provider_id, etag],
        )?;
        Ok(())
    }

    /// Ids of events the user cannot move, resize or delete (the rule of `guard_event_edit`):
    /// ICS subscriptions, read-only calendars, and invites the user does not organise. The TUI
    /// hides the move / resize hints for them (ticket 28 P-67).
    pub fn read_only_event_ids(conn: &Connection) -> Result<HashSet<EventId>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT e.id FROM events e LEFT JOIN calendars c ON c.id = e.calendar_id
             WHERE c.provider = '{PROVIDER_ICS}' OR IFNULL(c.read_only, 0) = 1
                OR e.organizer_self = 0;"
        ))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = std::collections::HashSet::new();
        for id in rows {
            if let Ok(id) = EventId::parse(&id?) {
                out.insert(id);
            }
        }
        Ok(out)
    }

    /// Sync metadata of an event (its calendar, account, read-only and organizer flags).
    pub fn event_meta(conn: &Connection, id: EventId) -> Result<Option<EventSyncMeta>, StoreError> {
        Ok(conn
            .query_row(
                "SELECT e.calendar_id, c.provider, c.account_id, c.external_id,
                        IFNULL(c.read_only, 0), e.organizer_self
                 FROM events e LEFT JOIN calendars c ON c.id = e.calendar_id
                 WHERE e.id = ?1;",
                params![id.to_string()],
                |r| {
                    Ok(EventSyncMeta {
                        calendar_id: r.get(0)?,
                        provider: r.get(1)?,
                        account_id: r.get(2)?,
                        external_calendar_id: r.get(3)?,
                        calendar_read_only: r.get::<_, i64>(4)? != 0,
                        organizer_self: r.get::<_, i64>(5)? != 0,
                    })
                },
            )
            .optional()?)
    }

    // ---------------------------------------------------------------- bindings

    /// Replace the bindings of one account: `(workspace, target, resolved calendar)`. A
    /// workspace already bound to another account keeps that binding.
    pub fn replace_bindings(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        rows: &[(WorkspaceId, String, Option<String>)],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "DELETE FROM calendar_bindings WHERE provider = ?1 AND account_id = ?2;",
            params![provider, account_id],
        )?;
        for (ws, target, cal) in rows {
            conn.execute(
                "INSERT OR IGNORE INTO calendar_bindings
                     (workspace_id, provider, account_id, calendar_id, target, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
                params![
                    ws.to_string(),
                    provider,
                    account_id,
                    cal,
                    target,
                    ts_to_sql(now)
                ],
            )?;
        }
        Ok(())
    }

    /// Bindings of one account.
    pub fn bindings_for_account(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Vec<CalendarBinding>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT workspace_id, provider, account_id, calendar_id, target
             FROM calendar_bindings WHERE provider = ?1 AND account_id = ?2
             ORDER BY workspace_id;",
        )?;
        let rows = stmt.query_map(params![provider, account_id], binding_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Binding of `workspace_id`, inherited from its parent when it has none of its own.
    pub fn binding_for_workspace(
        conn: &Connection,
        workspace_id: WorkspaceId,
    ) -> Result<Option<CalendarBinding>, StoreError> {
        conn.query_row(
            "SELECT b.workspace_id, b.provider, b.account_id, b.calendar_id, b.target
             FROM calendar_bindings b
             WHERE b.workspace_id = ?1
                OR b.workspace_id = (SELECT parent_id FROM workspaces WHERE id = ?1)
             ORDER BY (b.workspace_id = ?1) DESC LIMIT 1;",
            params![workspace_id.to_string()],
            binding_row,
        )
        .optional()?
        .transpose()
    }

    // ------------------------------------------------------------------- links

    /// The time-block link of a task.
    pub fn link_for_task(
        conn: &Connection,
        task_id: TaskId,
    ) -> Result<Option<TaskBlockLink>, StoreError> {
        let sql = format!("SELECT {LINK_COLS} FROM calendar_task_blocks WHERE task_id = ?1;");
        conn.query_row(&sql, params![task_id.to_string()], map_link)
            .optional()?
            .map(finish_link)
            .transpose()
    }

    /// The time-block link of a remote event.
    pub fn link_by_event(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        event_id: &str,
    ) -> Result<Option<TaskBlockLink>, StoreError> {
        let sql = format!(
            "SELECT {LINK_COLS} FROM calendar_task_blocks
             WHERE provider = ?1 AND account_id = ?2 AND event_id = ?3;"
        );
        conn.query_row(&sql, params![provider, account_id, event_id], map_link)
            .optional()?
            .map(finish_link)
            .transpose()
    }

    /// Links of one account.
    pub fn links_for_account(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Vec<TaskBlockLink>, StoreError> {
        let sql = format!(
            "SELECT {LINK_COLS} FROM calendar_task_blocks
             WHERE provider = ?1 AND account_id = ?2 ORDER BY start_at;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![provider, account_id], map_link)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(finish_link(r?)?);
        }
        Ok(out)
    }

    /// Live, scheduled tasks with no time-block link whose block ends after `now`, in a
    /// workspace bound (directly or through its parent) to `provider`/`account_id`. These are
    /// blocks the write hook never queued because the binding did not exist yet (created
    /// before the account's first sync). Past blocks are history and are not returned.
    pub fn unlinked_blocks_for_account(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        now: Timestamp,
    ) -> Result<Vec<TaskId>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT t.id, t.workspace_id FROM tasks t
             WHERE t.deleted_at IS NULL AND t.start_at IS NOT NULL AND t.end_at IS NOT NULL
               AND t.end_at > ?1
               AND NOT EXISTS (SELECT 1 FROM calendar_task_blocks l WHERE l.task_id = t.id)
             ORDER BY t.start_at, t.id;",
        )?;
        let rows = stmt.query_map(params![ts_to_sql(now)], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (task, ws) = r?;
            let bound = Self::binding_for_workspace(conn, WorkspaceId::parse(&ws)?)?
                .is_some_and(|b| b.provider == provider && b.account_id == account_id);
            if bound {
                out.push(TaskId::parse(&task)?);
            }
        }
        Ok(out)
    }

    /// Insert or replace a task's link.
    pub fn upsert_link(
        conn: &Connection,
        link: &TaskBlockLink,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "DELETE FROM calendar_task_blocks
             WHERE provider = ?1 AND account_id = ?2 AND event_id = ?3 AND task_id <> ?4;",
            params![
                link.provider,
                link.account_id,
                link.event_id,
                link.task_id.to_string()
            ],
        )?;
        conn.execute(
            "INSERT INTO calendar_task_blocks (task_id, provider, account_id, calendar_id,
                 external_calendar_id, event_id, etag, start_at, end_at, summary, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (task_id) DO UPDATE SET
                 provider = excluded.provider, account_id = excluded.account_id,
                 calendar_id = excluded.calendar_id,
                 external_calendar_id = excluded.external_calendar_id,
                 event_id = excluded.event_id, etag = excluded.etag,
                 start_at = excluded.start_at, end_at = excluded.end_at,
                 summary = excluded.summary, updated_at = excluded.updated_at;",
            params![
                link.task_id.to_string(),
                link.provider,
                link.account_id,
                link.calendar_id,
                link.external_calendar_id,
                link.event_id,
                link.etag,
                ts_to_sql(link.start),
                ts_to_sql(link.end),
                link.summary,
                ts_to_sql(now),
            ],
        )?;
        Ok(())
    }

    /// Remove a task's link only when it still points at `account_id`'s `event_id` (event ids
    /// are unique per account, not globally).
    pub fn delete_link_for(
        conn: &Connection,
        task_id: TaskId,
        account_id: &str,
        event_id: &str,
    ) -> Result<bool, StoreError> {
        Ok(conn.execute(
            "DELETE FROM calendar_task_blocks
             WHERE task_id = ?1 AND account_id = ?2 AND event_id = ?3;",
            params![task_id.to_string(), account_id, event_id],
        )? > 0)
    }

    /// Remove a task's link (only when it still points at `event_id`, if given).
    pub fn delete_link(
        conn: &Connection,
        task_id: TaskId,
        event_id: Option<&str>,
    ) -> Result<bool, StoreError> {
        Ok(conn.execute(
            "DELETE FROM calendar_task_blocks WHERE task_id = ?1 AND (?2 IS NULL OR event_id = ?2);",
            params![task_id.to_string(), event_id],
        )? > 0)
    }

    // ------------------------------------------------------------------ outbox

    /// Pending or in-flight op of `operation` for `entity_id` (pull-side conflict detection).
    pub fn open_op_for(
        conn: &Connection,
        provider: &str,
        entity_id: &str,
        operation: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(conn
            .query_row(
                "SELECT id FROM sync_outbox
                 WHERE provider = ?1 AND entity_id = ?2 AND operation = ?3
                   AND status IN ('pending', 'in_flight')
                 ORDER BY created_at DESC LIMIT 1;",
                params![provider, entity_id, operation],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Whether `entity_id` has a failed (or conflicted) `operation` op awaiting the user.
    pub fn has_failed_op(
        conn: &Connection,
        provider: &str,
        entity_id: &str,
        operation: &str,
    ) -> Result<bool, StoreError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_outbox
             WHERE provider = ?1 AND entity_id = ?2 AND operation = ?3 AND status = 'failed';",
            params![provider, entity_id, operation],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Queue `operation` for `entity_id` outside the undo history unless one is already
    /// pending, in which case it is touched (debounce restarts). Returns whether a row was added.
    pub fn enqueue_or_touch(
        conn: &Connection,
        op: &NewOutboxOp,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        if touch_pending(conn, op, now)? {
            return Ok(false);
        }
        SyncRepo::enqueue(conn, op, now)?;
        Ok(true)
    }

    /// Assign `account_id` to `provider` outbox rows queued without one (ticket 21's planner
    /// rows): rows whose task workspace binds to this account, or every row when
    /// `default_account` is set (the provider's first account).
    pub fn backfill_null_accounts(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        default_account: bool,
    ) -> Result<usize, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT o.id, t.workspace_id FROM sync_outbox o
             LEFT JOIN tasks t ON t.id = o.entity_id
             WHERE o.provider = ?1 AND o.account_id IS NULL AND o.status = 'pending';",
        )?;
        let rows: Vec<(String, Option<String>)> = stmt
            .query_map(params![provider], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut n = 0;
        for (id, ws) in rows {
            let bound = match ws.as_deref().map(WorkspaceId::parse).transpose()? {
                Some(ws) => Self::binding_for_workspace(conn, ws)?
                    .map(|b| b.provider == provider && b.account_id == account_id),
                None => None,
            };
            let take = match bound {
                Some(mine) => mine,
                None => default_account,
            };
            if take {
                n += conn.execute(
                    "UPDATE sync_outbox SET account_id = ?2 WHERE id = ?1;",
                    params![id, account_id],
                )?;
            }
        }
        Ok(n)
    }
}

fn binding_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CalendarBinding, StoreError>> {
    let ws: String = r.get(0)?;
    let provider: String = r.get(1)?;
    let account_id: String = r.get(2)?;
    let calendar_id: Option<String> = r.get(3)?;
    let target: String = r.get(4)?;
    Ok(WorkspaceId::parse(&ws)
        .map(|workspace_id| CalendarBinding {
            workspace_id,
            provider,
            account_id,
            calendar_id,
            target,
        })
        .map_err(StoreError::from))
}

fn touch_pending(conn: &Connection, op: &NewOutboxOp, now: Timestamp) -> Result<bool, StoreError> {
    Ok(conn.execute(
        "UPDATE sync_outbox SET updated_at = ?5
         WHERE id = (SELECT id FROM sync_outbox
                     WHERE provider = ?1 AND IFNULL(account_id, '') = IFNULL(?2, '')
                       AND entity_id = ?3 AND operation = ?4 AND status = 'pending'
                     ORDER BY created_at DESC LIMIT 1);",
        params![
            op.provider,
            op.account_id,
            op.entity_id,
            op.operation,
            ts_to_sql(now)
        ],
    )? > 0)
}

/// Queue (audited, so undo drops it) or touch a push inside a user batch.
fn enqueue_in_batch(batch: &mut BatchTx<'_>, op: &NewOutboxOp) -> Result<(), StoreError> {
    if touch_pending(batch.tx(), op, batch.now())? {
        return Ok(());
    }
    SyncRepo::enqueue_audited(batch, op)?;
    Ok(())
}

fn block_changed(before: &Task, after: &Task) -> bool {
    before.start_at != after.start_at
        || before.end_at != after.end_at
        || before.title != after.title
        || before.status != after.status
        || before.deleted_at != after.deleted_at
        || before.workspace_id != after.workspace_id
}

/// Hook for `TasksRepo::create` (`before = None`) and `TasksRepo::update`: queue the time-block
/// push for a task in a workspace bound to a calendar account (see the module docs). Writes by
/// the sync engine itself never queue pushes.
pub(crate) fn on_task_written(
    batch: &mut BatchTx<'_>,
    before: Option<&Task>,
    after: &Task,
) -> Result<(), StoreError> {
    if matches!(batch.actor(), AuditActor::Sync { .. }) {
        return Ok(());
    }
    if !before.map_or(after.start_at.is_some(), |b| block_changed(b, after)) {
        return Ok(());
    }
    let now = batch.now();
    let link = CalendarSyncRepo::link_for_task(batch.tx(), after.id)?;
    let binding = CalendarSyncRepo::binding_for_workspace(batch.tx(), after.workspace_id)?;
    if let Some(link) = &link {
        let same_account = binding
            .as_ref()
            .is_some_and(|b| b.provider == link.provider && b.account_id == link.account_id);
        if !same_account {
            // Moved to a workspace on another account (or an unlinked one): migrate future
            // blocks only; past blocks stay where they are as history.
            if link.end <= now {
                return Ok(());
            }
            enqueue_in_batch(
                batch,
                &NewOutboxOp {
                    provider: link.provider.clone(),
                    account_id: Some(link.account_id.clone()),
                    entity_type: "task".to_owned(),
                    entity_id: after.id.to_string(),
                    operation: OP_DELETE_TIME_BLOCK.to_owned(),
                    payload: json!({
                        "task_id": after.id.to_string(),
                        "event_id": link.event_id,
                        "external_calendar_id": link.external_calendar_id,
                    }),
                },
            )?;
        }
    }
    let Some(binding) = binding else {
        return Ok(());
    };
    let scheduled = after.start_at.is_some() && after.end_at.is_some() && !after.is_deleted();
    let linked_here = link
        .as_ref()
        .is_some_and(|l| l.provider == binding.provider && l.account_id == binding.account_id);
    if scheduled || linked_here {
        enqueue_in_batch(
            batch,
            &NewOutboxOp {
                provider: binding.provider.clone(),
                account_id: Some(binding.account_id.clone()),
                entity_type: "task".to_owned(),
                entity_id: after.id.to_string(),
                operation: OUTBOX_OP_TIME_BLOCK.to_owned(),
                payload: json!({ "task_id": after.id.to_string() }),
            },
        )?;
    }
    Ok(())
}

/// Refuse user edits / deletes of read-only events: ICS subscriptions, read-only calendars and
/// invites the user does not organise (§8.2 "Plain events").
pub(crate) fn guard_event_edit(batch: &BatchTx<'_>, id: EventId) -> Result<(), StoreError> {
    if matches!(batch.actor(), AuditActor::Sync { .. }) {
        return Ok(());
    }
    let Some(meta) = CalendarSyncRepo::event_meta(batch.tx(), id)? else {
        return Ok(());
    };
    let reason = if meta.provider.as_deref() == Some(PROVIDER_ICS) {
        Some("events from ICS subscriptions are read-only")
    } else if meta.calendar_read_only {
        Some("this calendar is read-only")
    } else if !meta.organizer_self {
        Some("only the organizer can change this event (other people's invites are read-only)")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(DomainError::InvalidTimeBlock {
            reason: reason.to_owned(),
        }
        .into()),
        None => Ok(()),
    }
}

/// Queue the push of a user change to a plain Google event (`deleted` = the event is gone).
pub(crate) fn on_event_written(
    batch: &mut BatchTx<'_>,
    event: &Event,
    deleted: bool,
) -> Result<(), StoreError> {
    if matches!(batch.actor(), AuditActor::Sync { .. }) {
        return Ok(());
    }
    let cal = CalendarSyncRepo::get_calendar(batch.tx(), &event.calendar_id)?;
    let Some(cal) = cal.filter(|c| c.provider == PROVIDER_GOOGLE) else {
        return Ok(());
    };
    let Some(account) = cal.account_id.clone() else {
        return Ok(());
    };
    if deleted {
        // Never created remotely (no etag yet): drop the queued create instead.
        if event.etag.is_none() {
            batch.tx().execute(
                "DELETE FROM sync_outbox WHERE entity_id = ?1 AND operation = ?2
                   AND status = 'pending';",
                params![event.id.to_string(), OP_UPSERT_EVENT],
            )?;
            return Ok(());
        }
        return enqueue_in_batch(
            batch,
            &NewOutboxOp {
                provider: PROVIDER_GOOGLE.to_owned(),
                account_id: Some(account),
                entity_type: "event".to_owned(),
                entity_id: event.id.to_string(),
                operation: OP_DELETE_EVENT.to_owned(),
                payload: json!({
                    "event_id": event.provider_id,
                    "external_calendar_id": cal.external_id,
                    "etag": event.etag,
                }),
            },
        );
    }
    enqueue_in_batch(
        batch,
        &NewOutboxOp {
            provider: PROVIDER_GOOGLE.to_owned(),
            account_id: Some(account),
            entity_type: "event".to_owned(),
            entity_id: event.id.to_string(),
            operation: OP_UPSERT_EVENT.to_owned(),
            payload: json!({ "event_id": event.id.to_string() }),
        },
    )
}

/// The writable target calendar for new plain events in `workspace_id` (its binding's
/// resolved calendar), if any.
pub(crate) fn plain_event_target(
    conn: &Connection,
    workspace_id: WorkspaceId,
) -> Result<Option<CalendarRow>, StoreError> {
    let Some(b) = CalendarSyncRepo::binding_for_workspace(conn, workspace_id)? else {
        return Ok(None);
    };
    let Some(cal) = b.calendar_id else {
        return Ok(None);
    };
    Ok(CalendarSyncRepo::get_calendar(conn, &cal)?.filter(|c| !c.read_only && c.enabled))
}

/// Keep Remote on a calendar conflict: clear the `syncToken` of the calendar holding the
/// conflicted task block / event, so the next pull re-reads it in full and applies the remote
/// time (no pending push guards it any more).
pub(crate) fn resync_for_keep_remote(conn: &Connection, op_id: &str) -> Result<(), StoreError> {
    let Some(op) = SyncRepo::get_op(conn, op_id)? else {
        return Ok(());
    };
    let calendar: Option<String> = if op.entity_type == "task" {
        TaskId::parse(&op.entity_id)
            .ok()
            .map(|t| CalendarSyncRepo::link_for_task(conn, t))
            .transpose()?
            .flatten()
            .map(|l| l.calendar_id)
    } else {
        EventId::parse(&op.entity_id)
            .ok()
            .map(|e| CalendarSyncRepo::event_meta(conn, e))
            .transpose()?
            .flatten()
            .map(|m| m.calendar_id)
    };
    if let Some(cal) = calendar {
        CalendarSyncRepo::set_sync_token(conn, &cal, None)?;
    }
    Ok(())
}
