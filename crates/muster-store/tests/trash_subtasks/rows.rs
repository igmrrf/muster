//! All rows of a database as text, to compare them before and after.

use muster_core::TaskId;
use muster_store::Store;
use muster_store::repo::ts_to_sql;
use rusqlite::types::Value;

use super::ago;

/// Gives the task a row in every table that belongs to a task, and links to remote items. Its
/// change date is another one than its creation date, so that a write to it shows.
pub fn fill(store: &Store, id: TaskId) {
    let at = ts_to_sql(ago(70));
    let end = ts_to_sql(ago(69));
    let sql = format!(
        "INSERT INTO tags (id, name) VALUES ('{id}', 'tag-{id}');
         INSERT INTO task_tags VALUES ('{id}', '{id}');
         INSERT INTO task_notes VALUES ('{id}', '{id}', 'a note', '{at}', '{at}');
         INSERT INTO task_attachments VALUES ('{id}', '{id}', 'link', 'a', 'b', '{at}');
         INSERT INTO time_entries (id, task_id, start_at, end_at, source)
             VALUES ('{id}', '{id}', '{at}', '{end}', 'manual');
         INSERT INTO focus_sessions (id, task_id, kind, planned_secs, started_at, ended_at)
             VALUES ('{id}', '{id}', 'work', 60, '{at}', '{end}');
         INSERT INTO calendar_task_blocks VALUES ('{id}', 'google', 'work', 'cal', 'remote-cal',
             'event-{id}', 'etag', '{at}', '{end}', 'block', '{at}');
         INSERT INTO events (id, workspace_id, calendar_id, provider_id, title, start_at, end_at,
                             linked_task_id, updated_at)
             SELECT '{id}', workspace_id, 'cal', 'ev-{id}', 'meeting', '{at}', '{end}', id, '{at}'
             FROM tasks WHERE id = '{id}';
         UPDATE tasks SET updated_at = '{at}', start_at = '{at}', end_at = '{end}',
             external_ref_json = '{{\"provider\":\"github\",\"id\":\"{id}\",\"url\":null,\"synced_at\":null,
                \"remote_status\":\"open\",\"account_id\":\"work\"}}'
             WHERE id = '{id}';"
    );
    store.connection().execute_batch(&sql).unwrap();
}

/// Accounts that take every status and calendar change of a linked task.
pub fn link_accounts(store: &Store) {
    let at = ts_to_sql(ago(80));
    let sql = format!(
        "INSERT INTO sync_accounts (provider, account_id, push_status, updated_at)
             VALUES ('github', 'work', 1, '{at}'), ('google', 'work', 1, '{at}');
         INSERT INTO calendar_bindings
             SELECT id, 'google', 'work', 'cal', 'muster', '{at}' FROM workspaces;"
    );
    store.connection().execute_batch(&sql).unwrap();
}

/// Every row of every table, except the search index, as `table|column=value|...`.
pub fn dump(store: &Store) -> Vec<String> {
    let conn = store.connection();
    let tables = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '%_fts%'";
    let mut tables = conn.prepare(tables).unwrap();
    let tables = tables.query_map([], |r| r.get::<_, String>(0)).unwrap();
    let mut out = Vec::new();
    for table in tables.map(Result::unwrap) {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let mut line = table.clone();
            for (i, column) in columns.iter().enumerate() {
                let value: Value = row.get(i).unwrap();
                line.push_str(&format!("|{column}={value:?}"));
            }
            out.push(line);
        }
    }
    out.sort();
    out
}

/// What is left of `rows` once the tasks in `gone` are removed: nothing that belongs to them,
/// whoever was under them has no parent, and every other row is as it was.
pub fn without(rows: &[String], gone: &[TaskId]) -> Vec<String> {
    let left = rows.iter().filter_map(|row| {
        let mut row = row.clone();
        for id in gone {
            let is = |column: &str| format!("|{column}=Text(\"{id}\")");
            for column in ["parent_id", "linked_task_id"] {
                row = row.replace(&is(column), &format!("|{column}=Null"));
            }
            let own = row.starts_with(&format!("tasks{}", is("id")));
            if own || row.contains(&is("task_id")) || row.contains(&is("depends_on_id")) {
                return None;
            }
        }
        Some(row)
    });
    let mut left: Vec<String> = left.collect();
    left.sort();
    left
}

/// The store has exactly these rows, and its search index fits them.
pub fn assert_rows(store: &Store, want: &[String]) {
    let have = dump(store);
    let extra: Vec<&String> = have.iter().filter(|r| !want.contains(r)).collect();
    let missing: Vec<&String> = want.iter().filter(|r| !have.contains(r)).collect();
    assert!(
        extra.is_empty() && missing.is_empty() && have.len() == want.len(),
        "not expected: {extra:#?}\nmissing: {missing:#?}"
    );
    let index = "INSERT INTO tasks_fts(tasks_fts, rank) VALUES ('integrity-check', 1)";
    store.connection().execute_batch(index).unwrap();
}
