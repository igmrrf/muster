//! GitHub wire types and their mapping onto [`RemoteItem`] / the widget cache (SPEC §9.1).
//!
//! Status map: `open` → `todo` (the merge never demotes local `next` / `in_progress` /
//! `waiting` / `someday`), `closed (completed)` and merged PRs → `done`, `closed (not_planned)`,
//! duplicates and closed-unmerged PRs → `cancelled`. A review request whose PR is still open
//! but no longer asks for my review, after I submitted a review, is `reviewed` → `done`: the
//! requested work was completed remotely (SPEC §9 "Completed … remotely → done"), it was not
//! reassigned away.

use std::str::FromStr;

use jiff::Timestamp;
use muster_core::TaskStatus;
use muster_store::{CiState, GithubItem, GithubItemKind, GithubNotification};
use serde::Deserialize;
use serde_json::Value;

use crate::provider::RemoteItem;

/// `GET /search/issues` response.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchResponse {
    #[serde(default)]
    pub total_count: u64,
    #[serde(default)]
    pub items: Vec<SearchItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Label {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Milestone {
    pub due_on: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRef {
    pub merged_at: Option<String>,
}

/// One issue / PR from the search API.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchItem {
    pub node_id: String,
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub html_url: Option<String>,
    pub state: String,
    pub state_reason: Option<String>,
    #[serde(default)]
    pub labels: Vec<Label>,
    pub milestone: Option<Milestone>,
    pub repository_url: String,
    pub pull_request: Option<PullRef>,
    pub updated_at: Option<String>,
}

/// Why an item is on my list.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reasons {
    pub assigned: bool,
    pub authored: bool,
    pub review_requested: bool,
    pub mentioned: bool,
    /// An open PR I was asked to review, whose request is gone because I submitted a review.
    pub reviewed: bool,
}

impl Reasons {
    /// Merge reasons of the same item seen by several queries.
    pub fn union(&mut self, other: Self) {
        self.assigned |= other.assigned;
        self.authored |= other.authored;
        self.review_requested |= other.review_requested;
        self.mentioned |= other.mentioned;
        self.reviewed |= other.reviewed;
    }

    /// Still mine (assigned, authored, review requested, mentioned, or reviewed by me: a done
    /// review is completed work, not a reassignment).
    #[must_use]
    pub const fn any(self) -> bool {
        self.assigned || self.authored || self.review_requested || self.mentioned || self.reviewed
    }
}

/// A normalized issue / PR from search or a GraphQL lookup.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub node_id: String,
    pub repo: String,
    pub number: u64,
    pub kind: GithubItemKind,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    /// `open`, `reviewed` (open PR, my requested review submitted), `closed:completed`,
    /// `closed:not_planned`, `merged`, `closed`.
    pub remote_status: String,
    pub labels: Vec<String>,
    pub due_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub reasons: Reasons,
    pub ci: Option<CiState>,
}

fn ts(raw: Option<&str>) -> Option<Timestamp> {
    raw.and_then(|s| Timestamp::from_str(s).ok())
}

/// `https://api.github.com/repos/acme/web` → `acme/web`.
#[must_use]
pub fn repo_from_url(url: &str) -> String {
    let parts: Vec<&str> = url.trim_end_matches('/').rsplitn(3, '/').collect();
    match parts.as_slice() {
        [name, owner, ..] => format!("{owner}/{name}"),
        _ => url.to_owned(),
    }
}

/// Raw issue status (`state` + `state_reason`).
#[must_use]
pub fn issue_status(state: &str, reason: Option<&str>) -> String {
    match (
        state.to_ascii_lowercase().as_str(),
        reason.map(str::to_ascii_lowercase),
    ) {
        ("open", _) => "open".to_owned(),
        (_, Some(r)) if r == "not_planned" || r == "duplicate" => "closed:not_planned".to_owned(),
        _ => "closed:completed".to_owned(),
    }
}

/// Raw PR status.
#[must_use]
pub fn pr_status(state: &str, merged: bool) -> String {
    match state.to_ascii_lowercase().as_str() {
        "open" => "open".to_owned(),
        _ if merged => "merged".to_owned(),
        "merged" => "merged".to_owned(),
        _ => "closed".to_owned(),
    }
}

/// Local status for a raw remote status.
#[must_use]
pub fn map_status(remote_status: &str) -> TaskStatus {
    match remote_status {
        "open" => TaskStatus::Todo,
        "closed:completed" | "merged" | "reviewed" => TaskStatus::Done,
        _ => TaskStatus::Cancelled,
    }
}

impl Item {
    /// From a search hit with the query's reasons.
    #[must_use]
    pub fn from_search(s: SearchItem, reasons: Reasons) -> Self {
        let kind = if s.pull_request.is_some() {
            GithubItemKind::PullRequest
        } else {
            GithubItemKind::Issue
        };
        let remote_status = match kind {
            GithubItemKind::Issue => issue_status(&s.state, s.state_reason.as_deref()),
            GithubItemKind::PullRequest => pr_status(
                &s.state,
                s.pull_request
                    .as_ref()
                    .is_some_and(|p| p.merged_at.is_some()),
            ),
        };
        Self {
            node_id: s.node_id,
            repo: repo_from_url(&s.repository_url),
            number: s.number,
            kind,
            title: s.title,
            body: s.body.unwrap_or_default(),
            url: s.html_url,
            remote_status,
            labels: s.labels.into_iter().map(|l| l.name).collect(),
            due_at: ts(s.milestone.as_ref().and_then(|m| m.due_on.as_deref())),
            updated_at: ts(s.updated_at.as_deref()),
            reasons,
            ci: None,
        }
    }

    /// From a GraphQL `Issue` / `PullRequest` node (`None` for other / deleted nodes).
    #[must_use]
    pub fn from_node(node: &Value, viewer: &str) -> Option<Self> {
        let kind = match node["__typename"].as_str()? {
            "Issue" => GithubItemKind::Issue,
            "PullRequest" => GithubItemKind::PullRequest,
            _ => return None,
        };
        let logins = |field: &str, inner: &str| -> bool {
            node[field]["nodes"].as_array().is_some_and(|a| {
                a.iter().any(|n| {
                    let login = if inner.is_empty() {
                        &n["login"]
                    } else {
                        &n[inner]["login"]
                    };
                    login
                        .as_str()
                        .is_some_and(|l| l.eq_ignore_ascii_case(viewer))
                })
            })
        };
        let state = node["state"].as_str().unwrap_or("OPEN");
        let (remote_status, reasons) = match kind {
            GithubItemKind::Issue => (
                issue_status(state, node["stateReason"].as_str()),
                Reasons {
                    assigned: logins("assignees", ""),
                    ..Reasons::default()
                },
            ),
            GithubItemKind::PullRequest => {
                let mut status = pr_status(state, node["merged"].as_bool().unwrap_or(false));
                let mut reasons = Reasons {
                    assigned: logins("assignees", ""),
                    authored: node["author"]["login"]
                        .as_str()
                        .is_some_and(|l| l.eq_ignore_ascii_case(viewer)),
                    review_requested: logins("reviewRequests", "requestedReviewer"),
                    ..Reasons::default()
                };
                // Linked items are only looked up when no query returned them. An open PR that
                // is not mine in any other way but carries my submitted review dropped off
                // `review-requested:@me` because I reviewed it: completed, not reassigned.
                let submitted = node["viewerLatestReview"]["state"]
                    .as_str()
                    .is_some_and(|s| !s.eq_ignore_ascii_case("PENDING"));
                if status == "open" && !reasons.any() && submitted {
                    status = "reviewed".to_owned();
                    reasons.reviewed = true;
                }
                (status, reasons)
            }
        };
        Some(Self {
            node_id: node["id"].as_str()?.to_owned(),
            repo: node["repository"]["nameWithOwner"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            number: node["number"].as_u64().unwrap_or(0),
            kind,
            title: node["title"].as_str().unwrap_or_default().to_owned(),
            body: node["body"].as_str().unwrap_or_default().to_owned(),
            url: node["url"].as_str().map(str::to_owned),
            remote_status,
            labels: node["labels"]["nodes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|l| l["name"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            due_at: ts(node["milestone"]["dueOn"].as_str()),
            updated_at: ts(node["updatedAt"].as_str()),
            reasons,
            ci: None,
        })
    }

    /// `acme/web#42`.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    /// The engine-facing item.
    #[must_use]
    pub fn remote_item(&self) -> RemoteItem {
        RemoteItem {
            remote_id: self.node_id.clone(),
            key: Some(self.key()),
            title: self.title.clone(),
            body: self.body.clone(),
            url: self.url.clone(),
            remote_status: self.remote_status.clone(),
            mapped_status: map_status(&self.remote_status),
            priority: None,
            due_at: self.due_at,
            labels: self.labels.clone(),
            scope: self.repo.clone(),
            assigned_to_me: self.reasons.any(),
            etag: None,
        }
    }

    /// The widget-cache row.
    #[must_use]
    pub fn cache_row(&self, account_id: &str) -> GithubItem {
        GithubItem {
            account_id: account_id.to_owned(),
            node_id: self.node_id.clone(),
            repo: self.repo.clone(),
            number: self.number,
            kind: self.kind,
            title: self.title.clone(),
            url: self.url.clone(),
            state: if self.remote_status == "open" {
                "open".to_owned()
            } else {
                self.remote_status.clone()
            },
            assigned: self.reasons.assigned,
            authored: self.reasons.authored,
            review_requested: self.reasons.review_requested,
            mentioned: self.reasons.mentioned,
            ci: self.ci,
            updated_at: self.updated_at,
        }
    }
}

/// `GET /notifications` thread.
#[derive(Debug, Clone, Deserialize)]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub reason: String,
    pub updated_at: Option<String>,
    pub subject: Subject,
    pub repository: ThreadRepo,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Subject {
    pub title: String,
    pub url: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThreadRepo {
    pub full_name: String,
}

impl Thread {
    /// Widget-cache row.
    #[must_use]
    pub fn cache_row(&self, account_id: &str) -> GithubNotification {
        GithubNotification {
            account_id: account_id.to_owned(),
            thread_id: self.id.clone(),
            repo: self.repository.full_name.clone(),
            subject_type: self.subject.kind.clone(),
            title: self.subject.title.clone(),
            reason: self.reason.clone(),
            unread: self.unread,
            api_url: self.subject.url.clone(),
            updated_at: ts(self.updated_at.as_deref()),
        }
    }

    /// Whether the thread is about `repo#number`.
    #[must_use]
    pub fn is_about(&self, repo: &str, number: u64) -> bool {
        let Some(url) = self.subject.url.as_deref() else {
            return false;
        };
        let suffixes = [
            format!("/repos/{repo}/issues/{number}"),
            format!("/repos/{repo}/pulls/{number}"),
        ];
        self.repository.full_name.eq_ignore_ascii_case(repo)
            && suffixes.iter().any(|s| url.ends_with(s.as_str()))
    }
}

/// `GET /repos/{owner}/{repo}/commits/{ref}/check-runs` roll-up.
#[must_use]
pub fn ci_rollup(check_runs: &Value) -> Option<CiState> {
    let runs = check_runs["check_runs"].as_array()?;
    if runs.is_empty() {
        return None;
    }
    let mut pending = false;
    for r in runs {
        if r["status"].as_str() != Some("completed") {
            pending = true;
            continue;
        }
        match r["conclusion"].as_str() {
            Some("success" | "neutral" | "skipped") => {}
            _ => return Some(CiState::Failure),
        }
    }
    Some(if pending {
        CiState::Pending
    } else {
        CiState::Success
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_map() {
        assert_eq!(issue_status("open", None), "open");
        assert_eq!(
            issue_status("closed", Some("completed")),
            "closed:completed"
        );
        assert_eq!(issue_status("CLOSED", None), "closed:completed");
        assert_eq!(
            issue_status("closed", Some("not_planned")),
            "closed:not_planned"
        );
        assert_eq!(
            issue_status("CLOSED", Some("DUPLICATE")),
            "closed:not_planned"
        );
        assert_eq!(pr_status("closed", true), "merged");
        assert_eq!(pr_status("MERGED", false), "merged");
        assert_eq!(pr_status("closed", false), "closed");
        assert_eq!(map_status("open"), TaskStatus::Todo);
        assert_eq!(map_status("reviewed"), TaskStatus::Done);
        assert_eq!(map_status("merged"), TaskStatus::Done);
        assert_eq!(map_status("closed:completed"), TaskStatus::Done);
        assert_eq!(map_status("closed:not_planned"), TaskStatus::Cancelled);
        assert_eq!(map_status("closed"), TaskStatus::Cancelled);
        assert_eq!(
            repo_from_url("https://api.example.invalid/repos/acme/web"),
            "acme/web"
        );
    }

    #[test]
    fn ci_rollups() {
        let runs = |v: Value| json!({ "check_runs": v });
        assert_eq!(ci_rollup(&runs(json!([]))), None);
        assert_eq!(
            ci_rollup(&runs(
                json!([{"status":"completed","conclusion":"success"},{"status":"completed","conclusion":"skipped"}])
            )),
            Some(CiState::Success)
        );
        assert_eq!(
            ci_rollup(&runs(
                json!([{"status":"in_progress"},{"status":"completed","conclusion":"success"}])
            )),
            Some(CiState::Pending)
        );
        assert_eq!(
            ci_rollup(&runs(
                json!([{"status":"in_progress"},{"status":"completed","conclusion":"failure"}])
            )),
            Some(CiState::Failure)
        );
    }

    #[test]
    fn graphql_node_reasons() {
        let pr = json!({
            "__typename": "PullRequest", "id": "PR_9", "number": 9, "title": "T", "state": "OPEN",
            "merged": false, "repository": {"nameWithOwner": "acme/api"},
            "author": {"login": "someone"}, "assignees": {"nodes": []},
            "reviewRequests": {"nodes": [{"requestedReviewer": {"login": "Me"}}]},
            "labels": {"nodes": [{"name": "bug"}]}, "milestone": {"dueOn": "2027-02-01T00:00:00Z"}
        });
        let it = Item::from_node(&pr, "me").unwrap();
        assert!(it.reasons.review_requested && !it.reasons.authored);
        assert_eq!(it.labels, vec!["bug"]);
        assert!(it.due_at.is_some());
        assert!(it.remote_item().assigned_to_me);
        let issue = json!({"__typename": "Issue", "id": "I_1", "state": "OPEN",
            "assignees": {"nodes": [{"login": "other"}]}, "repository": {"nameWithOwner": "acme/web"}});
        assert!(
            !Item::from_node(&issue, "me")
                .unwrap()
                .remote_item()
                .assigned_to_me
        );
        assert!(Item::from_node(&Value::Null, "me").is_none());
    }

    #[test]
    fn submitted_review_on_an_open_pr_that_is_otherwise_not_mine_is_reviewed() {
        let pr = |author: &str, assignee: &str, state: &str, review: Value| {
            json!({"__typename": "PullRequest", "id": "PR_1", "number": 1, "state": state,
                "merged": state == "MERGED", "repository": {"nameWithOwner": "acme/web"},
                "author": {"login": author}, "assignees": {"nodes": [{"login": assignee}]},
                "reviewRequests": {"nodes": []}, "viewerLatestReview": review})
        };
        let approved = json!({"state": "APPROVED"});
        let it = Item::from_node(&pr("x", "y", "OPEN", approved.clone()), "me").unwrap();
        assert_eq!(it.remote_status, "reviewed");
        assert!(it.reasons.reviewed && it.remote_item().assigned_to_me);
        assert_eq!(it.remote_item().mapped_status, TaskStatus::Done);
        assert_eq!(it.cache_row("work").state, "reviewed");
        // Still mine some other way: stays open.
        for (author, assignee) in [("me", "y"), ("x", "me")] {
            let it =
                Item::from_node(&pr(author, assignee, "OPEN", approved.clone()), "me").unwrap();
            assert_eq!(it.remote_status, "open", "{author}/{assignee}");
            assert!(!it.reasons.reviewed);
        }
        // Merged / closed PRs keep their own status.
        let it = Item::from_node(&pr("x", "y", "MERGED", approved), "me").unwrap();
        assert_eq!(it.remote_status, "merged");
        // No review, or only a pending (unsubmitted) one: reassigned away.
        for review in [Value::Null, json!({"state": "PENDING"})] {
            let it = Item::from_node(&pr("x", "y", "OPEN", review), "me").unwrap();
            assert_eq!(it.remote_status, "open");
            assert!(!it.remote_item().assigned_to_me);
        }
    }
}
