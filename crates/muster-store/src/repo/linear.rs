//! Linear sync cache (`linear_issues`, `linear_team_states`; migration 0014, ticket 19).
//!
//! The Linear provider writes every issue a pull sees (keyed by account + stable issue UUID) so
//! the Home `linear` widget renders from SQLite without a network call, and a status push knows
//! the issue's team and current state. Team workflow states are cached for `issueUpdate(stateId)`
//! resolution. Both tables are disposable caches; tasks stay linked through `external_ref`.

use std::collections::HashSet;

use jiff::Timestamp;
use jiff::civil::Date;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::StoreError;
use crate::repo::{date_from_sql, date_to_sql, opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Linear workflow state types that close an issue.
pub const LINEAR_CLOSED_TYPES: [&str; 3] = ["completed", "canceled", "duplicate"];

/// A Linear cycle (sprint) an issue belongs to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinearCycle {
    pub id: String,
    pub number: Option<i64>,
    pub name: Option<String>,
    pub starts_at: Option<Timestamp>,
    pub ends_at: Option<Timestamp>,
    /// `isActive` as reported by the last pull.
    pub active: bool,
}

impl LinearCycle {
    /// Whether the cycle is running at `now` (its dates when known, else the pulled flag).
    #[must_use]
    pub fn is_current(&self, now: Timestamp) -> bool {
        match (self.starts_at, self.ends_at) {
            (Some(s), Some(e)) => s <= now && now < e,
            _ => self.active,
        }
    }

    /// `Cycle 12` or the cycle's name.
    #[must_use]
    pub fn label(&self) -> String {
        match (&self.name, self.number) {
            (Some(n), _) if !n.trim().is_empty() => n.clone(),
            (_, Some(num)) => format!("Cycle {num}"),
            _ => "Cycle".to_owned(),
        }
    }
}

/// One cached Linear issue.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinearIssue {
    pub account_id: String,
    /// Stable issue UUID.
    pub issue_id: String,
    /// Human identifier (`ENG-123`); changes when the issue moves teams.
    pub identifier: String,
    pub title: String,
    pub url: Option<String>,
    pub team_id: String,
    pub team_key: String,
    pub state_id: String,
    pub state_name: String,
    /// `triage`, `backlog`, `unstarted`, `started`, `completed`, `canceled`, `duplicate`.
    pub state_type: String,
    pub state_position: f64,
    /// 0 none, 1 urgent, 2 high, 3 medium, 4 low.
    pub priority: u8,
    pub due_date: Option<Date>,
    pub cycle: Option<LinearCycle>,
    pub labels: Vec<String>,
    pub assigned_to_me: bool,
    pub archived: bool,
    /// Remote `updatedAt`.
    pub updated_at: Timestamp,
}

impl LinearIssue {
    /// Open, assigned to me and not archived (what the widget shows).
    #[must_use]
    pub fn is_open_mine(&self) -> bool {
        self.assigned_to_me
            && !self.archived
            && !LINEAR_CLOSED_TYPES.contains(&self.state_type.as_str())
    }
}

/// One workflow state of a team.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinearState {
    pub id: String,
    pub name: String,
    pub state_type: String,
    pub position: f64,
}

/// What the Home `linear` widget reads: every account's open issues assigned to me.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinearCache {
    pub issues: Vec<LinearIssue>,
}

/// Repository for the Linear cache tables.
pub struct LinearRepo;

const ISSUE_COLS: &str = "account_id, issue_id, identifier, title, url, team_id, team_key, \
     state_id, state_name, state_type, state_position, priority, due_date, cycle_id, \
     cycle_number, cycle_name, cycle_starts_at, cycle_ends_at, cycle_active, labels_json, \
     assigned_to_me, archived, updated_at";

fn issue_from_row(r: &Row<'_>) -> rusqlite::Result<(LinearIssue, RawTimes)> {
    let priority: i64 = r.get(11)?;
    let labels: String = r.get(19)?;
    let cycle_id: Option<String> = r.get(13)?;
    let issue = LinearIssue {
        account_id: r.get(0)?,
        issue_id: r.get(1)?,
        identifier: r.get(2)?,
        title: r.get(3)?,
        url: r.get(4)?,
        team_id: r.get(5)?,
        team_key: r.get(6)?,
        state_id: r.get(7)?,
        state_name: r.get(8)?,
        state_type: r.get(9)?,
        state_position: r.get(10)?,
        priority: u8::try_from(priority.clamp(0, 4)).unwrap_or(0),
        due_date: None,
        cycle: cycle_id.map(|id| LinearCycle {
            id,
            ..LinearCycle::default()
        }),
        labels: serde_json::from_str(&labels).unwrap_or_default(),
        assigned_to_me: r.get::<_, i64>(20)? != 0,
        archived: r.get::<_, i64>(21)? != 0,
        updated_at: Timestamp::UNIX_EPOCH,
    };
    let raw = RawTimes {
        due: r.get(12)?,
        cycle_number: r.get(14)?,
        cycle_name: r.get(15)?,
        starts: r.get(16)?,
        ends: r.get(17)?,
        active: r.get::<_, i64>(18)? != 0,
        updated: r.get(22)?,
    };
    Ok((issue, raw))
}

/// Columns parsed after the row closure (they can fail with a [`StoreError`]).
struct RawTimes {
    due: Option<String>,
    cycle_number: Option<i64>,
    cycle_name: Option<String>,
    starts: Option<String>,
    ends: Option<String>,
    active: bool,
    updated: String,
}

fn finish(mut issue: LinearIssue, raw: RawTimes) -> Result<LinearIssue, StoreError> {
    issue.due_date = raw
        .due
        .map(|d| date_from_sql(&d, "linear_issues.due_date"))
        .transpose()?;
    if let Some(c) = issue.cycle.as_mut() {
        c.number = raw.cycle_number;
        c.name = raw.cycle_name;
        c.starts_at = opt_ts_from_sql(raw.starts, "linear_issues.cycle_starts_at")?;
        c.ends_at = opt_ts_from_sql(raw.ends, "linear_issues.cycle_ends_at")?;
        c.active = raw.active;
    }
    issue.updated_at = ts_from_sql(&raw.updated, "linear_issues.updated_at")?;
    Ok(issue)
}

fn query_issues(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<LinearIssue>, StoreError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, issue_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        let (issue, raw) = row?;
        out.push(finish(issue, raw)?);
    }
    Ok(out)
}

fn upsert_issue(conn: &Connection, i: &LinearIssue, now: Timestamp) -> Result<(), StoreError> {
    let cycle = i.cycle.as_ref();
    conn.execute(
        &format!(
            "INSERT INTO linear_issues ({ISSUE_COLS}, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                     ?18, ?19, ?20, ?21, ?22, ?23, ?24)
             ON CONFLICT (account_id, issue_id) DO UPDATE SET
                identifier = excluded.identifier, title = excluded.title, url = excluded.url,
                team_id = excluded.team_id, team_key = excluded.team_key,
                state_id = excluded.state_id, state_name = excluded.state_name,
                state_type = excluded.state_type, state_position = excluded.state_position,
                priority = excluded.priority, due_date = excluded.due_date,
                cycle_id = excluded.cycle_id, cycle_number = excluded.cycle_number,
                cycle_name = excluded.cycle_name, cycle_starts_at = excluded.cycle_starts_at,
                cycle_ends_at = excluded.cycle_ends_at, cycle_active = excluded.cycle_active,
                labels_json = excluded.labels_json, assigned_to_me = excluded.assigned_to_me,
                archived = excluded.archived, updated_at = excluded.updated_at,
                synced_at = excluded.synced_at;"
        ),
        params![
            i.account_id,
            i.issue_id,
            i.identifier,
            i.title,
            i.url,
            i.team_id,
            i.team_key,
            i.state_id,
            i.state_name,
            i.state_type,
            i.state_position,
            i64::from(i.priority),
            i.due_date.map(date_to_sql),
            cycle.map(|c| c.id.clone()),
            cycle.and_then(|c| c.number),
            cycle.and_then(|c| c.name.clone()),
            cycle.and_then(|c| c.starts_at).map(ts_to_sql),
            cycle.and_then(|c| c.ends_at).map(ts_to_sql),
            i64::from(cycle.is_some_and(|c| c.active)),
            serde_json::to_string(&i.labels)?,
            i64::from(i.assigned_to_me),
            i64::from(i.archived),
            ts_to_sql(i.updated_at),
            ts_to_sql(now),
        ],
    )?;
    Ok(())
}

impl LinearRepo {
    /// Store the issues one pull of `account_id` saw. On a full listing (`full`), cached issues
    /// of the account the pull did not see are dropped (removed, reassigned or closed remotely).
    pub fn persist(
        conn: &Connection,
        account_id: &str,
        issues: &[LinearIssue],
        full: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        Self::persist_keeping(conn, account_id, issues, full, &[], now)
    }

    /// [`LinearRepo::persist`] whose full-listing prune also keeps the cached rows of
    /// `keep_ids` (closed issues the pull did not list but whose cached state the next full
    /// pull still needs).
    pub fn persist_keeping(
        conn: &Connection,
        account_id: &str,
        issues: &[LinearIssue],
        full: bool,
        keep_ids: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let tx = conn.unchecked_transaction()?;
        for i in issues {
            upsert_issue(&tx, i, now)?;
        }
        if full {
            let keep: HashSet<&str> = issues
                .iter()
                .map(|i| i.issue_id.as_str())
                .chain(keep_ids.iter().map(String::as_str))
                .collect();
            let mut stmt =
                tx.prepare("SELECT issue_id FROM linear_issues WHERE account_id = ?1;")?;
            let ids: Vec<String> = stmt
                .query_map(params![account_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            drop(stmt);
            for id in ids.iter().filter(|id| !keep.contains(id.as_str())) {
                tx.execute(
                    "DELETE FROM linear_issues WHERE account_id = ?1 AND issue_id = ?2;",
                    params![account_id, id],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// One cached issue.
    pub fn issue(
        conn: &Connection,
        account_id: &str,
        issue_id: &str,
    ) -> Result<Option<LinearIssue>, StoreError> {
        let sql = format!(
            "SELECT {ISSUE_COLS} FROM linear_issues WHERE account_id = ?1 AND issue_id = ?2;"
        );
        Ok(query_issues(conn, &sql, &[&account_id, &issue_id])?
            .into_iter()
            .next())
    }

    /// Record the state a successful push left an issue in.
    pub fn set_issue_state(
        conn: &Connection,
        account_id: &str,
        issue_id: &str,
        state: &LinearState,
        updated_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE linear_issues SET state_id = ?3, state_name = ?4, state_type = ?5,
                state_position = ?6, updated_at = COALESCE(?7, updated_at), synced_at = ?8
             WHERE account_id = ?1 AND issue_id = ?2;",
            params![
                account_id,
                issue_id,
                state.id,
                state.name,
                state.state_type,
                state.position,
                updated_at.map(ts_to_sql),
                ts_to_sql(now),
            ],
        )?;
        Ok(())
    }

    /// Cached workflow states of a team, by position.
    pub fn team_states(
        conn: &Connection,
        account_id: &str,
        team_id: &str,
    ) -> Result<Vec<LinearState>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT state_id, name, type, position FROM linear_team_states
             WHERE account_id = ?1 AND team_id = ?2 ORDER BY position, name;",
        )?;
        let rows = stmt.query_map(params![account_id, team_id], |r| {
            Ok(LinearState {
                id: r.get(0)?,
                name: r.get(1)?,
                state_type: r.get(2)?,
                position: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Replace a team's cached workflow states.
    pub fn replace_team_states(
        conn: &Connection,
        account_id: &str,
        team_id: &str,
        states: &[LinearState],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM linear_team_states WHERE account_id = ?1 AND team_id = ?2;",
            params![account_id, team_id],
        )?;
        for s in states {
            tx.execute(
                "INSERT INTO linear_team_states (account_id, team_id, state_id, name, type,
                    position, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
                params![
                    account_id,
                    team_id,
                    s.id,
                    s.name,
                    s.state_type,
                    s.position,
                    ts_to_sql(now)
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Open issues assigned to me across accounts (widget data), by team, state position and
    /// priority.
    pub fn cache(conn: &Connection) -> Result<LinearCache, StoreError> {
        let sql = format!(
            "SELECT {ISSUE_COLS} FROM linear_issues
             WHERE assigned_to_me = 1 AND archived = 0
               AND state_type NOT IN ('completed', 'canceled', 'duplicate')
             ORDER BY team_key, state_position, CASE priority WHEN 0 THEN 5 ELSE priority END,
                      identifier;"
        );
        Ok(LinearCache {
            issues: query_issues(conn, &sql, &[])?,
        })
    }

    /// Whether any account has a cached row (Doctor / tests).
    pub fn count(conn: &Connection, account_id: &str) -> Result<usize, StoreError> {
        let n: Option<i64> = conn
            .query_row(
                "SELECT COUNT(*) FROM linear_issues WHERE account_id = ?1;",
                params![account_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(usize::try_from(n.unwrap_or(0)).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn issue(id: &str, ident: &str, state_type: &str) -> LinearIssue {
        LinearIssue {
            account_id: "work".into(),
            issue_id: id.into(),
            identifier: ident.into(),
            title: format!("Issue {ident}"),
            url: Some(format!("https://linear.example/{ident}")),
            team_id: "team-eng".into(),
            team_key: "ENG".into(),
            state_id: format!("st-{state_type}"),
            state_name: state_type.into(),
            state_type: state_type.into(),
            state_position: 1.0,
            priority: 2,
            due_date: Some(jiff::civil::date(2027, 1, 15)),
            cycle: Some(LinearCycle {
                id: "cy-1".into(),
                number: Some(12),
                name: None,
                starts_at: Some(ts("2027-01-04T00:00:00Z")),
                ends_at: Some(ts("2027-01-18T00:00:00Z")),
                active: true,
            }),
            labels: vec!["bug".into()],
            assigned_to_me: true,
            archived: false,
            updated_at: ts("2027-01-10T10:00:00Z"),
        }
    }

    #[test]
    fn persist_roundtrip_full_prune_and_states() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("m.db")).unwrap();
        let conn = store.connection();
        let now = ts("2027-01-10T12:00:00Z");
        let a = issue("uuid-a", "ENG-1", "started");
        let b = issue("uuid-b", "ENG-2", "completed");
        LinearRepo::persist(conn, "work", &[a.clone(), b], false, now).unwrap();
        assert_eq!(LinearRepo::issue(conn, "work", "uuid-a").unwrap(), Some(a));
        // Only open issues reach the widget cache.
        let cache = LinearRepo::cache(conn).unwrap();
        assert_eq!(cache.issues.len(), 1);
        assert!(cache.issues[0].cycle.as_ref().unwrap().is_current(now));
        assert_eq!(cache.issues[0].cycle.as_ref().unwrap().label(), "Cycle 12");
        // Moving teams keeps the row (same UUID), new identifier.
        let mut moved = issue("uuid-a", "OPS-9", "started");
        moved.team_key = "OPS".into();
        LinearRepo::persist(conn, "work", &[moved], true, now).unwrap();
        assert_eq!(LinearRepo::count(conn, "work").unwrap(), 1, "full prune");
        assert_eq!(
            LinearRepo::issue(conn, "work", "uuid-a")
                .unwrap()
                .unwrap()
                .identifier,
            "OPS-9"
        );
        let states = vec![
            LinearState {
                id: "s1".into(),
                name: "Todo".into(),
                state_type: "unstarted".into(),
                position: 1.0,
            },
            LinearState {
                id: "s2".into(),
                name: "Done".into(),
                state_type: "completed".into(),
                position: 3.0,
            },
        ];
        LinearRepo::replace_team_states(conn, "work", "team-eng", &states, now).unwrap();
        assert_eq!(
            LinearRepo::team_states(conn, "work", "team-eng").unwrap(),
            states
        );
        LinearRepo::set_issue_state(conn, "work", "uuid-a", &states[1], None, now).unwrap();
        assert!(LinearRepo::cache(conn).unwrap().issues.is_empty());
    }
}
