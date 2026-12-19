//! DB-worker handler for `a` on a feed item: one audited batch creating `Read: <title>` tagged
//! `#reading`, with the article link in the description and as the task's external link (so `o`
//! on the task opens it). `u` undoes it like any other capture.

use anyhow::Result;
use jiff::Timestamp;
use muster_core::{AuditActor, Context, ExternalRef, UrgencyConfig};
use muster_store::{DEFAULT_WORKSPACE_SLUG, NewTask, Store, TagsRepo, TasksRepo, WorkspacesRepo};

use crate::db::{DbResponse, load_snapshot, today_local};

/// Tag applied to reading tasks.
pub const READING_TAG: &str = "reading";

/// Request to turn a feed item into a task.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingTaskRequest {
    /// Item title (the task becomes `Read: <title>`).
    pub title: String,
    pub url: String,
    /// Active context (the task lands in that workspace, else the default one).
    pub context: Context,
    pub urgency_config: UrgencyConfig,
}

/// Task title for a feed item.
#[must_use]
pub fn reading_title(item_title: &str) -> String {
    format!("Read: {}", item_title.trim())
}

/// Persist the reading task and return the refreshed snapshot.
pub fn create_reading_task(store: &mut Store, req: ReadingTaskRequest) -> Result<DbResponse> {
    let now = Timestamp::now();
    let title = reading_title(&req.title);
    let (task, undo_token) = store.batch(AuditActor::User, now, |batch| {
        let ws = match req.context {
            Context::Workspace(id) => WorkspacesRepo::get(batch.tx(), id)?,
            Context::All => None,
        };
        let ws = match ws {
            Some(ws) => ws,
            None => WorkspacesRepo::get_by_slug(batch.tx(), DEFAULT_WORKSPACE_SLUG)?.ok_or_else(
                || muster_store::StoreError::NotFound {
                    entity: "workspace",
                    id: DEFAULT_WORKSPACE_SLUG.to_owned(),
                },
            )?,
        };
        let tag = TagsRepo::get_or_create(batch, READING_TAG, None)?;
        let mut input = NewTask::new(title.clone(), ws.id);
        input.description = req.url.clone();
        input.tags = vec![tag.id];
        input.external_ref = Some(ExternalRef {
            provider: "feed".to_owned(),
            account_id: None,
            id: req.url.clone(),
            url: Some(req.url.clone()),
            synced_at: None,
            remote_status: None,
            remote_mapped: None,
            assigned_to_me: false,
        });
        TasksRepo::create(batch, input)
    })?;
    let _ = store.recompute_urgency(now, today_local(), &req.urgency_config);
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary: format!("Added #{} {}", task.display_id.get(), task.title),
        created_task_id: Some(task.id),
        open_detail: false,
    })
}
