//! Time-tracking reports: weekly totals by workspace / project / category, planned vs actual
//! per task, and RFC 4180 CSV export (SPEC §11 #2).

use std::collections::BTreeMap;

use jiff::Timestamp;
use muster_core::{TaskId, TimeEntryId, TimeEntrySource};
use rusqlite::{Connection, params};

use crate::error::StoreError;
use crate::repo::{opt_ts_from_sql, time_entry_source_from_sql, ts_from_sql, ts_to_sql};

/// Label used for entries whose task has no project.
pub const NO_PROJECT_LABEL: &str = "(no project)";
/// Label used for entries whose task has no category.
pub const NO_CATEGORY_LABEL: &str = "(no category)";

/// One time entry joined with its task, workspace, project and category names, clipped to a
/// report window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportEntry {
    pub entry_id: TimeEntryId,
    pub task_id: TaskId,
    pub task_display_id: i64,
    pub task_title: String,
    pub workspace: String,
    pub project: Option<String>,
    pub category: Option<String>,
    /// Entry start (unclipped).
    pub start: Timestamp,
    /// Entry end (unclipped); `None` while running.
    pub end: Option<Timestamp>,
    pub source: TimeEntrySource,
    pub note: Option<String>,
    /// Seconds of this entry inside the report window (running entries count up to `now`).
    pub secs_in_window: i64,
}

/// A labelled total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeBucket {
    pub label: String,
    pub secs: i64,
}

/// Aggregated time report for the half-open window `[from, to)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeReport {
    pub from: Timestamp,
    pub to: Timestamp,
    pub total_secs: i64,
    /// Totals by workspace name, largest first.
    pub by_workspace: Vec<TimeBucket>,
    /// Totals by `workspace / project`, largest first.
    pub by_project: Vec<TimeBucket>,
    /// Totals by category, largest first.
    pub by_category: Vec<TimeBucket>,
    /// Entries contributing to the report, ordered by start.
    pub entries: Vec<ReportEntry>,
}

fn clipped_secs(start: Timestamp, end: Timestamp, from: Timestamp, to: Timestamp) -> i64 {
    let s = start.max(from).as_second();
    let e = end.min(to).as_second();
    (e - s).max(0)
}

/// Load entries overlapping `[from, to)` joined with naming metadata.
pub fn report_entries(
    conn: &Connection,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
) -> Result<Vec<ReportEntry>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT te.id, te.task_id, te.start_at, te.end_at, te.source, te.note,
                t.short_id, t.title, w.name, p.name, c.name
         FROM time_entries te
         JOIN tasks t ON t.id = te.task_id
         JOIN workspaces w ON w.id = t.workspace_id
         LEFT JOIN projects p ON p.id = t.project_id
         LEFT JOIN categories c ON c.id = t.category_id
         WHERE te.start_at < ?2 AND (te.end_at IS NULL OR te.end_at > ?1)
         ORDER BY te.start_at ASC, te.id ASC;",
    )?;
    let rows = stmt.query_map(params![ts_to_sql(from), ts_to_sql(to)], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, Option<String>>(10)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, task, start, end, source, note, short_id, title, ws, proj, cat) = row?;
        let start = ts_from_sql(&start, "time_entries.start_at")?;
        let end = opt_ts_from_sql(end, "time_entries.end_at")?;
        let effective_end = end.unwrap_or(now).max(start);
        out.push(ReportEntry {
            entry_id: TimeEntryId::parse(&id)?,
            task_id: TaskId::parse(&task)?,
            task_display_id: short_id,
            task_title: title,
            workspace: ws,
            project: proj,
            category: cat,
            start,
            end,
            source: time_entry_source_from_sql(&source)?,
            note,
            secs_in_window: clipped_secs(start, effective_end, from, to),
        });
    }
    Ok(out)
}

fn sorted_buckets(map: BTreeMap<String, i64>) -> Vec<TimeBucket> {
    let mut v: Vec<TimeBucket> = map
        .into_iter()
        .filter(|(_, secs)| *secs > 0)
        .map(|(label, secs)| TimeBucket { label, secs })
        .collect();
    v.sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.label.cmp(&b.label)));
    v
}

/// Build the aggregated [`TimeReport`] for `[from, to)`.
pub fn time_report(
    conn: &Connection,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
) -> Result<TimeReport, StoreError> {
    let entries = report_entries(conn, from, to, now)?;
    let mut by_ws = BTreeMap::new();
    let mut by_proj = BTreeMap::new();
    let mut by_cat = BTreeMap::new();
    let mut total = 0i64;
    for e in &entries {
        total += e.secs_in_window;
        *by_ws.entry(e.workspace.clone()).or_insert(0) += e.secs_in_window;
        let proj = format!(
            "{} / {}",
            e.workspace,
            e.project.as_deref().unwrap_or(NO_PROJECT_LABEL)
        );
        *by_proj.entry(proj).or_insert(0) += e.secs_in_window;
        let cat = e
            .category
            .clone()
            .unwrap_or_else(|| NO_CATEGORY_LABEL.to_owned());
        *by_cat.entry(cat).or_insert(0) += e.secs_in_window;
    }
    Ok(TimeReport {
        from,
        to,
        total_secs: total,
        by_workspace: sorted_buckets(by_ws),
        by_project: sorted_buckets(by_proj),
        by_category: sorted_buckets(by_cat),
        entries,
    })
}

/// Quote one CSV field per RFC 4180: fields containing `,`, `"`, CR or LF are wrapped in double
/// quotes with embedded quotes doubled. Fields starting with `=`, `+`, `-` or `@` are prefixed
/// with `'` so spreadsheet apps do not evaluate them as formulas.
#[must_use]
pub fn csv_field(raw: &str) -> String {
    let guarded = if raw.starts_with(['=', '+', '-', '@']) {
        format!("'{raw}")
    } else {
        raw.to_owned()
    };
    if guarded.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

/// CSV header row used by [`time_entries_csv`].
pub const CSV_HEADER: &str =
    "entry_id,task_id,task_title,workspace,project,category,start,end,minutes,source,note";

/// Export entries overlapping `[from, to)` as CSV (CRLF line endings per RFC 4180).
/// `minutes` is the time inside the window, rounded to 2 decimals; running entries have an
/// empty `end` and count up to `now`.
pub fn time_entries_csv(
    conn: &Connection,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
) -> Result<String, StoreError> {
    let entries = report_entries(conn, from, to, now)?;
    let mut out = String::from(CSV_HEADER);
    out.push_str("\r\n");
    for e in entries {
        #[allow(clippy::cast_precision_loss)]
        let minutes = e.secs_in_window as f64 / 60.0;
        let fields = [
            csv_field(&e.entry_id.to_string()),
            format!("#{}", e.task_display_id),
            csv_field(&e.task_title),
            csv_field(&e.workspace),
            csv_field(e.project.as_deref().unwrap_or("")),
            csv_field(e.category.as_deref().unwrap_or("")),
            e.start.to_string(),
            e.end.map(|t| t.to_string()).unwrap_or_default(),
            format!("{minutes:.2}"),
            match e.source {
                TimeEntrySource::Focus => "focus",
                TimeEntrySource::Manual => "manual",
                TimeEntrySource::Timer => "timer",
            }
            .to_owned(),
            csv_field(e.note.as_deref().unwrap_or("")),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_field_quotes_and_escapes() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("line\nbreak"), "\"line\nbreak\"");
        assert_eq!(csv_field("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(csv_field("-1,2"), "\"'-1,2\"");
        assert_eq!(csv_field(""), "");
    }

    #[test]
    fn clipping_respects_window() {
        let t = |s: i64| Timestamp::from_second(s).unwrap();
        assert_eq!(clipped_secs(t(0), t(100), t(50), t(200)), 50);
        assert_eq!(clipped_secs(t(0), t(100), t(100), t(200)), 0);
        assert_eq!(clipped_secs(t(10), t(20), t(0), t(100)), 10);
    }
}
