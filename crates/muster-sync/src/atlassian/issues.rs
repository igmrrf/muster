//! Enhanced JQL search mapping (SPEC §9.3, research `jira-cloud-api.md` §1, §8): bounded JQL,
//! the overlapping `updated` cursor, and issue → [`RemoteItem`] mapping by `statusCategory`
//! with per-site / per-project status-name overrides.

use std::collections::BTreeMap;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::atlassian_config::AtlassianSettings;
use muster_core::{Priority, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::adf::adf_to_text;
use super::client::Site;
use crate::provider::RemoteItem;

/// Overlap subtracted from the `updated` cursor (indexing lag + minute precision).
pub const CURSOR_OVERLAP: SignedDuration = SignedDuration::from_mins(5);

/// Fields requested by the pull (`fields` defaults to `id` only on `/search/jql`).
pub const PULL_FIELDS: [&str; 10] = [
    "summary",
    "status",
    "priority",
    "assignee",
    "duedate",
    "labels",
    "project",
    "issuetype",
    "updated",
    "description",
];

/// Page size of `/search/jql`.
pub const PAGE_SIZE: u32 = 100;
/// Upper bound on pages per search (bounded work).
pub const MAX_PAGES: usize = 50;

/// Per-site incremental cursors: the newest `fields.updated` seen per cloud id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteCursors {
    #[serde(default)]
    pub sites: BTreeMap<String, String>,
}

impl SiteCursors {
    /// Parse a stored cursor (anything else = no cursor).
    #[must_use]
    pub fn parse(raw: Option<&str>) -> Self {
        raw.and_then(|r| serde_json::from_str(r).ok())
            .unwrap_or_default()
    }

    /// Serialized cursor.
    #[must_use]
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The cursor of one site.
    #[must_use]
    pub fn get(&self, cloud_id: &str) -> Option<Timestamp> {
        self.sites.get(cloud_id).and_then(|s| s.parse().ok())
    }
}

/// The JQL without its `ORDER BY` clause.
#[must_use]
pub fn strip_order_by(jql: &str) -> String {
    let lower = jql.to_ascii_lowercase();
    lower
        .rfind("order by")
        .map_or_else(|| jql.trim().to_owned(), |i| jql[..i].trim().to_owned())
}

/// `"yyyy/MM/dd HH:mm"` of `ts - overlap` in the user's Jira time zone (UTC when unknown).
#[must_use]
pub fn jql_cursor(ts: Timestamp, tz: Option<&str>) -> String {
    let tz = tz
        .and_then(|z| TimeZone::get(z).ok())
        .unwrap_or(TimeZone::UTC);
    let at = ts.checked_sub(CURSOR_OVERLAP).unwrap_or(ts);
    at.to_zoned_datetime(tz)
        .strftime("%Y/%m/%d %H:%M")
        .to_string()
}

/// Incremental JQL: the configured filter (or any linked issue) updated since the cursor.
#[must_use]
pub fn incremental_jql(base: &str, linked_ids: &[String], since: &str) -> String {
    let filter = strip_order_by(base);
    let filter = if filter.is_empty() {
        "assignee = currentUser()".to_owned()
    } else {
        filter
    };
    let scope = if linked_ids.is_empty() {
        format!("({filter})")
    } else {
        format!("(({filter}) OR id in ({}))", linked_ids.join(", "))
    };
    format!("{scope} AND updated >= \"{since}\" ORDER BY updated ASC")
}

/// JQL that fetches the listed issue ids (full reconcile of linked tasks the filter omits).
#[must_use]
pub fn ids_jql(ids: &[String]) -> String {
    format!("id in ({})", ids.join(", "))
}

/// `{cloud_id}/{issue_id}` (the dedupe key with the account).
#[must_use]
pub fn remote_id(site: &Site, issue_id: &str) -> String {
    format!("{}/{issue_id}", site.cloud_id)
}

/// Split a remote id into `(cloud_id, issue_id)`.
#[must_use]
pub fn split_remote_id(remote: &str) -> Option<(&str, &str)> {
    remote
        .rsplit_once('/')
        .filter(|(c, i)| !c.is_empty() && !i.is_empty())
}

/// Local status for a remote status category key (`new` / `indeterminate` / `done`).
#[must_use]
pub fn category_status(category: &str) -> TaskStatus {
    match category {
        "indeterminate" => TaskStatus::InProgress,
        "done" => TaskStatus::Done,
        _ => TaskStatus::Todo,
    }
}

/// Status category a local status pushes to.
#[must_use]
pub fn target_category(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::InProgress | TaskStatus::Waiting => "indeterminate",
        TaskStatus::Done | TaskStatus::Cancelled => "done",
        TaskStatus::Inbox | TaskStatus::Todo | TaskStatus::Next | TaskStatus::Someday => "new",
    }
}

fn priority(name: Option<&str>) -> Option<Priority> {
    match name?.to_ascii_lowercase().as_str() {
        "highest" | "blocker" | "critical" => Some(Priority::Urgent),
        "high" | "major" => Some(Priority::High),
        "medium" => Some(Priority::Medium),
        "low" | "lowest" | "minor" | "trivial" => Some(Priority::Low),
        _ => None,
    }
}

/// Jira `duedate` (`YYYY-MM-DD`) → end of that day in the local time zone.
#[must_use]
pub fn due_at(raw: Option<&str>) -> Option<Timestamp> {
    let date: jiff::civil::Date = raw?.parse().ok()?;
    date.at(23, 59, 0, 0)
        .to_zoned_datetime(TimeZone::system())
        .ok()
        .map(|z| z.timestamp())
}

/// `fields.updated` (`2026-12-18T10:00:00.000+0000`).
#[must_use]
pub fn parse_updated(raw: &str) -> Option<Timestamp> {
    raw.parse::<Timestamp>().ok().or_else(|| {
        // Jira's `+0000` offset form.
        let (head, off) = raw.split_at(raw.len().checked_sub(5)?);
        if off.starts_with('+') || off.starts_with('-') {
            format!("{head}{}:{}", &off[..3], &off[3..]).parse().ok()
        } else {
            None
        }
    })
}

/// Map one `/search/jql` issue.
#[must_use]
pub fn map_issue(site: &Site, settings: &AtlassianSettings, issue: &Value) -> Option<RemoteItem> {
    let id = issue["id"].as_str()?;
    let key = issue["key"].as_str().unwrap_or(id).to_owned();
    let f = &issue["fields"];
    let project = f["project"]["key"].as_str().map_or_else(
        || key.split('-').next().unwrap_or_default().to_owned(),
        str::to_owned,
    );
    let status_name = f["status"]["name"].as_str().unwrap_or("Unknown").to_owned();
    let category = f["status"]["statusCategory"]["key"]
        .as_str()
        .unwrap_or("new");
    let mapped = settings
        .status_override(&site.host, &project, &status_name)
        .unwrap_or_else(|| category_status(category));
    let assignee = f["assignee"]["accountId"].as_str();
    let assigned_to_me = match (&site.self_account_id, assignee) {
        (Some(me), Some(a)) => me == a,
        (_, None) => false,
        (None, Some(_)) => true,
    };
    Some(RemoteItem {
        remote_id: remote_id(site, id),
        key: Some(key.clone()),
        title: f["summary"].as_str().unwrap_or_default().to_owned(),
        body: adf_to_text(&f["description"]),
        url: Some(format!("{}/browse/{key}", site.url.trim_end_matches('/'))),
        remote_status: status_name,
        mapped_status: mapped,
        priority: priority(f["priority"]["name"].as_str()),
        due_at: due_at(f["duedate"].as_str()),
        labels: f["labels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        scope: format!("{}/{project}", site.name),
        assigned_to_me,
        etag: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jql_building() {
        assert_eq!(
            strip_order_by(
                "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC"
            ),
            "assignee = currentUser() AND statusCategory != Done"
        );
        let j = incremental_jql(
            muster_core::atlassian_config::DEFAULT_JQL,
            &["10001".into(), "10002".into()],
            "2026/12/18 09:55",
        );
        assert_eq!(
            j,
            "((assignee = currentUser() AND statusCategory != Done) OR id in (10001, 10002)) AND updated >= \"2026/12/18 09:55\" ORDER BY updated ASC"
        );
        assert!(
            incremental_jql("order by key", &[], "x").starts_with("(assignee = currentUser())")
        );
    }

    #[test]
    fn cursor_overlaps_five_minutes_in_the_user_time_zone() {
        let ts: Timestamp = "2026-12-18T10:00:30Z".parse().unwrap();
        assert_eq!(jql_cursor(ts, None), "2026/12/18 09:55");
        assert_eq!(jql_cursor(ts, Some("Europe/Berlin")), "2026/12/18 10:55");
        assert_eq!(jql_cursor(ts, Some("Not/AZone")), "2026/12/18 09:55");
        let c = SiteCursors {
            sites: [("c1".to_owned(), ts.to_string())].into_iter().collect(),
        };
        assert_eq!(SiteCursors::parse(Some(&c.encode())).get("c1"), Some(ts));
        assert_eq!(SiteCursors::parse(Some("garbage")), SiteCursors::default());
    }

    #[test]
    fn parses_jira_timestamps_and_ids() {
        assert_eq!(
            parse_updated("2026-12-18T10:00:00.000+0000"),
            "2026-12-18T10:00:00Z".parse().ok()
        );
        assert_eq!(
            parse_updated("2026-12-18T12:00:00.000+0200"),
            "2026-12-18T10:00:00Z".parse().ok()
        );
        assert_eq!(split_remote_id("cloud-1/10001"), Some(("cloud-1", "10001")));
        assert_eq!(split_remote_id("10001"), None);
        assert_eq!(target_category(TaskStatus::Waiting), "indeterminate");
        assert_eq!(target_category(TaskStatus::Cancelled), "done");
        assert_eq!(category_status("new"), TaskStatus::Todo);
    }
}
