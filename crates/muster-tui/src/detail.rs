//! Editable Task Detail pane state with `tui-textarea-2` description editor,
//! subtasks, dependency links, urgency breakdown, and activity/audit timeline (§6.2).

use muster_core::{Task, TaskId};
use muster_store::AuditLogRecord;
use tui_textarea::{TextArea, WrapMode};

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

/// The description editor for `text`. Long lines soft-wrap at word boundaries (P-131): the
/// widget's default (`WrapMode::None`) scrolled one long line sideways instead. Wrapping is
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
