//! Home `jira` widget data (SPEC §7.2; ticket 20): the per-account cache that each Jira sync
//! writes to `atlassian_widget_cache` (open issues from the account's widget JQL plus sprint
//! progress), loaded with every store snapshot so the widget renders offline.

use jiff::Timestamp;
use muster_store::{AtlassianRepo, StoreError};
use serde_json::Value;

/// One open issue of the widget list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JiraIssueRow {
    pub key: String,
    pub summary: String,
    pub status: String,
    /// `new`, `indeterminate` or `done`.
    pub category: String,
    pub priority: Option<String>,
    pub site: String,
}

/// Progress of the active sprint (issues assigned to the user).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SprintRow {
    pub name: String,
    /// End date (`YYYY-MM-DD`).
    pub end: Option<String>,
    pub todo: u64,
    pub in_progress: u64,
    pub done: u64,
}

impl SprintRow {
    /// Issues in the sprint.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.todo + self.in_progress + self.done
    }
}

/// Widget cache of one Atlassian account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JiraAccountCache {
    pub account: String,
    pub label: String,
    pub sites: Vec<String>,
    pub issues: Vec<JiraIssueRow>,
    pub sprint: Option<SprintRow>,
    pub fetched_at: Option<Timestamp>,
}

/// Every account's cache (by account id).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JiraCache {
    pub accounts: Vec<JiraAccountCache>,
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

impl JiraAccountCache {
    /// Parse one cached payload.
    #[must_use]
    pub fn from_payload(account: &str, v: &Value, updated: Timestamp) -> Self {
        let issues = v["issues"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|i| JiraIssueRow {
                        key: s(&i["key"]),
                        summary: s(&i["summary"]),
                        status: s(&i["status"]),
                        category: s(&i["category"]),
                        priority: i["priority"].as_str().map(str::to_owned),
                        site: s(&i["site"]),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let sp = &v["sprint"];
        let count = |k: &str| sp[k].as_u64().unwrap_or(0);
        let sprint = sp.is_object().then(|| SprintRow {
            name: sp["name"].as_str().unwrap_or("Sprint").to_owned(),
            end: sp["end"].as_str().map(|e| e.chars().take(10).collect()),
            todo: count("todo"),
            in_progress: count("in_progress"),
            done: count("done"),
        });
        Self {
            account: account.to_owned(),
            label: v["label"].as_str().unwrap_or(account).to_owned(),
            sites: v["sites"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            issues,
            sprint,
            fetched_at: v["fetched_at"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .or(Some(updated)),
        }
    }
}

/// Load every account's widget cache.
pub fn load(store: &muster_store::Store) -> Result<JiraCache, StoreError> {
    Ok(JiraCache {
        accounts: AtlassianRepo::widget_caches(store.connection())?
            .into_iter()
            .map(|(id, payload, at)| JiraAccountCache::from_payload(&id, &payload, at))
            .collect(),
    })
}
