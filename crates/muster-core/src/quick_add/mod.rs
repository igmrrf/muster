//! Deterministic quick-add lexer and parser (§6.1).
//!
//! Pure, zero-I/O parser supporting the full Muster v1 quick-add token grammar,
//! Muster date aliases + `interim` (`jiff_1`), conservative bare dates, time blocks,
//! `every:`/`every!:` recurrence phrases, live-preview token spans, structured
//! warnings, defaults, and unresolved-entity classification.

mod date;
mod lexer;
mod recurrence;

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use jiff::ZonedDateTime;
use jiff::civil::{Date, Time};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use recurrence::RecurrenceSpec;

use crate::id::DisplayId;
use crate::recurrence::RecurrenceMode;
use crate::status::TaskStatus;
use crate::task::{Energy, Priority};

/// Default workspace work-hours end (`17:00`) used by `due:eod` when no workspace override is set.
pub const DEFAULT_EOD_TIME: Time = Time::constant(17, 0, 0, 0);

/// Validation error returned when quick-add input cannot produce a valid task.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum QuickAddError {
    /// Resulting task title after token extraction and whitespace normalization is empty.
    #[error("Title cannot be empty")]
    EmptyTitle,
}

/// Structured non-fatal warning produced during quick-add parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuickAddWarning {
    /// A single-cardinality token appeared more than once; the last value won.
    DuplicateToken {
        /// Human-readable token category (e.g. `"@workspace"`, `"priority"`).
        token: String,
        /// Previous value that was overridden.
        previous: String,
        /// Winning value that was kept.
        current: String,
    },
    /// An `every:` / `every!:` expression did not match the v1 deterministic recurrence grammar.
    UnrecognisedRecurrence {
        /// Raw recurrence phrase that could not be parsed.
        expression: String,
    },
    /// A `dep:` token referenced a display ID not present in `QuickAddContext::known_task_ids`.
    UnknownDependency {
        /// Referenced task display ID.
        display_id: DisplayId,
    },
    /// Date words right after a `due:` / `sched:` / `on:` / `defer:` value were not used by
    /// it (`due:9am next week 5pm`, `due:feb 29` in a non-leap year): they stay in the title,
    /// and the value may not be the date that was meant.
    IgnoredDateWords {
        /// The date prefix, e.g. `"due:"`.
        token: String,
        /// The unused words, e.g. `"next week 5pm"`.
        words: String,
    },
    /// A bare month name equal to the current month (`due:dec` typed in December, after the
    /// 1st) rolled to the 1st of that month next year, almost a year out, while the user most
    /// likely meant this month.
    MonthRolledToNextYear {
        /// The date prefix, e.g. `"due:"`.
        token: String,
        /// The month word as typed, e.g. `"dec"`.
        month: String,
        /// The resolved date, e.g. `"2027-12-01"`.
        date: String,
    },
    /// A time-block endpoint falls in a DST gap (the local time does not exist that day), so it
    /// was shifted forward to the next valid instant (`compatible` disambiguation).
    NonexistentLocalTime {
        /// Requested local date and time, e.g. `"2027-03-14 02:00"`.
        requested: String,
        /// Local time actually used, e.g. `"03:00"`.
        resolved: String,
    },
}

impl fmt::Display for QuickAddWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateToken {
                token,
                previous,
                current,
            } => write!(
                f,
                "Duplicate {token}: using {current} (overrode {previous})"
            ),
            Self::UnrecognisedRecurrence { expression } => write!(
                f,
                "Unrecognised recurrence expression: '{expression}' (use ctrl-a AI parse or detail editor)"
            ),
            Self::UnknownDependency { display_id } => {
                write!(f, "Unknown dependency task {display_id}")
            }
            Self::NonexistentLocalTime {
                requested,
                resolved,
            } => write!(
                f,
                "Local time {requested} does not exist (DST change); using {resolved}"
            ),
            Self::IgnoredDateWords { token, words } => write!(
                f,
                "{token} did not use '{words}' (kept in the title); check the date"
            ),
            Self::MonthRolledToNextYear { token, month, date } => write!(
                f,
                "{token}{month} is the current month, so it means {date} (next year); check the date"
            ),
        }
    }
}

/// Classification of a highlighted token span in the quick-add input (for TUI live preview).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    Workspace,
    Project,
    Tag,
    Category,
    Priority,
    Due,
    BareDate,
    Scheduled,
    TimeBlock,
    Estimate,
    Recurrence,
    Energy,
    WaitingOn,
    Dependency,
    Defer,
    Description,
}

/// Byte span `[start, end)` of an extracted token within the original quick-add input string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TokenSpan {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

/// Parsed tag with auto-creation indicator (`#tag` auto-creates on save; §6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTag {
    pub name: String,
    /// `true` when the tag is not in `QuickAddContext::known_tags` and will be auto-created.
    pub is_new: bool,
}

/// Calendar time block parsed from a time range (`3pm-3:30pm`, `14:00-16:00`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTimeBlock {
    pub start: ZonedDateTime,
    pub end: ZonedDateTime,
}

/// An entity reference (`@workspace`, `+project`, `^category`) not found in the known catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedEntity {
    pub name: String,
    /// Closest fuzzy match from the known catalog, if within edit-distance threshold.
    pub suggestion: Option<String>,
}

/// Entities that require confirmation or `--create` before saving (§6.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedEntities {
    pub workspace: Option<UnresolvedEntity>,
    pub project: Option<UnresolvedEntity>,
    pub category: Option<UnresolvedEntity>,
}

impl UnresolvedEntities {
    /// Returns `true` if all entity references resolved against the known catalog.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.workspace.is_none() && self.project.is_none() && self.category.is_none()
    }
}

/// Known workspace metadata supplied to the parser for resolution, EOD time, and AI privacy gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownWorkspace {
    /// Canonical slug (e.g. `"personal"`, `"umbrella"`, `"umbrella/api-service"`).
    pub slug: String,
    /// Effective AI privacy setting (`false` disables AI fallback; F34).
    pub ai_enabled: bool,
    /// Optional work-hours end override for `due:eod` (defaults to `QuickAddContext::default_eod_time`).
    pub eod_time: Option<Time>,
}

impl KnownWorkspace {
    /// Construct a known workspace with AI enabled and default EOD time.
    #[must_use]
    pub fn new(slug: impl Into<String>) -> Self {
        Self {
            slug: slug.into(),
            ai_enabled: true,
            eod_time: None,
        }
    }
}

/// Known project metadata scoped to a workspace slug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownProject {
    pub name: String,
    pub workspace: String,
}

impl KnownProject {
    #[must_use]
    pub fn new(name: impl Into<String>, workspace: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            workspace: workspace.into(),
        }
    }
}

/// Evaluation context for deterministic quick-add parsing.
#[derive(Debug, Clone)]
pub struct QuickAddContext {
    /// Reference current local date/time with timezone.
    pub now: ZonedDateTime,
    /// Active single-workspace Context (`None` when Context is "All").
    pub active_context: Option<String>,
    /// Fallback workspace slug when no `@workspace` is given and Context is "All".
    pub default_workspace: String,
    /// Default work-hours end for `due:eod` (default `17:00`).
    pub default_eod_time: Time,
    /// Known workspaces for resolution, EOD lookup, and AI privacy gate.
    pub known_workspaces: Vec<KnownWorkspace>,
    /// Known projects scoped by workspace slug.
    pub known_projects: Vec<KnownProject>,
    /// Known activity categories (e.g. `"Admin"`, `"Finance"`).
    pub known_categories: Vec<String>,
    /// Known tag names for distinguishing existing vs auto-created (`is_new`) tags.
    pub known_tags: Vec<String>,
    /// Optional set of known local task display IDs for `dep:` validation.
    /// When `Some`, unknown IDs are omitted from `depends_on` and emit a warning.
    pub known_task_ids: Option<HashSet<DisplayId>>,
}

impl QuickAddContext {
    /// Create a minimal context at `now` with default workspace `"personal"` and EOD `17:00`.
    #[must_use]
    pub fn new(now: ZonedDateTime) -> Self {
        Self {
            now,
            active_context: None,
            default_workspace: "personal".to_owned(),
            default_eod_time: DEFAULT_EOD_TIME,
            known_workspaces: Vec::new(),
            known_projects: Vec::new(),
            known_categories: Vec::new(),
            known_tags: Vec::new(),
            known_task_ids: None,
        }
    }

    fn find_workspace(&self, slug: &str) -> Option<&KnownWorkspace> {
        self.known_workspaces
            .iter()
            .find(|w| w.slug.eq_ignore_ascii_case(slug))
    }

    fn eod_for_workspace(&self, slug: &str) -> Time {
        self.find_workspace(slug)
            .and_then(|w| w.eod_time)
            .unwrap_or(self.default_eod_time)
    }
}

/// Complete deterministic parse result returned by [`parse_quick_add`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQuickAdd {
    pub title: String,
    pub description: Option<String>,
    pub workspace: String,
    pub project: Option<String>,
    pub category: Option<String>,
    pub tags: Vec<ParsedTag>,
    pub priority: Priority,
    pub status: TaskStatus,
    pub due_at: Option<ZonedDateTime>,
    pub due_has_time: bool,
    pub scheduled_for: Option<Date>,
    pub time_block: Option<ParsedTimeBlock>,
    pub estimate_min: Option<u32>,
    pub recurrence: Option<RecurrenceSpec>,
    pub energy: Option<Energy>,
    pub waiting_on: Option<String>,
    pub depends_on: Vec<DisplayId>,
    pub defer_until: Option<ZonedDateTime>,
    pub spans: Vec<TokenSpan>,
    pub warnings: Vec<QuickAddWarning>,
    pub unresolved: UnresolvedEntities,
    /// `true` when an unrecognized recurrence phrase or similar ambiguity was encountered.
    pub has_ambiguity: bool,
    /// `false` whenever the active Context or resolved `@workspace` has `ai = false` (§6.1, F34).
    pub ai_fallback_allowed: bool,
}

#[derive(Debug, Clone)]
struct TitleWord {
    text: String,
    start: usize,
    end: usize,
    escaped: bool,
    orig_index: usize,
}

struct TimeRangeMatch {
    start_time: Time,
    end_time: Time,
    orig_index: usize,
}

/// Parse a quick-add capture line deterministically according to SPEC §6.1.
pub fn parse_quick_add(
    input: &str,
    ctx: &QuickAddContext,
) -> Result<ParsedQuickAdd, QuickAddError> {
    let lexed = lexer::lex(input);
    let words = &lexed.words;

    let mut spans: Vec<TokenSpan> = Vec::new();
    let mut warnings: Vec<QuickAddWarning> = Vec::new();
    let mut has_ambiguity = false;

    // An empty description (`Task //`) is `None`; the `//` marker keeps its span.
    let description = lexed.description.and_then(|(desc, start, end)| {
        spans.push(TokenSpan {
            kind: TokenKind::Description,
            start,
            end,
        });
        (!desc.is_empty()).then(|| desc.to_owned())
    });

    // Determine effective workspace EOD ahead of date parsing so `due:eod` works regardless of token order.
    let pre_ws = prescan_last_workspace(words)
        .or(ctx.active_context.as_deref())
        .unwrap_or(&ctx.default_workspace);
    let eod_time = ctx.eod_for_workspace(pre_ws);

    let mut workspace: Option<String> = None;
    let mut project: Option<String> = None;
    let mut category: Option<String> = None;
    let mut raw_tags: Vec<String> = Vec::new();
    let mut seen_tags_lower: HashSet<String> = HashSet::new();
    let mut priority: Option<Priority> = None;
    let mut due_at: Option<ZonedDateTime> = None;
    let mut due_has_time = false;
    let mut due_raw: Option<String> = None;
    let mut scheduled_for: Option<Date> = None;
    let mut sched_raw: Option<String> = None;
    let mut time_range: Option<TimeRangeMatch> = None;
    let mut time_range_raw: Option<String> = None;
    let mut estimate_min: Option<u32> = None;
    let mut estimate_raw: Option<String> = None;
    let mut recurrence: Option<RecurrenceSpec> = None;
    let mut recurrence_raw: Option<String> = None;
    let mut energy: Option<Energy> = None;
    let mut energy_raw: Option<String> = None;
    let mut waiting_on: Option<String> = None;
    let mut depends_on: Vec<DisplayId> = Vec::new();
    let mut seen_deps: HashSet<DisplayId> = HashSet::new();
    let mut defer_until: Option<ZonedDateTime> = None;
    let mut defer_raw: Option<String> = None;

    let mut title_words: Vec<TitleWord> = Vec::new();

    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        let text = word.text;

        // 1. Backslash-escaped literal token (`\@ada`, `\#general`, `\!1`, etc.).
        if let Some(unescaped) = lexer::strip_leading_escape(text) {
            title_words.push(TitleWord {
                text: unescaped.to_owned(),
                start: word.start,
                end: word.end,
                escaped: true,
                orig_index: i,
            });
            i += 1;
            continue;
        }

        // 2. Sigil tokens: `@`, `+`, `#`, `^`, `!`, `~`.
        if let Some(rest) = text.strip_prefix('@')
            && let Some(val) = lexer::parse_identifier_value(rest)
        {
            if let Some(prev) = workspace.replace(val.to_owned()) {
                warnings.push(QuickAddWarning::DuplicateToken {
                    token: "@workspace".to_owned(),
                    previous: format!("@{prev}"),
                    current: format!("@{val}"),
                });
            }
            spans.push(TokenSpan {
                kind: TokenKind::Workspace,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        if let Some(rest) = text.strip_prefix('+')
            && let Some(val) = lexer::parse_identifier_value(rest)
        {
            if let Some(prev) = project.replace(val.to_owned()) {
                warnings.push(QuickAddWarning::DuplicateToken {
                    token: "+project".to_owned(),
                    previous: format!("+{prev}"),
                    current: format!("+{val}"),
                });
            }
            spans.push(TokenSpan {
                kind: TokenKind::Project,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        if let Some(rest) = text.strip_prefix('#')
            && let Some(val) = lexer::parse_identifier_value(rest)
            && val.chars().any(char::is_alphabetic)
        {
            let lower = val.to_ascii_lowercase();
            if seen_tags_lower.insert(lower) {
                raw_tags.push(val.to_owned());
            }
            spans.push(TokenSpan {
                kind: TokenKind::Tag,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        if let Some(rest) = text.strip_prefix('^')
            && let Some(val) = lexer::parse_identifier_value(rest)
        {
            if let Some(prev) = category.replace(val.to_owned()) {
                warnings.push(QuickAddWarning::DuplicateToken {
                    token: "^category".to_owned(),
                    previous: format!("^{prev}"),
                    current: format!("^{val}"),
                });
            }
            spans.push(TokenSpan {
                kind: TokenKind::Category,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        if let Some(p) = lexer::parse_priority_word(text) {
            if let Some(prev) = priority.replace(p) {
                warnings.push(QuickAddWarning::DuplicateToken {
                    token: "priority".to_owned(),
                    previous: format!("!{}", prev.level()),
                    current: format!("!{}", p.level()),
                });
            }
            spans.push(TokenSpan {
                kind: TokenKind::Priority,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        if let Some(rest) = text.strip_prefix('~')
            && let Some(mins) = date::parse_estimate_minutes(rest)
        {
            if let Some(prev) = estimate_raw.replace(text.to_owned()) {
                warnings.push(QuickAddWarning::DuplicateToken {
                    token: "estimate".to_owned(),
                    previous: prev,
                    current: text.to_owned(),
                });
            }
            estimate_min = Some(mins);
            spans.push(TokenSpan {
                kind: TokenKind::Estimate,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        // 3. Prefix tokens (`prefix:value`).
        if let Some((prefix_raw, rest)) = text.split_once(':') {
            let prefix = prefix_raw.to_ascii_lowercase();
            match prefix.as_str() {
                "est" => {
                    if let Some(mins) = date::parse_estimate_minutes(rest) {
                        if let Some(prev) = estimate_raw.replace(text.to_owned()) {
                            warnings.push(QuickAddWarning::DuplicateToken {
                                token: "estimate".to_owned(),
                                previous: prev,
                                current: text.to_owned(),
                            });
                        }
                        estimate_min = Some(mins);
                        spans.push(TokenSpan {
                            kind: TokenKind::Estimate,
                            start: word.start,
                            end: word.end,
                        });
                        i += 1;
                        continue;
                    }
                }
                "energy" => {
                    if let Some(level) = parse_energy(rest) {
                        if let Some(prev) = energy_raw.replace(text.to_owned()) {
                            warnings.push(QuickAddWarning::DuplicateToken {
                                token: "energy:".to_owned(),
                                previous: prev,
                                current: text.to_owned(),
                            });
                        }
                        energy = Some(level);
                        spans.push(TokenSpan {
                            kind: TokenKind::Energy,
                            start: word.start,
                            end: word.end,
                        });
                        i += 1;
                        continue;
                    }
                }
                "wait" => {
                    if let Some(val) = lexer::parse_identifier_value(rest) {
                        if let Some(prev) = waiting_on.replace(val.to_owned()) {
                            warnings.push(QuickAddWarning::DuplicateToken {
                                token: "wait:".to_owned(),
                                previous: prev,
                                current: val.to_owned(),
                            });
                        }
                        spans.push(TokenSpan {
                            kind: TokenKind::WaitingOn,
                            start: word.start,
                            end: word.end,
                        });
                        i += 1;
                        continue;
                    }
                }
                "dep" => {
                    if let Some(ids) = parse_dep_ids(rest) {
                        for id in ids {
                            let is_known = ctx
                                .known_task_ids
                                .as_ref()
                                .is_none_or(|known| known.contains(&id));
                            if is_known {
                                if seen_deps.insert(id) {
                                    depends_on.push(id);
                                }
                            } else {
                                warnings
                                    .push(QuickAddWarning::UnknownDependency { display_id: id });
                            }
                        }
                        spans.push(TokenSpan {
                            kind: TokenKind::Dependency,
                            start: word.start,
                            end: word.end,
                        });
                        i += 1;
                        continue;
                    }
                }
                "due" | "sched" | "on" | "defer" => {
                    if !rest.is_empty() {
                        let candidates = collect_greedy_candidates(rest, words, i + 1);
                        if let Some((dt, consumed)) =
                            date::parse_prefixed_date(&candidates, &ctx.now, eod_time)
                        {
                            if let Some(ignored) = date::ignored_date_words(&candidates, consumed) {
                                warnings.push(QuickAddWarning::IgnoredDateWords {
                                    token: format!("{prefix}:"),
                                    words: ignored,
                                });
                                has_ambiguity = true;
                            }
                            if let Some(month) = date::rolled_current_month(
                                &candidates[..consumed],
                                ctx.now.date(),
                                dt.zoned.date(),
                            ) {
                                warnings.push(QuickAddWarning::MonthRolledToNextYear {
                                    token: format!("{prefix}:"),
                                    month: month.to_owned(),
                                    date: dt.zoned.date().to_string(),
                                });
                                has_ambiguity = true;
                            }
                            let end = words[i + consumed - 1].end;
                            let span_text = &input[word.start..end];
                            match prefix.as_str() {
                                "due" => {
                                    if let Some(prev) = due_raw.replace(span_text.to_owned()) {
                                        warnings.push(QuickAddWarning::DuplicateToken {
                                            token: "due:".to_owned(),
                                            previous: prev,
                                            current: span_text.to_owned(),
                                        });
                                    }
                                    due_at = Some(dt.zoned);
                                    due_has_time = dt.has_time;
                                    spans.push(TokenSpan {
                                        kind: TokenKind::Due,
                                        start: word.start,
                                        end,
                                    });
                                }
                                "sched" | "on" => {
                                    if let Some(prev) = sched_raw.replace(span_text.to_owned()) {
                                        warnings.push(QuickAddWarning::DuplicateToken {
                                            token: "sched:".to_owned(),
                                            previous: prev,
                                            current: span_text.to_owned(),
                                        });
                                    }
                                    scheduled_for = Some(dt.zoned.date());
                                    spans.push(TokenSpan {
                                        kind: TokenKind::Scheduled,
                                        start: word.start,
                                        end,
                                    });
                                }
                                "defer" => {
                                    if let Some(prev) = defer_raw.replace(span_text.to_owned()) {
                                        warnings.push(QuickAddWarning::DuplicateToken {
                                            token: "defer:".to_owned(),
                                            previous: prev,
                                            current: span_text.to_owned(),
                                        });
                                    }
                                    defer_until = Some(dt.zoned);
                                    spans.push(TokenSpan {
                                        kind: TokenKind::Defer,
                                        start: word.start,
                                        end,
                                    });
                                }
                                _ => unreachable!(),
                            }
                            i += consumed;
                            continue;
                        }
                    }
                }
                "every" | "every!" if !rest.is_empty() => {
                    let mode = if prefix == "every!" {
                        RecurrenceMode::AfterCompletion
                    } else {
                        RecurrenceMode::Fixed
                    };
                    let candidates = collect_greedy_candidates(rest, words, i + 1);
                    // Out-of-range `month on <D>`: warn and consume only that phrase.
                    if let Some(consumed) = recurrence::invalid_month_on_len(&candidates) {
                        let end = words[i + consumed - 1].end;
                        warnings.push(QuickAddWarning::UnrecognisedRecurrence {
                            expression: candidates[..consumed].join(" "),
                        });
                        has_ambiguity = true;
                        spans.push(TokenSpan {
                            kind: TokenKind::Recurrence,
                            start: word.start,
                            end,
                        });
                        i += consumed;
                        continue;
                    }
                    if let Some((rrule, consumed)) = recurrence::parse_recurrence_words(&candidates)
                    {
                        let end = words[i + consumed - 1].end;
                        let span_text = &input[word.start..end];
                        if let Some(prev) = recurrence_raw.replace(span_text.to_owned()) {
                            warnings.push(QuickAddWarning::DuplicateToken {
                                token: "every:".to_owned(),
                                previous: prev,
                                current: span_text.to_owned(),
                            });
                        }
                        recurrence = Some(RecurrenceSpec { mode, rrule });
                        spans.push(TokenSpan {
                            kind: TokenKind::Recurrence,
                            start: word.start,
                            end,
                        });
                        i += consumed;
                        continue;
                    }
                    // Unrecognised recurrence phrase: consume contiguous non-token words,
                    // emit ambiguity warning, and leave `recurrence` unset (F25).
                    let consumed = candidates.len();
                    let end = words[i + consumed - 1].end;
                    warnings.push(QuickAddWarning::UnrecognisedRecurrence {
                        expression: candidates.join(" "),
                    });
                    has_ambiguity = true;
                    spans.push(TokenSpan {
                        kind: TokenKind::Recurrence,
                        start: word.start,
                        end,
                    });
                    i += consumed;
                    continue;
                }
                _ => {}
            }
        }

        // 4. Time range / time block (`3pm-3:30pm`, `14:00-16:00`).
        if let Some((start_time, end_time)) = date::parse_time_range(text) {
            if let Some(prev) = time_range_raw.replace(text.to_owned()) {
                warnings.push(QuickAddWarning::DuplicateToken {
                    token: "time block".to_owned(),
                    previous: prev,
                    current: text.to_owned(),
                });
            }
            time_range = Some(TimeRangeMatch {
                start_time,
                end_time,
                orig_index: i,
            });
            spans.push(TokenSpan {
                kind: TokenKind::TimeBlock,
                start: word.start,
                end: word.end,
            });
            i += 1;
            continue;
        }

        // 5. Literal title word.
        title_words.push(TitleWord {
            text: text.to_owned(),
            start: word.start,
            end: word.end,
            escaped: false,
            orig_index: i,
        });
        i += 1;
    }

    // Pass 2: Time block pairing & conservative bare-date extraction.
    let mut time_block: Option<ParsedTimeBlock> = None;
    let mut bare_date_paired_with_block = false;

    if let Some(tb) = time_range {
        let paired_date = extract_adjacent_bare_date(
            &mut title_words,
            tb.orig_index,
            &ctx.now,
            eod_time,
            &mut spans,
        );
        if paired_date.is_some() {
            bare_date_paired_with_block = true;
        }

        let block_date = paired_date
            .or(scheduled_for)
            .unwrap_or_else(|| ctx.now.date());
        scheduled_for = Some(block_date);

        if let (Some(start), Some(end)) = (
            date::make_zoned(block_date, tb.start_time, ctx.now.time_zone()),
            date::make_zoned(block_date, tb.end_time, ctx.now.time_zone()),
        ) {
            // DST gap: a nonexistent local time shifts forward; tell the user.
            for (requested, resolved) in [(tb.start_time, &start), (tb.end_time, &end)] {
                if resolved.time() != requested {
                    has_ambiguity = true;
                    warnings.push(QuickAddWarning::NonexistentLocalTime {
                        requested: format!("{block_date} {}", requested.strftime("%H:%M")),
                        resolved: resolved.time().strftime("%H:%M").to_string(),
                    });
                }
            }
            time_block = Some(ParsedTimeBlock { start, end });
        }

        if estimate_min.is_none() {
            let derived = date::time_range_minutes(tb.start_time, tb.end_time);
            if derived > 0 {
                estimate_min = Some(derived);
            }
        }
    }

    // Standalone conservative bare date at start or end of remaining title (only if `due:` unset).
    if due_at.is_none()
        && !bare_date_paired_with_block
        && !title_words.is_empty()
        && let Some((dt, span)) = extract_boundary_bare_date(&mut title_words, &ctx.now, eod_time)
    {
        due_at = Some(dt.zoned);
        due_has_time = dt.has_time;
        spans.push(span);
    }

    // Pass 3: Normalize title and reject empty titles (F33).
    let title = title_words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(QuickAddError::EmptyTitle);
    }

    // Pass 4: Defaults, entity resolution, and AI privacy gate.
    let mut unresolved = UnresolvedEntities::default();

    let requested_workspace = workspace
        .or_else(|| ctx.active_context.clone())
        .unwrap_or_else(|| ctx.default_workspace.clone());

    let resolved_workspace = if let Some(known) = ctx.find_workspace(&requested_workspace) {
        known.slug.clone()
    } else {
        if !ctx.known_workspaces.is_empty() {
            let candidates: Vec<&str> = ctx
                .known_workspaces
                .iter()
                .map(|w| w.slug.as_str())
                .collect();
            unresolved.workspace = Some(UnresolvedEntity {
                name: requested_workspace.clone(),
                suggestion: closest_match(&requested_workspace, &candidates),
            });
        }
        requested_workspace
    };

    let resolved_project = project.map(|proj_name| {
        if let Some(known) = find_known_project(&proj_name, &resolved_workspace, ctx) {
            known.name.clone()
        } else {
            if !ctx.known_projects.is_empty() {
                let scoped: Vec<&str> = ctx
                    .known_projects
                    .iter()
                    .filter(|p| project_matches_workspace(p, &resolved_workspace))
                    .map(|p| p.name.as_str())
                    .collect();
                unresolved.project = Some(UnresolvedEntity {
                    name: proj_name.clone(),
                    suggestion: closest_match(&proj_name, &scoped),
                });
            }
            proj_name
        }
    });

    let resolved_category = category.map(|cat_name| {
        if let Some(known) = ctx
            .known_categories
            .iter()
            .find(|c| c.eq_ignore_ascii_case(&cat_name))
        {
            known.clone()
        } else {
            if !ctx.known_categories.is_empty() {
                let candidates: Vec<&str> =
                    ctx.known_categories.iter().map(String::as_str).collect();
                unresolved.category = Some(UnresolvedEntity {
                    name: cat_name.clone(),
                    suggestion: closest_match(&cat_name, &candidates),
                });
            }
            cat_name
        }
    });

    let tags: Vec<ParsedTag> = raw_tags
        .into_iter()
        .map(|name| {
            if let Some(known) = ctx
                .known_tags
                .iter()
                .find(|t| t.eq_ignore_ascii_case(&name))
            {
                ParsedTag {
                    name: known.clone(),
                    is_new: false,
                }
            } else {
                ParsedTag { name, is_new: true }
            }
        })
        .collect();

    let status = if waiting_on.is_some() {
        TaskStatus::Waiting
    } else if scheduled_for.is_some() || time_block.is_some() {
        TaskStatus::Todo
    } else {
        TaskStatus::Inbox
    };

    let context_ai_ok = ctx
        .active_context
        .as_deref()
        .and_then(|slug| ctx.find_workspace(slug))
        .is_none_or(|w| w.ai_enabled);
    let resolved_ws_ai_ok = ctx
        .find_workspace(&resolved_workspace)
        .is_none_or(|w| w.ai_enabled);
    let ai_fallback_allowed = context_ai_ok && resolved_ws_ai_ok;

    spans.sort_by_key(|s| (s.start, s.end));

    Ok(ParsedQuickAdd {
        title,
        description,
        workspace: resolved_workspace,
        project: resolved_project,
        category: resolved_category,
        tags,
        priority: priority.unwrap_or(Priority::None),
        status,
        due_at,
        due_has_time,
        scheduled_for,
        time_block,
        estimate_min,
        recurrence,
        energy,
        waiting_on,
        depends_on,
        defer_until,
        spans,
        warnings,
        unresolved,
        has_ambiguity,
        ai_fallback_allowed,
    })
}

fn prescan_last_workspace<'a>(words: &[lexer::RawWord<'a>]) -> Option<&'a str> {
    let mut last = None;
    for w in words {
        if let Some(rest) = w.text.strip_prefix('@')
            && let Some(val) = lexer::parse_identifier_value(rest)
        {
            last = Some(val);
        }
    }
    last
}

fn collect_greedy_candidates<'a>(
    first: &'a str,
    words: &[lexer::RawWord<'a>],
    next_idx: usize,
) -> Vec<&'a str> {
    let mut out = vec![first];
    for w in &words[next_idx..] {
        if lexer::is_token_boundary(w.text) || date::parse_time_range(w.text).is_some() {
            break;
        }
        out.push(w.text);
    }
    out
}

fn parse_energy(raw: &str) -> Option<Energy> {
    match raw.to_ascii_lowercase().as_str() {
        "low" => Some(Energy::Low),
        "med" | "medium" => Some(Energy::Medium),
        "high" => Some(Energy::High),
        _ => None,
    }
}

fn parse_dep_ids(raw: &str) -> Option<Vec<DisplayId>> {
    if raw.is_empty() {
        return None;
    }
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let id = DisplayId::from_str(part).ok()?;
        ids.push(id);
    }
    (!ids.is_empty()).then_some(ids)
}

/// Extract a conservative bare date immediately preceding or following a time block.
fn extract_adjacent_bare_date(
    title_words: &mut Vec<TitleWord>,
    tb_orig_index: usize,
    now: &ZonedDateTime,
    eod_time: Time,
    spans: &mut Vec<TokenSpan>,
) -> Option<Date> {
    // 1. Check contiguous unescaped title words immediately preceding `tb_orig_index`.
    if tb_orig_index > 0
        && let Some(end_pos) = title_words
            .iter()
            .position(|w| w.orig_index == tb_orig_index - 1 && !w.escaped)
    {
        let mut run_start = end_pos;
        while run_start > 0
            && !title_words[run_start - 1].escaped
            && title_words[run_start - 1].orig_index + 1 == title_words[run_start].orig_index
        {
            run_start -= 1;
        }
        let slice_texts: Vec<&str> = title_words[run_start..=end_pos]
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        if let Some((dt, count)) = date::parse_bare_date_at_end(&slice_texts, now, eod_time) {
            let remove_start = end_pos + 1 - count;
            let span_start = title_words[remove_start].start;
            let span_end = title_words[end_pos].end;
            title_words.drain(remove_start..=end_pos);
            spans.push(TokenSpan {
                kind: TokenKind::BareDate,
                start: span_start,
                end: span_end,
            });
            return Some(dt.zoned.date());
        }
    }

    // 2. Check contiguous unescaped title words immediately following `tb_orig_index`.
    if let Some(start_pos) = title_words
        .iter()
        .position(|w| w.orig_index == tb_orig_index + 1 && !w.escaped)
    {
        let mut run_end = start_pos;
        while run_end + 1 < title_words.len()
            && !title_words[run_end + 1].escaped
            && title_words[run_end].orig_index + 1 == title_words[run_end + 1].orig_index
        {
            run_end += 1;
        }
        let slice_texts: Vec<&str> = title_words[start_pos..=run_end]
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        if let Some((dt, count)) = date::parse_bare_date_at_start(&slice_texts, now, eod_time) {
            let remove_end = start_pos + count - 1;
            let span_start = title_words[start_pos].start;
            let span_end = title_words[remove_end].end;
            title_words.drain(start_pos..=remove_end);
            spans.push(TokenSpan {
                kind: TokenKind::BareDate,
                start: span_start,
                end: span_end,
            });
            return Some(dt.zoned.date());
        }
    }

    None
}

/// Extract a conservative bare date at the start or end of the remaining title words.
fn extract_boundary_bare_date(
    title_words: &mut Vec<TitleWord>,
    now: &ZonedDateTime,
    eod_time: Time,
) -> Option<(date::ParsedDateTime, TokenSpan)> {
    // 1. Leading unescaped run.
    if !title_words[0].escaped {
        let mut run_end = 0;
        while run_end + 1 < title_words.len() && !title_words[run_end + 1].escaped {
            run_end += 1;
        }
        let texts: Vec<&str> = title_words[..=run_end]
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        if let Some((dt, count)) = date::parse_bare_date_at_start(&texts, now, eod_time) {
            let span = TokenSpan {
                kind: TokenKind::BareDate,
                start: title_words[0].start,
                end: title_words[count - 1].end,
            };
            title_words.drain(..count);
            return Some((dt, span));
        }
    }

    // 2. Trailing unescaped run.
    let last_idx = title_words.len() - 1;
    if !title_words[last_idx].escaped {
        let mut run_start = last_idx;
        while run_start > 0 && !title_words[run_start - 1].escaped {
            run_start -= 1;
        }
        let texts: Vec<&str> = title_words[run_start..=last_idx]
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        if let Some((dt, count)) = date::parse_bare_date_at_end(&texts, now, eod_time) {
            let remove_start = last_idx + 1 - count;
            let span = TokenSpan {
                kind: TokenKind::BareDate,
                start: title_words[remove_start].start,
                end: title_words[last_idx].end,
            };
            title_words.drain(remove_start..=last_idx);
            return Some((dt, span));
        }
    }

    None
}

fn project_matches_workspace(project: &KnownProject, workspace: &str) -> bool {
    if project.workspace.eq_ignore_ascii_case(workspace) {
        return true;
    }
    // Support parent-workspace projects when capturing inside a nested `@parent/child` workspace (F03).
    if let Some((parent, _child)) = workspace.split_once('/') {
        return project.workspace.eq_ignore_ascii_case(parent);
    }
    false
}

fn find_known_project<'a>(
    name: &str,
    workspace: &str,
    ctx: &'a QuickAddContext,
) -> Option<&'a KnownProject> {
    ctx.known_projects
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name) && project_matches_workspace(p, workspace))
}

/// Return the closest fuzzy match using Levenshtein distance within an adaptive threshold
/// (also offered by the TUI's confirm-to-create prompts for categories and projects).
#[must_use]
pub fn closest_match(query: &str, candidates: &[&str]) -> Option<String> {
    let q = query.to_ascii_lowercase();
    let max_dist = (q.chars().count() / 3).clamp(1, 3);
    let mut best: Option<(usize, &str)> = None;

    for &cand in candidates {
        let dist = levenshtein(&q, &cand.to_ascii_lowercase());
        if dist <= max_dist && best.is_none_or(|(best_d, _)| dist < best_d) {
            best = Some((dist, cand));
        }
    }

    best.map(|(_, s)| s.to_owned())
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }

    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0; b_chars.len() + 1];

    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b_chars.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> QuickAddContext {
        let now = jiff::Timestamp::from_second(1_797_325_200)
            .unwrap()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC);
        QuickAddContext::new(now)
    }

    #[test]
    fn b29_p0_to_p4_priority_syntax_and_escape() {
        let c = ctx();
        for (tok, expected) in [
            ("p0", Priority::None),
            ("p1", Priority::Low),
            ("p2", Priority::Medium),
            ("p3", Priority::High),
            ("p4", Priority::Urgent),
        ] {
            let parsed = parse_quick_add(&format!("Buy milk {tok}"), &c).unwrap();
            assert_eq!(parsed.title, "Buy milk", "title for {tok}");
            assert_eq!(parsed.priority, expected, "priority for {tok}");
        }

        // `!`..`!!!!` still work.
        let bang = parse_quick_add("Buy milk !!!", &c).unwrap();
        assert_eq!(bang.priority, Priority::High);

        // `p2` acts as a token boundary after `due:`.
        let due_then_p = parse_quick_add("Ship release due:friday p2", &c).unwrap();
        assert_eq!(due_then_p.title, "Ship release");
        assert!(due_then_p.due_at.is_some());
        assert_eq!(due_then_p.priority, Priority::Medium);

        // Uppercase `P0`–`P4` are plain title words (incident / ticket severities).
        for title in ["Review P2 incident", "P0 outage follow-up", "Triage P4"] {
            let parsed = parse_quick_add(title, &c).unwrap();
            assert_eq!(parsed.title, title);
            assert_eq!(parsed.priority, Priority::None, "priority for {title:?}");
        }

        // `\p1` escapes to literal `p1` in title.
        let esc = parse_quick_add(r"Fix \p1 bug", &c).unwrap();
        assert_eq!(esc.title, "Fix p1 bug");
        assert_eq!(esc.priority, Priority::None);
    }
}
