//! Filter / query language (SPEC §6.5): typed AST, parser, and pure in-memory evaluator.
//!
//! The same [`Query`] AST powers saved views / smart lists, the TUI `/` live filter, the CLI, and
//! MCP. `muster-store` compiles the AST to parameterised SQL (+ FTS5) and is differential-tested
//! against [`Query::matches`], so both paths agree on semantics.
//!
//! ```text
//! status:open @acme +payments #review due:<=eow -#someday
//! priority:>=high and (due:today or sched:today)
//! ext:github is:assigned updated:>-2d
//! text:"webhook"  est:<30m  energy:low
//! ```
//!
//! Grammar (juxtaposition is an implicit `and`; `and` binds tighter than `or`):
//!
//! ```text
//! query   := or?
//! or      := and ( "or" and )*
//! and     := unary ( "and"? unary )*
//! unary   := ( "-" | "not" ) unary | primary
//! primary := "(" or ")" | term
//! term    := field op value | @ws | +project | #tag | ^category | word | "phrase"
//! op      := ":" | ":>" | ":<" | ":>=" | ":<="
//! ```
//!
//! All date comparisons are calendar-date granular in the caller-supplied time zone.

mod eval;
mod parser;
mod smart_lists;

#[cfg(test)]
mod tests;

use std::fmt;

use jiff::ToSpan;
use jiff::civil::Date;
use thiserror::Error;

use crate::status::TaskStatus;
use crate::task::{Energy, Priority};

pub use eval::{EvalContext, folded_text_tokens, text_matches, text_tokens};
pub use parser::{MAX_QUERY_DEPTH, MAX_QUERY_LEN, parse_query};
pub use smart_lists::{BUILTIN_SMART_LISTS, SmartListDef, SortKey, is_builtin_smart_list};

/// A parsed query. An empty query (`expr == None`) matches every task.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    /// Root expression, or `None` for the empty (match-all) query.
    pub expr: Option<Expr>,
}

impl Query {
    /// The empty query that matches everything.
    #[must_use]
    pub const fn all() -> Self {
        Self { expr: None }
    }

    /// Return `true` when this query has no constraints.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.expr.is_none()
    }

    /// Return `true` when any predicate constrains task status or completion (`status:` /
    /// `st:` or `completed:`), so callers can stop hiding done / cancelled tasks by default.
    #[must_use]
    pub fn constrains_status(&self) -> bool {
        fn walk(expr: &Expr) -> bool {
            match expr {
                Expr::And(items) | Expr::Or(items) => items.iter().any(walk),
                Expr::Not(inner) => walk(inner),
                Expr::Pred(Predicate::Status(_) | Predicate::Date(DateField::Completed, _)) => true,
                Expr::Pred(_) => false,
            }
        }
        self.expr.as_ref().is_some_and(walk)
    }

    /// Combine two queries with a logical `and` (either side may be empty).
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        match (self.expr, other.expr) {
            (None, rhs) => Self { expr: rhs },
            (lhs, None) => Self { expr: lhs },
            (Some(a), Some(b)) => Self {
                expr: Some(Expr::And(vec![a, b])),
            },
        }
    }
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.expr {
            Some(expr) => fmt::Display::fmt(expr, f),
            None => Ok(()),
        }
    }
}

/// Boolean expression tree. `And` / `Or` always hold at least two operands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// All operands must match.
    And(Vec<Expr>),
    /// At least one operand must match.
    Or(Vec<Expr>),
    /// Logical negation (`-term`, `-( ... )`, `not term`).
    Not(Box<Expr>),
    /// A single field predicate.
    Pred(Predicate),
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::And(items) => write_group(f, items, " and "),
            Self::Or(items) => write_group(f, items, " or "),
            Self::Not(inner) => write!(f, "-{inner}"),
            Self::Pred(pred) => fmt::Display::fmt(pred, f),
        }
    }
}

fn write_group(f: &mut fmt::Formatter<'_>, items: &[Expr], sep: &str) -> fmt::Result {
    f.write_str("(")?;
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            f.write_str(sep)?;
        }
        fmt::Display::fmt(item, f)?;
    }
    f.write_str(")")
}

/// Comparison operator (`:` equals, `:>`, `:<`, `:>=`, `:<=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CmpOp {
    Eq,
    Gt,
    Lt,
    Ge,
    Le,
}

impl CmpOp {
    /// Canonical operator spelling including the leading `:`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => ":",
            Self::Gt => ":>",
            Self::Lt => ":<",
            Self::Ge => ":>=",
            Self::Le => ":<=",
        }
    }

    /// Apply this operator to an [`Ord`] pair (`lhs op rhs`).
    #[must_use]
    pub fn compare<T: Ord>(self, lhs: &T, rhs: &T) -> bool {
        match self {
            Self::Eq => lhs == rhs,
            Self::Gt => lhs > rhs,
            Self::Lt => lhs < rhs,
            Self::Ge => lhs >= rhs,
            Self::Le => lhs <= rhs,
        }
    }

    /// SQL comparison operator.
    #[must_use]
    pub const fn sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Gt => ">",
            Self::Lt => "<",
            Self::Ge => ">=",
            Self::Le => "<=",
        }
    }
}

/// Unit for relative date offsets (`-3d`, `+1w`, `+2m`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OffsetUnit {
    Day,
    Week,
    Month,
}

/// A date literal: relative keyword, signed offset from today, or an absolute `YYYY-MM-DD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateValue {
    Today,
    Tomorrow,
    Yesterday,
    /// Start of the current ISO week (Monday).
    StartOfWeek,
    /// End of the work week, as in quick-add (SPEC §6.1): Friday of the
    /// current week, or next Friday on Saturday/Sunday.
    EndOfWeek,
    /// First day of the current month.
    StartOfMonth,
    /// Last day of the current month.
    EndOfMonth,
    /// Signed offset from today (`-3d`, `+1w`, `+2m`).
    Offset {
        amount: i32,
        unit: OffsetUnit,
    },
    /// Absolute calendar date.
    Absolute(Date),
}

impl DateValue {
    /// Resolve this literal to a concrete calendar date relative to `today`.
    ///
    /// Returns `None` only when the result overflows jiff's supported range.
    #[must_use]
    pub fn resolve(self, today: Date) -> Option<Date> {
        match self {
            Self::Today => Some(today),
            Self::Tomorrow => today.tomorrow().ok(),
            Self::Yesterday => today.yesterday().ok(),
            Self::StartOfWeek => {
                let back = i64::from(today.weekday().to_monday_zero_offset());
                today.checked_add((-back).days()).ok()
            }
            Self::EndOfWeek => {
                // Same Friday as the quick-add `eow` alias (§6.1) so a task
                // captured with `due:eow` matches `due:<=eow`. Queries are
                // date-granular, so a Friday resolves to that Friday (quick-add
                // only rolls to next Friday after the workspace's EOD time).
                let offset = i64::from(today.weekday().to_monday_zero_offset());
                let fwd = if offset <= 4 { 4 - offset } else { 11 - offset };
                today.checked_add(fwd.days()).ok()
            }
            Self::StartOfMonth => Some(today.first_of_month()),
            Self::EndOfMonth => Some(today.last_of_month()),
            Self::Offset { amount, unit } => {
                let amount = i64::from(amount);
                match unit {
                    OffsetUnit::Day => today.checked_add(amount.days()).ok(),
                    OffsetUnit::Week => today.checked_add(amount.weeks()).ok(),
                    OffsetUnit::Month => today.checked_add(amount.months()).ok(),
                }
            }
            Self::Absolute(date) => Some(date),
        }
    }
}

impl fmt::Display for DateValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Today => f.write_str("today"),
            Self::Tomorrow => f.write_str("tomorrow"),
            Self::Yesterday => f.write_str("yesterday"),
            Self::StartOfWeek => f.write_str("sow"),
            Self::EndOfWeek => f.write_str("eow"),
            Self::StartOfMonth => f.write_str("som"),
            Self::EndOfMonth => f.write_str("eom"),
            Self::Offset { amount, unit } => {
                let unit = match unit {
                    OffsetUnit::Day => 'd',
                    OffsetUnit::Week => 'w',
                    OffsetUnit::Month => 'm',
                };
                if *amount < 0 {
                    write!(f, "-{}{unit}", amount.unsigned_abs())
                } else {
                    write!(f, "+{amount}{unit}")
                }
            }
            Self::Absolute(date) => write!(f, "{date}"),
        }
    }
}

/// Date-valued task fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateField {
    /// `due:` — hard deadline (`due_at`).
    Due,
    /// `sched:` — "do on" date (`scheduled_for`).
    Scheduled,
    /// `created:` — creation timestamp.
    Created,
    /// `updated:` — last modification timestamp.
    Updated,
    /// `completed:` — completion timestamp.
    Completed,
}

impl DateField {
    /// Canonical field key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Due => "due",
            Self::Scheduled => "sched",
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Completed => "completed",
        }
    }
}

/// Match against a nullable date field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateMatch {
    /// Compare the field's calendar date with a literal (field must be set).
    Cmp(CmpOp, DateValue),
    /// Field is unset (`due:none`).
    None,
    /// Field is set (`due:any`).
    Any,
}

/// `status:` match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusMatch {
    /// Any non-terminal status.
    Open,
    /// `done` or `cancelled`.
    Closed,
    /// Derived `blocked` (open with an open dependency).
    Blocked,
    /// One stored status.
    Is(TaskStatus),
}

/// `is:` flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IsFlag {
    /// External item assigned to me.
    Assigned,
    /// Derived blocked state.
    Blocked,
    /// Open with a due timestamp in the past.
    Overdue,
    /// Mirrored from an external provider.
    External,
    /// Instance of a recurring series.
    Recurring,
    /// Has a parent task.
    Subtask,
    /// Snoozed (`defer_until` in the future).
    Deferred,
}

impl IsFlag {
    /// Canonical flag name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::Blocked => "blocked",
            Self::Overdue => "overdue",
            Self::External => "external",
            Self::Recurring => "recurring",
            Self::Subtask => "subtask",
            Self::Deferred => "deferred",
        }
    }
}

/// Provider ids an `ext:<name>` value matches, lowercased. Jira issues are stored under the
/// `atlassian` provider id, so `ext:jira` and `ext:atlassian` match each other.
#[must_use]
pub fn ext_provider_ids(name: &str) -> Vec<String> {
    match name.to_ascii_lowercase().as_str() {
        "jira" | "atlassian" => vec!["atlassian".to_owned(), "jira".to_owned()],
        other => vec![other.to_owned()],
    }
}

/// `ext:` match.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExtMatch {
    /// Provider name (`github`, `linear`, `jira`), ASCII case-insensitive.
    Provider(String),
    /// Any external item.
    Any,
    /// Local-only task.
    None,
}

/// `est:` match (minutes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EstMatch {
    Cmp(CmpOp, u32),
    None,
    Any,
}

/// A single field predicate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Predicate {
    Status(StatusMatch),
    Priority(CmpOp, Priority),
    /// Workspace slug or name; selecting a parent includes its child workspaces (§5.3).
    Workspace(String),
    /// Project slug or name; `None` = no project.
    Project(Option<String>),
    /// Tag name (hierarchical prefix: `#area` matches `area/sub`); `None` = untagged.
    Tag(Option<String>),
    /// Category name; `None` = no category.
    Category(Option<String>),
    Date(DateField, DateMatch),
    Estimate(EstMatch),
    Energy(Energy),
    External(ExtMatch),
    Is(IsFlag),
    /// Full-text match over title + description (token / prefix semantics like FTS5).
    Text(String),
}

impl fmt::Display for Predicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status(m) => match m {
                StatusMatch::Open => f.write_str("status:open"),
                StatusMatch::Closed => f.write_str("status:closed"),
                StatusMatch::Blocked => f.write_str("status:blocked"),
                StatusMatch::Is(s) => write!(f, "status:{}", s.as_str()),
            },
            Self::Priority(op, p) => write!(f, "priority{}{}", op.as_str(), p.as_str()),
            Self::Workspace(v) => write_sigil(f, '@', "ws", v),
            Self::Project(Some(v)) => write_sigil(f, '+', "proj", v),
            Self::Project(None) => f.write_str("proj:none"),
            Self::Tag(Some(v)) => write_sigil(f, '#', "tag", v),
            Self::Tag(None) => f.write_str("tag:none"),
            Self::Category(Some(v)) => write_sigil(f, '^', "cat", v),
            Self::Category(None) => f.write_str("cat:none"),
            Self::Date(field, m) => match m {
                DateMatch::Cmp(op, v) => write!(f, "{}{}{v}", field.key(), op.as_str()),
                DateMatch::None => write!(f, "{}:none", field.key()),
                DateMatch::Any => write!(f, "{}:any", field.key()),
            },
            Self::Estimate(m) => match m {
                EstMatch::Cmp(op, mins) => write!(f, "est{}{mins}m", op.as_str()),
                EstMatch::None => f.write_str("est:none"),
                EstMatch::Any => f.write_str("est:any"),
            },
            Self::Energy(e) => write!(
                f,
                "energy:{}",
                match e {
                    Energy::Low => "low",
                    Energy::Medium => "medium",
                    Energy::High => "high",
                }
            ),
            Self::External(m) => match m {
                ExtMatch::Provider(p) => {
                    f.write_str("ext:")?;
                    write_value(f, p)
                }
                ExtMatch::Any => f.write_str("ext:any"),
                ExtMatch::None => f.write_str("ext:none"),
            },
            Self::Is(flag) => write!(f, "is:{}", flag.as_str()),
            Self::Text(t) => {
                f.write_str("text:")?;
                write_quoted(f, t)
            }
        }
    }
}

/// Characters that may appear in an unquoted value.
pub(crate) fn is_bare_value_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '/' | '.' | '!')
}

fn needs_quotes(v: &str) -> bool {
    v.is_empty()
        || !v.chars().all(is_bare_value_char)
        || v.starts_with('-')
        || matches!(
            v.to_ascii_lowercase().as_str(),
            "none" | "any" | "and" | "or" | "not"
        )
}

fn write_sigil(f: &mut fmt::Formatter<'_>, sigil: char, key: &str, v: &str) -> fmt::Result {
    if needs_quotes(v) {
        write!(f, "{key}:")?;
        write_quoted(f, v)
    } else {
        write!(f, "{sigil}{v}")
    }
}

fn write_value(f: &mut fmt::Formatter<'_>, v: &str) -> fmt::Result {
    if needs_quotes(v) {
        write_quoted(f, v)
    } else {
        f.write_str(v)
    }
}

fn write_quoted(f: &mut fmt::Formatter<'_>, v: &str) -> fmt::Result {
    f.write_str("\"")?;
    for c in v.chars() {
        if matches!(c, '"' | '\\') {
            f.write_str("\\")?;
        }
        write!(f, "{c}")?;
    }
    f.write_str("\"")
}

/// Typed, non-panicking query parse errors. `pos` values are 1-based character columns.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum QueryError {
    #[error("query is too long ({len} characters, max {max})")]
    TooLong { len: usize, max: usize },

    #[error("query nests deeper than {max} levels")]
    TooDeep { max: usize },

    #[error("unterminated quote starting at column {pos}")]
    UnterminatedQuote { pos: usize },

    #[error("unexpected `)` at column {pos}")]
    UnexpectedCloseParen { pos: usize },

    #[error("missing `)` for `(` at column {pos}")]
    UnclosedParen { pos: usize },

    #[error("expected a filter term after `{after}` at column {pos}")]
    MissingOperand { after: String, pos: usize },

    #[error("unexpected `{token}` at column {pos}")]
    UnexpectedToken { token: String, pos: usize },

    #[error(
        "unknown field `{field}` at column {pos} (try status, priority, due, sched, est, energy, ext, is, text, ws, proj, tag, cat)"
    )]
    UnknownField { field: String, pos: usize },

    #[error("missing value for `{field}` at column {pos}")]
    EmptyValue { field: String, pos: usize },

    #[error("invalid value `{value}` for `{field}` at column {pos}: expected {expected}")]
    InvalidValue {
        field: String,
        value: String,
        expected: &'static str,
        pos: usize,
    },

    #[error("operator `{op}` is not supported for `{field}` at column {pos} (use `:`)")]
    UnsupportedOperator {
        field: String,
        op: String,
        pos: usize,
    },
}
