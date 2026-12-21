//! Category and project prompts with confirm-to-create (`c`, detail Category / Project rows).
//!
//! An unknown name does not fail with a toast: the prompt turns into a y / n step,
//! "Create category 'X'?", like the quick-add confirm for `^category` / `+project` (§6.1).
//! Confirming creates the row and assigns it in one audited, undoable batch. An existing name
//! (any case) is assigned without asking and never duplicated. Workspaces are never created
//! here: their kind and AI privacy are set in Settings.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use muster_core::quick_add::closest_match;
use muster_core::{ProjectId, Task, TaskId, WorkspaceId};
use ratatui::text::{Line, Span};

use crate::db::{DbRequest, slugify};
use crate::model::{EffectCmd, Model, Overlay, ToastLevel};
use crate::motion::MotionEvent;
use crate::tasks_state::{InlinePromptKind, InlinePromptState};

/// Hint shown on the detail Project row prompt.
pub const SET_PROJECT_HINT: &str = "Project name, blank to clear (use @ws +proj to move)";

impl Model {
    /// Open the detail Project row prompt, prefilled with the task's current project name.
    pub(crate) fn open_set_project_prompt(&mut self, task: &Task) {
        self.overlay = Overlay::InlinePrompt(InlinePromptState {
            kind: InlinePromptKind::SetProject,
            target_ids: vec![task.id],
            input: task
                .project_id
                .map(|pid| self.project_name(pid))
                .unwrap_or_default(),
            hint: SET_PROJECT_HINT.to_owned(),
        });
        self.dirty = true;
    }

    /// Submit `c` / the detail Category row: blank clears, a known name (any case) assigns, an
    /// unknown name opens the confirm-to-create step.
    pub(crate) fn submit_set_category(
        &mut self,
        target_ids: Vec<TaskId>,
        raw: &str,
    ) -> Vec<EffectCmd> {
        let name = raw.trim().trim_start_matches('^').trim();
        let cat_id = if name.is_empty() {
            None
        } else if let Some(c) = self
            .categories
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
        {
            Some(c.id)
        } else {
            let names: Vec<&str> = self.categories.iter().map(|c| c.name.as_str()).collect();
            let suggestion = closest_match(name, &names);
            self.open_confirm(
                InlinePromptKind::ConfirmCreateCategory {
                    name: name.to_owned(),
                    suggestion,
                },
                target_ids,
            );
            return Vec::new();
        };
        let tasks: Vec<Task> = self
            .tasks_for(&target_ids)
            .map(|mut t| {
                t.category_id = cat_id;
                t
            })
            .collect();
        vec![EffectCmd::Db(DbRequest::UpdateTasks {
            tasks,
            summary: "Updated category".to_owned(),
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    /// Submit the detail Project row. A bare name is a project in the task's workspace;
    /// `+proj` works too, and `@ws` moves the task to that workspace first. Blank clears the
    /// project (the workspace stays). An unknown project opens the confirm-to-create step;
    /// an unknown workspace is refused and nothing changes.
    pub(crate) fn submit_set_project(
        &mut self,
        target_ids: Vec<TaskId>,
        raw: &str,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let mut ws_token: Option<&str> = None;
        let mut proj_token: Option<&str> = None;
        let mut bare: Vec<&str> = Vec::new();
        for token in raw.split_whitespace() {
            if let Some(w) = token.strip_prefix('@') {
                ws_token = Some(w);
            } else if let Some(p) = token.strip_prefix('+') {
                proj_token = Some(p);
            } else {
                bare.push(token);
            }
        }
        let name = proj_token
            .map(str::to_owned)
            .or_else(|| (!bare.is_empty()).then(|| bare.join(" ")));
        let ws_id =
            match ws_token {
                None => None,
                Some(slug) => match self.workspaces.iter().find(|w| {
                    w.slug.eq_ignore_ascii_case(slug) || w.name.eq_ignore_ascii_case(slug)
                }) {
                    Some(w) => Some(w.id),
                    None => {
                        return self
                            .refuse(format!("Unknown workspace: @{slug} - nothing changed"), now);
                    }
                },
            };
        let Some(name) = name else {
            let summary = if ws_id.is_some() {
                "Moved task(s)"
            } else {
                "Cleared project"
            };
            return self.assign_project(&target_ids, ws_id, None, summary);
        };
        if slugify(&name).is_empty() {
            return self.refuse(format!("Project name needs a letter or digit: {name}"), now);
        }
        let mut target_ws: Vec<WorkspaceId> = self
            .tasks_for(&target_ids)
            .map(|t| ws_id.unwrap_or(t.workspace_id))
            .collect();
        target_ws.sort_unstable();
        target_ws.dedup();
        let found: Vec<Option<ProjectId>> = target_ws
            .iter()
            .map(|wid| self.find_project(*wid, &name))
            .collect();
        if found.iter().all(Option::is_some) {
            if let [Some(pid)] = found.as_slice() {
                return self.assign_project(&target_ids, ws_id, Some(*pid), "Updated project");
            }
            // Several workspaces, each with its own project of that name.
            let tasks: Vec<Task> = self
                .tasks_for(&target_ids)
                .map(|mut t| {
                    if let Some(wid) = ws_id {
                        t.workspace_id = wid;
                    }
                    t.project_id = self.find_project(t.workspace_id, &name);
                    t
                })
                .collect();
            return self.update_tasks_cmd(tasks, "Updated project");
        }
        let [workspace_id] = target_ws.as_slice() else {
            return self.refuse(
                format!(
                    "Unknown project: +{name} in some of the tasks' workspaces - nothing changed"
                ),
                now,
            );
        };
        let workspace_id = *workspace_id;
        let names: Vec<&str> = self
            .projects
            .iter()
            .filter(|p| p.workspace_id == workspace_id)
            .map(|p| p.name.as_str())
            .collect();
        let suggestion = closest_match(&name, &names);
        self.open_confirm(
            InlinePromptKind::ConfirmCreateProject {
                workspace_id,
                name,
                suggestion,
            },
            target_ids,
        );
        Vec::new()
    }

    /// Keys of the confirm-to-create step: `y` / Enter creates, `s` takes the suggestion,
    /// `n` / Esc cancels (nothing created, tasks unchanged). Other keys are ignored.
    pub(crate) fn handle_confirm_create_key(
        &mut self,
        prompt: InlinePromptState,
        key: KeyEvent,
        now: Instant,
    ) -> Vec<EffectCmd> {
        self.dirty = true;
        match key.code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.confirm_create(prompt),
            KeyCode::Char('s' | 'S') => {
                let target_ids = prompt.target_ids;
                match prompt.kind {
                    InlinePromptKind::ConfirmCreateCategory {
                        suggestion: Some(sug),
                        ..
                    } => self.submit_set_category(target_ids, &sug),
                    InlinePromptKind::ConfirmCreateProject {
                        workspace_id,
                        suggestion: Some(sug),
                        ..
                    } => match self.find_project(workspace_id, &sug) {
                        Some(pid) => self.assign_project(
                            &target_ids,
                            Some(workspace_id),
                            Some(pid),
                            "Updated project",
                        ),
                        None => Vec::new(),
                    },
                    kind => {
                        self.overlay = Overlay::InlinePrompt(InlinePromptState {
                            kind,
                            target_ids,
                            ..prompt
                        });
                        Vec::new()
                    }
                }
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                self.push_toast(ToastLevel::Info, "Cancelled - nothing created", now);
                Vec::new()
            }
            _ => {
                self.overlay = Overlay::InlinePrompt(prompt);
                Vec::new()
            }
        }
    }

    /// Create the confirmed entity and assign it (one audited batch, undoable with `u`).
    pub(crate) fn confirm_create(&mut self, prompt: InlinePromptState) -> Vec<EffectCmd> {
        let urgency_config = self.config.config.urgency.clone();
        let req = match prompt.kind {
            InlinePromptKind::ConfirmCreateCategory { name, .. } => {
                DbRequest::CreateCategoryAndAssign {
                    task_ids: prompt.target_ids,
                    name,
                    urgency_config,
                }
            }
            InlinePromptKind::ConfirmCreateProject {
                workspace_id, name, ..
            } => DbRequest::CreateProjectAndAssign {
                task_ids: prompt.target_ids,
                workspace_id,
                name,
                urgency_config,
                scope: None,
            },
            _ => return Vec::new(),
        };
        vec![EffectCmd::Db(req)]
    }

    fn open_confirm(&mut self, kind: InlinePromptKind, target_ids: Vec<TaskId>) {
        self.overlay = Overlay::InlinePrompt(InlinePromptState {
            kind,
            target_ids,
            input: String::new(),
            hint: String::new(),
        });
        self.dirty = true;
    }

    fn refuse(&mut self, warning: String, now: Instant) -> Vec<EffectCmd> {
        self.push_toast(ToastLevel::Warn, warning, now);
        vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
    }

    fn find_project(&self, workspace_id: WorkspaceId, name: &str) -> Option<ProjectId> {
        self.projects
            .iter()
            .find(|p| {
                p.workspace_id == workspace_id
                    && (p.name.eq_ignore_ascii_case(name) || p.slug.eq_ignore_ascii_case(name))
            })
            .map(|p| p.id)
    }

    fn tasks_for<'a>(&'a self, ids: &'a [TaskId]) -> impl Iterator<Item = Task> + 'a {
        ids.iter().filter_map(|id| self.task_by_id(*id).cloned())
    }

    fn assign_project(
        &self,
        target_ids: &[TaskId],
        ws_id: Option<WorkspaceId>,
        project_id: Option<ProjectId>,
        summary: &str,
    ) -> Vec<EffectCmd> {
        let tasks: Vec<Task> = self
            .tasks_for(target_ids)
            .map(|mut t| {
                if let Some(wid) = ws_id {
                    t.workspace_id = wid;
                }
                t.project_id = project_id;
                t
            })
            .collect();
        self.update_tasks_cmd(tasks, summary)
    }

    fn update_tasks_cmd(&self, tasks: Vec<Task>, summary: &str) -> Vec<EffectCmd> {
        vec![EffectCmd::Db(DbRequest::UpdateTasks {
            tasks,
            summary: summary.to_owned(),
            urgency_config: self.config.config.urgency.clone(),
        })]
    }
}

/// Body lines of a confirm-to-create prompt (`None` for other prompt kinds).
#[must_use]
pub fn confirm_lines(model: &Model, kind: &InlinePromptKind) -> Option<Vec<Line<'static>>> {
    let (question, suggestion) = match kind {
        InlinePromptKind::ConfirmCreateCategory { name, suggestion } => (
            format!("Create category '{name}'?"),
            suggestion.as_ref().map(|s| format!("^{s}")),
        ),
        InlinePromptKind::ConfirmCreateProject {
            workspace_id,
            name,
            suggestion,
        } => (
            format!(
                "Create project '{name}' in @{}?",
                model.workspace_slug(*workspace_id)
            ),
            suggestion.as_ref().map(|s| format!("+{s}")),
        ),
        _ => return None,
    };
    let keys = match suggestion {
        Some(s) => format!("[y/Enter] create  [s] use {s}  [n/Esc] cancel"),
        None => "[y/Enter] create  [n/Esc] cancel".to_owned(),
    };
    Some(vec![
        Line::from(Span::styled(question, model.theme.warn_style())),
        Line::from(""),
        Line::from(Span::styled(keys, model.theme.muted_style())),
    ])
}
