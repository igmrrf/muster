//! Behaviour of the MCP server at its protocol seam: JSON-RPC lines in, response lines and
//! database effects out. No process, no network: an in-memory store and a fixed clock.

use std::cell::Cell;
use std::io::Cursor;
use std::rc::Rc;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_core::config::McpConfig;
use muster_core::{AuditActor, Project, ProjectId, TaskStatus, Workspace, WorkspaceKind};
use muster_mcp::{Clock, MAX_LINE_BYTES, Server, Settings};
use muster_store::{
    FocusKind, FocusRepo, NewTask, ProjectsRepo, Store, TasksRepo, TimeEntriesRepo, UndoToken,
    WorkspacesRepo,
};
use serde_json::{Value, json};

const NOW: &str = "2026-12-17T10:00:00Z";

/// Words that occur only in the hidden company workspace, its child, their tasks and events.
const HIDDEN_MARKERS: &[&str] = &[
    "northwind",
    "Northwind",
    "zebracorn",
    "Zebracorn",
    "atlas",
    "merger",
    "gateway",
];

const READ_TOOLS: &[&str] = &[
    "list_tasks",
    "get_task",
    "get_today",
    "get_calendar",
    "search",
    "get_summary",
    "list_workspaces",
    "propose_plan",
];
const WRITE_TOOLS: &[&str] = &[
    "create_task",
    "update_task",
    "complete_task",
    "start_timer",
    "stop_timer",
    "log_time",
];

fn now() -> Timestamp {
    NOW.parse().unwrap()
}

/// What a `tools/call` came back as.
#[derive(Debug, Clone, PartialEq)]
enum Called {
    /// `isError: false`; the text content parsed as JSON.
    Ok(Value),
    /// `isError: true`; the message.
    Failed(String),
    /// A JSON-RPC error.
    Rpc(i64, String),
}

impl Called {
    fn ok(self) -> Value {
        match self {
            Self::Ok(v) => v,
            other => panic!("expected a result, got {other:?}"),
        }
    }

    fn failed(self) -> String {
        match self {
            Self::Failed(m) => m,
            other => panic!("expected isError, got {other:?}"),
        }
    }

    fn rpc_code(&self) -> i64 {
        match self {
            Self::Rpc(code, _) => *code,
            other => panic!("expected a protocol error, got {other:?}"),
        }
    }
}

struct Harness {
    server: Server,
    next_id: i64,
    changes: Rc<Cell<usize>>,
    /// Display ids of the seeded tasks.
    fern: u64,
    hidden_task: u64,
    hidden_child_task: u64,
}

impl Harness {
    /// Personal (exposed by default) plus a company workspace with a child (both hidden by
    /// default), each with tasks and an event, and one feed item.
    fn new(mcp: McpConfig) -> Self {
        let mut store = Store::open_in_memory().unwrap();
        let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap();
        let company = Workspace::new(
            "Northwind",
            "northwind",
            WorkspaceKind::Company,
            None,
            now(),
        )
        .unwrap();
        let child = Workspace::new(
            "Northwind API",
            "northwind/api",
            WorkspaceKind::Product,
            Some(company.id),
            now(),
        )
        .unwrap();
        let project = |name: &str, ws: &Workspace| Project {
            id: ProjectId::new(),
            workspace_id: ws.id,
            name: name.to_owned(),
            slug: name.to_owned(),
            description: String::new(),
            color: None,
            icon: None,
            archived: false,
            position: 1024.0,
            created_at: now(),
            updated_at: now(),
        };
        let ((fern, hidden_task, hidden_child_task), _) = store
            .batch(AuditActor::User, now(), |batch| {
                WorkspacesRepo::create(batch, &company)?;
                WorkspacesRepo::create(batch, &child)?;
                ProjectsRepo::create(batch, &project("garden", &personal))?;
                ProjectsRepo::create(batch, &project("atlas", &company))?;
                let mut fern = NewTask::new("Water the ferns", personal.id);
                fern.status = TaskStatus::Todo;
                fern.estimate_min = Some(30);
                fern.due_at = Some("2026-12-17T17:00:00Z".parse().unwrap());
                let fern = TasksRepo::create(batch, fern)?;
                let mut second = NewTask::new("Order fern fertiliser", personal.id);
                second.status = TaskStatus::Todo;
                TasksRepo::create(batch, second)?;
                let mut hidden = NewTask::new("Draft zebracorn merger memo", company.id);
                hidden.status = TaskStatus::Todo;
                hidden.due_at = Some("2026-12-17T17:00:00Z".parse().unwrap());
                let hidden = TasksRepo::create(batch, hidden)?;
                let mut hidden_child = NewTask::new("Rotate zebracorn gateway keys", child.id);
                hidden_child.status = TaskStatus::Todo;
                let hidden_child = TasksRepo::create(batch, hidden_child)?;
                Ok((
                    fern.display_id.get(),
                    hidden.display_id.get(),
                    hidden_child.display_id.get(),
                ))
            })
            .unwrap();
        let conn = store.connection();
        for (id, ws, title, start, end) in [
            (
                "01JEVENT000000000000000001",
                &personal,
                "Dentist checkup",
                "2026-12-17T15:00:00.000000000Z",
                "2026-12-17T16:00:00.000000000Z",
            ),
            (
                "01JEVENT000000000000000002",
                &company,
                "Zebracorn board sync",
                "2026-12-17T11:00:00.000000000Z",
                "2026-12-17T12:00:00.000000000Z",
            ),
        ] {
            conn.execute(
                "INSERT INTO events (id, workspace_id, calendar_id, provider_id, title, start_at,
                                     end_at, updated_at)
                 VALUES (?1, ?2, 'local', ?1, ?3, ?4, ?5, '2026-12-16T10:00:00.000000000Z');",
                rusqlite::params![id, ws.id.to_string(), title, start, end],
            )
            .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO feed_sources (id, name, kind, url) VALUES
                ('01JSRC00000000000000000001', 'Example feed', 'rss', 'https://example.invalid/feed');
             INSERT INTO feed_items (id, source_id, canonical_url, title, fetched_at, summary)
             VALUES ('01JFEED0000000000000000001', '01JSRC00000000000000000001',
                     'https://example.invalid/a', 'Ferns in low light',
                     '2026-12-16T09:00:00.000000000Z', 'Care notes');",
        )
        .unwrap();

        let changes = Rc::new(Cell::new(0));
        let counter = Rc::clone(&changes);
        let settings = Settings {
            mcp,
            ..Settings::default()
        };
        let server = Server::new(store, settings)
            .with_clock(|| Clock::at(now(), TimeZone::UTC))
            .on_change(move || counter.set(counter.get() + 1));
        Self {
            server,
            next_id: 0,
            changes,
            fern,
            hidden_task,
            hidden_child_task,
        }
    }

    fn read_only() -> Self {
        Self::new(McpConfig::default())
    }

    fn read_write() -> Self {
        Self::new(McpConfig {
            read_only: false,
            ..McpConfig::default()
        })
    }

    fn with_lists(allowed: &[&str], excluded: &[&str]) -> Self {
        Self::new(McpConfig {
            read_only: false,
            allowed_workspaces: allowed.iter().map(|s| (*s).to_owned()).collect(),
            excluded_workspaces: excluded.iter().map(|s| (*s).to_owned()).collect(),
        })
    }

    /// Send one line; the raw answer line, if any.
    fn line(&mut self, line: &str) -> Option<String> {
        let reply = self.server.handle_line(line);
        if let Some(text) = &reply {
            assert!(!text.contains('\n'), "an answer is exactly one line");
        }
        reply
    }

    /// Send a request and return the whole response object.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let reply = self.line(&line.to_string()).expect("a request is answered");
        let value: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], id, "the response echoes the request id");
        value
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Called {
        let response = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        if let Some(error) = response.get("error") {
            return Called::Rpc(
                error["code"].as_i64().unwrap(),
                error["message"].as_str().unwrap().to_owned(),
            );
        }
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        assert_eq!(result["content"][0]["type"], "text");
        if result["isError"] == true {
            Called::Failed(text)
        } else {
            Called::Ok(serde_json::from_str(&text).expect("tool output is JSON"))
        }
    }

    fn resource(&mut self, uri: &str) -> Value {
        let response = self.request("resources/read", json!({ "uri": uri }));
        let content = &response["result"]["contents"][0];
        assert_eq!(content["uri"], uri);
        serde_json::from_str(content["text"].as_str().unwrap()).unwrap()
    }

    fn tool_names(&mut self) -> Vec<String> {
        self.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.server
            .store()
            .connection()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    /// Row counts of everything a write tool could touch.
    fn row_counts(&self) -> (i64, i64, i64, i64) {
        (
            self.count("SELECT count(*) FROM tasks"),
            self.count("SELECT count(*) FROM time_entries"),
            self.count("SELECT count(*) FROM audit_log"),
            self.count("SELECT count(*) FROM tags"),
        )
    }

    /// Rows this connection has inserted, updated or deleted so far.
    fn total_changes(&self) -> u64 {
        self.server.store().connection().total_changes()
    }

    fn workspace_id(&self, slug: &str) -> muster_core::WorkspaceId {
        WorkspacesRepo::get_by_slug(self.server.store().connection(), slug)
            .unwrap()
            .unwrap()
            .id
    }

    fn task_id(&self, number: u64) -> muster_core::TaskId {
        TasksRepo::get_by_display_id(
            self.server.store().connection(),
            muster_core::DisplayId::new(number).unwrap(),
        )
        .unwrap()
        .unwrap()
        .id
    }

    /// Run SQL as another process would (sync, the TUI, ...).
    fn sql(&self, sql: &str, params: impl rusqlite::Params) {
        self.server
            .store()
            .connection()
            .execute(sql, params)
            .unwrap();
    }

    fn add_task(&mut self, slug: &str, title: &str) -> u64 {
        let ws = self.workspace_id(slug);
        self.server
            .store_mut()
            .batch(AuditActor::User, now(), |batch| {
                let mut input = NewTask::new(title, ws);
                input.status = TaskStatus::Todo;
                TasksRepo::create(batch, input)
            })
            .unwrap()
            .0
            .display_id
            .get()
    }

    /// An event of today, in the local calendar.
    fn add_event(&self, slug: &str, title: &str, start: &str, end: &str) {
        self.sql(
            "INSERT INTO events (id, workspace_id, calendar_id, provider_id, title, start_at,
                                 end_at, updated_at)
             VALUES (?1, ?2, 'local', ?1, ?3, ?4, ?5, '2026-12-16T10:00:00.000000000Z');",
            rusqlite::params![
                muster_core::EventId::new().to_string(),
                self.workspace_id(slug).to_string(),
                title,
                format!("2026-12-17T{start}:00.000000000Z"),
                format!("2026-12-17T{end}:00.000000000Z"),
            ],
        );
    }

    /// One account's mirror of a calendar that several accounts subscribe to, with its copy of
    /// the shared event (18:00-19:30 today). Among copies the smallest `calendar` id wins.
    fn mirror_shared_event(&self, slug: &str, calendar: &str) {
        let ws = self.workspace_id(slug).to_string();
        self.sql(
            "INSERT INTO calendars (id, workspace_id, provider, external_id, name, updated_at,
                                    account_id)
             VALUES (?1, ?2, 'google', 'shared-calendar', 'Shared',
                     '2026-12-16T10:00:00.000000000Z', ?1);",
            rusqlite::params![calendar, ws],
        );
        self.sql(
            "INSERT INTO events (id, workspace_id, calendar_id, provider_id, title, start_at,
                                 end_at, updated_at)
             VALUES (?1, ?2, ?3, 'shared-event', 'Orchard picnic',
                     '2026-12-17T18:00:00.000000000Z', '2026-12-17T19:30:00.000000000Z',
                     '2026-12-16T10:00:00.000000000Z');",
            rusqlite::params![muster_core::EventId::new().to_string(), ws, calendar],
        );
    }

    /// The answer of every read that shows or uses events.
    fn event_answers(&mut self) -> Vec<(&'static str, Value)> {
        let mut out = vec![("muster://today", self.resource("muster://today"))];
        for (tool, args) in [
            ("get_calendar", json!({})),
            ("get_today", json!({})),
            ("search", json!({ "query": "orchard" })),
            ("get_summary", json!({})),
            ("propose_plan", json!({})),
        ] {
            out.push((tool, self.call(tool, args).ok()));
        }
        out
    }

    fn exposed_slugs(&mut self) -> Vec<String> {
        self.call("list_workspaces", json!({})).ok()["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["slug"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn assert_no_hidden(what: &str, text: &str) {
    for marker in HIDDEN_MARKERS {
        assert!(!text.contains(marker), "{what} leaks `{marker}`: {text}");
    }
}

// ---------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------

#[test]
fn initialize_negotiates_the_version_and_declares_tools_and_resources() {
    let mut h = Harness::read_only();
    let r = h.request(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }),
    );
    let result = &r["result"];
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["serverInfo"]["name"], "muster");
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["capabilities"]["resources"].is_object());
    assert!(result["capabilities"].get("prompts").is_none());
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("read-only")
    );

    // An unknown revision is answered with the newest one the server speaks.
    let r = h.request("initialize", json!({ "protocolVersion": "1999-01-01" }));
    assert_eq!(
        r["result"]["protocolVersion"],
        muster_mcp::PROTOCOL_VERSIONS[0]
    );

    assert_eq!(h.request("ping", json!({}))["result"], json!({}));
}

#[test]
fn notifications_and_stray_responses_get_no_answer() {
    let mut h = Harness::read_only();
    for line in [
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
        r#"{"jsonrpc":"2.0","method":"no/such/notification"}"#,
        r#"{"jsonrpc":"2.0","id":7,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-1,"message":"x"}}"#,
        "",
        "   ",
    ] {
        assert_eq!(h.line(line), None, "{line}");
    }
}

#[test]
fn malformed_input_gets_the_json_rpc_error_code_and_the_server_keeps_serving() {
    let mut h = Harness::read_write();
    let code = |h: &mut Harness, line: &str| -> (i64, Value) {
        let reply: Value = serde_json::from_str(&h.line(line).expect(line)).unwrap();
        (
            reply["error"]["code"].as_i64().expect(line),
            reply["id"].clone(),
        )
    };
    // Not JSON.
    assert_eq!(code(&mut h, "{not json"), (-32700, Value::Null));
    assert_eq!(code(&mut h, "\u{1}garbage"), (-32700, Value::Null));
    // JSON, but not a request.
    assert_eq!(code(&mut h, "42"), (-32600, Value::Null));
    assert_eq!(code(&mut h, r#""ping""#), (-32600, Value::Null));
    assert_eq!(code(&mut h, r#"{"foo":1}"#), (-32600, Value::Null));
    assert_eq!(
        code(&mut h, r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#),
        (-32600, json!(1))
    );
    assert_eq!(
        code(&mut h, r#"{"jsonrpc":"2.0","id":1,"method":7}"#),
        (-32600, json!(1))
    );
    assert_eq!(
        code(&mut h, r#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#),
        (-32600, Value::Null)
    );
    assert_eq!(
        code(&mut h, r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#),
        (-32600, Value::Null)
    );
    // A batch.
    assert_eq!(
        code(&mut h, r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#),
        (-32600, Value::Null)
    );
    // Unknown method.
    assert_eq!(
        code(
            &mut h,
            r#"{"jsonrpc":"2.0","id":"a","method":"prompts/list"}"#
        ),
        (-32601, json!("a"))
    );
    assert_eq!(
        code(
            &mut h,
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/subscribe","params":{"uri":"muster://today"}}"#
        ),
        (-32601, json!(2))
    );
    // Bad params.
    assert_eq!(
        code(
            &mut h,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":[1]}"#
        ),
        (-32602, json!(3))
    );
    assert_eq!(
        code(
            &mut h,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{}}"#
        ),
        (-32602, json!(4))
    );
    assert_eq!(
        code(
            &mut h,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_task","arguments":"7"}}"#
        ),
        (-32602, json!(5))
    );
    assert_eq!(
        code(
            &mut h,
            r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":5}}"#
        ),
        (-32602, json!(6))
    );
    // Unknown tool, unknown resource.
    assert_eq!(h.call("no_such_tool", json!({})).rpc_code(), -32602);
    let r = h.request("resources/read", json!({ "uri": "muster://notes/today" }));
    assert_eq!(r["error"]["code"], -32002);
    // Wrong argument types, missing and unknown arguments.
    for (tool, args) in [
        ("get_task", json!({})),
        ("get_task", json!({ "id": true })),
        ("get_task", json!({ "id": -3 })),
        ("get_task", json!({ "id": 1, "extra": 1 })),
        ("list_tasks", json!({ "query": 5 })),
        ("list_tasks", json!({ "limit": 0 })),
        ("list_tasks", json!({ "limit": 100_000 })),
        ("list_tasks", json!({ "sort": "random" })),
        ("search", json!({})),
        ("search", json!({ "query": "x", "kinds": ["note"] })),
        ("search", json!({ "query": "x", "kinds": "task" })),
        ("get_calendar", json!({ "days": 400 })),
        ("get_summary", json!({ "period": "yearly" })),
        ("propose_plan", json!({ "week": "yes" })),
        ("create_task", json!({ "text": 5 })),
        ("log_time", json!({ "id": 1 })),
        ("log_time", json!({ "id": 1, "minutes": 0 })),
        ("log_time", json!({ "id": 1, "minutes": 1.5 })),
        ("update_task", json!({ "id": 1, "priority": 9 })),
        ("update_task", json!({ "id": 1, "tags": "a" })),
        ("update_task", json!({ "id": 1, "due": 5 })),
        ("stop_timer", json!({ "id": 1 })),
    ] {
        let before = h.row_counts();
        assert_eq!(
            h.call(tool, args.clone()).rpc_code(),
            -32602,
            "{tool} {args}"
        );
        assert_eq!(h.row_counts(), before, "{tool} {args} wrote something");
    }
    // Well-formed calls that cannot be carried out are tool errors, not protocol errors.
    assert!(
        h.call("list_tasks", json!({ "query": "due:<=nonsense" }))
            .failed()
            .contains("invalid query")
    );
    assert!(
        h.call("get_calendar", json!({ "from": "someday" }))
            .failed()
            .contains("invalid date")
    );
    assert!(
        h.call("propose_plan", json!({ "day": "2020-01-01" }))
            .failed()
            .contains("in the past")
    );
    assert!(
        h.call("create_task", json!({ "text": "   " }))
            .failed()
            .contains("invalid task")
    );
    // Still serving.
    assert_eq!(h.request("ping", json!({}))["result"], json!({}));
    assert_eq!(h.changes.get(), 0);
}

#[test]
fn serve_answers_line_by_line_survives_an_oversized_line_and_stops_at_end_of_input() {
    let mut h = Harness::read_only();
    let mut input = Vec::new();
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
    input.push(b'\n');
    // Several megabytes without a newline, then a valid request.
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"method":"ping","params":{"pad":""#);
    input.resize(input.len() + 3 * MAX_LINE_BYTES, b'a');
    input.extend_from_slice(b"\"}}\n");
    input.extend_from_slice(b"\xff\xfe not utf-8\n");
    input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\r\n");
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#);
    input.push(b'\n');
    // The last line has no terminator.
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":4,"method":"ping"}"#);

    let mut output = Vec::new();
    h.server.serve(Cursor::new(input), &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.ends_with('\n'));
    let replies: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("every output line is one JSON message"))
        .collect();
    assert_eq!(replies.len(), 5);
    assert_eq!(
        replies[0],
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} })
    );
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[1]["id"], Value::Null);
    assert_eq!(replies[2]["error"]["code"], -32700);
    assert_eq!(replies[3]["id"], 3);
    assert_eq!(replies[3]["result"]["tools"].as_array().unwrap().len(), 8);
    assert_eq!(
        replies[4],
        json!({ "jsonrpc": "2.0", "id": 4, "result": {} })
    );
}

#[test]
fn resources_are_listed_and_readable() {
    let mut h = Harness::read_only();
    let listed = h.request("resources/list", json!({}));
    let uris: Vec<&str> = listed["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        [
            "muster://today",
            "muster://focus/current",
            "muster://workspaces"
        ]
    );
    let today = h.resource("muster://today");
    assert_eq!(today["date"], "2026-12-17");
    assert_eq!(today["due_today"][0]["title"], "Water the ferns");
    assert_eq!(today["events"][0]["title"], "Dentist checkup");
    assert_eq!(h.resource("muster://focus/current")["active"], false);
    assert_eq!(
        h.resource("muster://workspaces")["workspaces"][0]["slug"],
        "personal"
    );
}

#[test]
fn list_tasks_sorts_limits_and_leaves_out_closed_and_snoozed_tasks() {
    let mut h = Harness::read_write();
    for text in [
        "Later !4 due:2026-12-30",
        "Sooner !1 due:2026-12-18",
        "Snoozed defer:2026-12-25",
    ] {
        h.call("create_task", json!({ "text": text })).ok();
    }
    let finished = h.call("create_task", json!({ "text": "Finished" })).ok()["task"]["id"].clone();
    h.call("complete_task", json!({ "id": finished })).ok();
    let titles = |h: &mut Harness, args: Value| -> Vec<String> {
        h.call("list_tasks", args).ok()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap().to_owned())
            .collect()
    };
    // Undated tasks come last.
    assert_eq!(
        titles(&mut h, json!({ "sort": "due" })),
        [
            "Water the ferns",
            "Sooner",
            "Later",
            "Order fern fertiliser"
        ]
    );
    assert_eq!(
        titles(&mut h, json!({ "sort": "priority" }))[..2],
        ["Later", "Sooner"]
    );
    assert_eq!(
        titles(
            &mut h,
            json!({ "query": "status:done", "sort": "completed" })
        ),
        ["Finished"]
    );
    let page = h
        .call("list_tasks", json!({ "sort": "position", "limit": 2 }))
        .ok();
    assert_eq!(page["count"], 2);
    assert_eq!(page["total"], 4);
    assert_eq!(page["truncated"], true);
}

// ---------------------------------------------------------------------------
// Read-only mode
// ---------------------------------------------------------------------------

#[test]
fn read_only_lists_only_read_tools_and_refuses_every_write_tool_without_writing() {
    let mut h = Harness::read_only();
    assert_eq!(h.tool_names(), READ_TOOLS);
    let before = (h.row_counts(), h.total_changes());
    let fern = h.fern;
    for (tool, args) in [
        ("create_task", json!({ "text": "Sneak in a task" })),
        ("update_task", json!({ "id": fern, "title": "Changed" })),
        ("complete_task", json!({ "id": fern })),
        ("start_timer", json!({ "id": fern })),
        ("stop_timer", json!({})),
        ("log_time", json!({ "id": fern, "minutes": 5 })),
    ] {
        let called = h.call(tool, args);
        // Exactly what a misspelt tool name gets.
        assert_eq!(called, Called::Rpc(-32602, format!("unknown tool: {tool}")));
    }
    assert_eq!((h.row_counts(), h.total_changes()), before);
    assert_eq!(h.changes.get(), 0);
}

#[test]
fn read_tools_never_write_in_either_mode() {
    for mut h in [Harness::read_only(), Harness::read_write()] {
        let before = (h.row_counts(), h.total_changes());
        let fern = h.fern;
        for (tool, args) in [
            ("list_tasks", json!({ "query": "fern", "sort": "due" })),
            ("get_task", json!({ "id": fern })),
            ("get_today", json!({})),
            ("get_calendar", json!({ "days": 7 })),
            ("search", json!({ "query": "fern" })),
            ("get_summary", json!({ "period": "weekly" })),
            ("list_workspaces", json!({})),
            ("propose_plan", json!({ "week": true })),
        ] {
            h.call(tool, args).ok();
        }
        for uri in [
            "muster://today",
            "muster://focus/current",
            "muster://workspaces",
        ] {
            h.resource(uri);
        }
        assert_eq!((h.row_counts(), h.total_changes()), before);
        assert_eq!(h.changes.get(), 0, "a read never announces a change");
    }
}

#[test]
fn propose_plan_returns_blocks_for_visible_tasks_and_writes_nothing() {
    let mut h = Harness::read_only();
    let before = h.total_changes();
    let plan = h.call("propose_plan", json!({})).ok();
    assert_eq!(plan["mode"], "day");
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["nothing_to_plan"], false);
    let blocks = plan["blocks"].as_array().unwrap();
    assert!(!blocks.is_empty(), "{plan}");
    assert!(blocks.iter().all(|b| b["workspace"] == "personal"));
    assert!(blocks.iter().any(|b| b["title"] == "Water the ferns"));
    assert_eq!(h.total_changes(), before);
    // The tasks got no time block.
    assert_eq!(
        h.count("SELECT count(*) FROM tasks WHERE start_at IS NOT NULL"),
        0
    );
}

// ---------------------------------------------------------------------------
// Write tools
// ---------------------------------------------------------------------------

#[test]
fn write_tools_change_the_database_and_every_audit_row_has_actor_mcp() {
    let mut h = Harness::read_write();
    let mut expected = READ_TOOLS.to_vec();
    expected.extend_from_slice(WRITE_TOOLS);
    assert_eq!(h.tool_names(), expected);
    let audit_before = h.count("SELECT count(*) FROM audit_log");
    let mut mutations = 0;
    let mut audited = |h: &Harness, tool: &str| {
        mutations += 1;
        assert_eq!(h.changes.get(), mutations, "{tool} announces one change");
        let foreign = h.count(&format!(
            "SELECT count(*) FROM audit_log WHERE actor <> 'mcp' AND rowid > {audit_before}"
        ));
        assert_eq!(foreign, 0, "{tool} wrote an audit row with another actor");
    };

    // create_task: the quick-add grammar is parsed (workspace, project, tag, priority, date).
    let created = h
        .call(
            "create_task",
            json!({ "text": "Buy seed trays @personal +garden #spring !3 due:2026-12-20 ~45m" }),
        )
        .ok();
    let task = &created["task"];
    assert_eq!(task["title"], "Buy seed trays");
    assert_eq!(task["workspace"], "personal");
    assert_eq!(task["project"], "garden");
    assert_eq!(task["tags"], json!(["spring"]));
    assert_eq!(task["priority"], 3);
    assert_eq!(task["estimate_min"], 45);
    assert_eq!(task["due_has_time"], false);
    assert!(task["due_at"].as_str().unwrap().starts_with("2026-12-20"));
    let id = task["id"].as_u64().unwrap();
    assert_eq!(
        h.count("SELECT count(*) FROM tasks WHERE title = 'Buy seed trays'"),
        1
    );
    assert_eq!(
        h.count("SELECT count(*) FROM tags WHERE name = 'spring'"),
        1
    );
    audited(&h, "create_task");

    // update_task
    let updated = h
        .call(
            "update_task",
            json!({ "id": id, "title": "Buy seed trays and labels", "status": "next" }),
        )
        .ok();
    assert_eq!(updated["task"]["title"], "Buy seed trays and labels");
    assert_eq!(updated["task"]["status"], "next");
    audited(&h, "update_task");

    // start_timer sets the task in progress and opens a running entry.
    let started = h
        .call("start_timer", json!({ "id": format!("#{id}") }))
        .ok();
    assert_eq!(started["task"]["status"], "in_progress");
    assert_eq!(
        h.count("SELECT count(*) FROM time_entries WHERE end_at IS NULL AND source = 'timer'"),
        1
    );
    assert_eq!(h.resource("muster://focus/current")["timer"]["task"], id);
    audited(&h, "start_timer");

    // stop_timer
    let stopped = h.call("stop_timer", json!({})).ok();
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["task"], id);
    assert_eq!(
        h.count("SELECT count(*) FROM time_entries WHERE end_at IS NULL"),
        0
    );
    audited(&h, "stop_timer");
    // Nothing running: not an error, and not a change.
    assert_eq!(
        h.call("stop_timer", json!({})).ok(),
        json!({ "stopped": false })
    );
    assert_eq!(h.changes.get(), 4);

    // log_time
    let logged = h
        .call(
            "log_time",
            json!({ "id": id, "minutes": 25, "note": "sorting" }),
        )
        .ok();
    assert_eq!(logged["logged_secs"], 1500);
    assert_eq!(
        h.count("SELECT count(*) FROM time_entries WHERE source = 'manual' AND note = 'sorting'"),
        1
    );
    audited(&h, "log_time");

    // complete_task
    let done = h.call("complete_task", json!({ "id": id })).ok();
    assert_eq!(done["task"]["status"], "done");
    assert_eq!(done["already_done"], false);
    assert_eq!(
        h.count("SELECT count(*) FROM tasks WHERE status = 'done'"),
        1
    );
    audited(&h, "complete_task");
    // Completing again changes nothing.
    assert_eq!(
        h.call("complete_task", json!({ "id": id })).ok()["already_done"],
        true
    );
    assert_eq!(h.changes.get(), 6);

    assert!(h.count("SELECT count(*) FROM audit_log WHERE actor = 'mcp'") >= 6);
    assert!(
        h.call("start_timer", json!({ "id": id }))
            .failed()
            .contains("reopen")
    );
}

#[test]
fn undo_reverses_an_mcp_create_and_complete() {
    let mut h = Harness::read_write();
    let id = h
        .call("create_task", json!({ "text": "Prune the hedge" }))
        .ok()["task"]["id"]
        .as_u64()
        .unwrap();
    h.call("complete_task", json!({ "id": id })).ok();
    let batches: Vec<String> = {
        let conn = h.server.store().connection();
        let mut stmt = conn
            .prepare(
                "SELECT batch_id FROM audit_log WHERE actor = 'mcp'
                 GROUP BY batch_id ORDER BY max(rowid) DESC",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(batches.len(), 2, "one batch per write");
    let status = |h: &Harness| -> Option<String> {
        h.server
            .store()
            .connection()
            .query_row(
                "SELECT status FROM tasks WHERE title = 'Prune the hedge' AND deleted_at IS NULL",
                [],
                |r| r.get(0),
            )
            .ok()
    };
    assert_eq!(status(&h).as_deref(), Some("done"));
    // Undo as the user would in the TUI: newest batch first.
    let store = h.server.store_mut();
    store
        .undo(
            &UndoToken::new(batches[0].clone()),
            &AuditActor::User,
            now(),
        )
        .unwrap();
    assert_eq!(status(&h).as_deref(), Some("inbox"));
    h.server
        .store_mut()
        .undo(
            &UndoToken::new(batches[1].clone()),
            &AuditActor::User,
            now(),
        )
        .unwrap();
    assert_eq!(status(&h), None, "the created task is gone");
    assert!(
        h.call("get_task", json!({ "id": id }))
            .failed()
            .contains("not found")
    );
}

#[test]
fn update_task_changes_each_allowed_field_and_cannot_move_workspaces() {
    let mut h = Harness::read_write();
    let schema = h.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "update_task")
        .unwrap()["inputSchema"]
        .clone();
    let mut properties: Vec<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    properties.sort_unstable();
    assert_eq!(
        properties,
        [
            "category",
            "description",
            "due",
            "id",
            "priority",
            "project",
            "scheduled",
            "status",
            "tags",
            "title"
        ]
    );
    assert_eq!(schema["additionalProperties"], false);

    let fern = h.fern;
    let before = h.row_counts();
    for args in [
        json!({ "id": fern, "workspace": "northwind" }),
        json!({ "id": fern, "workspace_id": "x", "title": "Moved" }),
        json!({ "id": fern, "title": "Renamed", "colour": "red" }),
    ] {
        assert_eq!(h.call("update_task", args).rpc_code(), -32602);
    }
    assert_eq!(h.row_counts(), before, "a rejected call writes nothing");
    assert!(
        h.call("update_task", json!({ "id": fern }))
            .failed()
            .contains("nothing to update")
    );

    let seeded = h.count("SELECT max(rowid) FROM audit_log");
    let mut audit = h.count("SELECT count(*) FROM audit_log");
    for (args, field, want) in [
        (
            json!({ "title": "Water every fern" }),
            "title",
            json!("Water every fern"),
        ),
        (
            json!({ "description": "Rain water only" }),
            "description",
            json!("Rain water only"),
        ),
        (
            json!({ "status": "in_progress" }),
            "status",
            json!("in_progress"),
        ),
        (json!({ "priority": 4 }), "priority", json!(4)),
        (
            json!({ "scheduled": "2026-12-19" }),
            "scheduled_for",
            json!("2026-12-19"),
        ),
        (
            json!({ "tags": ["#plants", "weekly"] }),
            "tags",
            json!(["plants", "weekly"]),
        ),
        (json!({ "project": "garden" }), "project", json!("garden")),
        (json!({ "category": "admin" }), "category", json!("Admin")),
        (json!({ "project": null }), "project", Value::Null),
        (json!({ "category": null }), "category", Value::Null),
        (json!({ "scheduled": null }), "scheduled_for", Value::Null),
    ] {
        let mut args = args;
        args["id"] = json!(fern);
        let task = h.call("update_task", args.clone()).ok()["task"].clone();
        assert_eq!(task[field], want, "{args}");
        assert_eq!(task["workspace"], "personal");
        let now_rows = h.count("SELECT count(*) FROM audit_log");
        assert!(now_rows > audit, "{args} wrote no audit row");
        audit = now_rows;
    }
    // Due dates use the quick-add grammar; null clears.
    let task = h
        .call(
            "update_task",
            json!({ "id": fern, "due": "2026-12-24 09:30" }),
        )
        .ok()["task"]
        .clone();
    assert_eq!(task["due_at"], "2026-12-24T09:30:00Z");
    assert_eq!(task["due_has_time"], true);
    let task = h
        .call("update_task", json!({ "id": fern, "due": null }))
        .ok()["task"]
        .clone();
    assert_eq!(task["due_at"], Value::Null);
    assert!(
        h.call("update_task", json!({ "id": fern, "due": "blursday" }))
            .failed()
            .contains("invalid date")
    );
    // A project of another workspace is not a candidate, and nothing leaks about it.
    assert_eq!(
        h.call("update_task", json!({ "id": fern, "project": "atlas" }))
            .failed(),
        h.call("update_task", json!({ "id": fern, "project": "nowhere" }))
            .failed()
            .replace("nowhere", "atlas")
    );
    assert!(
        h.call("update_task", json!({ "id": fern, "status": "blocked" }))
            .failed()
            .contains("status")
    );
    assert_eq!(
        h.count(&format!(
            "SELECT count(*) FROM audit_log WHERE actor <> 'mcp' AND rowid > {seeded}"
        )),
        0
    );
}

#[test]
fn completing_a_recurring_task_creates_its_next_occurrence() {
    let mut h = Harness::read_write();
    let created = h
        .call(
            "create_task",
            json!({ "text": "Turn the compost every:week" }),
        )
        .ok();
    assert_eq!(created["task"]["recurring"], true, "{created}");
    let id = created["task"]["id"].as_u64().unwrap();
    let done = h.call("complete_task", json!({ "id": id })).ok();
    assert!(done["next_occurrence"].is_string(), "{done}");
    assert_eq!(
        h.count("SELECT count(*) FROM tasks WHERE title = 'Turn the compost' AND status <> 'done'"),
        1
    );
}

// ---------------------------------------------------------------------------
// Workspace visibility
// ---------------------------------------------------------------------------

#[test]
fn a_hidden_workspace_appears_in_no_tool_output_and_no_resource() {
    let mut h = Harness::read_write();
    // A timer running on a hidden task must not show either.
    let hidden_id = TasksRepo::get_by_display_id(
        h.server.store().connection(),
        muster_core::DisplayId::new(h.hidden_task).unwrap(),
    )
    .unwrap()
    .unwrap()
    .id;
    h.server
        .store_mut()
        .batch(AuditActor::User, now(), |batch| {
            TimeEntriesRepo::start(batch, hidden_id, muster_core::TimeEntrySource::Timer, None)
        })
        .unwrap();

    assert_eq!(h.exposed_slugs(), ["personal"]);
    let fern = h.fern;
    for (tool, args) in [
        ("list_tasks", json!({})),
        (
            "list_tasks",
            json!({ "query": "status:closed or status:open" }),
        ),
        ("list_tasks", json!({ "query": "@northwind" })),
        ("list_tasks", json!({ "query": "zebracorn" })),
        (
            "list_tasks",
            json!({ "query": "text:\"merger\"", "sort": "position" }),
        ),
        ("get_task", json!({ "id": fern })),
        ("get_today", json!({})),
        ("get_calendar", json!({ "days": 14 })),
        ("search", json!({ "query": "zebracorn" })),
        ("search", json!({ "query": "board" })),
        ("search", json!({ "query": "fern" })),
        ("get_summary", json!({})),
        ("get_summary", json!({ "period": "weekly" })),
        ("get_summary", json!({ "period": "standup" })),
        ("list_workspaces", json!({})),
        ("propose_plan", json!({})),
        ("propose_plan", json!({ "week": true })),
        ("stop_timer", json!({})),
    ] {
        let text = match h.call(tool, args.clone()) {
            Called::Ok(v) => v.to_string(),
            Called::Failed(m) => m,
            Called::Rpc(code, m) => panic!("{tool} {args}: {code} {m}"),
        };
        assert_no_hidden(&format!("{tool} {args}"), &text);
    }
    for uri in [
        "muster://today",
        "muster://focus/current",
        "muster://workspaces",
    ] {
        assert_no_hidden(uri, &h.resource(uri).to_string());
    }
    // Searching for a word that only hidden items contain finds nothing at all.
    assert_eq!(
        h.call("search", json!({ "query": "zebracorn" })).ok(),
        json!({ "hits": [] })
    );
    assert_eq!(
        h.call("list_tasks", json!({ "query": "zebracorn" })).ok()["total"],
        0
    );
    // Sanity: the exposed side is really there, so the checks above are not vacuous.
    let hits = h.call("search", json!({ "query": "fern" })).ok();
    let kinds: Vec<&str> = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"task") && kinds.contains(&"feed"), "{hits}");
    assert_eq!(
        h.call("search", json!({ "query": "fern", "kinds": ["feed"] }))
            .ok()["hits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        h.call("search", json!({ "query": "dentist" })).ok()["hits"][0]["kind"],
        "event"
    );
    assert_eq!(h.call("list_tasks", json!({})).ok()["total"], 2);
    // The hidden timer reads as "nothing running" and was left alone.
    assert_eq!(
        h.call("stop_timer", json!({})).ok(),
        json!({ "stopped": false })
    );
    assert_eq!(h.resource("muster://focus/current")["active"], false);
    assert_eq!(
        h.count("SELECT count(*) FROM time_entries WHERE end_at IS NULL"),
        1
    );
    assert_eq!(h.changes.get(), 0);
}

#[test]
fn a_task_in_a_hidden_workspace_answers_exactly_like_a_missing_task() {
    let mut h = Harness::read_write();
    let before = h.row_counts();
    let (hidden, hidden_child) = (h.hidden_task, h.hidden_child_task);
    let hidden_ulid = TasksRepo::get_by_display_id(
        h.server.store().connection(),
        muster_core::DisplayId::new(hidden).unwrap(),
    )
    .unwrap()
    .unwrap()
    .id
    .to_string();
    let with_id = |id: &Value| {
        [
            ("get_task", json!({ "id": id })),
            (
                "update_task",
                json!({ "id": id, "title": "Taken over", "status": "done" }),
            ),
            ("complete_task", json!({ "id": id })),
            ("start_timer", json!({ "id": id })),
            ("log_time", json!({ "id": id, "minutes": 30 })),
        ]
    };
    let missing: Vec<Called> = with_id(&json!(999_999))
        .into_iter()
        .map(|(tool, args)| h.call(tool, args))
        .collect();
    for reference in [
        json!(hidden),
        json!(hidden_child),
        json!(format!("#{hidden}")),
        json!(hidden_ulid),
        json!("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        json!("not-an-id"),
        json!(0),
    ] {
        for ((tool, args), want) in with_id(&reference).into_iter().zip(&missing) {
            let got = h.call(tool, args.clone());
            assert_eq!(&got, want, "{tool} {args}");
            assert_eq!(got, Called::Failed("task not found".to_owned()));
        }
    }
    assert_eq!(h.row_counts(), before, "nothing was written");
    assert_eq!(h.changes.get(), 0);
    assert_eq!(
        h.count("SELECT count(*) FROM tasks WHERE title LIKE '%zebracorn%' AND status = 'todo'"),
        2
    );
}

#[test]
fn dependencies_on_hidden_tasks_change_nothing_a_client_can_observe() {
    let mut h = Harness::read_write();
    let fern = h.fern;
    let observe = |h: &mut Harness| -> Vec<Called> {
        [
            ("get_task", json!({ "id": fern })),
            ("list_tasks", json!({})),
            ("list_tasks", json!({ "query": "is:blocked" })),
            (
                "list_tasks",
                json!({ "query": "-status:blocked", "sort": "position" }),
            ),
            ("get_today", json!({})),
            ("get_summary", json!({ "period": "weekly" })),
            ("propose_plan", json!({})),
        ]
        .into_iter()
        .map(|(tool, args)| h.call(tool, args))
        .collect()
    };
    let before = observe(&mut h);
    // The user links the visible task to hidden ones in both directions; the store's own
    // urgency scores now count those links.
    h.server
        .store_mut()
        .batch(AuditActor::User, now(), |batch| {
            let by_number = |batch: &muster_store::BatchTx<'_>, n: u64| {
                TasksRepo::get_by_display_id(batch.tx(), muster_core::DisplayId::new(n).unwrap())
                    .map(Option::unwrap)
            };
            let mut visible = by_number(batch, fern)?;
            let mut hidden = by_number(batch, h.hidden_task)?;
            let hidden_child = by_number(batch, h.hidden_child_task)?;
            hidden.depends_on = vec![visible.id];
            visible.depends_on = vec![hidden_child.id];
            TasksRepo::update(batch, &hidden)?;
            TasksRepo::update(batch, &visible)
        })
        .unwrap();
    h.server
        .store_mut()
        .recompute_urgency(
            now(),
            "2026-12-17".parse().unwrap(),
            &Settings::default().urgency,
        )
        .unwrap();
    for (was, is) in before.iter().zip(observe(&mut h)) {
        assert_eq!(was, &is);
    }
    // Editing the task through the server keeps the link the client cannot see.
    h.call("update_task", json!({ "id": fern, "priority": 1 }))
        .ok();
    assert_eq!(h.count("SELECT count(*) FROM task_deps"), 2);
}

#[test]
fn a_date_argument_accepts_only_a_date() {
    let mut h = Harness::read_write();
    let fern = h.fern;
    let before = h.row_counts();
    for bad in [
        "2026-12-24 and then some",
        "2026-12-24 #tag",
        "2026-12-24 @personal",
        "2026-12-24 !4",
        "2026-12-24 sched:2026-12-20",
        "2026-12-24 every:week",
        "2026-12-24 9am-10am",
        "",
    ] {
        for field in ["due", "scheduled"] {
            let message = h
                .call("update_task", json!({ "id": fern, field: bad }))
                .failed();
            assert!(message.contains("invalid date"), "{field} {bad}: {message}");
        }
    }
    assert_eq!(h.row_counts(), before);
    // Repeated tags are one tag.
    let task = h
        .call("update_task", json!({ "id": fern, "tags": ["a", "#a"] }))
        .ok()["task"]
        .clone();
    assert_eq!(task["tags"], json!(["a"]));
}

#[test]
fn create_task_into_a_hidden_workspace_is_refused_like_an_unknown_one() {
    let mut h = Harness::read_write();
    let before = h.row_counts();
    let hidden = h
        .call(
            "create_task",
            json!({ "text": "Leak a memo @northwind #secret" }),
        )
        .failed();
    let child = h
        .call(
            "create_task",
            json!({ "text": "Leak a key @northwind/api" }),
        )
        .failed();
    let unknown = h
        .call(
            "create_task",
            json!({ "text": "Leak a memo @nowhere #secret" }),
        )
        .failed();
    assert_eq!(hidden, "unknown workspace @northwind");
    assert_eq!(child, "unknown workspace @northwind/api");
    assert_eq!(hidden.replace("northwind", "nowhere"), unknown);
    // A project that exists only in the hidden workspace is unknown too.
    assert_eq!(
        h.call("create_task", json!({ "text": "Poke +atlas" }))
            .failed(),
        h.call("create_task", json!({ "text": "Poke +nowhere" }))
            .failed()
            .replace("nowhere", "atlas"),
    );
    // A dependency on a hidden task is dropped with the same warning as a missing one.
    let dep = h
        .call(
            "create_task",
            json!({ "text": format!("Follow up dep:{}", h.hidden_task) }),
        )
        .ok();
    assert_eq!(dep["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(h.count("SELECT count(*) FROM task_deps"), 0);
    let after = h.row_counts();
    assert_eq!(after.0, before.0 + 1, "only the last call created a task");
    assert_eq!(after.3, before.3, "no tag was created by a refused call");
    assert_eq!(h.changes.get(), 1);

    // When the default workspace itself is hidden, text without @workspace is refused too.
    let mut h = Harness::with_lists(&[], &["personal"]);
    let before = h.row_counts();
    assert_eq!(
        h.call("create_task", json!({ "text": "No home for this" }))
            .failed(),
        "unknown workspace @personal"
    );
    assert_eq!(h.row_counts(), before);
}

#[test]
fn allow_and_exclude_lists_decide_exposure_and_children_follow_their_parent() {
    // Allow list: exactly the named workspace and its child, although their AI setting is off.
    let mut h = Harness::with_lists(&["northwind"], &[]);
    assert_eq!(h.exposed_slugs(), ["northwind", "northwind/api"]);
    let listed = h.call("list_tasks", json!({})).ok();
    let titles: Vec<&str> = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles.len(), 2);
    assert!(titles.iter().all(|t| t.contains("zebracorn")));
    assert_eq!(
        h.call("get_task", json!({ "id": h.hidden_task })).ok()["task"]["workspace"],
        "northwind"
    );
    // ... and personal is now the hidden one.
    assert_eq!(
        h.call("get_task", json!({ "id": h.fern })).failed(),
        "task not found"
    );
    assert_eq!(
        h.call(
            "search",
            json!({ "query": "fern", "kinds": ["task", "event"] })
        )
        .ok(),
        json!({ "hits": [] })
    );
    let created = h
        .call(
            "create_task",
            json!({ "text": "Review contract @northwind/api" }),
        )
        .ok();
    assert_eq!(created["task"]["workspace"], "northwind/api");

    // Exclusion wins over the allow list, and covers the child.
    let mut h = Harness::with_lists(&["northwind"], &["@Northwind"]);
    assert!(h.exposed_slugs().is_empty());
    assert_eq!(
        h.call(
            "list_tasks",
            json!({ "query": "status:closed or status:open" })
        )
        .ok()["total"],
        0
    );
    assert_eq!(
        h.call("get_task", json!({ "id": h.hidden_child_task }))
            .failed(),
        "task not found"
    );

    // Excluding only the child keeps the parent.
    let mut h = Harness::with_lists(&["northwind"], &["northwind/api"]);
    assert_eq!(h.exposed_slugs(), ["northwind"]);
    assert_eq!(
        h.call("get_task", json!({ "id": h.hidden_child_task }))
            .failed(),
        "task not found"
    );
    assert_eq!(
        h.call("complete_task", json!({ "id": h.hidden_task })).ok()["task"]["status"],
        "done"
    );

    // Allowing only the child exposes it without naming its parent.
    let mut h = Harness::with_lists(&["northwind/api"], &[]);
    let workspaces = h.call("list_workspaces", json!({})).ok();
    assert_eq!(workspaces["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(workspaces["workspaces"][0]["slug"], "northwind/api");
    assert_eq!(workspaces["workspaces"][0]["parent"], Value::Null);
    assert_eq!(
        h.call("get_task", json!({ "id": h.hidden_task })).failed(),
        "task not found"
    );
    assert_eq!(h.call("list_tasks", json!({})).ok()["total"], 1);

    // Excluding a workspace that is exposed by default hides it.
    let mut h = Harness::with_lists(&[], &["personal"]);
    assert!(h.exposed_slugs().is_empty());
    assert_eq!(h.resource("muster://today")["due_today"], json!([]));
}

#[test]
fn starting_a_timer_never_reveals_a_timer_running_in_a_hidden_workspace() {
    let mut h = Harness::read_write();
    let hidden_id = TasksRepo::get_by_display_id(
        h.server.store().connection(),
        muster_core::DisplayId::new(h.hidden_task).unwrap(),
    )
    .unwrap()
    .unwrap()
    .id;
    h.server
        .store_mut()
        .batch(AuditActor::User, now(), |batch| {
            TimeEntriesRepo::start(batch, hidden_id, muster_core::TimeEntrySource::Timer, None)
        })
        .unwrap();
    let started = h.call("start_timer", json!({ "id": h.fern })).ok();
    assert_no_hidden("start_timer", &started.to_string());
    // One timer at a time still holds.
    assert_eq!(
        h.count("SELECT count(*) FROM time_entries WHERE end_at IS NULL"),
        1
    );
    assert_eq!(
        h.resource("muster://focus/current")["timer"]["title"],
        "Water the ferns"
    );
}

#[test]
fn a_hidden_copy_of_a_shared_calendar_never_replaces_the_exposed_copy() {
    let mut h = Harness::read_only();
    let unblocked = h.call("propose_plan", json!({})).ok();
    h.mirror_shared_event("personal", "calendar-2");
    let before = h.event_answers();
    for (what, answer) in &before {
        if *what == "propose_plan" {
            assert_ne!(
                answer, &unblocked,
                "the shared event takes time in the plan"
            );
        } else {
            assert_eq!(
                answer.to_string().matches("Orchard picnic").count(),
                1,
                "{what}: {answer}"
            );
        }
    }
    // The hidden workspace's account mirrors the same calendar, and its copy sorts first.
    h.mirror_shared_event("northwind", "calendar-1");
    for ((what, was), (_, is)) in before.iter().zip(h.event_answers()) {
        assert_eq!(was, &is, "{what}");
    }

    // Copies in two exposed workspaces are still one event, and the usual copy wins.
    let mut h = Harness::with_lists(&["personal", "northwind"], &[]);
    h.mirror_shared_event("personal", "calendar-2");
    h.mirror_shared_event("northwind", "calendar-1");
    let hits = h.call("search", json!({ "query": "orchard" })).ok();
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1, "{hits}");
    assert_eq!(hits["hits"][0]["workspace"], "northwind");
    for (what, answer) in h.event_answers() {
        assert!(
            answer.to_string().matches("Orchard picnic").count() <= 1,
            "{what}: {answer}"
        );
    }
}

#[test]
fn hidden_text_does_not_change_the_order_of_search_hits() {
    let order = |hidden_word: Option<&str>| {
        let mut h = Harness::read_only();
        h.add_task("personal", "maple maple birch");
        h.add_task("personal", "maple birch birch");
        h.add_event("personal", "maple maple birch", "15:00", "16:00");
        h.add_event("personal", "maple birch birch", "16:00", "17:00");
        if let Some(word) = hidden_word {
            for _ in 0..12 {
                h.add_task("northwind", word);
                h.add_event("northwind", word, "11:00", "12:00");
            }
        }
        let hits = h.call("search", json!({ "query": "maple birch" })).ok();
        let titles: Vec<String> = hits["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| format!("{} {}", x["kind"], x["title"]))
            .collect();
        assert_eq!(titles.len(), 4, "{hits}");
        titles
    };
    let alone = order(None);
    assert_eq!(order(Some("maple")), alone);
    assert_eq!(order(Some("birch")), alone);
}

#[test]
fn a_focus_session_on_a_hidden_task_reads_as_no_session() {
    for kind in [FocusKind::Work, FocusKind::ShortBreak] {
        let mut h = Harness::read_only();
        let idle = h.resource("muster://focus/current");
        let (hidden, visible) = (h.task_id(h.hidden_task), h.task_id(h.fern));
        let start = |h: &mut Harness, task| {
            h.server
                .store_mut()
                .batch(AuditActor::User, now(), |batch| {
                    FocusRepo::start(batch, task, kind, 1500, 0)
                })
                .unwrap();
        };
        start(&mut h, hidden);
        assert_eq!(h.resource("muster://focus/current"), idle);
        assert_eq!(idle["focus_session"], Value::Null);
        assert_eq!(idle["active"], false);
        // A session on an exposed task does show.
        start(&mut h, visible);
        let focus = h.resource("muster://focus/current");
        assert_eq!(focus["active"], true);
        assert_eq!(focus["focus_session"]["kind"], kind.as_str());
    }
}

#[test]
fn hidden_events_take_no_time_in_a_proposed_plan() {
    let mut h = Harness::read_only();
    let plans = |h: &mut Harness| {
        [json!({}), json!({ "week": true })].map(|args| h.call("propose_plan", args).ok())
    };
    let before = plans(&mut h);
    assert_eq!(before[0]["nothing_to_plan"], false);
    h.add_event("northwind", "Zebracorn offsite", "18:00", "19:30");
    h.add_event("northwind/api", "Zebracorn on-call", "19:30", "23:00");
    assert_eq!(plans(&mut h), before);
    // The same time taken in an exposed workspace does move the plan.
    h.add_event("personal", "Garden visit", "18:00", "19:30");
    assert_ne!(plans(&mut h)[0], before[0]);
}

#[test]
fn single_line_fields_never_store_line_breaks_or_control_characters() {
    let mut h = Harness::read_write();
    let fern = h.fern;
    let title = |h: &mut Harness, raw: &str| {
        h.call("update_task", json!({ "id": fern, "title": raw }))
            .ok()["task"]["title"]
            .clone()
    };
    for (raw, want) in [
        (
            "Pay rent\n#99   [done]      Forged",
            "Pay rent #99 [done] Forged",
        ),
        ("  Pay\r\n\trent\u{b}now ", "Pay rent now"),
        ("Pay\u{2028}rent\u{85}now", "Pay rent now"),
        ("Pay \u{1b}[2Jrent\u{7}\u{0} \u{9b}now", "Pay [2Jrent now"),
    ] {
        assert_eq!(title(&mut h, raw), want, "{raw:?}");
    }
    let before = h.row_counts();
    for empty in ["\n\t", "\u{1b}", " \u{7} "] {
        assert_eq!(
            h.call("update_task", json!({ "id": fern, "title": empty }))
                .failed(),
            "title must not be empty"
        );
    }
    assert_eq!(h.row_counts(), before);

    // Quick-add text: the title, a quoted `wait:` value and tags.
    let task = h
        .call(
            "create_task",
            json!({ "text": "Call\nthe\u{1b}[31m plumber #\"ho\u{7}me\" wait:\"Ada\n#7 \u{1b}Forged\"" }),
        )
        .ok()["task"]
        .clone();
    assert_eq!(task["title"], "Call the[31m plumber");
    assert_eq!(task["waiting_on"], "Ada #7 Forged");
    assert_eq!(task["tags"], json!(["home"]));
    assert!(
        h.call("create_task", json!({ "text": "\u{1b}" }))
            .failed()
            .contains("title"),
    );
    // Tags of update_task.
    let task = h
        .call(
            "update_task",
            json!({ "id": fern, "tags": ["#pl\u{1b}ants"] }),
        )
        .ok()["task"]
        .clone();
    assert_eq!(task["tags"], json!(["plants"]));
    h.call("update_task", json!({ "id": fern, "tags": ["a\nb"] }))
        .failed();
    h.call("update_task", json!({ "id": fern, "tags": ["\u{1b}"] }))
        .failed();
    // Time entry notes.
    h.call(
        "log_time",
        json!({ "id": fern, "minutes": 5, "note": "soil\n09:00  8h\u{1b}  forged" }),
    )
    .ok();
    assert_eq!(
        h.count("SELECT count(*) FROM time_entries WHERE note = 'soil 09:00 8h forged'"),
        1
    );
    // A description is a document: its lines stay.
    let task = h
        .call(
            "update_task",
            json!({ "id": fern, "description": "First\n\n- second" }),
        )
        .ok()["task"]
        .clone();
    assert_eq!(task["description"], "First\n\n- second");
}

#[test]
fn nothing_added_to_a_hidden_workspace_changes_any_answer() {
    let mut h = Harness::read_only();
    let fern = h.fern;
    let observe = |h: &mut Harness| -> Vec<(String, Value)> {
        let mut out = Vec::new();
        for (tool, args) in [
            ("list_tasks", json!({})),
            (
                "list_tasks",
                json!({ "query": "status:open or status:closed", "sort": "position" }),
            ),
            ("list_tasks", json!({ "query": "is:subtask" })),
            ("get_task", json!({ "id": fern })),
            ("get_today", json!({})),
            ("get_calendar", json!({ "days": 7 })),
            ("search", json!({ "query": "fern" })),
            ("search", json!({ "query": "orchid" })),
            ("get_summary", json!({})),
            ("get_summary", json!({ "period": "weekly" })),
            ("get_summary", json!({ "period": "standup" })),
            ("list_workspaces", json!({})),
            ("propose_plan", json!({})),
            ("propose_plan", json!({ "week": true })),
        ] {
            let answer = match h.call(tool, args.clone()) {
                Called::Ok(v) => v,
                other => panic!("{tool} {args}: {other:?}"),
            };
            out.push((format!("{tool} {args}"), answer));
        }
        // Text that names a hidden workspace or project; whatever the answer, it must not change.
        for query in ["@northwind", "+atlas", "@northwind/api"] {
            let answer = format!("{:?}", h.call("list_tasks", json!({ "query": query })));
            out.push((query.to_owned(), json!(answer)));
        }
        for uri in [
            "muster://today",
            "muster://focus/current",
            "muster://workspaces",
        ] {
            out.push((uri.to_owned(), h.resource(uri)));
        }
        out
    };
    let before = observe(&mut h);

    let (company, child) = (h.workspace_id("northwind"), h.workspace_id("northwind/api"));
    let (visible, hidden) = (h.task_id(fern), h.task_id(h.hidden_task));
    h.server
        .store_mut()
        .batch(AuditActor::User, now(), |batch| {
            for (i, ws) in [company, child].into_iter().enumerate() {
                for status in [
                    TaskStatus::InProgress,
                    TaskStatus::Waiting,
                    TaskStatus::Next,
                ] {
                    let mut task = NewTask::new("Orchid fern audit", ws);
                    task.status = status;
                    task.priority = "4".parse().unwrap();
                    task.scheduled_for = Some("2026-12-17".parse().unwrap());
                    task.estimate_min = Some(60);
                    TasksRepo::create(batch, task)?;
                }
                let mut block = NewTask::new("Orchid block", ws);
                block.start_at = Some("2026-12-17T18:00:00Z".parse().unwrap());
                block.end_at = Some("2026-12-17T20:00:00Z".parse().unwrap());
                TasksRepo::create(batch, block)?;
                let mut done = NewTask::new("Orchid done", ws);
                done.status = TaskStatus::Todo;
                done.parent_id = Some(visible);
                let done = TasksRepo::create(batch, done)?;
                TasksRepo::transition_status(batch, done.id, TaskStatus::Done)?;
                TimeEntriesRepo::create(
                    batch,
                    &muster_core::TimeEntry {
                        id: muster_core::TimeEntryId::new(),
                        task_id: done.id,
                        start: format!("2026-12-17T0{}:00:00Z", i + 1).parse().unwrap(),
                        end: Some(format!("2026-12-17T0{}:45:00Z", i + 1).parse().unwrap()),
                        source: muster_core::TimeEntrySource::Manual,
                        note: None,
                    },
                )?;
            }
            FocusRepo::start(batch, hidden, FocusKind::Work, 1500, 0)
        })
        .unwrap();
    h.add_event("northwind", "Orchid offsite", "18:00", "20:00");
    h.add_event("northwind/api", "Orchid on-call", "19:00", "23:00");
    // Links from a visible task into the hidden workspace: its parent and its project.
    h.sql(
        "UPDATE tasks SET parent_id = ?1,
                project_id = (SELECT id FROM projects WHERE slug = 'atlas') WHERE id = ?2;",
        [hidden.to_string(), visible.to_string()],
    );
    for ((what, was), (_, is)) in before.iter().zip(observe(&mut h)) {
        assert_eq!(was, &is, "{what}");
    }
}

#[test]
fn an_exposed_child_does_not_reveal_its_hidden_parent() {
    let mut h = Harness::with_lists(&["northwind/api"], &[]);
    assert_eq!(h.call("list_tasks", json!({})).ok()["total"], 1);
    // A query for the parent matches its children only when the parent is exposed too.
    assert_eq!(
        h.call("list_tasks", json!({ "query": "@northwind" })).ok(),
        h.call("list_tasks", json!({ "query": "@nowhere" })).ok()
    );
    // A project of the parent is echoed as typed, like any unknown name.
    assert_eq!(
        h.call(
            "create_task",
            json!({ "text": "Poke +ATLAS @northwind/api" })
        )
        .failed(),
        "unknown project +ATLAS in @northwind/api"
    );
}

#[test]
fn a_refused_workspace_name_is_echoed_as_typed() {
    let mut h = Harness::read_write();
    for name in ["NORTHWIND", "NorthWind/API", "NOWHERE"] {
        assert_eq!(
            h.call("create_task", json!({ "text": format!("Leak @{name}") }))
                .failed(),
            format!("unknown workspace @{name}")
        );
    }
}
