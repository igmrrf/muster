//! Workspace mapping & Inbox auto-accept (SPEC §9 "Workspace mapping & Inbox auto-accept").
//!
//! Each account has ordered, first-match routing rules matched against an item's scope (repo
//! glob, team key, `site/PROJECT`). The winning rule names a workspace (falling back to the
//! account's `default_workspace`, then `personal`), an optional project and category, and
//! `auto_accept` (default `false`). New items land in Inbox unless `auto_accept` is on; items
//! triaged out of Inbox are never pulled back into it.

use muster_core::{AccountConfig, RouteRuleConfig, TaskStatus};

/// Workspace slug used when neither a rule nor the account names one.
pub const FALLBACK_WORKSPACE: &str = "personal";

/// Where a remote item goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub workspace: String,
    pub project: Option<String>,
    pub category: Option<String>,
    pub auto_accept: bool,
    /// Index of the matching rule (`None` = account default).
    pub rule: Option<usize>,
}

/// Case-insensitive glob where `*` matches any run of characters (including `/`).
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == t[ti] || p[pi] == '?') {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// First matching rule for `scope`, else the account default.
#[must_use]
pub fn route(account: &AccountConfig, scope: &str) -> Route {
    let default_ws = account
        .default_workspace
        .clone()
        .unwrap_or_else(|| FALLBACK_WORKSPACE.to_owned());
    match account
        .rules
        .iter()
        .enumerate()
        .find(|(_, r)| glob_match(&r.pattern, scope))
    {
        Some((i, rule)) => route_from(rule, &default_ws, Some(i)),
        None => Route {
            workspace: default_ws,
            project: None,
            category: None,
            auto_accept: false,
            rule: None,
        },
    }
}

fn route_from(rule: &RouteRuleConfig, default_ws: &str, idx: Option<usize>) -> Route {
    Route {
        workspace: rule
            .workspace
            .clone()
            .unwrap_or_else(|| default_ws.to_owned()),
        project: rule.project.clone(),
        category: rule.category.clone(),
        auto_accept: rule.auto_accept,
        rule: idx,
    }
}

/// Status for a newly discovered item: Inbox unless the route auto-accepts, in which case the
/// mapped working status (`todo` / `in_progress` / `waiting`; other statuses enter as `todo`).
/// Returns `None` when the item is already closed remotely (nothing to import).
#[must_use]
pub fn initial_status(route: &Route, mapped: TaskStatus) -> Option<TaskStatus> {
    if !mapped.is_open() {
        return None;
    }
    if !route.auto_accept {
        return Some(TaskStatus::Inbox);
    }
    Some(match mapped {
        TaskStatus::InProgress | TaskStatus::Waiting | TaskStatus::Todo => mapped,
        _ => TaskStatus::Todo,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str, ws: Option<&str>, auto: bool) -> RouteRuleConfig {
        RouteRuleConfig {
            pattern: pattern.to_owned(),
            workspace: ws.map(str::to_owned),
            project: None,
            category: Some("Reviews".to_owned()),
            auto_accept: auto,
        }
    }

    #[test]
    fn globs() {
        assert!(glob_match("acme/*", "acme/web"));
        assert!(glob_match("ACME/*", "acme/web"));
        assert!(!glob_match("acme/*", "other/web"));
        assert!(glob_match("*", "anything/at/all"));
        assert!(glob_match("ENG", "eng"));
        assert!(!glob_match("ENG", "ENG-1"));
        assert!(glob_match("site-a/*", "site-a/PROJ"));
        assert!(glob_match("*/docs", "acme/docs"));
    }

    #[test]
    fn first_match_wins_and_falls_back() {
        let account = AccountConfig {
            default_workspace: Some("acme".to_owned()),
            rules: vec![
                rule("acme/secret*", Some("client-a"), true),
                rule("acme/*", None, false),
                rule("*", Some("sideproj"), true),
            ],
            ..AccountConfig::default()
        };
        let r = route(&account, "acme/secret-api");
        assert_eq!(
            (r.workspace.as_str(), r.rule, r.auto_accept),
            ("client-a", Some(0), true)
        );
        // Second rule has no workspace: account default.
        let r = route(&account, "acme/web");
        assert_eq!((r.workspace.as_str(), r.rule), ("acme", Some(1)));
        assert_eq!(r.category.as_deref(), Some("Reviews"));
        let r = route(&account, "zeta/x");
        assert_eq!((r.workspace.as_str(), r.rule), ("sideproj", Some(2)));
        // No rules, no default: personal.
        let bare = AccountConfig::default();
        let r = route(&bare, "acme/web");
        assert_eq!(
            (r.workspace.as_str(), r.rule, r.auto_accept),
            ("personal", None, false)
        );
    }

    #[test]
    fn auto_accept_false_lands_in_inbox() {
        let inbox = Route {
            workspace: "acme".into(),
            project: None,
            category: None,
            auto_accept: false,
            rule: None,
        };
        let auto = Route {
            auto_accept: true,
            ..inbox.clone()
        };
        assert_eq!(
            initial_status(&inbox, TaskStatus::InProgress),
            Some(TaskStatus::Inbox)
        );
        assert_eq!(
            initial_status(&auto, TaskStatus::InProgress),
            Some(TaskStatus::InProgress)
        );
        assert_eq!(
            initial_status(&auto, TaskStatus::Waiting),
            Some(TaskStatus::Waiting)
        );
        assert_eq!(
            initial_status(&auto, TaskStatus::Next),
            Some(TaskStatus::Todo)
        );
        assert_eq!(initial_status(&auto, TaskStatus::Done), None);
        assert_eq!(initial_status(&inbox, TaskStatus::Cancelled), None);
    }
}
