//! Pure in-memory evaluation of [`Query`] ASTs against [`Task`]s.
//!
//! Semantics mirror the SQL compiler in `muster-store` (differential-tested there):
//! - name matches (workspace / project / tag / category / provider) are ASCII case-insensitive;
//! - a parent workspace matches its child workspaces (§5.3 rollup);
//! - `#area` matches `area` and every `area/...` sub-tag;
//! - date comparisons use the task's calendar date in [`EvalContext::tz`];
//! - a comparison against an unset field is `false` (so `-due:<today` includes undated tasks);
//! - `text:` uses FTS5-like token semantics: the words must appear consecutively in the title or
//!   description, the last word matching as a prefix; case and Latin diacritics are folded like
//!   FTS5 `unicode61` (see [`folded_text_tokens`]).

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use super::{
    DateField, DateMatch, EstMatch, Expr, ExtMatch, IsFlag, Predicate, Query, StatusMatch,
};
use crate::entities::{Category, Project, Tag};
use crate::id::{CategoryId, ProjectId, TagId, TaskId, WorkspaceId};
use crate::status::is_blocked;
use crate::task::Task;
use crate::workspace::Workspace;

#[derive(Debug, Clone)]
struct WorkspaceInfo {
    slug: String,
    name: String,
    parent: Option<WorkspaceId>,
}

/// Lookup tables and clock used to evaluate queries in memory.
#[derive(Debug, Clone)]
pub struct EvalContext {
    /// Current instant (for `is:overdue`, `is:deferred`).
    pub now: Timestamp,
    /// Current local calendar date (anchor for relative dates).
    pub today: Date,
    /// Time zone used to convert timestamps to calendar dates.
    pub tz: TimeZone,
    workspaces: HashMap<WorkspaceId, WorkspaceInfo>,
    projects: HashMap<ProjectId, (String, String)>,
    categories: HashMap<CategoryId, String>,
    tags: HashMap<TagId, String>,
    open_ids: HashSet<TaskId>,
}

impl EvalContext {
    /// Build an evaluation context. `all_tasks` must contain every task (not just the ones being
    /// filtered) so derived `blocked` state is computed from all open dependencies.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        now: Timestamp,
        today: Date,
        tz: TimeZone,
        workspaces: &[Workspace],
        projects: &[Project],
        categories: &[Category],
        tags: &[Tag],
        all_tasks: &[Task],
    ) -> Self {
        Self {
            now,
            today,
            tz,
            workspaces: workspaces
                .iter()
                .map(|w| {
                    (
                        w.id,
                        WorkspaceInfo {
                            slug: w.slug.clone(),
                            name: w.name.clone(),
                            parent: w.parent_id,
                        },
                    )
                })
                .collect(),
            projects: projects
                .iter()
                .map(|p| (p.id, (p.slug.clone(), p.name.clone())))
                .collect(),
            categories: categories.iter().map(|c| (c.id, c.name.clone())).collect(),
            tags: tags.iter().map(|t| (t.id, t.name.clone())).collect(),
            open_ids: crate::status::open_task_ids(all_tasks),
        }
    }

    fn local_date(&self, ts: Timestamp) -> Date {
        ts.to_zoned_datetime(self.tz.clone()).date()
    }

    fn workspace_matches(&self, id: WorkspaceId, value: &str) -> bool {
        let Some(info) = self.workspaces.get(&id) else {
            return false;
        };
        let hit = |w: &WorkspaceInfo| {
            w.slug.eq_ignore_ascii_case(value) || w.name.eq_ignore_ascii_case(value)
        };
        if hit(info) {
            return true;
        }
        info.parent
            .and_then(|pid| self.workspaces.get(&pid))
            .is_some_and(hit)
    }
}

impl Query {
    /// Evaluate this query against `task` (the empty query matches everything).
    #[must_use]
    pub fn matches(&self, task: &Task, ctx: &EvalContext) -> bool {
        self.expr.as_ref().is_none_or(|e| e.matches(task, ctx))
    }
}

impl Expr {
    /// Evaluate this expression against `task`.
    #[must_use]
    pub fn matches(&self, task: &Task, ctx: &EvalContext) -> bool {
        match self {
            Self::And(items) => items.iter().all(|e| e.matches(task, ctx)),
            Self::Or(items) => items.iter().any(|e| e.matches(task, ctx)),
            Self::Not(inner) => !inner.matches(task, ctx),
            Self::Pred(pred) => pred.matches(task, ctx),
        }
    }
}

impl Predicate {
    /// Evaluate this single predicate against `task`.
    #[must_use]
    pub fn matches(&self, task: &Task, ctx: &EvalContext) -> bool {
        match self {
            Self::Status(m) => match m {
                StatusMatch::Open => task.status.is_open(),
                StatusMatch::Closed => task.status.is_terminal(),
                StatusMatch::Blocked => task.status.is_open() && is_blocked(task, &ctx.open_ids),
                StatusMatch::Is(s) => task.status == *s,
            },
            Self::Priority(op, p) => op.compare(&task.priority.level(), &p.level()),
            Self::Workspace(v) => ctx.workspace_matches(task.workspace_id, v),
            Self::Project(None) => task.project_id.is_none(),
            Self::Project(Some(v)) => task
                .project_id
                .and_then(|pid| ctx.projects.get(&pid))
                .is_some_and(|(slug, name)| {
                    slug.eq_ignore_ascii_case(v) || name.eq_ignore_ascii_case(v)
                }),
            Self::Tag(None) => task.tags.is_empty(),
            Self::Tag(Some(v)) => {
                let prefix = format!("{}/", v.to_ascii_lowercase());
                task.tags.iter().any(|tid| {
                    ctx.tags.get(tid).is_some_and(|name| {
                        name.eq_ignore_ascii_case(v)
                            || name.to_ascii_lowercase().starts_with(&prefix)
                    })
                })
            }
            Self::Category(None) => task.category_id.is_none(),
            Self::Category(Some(v)) => task
                .category_id
                .and_then(|cid| ctx.categories.get(&cid))
                .is_some_and(|name| name.eq_ignore_ascii_case(v)),
            Self::Date(field, m) => {
                let date = match field {
                    DateField::Due => task.due_at.map(|ts| ctx.local_date(ts)),
                    DateField::Scheduled => task.scheduled_for,
                    DateField::Created => Some(ctx.local_date(task.created_at)),
                    DateField::Updated => Some(ctx.local_date(task.updated_at)),
                    DateField::Completed => task.completed_at.map(|ts| ctx.local_date(ts)),
                };
                match m {
                    DateMatch::None => date.is_none(),
                    DateMatch::Any => date.is_some(),
                    DateMatch::Cmp(op, value) => match (date, value.resolve(ctx.today)) {
                        (Some(d), Some(target)) => op.compare(&d, &target),
                        _ => false,
                    },
                }
            }
            Self::Estimate(m) => match m {
                EstMatch::None => task.estimate_min.is_none(),
                EstMatch::Any => task.estimate_min.is_some(),
                EstMatch::Cmp(op, mins) => task.estimate_min.is_some_and(|e| op.compare(&e, mins)),
            },
            Self::Energy(e) => task.energy == Some(*e),
            Self::External(m) => match m {
                ExtMatch::Any => task.external_ref.is_some(),
                ExtMatch::None => task.external_ref.is_none(),
                ExtMatch::Provider(p) => task.external_ref.as_ref().is_some_and(|r| {
                    super::ext_provider_ids(p)
                        .iter()
                        .any(|id| r.provider.eq_ignore_ascii_case(id))
                }),
            },
            Self::Is(flag) => match flag {
                IsFlag::Assigned => task.external_ref.as_ref().is_some_and(|r| r.assigned_to_me),
                IsFlag::Blocked => task.status.is_open() && is_blocked(task, &ctx.open_ids),
                IsFlag::Overdue => task.is_overdue_at(ctx.now, ctx.today, &ctx.tz),
                IsFlag::External => task.external_ref.is_some(),
                IsFlag::Recurring => task.series_id.is_some(),
                IsFlag::Subtask => task.parent_id.is_some(),
                IsFlag::Deferred => task.defer_until.is_some_and(|until| until > ctx.now),
            },
            Self::Text(needle) => {
                text_matches(needle, &task.title) || text_matches(needle, &task.description)
            }
        }
    }
}

/// Split `text` into lower-cased alphanumeric tokens (approximating SQLite's `unicode61`), after
/// NFC normalisation so a mark typed as a separate combining code point stays in its word.
///
/// The tokens are NOT diacritic-folded: the FTS5 query builders in `muster-store` use them, and
/// FTS5 folds the query itself exactly as it folds the index. Folding here would turn a non-Latin
/// word (`й`, `が`, Hangul, Devanagari) into a token the index never holds. The in-memory matcher
/// folds separately ([`folded_text_tokens`]).
#[must_use]
pub fn text_tokens(text: &str) -> Vec<String> {
    nfc(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// [`text_tokens`] folded the way FTS5 `unicode61` (default `remove_diacritics=1`) folds them, so
/// the in-memory `text:` match (the TUI `/` filter) agrees with SQL search: `cafe` matches "café"
/// and `café` matches "cafe", while `й`/`и`, `が`/`か`, Greek tonos, Hangul and Indic text stay
/// distinct, as they do in FTS5. See [`fold_char`] for the exact rule.
#[must_use]
pub fn folded_text_tokens(text: &str) -> Vec<String> {
    text_tokens(text)
        .into_iter()
        .map(|tok| {
            if tok.is_ascii() {
                tok
            } else {
                tok.chars().filter_map(fold_char).collect()
            }
        })
        .collect()
}

/// NFC form of `text`; ASCII text is returned unchanged without normalising.
fn nfc(text: &str) -> std::borrow::Cow<'_, str> {
    use unicode_normalization::UnicodeNormalization;
    if text.is_ascii() {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(text.nfc().collect())
}

/// Fold one lower-cased character like SQLite's `unicode61` with `remove_diacritics=1`:
/// - a character whose canonical decomposition is an ASCII letter plus exactly one combining mark
///   becomes that letter (`é` → `e`, `ș` → `s`, `ơ` → `o`); a letter with two marks (`ệ`, `ǖ`)
///   or a non-ASCII base (`ǽ`, `ǿ`) keeps its marks, as in FTS5;
/// - a stray mark from the Combining Diacritical Marks block (left by lower-casing `İ`) is dropped;
/// - the lower-case letters FTS5 case-folds to another letter (`ς`, `µ`, `ſ`, Greek symbol
///   variants) map to that letter;
/// - every other character (Cyrillic, Greek with tonos, kana, Hangul, Indic, CJK) is kept.
fn fold_char(c: char) -> Option<char> {
    use unicode_normalization::char::{decompose_canonical, is_combining_mark};
    let special = match c {
        'ς' => Some('σ'),
        'µ' => Some('μ'),
        'ſ' | 'ẛ' => Some('s'),
        'ϐ' => Some('β'),
        'ϑ' => Some('θ'),
        'ϕ' => Some('φ'),
        'ϖ' => Some('π'),
        'ϰ' => Some('κ'),
        'ϱ' => Some('ρ'),
        'ϵ' => Some('ε'),
        '\u{300}'..='\u{36f}' => return None,
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    let (mut parts, mut len) = (['\0'; 2], 0usize);
    decompose_canonical(c, |d| {
        if len < 2 {
            parts[len] = d;
        }
        len += 1;
    });
    if len == 2 && parts[0].is_ascii_alphabetic() && is_combining_mark(parts[1]) {
        Some(parts[0].to_ascii_lowercase())
    } else {
        Some(c)
    }
}

/// FTS5-like phrase match: `needle`'s tokens must appear consecutively in `haystack`, with the
/// final token matching as a prefix. A needle without tokens never matches.
#[must_use]
pub fn text_matches(needle: &str, haystack: &str) -> bool {
    let needle = folded_text_tokens(needle);
    let Some((last, init)) = needle.split_last() else {
        return false;
    };
    let hay = folded_text_tokens(haystack);
    if hay.len() < needle.len() {
        return false;
    }
    (0..=hay.len() - needle.len()).any(|start| {
        init.iter()
            .enumerate()
            .all(|(off, tok)| hay[start + off] == *tok)
            && hay[start + init.len()].starts_with(last.as_str())
    })
}
