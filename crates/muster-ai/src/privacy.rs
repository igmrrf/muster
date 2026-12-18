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
        let scope = match self.included.as_slice() {
            [] => format!("AI off for {}", self.context_label),
            [one] => one.name.clone(),
            [a, b] => format!("{}, {}", a.name, b.name),
            many => format!("{} workspaces", many.len()),
        };
        let mut pill = format!("AI · {} · {scope}", self.provider_name);
        match self.excluded.len() {
            0 => {}
            1 => pill.push_str(" · 1 workspace excluded"),
            n => pill.push_str(&format!(" · {n} workspaces excluded")),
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
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_tasks: 50,
            max_events: 50,
            include_notes: true,
            notes_chars: 280,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BusyInterval {
    pub title: &'static str,
    pub start: String,
    pub end: String,
}

/// Build the redacted payload for `scope` from local data.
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
    for t in tasks.iter().filter(|t| !t.is_deleted()) {
        let Some(ws) = names.get(&t.workspace_id) else {
            continue;
        };
        if out.tasks.len() >= limits.max_tasks {
            break;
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
            Some(ws) => {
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
            None if e.blocks_planner => out.busy.push(BusyInterval {
                title: "Busy",
                start: e.start.to_string(),
                end: e.end.to_string(),
            }),
            None => {}
        }
    }
    out.busy.sort_by(|a, b| a.start.cmp(&b.start));
    out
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
    Path,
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
                Some(Start::Path) => return Some((i, i + path_len(&s[i..], prev))),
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
        return Some(Start::Path);
    }
    if url_scheme_len(s).is_some() {
        return Some(Start::Link(first_word(s).len()));
    }
    let mut chars = s.chars();
    let (c0, c1, c2) = (chars.next()?, chars.next(), chars.next());
    let sep = |c: Option<char>| c.is_some_and(|c| SEPARATORS.contains(&c));
    let is_path = match c0 {
        '~' => sep(c1),
        '.' => sep(c1) || (c1 == Some('.') && sep(c2)),
        '\\' if c1 == Some('\\') => true,
        '/' | '\\' => {
            c1.is_some_and(|c| !c.is_whitespace() && !SEPARATORS.contains(&c))
                && first_word(s)[1..].contains(SEPARATORS)
        }
        c if c.is_ascii_alphabetic() && c1 == Some(':') && sep(c2) => true,
        c if c.is_alphanumeric() => is_bare_relative(first_word(s)),
        _ => false,
    };
    is_path.then_some(Start::Path)
}

/// `a/b/c` (two or more separators and a letter) or `dir/file.ext`.
fn is_bare_relative(word: &str) -> bool {
    let w = word.trim_end_matches([
        ')', ']', '}', '>', '"', '\'', '`', ',', '.', ';', ':', '!', '?',
    ]);
    let seps = w.matches(SEPARATORS).count();
    if seps == 0 || !w.chars().any(char::is_alphabetic) {
        return false;
    }
    if seps >= 2 {
        return true;
    }
    let last = w.rsplit(SEPARATORS).next().unwrap_or_default();
    last.rsplit_once('.').is_some_and(|(name, ext)| {
        !name.is_empty()
            && (1..=6).contains(&ext.chars().count())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && ext.chars().any(|c| c.is_ascii_alphabetic())
    })
}

/// Bytes of `tail` (which starts with a path) that belong to the path run.
fn path_len(tail: &str, opener: Option<char>) -> usize {
    let closer = match opener {
        Some('(') => Some(')'),
        Some('[') => Some(']'),
        Some('{') => Some('}'),
        Some('<') => Some('>'),
        Some(q @ ('"' | '\'' | '`')) => Some(q),
        _ => None,
    };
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
            if end + j > 0 && Some(c) == closer {
                word_len = j;
                closed = true;
                break;
            }
        }
        let clause_end = rest[..word_len].ends_with(CLAUSE_END);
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
        if next.is_empty() || (clause_end && !next.contains(SEPARATORS)) {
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

    /// R1-1 regression: multi-byte text right after an ASCII letter used to panic on a byte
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
