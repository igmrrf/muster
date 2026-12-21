//! Compile §6.5 query ASTs ([`muster_core::Query`]) to parameterised SQL + FTS5, and run global
//! FTS5 search across tasks, feed items, and events (SPEC §6.5, §11 #9).
//!
//! Safety: every user-supplied value is bound as a SQLite parameter (`?N`); the generated SQL text
//! only ever contains fixed column names, operators, and constant literals. FTS5 match strings are
//! rebuilt from alphanumeric tokens and double-quoted, so FTS operators in user input (`NEAR`,
//! `OR`, `*`, `"`, `:`) are treated as plain words.
//!
//! Semantics mirror [`muster_core::Query::matches`]; every leaf is wrapped in `COALESCE(..., 0)` so
//! SQL three-valued logic never leaks through `NOT`.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::query::text_tokens;
use muster_core::{
    CmpOp, DateField, DateMatch, EstMatch, Expr, ExtMatch, IsFlag, Predicate, Query, SortKey,
    StatusMatch, Task,
};
use rusqlite::Connection;
use rusqlite::types::Value;

use crate::error::StoreError;
use crate::repo::tasks::{TASK_SELECT_COLS, map_task_row};
use crate::repo::{date_to_sql, energy_to_sql, ts_to_sql};

const OPEN_STATUS_SQL: &str = "t.status NOT IN ('done', 'cancelled')";
const BLOCKED_SQL: &str = "EXISTS (SELECT 1 FROM task_deps d JOIN tasks dt ON dt.id = d.depends_on_id \
     WHERE d.task_id = t.id AND dt.deleted_at IS NULL AND dt.status NOT IN ('done', 'cancelled'))";

/// Clock / time zone used to resolve relative dates while compiling.
#[derive(Debug, Clone)]
pub struct QueryClock {
    pub now: Timestamp,
    pub today: Date,
    pub tz: TimeZone,
}

impl QueryClock {
    /// Clock for "now" in the system time zone.
    #[must_use]
    pub fn system_now() -> Self {
        let now = Timestamp::now();
        let tz = TimeZone::system();
        let today = now.to_zoned_datetime(tz.clone()).date();
        Self { now, today, tz }
    }
}

/// A compiled `WHERE` fragment (over alias `t` = `tasks`) plus its bound parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledQuery {
    /// SQL boolean expression; never contains user-supplied text.
    pub where_sql: String,
    /// Positional parameters referenced as `?1..?N` in `where_sql`.
    pub params: Vec<Value>,
}

/// Options for [`query_tasks`].
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryOptions {
    /// Include soft-deleted tasks (default `false`).
    pub include_deleted: bool,
    /// Include snoozed tasks whose `defer_until` is still in the future
    /// (default `false`). SPEC §5.2 hides them from active views, so smart
    /// lists and saved views run through this path match the TUI, which
    /// drops `Task::is_deferred_at(now)` rows before evaluating a query.
    pub include_deferred: bool,
    /// Result ordering.
    pub sort: SortKey,
    /// Optional row limit.
    pub limit: Option<u32>,
}

/// Compile `query` into a parameterised SQL boolean expression over `tasks t`.
#[must_use]
pub fn compile_task_query(query: &Query, clock: &QueryClock) -> CompiledQuery {
    let mut compiler = Compiler {
        clock,
        params: Vec::new(),
    };
    let where_sql = match &query.expr {
        Some(expr) => compiler.expr(expr),
        None => "1".to_owned(),
    };
    CompiledQuery {
        where_sql,
        params: compiler.params,
    }
}

/// Run `query` against the tasks table and return matching tasks.
pub fn query_tasks(
    conn: &Connection,
    query: &Query,
    clock: &QueryClock,
    options: QueryOptions,
) -> Result<Vec<Task>, StoreError> {
    let compiled = compile_task_query(query, clock);
    let deleted = if options.include_deleted {
        ""
    } else {
        "t.deleted_at IS NULL AND "
    };
    let mut params = compiled.params;
    let deferred = if options.include_deferred {
        String::new()
    } else {
        // Bound like every other value; the index follows the query's own params.
        params.push(Value::from(ts_to_sql(clock.now)));
        format!(
            "(t.defer_until IS NULL OR t.defer_until <= ?{}) AND ",
            params.len()
        )
    };
    let order = match options.sort {
        SortKey::Position => "t.position ASC, t.created_at ASC",
        SortKey::Urgency => "t.urgency DESC, t.position ASC",
        SortKey::Due => "t.due_at IS NULL, t.due_at ASC, t.position ASC",
        SortKey::Completed => "t.completed_at IS NULL, t.completed_at DESC, t.position ASC",
        SortKey::Priority => "t.priority DESC, t.urgency DESC, t.position ASC",
    };
    let limit = options
        .limit
        .map(|n| format!(" LIMIT {n}"))
        .unwrap_or_default();
    let sql = format!(
        "SELECT {TASK_SELECT_COLS} FROM tasks t WHERE {deleted}{deferred}({}) ORDER BY {order}{limit};",
        compiled.where_sql
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
        Ok(map_task_row(conn, row))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row??);
    }
    Ok(out)
}

struct Compiler<'a> {
    clock: &'a QueryClock,
    params: Vec<Value>,
}

impl Compiler<'_> {
    fn bind(&mut self, value: impl Into<Value>) -> String {
        self.params.push(value.into());
        format!("?{}", self.params.len())
    }

    fn expr(&mut self, expr: &Expr) -> String {
        match expr {
            Expr::And(items) => self.join(items, " AND "),
            Expr::Or(items) => self.join(items, " OR "),
            Expr::Not(inner) => format!("(NOT {})", self.expr(inner)),
            Expr::Pred(pred) => format!("COALESCE(({}), 0)", self.pred(pred)),
        }
    }

    fn join(&mut self, items: &[Expr], sep: &str) -> String {
        let parts: Vec<String> = items.iter().map(|e| self.expr(e)).collect();
        format!("({})", parts.join(sep))
    }

    fn pred(&mut self, pred: &Predicate) -> String {
        match pred {
            Predicate::Status(m) => match m {
                StatusMatch::Open => OPEN_STATUS_SQL.to_owned(),
                StatusMatch::Closed => "t.status IN ('done', 'cancelled')".to_owned(),
                StatusMatch::Blocked => format!("{OPEN_STATUS_SQL} AND {BLOCKED_SQL}"),
                StatusMatch::Is(s) => format!("t.status = {}", self.bind(s.as_str().to_owned())),
            },
            Predicate::Priority(op, p) => {
                format!(
                    "t.priority {} {}",
                    op.sql(),
                    self.bind(i64::from(p.level()))
                )
            }
            Predicate::Workspace(v) => {
                let p = self.bind(v.clone());
                format!(
                    "t.workspace_id IN (SELECT w.id FROM workspaces w \
                     LEFT JOIN workspaces pw ON pw.id = w.parent_id \
                     WHERE w.slug = {p} COLLATE NOCASE OR w.name = {p} COLLATE NOCASE \
                     OR pw.slug = {p} COLLATE NOCASE OR pw.name = {p} COLLATE NOCASE)"
                )
            }
            Predicate::Project(None) => "t.project_id IS NULL".to_owned(),
            Predicate::Project(Some(v)) => {
                let p = self.bind(v.clone());
                format!(
                    "t.project_id IN (SELECT pr.id FROM projects pr \
                     WHERE pr.slug = {p} COLLATE NOCASE OR pr.name = {p} COLLATE NOCASE)"
                )
            }
            Predicate::Tag(None) => {
                "NOT EXISTS (SELECT 1 FROM task_tags tt WHERE tt.task_id = t.id)".to_owned()
            }
            Predicate::Tag(Some(v)) => {
                let exact = self.bind(v.clone());
                let prefix = self.bind(format!("{}/%", escape_like(v)));
                format!(
                    "EXISTS (SELECT 1 FROM task_tags tt JOIN tags g ON g.id = tt.tag_id \
                     WHERE tt.task_id = t.id AND (g.name = {exact} COLLATE NOCASE \
                     OR g.name LIKE {prefix} ESCAPE '\\'))"
                )
            }
            Predicate::Category(None) => "t.category_id IS NULL".to_owned(),
            Predicate::Category(Some(v)) => {
                let p = self.bind(v.clone());
                format!(
                    "t.category_id IN (SELECT c.id FROM categories c WHERE c.name = {p} COLLATE NOCASE)"
                )
            }
            Predicate::Date(field, m) => self.date(*field, *m),
            Predicate::Estimate(m) => match m {
                EstMatch::None => "t.estimate_min IS NULL".to_owned(),
                EstMatch::Any => "t.estimate_min IS NOT NULL".to_owned(),
                EstMatch::Cmp(op, mins) => format!(
                    "t.estimate_min IS NOT NULL AND t.estimate_min {} {}",
                    op.sql(),
                    self.bind(i64::from(*mins))
                ),
            },
            Predicate::Energy(e) => {
                format!("t.energy = {}", self.bind(energy_to_sql(*e).to_owned()))
            }
            Predicate::External(m) => match m {
                ExtMatch::Any => "t.external_ref_json IS NOT NULL".to_owned(),
                ExtMatch::None => "t.external_ref_json IS NULL".to_owned(),
                ExtMatch::Provider(p) => {
                    // `jira` and `atlassian` match each other.
                    let ids: Vec<String> = muster_core::query::ext_provider_ids(p)
                        .into_iter()
                        .map(|id| self.bind(id))
                        .collect();
                    format!(
                        "json_extract(t.external_ref_json, '$.provider') COLLATE NOCASE IN ({})",
                        ids.join(", ")
                    )
                }
            },
            Predicate::Is(flag) => match flag {
                IsFlag::Assigned => {
                    "json_extract(t.external_ref_json, '$.assigned_to_me') = 1".to_owned()
                }
                IsFlag::Blocked => format!("{OPEN_STATUS_SQL} AND {BLOCKED_SQL}"),
                // SPEC §6.1 (mirrors `Task::is_overdue_at`): a timed due is overdue once
                // `due_at < now`; a date-only due from 00:00 local on the following day, i.e.
                // when `due_at` is before the start of the local `today`.
                IsFlag::Overdue => match day_start(self.clock.today, &self.clock.tz) {
                    Some(today_start) => {
                        let now = self.bind(ts_to_sql(self.clock.now));
                        let today_start = self.bind(today_start);
                        format!(
                            "{OPEN_STATUS_SQL} AND t.due_at IS NOT NULL AND \
                             ((t.due_has_time = 1 AND t.due_at < {now}) OR \
                             (t.due_has_time = 0 AND t.due_at < {today_start}))"
                        )
                    }
                    None => "0".to_owned(),
                },
                IsFlag::External => "t.external_ref_json IS NOT NULL".to_owned(),
                IsFlag::Recurring => "t.series_id IS NOT NULL".to_owned(),
                IsFlag::Subtask => "t.parent_id IS NOT NULL".to_owned(),
                IsFlag::Deferred => format!(
                    "t.defer_until IS NOT NULL AND t.defer_until > {}",
                    self.bind(ts_to_sql(self.clock.now))
                ),
            },
            Predicate::Text(needle) => match fts5_phrase(needle) {
                Some(fts) => format!(
                    "t.rowid IN (SELECT rowid FROM tasks_fts WHERE tasks_fts MATCH {})",
                    self.bind(fts)
                ),
                None => "0".to_owned(),
            },
        }
    }

    fn date(&mut self, field: DateField, m: DateMatch) -> String {
        let (col, is_date_col) = match field {
            DateField::Due => ("t.due_at", false),
            DateField::Scheduled => ("t.scheduled_for", true),
            DateField::Created => ("t.created_at", false),
            DateField::Updated => ("t.updated_at", false),
            DateField::Completed => ("t.completed_at", false),
        };
        let (op, value) = match m {
            DateMatch::None => return format!("{col} IS NULL"),
            DateMatch::Any => return format!("{col} IS NOT NULL"),
            DateMatch::Cmp(op, value) => (op, value),
        };
        let Some(day) = value.resolve(self.clock.today) else {
            return "0".to_owned();
        };
        if is_date_col {
            return format!(
                "{col} IS NOT NULL AND {col} {} {}",
                op.sql(),
                self.bind(date_to_sql(day))
            );
        }
        // Timestamp column: compare against the local-day boundaries [start(day), start(day+1)).
        let (Some(lo), Some(hi)) = (
            day_start(day, &self.clock.tz),
            day.tomorrow()
                .ok()
                .and_then(|next| day_start(next, &self.clock.tz)),
        ) else {
            return "0".to_owned();
        };
        match op {
            CmpOp::Eq => {
                let lo = self.bind(lo);
                let hi = self.bind(hi);
                format!("{col} IS NOT NULL AND {col} >= {lo} AND {col} < {hi}")
            }
            CmpOp::Lt => format!("{col} IS NOT NULL AND {col} < {}", self.bind(lo)),
            CmpOp::Le => format!("{col} IS NOT NULL AND {col} < {}", self.bind(hi)),
            CmpOp::Gt => format!("{col} IS NOT NULL AND {col} >= {}", self.bind(hi)),
            CmpOp::Ge => format!("{col} IS NOT NULL AND {col} >= {}", self.bind(lo)),
        }
    }
}

fn day_start(day: Date, tz: &TimeZone) -> Option<String> {
    day.to_zoned_datetime(tz.clone())
        .ok()
        .map(|z| ts_to_sql(z.timestamp()))
}

/// Escape `%`, `_`, and `\` for a `LIKE ... ESCAPE '\'` pattern.
fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn quote_fts_token(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\"\""))
}

/// Build a safe FTS5 phrase-prefix query (`"tok1 tok2"*`) from free text, or `None` when the text
/// contains no letters/digits. Matches [`muster_core::query::text_matches`].
#[must_use]
pub fn fts5_phrase(text: &str) -> Option<String> {
    let tokens = text_tokens(text);
    if tokens.is_empty() {
        return None;
    }
    Some(format!("{}*", quote_fts_token(&tokens.join(" "))))
}

/// Build a safe FTS5 "all terms, each as prefix" query (`"tok1"* "tok2"*`), or `None` when the
/// text contains no letters/digits. Used by global search.
#[must_use]
pub fn fts5_all_terms(text: &str) -> Option<String> {
    let tokens = text_tokens(text);
    if tokens.is_empty() {
        return None;
    }
    Some(
        tokens
            .iter()
            .map(|t| format!("{}*", quote_fts_token(t)))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

// ---------------------------------------------------------------------------
// Global search (palette `/`)
// ---------------------------------------------------------------------------

/// Kind of entity returned by [`global_search`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchKind {
    Task,
    Event,
    FeedItem,
}

impl SearchKind {
    /// Short display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Task => "Task",
            Self::Event => "Event",
            Self::FeedItem => "Feed",
        }
    }
}

/// One global search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub kind: SearchKind,
    /// Entity ULID.
    pub id: String,
    /// Display title (tasks are prefixed with `#<short id>`).
    pub title: String,
    /// Secondary line: snippet, date, or URL.
    pub detail: String,
    /// Optional external URL (feed items, event meeting links).
    pub url: Option<String>,
}

/// Full-text search over tasks (title, description), events (title, location), and feed items
/// (title, summary, author) via FTS5. Each kind returns at most `per_kind_limit` hits ranked by
/// `bm25`. Free text is sanitised into prefix terms, so any input is safe.
pub fn global_search(
    conn: &Connection,
    text: &str,
    per_kind_limit: u32,
) -> Result<Vec<SearchHit>, StoreError> {
    let Some(fts) = fts5_all_terms(text) else {
        return Ok(Vec::new());
    };
    let limit = i64::from(per_kind_limit.max(1));
    let mut hits = Vec::new();

    let mut stmt = conn.prepare(
        "SELECT t.id, t.short_id, t.title, COALESCE(snippet(tasks_fts, 1, '', '', '...', 8), '')
         FROM tasks_fts JOIN tasks t ON t.rowid = tasks_fts.rowid
         WHERE tasks_fts MATCH ?1 AND t.deleted_at IS NULL
         ORDER BY bm25(tasks_fts) ASC, t.created_at DESC LIMIT ?2;",
    )?;
    let rows = stmt.query_map(rusqlite::params![fts, limit], |row| {
        Ok(SearchHit {
            kind: SearchKind::Task,
            id: row.get(0)?,
            title: format!("#{} {}", row.get::<_, i64>(1)?, row.get::<_, String>(2)?),
            detail: one_line(&row.get::<_, String>(3)?),
            url: None,
        })
    })?;
    for row in rows {
        hits.push(row?);
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.title, e.start_at, COALESCE(e.location, ''), e.meet_url
         FROM events_fts JOIN events e ON e.rowid = events_fts.rowid
         WHERE events_fts MATCH ?1 AND {}
         ORDER BY bm25(events_fts) ASC, e.start_at ASC LIMIT ?2;",
        crate::repo::events::NOT_SHADOWED_MIRROR_SQL
    ))?;
    let rows = stmt.query_map(rusqlite::params![fts, limit], |row| {
        let start: String = row.get(2)?;
        let location: String = row.get(3)?;
        let day = start.get(..10).unwrap_or(&start).to_owned();
        Ok(SearchHit {
            kind: SearchKind::Event,
            id: row.get(0)?,
            title: row.get(1)?,
            detail: if location.is_empty() {
                day
            } else {
                format!("{day} - {}", one_line(&location))
            },
            url: row.get(4)?,
        })
    })?;
    for row in rows {
        hits.push(row?);
    }

    let mut stmt = conn.prepare(
        "SELECT f.id, f.title, COALESCE(snippet(feed_items_fts, 1, '', '', '...', 8), ''), f.canonical_url
         FROM feed_items_fts JOIN feed_items f ON f.rowid = feed_items_fts.rowid
         WHERE feed_items_fts MATCH ?1 AND f.is_muted = 0
         ORDER BY bm25(feed_items_fts) ASC, f.published_at DESC LIMIT ?2;",
    )?;
    let rows = stmt.query_map(rusqlite::params![fts, limit], |row| {
        Ok(SearchHit {
            kind: SearchKind::FeedItem,
            id: row.get(0)?,
            title: row.get(1)?,
            detail: one_line(&row.get::<_, String>(2)?),
            url: Some(row.get(3)?),
        })
    })?;
    for row in rows {
        hits.push(row?);
    }

    Ok(hits)
}

fn one_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
