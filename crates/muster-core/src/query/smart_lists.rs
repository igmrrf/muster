//! The 11 built-in smart lists (SPEC §6.5), seeded as `saved_views` rows by store migration
//! `0002_smart_lists.sql` with the fixed IDs below.

use std::fmt;
use std::str::FromStr;

use crate::entities::ViewLayout;

/// Sort key stored in `SavedView::sort_by`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SortKey {
    /// Manual fractional `position` (default).
    #[default]
    Position,
    /// Cached urgency score, highest first.
    Urgency,
    /// Due timestamp, earliest first (undated last).
    Due,
    /// Completion timestamp, most recent first.
    Completed,
    /// Priority, highest first.
    Priority,
}

impl SortKey {
    /// Canonical stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Position => "position",
            Self::Urgency => "urgency",
            Self::Due => "due",
            Self::Completed => "completed",
            Self::Priority => "priority",
        }
    }

    /// Parse an optional stored `sort_by` value, falling back to [`SortKey::Position`].
    #[must_use]
    pub fn from_stored(raw: Option<&str>) -> Self {
        raw.and_then(|s| s.parse().ok()).unwrap_or_default()
    }
}

impl fmt::Display for SortKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SortKey {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "position" | "manual" => Ok(Self::Position),
            "urgency" => Ok(Self::Urgency),
            "due" => Ok(Self::Due),
            "completed" => Ok(Self::Completed),
            "priority" => Ok(Self::Priority),
            _ => Err(()),
        }
    }
}

/// Definition of one built-in smart list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmartListDef {
    /// Fixed ULID primary key (stable across installs).
    pub id: &'static str,
    /// Exact display name (SPEC §6.5).
    pub name: &'static str,
    /// Query text in the §6.5 language.
    pub query: &'static str,
    /// Default layout.
    pub layout: ViewLayout,
    /// Default sort.
    pub sort: SortKey,
}

/// The 11 built-in smart lists in display order.
pub const BUILTIN_SMART_LISTS: [SmartListDef; 11] = [
    SmartListDef {
        id: "0000000000000000000000SV01",
        name: "Next up",
        query: "status:open -status:inbox -status:waiting -status:someday -is:blocked",
        layout: ViewLayout::List,
        sort: SortKey::Urgency,
    },
    SmartListDef {
        id: "0000000000000000000000SV02",
        name: "Today",
        query: "status:open (due:today or sched:<=today)",
        layout: ViewLayout::List,
        sort: SortKey::Urgency,
    },
    SmartListDef {
        id: "0000000000000000000000SV03",
        name: "Overdue",
        query: "is:overdue",
        layout: ViewLayout::List,
        sort: SortKey::Due,
    },
    SmartListDef {
        id: "0000000000000000000000SV04",
        name: "This week",
        query: "status:open (due:<=eow or sched:<=eow)",
        layout: ViewLayout::List,
        sort: SortKey::Due,
    },
    SmartListDef {
        id: "0000000000000000000000SV05",
        name: "Waiting",
        query: "status:waiting",
        layout: ViewLayout::List,
        sort: SortKey::Position,
    },
    SmartListDef {
        id: "0000000000000000000000SV06",
        name: "Someday",
        query: "status:someday",
        layout: ViewLayout::List,
        sort: SortKey::Position,
    },
    SmartListDef {
        id: "0000000000000000000000SV07",
        name: "No due date",
        query: "status:open -status:someday due:none",
        layout: ViewLayout::List,
        sort: SortKey::Urgency,
    },
    SmartListDef {
        id: "0000000000000000000000SV08",
        name: "Quick wins",
        query: "status:open -is:blocked est:<15m",
        layout: ViewLayout::List,
        sort: SortKey::Urgency,
    },
    SmartListDef {
        id: "0000000000000000000000SV09",
        name: "Low energy",
        query: "status:open -is:blocked energy:low",
        layout: ViewLayout::List,
        sort: SortKey::Urgency,
    },
    SmartListDef {
        id: "0000000000000000000000SV10",
        name: "Assigned to me (external)",
        query: "status:open is:assigned",
        layout: ViewLayout::List,
        sort: SortKey::Urgency,
    },
    SmartListDef {
        id: "0000000000000000000000SV11",
        name: "Recently completed",
        query: "status:done completed:>=-7d",
        layout: ViewLayout::List,
        sort: SortKey::Completed,
    },
];

/// Return `true` when `id` (a ULID string) belongs to a built-in smart list.
#[must_use]
pub fn is_builtin_smart_list(id: &str) -> bool {
    BUILTIN_SMART_LISTS
        .iter()
        .any(|def| def.id.eq_ignore_ascii_case(id))
}
