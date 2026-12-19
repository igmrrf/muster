//! NL Quick-add fallback (`parse`, `low` effort, JSON schema; SPEC §6.1, §10.1).
//!
//! Only on an explicit trigger (`ctrl-a` in Quick-add, `muster add --ai`). The request carries
//! the raw capture text (redacted like every other free text), `now`, the timezone and the
//! known workspaces / projects / tags of the eligible (`ai = true`, provider-matching)
//! workspaces only. The validated reply is turned back into canonical quick-add syntax
//! ([`to_quick_add`]) so the deterministic parser fills the usual preview chips and the normal
//! save path (unknown-entity prompts, `--create`) applies unchanged. Nothing is saved here.

use jiff::ZonedDateTime as Zoned;
use jiff::civil::{Date, DateTime};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{clean_line, require_stop};
use crate::AiError;
use crate::json::parse_structured;
use crate::privacy::redact_text;
use crate::session::Prompt;
use crate::wire::ChatResponse;

/// Schema name sent with the request.
pub const SCHEMA_NAME: &str = "muster_task";

/// Known entities of the eligible workspaces (sent to help the model pick existing names).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    /// Workspace slugs.
    pub workspaces: Vec<String>,
    /// `(workspace slug, project name)`.
    pub projects: Vec<(String, String)>,
    pub tags: Vec<String>,
}

/// JSON schema of the reply. Every field is required (empty string / `0` / `[]` mean "none"),
/// which is accepted by strict OpenAI-style schemas, Anthropic and Gemini alike.
#[must_use]
pub fn schema() -> Value {
    let s = |d: &str| json!({ "type": "string", "description": d });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "workspace", "project", "tags", "priority", "due", "scheduled",
                     "estimate_min", "energy", "description"],
        "properties": {
            "title": s("Task title without any metadata"),
            "workspace": s("Known workspace slug, or empty"),
            "project": s("Known project name, or empty"),
            "tags": { "type": "array", "items": { "type": "string" } },
            "priority": { "type": "integer", "description": "0 none, 1 low, 2 medium, 3 high, 4 urgent" },
            "due": s("YYYY-MM-DD or YYYY-MM-DDTHH:MM local time, or empty"),
            "scheduled": s("YYYY-MM-DD the user plans to work on it, or empty"),
            "estimate_min": { "type": "integer", "description": "Estimated minutes, 0 if unknown" },
            "energy": s("low, med, high, or empty"),
            "description": s("Extra notes, or empty")
        }
    })
}

/// The stable part of the prompt; the question is added with [`question`] once the scope is
/// known (see [`super::set_question`]).
#[must_use]
pub fn prompt() -> Prompt {
    Prompt {
        system: format!("{} JSON shape: {}", SYSTEM, schema()),
        question: String::new(),
        schema: Some((SCHEMA_NAME.to_owned(), schema())),
        max_tokens: 600,
    }
}

const SYSTEM: &str = "You are Muster's task capture parser. Turn one line of natural-language text \
                 into a single task as JSON matching the schema. Use only workspace, project and \
                 tag names listed in the request (leave a field empty when none fits). Resolve \
                 relative dates against the given local time and timezone. Never invent \
                 details that the text does not contain. Reply with the JSON object only.";

/// The volatile request: raw text, now, timezone and the eligible catalog.
#[must_use]
pub fn question(text: &str, now: &Zoned, catalog: &Catalog) -> String {
    let body = json!({
        "text": redact_text(text.trim()),
        "now": now.datetime().strftime("%Y-%m-%dT%H:%M").to_string(),
        "weekday": format!("{:?}", now.weekday()),
        "timezone": now.time_zone().iana_name().unwrap_or("local"),
        "known_workspaces": catalog.workspaces,
        "known_projects": catalog.projects.iter()
            .map(|(ws, p)| json!({ "workspace": ws, "project": redact_text(p) }))
            .collect::<Vec<_>>(),
        "known_tags": catalog.tags,
    });
    format!("Parse this capture into one task (JSON only):\n{body}")
}

/// Raw reply shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct RawTask {
    title: String,
    workspace: String,
    project: String,
    tags: Vec<String>,
    priority: i64,
    due: String,
    scheduled: String,
    estimate_min: i64,
    energy: String,
    description: String,
}

/// When a task is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    Date(Date),
    At(DateTime),
}

/// A validated AI parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiTask {
    pub title: String,
    pub workspace: Option<String>,
    pub project: Option<String>,
    pub tags: Vec<String>,
    pub priority: u8,
    pub due: Option<Due>,
    pub scheduled: Option<Date>,
    pub estimate_min: Option<u32>,
    /// `low` / `med` / `high`.
    pub energy: Option<&'static str>,
    pub description: Option<String>,
}

impl AiTask {
    /// Keep only names that were offered in `catalog` (the eligible workspaces): a workspace
    /// that is missing or was not offered becomes `fallback` (the workspace the caller checked
    /// before sending), and a project that was not offered for the final workspace is dropped.
    ///
    /// `explicit` means the user typed `@workspace` (it is `fallback`): the reply may not move
    /// the capture to another workspace, even an eligible one (P-108).
    pub fn restrict_to(&mut self, catalog: &Catalog, fallback: Option<&str>, explicit: bool) {
        let offered = |ws: &str| {
            catalog
                .workspaces
                .iter()
                .any(|w| w.eq_ignore_ascii_case(ws))
        };
        if (explicit && fallback.is_some()) || !self.workspace.as_deref().is_some_and(offered) {
            self.workspace = fallback.map(str::to_owned);
        }
        if let Some(project) = &self.project {
            let known = catalog.projects.iter().any(|(ws, name)| {
                name.eq_ignore_ascii_case(project)
                    && self
                        .workspace
                        .as_deref()
                        .is_none_or(|w| w.eq_ignore_ascii_case(ws))
            });
            if !known {
                self.project = None;
            }
        }
    }
}

fn opt(s: &str) -> Option<String> {
    let t = clean_line(s);
    (!t.is_empty()).then_some(t)
}

/// Keep identifier characters only (`[A-Za-z0-9_/-]`), as the quick-add grammar accepts.
fn ident(s: &str, sigil: char) -> Option<String> {
    let t: String = s
        .trim()
        .trim_start_matches(sigil)
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'))
        .collect();
    let t = t.trim_matches(|c| c == '/' || c == '-').to_owned();
    (!t.is_empty()).then_some(t)
}

fn parse_due(raw: &str) -> Result<Option<Due>, AiError> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.len() == 10
        && let Ok(d) = t.parse::<Date>()
    {
        return Ok(Some(Due::Date(d)));
    }
    t.replacen(' ', "T", 1)
        .parse::<DateTime>()
        .map(|dt| Some(Due::At(dt)))
        .map_err(|_| AiError::Parse(format!("invalid due `{t}` (expected YYYY-MM-DD[THH:MM])")))
}

/// Validate a raw reply into an [`AiTask`].
fn validate(raw: RawTask) -> Result<AiTask, AiError> {
    let title = clean_line(&raw.title);
    if title.is_empty() {
        return Err(AiError::Parse("the parsed task has no title".to_owned()));
    }
    if title.chars().count() > 300 {
        return Err(AiError::Parse("the parsed title is too long".to_owned()));
    }
    let priority = u8::try_from(raw.priority)
        .ok()
        .filter(|p| *p <= 4)
        .ok_or_else(|| AiError::Parse(format!("invalid priority {}", raw.priority)))?;
    let estimate_min = match raw.estimate_min {
        0 => None,
        n @ 1..=1440 => u32::try_from(n).ok(),
        n => return Err(AiError::Parse(format!("invalid estimate {n} minutes"))),
    };
    let scheduled = match raw.scheduled.trim() {
        "" => None,
        s => Some(
            s.get(..10)
                .unwrap_or(s)
                .parse::<Date>()
                .map_err(|_| AiError::Parse(format!("invalid scheduled date `{s}`")))?,
        ),
    };
    let energy = match raw.energy.trim().to_ascii_lowercase().as_str() {
        "" => None,
        "low" => Some("low"),
        "med" | "medium" => Some("med"),
        "high" => Some("high"),
        other => return Err(AiError::Parse(format!("invalid energy `{other}`"))),
    };
    let mut tags: Vec<String> = Vec::new();
    for t in &raw.tags {
        if let Some(tag) = ident(t, '#').filter(|t| t.chars().any(char::is_alphabetic))
            && !tags.iter().any(|x| x.eq_ignore_ascii_case(&tag))
        {
            tags.push(tag);
        }
    }
    Ok(AiTask {
        title,
        workspace: ident(&raw.workspace, '@'),
        project: opt(raw.project.trim_start_matches('+'))
            .map(|p| p.replace('"', ""))
            .filter(|p| !p.is_empty()),
        tags,
        priority,
        due: parse_due(&raw.due)?,
        scheduled,
        estimate_min,
        energy,
        description: opt(&raw.description),
    })
}

/// Decode and validate a reply (refusals / truncation / schema errors are errors).
pub fn decode(resp: &ChatResponse) -> Result<AiTask, AiError> {
    let text = require_stop(resp)?;
    validate(parse_structured::<RawTask>(text)?)
}

/// `true` when the quick-add lexer would read `word` as a token (so it must be escaped).
fn needs_escape(word: &str) -> bool {
    let Some(first) = word.chars().next() else {
        return false;
    };
    if matches!(first, '@' | '+' | '#' | '^' | '!' | '~') || word.starts_with("//") {
        return true;
    }
    word.split_once(':').is_some_and(|(p, _)| {
        matches!(
            p.to_ascii_lowercase().as_str(),
            "due"
                | "sched"
                | "on"
                | "est"
                | "every"
                | "every!"
                | "energy"
                | "wait"
                | "dep"
                | "defer"
        )
    })
}

fn fmt_minutes(m: u32) -> String {
    match (m / 60, m % 60) {
        (0, mm) => format!("{mm}m"),
        (h, 0) => format!("{h}h"),
        (h, mm) => format!("{h}h{mm}m"),
    }
}

/// Canonical quick-add text for a parsed task (title first, then tokens, then ` // notes`).
#[must_use]
pub fn to_quick_add(task: &AiTask) -> String {
    let mut parts: Vec<String> = task
        .title
        .split_whitespace()
        .map(|w| {
            if needs_escape(w) {
                format!("\\{w}")
            } else {
                w.to_owned()
            }
        })
        .collect();
    if let Some(ws) = &task.workspace {
        parts.push(format!("@{ws}"));
    }
    if let Some(p) = &task.project {
        if p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'))
        {
            parts.push(format!("+{p}"));
        } else {
            parts.push(format!("+\"{p}\""));
        }
    }
    for t in &task.tags {
        parts.push(format!("#{t}"));
    }
    if task.priority > 0 {
        parts.push(format!("!{}", task.priority));
    }
    match task.due {
        Some(Due::Date(d)) => parts.push(format!("due:{d}")),
        Some(Due::At(dt)) => parts.push(format!(
            "due:{} {:02}:{:02}",
            dt.date(),
            dt.hour(),
            dt.minute()
        )),
        None => {}
    }
    if let Some(s) = task.scheduled {
        parts.push(format!("sched:{s}"));
    }
    if let Some(m) = task.estimate_min {
        parts.push(format!("~{}", fmt_minutes(m)));
    }
    if let Some(e) = task.energy {
        parts.push(format!("energy:{e}"));
    }
    let mut out = parts.join(" ");
    if let Some(d) = &task.description {
        out.push_str(" // ");
        out.push_str(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{FinishReason, Usage};
    use muster_core::{KnownProject, KnownWorkspace, Priority, QuickAddContext, parse_quick_add};

    fn resp(text: &str, finish: FinishReason) -> ChatResponse {
        ChatResponse {
            text: text.into(),
            finish,
            usage: Usage::default(),
        }
    }

    fn ctx() -> QuickAddContext {
        let now: Zoned = "2026-12-15T09:12:00[UTC]".parse().unwrap();
        let mut c = QuickAddContext::new(now);
        c.known_workspaces = vec![KnownWorkspace::new("personal")];
        c.known_projects = vec![KnownProject::new("Home Admin", "personal")];
        c.known_tags = vec!["errands".into()];
        c
    }

    #[test]
    fn decodes_and_round_trips_through_the_deterministic_parser() {
        let r = resp(
            r##"```json
{"title":"Renew passport at #42 office","workspace":"@personal","project":"Home Admin",
 "tags":["#errands","errands","Gov Docs"],"priority":3,"due":"2026-12-20T17:00",
 "scheduled":"2026-12-18","estimate_min":90,"energy":"medium","description":"bring photos"}
```"##,
            FinishReason::Stop,
        );
        let t = decode(&r).unwrap();
        assert_eq!(t.tags, vec!["errands", "Gov-Docs"]);
        let text = to_quick_add(&t);
        assert_eq!(
            text,
            "Renew passport at \\#42 office @personal +\"Home Admin\" #errands #Gov-Docs !3 \
             due:2026-12-20 17:00 sched:2026-12-18 ~1h30m energy:med // bring photos"
        );
        let p = parse_quick_add(&text, &ctx()).unwrap();
        assert_eq!(p.title, "Renew passport at #42 office");
        assert_eq!(p.workspace, "personal");
        assert_eq!(p.project.as_deref(), Some("Home Admin"));
        assert_eq!(p.priority, Priority::High);
        assert!(p.due_has_time);
        assert_eq!(p.due_at.unwrap().hour(), 17);
        assert_eq!(p.scheduled_for.unwrap().to_string(), "2026-12-18");
        assert_eq!(p.estimate_min, Some(90));
        assert_eq!(p.description.as_deref(), Some("bring photos"));
    }

    #[test]
    fn titles_with_token_lookalikes_stay_literal() {
        let t = AiTask {
            title: "Email @ada re: due:friday !urgent ~maybe +1 ^cat //x".into(),
            workspace: None,
            project: None,
            tags: vec![],
            priority: 0,
            due: Some(Due::Date("2026-12-20".parse().unwrap())),
            scheduled: None,
            estimate_min: None,
            energy: None,
            description: None,
        };
        let p = parse_quick_add(&to_quick_add(&t), &ctx()).unwrap();
        assert_eq!(p.title, t.title);
        assert!(!p.due_has_time);
    }

    #[test]
    fn rejects_invalid_replies() {
        for bad in [
            r#"{"title":"  "}"#,
            r#"{"title":"x","priority":7}"#,
            r#"{"title":"x","due":"next friday"}"#,
            r#"{"title":"x","estimate_min":5000}"#,
            r#"{"title":"x","energy":"sleepy"}"#,
            r#"{"title":"x","scheduled":"soon"}"#,
            "not json",
        ] {
            assert!(
                decode(&resp(bad, FinishReason::Stop)).is_err(),
                "accepted {bad}"
            );
        }
        let ok = r#"{"title":"x"}"#;
        assert!(decode(&resp(ok, FinishReason::Stop)).is_ok());
        assert!(decode(&resp(ok, FinishReason::Refusal)).is_err());
        assert!(decode(&resp(ok, FinishReason::MaxTokens)).is_err());
    }

    #[test]
    fn restrict_to_keeps_only_offered_workspaces_and_projects() {
        let cat = Catalog {
            workspaces: vec!["personal".into(), "side".into()],
            projects: vec![("personal".into(), "Home".into())],
            tags: vec![],
        };
        let task = |ws: Option<&str>, p: Option<&str>| AiTask {
            title: "x".into(),
            workspace: ws.map(str::to_owned),
            project: p.map(str::to_owned),
            tags: vec![],
            priority: 0,
            due: None,
            scheduled: None,
            estimate_min: None,
            energy: None,
            description: None,
        };
        // A workspace that was not offered (e.g. an `ai = false` one) falls back to the target.
        let mut t = task(Some("acme"), Some("Budget"));
        t.restrict_to(&cat, Some("personal"), false);
        assert_eq!(t.workspace.as_deref(), Some("personal"));
        assert_eq!(t.project, None);
        // Missing workspace: the checked target.
        let mut t = task(None, Some("home"));
        t.restrict_to(&cat, Some("side"), false);
        assert_eq!(t.workspace.as_deref(), Some("side"));
        assert_eq!(t.project, None, "Home belongs to personal, not side");
        // Offered names are kept (case-insensitively).
        let mut t = task(Some("Personal"), Some("home"));
        t.restrict_to(&cat, Some("side"), false);
        assert_eq!(t.workspace.as_deref(), Some("Personal"));
        assert_eq!(t.project.as_deref(), Some("home"));
        // No fallback: the default workspace applies.
        let mut t = task(Some("acme"), None);
        t.restrict_to(&cat, None, false);
        assert_eq!(t.workspace, None);
        // P-108: an explicit `@side` wins over an offered workspace in the reply, and the
        // reply's project of the other workspace is dropped.
        let mut t = task(Some("Personal"), Some("home"));
        t.restrict_to(&cat, Some("side"), true);
        assert_eq!(t.workspace.as_deref(), Some("side"));
        assert_eq!(t.project, None);
    }

    #[test]
    fn question_redacts_text_and_lists_only_the_catalog() {
        let now: Zoned = "2026-12-15T09:12:00[UTC]".parse().unwrap();
        let cat = Catalog {
            workspaces: vec!["personal".into()],
            projects: vec![("personal".into(), "Home".into())],
            tags: vec!["errands".into()],
        };
        let q = question("call bob at bob@example.com re ~/docs/x.pdf", &now, &cat);
        assert!(q.contains("[email]") && q.contains("[path]"), "{q}");
        assert!(!q.contains("bob@example.com"));
        assert!(q.contains("\"known_workspaces\":[\"personal\"]"));
        assert!(q.contains("2026-12-15T09:12"));
    }
}
