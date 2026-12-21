//! Editable Task Detail pane state with `tui-textarea-2` description editor,
//! subtasks, dependency links, urgency breakdown, and activity/audit timeline (§6.2).

use muster_core::{Task, TaskId};
use muster_store::{AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, AuditLogRecord};
use tui_textarea::{TextArea, WrapMode};
use unicode_width::UnicodeWidthStr;

/// Navigable rows/fields inside the Detail pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailField {
    Title,
    Status,
    Priority,
    Workspace,
    Project,
    Category,
    Due,
    Scheduled,
    Estimate,
    Tags,
    /// Recurrence rule ("Repeat"), editable with a next-5-dates preview (§6.7).
    Repeat,
    Description,
    Subtasks,
    Dependencies,
    Activity,
}

impl DetailField {
    pub const ALL: [Self; 15] = [
        Self::Title,
        Self::Status,
        Self::Priority,
        Self::Workspace,
        Self::Project,
        Self::Category,
        Self::Due,
        Self::Scheduled,
        Self::Estimate,
        Self::Tags,
        Self::Repeat,
        Self::Description,
        Self::Subtasks,
        Self::Dependencies,
        Self::Activity,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Status => "Status",
            Self::Priority => "Priority",
            Self::Workspace => "Workspace",
            Self::Project => "Project",
            Self::Category => "Category",
            Self::Due => "Due",
            Self::Scheduled => "Scheduled",
            Self::Estimate => "Estimate",
            Self::Tags => "Tags",
            Self::Repeat => "Repeat",
            Self::Description => "Description",
            Self::Subtasks => "Subtasks",
            Self::Dependencies => "Dependencies",
            Self::Activity => "Activity",
        }
    }
}

/// Complete interactive state of the Detail pane (`enter` / `l`).
#[derive(Debug, Clone)]
pub struct DetailState {
    pub task_id: TaskId,
    pub field_idx: usize,
    pub editing_description: bool,
    pub textarea: TextArea<'static>,
    pub audit_records: Vec<AuditLogRecord>,
    pub scroll: u16,
}

impl DetailState {
    /// Open detail state for `task`.
    #[must_use]
    pub fn for_task(task: &Task) -> Self {
        let textarea = description_editor(&task.description);
        Self {
            task_id: task.id,
            field_idx: 0,
            editing_description: false,
            textarea,
            audit_records: Vec::new(),
            scroll: 0,
        }
    }

    /// Currently focused [`DetailField`].
    #[must_use]
    pub fn current_field(&self) -> DetailField {
        DetailField::ALL
            .get(self.field_idx)
            .copied()
            .unwrap_or(DetailField::Title)
    }

    /// Sync textarea buffer from an updated [`Task`] when not actively editing.
    pub fn sync_from_task(&mut self, task: &Task) {
        if self.editing_description {
            return;
        }
        self.textarea = description_editor(&task.description);
    }

    /// Return the full edited description text from the `tui-textarea-2` buffer.
    #[must_use]
    pub fn description_text(&self) -> String {
        self.textarea.lines().join("\n")
    }
}

/// The description editor for `text`. Long lines soft-wrap at word boundaries: the widget's
/// default (`WrapMode::None`) scrolled one long line sideways instead. Wrapping is
/// render-only, so [`DetailState::description_text`] returns the typed text without soft
/// breaks; an oversized word (or a CJK run without spaces) splits at grapheme boundaries.
fn description_editor(text: &str) -> TextArea<'static> {
    let lines: Vec<String> = if text.is_empty() {
        vec![String::new()]
    } else {
        text.lines().map(str::to_owned).collect()
    };
    let mut textarea = TextArea::new(lines);
    textarea.set_wrap_mode(WrapMode::Word);
    textarea
}

/// Format an [`AuditLogRecord`] as a human-readable activity line without raw JSON dumps.
#[must_use]
pub fn format_activity_line(rec: &AuditLogRecord, ellipsis: &str) -> String {
    let ts = crate::tasks_state::ts_to_local_zoned(rec.entry.timestamp)
        .strftime("%-d %b %H:%M")
        .to_string();
    let summary = match rec.entry.field.as_str() {
        AUDIT_FIELD_CREATE => "created".to_owned(),
        AUDIT_FIELD_DELETE => "deleted".to_owned(),
        field => {
            let new_val = format_audit_value(rec.entry.new_value.as_deref(), ellipsis);
            if let Some(old_raw) = rec.entry.old_value.as_deref() {
                let old_val = format_audit_value(Some(old_raw), ellipsis);
                format!("{field}: {old_val} -> {new_val}")
            } else {
                format!("{field}: {new_val}")
            }
        }
    };
    format!("{ts}  {summary}")
}

fn format_audit_value(raw: Option<&str>, ellipsis: &str) -> String {
    let Some(s) = raw else {
        return "-".to_owned();
    };
    let parsed = serde_json::from_str::<serde_json::Value>(s);
    let rendered = match parsed {
        Ok(serde_json::Value::String(st)) => st,
        Ok(serde_json::Value::Null) => "none".to_owned(),
        Ok(serde_json::Value::Bool(b)) => b.to_string(),
        Ok(serde_json::Value::Number(n)) => n.to_string(),
        Ok(serde_json::Value::Array(arr)) => {
            if arr.is_empty() {
                "none".to_owned()
            } else {
                format!("{} items", arr.len())
            }
        }
        Ok(serde_json::Value::Object(_)) => "{...}".to_owned(),
        Err(_) => s.to_owned(),
    };
    truncate_chars(&rendered, 28, ellipsis)
}

fn truncate_chars(s: &str, max_chars: usize, ellipsis: &str) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push_str(ellipsis);
    out
}

/// Format the time-block interval of a time-blocked task in local time, if present.
#[must_use]
pub fn format_block_label(task: &Task, now: jiff::Timestamp) -> Option<String> {
    let block = crate::model::Model::task_block_interval(task)?;
    let start_local = crate::tasks_state::ts_to_local_zoned(block.start);
    let end_local = crate::tasks_state::ts_to_local_zoned(block.end);
    let today = crate::tasks_state::ts_to_local_zoned(now).date();
    let day_label = if start_local.date() == today {
        "today".to_owned()
    } else if start_local.date() == today.tomorrow().unwrap_or(today) {
        "tomorrow".to_owned()
    } else {
        start_local.strftime("%a %-d %b %Y").to_string()
    };
    Some(format!(
        "{day_label} {:02}:{:02}-{:02}:{:02}",
        start_local.hour(),
        start_local.minute(),
        end_local.hour(),
        end_local.minute()
    ))
}

/// Word-wrap `text` into lines that fit within `max_width` columns, prepending `first_prefix`
/// on the first line and `cont_prefix` on every wrapped continuation line.
#[must_use]
pub fn wrap_indented_text(
    first_prefix: &str,
    cont_prefix: &str,
    text: &str,
    max_width: usize,
) -> Vec<String> {
    if max_width == 0 {
        return Vec::new();
    }
    let first_w = first_prefix.width();
    let cont_w = cont_prefix.width();
    if first_w + text.width() <= max_width {
        return vec![format!("{first_prefix}{text}")];
    }
    if text.trim().is_empty() {
        return vec![first_prefix.to_owned()];
    }

    let mut out = Vec::new();
    let mut current_prefix = first_prefix;
    let mut room = max_width.saturating_sub(first_w).max(1);
    let mut row = String::new();
    let mut row_cols = 0usize;

    for word in text.split_whitespace() {
        let word_cols = word.width();
        if !row.is_empty() && row_cols + 1 + word_cols <= room {
            row.push(' ');
            row.push_str(word);
            row_cols += 1 + word_cols;
            continue;
        }
        if !row.is_empty() {
            out.push(format!("{current_prefix}{row}"));
            current_prefix = cont_prefix;
            room = max_width.saturating_sub(cont_w).max(1);
            row.clear();
            row_cols = 0;
        }
        if word_cols <= room {
            row.push_str(word);
            row_cols = word_cols;
        } else {
            // Hard-split a single oversized word across rows at char boundaries.
            for ch in word.chars() {
                let mut buf = [0u8; 4];
                let ch_str = ch.encode_utf8(&mut buf);
                let ch_w = ch_str.width();
                if !row.is_empty() && row_cols + ch_w > room {
                    out.push(format!("{current_prefix}{row}"));
                    current_prefix = cont_prefix;
                    room = max_width.saturating_sub(cont_w).max(1);
                    row.clear();
                    row_cols = 0;
                }
                row.push(ch);
                row_cols += ch_w;
            }
        }
    }

    if !row.is_empty() || out.is_empty() {
        out.push(format!("{current_prefix}{row}"));
    }
    out
}
