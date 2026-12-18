//! Outbox coalescing (SPEC §9.4): consecutive pending status-change ops for the same task merge
//! into one push before sending; comments and worklogs never coalesce.
//!
//! "Consecutive" is per task: two status ops for task T merge unless a non-status op for T
//! (comment, worklog, time block) sits between them in the account's FIFO queue, because the
//! remote must see that op between the two status values. Ops of other tasks in between do not
//! matter. The surviving op keeps the earliest FIFO position, carries the first op's `from` and
//! the last op's `to`, and takes the newest op's timestamp so the debounce restarts. A run whose
//! net change is a no-op (`todo → done → todo`) is dropped entirely.

use std::collections::HashMap;

use jiff::Timestamp;
use muster_store::{OP_STATUS, OutboxOp};
use serde_json::Value;

/// One surviving status op after coalescing.
#[derive(Debug, Clone, PartialEq)]
pub struct Merge {
    /// Op that stays in the queue.
    pub keep: String,
    /// New payload for `keep`.
    pub payload: Value,
    /// Timestamp of the newest merged op (restarts the debounce).
    pub updated_at: Timestamp,
    /// Ops folded into `keep`.
    pub merged: Vec<String>,
}

/// Coalescing plan for one account's pending queue.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CoalescePlan {
    pub merges: Vec<Merge>,
    /// Runs whose net effect is a no-op: every op id is completed without sending.
    pub noops: Vec<Vec<String>>,
}

impl CoalescePlan {
    /// Nothing to do.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.merges.is_empty() && self.noops.is_empty()
    }
}

/// Build the plan for `queue` (one account's pending ops in FIFO order).
#[must_use]
pub fn plan(queue: &[OutboxOp]) -> CoalescePlan {
    // Open status run per entity: indices into `queue`.
    let mut runs: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut closed: Vec<Vec<usize>> = Vec::new();
    for (i, op) in queue.iter().enumerate() {
        let entity = op.entity_id.as_str();
        if op.operation == OP_STATUS {
            runs.entry(entity).or_default().push(i);
        } else if let Some(run) = runs.remove(entity) {
            // A comment / worklog / other op for the same task ends its status run.
            closed.push(run);
        }
    }
    closed.extend(runs.into_values());
    closed.sort_by_key(|r| r[0]);

    let mut out = CoalescePlan::default();
    for run in closed {
        if run.len() < 2 {
            continue;
        }
        let first = &queue[run[0]];
        let last = &queue[run[run.len() - 1]];
        let first_payload = first.payload();
        let mut payload = last.payload();
        if let Some(from) = first_payload.get("from") {
            payload["from"] = from.clone();
        }
        let ids: Vec<String> = run.iter().map(|&i| queue[i].id.clone()).collect();
        let noop = matches!(
            (payload.get("from"), payload.get("to")),
            (Some(a), Some(b)) if a == b
        );
        if noop {
            out.noops.push(ids);
            continue;
        }
        let updated_at = run
            .iter()
            .map(|&i| queue[i].updated_at)
            .max()
            .unwrap_or(last.updated_at);
        out.merges.push(Merge {
            keep: first.id.clone(),
            payload,
            updated_at,
            merged: ids[1..].to_vec(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_store::OutboxStatus;
    use serde_json::json;

    fn op(id: &str, entity: &str, operation: &str, payload: Value, at: i64) -> OutboxOp {
        let ts = Timestamp::from_second(1_800_000_000 + at).unwrap();
        OutboxOp {
            id: id.to_owned(),
            provider: "fixture".to_owned(),
            account_id: Some("a".to_owned()),
            entity_type: "task".to_owned(),
            entity_id: entity.to_owned(),
            operation: operation.to_owned(),
            payload_json: payload.to_string(),
            status: OutboxStatus::Pending,
            attempts: 0,
            retries: 0,
            next_retry_at: None,
            last_error: None,
            created_at: ts,
            updated_at: ts,
        }
    }

    fn status(id: &str, entity: &str, from: &str, to: &str, at: i64) -> OutboxOp {
        op(
            id,
            entity,
            "status",
            json!({"remote_id": format!("r-{entity}"), "from": from, "to": to}),
            at,
        )
    }

    struct Case {
        name: &'static str,
        queue: Vec<OutboxOp>,
        merges: Vec<(&'static str, &'static str, &'static str, Vec<&'static str>)>,
        noops: Vec<Vec<&'static str>>,
    }

    #[test]
    fn coalescing_table() {
        let cases = vec![
            Case {
                name: "single op untouched",
                queue: vec![status("1", "T", "todo", "done", 0)],
                merges: vec![],
                noops: vec![],
            },
            Case {
                name: "three status ops for one task merge into the first",
                queue: vec![
                    status("1", "T", "todo", "in_progress", 0),
                    status("2", "T", "in_progress", "waiting", 1),
                    status("3", "T", "waiting", "done", 2),
                ],
                merges: vec![("1", "todo", "done", vec!["2", "3"])],
                noops: vec![],
            },
            Case {
                name: "other tasks in between do not break the run",
                queue: vec![
                    status("1", "T", "todo", "in_progress", 0),
                    status("2", "U", "todo", "done", 1),
                    status("3", "T", "in_progress", "done", 2),
                ],
                merges: vec![("1", "todo", "done", vec!["3"])],
                noops: vec![],
            },
            Case {
                name: "a comment for the same task splits the run",
                queue: vec![
                    status("1", "T", "todo", "in_progress", 0),
                    status("2", "T", "in_progress", "waiting", 1),
                    op("c", "T", "comment", json!({"body": "why"}), 2),
                    status("3", "T", "waiting", "done", 3),
                    status("4", "T", "done", "cancelled", 4),
                ],
                merges: vec![
                    ("1", "todo", "waiting", vec!["2"]),
                    ("3", "waiting", "cancelled", vec!["4"]),
                ],
                noops: vec![],
            },
            Case {
                name: "worklogs and comments never coalesce",
                queue: vec![
                    op("w1", "T", "worklog", json!({"seconds": 60}), 0),
                    op("w2", "T", "worklog", json!({"seconds": 60}), 1),
                    op("c1", "T", "comment", json!({"body": "a"}), 2),
                    op("c2", "T", "comment", json!({"body": "a"}), 3),
                ],
                merges: vec![],
                noops: vec![],
            },
            Case {
                name: "net no-op run is dropped",
                queue: vec![
                    status("1", "T", "todo", "done", 0),
                    status("2", "T", "done", "todo", 1),
                ],
                merges: vec![],
                noops: vec![vec!["1", "2"]],
            },
        ];
        for case in cases {
            let p = plan(&case.queue);
            let merges: Vec<_> = p
                .merges
                .iter()
                .map(|m| {
                    (
                        m.keep.clone(),
                        m.payload["from"].as_str().unwrap().to_owned(),
                        m.payload["to"].as_str().unwrap().to_owned(),
                        m.merged.clone(),
                    )
                })
                .collect();
            let want: Vec<_> = case
                .merges
                .iter()
                .map(|(k, f, t, m)| {
                    (
                        (*k).to_owned(),
                        (*f).to_owned(),
                        (*t).to_owned(),
                        m.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
                    )
                })
                .collect();
            assert_eq!(merges, want, "{}", case.name);
            let noops: Vec<Vec<String>> = case
                .noops
                .iter()
                .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
                .collect();
            assert_eq!(p.noops, noops, "{}", case.name);
        }
    }

    #[test]
    fn merged_op_restarts_debounce_from_newest() {
        let q = vec![
            status("1", "T", "todo", "in_progress", 0),
            status("2", "T", "in_progress", "done", 9),
        ];
        let p = plan(&q);
        assert_eq!(p.merges[0].updated_at, q[1].updated_at);
        assert_eq!(p.merges[0].payload["remote_id"], "r-T");
    }
}
