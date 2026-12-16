//! Strongly typed ULID-backed entity identifiers and short per-DB display IDs (§5.2).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::error::DomainError;

macro_rules! define_ulid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Ulid);

        impl $name {
            /// Generate a new random, monotonically sortable ULID identifier.
            #[must_use]
            pub fn new() -> Self {
                Self(Ulid::generate())
            }

            /// Wrap an existing [`Ulid`].
            #[must_use]
            pub const fn from_ulid(ulid: Ulid) -> Self {
                Self(ulid)
            }

            /// Construct deterministically from millisecond timestamp and random bits.
            #[must_use]
            pub const fn from_parts(timestamp_ms: u64, random: u128) -> Self {
                Self(Ulid::from_parts(timestamp_ms, random))
            }

            /// Return the underlying [`Ulid`].
            #[must_use]
            pub const fn as_ulid(&self) -> Ulid {
                self.0
            }

            /// Parse a canonical 26-character ULID string.
            pub fn parse(value: &str) -> Result<Self, DomainError> {
                Ulid::from_string(value)
                    .map(Self)
                    .map_err(|err| DomainError::InvalidId {
                        kind: stringify!($name),
                        value: value.to_owned(),
                        reason: err.to_string(),
                    })
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = DomainError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::parse(s)
            }
        }

        impl From<Ulid> for $name {
            fn from(value: Ulid) -> Self {
                Self(value)
            }
        }

        impl From<$name> for Ulid {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

define_ulid_id!(
    /// Unique identifier for a [`crate::task::Task`].
    TaskId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::workspace::Workspace`].
    WorkspaceId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::Project`].
    ProjectId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::Category`].
    CategoryId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::Tag`].
    TagId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::recurrence::RecurrenceSeries`].
    SeriesId
);
define_ulid_id!(
    /// Unique identifier for a calendar [`crate::entities::Event`].
    EventId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::TimeEntry`].
    TimeEntryId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::FeedSource`].
    FeedSourceId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::FeedItem`].
    FeedItemId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::Summary`].
    SummaryId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::SavedView`].
    SavedViewId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::Template`].
    TemplateId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::Habit`].
    HabitId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::JournalEntry`].
    JournalEntryId
);
define_ulid_id!(
    /// Unique identifier for an [`crate::entities::AuditLog`] record.
    AuditLogId
);
define_ulid_id!(
    /// Unique identifier for a [`crate::entities::TaskNote`].
    NoteId
);
define_ulid_id!(
    /// Unique identifier for an [`crate::entities::AttachmentRef`].
    AttachmentId
);

/// Short per-database display sequence identifier for tasks (`#1`, `#123`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DisplayId(u64);

impl DisplayId {
    /// Construct a display ID from a positive sequence number.
    pub fn new(value: u64) -> Result<Self, DomainError> {
        if value == 0 {
            return Err(DomainError::InvalidId {
                kind: "DisplayId",
                value: "0".to_owned(),
                reason: "display sequence number must be >= 1".to_owned(),
            });
        }
        Ok(Self(value))
    }

    /// Return the underlying positive integer value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for DisplayId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

impl FromStr for DisplayId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
        let parsed = digits
            .parse::<u64>()
            .map_err(|err| DomainError::InvalidId {
                kind: "DisplayId",
                value: s.to_owned(),
                reason: err.to_string(),
            })?;
        Self::new(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_ids_roundtrip_string_and_serde() {
        let id = TaskId::new();
        let s = id.to_string();
        assert_eq!(s.len(), 26);
        assert_eq!(TaskId::parse(&s).unwrap(), id);

        let json = serde_json::to_string(&id).unwrap();
        let decoded: TaskId = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, id);
    }

    #[test]
    fn invalid_ulid_returns_typed_error() {
        let err = WorkspaceId::parse("not-a-ulid").unwrap_err();
        assert!(matches!(
            err,
            DomainError::InvalidId {
                kind: "WorkspaceId",
                ..
            }
        ));
    }

    #[test]
    fn display_id_formats_and_parses() {
        let id = DisplayId::new(42).unwrap();
        assert_eq!(id.to_string(), "#42");
        assert_eq!("#42".parse::<DisplayId>().unwrap(), id);
        assert_eq!("42".parse::<DisplayId>().unwrap(), id);
        assert!(DisplayId::new(0).is_err());
        assert!("#0".parse::<DisplayId>().is_err());
        assert!("#abc".parse::<DisplayId>().is_err());
    }
}
