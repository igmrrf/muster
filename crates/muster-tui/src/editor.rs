//! External `$EDITOR` front-matter + markdown round-trip, `!1`–`!9` shell shortcuts,
//! OSC 52 clipboard yank, and browser URL opening (SPEC §6.2, §11 #16, §12.3).

use std::collections::BTreeMap;
use std::io::Write;
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use jiff::Timestamp;
use jiff::civil::Date;
use muster_core::{Priority, Task, TaskStatus};

/// Serialize a [`Task`] into YAML-style front-matter + markdown description body for `$EDITOR`.
#[must_use]
pub fn serialize_task_frontmatter(task: &Task) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("title: {}\n", yaml_escape(&task.title)));
    out.push_str(&format!("status: {}\n", task.status.as_str()));
    out.push_str(&format!("priority: {}\n", task.priority.as_str()));
    out.push_str(&format!("due_at: {}\n", due_frontmatter_value(task)));
    if let Some(sched) = task.scheduled_for {
        out.push_str(&format!("scheduled_for: {sched}\n"));
    } else {
        out.push_str("scheduled_for:\n");
    }
    if let Some(est) = task.estimate_min {
        out.push_str(&format!("estimate_min: {est}\n"));
    } else {
        out.push_str("estimate_min:\n");
    }
    if let Some(wait) = &task.waiting_on {
        out.push_str(&format!("waiting_on: {}\n", yaml_escape(wait)));
    } else {
        out.push_str("waiting_on:\n");
    }
    out.push_str("---\n");
    out.push_str(&task.description);
    if !task.description.ends_with('\n') && !task.description.is_empty() {
        out.push('\n');
    }
    out
}

/// Front-matter `due_at` value: RFC3339 for a timed due, local `YYYY-MM-DD` for a date-only due
/// (`due_has_time = false`), empty when unset.
fn due_frontmatter_value(task: &Task) -> String {
    match task.due_at {
        Some(due) if task.due_has_time => due.to_string(),
        Some(due) => crate::tasks_state::ts_to_local_zoned(due)
            .date()
            .to_string(),
        None => String::new(),
    }
}

/// Parse edited YAML/TOML front-matter + markdown body back into an updated [`Task`].
///
/// Supports both `---` (YAML key: value) and `+++` (TOML key = value) delimiters.
pub fn apply_task_frontmatter(original: &Task, edited: &str) -> Result<Task> {
    let mut updated = original.clone();
    let trimmed = edited.trim_start_matches('\u{feff}');

    let (frontmatter, body, is_toml) = if let Some(rest) = trimmed.strip_prefix("---\n") {
        let Some(end) = rest.find("\n---") else {
            bail!("unterminated YAML front-matter (missing closing `---`)");
        };
        let fm = &rest[..end];
        let after = &rest[end + 4..];
        let body = after.strip_prefix('\n').unwrap_or(after);
        (fm, body, false)
    } else if let Some(rest) = trimmed.strip_prefix("+++\n") {
        let Some(end) = rest.find("\n+++") else {
            bail!("unterminated TOML front-matter (missing closing `+++`)");
        };
        let fm = &rest[..end];
        let after = &rest[end + 4..];
        let body = after.strip_prefix('\n').unwrap_or(after);
        (fm, body, true)
    } else {
        // No front-matter header: treat entire text as markdown description.
        updated.description = trimmed.trim_end_matches('\n').to_owned();
        return Ok(updated);
    };

    let kv = if is_toml {
        parse_toml_frontmatter(frontmatter)?
    } else {
        parse_yaml_frontmatter(frontmatter)
    };

    if let Some(title) = kv.get("title") {
        let t = title.trim();
        if t.is_empty() {
            bail!("task title cannot be empty");
        }
        updated.title = t.to_owned();
    }
    if let Some(status_raw) = kv.get("status")
        && !status_raw.trim().is_empty()
    {
        updated.status = status_raw
            .trim()
            .parse::<TaskStatus>()
            .map_err(|e| anyhow::anyhow!("invalid status `{status_raw}`: {e}"))?;
    }
    if let Some(pri_raw) = kv.get("priority")
        && !pri_raw.trim().is_empty()
    {
        updated.priority = pri_raw
            .trim()
            .parse::<Priority>()
            .map_err(|e| anyhow::anyhow!("invalid priority `{pri_raw}`: {e}"))?;
    }
    if let Some(due_raw) = kv.get("due_at") {
        let s = due_raw.trim();
        if s == due_frontmatter_value(original) {
            // Untouched: keep the stored instant and `due_has_time` exactly as they were.
        } else if s.is_empty() || s == "null" || s == "~" {
            updated.due_at = None;
            updated.due_has_time = false;
        } else if let Ok(ts) = s.parse::<Timestamp>() {
            updated.due_at = Some(ts);
            updated.due_has_time = true;
        } else if let Ok(d) = s.parse::<Date>() {
            let ts = crate::tasks_state::date_to_eod_timestamp(d)
                .ok_or_else(|| anyhow::anyhow!("invalid due date `{s}`"))?;
            updated.due_at = Some(ts);
            updated.due_has_time = false;
        } else {
            bail!("invalid due_at `{s}` (expected RFC3339 timestamp or YYYY-MM-DD)");
        }
    }
    if let Some(sched_raw) = kv.get("scheduled_for") {
        let s = sched_raw.trim();
        if s.is_empty() || s == "null" || s == "~" {
            updated.scheduled_for = None;
        } else {
            updated.scheduled_for = Some(
                s.parse::<Date>()
                    .map_err(|e| anyhow::anyhow!("invalid scheduled_for `{s}`: {e}"))?,
            );
        }
    }
    if let Some(est_raw) = kv.get("estimate_min") {
        let s = est_raw.trim();
        if s.is_empty() || s == "null" || s == "~" {
            updated.estimate_min = None;
        } else {
            updated.estimate_min = Some(
                s.parse::<u32>()
                    .with_context(|| format!("invalid estimate_min `{s}`"))?,
            );
        }
    }
    if let Some(wait_raw) = kv.get("waiting_on") {
        let s = wait_raw.trim();
        if s.is_empty() || s == "null" || s == "~" {
            updated.waiting_on = None;
        } else {
            updated.waiting_on = Some(s.to_owned());
        }
    }

    updated.description = body.trim_end_matches('\n').to_owned();
    Ok(updated)
}

/// Open `task` in `$EDITOR` (or `editor_override` in tests) via a temporary `.md` file
/// and return the parsed updated [`Task`].
pub fn run_external_editor(task: &Task, editor_override: Option<&str>) -> Result<Task> {
    let editor = editor_override
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("VISUAL")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".to_owned());

    let mut tmp = tempfile::Builder::new()
        .prefix(&format!("muster-task-{}-", task.display_id.get()))
        .suffix(".md")
        .tempfile()
        .context("failed to create temporary file for $EDITOR")?;

    let initial = serialize_task_frontmatter(task);
    tmp.write_all(initial.as_bytes())
        .context("failed to write task front-matter to temp file")?;
    tmp.flush().context("failed to flush temp file")?;
    let path = tmp.path().to_path_buf();

    let mut parts = editor.split_whitespace();
    let bin = parts.next().context("empty $EDITOR command")?;
    let mut cmd = Command::new(bin);
    for arg in parts {
        cmd.arg(arg);
    }
    cmd.arg(&path);

    let status = cmd
        .status()
        .with_context(|| format!("failed to launch editor `{editor}`"))?;
    if !status.success() {
        bail!("editor `{editor}` exited with status {status}");
    }

    let edited = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read edited file `{}`", path.display()))?;
    apply_task_frontmatter(task, &edited)
}

/// Output of executing a user shell shortcut (`!1`–`!9`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellShortcutResult {
    pub slot: u8,
    pub success: bool,
    pub output: String,
}

/// Execute a configured shell shortcut command (`!1`–`!9`) with `MR_TASK_ID` and `MR_TASK_URL`
/// exported in the child process environment (SPEC §11 #16, AC3).
pub fn run_shell_shortcut(slot: u8, command: &str, task: &Task) -> Result<ShellShortcutResult> {
    let task_id_env = task.display_id.get().to_string();
    let task_url_env = task
        .external_ref
        .as_ref()
        .and_then(|r| r.url.as_deref())
        .unwrap_or("")
        .to_owned();

    let output = Command::new("sh")
        .arg("-c")
        .arg(command)
        .env("MR_TASK_ID", &task_id_env)
        .env("MR_TASK_URL", &task_url_env)
        .output()
        .with_context(|| format!("failed to run shell shortcut !{slot}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (false, true) => stdout,
        (true, false) => stderr,
        (false, false) => format!("{stdout} ({stderr})"),
        (true, true) => String::new(),
    };

    Ok(ShellShortcutResult {
        slot,
        success: output.status.success(),
        output: combined,
    })
}

/// Encode `text` into an OSC 52 clipboard escape sequence (`\x1b]52;c;<base64>\x07`) so `y`
/// works seamlessly over SSH and tmux (SPEC §12.3).
#[must_use]
pub fn encode_osc52(text: &str) -> String {
    let b64 = base64_encode(text.as_bytes());
    format!("\x1b]52;c;{b64}\x07")
}

/// Format a task as a clean standup / markdown yank line for `y`.
#[must_use]
pub fn format_yank_line(task: &Task) -> String {
    if let Some(url) = task.external_ref.as_ref().and_then(|r| r.url.as_deref()) {
        format!("- [#{} {}]({url})", task.display_id.get(), task.title)
    } else {
        format!("- #{} {}", task.display_id.get(), task.title)
    }
}

/// Open an external URL in the platform browser (`open` on macOS, `xdg-open` on Linux).
pub fn open_external_url(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let launcher = "open";
    #[cfg(not(target_os = "macos"))]
    let launcher = "xdg-open";

    Command::new(launcher)
        .arg(url)
        .spawn()
        .with_context(|| format!("failed to launch `{launcher}` for URL"))?;
    Ok(())
}

fn yaml_escape(raw: &str) -> String {
    if raw.contains(':') || raw.contains('#') || raw.contains('"') || raw.contains('\n') {
        format!("\"{}\"", raw.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        raw.to_owned()
    }
}

fn parse_yaml_frontmatter(fm: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in fm.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = unquote(v.trim());
            map.insert(key, val);
        }
    }
    map
}

fn parse_toml_frontmatter(fm: &str) -> Result<BTreeMap<String, String>> {
    let val: toml::Value = toml::from_str(fm).context("invalid TOML front-matter")?;
    let mut map = BTreeMap::new();
    if let Some(table) = val.as_table() {
        for (k, v) in table {
            let s = match v {
                toml::Value::String(s) => s.clone(),
                toml::Value::Integer(n) => n.to_string(),
                toml::Value::Float(f) => f.to_string(),
                toml::Value::Boolean(b) => b.to_string(),
                toml::Value::Datetime(d) => d.to_string(),
                other => other.to_string(),
            };
            map.insert(k.to_ascii_lowercase(), s);
        }
    }
    Ok(map)
}

fn unquote(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw[1..raw.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        raw.to_owned()
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::{DisplayId, WorkspaceId};

    fn task_due(due_has_time: bool) -> Task {
        let now: Timestamp = "2026-12-17T09:00:00Z".parse().unwrap();
        let mut t = Task::new(
            DisplayId::new(1).unwrap(),
            "Write report",
            WorkspaceId::new(),
            now,
        )
        .unwrap();
        t.due_at = Some("2026-12-17T17:00:00Z".parse().unwrap());
        t.due_has_time = due_has_time;
        t
    }

    #[test]
    fn date_only_due_round_trips_unchanged() {
        let task = task_due(false);
        let fm = serialize_task_frontmatter(&task);
        let due_line = fm.lines().find(|l| l.starts_with("due_at:")).unwrap();
        assert!(
            !due_line.contains('T'),
            "date-only due serialized as date: {due_line}"
        );
        let edited = fm.replace("title: Write report", "title: Write the report");
        let back = apply_task_frontmatter(&task, &edited).unwrap();
        assert_eq!(back.title, "Write the report");
        assert!(!back.due_has_time);
        assert_eq!(back.due_at, task.due_at);
    }

    #[test]
    fn timed_due_round_trips_unchanged() {
        let task = task_due(true);
        let back = apply_task_frontmatter(&task, &serialize_task_frontmatter(&task)).unwrap();
        assert!(back.due_has_time);
        assert_eq!(back, task);
    }

    #[test]
    fn changed_due_values_still_parse() {
        let task = task_due(false);
        let fm = serialize_task_frontmatter(&task);
        let line = fm
            .lines()
            .find(|l| l.starts_with("due_at:"))
            .unwrap()
            .to_owned();
        let timed =
            apply_task_frontmatter(&task, &fm.replace(&line, "due_at: 2026-12-20T10:00:00Z"))
                .unwrap();
        assert!(timed.due_has_time);
        let dated =
            apply_task_frontmatter(&task, &fm.replace(&line, "due_at: 2026-12-21")).unwrap();
        assert!(!dated.due_has_time);
        assert_ne!(dated.due_at, task.due_at);
        let cleared = apply_task_frontmatter(&task, &fm.replace(&line, "due_at:")).unwrap();
        assert_eq!(cleared.due_at, None);
    }
}
