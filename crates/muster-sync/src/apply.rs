//! Apply a pull to SQLite: dedupe by `external_ref`, route new items (first-match rules, Inbox
//! unless `auto_accept`), merge existing ones with the field-ownership rules, and on a full
//! reconcile close linked tasks the provider no longer lists (SPEC §9 "Remote completion,
//! deletion & reassignment away").
//!
//! Everything runs in one batch attributed to `sync:<provider>`, so the writes are audited but
//! never echo back into the outbox (status pushes are only queued for user actors).

use jiff::Timestamp;
use muster_core::{AccountConfig, AuditActor, ExternalRef, TaskStatus};
use muster_store::{
    BatchTx, CategoriesRepo, DEFAULT_WORKSPACE_SLUG, NewTask, ProjectsRepo, Store, StoreError,
    SyncRepo, TagsRepo, TasksRepo, WorkspacesRepo,
};
use serde::Serialize;

use crate::mapping::{initial_status, route};
use crate::merge::{MergeContext, merge};
use crate::provider::RemoteItem;

/// Counts from one applied pull.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ApplyReport {
    pub created: usize,
    pub updated: usize,
    /// Closed because they completed / were cancelled remotely.
    pub closed: usize,
    /// Closed on a full reconcile (removed or reassigned remotely).
    pub removed: usize,
    /// Remote status changes held back by a pending local push (re-pulled next run).
    #[serde(skip)]
    pub deferred: usize,
}

/// Identity of the account whose pull is applied.
#[derive(Debug, Clone, Copy)]
pub struct AccountScope<'a> {
    pub provider: &'a str,
    pub account_id: &'a str,
    pub config: &'a AccountConfig,
}

/// Apply `items`; `full` = the pull was a full listing (enables removal detection).
pub fn apply_pull(
    store: &mut Store,
    scope: AccountScope<'_>,
    items: &[RemoteItem],
    full: bool,
    now: Timestamp,
) -> Result<ApplyReport, StoreError> {
    let actor = AuditActor::Sync {
        provider: scope.provider.to_owned(),
    };
    let (report, _token) = store.batch(actor, now, |batch| {
        let mut report = ApplyReport::default();
        for item in items {
            apply_item(batch, scope, item, now, &mut report)?;
        }
        if full {
            reconcile_missing(batch, scope, items, now, &mut report)?;
        }
        Ok(report)
    })?;
    Ok(report)
}

fn note(description: &str, line: &str) -> String {
    if description.contains(line) {
        description.to_owned()
    } else if description.trim().is_empty() {
        format!("> {line}")
    } else {
        format!("{description}\n\n> {line}")
    }
}

fn apply_item(
    batch: &mut BatchTx<'_>,
    scope: AccountScope<'_>,
    item: &RemoteItem,
    now: Timestamp,
    report: &mut ApplyReport,
) -> Result<(), StoreError> {
    let existing = SyncRepo::find_linked_task(
        batch.tx(),
        scope.provider,
        scope.account_id,
        &item.remote_id,
    )?
    .map(|id| TasksRepo::get(batch.tx(), id))
    .transpose()?
    .flatten();
    if let Some(local) = existing {
        if local.is_deleted() {
            // In Trash: leave it alone (restoring from Trash resumes syncing).
            return Ok(());
        }
        let ctx = MergeContext {
            pending_status_push: SyncRepo::has_pending_status_push(
                batch.tx(),
                &local.id.to_string(),
            )?,
            now,
        };
        let mut merged = merge(&local, item, ctx);
        if merged.deferred_status {
            report.deferred += 1;
        }
        if let Some(ext) = merged.task.external_ref.as_mut()
            && ext.account_id.is_none()
        {
            ext.account_id = Some(scope.account_id.to_owned());
        }
        for label in &merged.add_labels {
            let tag = TagsRepo::get_or_create(batch, label, None)?;
            if !merged.task.tags.contains(&tag.id) {
                merged.task.tags.push(tag.id);
            }
        }
        if merged.task.status == TaskStatus::Cancelled
            && local.status != TaskStatus::Cancelled
            && merged.closed_remotely
        {
            merged.task.description = note(
                &merged.task.description,
                &format!("Cancelled remotely on {}", scope.provider),
            );
        }
        // `synced_at` alone is not a change worth an audited write on every pull, and neither
        // is `remote_mapped` alone (the one-off backfill of refs that predate it, ticket 28
        // P-103 / review R1-5): that one is recorded as unaudited bookkeeping, not counted.
        let mut unchanged = local.clone();
        let mut mapped_only = None;
        if let (Some(a), Some(b)) = (
            unchanged.external_ref.as_mut(),
            merged.task.external_ref.as_ref(),
        ) {
            a.synced_at = b.synced_at;
            a.account_id.clone_from(&b.account_id);
            if a.remote_mapped != b.remote_mapped {
                a.remote_mapped = b.remote_mapped;
                mapped_only = b.remote_mapped.zip(b.remote_status.clone());
            }
        }
        if merged.task == unchanged
            && let Some((mapped, remote_status)) = mapped_only
            && local
                .external_ref
                .as_ref()
                .is_some_and(|e| e.account_id.is_some())
        {
            SyncRepo::record_pushed_remote_state(
                batch.tx(),
                &local.id.to_string(),
                &item.remote_id,
                &remote_status,
                Some(mapped),
            )?;
            return Ok(());
        }
        if merged.task != unchanged
            || local
                .external_ref
                .as_ref()
                .is_some_and(|e| e.account_id.is_none())
        {
            TasksRepo::update(batch, &merged.task)?;
            if merged.closed_remotely {
                report.closed += 1;
            } else {
                report.updated += 1;
            }
        }
        return Ok(());
    }

    // Items listed only because they once were ours (reassigned away, looked up by id) are
    // never imported as new work.
    if !item.assigned_to_me {
        return Ok(());
    }
    let r = route(scope.config, &item.scope);
    let Some(status) = initial_status(&r, item.mapped_status) else {
        return Ok(());
    };
    let workspace =
        match WorkspacesRepo::get_by_slug(batch.tx(), &r.workspace)? {
            Some(ws) => ws,
            None => WorkspacesRepo::get_by_slug(batch.tx(), DEFAULT_WORKSPACE_SLUG)?.ok_or_else(
                || StoreError::NotFound {
                    entity: "workspace",
                    id: r.workspace.clone(),
                },
            )?,
        };
    let mut input = NewTask::new(item.title.clone(), workspace.id);
    input.description.clone_from(&item.body);
    input.status = status;
    if let Some(p) = item.priority {
        input.priority = p;
    }
    input.due_at = item.due_at;
    if let Some(project) = r.project.as_deref() {
        input.project_id = ProjectsRepo::get_by_slug(batch.tx(), workspace.id, project)
            .ok()
            .flatten()
            .map(|p| p.id);
    }
    if let Some(category) = r.category.as_deref() {
        input.category_id = CategoriesRepo::get_by_name(batch.tx(), category)?.map(|c| c.id);
    }
    for label in &item.labels {
        input
            .tags
            .push(TagsRepo::get_or_create(batch, label, None)?.id);
    }
    input.external_ref = Some(ExternalRef {
        provider: scope.provider.to_owned(),
        account_id: Some(scope.account_id.to_owned()),
        id: item.remote_id.clone(),
        url: item.url.clone(),
        synced_at: Some(now),
        remote_status: Some(item.remote_status.clone()),
        remote_mapped: Some(item.mapped_status),
        assigned_to_me: item.assigned_to_me,
    });
    TasksRepo::create(batch, input)?;
    report.created += 1;
    Ok(())
}

fn reconcile_missing(
    batch: &mut BatchTx<'_>,
    scope: AccountScope<'_>,
    items: &[RemoteItem],
    now: Timestamp,
    report: &mut ApplyReport,
) -> Result<(), StoreError> {
    for (id, remote_id) in
        SyncRepo::open_linked_tasks(batch.tx(), scope.provider, scope.account_id)?
    {
        let listed = items.iter().find(|i| i.remote_id == remote_id);
        let reassigned = matches!(listed, Some(i) if !i.assigned_to_me);
        if listed.is_some() && !reassigned {
            continue;
        }
        let Some(mut task) = TasksRepo::get(batch.tx(), id)? else {
            continue;
        };
        if reassigned && task.status == TaskStatus::Waiting {
            task.waiting_on = Some("Reassigned remotely".to_owned());
        } else {
            let line = if reassigned {
                "Reassigned remotely".to_owned()
            } else {
                format!("Removed remotely on {}", scope.provider)
            };
            task.description = note(&task.description, &line);
            task.transition_status(TaskStatus::Cancelled, now)?;
        }
        if let Some(ext) = task.external_ref.as_mut() {
            ext.assigned_to_me = false;
            ext.synced_at = Some(now);
        }
        TasksRepo::update(batch, &task)?;
        report.removed += 1;
    }
    Ok(())
}
