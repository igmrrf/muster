//! Privacy & data-minimisation guard (SPEC §10.2).
//!
//! - **Scope:** a workspace is eligible only when its resolved `ai = true` *and* its resolved
//!   `ai_provider` pin (if any) equals the active provider. Everything else is excluded,
//!   whatever the provider (`ai = false` is enforced even for local `ollama`).
//! - **Exclusion:** excluded tasks, projects, notes and titles never enter a payload. Their
//!   `blocks_planner` calendar events appear only as anonymous [`BusyInterval`]s (start / end).
//! - **Field stripping:** even eligible data never carries credentials, `AuditLog` rows, local
//!   file paths, URLs or attendee emails (attendee *count* only); free text passes through
//!   [`redact_text`].
//!
//! Every AI feature builds its payload through [`build_payload`], and the exact serialized
//! request (what the `ctrl-p` / `--preview` inspector shows) is derived from it.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use muster_core::{Context, Event, Task, Workspace, WorkspaceId};
use serde::Serialize;

use crate::preset::ProviderSpec;

/// Why a workspace is excluded from a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exclusion {
    /// Resolved `ai = false`.
    AiOff,
    /// Pinned to another provider (`ai_provider = "<id>"`).
    PinnedTo(String),
}

impl Exclusion {
    /// Short label.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::AiOff => "AI off".to_owned(),
            Self::PinnedTo(p) => format!("pinned to {p}"),
        }
    }
}

/// A workspace in a [`Scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeEntry {
    pub id: WorkspaceId,
    pub name: String,
}

/// Which workspaces a call may include for the active provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub provider_id: String,
    pub provider_name: String,
    /// Label of the active context (`All` or a workspace name).
    pub context_label: String,
    pub included: Vec<ScopeEntry>,
    pub excluded: Vec<(ScopeEntry, Exclusion)>,
}

impl Scope {
    /// `true` when nothing may be sent (AI features decline or fall back to templates).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.included.is_empty()
    }

    /// Ids of eligible workspaces.
    #[must_use]
    pub fn included_ids(&self) -> HashSet<WorkspaceId> {
        self.included.iter().map(|e| e.id).collect()
    }

    /// Compact scope pill: `AI · Anthropic · Personal · 1 workspace excluded`.
    #[must_use]
    pub fn pill(&self) -> String {
        self.pill_with("·")
    }

    /// [`Self::pill`] with another separator (the TUI passes `|` in ASCII icon mode). Workspace
    /// and provider names are kept as they are.
    #[must_use]
    pub fn pill_with(&self, sep: &str) -> String {
        let scope = match self.included.as_slice() {
            [] => format!("AI off for {}", self.context_label),
            [one] => one.name.clone(),
            [a, b] => format!("{}, {}", a.name, b.name),
            many => format!("{} workspaces", many.len()),
        };
        let mut pill = format!("AI {sep} {} {sep} {scope}", self.provider_name);
        match self.excluded.len() {
            0 => {}
            1 => pill.push_str(&format!(" {sep} 1 workspace excluded")),
            n => pill.push_str(&format!(" {sep} {n} workspaces excluded")),
        }
        pill
    }
}

/// Resolve the scope for `provider` under `context`.
#[must_use]
pub fn scope(
    workspaces: &[Workspace],
    context: &Context,
    provider: &ProviderSpec,
    context_label: &str,
) -> Scope {
    let in_context = context.included_workspace_ids(workspaces);
    let by_id: HashMap<WorkspaceId, &Workspace> = workspaces.iter().map(|w| (w.id, w)).collect();
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for ws in workspaces.iter().filter(|w| in_context.contains(&w.id)) {
        let parent = ws.parent_id.and_then(|p| by_id.get(&p).copied());
        let settings = ws.resolve_settings(parent);
        let entry = ScopeEntry {
            id: ws.id,
            name: ws.name.clone(),
        };
        if !settings.ai_enabled {
            excluded.push((entry, Exclusion::AiOff));
        } else if let Some(pin) = settings.ai_provider.filter(|p| *p != provider.id) {
            excluded.push((entry, Exclusion::PinnedTo(pin)));
        } else {
            included.push(entry);
        }
    }
    Scope {
        provider_id: provider.id.clone(),
        provider_name: provider.display_name.clone(),
        context_label: context_label.to_owned(),
        included,
        excluded,
    }
}

/// Payload size limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_tasks: usize,
    pub max_events: usize,
    /// Include (redacted, truncated) task descriptions.
    pub include_notes: bool,
    pub notes_chars: usize,
    /// Send events of hidden calendars (`visible = false`) of eligible workspaces as events.
    /// Only plan assist does (user decision: the planner counts them as busy, so the AI must
    /// plan around them); otherwise they become anonymous `Busy` when they block time.
    pub include_hidden_events: bool,
    /// Time blocks of excluded tasks overlapping this half-open window become `Busy`; `None`
    /// sends none (the caller has no period to bound them to).
    pub busy_window: Option<(Timestamp, Timestamp)>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_tasks: 50,
            max_events: 50,
            include_notes: true,
            notes_chars: 280,
            include_hidden_events: false,
            busy_window: None,
        }
    }
}

/// Redacted context sent to a provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ContextPayload {
    /// Eligible workspace names.
    pub workspaces: Vec<String>,
    pub tasks: Vec<TaskItem>,
    pub events: Vec<EventItem>,
    /// Anonymous intervals of excluded `blocks_planner` events.
    pub busy: Vec<BusyInterval>,
}

/// A task from an eligible workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskItem {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub status: String,
    pub priority: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// An event from an eligible workspace (attendee count only; no location / links).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventItem {
    pub title: String,
    pub workspace: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub attendee_count: usize,
}

/// An opaque busy interval (`"Busy"`, start / end only).
///
/// Coarsened so the payload does not reveal how many meetings an excluded workspace has or
/// their exact times: the start is rounded down and the end up to [`BUSY_GRANULARITY_SECS`],
/// overlapping or touching intervals merge, and the list is capped at `Limits::max_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BusyInterval {
    pub title: &'static str,
    pub start: String,
    pub end: String,
}

/// Busy interval granularity (15 minutes).
pub const BUSY_GRANULARITY_SECS: i64 = 15 * 60;

/// Build the redacted payload for `scope` from local data.
///
/// - Eligible tasks (up to `max_tasks`) and visible eligible events (up to `max_events`) are
///   sent redacted.
/// - Anonymous `Busy` intervals cover time that blocks the planner but may not be described:
///   events of excluded workspaces, hidden-calendar events of eligible workspaces (unless
///   [`Limits::include_hidden_events`]), and time blocks (`start_at` / `end_at`) of excluded
///   tasks inside [`Limits::busy_window`]. Only events that block time count ([`Event::blocks_time`]: `blocks_planner`, not
///   cancelled, not transparent).
#[must_use]
pub fn build_payload(
    scope: &Scope,
    tasks: &[Task],
    events: &[Event],
    limits: Limits,
) -> ContextPayload {
    let names: HashMap<WorkspaceId, &str> = scope
        .included
        .iter()
        .map(|e| (e.id, e.name.as_str()))
        .collect();
    let mut out = ContextPayload {
        workspaces: scope
            .included
            .iter()
            .map(|e| redact_text(&e.name))
            .collect(),
        ..ContextPayload::default()
    };
    let mut busy: Vec<(Timestamp, Timestamp)> = Vec::new();
    for t in tasks.iter().filter(|t| !t.is_deleted()) {
        let Some(ws) = names.get(&t.workspace_id) else {
            if let (Some(start), Some(end), Some((from, to))) =
                (t.start_at, t.end_at, limits.busy_window)
                && start < end
                && end > from
                && start < to
            {
                busy.push((start, end));
            }
            continue;
        };
        if out.tasks.len() >= limits.max_tasks {
            continue;
        }
        let notes = (limits.include_notes && !t.description.trim().is_empty()).then(|| {
            let red = redact_text(t.description.trim());
            truncate(&red, limits.notes_chars)
        });
        out.tasks.push(TaskItem {
            id: t.display_id.to_string(),
            title: redact_text(&t.title),
            workspace: redact_text(ws),
            status: t.status.as_str().to_owned(),
            priority: t.priority.level(),
            due: t.due_at.map(|d| d.to_string()),
            scheduled: t.scheduled_for.map(|d| d.to_string()),
            estimate_min: t.estimate_min,
            notes,
        });
    }
    for e in events {
        match names.get(&e.workspace_id) {
            Some(ws) if e.visible || limits.include_hidden_events => {
                if out.events.len() < limits.max_events {
                    out.events.push(EventItem {
                        title: redact_text(&e.title),
                        workspace: redact_text(ws),
                        start: e.start.to_string(),
                        end: e.end.to_string(),
                        all_day: e.all_day,
                        attendee_count: e.attendees.len(),
                    });
                }
            }
            _ if e.blocks_time() && e.start < e.end => busy.push((e.start, e.end)),
            _ => {}
        }
    }
    out.busy = coarsen_busy(busy, limits.max_events);
    out
}

/// Round, merge and cap busy intervals (see [`BusyInterval`]).
fn coarsen_busy(mut busy: Vec<(Timestamp, Timestamp)>, cap: usize) -> Vec<BusyInterval> {
    let g = BUSY_GRANULARITY_SECS;
    let round = |ts: Timestamp, up: bool| {
        let s = ts.as_second();
        let mut r = s.div_euclid(g) * g;
        if up && (r < s || ts.subsec_nanosecond() > 0) {
            r += g;
        }
        Timestamp::from_second(r).unwrap_or(ts)
    };
    for iv in &mut busy {
        *iv = (round(iv.0, false), round(iv.1, true));
    }
    busy.sort();
    let mut merged: Vec<(Timestamp, Timestamp)> = Vec::new();
    for (start, end) in busy {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged.truncate(cap);
    merged
        .into_iter()
        .map(|(start, end)| BusyInterval {
            title: "Busy",
            start: start.to_string(),
            end: end.to_string(),
        })
        .collect()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

/// Replace emails, local file paths, URLs and credential-looking tokens in free text.
///
/// Safe for any UTF-8 input: it never slices at a byte offset that is not a char boundary.
///
/// Paths are redacted conservatively. A path start is detected anywhere a word boundary
/// allows one, including after a prefix such as `see:`, `path=`, `(` or a quote. Detected
/// starts are absolute (`/a/b`, `\a\b`), home (`~/`), relative (`./`, `../`), Windows drive
/// (`C:\`, `C:/`), UNC (`\\host`), `file:` URLs and bare relative paths (`a/b/c`,
/// `dir/file.ext`). From that start, everything through the end of the clause is replaced
/// by a single `[path]`. The run stops at a line break, at the closing bracket or quote
/// that matches an opener right before the path, or at clause punctuation (`, ; . ! ? :`
/// followed by whitespace) unless the next word still contains a path separator. Paths
/// with spaces are therefore never cut into a leaking fragment; over-redaction is accepted.
#[must_use]
pub fn redact_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((start, end)) = find_path(rest) {
        out.push_str(&redact_words(&rest[..start]));
        out.push_str("[path]");
        rest = &rest[end..];
    }
    out.push_str(&redact_words(rest));
    out
}

const SEPARATORS: [char; 2] = ['/', '\\'];
const CLAUSE_END: [char; 6] = [',', ';', '.', '!', '?', ':'];

/// `true` when a path may start right after `c` (anything but a word character).
fn is_boundary(c: char) -> bool {
    !(c.is_alphanumeric() || c == '_')
}

/// The leading run of `s` up to (not including) the first whitespace.
fn first_word(s: &str) -> &str {
    s.split(char::is_whitespace).next().unwrap_or_default()
}

enum Start {
    /// A path; `rooted` when it has an explicit root (`/`, `\\`, `~/`, `./`, `../`, `X:`,
    /// `\\\\host`, `file:`) rather than being a bare relative word (`a/b/c`, `dir/file.ext`).
    Path { rooted: bool },
    /// A non-`file` URL: skip this many bytes (the rest of the word).
    Link(usize),
}

/// Byte range of the first local path in `s` (see [`redact_text`]).
fn find_path(s: &str) -> Option<(usize, usize)> {
    let mut prev: Option<char> = None;
    let mut skip_until = 0;
    for (i, c) in s.char_indices() {
        if i >= skip_until && prev.is_none_or(is_boundary) {
            match path_start(&s[i..]) {
                Some(Start::Path { rooted }) => {
                    return Some((i, i + path_len(&s[i..], prev, rooted)));
                }
                Some(Start::Link(n)) => skip_until = i + n,
                None => {}
            }
        }
        prev = Some(c);
    }
    None
}

/// Length of a URL scheme (`https`) when `s` starts with `<scheme>://`.
fn url_scheme_len(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    if !chars.next().is_some_and(|(_, c)| c.is_ascii_alphabetic()) {
        return None;
    }
    let end = chars
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .map_or(s.len(), |(j, _)| j);
    s[end..].starts_with("://").then_some(end)
}

fn path_start(s: &str) -> Option<Start> {
    let lower_head: String = s.chars().take(5).collect::<String>().to_ascii_lowercase();
    if lower_head == "file:" {
        return Some(Start::Path { rooted: true });
    }
    if url_scheme_len(s).is_some() {
        return Some(Start::Link(first_word(s).len()));
    }
    let mut chars = s.chars();
    let (c0, c1, c2) = (chars.next()?, chars.next(), chars.next());
    let sep = |c: Option<char>| c.is_some_and(|c| SEPARATORS.contains(&c));
    let rooted = match c0 {
        '~' => sep(c1),
        '.' => sep(c1) || (c1 == Some('.') && sep(c2)),
        '\\' if c1 == Some('\\') => true,
        '/' | '\\' => {
            c1.is_some_and(|c| !c.is_whitespace() && !SEPARATORS.contains(&c))
                && first_word(s)[1..].contains(SEPARATORS)
        }
        c if c.is_ascii_alphabetic() && c1 == Some(':') && sep(c2) => true,
        c if c.is_alphanumeric() => {
            let word = first_word(s);
            let starts = is_bare_relative(word)
                || (is_loose_path_word(word) && bare_relative_ahead(&s[word.len()..]));
            return starts.then_some(Start::Path { rooted: false });
        }
        _ => false,
    };
    rooted.then_some(Start::Path { rooted: true })
}

/// `a/b/c` (two or more separators and a letter) or `dir/file.ext`.
fn is_bare_relative(word: &str) -> bool {
    let w = word.trim_end_matches(TRAILING_PUNCT);
    let seps = w.matches(SEPARATORS).count();
    if seps == 0 || !w.chars().any(char::is_alphabetic) {
        return false;
    }
    seps >= 2 || has_file_ext(w)
}

const TRAILING_PUNCT: [char; 13] = [
    ')', ']', '}', '>', '"', '\'', '`', ',', '.', ';', ':', '!', '?',
];

/// Whether the last path segment of `word` ends in a file extension (`x.txt`, `plan.md`).
fn has_file_ext(word: &str) -> bool {
    let w = word.trim_end_matches(TRAILING_PUNCT);
    let last = w.rsplit(SEPARATORS).next().unwrap_or_default();
    last.rsplit_once('.').is_some_and(|(name, ext)| {
        !name.is_empty()
            && (1..=6).contains(&ext.chars().count())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && ext.chars().any(|c| c.is_ascii_alphabetic())
    })
}

/// A word that continues a path: for a rooted run, any word with a separator; for a bare
/// relative run, a bare relative path ([`is_bare_relative`]) or any other word with a separator
/// and a letter ([`is_loose_path_word`]), so the spaced tail of `Projects/Acme Corp/notes` is
/// redacted too, while a known prose pair (`and/or`, `w/o`, `n/a`) or a number pair (`1/2`,
/// `24/7`) does not pull the prose before it into the run.
fn is_path_word(word: &str, rooted: bool) -> bool {
    if rooted {
        word.contains(SEPARATORS)
    } else {
        is_bare_relative(word) || is_loose_path_word(word)
    }
}

/// Slash pairs that read as prose, not paths (compared lower-cased, without surrounding
/// brackets or trailing punctuation).
const PROSE_PAIRS: [&str; 20] = [
    "and/or",
    "or/and",
    "w/o",
    "w/",
    "n/a",
    "c/o",
    "a/c",
    "b/w",
    "s/he",
    "he/she",
    "she/he",
    "his/her",
    "him/her",
    "yes/no",
    "on/off",
    "either/or",
    "tcp/ip",
    "i/o",
    "ui/ux",
    "km/h",
];

/// A word with a separator and a letter that is not a known prose pair or a number pair
/// (`1/2`, `24/7`, `12/31`): a possible fragment of a spaced path such as `Corp/notes`.
fn is_loose_path_word(word: &str) -> bool {
    let w = word
        .trim_start_matches(['(', '[', '{', '<', '"', '\'', '`'])
        .trim_end_matches(TRAILING_PUNCT);
    if !w.contains(SEPARATORS) || !w.chars().any(char::is_alphabetic) {
        return false;
    }
    let lower = w.to_lowercase();
    !PROSE_PAIRS.contains(&lower.as_str())
}

/// Whether a bare relative path ([`is_bare_relative`]) or another loose path word
/// ([`is_loose_path_word`]) follows in `after` before the next line break or clause end, so a
/// one-separator head such as `docs/Acme` in `docs/Acme Corp/plan.md` or
/// `docs/Acme Corp/plan` starts the run instead of leaking.
fn bare_relative_ahead(after: &str) -> bool {
    let line = after.split(['\n', '\r']).next().unwrap_or_default();
    for word in line.split_whitespace() {
        if is_bare_relative(word) || is_loose_path_word(word) {
            return true;
        }
        if word.ends_with(CLAUSE_END) {
            return false;
        }
    }
    false
}

/// Whether a path-like word follows in `after` before the next line break or clause end
/// (the clause-ending word itself is still checked).
fn path_word_ahead(after: &str, rooted: bool) -> bool {
    let line = after.split(['\n', '\r']).next().unwrap_or_default();
    for word in line.split_whitespace() {
        if is_path_word(word, rooted) {
            return true;
        }
        if word.ends_with(CLAUSE_END) {
            return false;
        }
    }
    false
}

/// Bytes of `tail` (which starts with a path) that belong to the path run.
///
/// - A closing bracket ends the run only when it balances the opener right before the path
///   (`(/a/My (old) dir/x)` keeps `(old)` inside); a matching quote always ends it.
/// - At clause punctuation followed by whitespace the run continues only when a path-like
///   word follows later in the same line, before the next clause end (`/a/Smith, John x/y`).
/// - A run past whitespace needs an explicit root or a file extension seen so far; a bare
///   relative word without one (`Mon/Wed/Fri`) continues only up to a later path-like word,
///   so the prose after it is kept.
fn path_len(tail: &str, opener: Option<char>, rooted: bool) -> usize {
    let closer = match opener {
        Some('(') => Some(')'),
        Some('[') => Some(']'),
        Some('{') => Some('}'),
        Some('<') => Some('>'),
        Some(q @ ('"' | '\'' | '`')) => Some(q),
        _ => None,
    };
    let nests = closer.is_some() && closer != opener;
    let mut depth = 0usize;
    let mut greedy = rooted;
    let mut end = 0;
    loop {
        let rest = &tail[end..];
        let mut word_len = rest.len();
        let mut closed = false;
        for (j, c) in rest.char_indices() {
            if c.is_whitespace() {
                word_len = j;
                break;
            }
            if nests && Some(c) == opener {
                depth += 1;
            } else if end + j > 0 && Some(c) == closer {
                if depth == 0 {
                    word_len = j;
                    closed = true;
                    break;
                }
                depth -= 1;
            }
        }
        let word = &rest[..word_len];
        let clause_end = word.ends_with(CLAUSE_END);
        greedy |= has_file_ext(word);
        end += word_len;
        if closed {
            return end;
        }
        let after = &tail[end..];
        let gap: usize = after
            .chars()
            .take_while(|c| c.is_whitespace() && !matches!(c, '\n' | '\r'))
            .map(char::len_utf8)
            .sum();
        let next = first_word(&after[gap..]);
        if next.is_empty() || ((clause_end || !greedy) && !path_word_ahead(&after[gap..], greedy)) {
            break;
        }
        end += gap;
    }
    let first = tail.chars().next().map_or(0, char::len_utf8);
    tail[..end].trim_end_matches(CLAUSE_END).len().max(first)
}

/// Word-level redaction of emails, URLs and secrets (paths are handled by [`find_path`]).
fn redact_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(char::is_whitespace) {
        let (word, ws) = match piece.char_indices().last() {
            Some((i, c)) if c.is_whitespace() => piece.split_at(i),
            _ => (piece, ""),
        };
        out.push_str(&redact_word(word));
        out.push_str(ws);
    }
    out
}

fn redact_word(word: &str) -> String {
    let lead = word
        .find(|c: char| !matches!(c, '(' | '[' | '{' | '<' | '"' | '\'' | '`'))
        .unwrap_or(word.len());
    let core_end = word
        .rfind(|c: char| {
            !matches!(
                c,
                ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | '.' | ';' | ':' | '!' | '?'
            )
        })
        .map_or(lead, |i| {
            i + word[i..].chars().next().map_or(1, char::len_utf8)
        });
    if core_end <= lead {
        return word.to_owned();
    }
    let (head, rest) = word.split_at(lead);
    let (core, tail) = rest.split_at(core_end - lead);
    let replaced = classify(core).map_or_else(|| core.to_owned(), str::to_owned);
    format!("{head}{replaced}{tail}")
}

fn classify(core: &str) -> Option<&'static str> {
    let lower = core.to_ascii_lowercase();
    if lower.contains("://") {
        return Some("[link]");
    }
    if let Some((local, domain)) = core.split_once('@')
        && !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
    {
        return Some("[email]");
    }
    if looks_like_secret(core, &lower) {
        return Some("[secret]");
    }
    None
}

fn looks_like_secret(core: &str, lower: &str) -> bool {
    const PREFIXES: [&str; 12] = [
        "sk-",
        "sk_",
        "pk_",
        "rk_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "glpat-",
    ];
    if PREFIXES.iter().any(|p| lower.starts_with(p)) && core.len() >= 12 {
        return true;
    }
    if (core.starts_with("AKIA") || core.starts_with("AIza")) && core.len() >= 16 {
        return true;
    }
    if lower.contains("token=") || lower.contains("key=") || lower.contains("password=") {
        return true;
    }
    // Long opaque runs (hex / base64-ish) with mixed digits and letters.
    core.len() >= 32
        && core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '='))
        && core.chars().any(|c| c.is_ascii_digit())
        && core.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_text_strips_paths_emails_links_and_secrets() {
        let s = redact_text(
            "Review (/Users/someone/docs/plan.md) with ana@example.com, see https://x.example/a?b \
             key sk-abcdefghijklmnop and ~/notes/x.txt C:\\temp\\a.txt token=abc ok.",
        );
        assert!(!s.contains("/Users"), "{s}");
        assert!(!s.contains("example.com"), "{s}");
        assert!(!s.contains("https"), "{s}");
        assert!(!s.contains("sk-abc"), "{s}");
        assert!(!s.contains("notes/x"), "{s}");
        assert!(!s.contains("temp"), "{s}");
        assert!(!s.contains("abc ok") || s.contains("[secret] ok"), "{s}");
        assert!(s.contains("[path])"), "{s}");
        assert!(s.contains("[email],"), "{s}");
        assert!(s.starts_with("Review ("), "{s}");
        // Ordinary words, dates and short tokens survive.
        assert_eq!(
            redact_text("Ship v1.2 on 2026-12-18 at 10:00 / 50%"),
            "Ship v1.2 on 2026-12-18 at 10:00 / 50%"
        );
    }

    /// Regression: multi-byte text right after an ASCII letter used to panic on a byte
    /// slice (`byte index 3 is not a char boundary`).
    #[test]
    fn redact_text_never_panics_on_non_ascii() {
        for s in [
            "Q4\u{2014}review",
            "a\u{2014}b",
            "a\u{2192}b",
            "a\u{65e5}\u{672c}",
            "x\u{1f389}",
            "x\u{1f389}party",
            // Shrunk proptest cases against the old byte-slicing code.
            "C\u{2014}",
            "A\u{11b00}",
            "a\u{20dd}b",
            "e\u{301}\u{301}x",
            "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30bf}\u{30b9}\u{30af}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} family",
            "(\u{2014}) [\u{65e5}] \"\u{1f389}\" ~\u{2014} /\u{65e5} C:\u{2014}",
        ] {
            // Unchanged: none of these is a path, link, email or secret.
            assert_eq!(redact_text(s), s);
        }
    }

    #[test]
    fn redact_text_handles_one_to_three_char_strings() {
        for s in [
            "",
            "a",
            "\u{2014}",
            "\u{1f389}",
            "a\u{65e5}",
            "x\u{1f389}",
            "a\u{2014}b",
            "a:",
            "a:\\",
            "C:/",
            "~",
            "~/",
            "./",
            "..",
            "/",
            "//",
            "\\",
            "\\\\",
            "\u{301}",
            "e\u{301}",
            "(~/",
            "n\u{303}o:\\",
        ] {
            let _ = redact_text(s);
        }
        assert_eq!(redact_text("a\u{2014}b"), "a\u{2014}b");
        assert_eq!(redact_text("~/"), "[path]");
    }

    #[test]
    fn non_ascii_paths_are_redacted_whole() {
        let s = redact_text("Q4\u{2014}review ~/\u{65e5}\u{672c}/\u{1f389} Mappe/x.txt, then ship");
        assert_eq!(s, "Q4\u{2014}review [path], then ship");
        let s = redact_text("see:/Users/Jos\u{e9} Garc\u{ed}a/Documentos/contrato.pdf");
        // The `see:` prefix is part of the same path-like word: over-redaction is accepted.
        assert_eq!(s, "[path]");
    }

    /// An unrooted `a/b/c` word without a file extension is redacted as one word; the
    /// prose after it survives.
    #[test]
    fn p88_bare_slash_words_do_not_wipe_the_title() {
        for (title, want) in [
            (
                "Mon/Wed/Fri gym with Sam before work",
                "[path] gym with Sam before work",
            ),
            (
                "Read/review/approve PR 42 by Friday",
                "[path] PR 42 by Friday",
            ),
            (
                "Yes/No/Maybe poll for team offsite in March",
                "[path] poll for team offsite in March",
            ),
            (
                "Buy S/M/L shirts and 1/2 cup sugar",
                "Buy [path] shirts and 1/2 cup sugar",
            ),
            (
                "Check example.com/docs/page before the call with Bob",
                "Check [path] before the call with Bob",
            ),
            // A later one-separator word (`and/or`, `w/o`) does not pull the prose
            // before it into the run; a later bare path still does.
            (
                "Mon/Wed/Fri gym with Sam and/or Bob",
                "[path] gym with Sam and/or Bob",
            ),
            ("Mon/Wed/Fri gym w/o Sam", "[path] gym w/o Sam"),
            ("docs/a/b then src/c/d.rs", "[path]"),
            // A later one-separator word that is not a prose pair continues an open
            // bare run, so the tail of a spaced path is not left in clear text.
            ("Projects/Clients/Acme Corp/notes", "[path]"),
            (
                "Projects/Clients/Acme Corp/notes, then call",
                "[path], then call",
            ),
            (
                "Mon/Wed/Fri gym n/a for 24/7 and 1/2 of Sam",
                "[path] gym n/a for 24/7 and 1/2 of Sam",
            ),
            ("Mon/Wed/Fri gym with Sam/Bob", "[path]"),
        ] {
            assert_eq!(redact_text(title), want, "{title}");
        }
        // Unchanged words: one separator, digits, URLs.
        for s in [
            "and/or w/o TCP/IP 24/7 1/2",
            "see https://x.example/a/b/c now",
        ] {
            assert!(!redact_text(s).contains("[path]"), "{s}");
        }
        // A bare run that reaches a file extension still redacts the spaced folder names.
        assert_eq!(
            redact_text("Users/someone/My Secret Folder/x.txt, then ship"),
            "[path], then ship"
        );
        // A one-separator head followed by a bare path in the same clause starts the
        // run, so the head folder (`docs/Acme`) does not leak.
        for (title, want) in [
            ("docs/Acme Corp/plan.md", "[path]"),
            ("Read docs/Acme Corp/plan.md today", "Read [path]"),
            ("Use TCP/IP for src/net/x.rs", "Use TCP/IP for [path]"),
            (
                "Fix docs/Acme today. Then src/a/b",
                "Fix docs/Acme today. Then [path]",
            ),
        ] {
            assert_eq!(redact_text(title), want, "{title}");
        }
    }

    /// A one-separator head followed by another loose path word in the same clause
    /// (`docs/Acme Corp/plan`, no root, no file extension) starts the run, so neither half
    /// stays in clear text. A spaced last segment with no separator after it
    /// (`Projects/Clients/Acme Corp notes`) cannot be told from prose: that limit is
    /// documented in docs/ai.md and characterised here.
    #[test]
    fn p119_spaced_unrooted_path_forms() {
        for (title, want) in [
            ("docs/Acme Corp/plan", "[path]"),
            ("Read docs/Acme Corp/plan today", "Read [path] today"),
            ("docs/Acme Corp/plan, then call", "[path], then call"),
            // Prose pairs still neither start nor extend a run.
            ("Use TCP/IP and/or w/o Bob", "Use TCP/IP and/or w/o Bob"),
            // A clause end between the two slash words stops the run start.
            (
                "Fix docs/Acme today. Then Corp/plan",
                "Fix docs/Acme today. Then Corp/plan",
            ),
        ] {
            assert_eq!(redact_text(title), want, "{title}");
        }
        // Documented over-redaction: two loose slash words in one clause form one run.
        assert_eq!(redact_text("Sam/Bob lunch with Ann/Lee"), "[path]");
        // Documented limit (docs/ai.md): the spaced last segment reads as prose; a rooted form
        // is redacted whole.
        assert_eq!(
            redact_text("Projects/Clients/Acme Corp notes"),
            "[path] Corp notes"
        );
        assert_eq!(redact_text("~/Projects/Clients/Acme Corp notes"), "[path]");
    }

    /// Clause punctuation inside a folder name, and brackets inside a bracketed path.
    #[test]
    fn p87_path_runs_cross_clause_punctuation_and_nested_brackets() {
        assert_eq!(
            redact_text("Comma /Users/someone/HR/Alpha, Commaleak Contracts/offerseg.pdf ok"),
            "Comma [path]"
        );
        assert_eq!(
            redact_text("Dot /Users/someone/Dr. Dotleak Notesleak/draftleak"),
            "Dot [path]"
        );
        assert_eq!(
            redact_text("Paren (/Users/someone/My (old) Parenleak Stuffleak/dataleak) after"),
            "Paren ([path]) after"
        );
        // A clause end with no path word after it still stops the run.
        assert_eq!(
            redact_text("See /Users/someone/x, then call. Later/maybe"),
            "See [path], then call. Later/maybe"
        );
    }

    proptest::proptest! {
        /// Redaction never panics on arbitrary Unicode and is stable on its own output.
        #[test]
        fn redact_text_never_panics(s in "\\PC*") {
            let once = redact_text(&s);
            let _ = redact_text(&once);
        }

        /// Dense mixes of path syntax, punctuation and multi-byte chars.
        #[test]
        fn redact_text_never_panics_on_path_like_soup(
            parts in proptest::collection::vec(
                proptest::sample::select(vec![
                    "/", "\\", "~", ".", "..", ":", "C", "a", "Q4", "file:", "https://", " ", "\n",
                    "(", ")", "\"", "'", "=", ",", "@", "\u{2014}", "\u{65e5}", "\u{1f389}",
                    "\u{301}", "\u{20dd}", "\u{e9}", "Users", "x.txt",
                ]),
                0..24,
            )
        ) {
            let s: String = parts.concat();
            let _ = redact_text(&s);
        }
    }
}
