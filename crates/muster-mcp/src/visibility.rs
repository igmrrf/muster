//! Which workspaces an MCP client may see (`[mcp]` in `config.toml`).
//!
//! - Neither list set: a workspace is exposed when its effective `ai_enabled` is true (its own
//!   setting, else its parent's, else the default of its kind).
//! - `allowed_workspaces` set: exactly those workspaces and their children are exposed, whatever
//!   their `ai_enabled`.
//! - `excluded_workspaces` always wins, and covers the children of an excluded workspace.
//!
//! Every tool and resource asks this module; nothing else decides what is visible. A hidden
//! workspace is treated as if it did not exist.

use std::collections::HashSet;

use muster_core::config::McpConfig;
use muster_core::{Workspace, WorkspaceId};
use muster_store::{StoreError, WorkspacesRepo};
use rusqlite::Connection;

/// Canonical form of a slug written in `[mcp]` (`@Acme` and `acme` are the same).
fn normalize(slug: &str) -> String {
    slug.trim().trim_start_matches('@').to_ascii_lowercase()
}

/// The exposed workspaces for one request.
#[derive(Debug, Clone)]
pub struct Visibility {
    all: Vec<Workspace>,
    exposed: HashSet<WorkspaceId>,
}

impl Visibility {
    /// Apply `cfg` to the full workspace list.
    #[must_use]
    pub fn resolve(cfg: &McpConfig, all: &[Workspace]) -> Self {
        let allowed: HashSet<String> = cfg
            .allowed_workspaces
            .iter()
            .map(|s| normalize(s))
            .collect();
        let excluded: HashSet<String> = cfg
            .excluded_workspaces
            .iter()
            .map(|s| normalize(s))
            .collect();
        let exposed = all
            .iter()
            .filter(|w| {
                let parent = w.parent_id.and_then(|pid| all.iter().find(|p| p.id == pid));
                let named = |set: &HashSet<String>| {
                    set.contains(&normalize(&w.slug))
                        || parent.is_some_and(|p| set.contains(&normalize(&p.slug)))
                };
                if named(&excluded) {
                    return false;
                }
                if allowed.is_empty() {
                    w.resolve_settings(parent).ai_enabled
                } else {
                    named(&allowed)
                }
            })
            .map(|w| w.id)
            .collect();
        Self {
            all: all.to_vec(),
            exposed,
        }
    }

    /// Load the workspaces and apply `cfg`.
    pub fn load(conn: &Connection, cfg: &McpConfig) -> Result<Self, StoreError> {
        Ok(Self::resolve(cfg, &WorkspacesRepo::list(conn)?))
    }

    /// Whether `id` is an exposed workspace.
    #[must_use]
    pub fn allows(&self, id: WorkspaceId) -> bool {
        self.exposed.contains(&id)
    }

    /// Exposed workspaces, in store order.
    pub fn workspaces(&self) -> impl Iterator<Item = &Workspace> {
        self.all.iter().filter(|w| self.exposed.contains(&w.id))
    }

    /// Ids of the exposed workspaces, for store queries that take a workspace scope.
    #[must_use]
    pub fn ids(&self) -> Vec<WorkspaceId> {
        self.workspaces().map(|w| w.id).collect()
    }

    /// The exposed workspace with this slug (case-insensitive, optional leading `@`).
    #[must_use]
    pub fn by_slug(&self, slug: &str) -> Option<&Workspace> {
        let wanted = normalize(slug);
        self.workspaces().find(|w| normalize(&w.slug) == wanted)
    }

    /// Slug of an exposed workspace.
    #[must_use]
    pub fn slug_of(&self, id: WorkspaceId) -> Option<&str> {
        self.workspaces()
            .find(|w| w.id == id)
            .map(|w| w.slug.as_str())
    }

    /// Slug of the exposed parent of `ws`; `None` when there is none or it is hidden.
    #[must_use]
    pub fn parent_slug(&self, ws: &Workspace) -> Option<&str> {
        ws.parent_id.and_then(|pid| self.slug_of(pid))
    }

    /// Every workspace, hidden ones included. Only for derived settings that must not change
    /// with visibility (a child's inherited work hours); never for output.
    pub(crate) fn all_unfiltered(&self) -> &[Workspace] {
        &self.all
    }
}

/// What `[mcp]` exposes, for `muster doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposure {
    /// Slugs of the exposed workspaces.
    pub exposed: Vec<String>,
    /// Number of workspaces in the database.
    pub total: usize,
    /// `allowed_workspaces` entries that match no workspace.
    pub unknown_allowed: Vec<String>,
    /// `excluded_workspaces` entries that match no workspace.
    pub unknown_excluded: Vec<String>,
}

/// Summarise what `cfg` exposes out of `all`.
#[must_use]
pub fn exposure(cfg: &McpConfig, all: &[Workspace]) -> Exposure {
    let vis = Visibility::resolve(cfg, all);
    let known: HashSet<String> = all.iter().map(|w| normalize(&w.slug)).collect();
    let unknown = |list: &[String]| {
        list.iter()
            .filter(|s| !known.contains(&normalize(s)))
            .cloned()
            .collect::<Vec<_>>()
    };
    Exposure {
        exposed: vis.workspaces().map(|w| w.slug.clone()).collect(),
        total: all.len(),
        unknown_allowed: unknown(&cfg.allowed_workspaces),
        unknown_excluded: unknown(&cfg.excluded_workspaces),
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use muster_core::WorkspaceKind;

    use super::*;

    fn ws(slug: &str, kind: WorkspaceKind, parent: Option<&Workspace>) -> Workspace {
        Workspace::new(
            slug,
            slug,
            kind,
            parent.map(|p| p.id),
            Timestamp::UNIX_EPOCH,
        )
        .unwrap()
    }

    fn fixture() -> Vec<Workspace> {
        let personal = ws("personal", WorkspaceKind::Personal, None);
        let company = ws("northwind", WorkspaceKind::Company, None);
        let child = ws("northwind/api", WorkspaceKind::Product, Some(&company));
        let product = ws("sidecar", WorkspaceKind::Product, None);
        vec![personal, company, child, product]
    }

    fn cfg(allowed: &[&str], excluded: &[&str]) -> McpConfig {
        McpConfig {
            read_only: true,
            allowed_workspaces: allowed.iter().map(|s| (*s).to_owned()).collect(),
            excluded_workspaces: excluded.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn exposed(cfg: &McpConfig, all: &[Workspace]) -> Vec<String> {
        Visibility::resolve(cfg, all)
            .workspaces()
            .map(|w| w.slug.clone())
            .collect()
    }

    #[test]
    fn default_follows_effective_ai_enabled_and_children_inherit() {
        let all = fixture();
        assert_eq!(exposed(&cfg(&[], &[]), &all), ["personal", "sidecar"]);
        // A child that turns AI on for itself is exposed although its parent is not.
        let mut all = fixture();
        all[2].ai_enabled = Some(true);
        assert_eq!(
            exposed(&cfg(&[], &[]), &all),
            ["personal", "northwind/api", "sidecar"]
        );
    }

    #[test]
    fn allow_list_exposes_exactly_the_named_workspaces_and_their_children() {
        let all = fixture();
        assert_eq!(
            exposed(&cfg(&["@Northwind"], &[]), &all),
            ["northwind", "northwind/api"]
        );
        assert_eq!(
            exposed(&cfg(&["northwind/api"], &[]), &all),
            ["northwind/api"]
        );
    }

    #[test]
    fn exclusion_beats_the_default_and_the_allow_list_and_covers_children() {
        let all = fixture();
        assert!(exposed(&cfg(&["northwind"], &["northwind"]), &all).is_empty());
        assert_eq!(
            exposed(&cfg(&["northwind"], &["northwind/api"]), &all),
            ["northwind"]
        );
        assert_eq!(exposed(&cfg(&[], &["personal"]), &all), ["sidecar"]);
    }

    #[test]
    fn exposure_reports_slugs_that_match_nothing() {
        let all = fixture();
        let e = exposure(&cfg(&["northwind", "typo"], &["gone"]), &all);
        assert_eq!(e.exposed, ["northwind", "northwind/api"]);
        assert_eq!(e.total, 4);
        assert_eq!(e.unknown_allowed, ["typo"]);
        assert_eq!(e.unknown_excluded, ["gone"]);
    }
}
