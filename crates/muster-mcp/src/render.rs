//! JSON shapes shared by tools and resources. Only exposed workspaces are ever named.

use std::collections::HashMap;

use muster_core::{Category, CategoryId, Event, Project, ProjectId, Tag, TagId, Task};
use muster_store::{CategoriesRepo, ProjectsRepo, TagsRepo};
use serde_json::{Value, json};

use crate::tools::{Clock, Ctx, ToolError};
use crate::visibility::Visibility;

/// Names needed to render tasks. Projects of hidden workspaces are left out.
pub(crate) struct Lookups {
    pub projects: HashMap<ProjectId, Project>,
    pub categories: HashMap<CategoryId, Category>,
    pub tags: HashMap<TagId, Tag>,
}

impl Lookups {
    pub(crate) fn load(ctx: &Ctx<'_>) -> Result<Self, ToolError> {
        let conn = ctx.conn();
        Ok(Self {
            projects: ProjectsRepo::list_all(conn, true)?
                .into_iter()
                .filter(|p| ctx.vis.allows(p.workspace_id))
                .map(|p| (p.id, p))
                .collect(),
            categories: CategoriesRepo::list(conn)?
                .into_iter()
                .map(|c| (c.id, c))
                .collect(),
            tags: TagsRepo::list(conn)?
                .into_iter()
                .map(|t| (t.id, t))
                .collect(),
        })
    }
}

/// One task. The caller has already checked that its workspace is exposed.
pub(crate) fn task(task: &Task, lk: &Lookups, vis: &Visibility, clock: &Clock) -> Value {
    let mut tags: Vec<&str> = task
        .tags
        .iter()
        .filter_map(|id| lk.tags.get(id).map(|t| t.name.as_str()))
        .collect();
    tags.sort_unstable();
    json!({
        "id": task.display_id.get(),
        "ulid": task.id.to_string(),
        "title": task.title,
        "description": task.description,
        "status": task.status.as_str(),
        "priority": task.priority.level(),
        "workspace": vis.slug_of(task.workspace_id),
        "project": task.project_id.and_then(|id| lk.projects.get(&id)).map(|p| p.name.clone()),
        "category": task.category_id.and_then(|id| lk.categories.get(&id)).map(|c| c.name.clone()),
        "tags": tags,
        "due_at": task.due_at.map(|t| t.to_string()),
        "due_has_time": task.due_has_time,
        "scheduled_for": task.scheduled_for.map(|d| d.to_string()),
        "start_at": task.start_at.map(|t| t.to_string()),
        "end_at": task.end_at.map(|t| t.to_string()),
        "estimate_min": task.estimate_min,
        "waiting_on": task.waiting_on,
        "recurring": task.series_id.is_some(),
        "urgency": (task.urgency * 100.0).round() / 100.0,
        "overdue": task.is_overdue_at(clock.now, clock.today, &clock.tz),
        "completed_at": task.completed_at.map(|t| t.to_string()),
        "external": task.external_ref.as_ref().map(|e| json!({
            "provider": e.provider,
            "id": e.id,
            "url": e.url,
            "remote_status": e.remote_status,
        })),
    })
}

/// A list of tasks.
pub(crate) fn tasks<'a>(
    items: impl IntoIterator<Item = &'a Task>,
    lk: &Lookups,
    vis: &Visibility,
    clock: &Clock,
) -> Value {
    Value::Array(items.into_iter().map(|t| task(t, lk, vis, clock)).collect())
}

/// One calendar event. The caller has already checked that its workspace is exposed.
pub(crate) fn event(e: &Event, vis: &Visibility) -> Value {
    json!({
        "title": e.title,
        "workspace": vis.slug_of(e.workspace_id),
        "start": e.start.to_string(),
        "end": e.end.to_string(),
        "all_day": e.all_day,
        "location": e.location,
    })
}
