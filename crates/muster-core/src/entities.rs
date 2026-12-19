//! Supporting domain entities (§5.1, §5.6): Project, Category, Tag, TimeEntry, Event,
//! FeedSource, FeedItem, Summary, SavedView, Template, Habit, JournalEntry, AuditLog,
//! TaskNote, and AttachmentRef.

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::id::{
    AttachmentId, AuditLogId, CategoryId, EventId, FeedItemId, FeedSourceId, HabitId,
    JournalEntryId, NoteId, ProjectId, SavedViewId, SummaryId, TagId, TaskId, TemplateId,
    TimeEntryId, WorkspaceId,
};
use crate::position::DEFAULT_STEP;

// ---------------------------------------------------------------------------
// Project
// ---------------------------------------------------------------------------

/// A finite, named initiative inside one workspace that groups related tasks (§5.1, §5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub workspace_id: WorkspaceId,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub archived: bool,
    pub position: f64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

// ---------------------------------------------------------------------------
// Category
// ---------------------------------------------------------------------------

/// Activity category describing how a task is carried out (0..1 per task; §5.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Category {
    pub id: CategoryId,
    pub name: String,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub position: f64,
}

/// Seeded default category definitions shipped in v1 (§5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategorySeed {
    pub name: &'static str,
    pub color: &'static str,
    pub icon: &'static str,
}

/// The 8 seeded default categories from SPEC §5.6.
pub const SEEDED_CATEGORIES: [CategorySeed; 8] = [
    CategorySeed {
        name: "Technical",
        color: "blue",
        icon: "󰆍",
    },
    CategorySeed {
        name: "Research",
        color: "purple",
        icon: "󰍉",
    },
    CategorySeed {
        name: "Reviews",
        color: "cyan",
        icon: "󰓂",
    },
    CategorySeed {
        name: "Meetings",
        color: "yellow",
        icon: "󰃭",
    },
    CategorySeed {
        name: "Admin",
        color: "gray",
        icon: "󰈙",
    },
    CategorySeed {
        name: "Errand",
        color: "orange",
        icon: "󰄬",
    },
    CategorySeed {
        name: "Health",
        color: "green",
        icon: "󰣐",
    },
    CategorySeed {
        name: "Finance",
        color: "emerald",
        icon: "󰆬",
    },
];

impl Category {
    /// Materialize the 8 seeded default categories with freshly generated IDs.
    #[must_use]
    pub fn seeded_defaults() -> Vec<Self> {
        SEEDED_CATEGORIES
            .iter()
            .enumerate()
            .map(|(idx, seed)| Self {
                id: CategoryId::new(),
                name: seed.name.to_owned(),
                color: Some(seed.color.to_owned()),
                icon: Some(seed.icon.to_owned()),
                position: ((idx + 1) as f64) * DEFAULT_STEP,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Tag
// ---------------------------------------------------------------------------

/// Free-form domain/topic label about a task (M:N, case-insensitive, `/` hierarchy; §5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub id: TagId,
    /// Normalized lowercase tag name (e.g. `"onboarding"`, `"area/sub"`).
    pub name: String,
    pub color: Option<String>,
}

impl Tag {
    /// Create a validated, normalized tag.
    pub fn new(raw_name: &str, color: Option<String>) -> Result<Self, DomainError> {
        let name = Self::normalize_name(raw_name)?;
        Ok(Self {
            id: TagId::new(),
            name,
            color,
        })
    }

    /// Normalize and validate a tag name (strip leading `#`, trim, lowercase, validate `/` hierarchy).
    pub fn normalize_name(raw: &str) -> Result<String, DomainError> {
        let trimmed = raw.trim();
        let stripped = trimmed.strip_prefix('#').unwrap_or(trimmed).trim();
        if stripped.is_empty() {
            return Err(DomainError::InvalidTagName {
                value: raw.to_owned(),
                reason: "tag name must not be empty".to_owned(),
            });
        }
        if stripped.starts_with('/') || stripped.ends_with('/') {
            return Err(DomainError::InvalidTagName {
                value: raw.to_owned(),
                reason: "tag hierarchy must not start or end with `/`".to_owned(),
            });
        }

        let normalized = stripped.to_ascii_lowercase();
        for segment in normalized.split('/') {
            if segment.is_empty() {
                return Err(DomainError::InvalidTagName {
                    value: raw.to_owned(),
                    reason: "tag hierarchy must not contain empty segments (`//`)".to_owned(),
                });
            }
            if segment.chars().any(char::is_whitespace) {
                return Err(DomainError::InvalidTagName {
                    value: raw.to_owned(),
                    reason: "tag segments must not contain whitespace".to_owned(),
                });
            }
        }
        Ok(normalized)
    }

    /// Return hierarchical path segments (e.g. `"area/sub"` -> `["area", "sub"]`).
    #[must_use]
    pub fn segments(&self) -> Vec<&str> {
        self.name.split('/').collect()
    }

    /// Return the parent tag path if hierarchical (e.g. `"area/sub"` -> `Some("area")`).
    #[must_use]
    pub fn parent_name(&self) -> Option<&str> {
        self.name.rsplit_once('/').map(|(parent, _)| parent)
    }

    /// Return `true` if this tag matches `prefix` exactly or is a descendant under `prefix/`.
    #[must_use]
    pub fn matches_prefix(&self, prefix: &str) -> bool {
        let Ok(norm_prefix) = Self::normalize_name(prefix) else {
            return false;
        };
        if self.name == norm_prefix {
            return true;
        }
        self.name
            .strip_prefix(&norm_prefix)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

// ---------------------------------------------------------------------------
// TaskNote & AttachmentRef
// ---------------------------------------------------------------------------

/// Markdown note attached to a task (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskNote {
    pub id: NoteId,
    pub task_id: TaskId,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Kind of external reference attached to a task (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Link,
    File,
}

/// Link or local file reference attached to a task (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub id: AttachmentId,
    pub task_id: TaskId,
    pub kind: AttachmentKind,
    pub label: String,
    pub target: String,
    pub created_at: Timestamp,
}

// ---------------------------------------------------------------------------
// TimeEntry
// ---------------------------------------------------------------------------

/// How a [`TimeEntry`] was recorded (§5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeEntrySource {
    Focus,
    Manual,
    Timer,
}

/// Logged work interval against a task (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeEntry {
    pub id: TimeEntryId,
    pub task_id: TaskId,
    pub start: Timestamp,
    /// `None` while a timer or focus session is currently running.
    pub end: Option<Timestamp>,
    pub source: TimeEntrySource,
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// Event
// ---------------------------------------------------------------------------

/// Mirrored calendar event RSVP/lifecycle status (§5.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    #[default]
    Confirmed,
    Tentative,
    Cancelled,
}

/// Whether a calendar event marks time as busy (`Opaque`) or free (`Transparent`) (§6.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventTransparency {
    #[default]
    Opaque,
    Transparent,
}

/// Attendee entry on a calendar event (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAttendee {
    pub email: String,
    pub name: Option<String>,
    pub response_status: Option<String>,
}

/// Mirrored calendar event (§5.6, §6.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: EventId,
    pub workspace_id: WorkspaceId,
    pub calendar_id: String,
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
    pub blocks_planner: bool,
    pub linked_task_id: Option<TaskId>,
    pub updated_at: Timestamp,
    /// Shown on Calendar / Today (its calendar's `visible` flag, §8.2). Hidden events still
    /// count as busy for the planner when `blocks_planner` is set.
    #[serde(default = "event_visible_default")]
    pub visible: bool,
}

const fn event_visible_default() -> bool {
    true
}

impl Event {
    /// Whether this event makes its time busy (§6.6): `blocks_planner`, not cancelled and not
    /// transparent. The planner and the AI privacy guard share this rule.
    #[must_use]
    pub fn blocks_time(&self) -> bool {
        self.blocks_planner
            && self.status != EventStatus::Cancelled
            && self.transparency != EventTransparency::Transparent
    }
}

// ---------------------------------------------------------------------------
// FeedSource & FeedItem
// ---------------------------------------------------------------------------

/// Protocol/preset type for a configured feed source (§5.1, §7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedSourceKind {
    Aggregator,
    Rss,
    Atom,
    JsonFeed,
    GithubTrending,
    GithubReleases,
}

/// External news or discovery stream supplying [`FeedItem`] entries (§5.1, §7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSource {
    pub id: FeedSourceId,
    pub name: String,
    pub kind: FeedSourceKind,
    pub url: String,
    pub enabled: bool,
    pub refresh_interval_sec: Option<u64>,
    pub etag: Option<String>,
    pub last_fetched_at: Option<Timestamp>,
}

/// News or discovery entry pulled from one or more feed sources (§5.1, §7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedItem {
    pub id: FeedItemId,
    pub source_id: FeedSourceId,
    pub canonical_url: String,
    pub title: String,
    pub author: Option<String>,
    pub published_at: Option<Timestamp>,
    pub fetched_at: Timestamp,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub score: Option<i64>,
    pub comments_url: Option<String>,
    pub is_read: bool,
    pub is_saved: bool,
    pub is_muted: bool,
}

// ---------------------------------------------------------------------------
// Summary
// ---------------------------------------------------------------------------

/// Period/template kind of a generated summary (§5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryKind {
    Daily,
    Weekly,
    Standup,
    Custom,
}

/// Provenance of a generated summary (`template` or `ai:<model>`; §5.6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryGenerator {
    Template,
    Ai { model: String },
}

impl fmt::Display for SummaryGenerator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Template => f.write_str("template"),
            Self::Ai { model } => write!(f, "ai:{model}"),
        }
    }
}

/// Generated daily, weekly, standup, or custom summary (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: SummaryId,
    pub kind: SummaryKind,
    pub period_start: Date,
    pub period_end: Date,
    pub workspace_id: Option<WorkspaceId>,
    pub body: String,
    pub generated_by: SummaryGenerator,
    pub created_at: Timestamp,
}

// ---------------------------------------------------------------------------
// SavedView, Template, Habit, JournalEntry
// ---------------------------------------------------------------------------

/// Display layout for a saved view (§5.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewLayout {
    #[default]
    List,
    Board,
    Tree,
    Calendar,
}

/// User-saved query + layout preset (§5.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedView {
    pub id: SavedViewId,
    pub name: String,
    pub query: String,
    pub layout: ViewLayout,
    pub group_by: Option<String>,
    pub sort_by: Option<String>,
    pub pinned_to_home: bool,
    pub position: f64,
}

/// Reusable task or project template with placeholder variables (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub id: TemplateId,
    pub name: String,
    pub description: String,
    pub payload_json: String,
    pub created_at: Timestamp,
}

/// Recurring habit tracked with check-ins (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Habit {
    pub id: HabitId,
    pub name: String,
    pub rrule: String,
    pub target_per_period: u32,
    pub created_at: Timestamp,
}

/// Daily Markdown journal entry (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub id: JournalEntryId,
    pub date: Date,
    pub body: String,
    pub mood: Option<String>,
    pub updated_at: Timestamp,
}

// ---------------------------------------------------------------------------
// AuditLog
// ---------------------------------------------------------------------------

/// Actor responsible for a persisted mutation (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditActor {
    User,
    Sync { provider: String },
    Ai,
    Mcp,
}

impl fmt::Display for AuditActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User => f.write_str("user"),
            Self::Sync { provider } => write!(f, "sync:{provider}"),
            Self::Ai => f.write_str("ai"),
            Self::Mcp => f.write_str("mcp"),
        }
    }
}

impl FromStr for AuditActor {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed == "user" {
            return Ok(Self::User);
        }
        if trimmed == "ai" {
            return Ok(Self::Ai);
        }
        if trimmed == "mcp" {
            return Ok(Self::Mcp);
        }
        if let Some(provider) = trimmed.strip_prefix("sync:")
            && !provider.trim().is_empty()
        {
            return Ok(Self::Sync {
                provider: provider.trim().to_owned(),
            });
        }
        Err(DomainError::InvalidAuditActor {
            value: s.to_owned(),
        })
    }
}

/// Immutable mutation log entry retained for 90 days (§5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLog {
    pub id: AuditLogId,
    pub entity_type: String,
    pub entity_id: String,
    pub field: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub actor: AuditActor,
    pub timestamp: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_categories_match_spec_count_and_names() {
        let cats = Category::seeded_defaults();
        assert_eq!(cats.len(), 8);
        let names: Vec<&str> = cats.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Technical",
                "Research",
                "Reviews",
                "Meetings",
                "Admin",
                "Errand",
                "Health",
                "Finance"
            ]
        );
    }

    #[test]
    fn tag_normalization_and_hierarchy() {
        let tag = Tag::new("  #Area/Sub-Topic  ", None).unwrap();
        assert_eq!(tag.name, "area/sub-topic");
        assert_eq!(tag.segments(), vec!["area", "sub-topic"]);
        assert_eq!(tag.parent_name(), Some("area"));
        assert!(tag.matches_prefix("AREA"));
        assert!(tag.matches_prefix("#area/sub-topic"));
        assert!(!tag.matches_prefix("ar"));

        assert!(Tag::normalize_name("").is_err());
        assert!(Tag::normalize_name("/leading").is_err());
        assert!(Tag::normalize_name("trailing/").is_err());
        assert!(Tag::normalize_name("a//b").is_err());
        assert!(Tag::normalize_name("has space").is_err());
    }

    #[test]
    fn audit_actor_roundtrip() {
        assert_eq!(AuditActor::User.to_string(), "user");
        assert_eq!("user".parse::<AuditActor>().unwrap(), AuditActor::User);
        let sync = AuditActor::Sync {
            provider: "github".to_owned(),
        };
        assert_eq!(sync.to_string(), "sync:github");
        assert_eq!("sync:github".parse::<AuditActor>().unwrap(), sync);
        assert_eq!("ai".parse::<AuditActor>().unwrap(), AuditActor::Ai);
        assert_eq!("mcp".parse::<AuditActor>().unwrap(), AuditActor::Mcp);
        assert!("sync:".parse::<AuditActor>().is_err());
        assert!("unknown".parse::<AuditActor>().is_err());
    }
}
