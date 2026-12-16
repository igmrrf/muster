//! Two-level `Workspace` nesting, inheritance rules, work hours, and `Context` rollup
//! (§5.3, §6.6, ADR-0001).

use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use jiff::civil::Time;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::id::WorkspaceId;

/// Ownership classification of a workspace (§5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    Personal,
    Company,
    Product,
    Client,
}

impl WorkspaceKind {
    /// Default AI privacy setting for a top-level workspace of this kind (§5.3).
    ///
    /// `company` and `client` default to `false`; `personal` and top-level `product` default to `true`.
    #[must_use]
    pub const fn default_ai_enabled(self) -> bool {
        match self {
            Self::Personal | Self::Product => true,
            Self::Company | Self::Client => false,
        }
    }

    /// Default work hours and daily focus cap for a top-level workspace of this kind (§6.6).
    #[must_use]
    pub fn default_work_hours(self) -> WorkHours {
        match self {
            Self::Personal => WorkHours::default_personal(),
            Self::Company | Self::Product | Self::Client => WorkHours::default_work(),
        }
    }
}

/// Day of the week for workspace schedules, converting losslessly with `jiff::civil::Weekday`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl From<jiff::civil::Weekday> for Weekday {
    fn from(day: jiff::civil::Weekday) -> Self {
        match day {
            jiff::civil::Weekday::Monday => Self::Mon,
            jiff::civil::Weekday::Tuesday => Self::Tue,
            jiff::civil::Weekday::Wednesday => Self::Wed,
            jiff::civil::Weekday::Thursday => Self::Thu,
            jiff::civil::Weekday::Friday => Self::Fri,
            jiff::civil::Weekday::Saturday => Self::Sat,
            jiff::civil::Weekday::Sunday => Self::Sun,
        }
    }
}

impl From<Weekday> for jiff::civil::Weekday {
    fn from(day: Weekday) -> Self {
        match day {
            Weekday::Mon => Self::Monday,
            Weekday::Tue => Self::Tuesday,
            Weekday::Wed => Self::Wednesday,
            Weekday::Thu => Self::Thursday,
            Weekday::Fri => Self::Friday,
            Weekday::Sat => Self::Saturday,
            Weekday::Sun => Self::Sunday,
        }
    }
}

/// A half-open local clock interval `[start, end)` within a single day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    pub start: Time,
    pub end: Time,
}

impl TimeWindow {
    /// Construct a validated time window where `start < end`.
    pub fn new(start: Time, end: Time) -> Result<Self, DomainError> {
        if start >= end {
            return Err(DomainError::InvalidWorkHours {
                reason: format!("window start ({start}) must be strictly before end ({end})"),
            });
        }
        Ok(Self { start, end })
    }
}

/// Scheduled working windows and daily focus cap for a single weekday (§6.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaySchedule {
    pub windows: Vec<TimeWindow>,
    /// Maximum total task time-blocks (in minutes) scheduled per day for this workspace.
    pub daily_focus_cap_min: u16,
}

/// Per-weekday working hours and daily focus caps for a workspace (§5.3, §6.6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkHours {
    pub days: BTreeMap<Weekday, DaySchedule>,
}

impl WorkHours {
    /// Default work schedule for `company` / `client` / `product`: Mon–Fri 09:00–18:00, 6h cap (§6.6).
    #[must_use]
    pub fn default_work() -> Self {
        let mut days = BTreeMap::new();
        let window = TimeWindow {
            start: Time::constant(9, 0, 0, 0),
            end: Time::constant(18, 0, 0, 0),
        };
        for day in [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ] {
            days.insert(
                day,
                DaySchedule {
                    windows: vec![window],
                    daily_focus_cap_min: 360,
                },
            );
        }
        Self { days }
    }

    /// Default schedule for `personal`: Mon–Fri 18:30–21:30 (2h cap), Sat–Sun 09:00–17:00 (4h cap) (§6.6).
    #[must_use]
    pub fn default_personal() -> Self {
        let mut days = BTreeMap::new();
        let weekday_window = TimeWindow {
            start: Time::constant(18, 30, 0, 0),
            end: Time::constant(21, 30, 0, 0),
        };
        for day in [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ] {
            days.insert(
                day,
                DaySchedule {
                    windows: vec![weekday_window],
                    daily_focus_cap_min: 120,
                },
            );
        }
        let weekend_window = TimeWindow {
            start: Time::constant(9, 0, 0, 0),
            end: Time::constant(17, 0, 0, 0),
        };
        for day in [Weekday::Sat, Weekday::Sun] {
            days.insert(
                day,
                DaySchedule {
                    windows: vec![weekend_window],
                    daily_focus_cap_min: 240,
                },
            );
        }
        Self { days }
    }

    /// Look up the schedule for a `jiff::civil::Weekday`.
    #[must_use]
    pub fn for_weekday(&self, day: jiff::civil::Weekday) -> Option<&DaySchedule> {
        self.days.get(&Weekday::from(day))
    }

    /// Validate that every configured window has `start < end`.
    pub fn validate(&self) -> Result<(), DomainError> {
        for schedule in self.days.values() {
            for window in &schedule.windows {
                TimeWindow::new(window.start, window.end)?;
            }
        }
        Ok(())
    }
}

/// Reference to an external integration account linked to a workspace (§5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedAccountRef {
    pub provider: String,
    pub account_id: String,
}

/// Effective workspace settings after applying parent inheritance and kind defaults (§5.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkspaceSettings {
    pub work_hours: WorkHours,
    pub ai_enabled: bool,
    pub ai_provider: Option<String>,
}

/// Who a piece of work is for — Personal, a company, a product, or a client (§5.3, ADR-0001).
///
/// Nesting is capped at 2 levels (`parent_id == None` for top-level, `Some(top_level_id)` for child).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub slug: String,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub kind: WorkspaceKind,
    /// Optional parent workspace (must be a top-level workspace; no grandchildren).
    pub parent_id: Option<WorkspaceId>,
    /// Explicit work hours override; `None` inherits from parent or kind default.
    pub work_hours: Option<WorkHours>,
    /// Explicit AI privacy flag override; `None` inherits from parent or kind default.
    pub ai_enabled: Option<bool>,
    /// Optional AI provider pin (e.g. `"ollama"`); `None` inherits from parent.
    pub ai_provider: Option<String>,
    /// Integration accounts linked to this workspace.
    pub linked_accounts: Vec<LinkedAccountRef>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Workspace {
    /// Construct a new top-level or child workspace with validated name and slug.
    pub fn new(
        name: impl Into<String>,
        slug: impl Into<String>,
        kind: WorkspaceKind,
        parent_id: Option<WorkspaceId>,
        now: Timestamp,
    ) -> Result<Self, DomainError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(DomainError::EmptyField {
                entity: "Workspace",
                field: "name",
            });
        }
        let slug = validate_slug(&slug.into())?;
        Ok(Self {
            id: WorkspaceId::new(),
            name,
            slug,
            color: None,
            icon: None,
            kind,
            parent_id,
            work_hours: None,
            ai_enabled: None,
            ai_provider: None,
            linked_accounts: Vec::new(),
            created_at: now,
            updated_at: now,
        })
    }

    /// Return `true` if this is a top-level workspace (no parent).
    #[must_use]
    pub const fn is_top_level(&self) -> bool {
        self.parent_id.is_none()
    }

    /// Resolve effective `work_hours`, `ai_enabled`, and `ai_provider` (§5.3, AC2).
    ///
    /// - Top-level workspace (`parent == None`): uses explicit overrides if set, otherwise falls
    ///   back to `self.kind` defaults (`company`/`client` -> `ai_enabled = false`,
    ///   `personal`/`product` -> `ai_enabled = true`).
    /// - Child workspace (`parent == Some(p)`): uses explicit overrides if set, otherwise inherits
    ///   from `p.resolve_settings(None)`.
    #[must_use]
    pub fn resolve_settings(&self, parent: Option<&Self>) -> ResolvedWorkspaceSettings {
        match parent {
            Some(parent_ws) => {
                let inherited = parent_ws.resolve_settings(None);
                ResolvedWorkspaceSettings {
                    work_hours: self.work_hours.clone().unwrap_or(inherited.work_hours),
                    ai_enabled: self.ai_enabled.unwrap_or(inherited.ai_enabled),
                    ai_provider: self.ai_provider.clone().or(inherited.ai_provider),
                }
            }
            None => ResolvedWorkspaceSettings {
                work_hours: self
                    .work_hours
                    .clone()
                    .unwrap_or_else(|| self.kind.default_work_hours()),
                ai_enabled: self
                    .ai_enabled
                    .unwrap_or_else(|| self.kind.default_ai_enabled()),
                ai_provider: self.ai_provider.clone(),
            },
        }
    }

    /// Resolve effective settings by looking up `self.parent_id` inside `all_workspaces`.
    pub fn resolve_settings_in(
        &self,
        all_workspaces: &[Self],
    ) -> Result<ResolvedWorkspaceSettings, DomainError> {
        validate_workspace_hierarchy(self, all_workspaces)?;
        let parent = self
            .parent_id
            .and_then(|pid| all_workspaces.iter().find(|w| w.id == pid));
        Ok(self.resolve_settings(parent))
    }
}

/// Validate a workspace slug (non-empty, lowercase ASCII/digits/`-`/`_`/`/`, optional leading `@`).
pub fn validate_slug(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let without_at = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if without_at.is_empty() {
        return Err(DomainError::InvalidSlug {
            value: raw.to_owned(),
            reason: "slug must not be empty".to_owned(),
        });
    }
    if without_at.starts_with('/') || without_at.ends_with('/') || without_at.contains("//") {
        return Err(DomainError::InvalidSlug {
            value: raw.to_owned(),
            reason: "slug must not have leading, trailing, or consecutive `/`".to_owned(),
        });
    }
    let normalized = without_at.to_ascii_lowercase();
    if !normalized
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '/'))
    {
        return Err(DomainError::InvalidSlug {
            value: raw.to_owned(),
            reason: "slug may only contain ASCII letters, digits, `-`, `_`, and `/`".to_owned(),
        });
    }
    Ok(normalized)
}

/// Enforce ADR-0001 two-level workspace nesting invariant (AC1).
///
/// Rejects:
/// - Self-parenting (`workspace.parent_id == Some(workspace.id)`)
/// - Missing parent workspace
/// - Attaching under a workspace that already has a parent (3rd level)
/// - Attaching a workspace that already has children under another parent (would create 3rd level)
pub fn validate_workspace_hierarchy(
    workspace: &Workspace,
    existing_workspaces: &[Workspace],
) -> Result<(), DomainError> {
    let Some(parent_id) = workspace.parent_id else {
        return Ok(());
    };

    if parent_id == workspace.id {
        return Err(DomainError::WorkspaceSelfParent {
            workspace: workspace.name.clone(),
        });
    }

    let Some(parent) = existing_workspaces.iter().find(|w| w.id == parent_id) else {
        return Err(DomainError::WorkspaceParentNotFound {
            workspace: workspace.name.clone(),
            parent_id,
        });
    };

    if parent.parent_id.is_some() {
        return Err(DomainError::WorkspaceNestingTooDeep {
            workspace: workspace.name.clone(),
            parent: parent.name.clone(),
        });
    }

    let has_children = existing_workspaces
        .iter()
        .any(|w| w.id != workspace.id && w.parent_id == Some(workspace.id));
    if has_children {
        return Err(DomainError::WorkspaceNestingTooDeep {
            workspace: workspace.name.clone(),
            parent: parent.name.clone(),
        });
    }

    Ok(())
}

/// Active workspace filter controlling what the user sees (§5.3, CONTEXT.md).
///
/// Selecting a parent workspace rolls up its child workspaces; selecting a child matches only
/// that child; `Context::All` matches every workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Context {
    /// `@all` — show items from every workspace.
    #[default]
    All,
    /// Filter to a specific workspace (and its children if it is a top-level parent).
    Workspace(WorkspaceId),
}

impl Context {
    /// Return the set of workspace IDs included by this context (AC2).
    #[must_use]
    pub fn included_workspace_ids(&self, workspaces: &[Workspace]) -> HashSet<WorkspaceId> {
        match self {
            Self::All => workspaces.iter().map(|w| w.id).collect(),
            Self::Workspace(active_id) => {
                let mut ids = HashSet::new();
                ids.insert(*active_id);
                for ws in workspaces {
                    if ws.parent_id == Some(*active_id) {
                        ids.insert(ws.id);
                    }
                }
                ids
            }
        }
    }

    /// Return `true` if `workspace_id` is visible under this context (AC2).
    #[must_use]
    pub fn matches(&self, workspace_id: WorkspaceId, workspaces: &[Workspace]) -> bool {
        match self {
            Self::All => true,
            Self::Workspace(active_id) => {
                workspace_id == *active_id
                    || workspaces
                        .iter()
                        .any(|w| w.id == workspace_id && w.parent_id == Some(*active_id))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts() -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    #[test]
    fn ac1_rejects_third_level_nesting_and_self_parent() {
        let company = Workspace::new("Umbrella", "@umbrella", WorkspaceKind::Company, None, ts())
            .expect("valid top-level workspace");
        let product = Workspace::new(
            "API Service",
            "@umbrella/api-service",
            WorkspaceKind::Product,
            Some(company.id),
            ts(),
        )
        .expect("valid child workspace");
        let grandchild = Workspace::new(
            "Webhooks",
            "@umbrella/api-service/webhooks",
            WorkspaceKind::Product,
            Some(product.id),
            ts(),
        )
        .expect("construct grandchild");

        let existing = vec![company.clone(), product.clone()];
        assert!(validate_workspace_hierarchy(&product, &existing).is_ok());

        let err = validate_workspace_hierarchy(&grandchild, &existing).unwrap_err();
        assert!(matches!(err, DomainError::WorkspaceNestingTooDeep { .. }));

        // Self-parenting rejected.
        let mut self_parent = company.clone();
        self_parent.parent_id = Some(self_parent.id);
        assert!(matches!(
            validate_workspace_hierarchy(&self_parent, &existing),
            Err(DomainError::WorkspaceSelfParent { .. })
        ));

        // Reparenting an existing parent under another workspace would create a 3rd level.
        let other = Workspace::new("Other", "@other", WorkspaceKind::Company, None, ts()).unwrap();
        let mut reparented = company;
        reparented.parent_id = Some(other.id);
        let all = vec![other, product];
        assert!(matches!(
            validate_workspace_hierarchy(&reparented, &all),
            Err(DomainError::WorkspaceNestingTooDeep { .. })
        ));
    }

    #[test]
    fn ac2_inheritance_defaults_and_overrides() {
        let personal =
            Workspace::new("Personal", "@personal", WorkspaceKind::Personal, None, ts()).unwrap();
        let top_product =
            Workspace::new("Muster", "@muster", WorkspaceKind::Product, None, ts()).unwrap();
        let mut company =
            Workspace::new("Umbrella", "@umbrella", WorkspaceKind::Company, None, ts()).unwrap();
        company.ai_provider = Some("ollama".to_owned());
        let client =
            Workspace::new("Acme Corp", "@acme", WorkspaceKind::Client, None, ts()).unwrap();

        // Top-level defaults: personal & top-level product => ai=true; company & client => ai=false.
        assert!(personal.resolve_settings(None).ai_enabled);
        assert!(top_product.resolve_settings(None).ai_enabled);
        assert!(!company.resolve_settings(None).ai_enabled);
        assert!(!client.resolve_settings(None).ai_enabled);
        assert_eq!(
            personal.resolve_settings(None).work_hours,
            WorkHours::default_personal()
        );
        assert_eq!(
            company.resolve_settings(None).work_hours,
            WorkHours::default_work()
        );

        // Child product under company inherits company's ai=false, work_hours, and ai_provider.
        let mut child = Workspace::new(
            "API Service",
            "@umbrella/api-service",
            WorkspaceKind::Product,
            Some(company.id),
            ts(),
        )
        .unwrap();
        let inherited = child.resolve_settings(Some(&company));
        assert!(!inherited.ai_enabled);
        assert_eq!(inherited.ai_provider.as_deref(), Some("ollama"));
        assert_eq!(inherited.work_hours, WorkHours::default_work());

        // Child explicitly overriding work_hours, ai_enabled, and ai_provider takes precedence.
        let custom_hours = WorkHours::default_personal();
        child.work_hours = Some(custom_hours.clone());
        child.ai_enabled = Some(true);
        child.ai_provider = Some("anthropic".to_owned());
        let overridden = child.resolve_settings(Some(&company));
        assert!(overridden.ai_enabled);
        assert_eq!(overridden.ai_provider.as_deref(), Some("anthropic"));
        assert_eq!(overridden.work_hours, custom_hours);
    }

    #[test]
    fn ac2_context_parent_rollup_and_child_isolation() {
        let personal =
            Workspace::new("Personal", "@personal", WorkspaceKind::Personal, None, ts()).unwrap();
        let company =
            Workspace::new("Umbrella", "@umbrella", WorkspaceKind::Company, None, ts()).unwrap();
        let child_a = Workspace::new(
            "API Service",
            "@umbrella/api-service",
            WorkspaceKind::Product,
            Some(company.id),
            ts(),
        )
        .unwrap();
        let child_b = Workspace::new(
            "Dashboard",
            "@umbrella/dashboard",
            WorkspaceKind::Product,
            Some(company.id),
            ts(),
        )
        .unwrap();

        let workspaces = vec![
            personal.clone(),
            company.clone(),
            child_a.clone(),
            child_b.clone(),
        ];

        // Context::All includes every workspace.
        let all_ids = Context::All.included_workspace_ids(&workspaces);
        assert_eq!(all_ids.len(), 4);
        assert!(Context::All.matches(personal.id, &workspaces));
        assert!(Context::All.matches(child_a.id, &workspaces));

        // Parent context rolls up itself and both children, excluding Personal.
        let parent_ctx = Context::Workspace(company.id);
        let parent_ids = parent_ctx.included_workspace_ids(&workspaces);
        assert_eq!(parent_ids.len(), 3);
        assert!(parent_ids.contains(&company.id));
        assert!(parent_ids.contains(&child_a.id));
        assert!(parent_ids.contains(&child_b.id));
        assert!(!parent_ids.contains(&personal.id));
        assert!(parent_ctx.matches(company.id, &workspaces));
        assert!(parent_ctx.matches(child_a.id, &workspaces));
        assert!(!parent_ctx.matches(personal.id, &workspaces));

        // Child context matches ONLY itself.
        let child_ctx = Context::Workspace(child_a.id);
        let child_ids = child_ctx.included_workspace_ids(&workspaces);
        assert_eq!(child_ids.len(), 1);
        assert!(child_ids.contains(&child_a.id));
        assert!(child_ctx.matches(child_a.id, &workspaces));
        assert!(!child_ctx.matches(company.id, &workspaces));
        assert!(!child_ctx.matches(child_b.id, &workspaces));
    }
}
