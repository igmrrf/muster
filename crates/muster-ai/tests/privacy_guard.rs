//! Privacy guard leak tests (ticket 22 AC3) through the real `session::prepare` path: no
//! `ai = false` or mismatched-`ai_provider` titles / notes / workspace names, no local paths,
//! no attendee emails, no credentials ever reach the serialized request (or the preview), and
//! excluded `blocks_planner` events appear only as opaque `"Busy"` start/end intervals.

use jiff::Timestamp;
use muster_ai::budget::Trigger;
use muster_ai::privacy::{Exclusion, Limits};
use muster_ai::session::{PrepareError, PrepareInput, Prompt, prepare, test_prompt};
use muster_ai::{MapEnv, Overrides};
use muster_core::config::{AiConfig, AiProviderConfig};
use muster_core::{
    Context, DisplayId, Event, EventAttendee, EventId, EventStatus, EventTransparency, Task,
    Workspace, WorkspaceKind,
};
use muster_sync::secrets::MemoryStore;

const NOW: i64 = 1_797_325_920;
const KEY: &str = "sk-ant-fixture-key-000000000000";

fn ts(offset_min: i64) -> Timestamp {
    Timestamp::from_second(NOW + offset_min * 60).unwrap()
}

struct World {
    workspaces: Vec<Workspace>,
    tasks: Vec<Task>,
    events: Vec<Event>,
}

fn event(ws: &Workspace, title: &str, start: i64, blocks: bool, emails: &[&str]) -> Event {
    Event {
        id: EventId::new(),
        workspace_id: ws.id,
        calendar_id: "cal".into(),
        provider_id: format!("p-{title}"),
        etag: None,
        title: title.into(),
        start: ts(start),
        end: ts(start + 30),
        all_day: false,
        location: Some(format!("{title} LOCATION-HQ")),
        meet_url: Some("https://meet.example.com/abc-defg-hij".into()),
        attendees: emails
            .iter()
            .map(|e| EventAttendee {
                email: (*e).into(),
                name: Some(format!("Name of {e}")),
                response_status: None,
            })
            .collect(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: blocks,
        linked_task_id: None,
        updated_at: ts(0),
        visible: true,
    }
}

fn world() -> World {
    let now = ts(0);
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
    let acme = Workspace::new("AcmeCorp", "acme", WorkspaceKind::Company, None, now).unwrap();
    let acme_child = Workspace::new(
        "AcmeLabs",
        "acme-labs",
        WorkspaceKind::Product,
        Some(acme.id),
        now,
    )
    .unwrap();
    let mut pinned =
        Workspace::new("ClientPinned", "client", WorkspaceKind::Client, None, now).unwrap();
    pinned.ai_enabled = Some(true);
    pinned.ai_provider = Some("ollama".into());

    let mut seq = 0;
    let mut task = |ws: &Workspace, title: &str, notes: &str| {
        seq += 1;
        let mut t = Task::new(DisplayId::new(seq).unwrap(), title, ws.id, now).unwrap();
        t.description = notes.into();
        t
    };
    let tasks = vec![
        task(
            &personal,
            "Renew passport, mail jo@example.org",
            "Scan at /Users/someone/Documents/passport.pdf then ~/notes/id.txt; key sk-live-0123456789abcdef",
        ),
        task(&personal, "Plan weekend hike", ""),
        task(&acme, "ACME-SECRET-TITLE", "ACME-SECRET-NOTES"),
        task(&acme_child, "ACMELABS-SECRET-TITLE", "ACMELABS-NOTES"),
        task(&pinned, "PINNED-SECRET-TITLE", "PINNED-NOTES"),
    ];
    let events = vec![
        event(&personal, "Dentist", 60, true, &["dr@clinic.example"]),
        event(
            &acme,
            "ACME-BOARD-MEETING",
            120,
            true,
            &["ceo@acme.example", "cfo@acme.example"],
        ),
        event(&acme, "ACME-OPTIONAL-SOCIAL", 300, false, &[]),
        event(
            &pinned,
            "PINNED-CLIENT-CALL",
            200,
            true,
            &["buyer@client.example"],
        ),
        event(&acme_child, "ACMELABS-STANDUP", 30, true, &[]),
    ];
    World {
        workspaces: vec![personal, acme, acme_child, pinned],
        tasks,
        events,
    }
}

fn cfg() -> AiConfig {
    let mut cfg = AiConfig::default();
    cfg.providers.insert(
        "ollama".into(),
        AiProviderConfig {
            default_model: Some("local-model".into()),
            ..Default::default()
        },
    );
    cfg
}

const SECRETS: [&str; 20] = [
    "ACME-SECRET-TITLE",
    "ACME-SECRET-NOTES",
    "ACMELABS-SECRET-TITLE",
    "ACMELABS-NOTES",
    "ACME-BOARD-MEETING",
    "ACME-OPTIONAL-SOCIAL",
    "ACMELABS-STANDUP",
    "AcmeCorp",
    "AcmeLabs",
    "LOCATION-HQ",
    "meet.example.com",
    "@acme.example",
    "@clinic.example",
    "jo@example.org",
    "/Users/someone",
    "passport.pdf",
    "notes/id.txt",
    "sk-live-0123456789abcdef",
    "Name of",
    KEY,
];

fn prepared_text(
    world: &World,
    cfg: &AiConfig,
    provider: Option<&str>,
) -> Result<(String, muster_ai::Prepared), PrepareError> {
    let env = MapEnv::with(&[("ANTHROPIC_API_KEY", KEY)]);
    let store = MemoryStore::new();
    let overrides = Overrides {
        provider: provider.map(str::to_owned),
        model: None,
    };
    let input = PrepareInput {
        cfg,
        feature: muster_ai::Feature::Brief,
        overrides: &overrides,
        env: &env,
        secrets: &store,
        workspaces: &world.workspaces,
        context: &Context::All,
        context_label: "All",
        tasks: &world.tasks,
        events: &world.events,
        grants: &[],
        month_usage: &[],
        trigger: Trigger::OnDemand,
        allow_once: false,
        limits: Limits::default(),
    };
    let p = prepare(&input, test_prompt())?;
    let text = format!(
        "{}\n{}\n{}",
        serde_json::to_string(&p.body()).unwrap(),
        p.preview(),
        serde_json::to_string(&p.payload).unwrap()
    );
    Ok((text, p))
}

#[test]
fn excluded_workspaces_never_leak_and_blocking_events_become_busy() {
    let w = world();
    let (text, p) = prepared_text(&w, &cfg(), None).unwrap();
    assert_eq!(p.route.spec.id, "anthropic");
    for secret in SECRETS {
        assert!(!text.contains(secret), "leaked `{secret}`:\n{text}");
    }
    assert!(
        !text.contains("PINNED-"),
        "pinned-to-ollama data leaked to anthropic"
    );
    assert!(!text.contains("ClientPinned"));
    // Eligible data is present, redacted.
    assert!(text.contains("Renew passport, mail [email]"));
    assert!(text.contains("[path]"));
    assert!(text.contains("Plan weekend hike"));
    assert!(text.contains("Dentist"));
    let dentist = p
        .payload
        .events
        .iter()
        .find(|e| e.title == "Dentist")
        .unwrap();
    assert_eq!(dentist.attendee_count, 1);
    // Excluded blocking events: Busy intervals only (3: acme board, pinned call, labs standup);
    // the non-blocking acme social is omitted entirely.
    assert_eq!(p.payload.busy.len(), 3);
    let busy_json = serde_json::to_value(&p.payload.busy).unwrap();
    for b in busy_json.as_array().unwrap() {
        let obj = b.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["end", "start", "title"]);
        assert_eq!(obj["title"], "Busy");
    }
    // The scope reports why each workspace is excluded (shown locally, never sent).
    let reasons: Vec<(&str, &Exclusion)> = p
        .scope
        .excluded
        .iter()
        .map(|(e, r)| (e.name.as_str(), r))
        .collect();
    assert!(reasons.contains(&("AcmeCorp", &Exclusion::AiOff)));
    assert!(reasons.contains(&("AcmeLabs", &Exclusion::AiOff)));
    assert!(reasons.contains(&("ClientPinned", &Exclusion::PinnedTo("ollama".into()))));
    assert_eq!(
        p.pill(),
        "AI · Anthropic · Personal · 3 workspaces excluded"
    );
    // Preview shows the auth header redacted.
    assert!(p.preview().contains("x-api-key: [REDACTED]"));
}

#[test]
fn ai_false_is_enforced_even_for_local_ollama() {
    let w = world();
    let (text, p) = prepared_text(&w, &cfg(), Some("ollama")).unwrap();
    assert_eq!(p.route.spec.id, "ollama");
    // The ollama-pinned workspace is now eligible...
    assert!(text.contains("PINNED-SECRET-TITLE"));
    // ...but ai = false workspaces stay excluded and masked.
    for secret in &SECRETS[..9] {
        assert!(!text.contains(secret), "leaked `{secret}` to ollama");
    }
    assert_eq!(p.payload.busy.len(), 2);
    assert!(!text.contains("authorization"));
}

#[test]
fn zero_eligible_workspaces_declines() {
    let mut w = world();
    w.workspaces[0].ai_enabled = Some(false);
    let err = prepared_text(&w, &cfg(), None).unwrap_err();
    assert!(
        matches!(err, PrepareError::NothingEligible { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("AI off for All"));
}

#[test]
fn prompt_orders_stable_system_first_and_volatile_context_last() {
    let w = world();
    let (_, p) = prepared_text(&w, &cfg(), None).unwrap();
    let body = p.body();
    assert_eq!(body["system"][0]["text"], test_prompt().system);
    let user = body["messages"][0]["content"].as_str().unwrap();
    assert!(user.starts_with("Context (JSON, redacted by Muster):"));
    assert!(user.ends_with(&test_prompt().question));
    let _ = Prompt {
        system: String::new(),
        question: String::new(),
        schema: None,
        max_tokens: 1,
    };
}

/// R1-2: adversarial local paths. Each case: the text containing the path, and the path's
/// segments (usernames, folders, file names) that must never reach the provider.
const PATH_CASES: [(&str, &[&str]); 19] = [
    (
        "/Users/John Smith/Documents/secret-contract.pdf",
        &["John", "Smith", "Documents", "secret-contract"],
    ),
    ("/Users/Jane Doe", &["Jane", "Doe"]),
    (
        "see:/Users/someone/Private/plan.md",
        &["someone", "Private", "plan.md"],
    ),
    ("path=/Users/ownername/x/y", &["ownername"]),
    ("(~/hiddendir/x)", &["hiddendir"]),
    (
        "\"/Users/quotedname/My Files/a.txt\"",
        &["quotedname", "My Files", "a.txt"],
    ),
    (
        "'C:\\Users\\winuser\\Desktop\\budget.xlsx'",
        &["winuser", "Desktop", "budget.xlsx"],
    ),
    ("C:/Users/fwduser/AppData/x.ini", &["fwduser", "AppData"]),
    (
        "~/Library/Mobile Documents/com~apple~CloudDocs/tildefile.txt",
        &["Library", "Mobile", "CloudDocs", "tildefile"],
    ),
    ("~/", &[]),
    ("./relproj/src/main.rs", &["relproj", "main.rs"]),
    ("../parentdir/notes.txt", &["parentdir", "notes.txt"]),
    (
        "file:///Users/fileurluser/doc.pdf",
        &["fileurluser", "doc.pdf"],
    ),
    ("Users/bareuser/Documents/x.txt", &["bareuser"]),
    (
        "\\\\fileserver\\share\\uncfile.doc",
        &["fileserver", "uncfile"],
    ),
    (
        "/Users/Jos\u{e9} Garc\u{ed}a/\u{65e5}\u{672c}/\u{1f389}.txt",
        &["Jos\u{e9}", "Garc\u{ed}a", "\u{65e5}\u{672c}", "\u{1f389}"],
    ),
    // P-87: a folder name with `, ` or `. `, and a bracketed path holding its own brackets.
    (
        "/Users/someone/HR/Alpha, Commaleak Contracts/offerseg.pdf",
        &["Commaleak", "Contracts", "offerseg"],
    ),
    (
        "/Users/someone/Dr. Dotleak Notesleak/draftleak",
        &["Dotleak", "Notesleak", "draftleak"],
    ),
    (
        "(/Users/someone/My (old) Parenleak Stuffleak/dataleak)",
        &["Parenleak", "Stuffleak", "dataleak"],
    ),
];

/// `text` plus its JSON-escaped form (backslashes double in the serialized request).
fn forms(s: &str) -> [String; 2] {
    let json = serde_json::to_string(s).unwrap();
    [s.to_owned(), json[1..json.len() - 1].to_owned()]
}

#[test]
fn adversarial_local_paths_never_reach_the_provider() {
    for (path, segments) in PATH_CASES {
        let mut w = world();
        let personal = w.workspaces[0].clone();
        let mut t = Task::new(
            DisplayId::new(99).unwrap(),
            format!("Read {path}"),
            personal.id,
            ts(0),
        )
        .unwrap();
        t.description = format!("Q4\u{2014}review {path} today, thanks");
        w.tasks.push(t);
        w.events.push(event(
            &personal,
            &format!("Sync on {path}"),
            400,
            false,
            &[],
        ));
        let (text, p) = prepared_text(&w, &cfg(), None).unwrap();
        for leaked in std::iter::once(path).chain(segments.iter().copied()) {
            for form in forms(leaked) {
                assert!(!text.contains(&form), "`{path}` leaked `{form}`:\n{text}");
            }
        }
        let task = p.payload.tasks.iter().find(|t| t.id == "#99").unwrap();
        assert!(
            task.title.starts_with("Read ") && task.title.contains("[path]"),
            "{path}: {}",
            task.title
        );
        let notes = task.notes.as_deref().unwrap();
        assert!(notes.starts_with("Q4\u{2014}review "), "{path}: {notes}");
        assert!(notes.contains("[path]"), "{path}: {notes}");
        assert!(
            notes.ends_with(" thanks"),
            "{path}: clause stops at `, `: {notes}"
        );
        assert!(
            p.payload
                .events
                .iter()
                .any(|e| e.title.starts_with("Sync on ") && e.title.contains("[path]")),
            "{path}"
        );
    }
}

/// R1-1 regression through the real payload path: multi-byte titles, notes, event titles and
/// workspace names (em dash, CJK, emoji, combining marks) are redacted without a panic.
#[test]
fn non_ascii_text_is_prepared_without_panicking() {
    let mut w = world();
    w.workspaces[0].name = "P\u{2014}\u{65e5}\u{1f389}e\u{301}".into();
    let personal = w.workspaces[0].clone();
    for (i, s) in [
        "Q4\u{2014}review budget",
        "a\u{2014}b",
        "a\u{65e5}\u{672c}\u{8a9e}",
        "x\u{1f389}party",
        "a\u{20dd}b",
        "e\u{301}",
        "\u{65e5}",
    ]
    .into_iter()
    .enumerate()
    {
        let n = u64::try_from(100 + i).unwrap();
        let mut t = Task::new(DisplayId::new(n).unwrap(), s, personal.id, ts(0)).unwrap();
        t.description = format!("{s} {s}");
        w.tasks.push(t);
        w.events.push(event(&personal, s, 500, false, &[]));
    }
    let (text, p) = prepared_text(&w, &cfg(), None).unwrap();
    assert!(
        p.payload
            .tasks
            .iter()
            .any(|t| t.title == "Q4\u{2014}review budget"),
        "{text}"
    );
    assert!(
        p.payload
            .events
            .iter()
            .any(|e| e.title == "x\u{1f389}party")
    );
    assert_eq!(p.payload.workspaces, ["P\u{2014}\u{65e5}\u{1f389}e\u{301}"]);
}

/// AC3 guard with adversarial content: `ai = false` and provider-pinned workspaces whose
/// titles, notes and events hold multi-byte text and paths are still dropped entirely, for a
/// cloud provider and for local `ollama`, without a panic.
#[test]
fn excluded_workspaces_with_adversarial_text_stay_out() {
    let mut w = world();
    let acme = w.workspaces[1].clone();
    let pinned = w.workspaces[3].clone();
    for (i, ws) in [&acme, &pinned].into_iter().enumerate() {
        let n = u64::try_from(200 + i).unwrap();
        let mut t = Task::new(
            DisplayId::new(n).unwrap(),
            "EXCL\u{2014}TITLE \u{65e5}\u{672c}",
            ws.id,
            ts(0),
        )
        .unwrap();
        t.description = "EXCL\u{1f389}NOTES see:/Users/exclowner/Private/a.md".into();
        w.tasks.push(t);
        w.events.push(event(
            ws,
            "EXCL\u{2014}EVENT C:\\Users\\exclwin",
            600,
            true,
            &[],
        ));
    }
    for provider in [None, Some("ollama")] {
        let (text, p) = prepared_text(&w, &cfg(), provider).unwrap();
        for leaked in ["exclowner", "exclwin", "Private"] {
            assert!(!text.contains(leaked), "{provider:?} leaked `{leaked}`");
        }
        let acme_leaks = [
            "EXCL\u{2014}TITLE",
            "EXCL\u{1f389}NOTES",
            "EXCL\u{2014}EVENT",
        ];
        match provider {
            None => {
                for leaked in acme_leaks {
                    assert!(!text.contains(leaked), "leaked `{leaked}` to anthropic");
                }
                // acme board + pinned call + labs standup + 2 new blocking events; the two new
                // events share 10:00-10:30 and merge into one interval (P-89).
                assert_eq!(p.payload.busy.len(), 4);
            }
            Some(_) => {
                // The ollama-pinned workspace is eligible for ollama; acme (ai = false) is not.
                let acme_task = p.payload.tasks.iter().any(|t| t.id == "#200");
                assert!(!acme_task, "ai = false task sent to ollama");
                assert!(p.payload.tasks.iter().any(|t| t.id == "#201"));
                assert_eq!(p.payload.busy.len(), 3);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ticket 28 batch a: Busy shaping (P-89), hidden calendars (P-95), transparent / cancelled
// excluded events (P-96) and excluded time blocks (P-97).
// ---------------------------------------------------------------------------

use muster_ai::privacy::{BUSY_GRANULARITY_SECS, build_payload};

fn secs(s: i64) -> Timestamp {
    Timestamp::from_second(s).unwrap()
}

/// A world with only the eligible Personal and the `ai = false` AcmeCorp workspace.
fn scope_world() -> (World, muster_ai::privacy::Scope) {
    let mut w = world();
    w.tasks.clear();
    w.events.clear();
    let (_, p) = prepared_text(&w, &cfg(), None).unwrap();
    (w, p.scope)
}

fn busy_pairs(payload: &muster_ai::privacy::ContextPayload) -> Vec<(String, String)> {
    payload
        .busy
        .iter()
        .map(|b| (b.start.clone(), b.end.clone()))
        .collect()
}

/// P-89: Busy intervals are rounded to 15 minutes, merged when they overlap or touch, and
/// capped at `max_events`, so odd exact times and meeting counts are not revealed.
#[test]
fn p89_busy_intervals_are_rounded_merged_and_capped() {
    let (w, scope) = scope_world();
    let acme = w.workspaces[1].clone();
    let base = 1_797_292_800; // 2026-12-15T00:00:00Z, a multiple of 15 minutes.
    assert_eq!(base % BUSY_GRANULARITY_SECS, 0);
    let mut odd = event(&acme, "ODD", 0, true, &[]);
    odd.start = secs(base + 21 * 3600 + 7 * 60 + 13); // 21:07:13
    odd.end = secs(base + 21 * 3600 + 52 * 60 + 41); // 21:52:41
    let mut touching = event(&acme, "TOUCH", 0, true, &[]);
    touching.start = secs(base + 22 * 3600 + 3 * 60); // 22:03 -> 22:00, touches 22:00
    touching.end = secs(base + 22 * 3600 + 20 * 60); // 22:20 -> 22:30
    let payload = build_payload(&scope, &[], &[odd, touching], Limits::default());
    assert_eq!(
        busy_pairs(&payload),
        vec![(
            "2026-12-15T21:00:00Z".to_owned(),
            "2026-12-15T22:30:00Z".to_owned()
        )]
    );

    // Cap: 60 separate hourly meetings send at most `max_events` intervals.
    let many: Vec<Event> = (0..60)
        .map(|i| {
            let mut e = event(&acme, "MANY", 0, true, &[]);
            e.start = secs(base + i * 7200);
            e.end = secs(base + i * 7200 + 1800);
            e
        })
        .collect();
    let limits = Limits::default();
    let payload = build_payload(&scope, &[], &many, limits);
    assert_eq!(payload.busy.len(), limits.max_events);
}

/// P-95: hidden-calendar events of an eligible workspace are never described: a blocking one
/// becomes an anonymous `Busy`, a non-blocking one is omitted. Plan assist keeps them (user
/// decision) through `include_hidden_events`.
#[test]
fn p95_hidden_calendar_events_are_masked_unless_plan_keeps_them() {
    let (w, scope) = scope_world();
    let personal = w.workspaces[0].clone();
    let mut hidden_block = event(&personal, "HIDDEN-BLOCKING", 60, true, &["a@b.example"]);
    hidden_block.visible = false;
    let mut hidden_free = event(&personal, "HIDDEN-FREE", 120, false, &[]);
    hidden_free.visible = false;
    let shown = event(&personal, "SHOWN", 180, false, &[]);
    let events = [hidden_block, hidden_free, shown];

    let payload = build_payload(&scope, &[], &events, Limits::default());
    let text = serde_json::to_string(&payload).unwrap();
    assert!(!text.contains("HIDDEN-"), "{text}");
    assert_eq!(payload.events.len(), 1);
    assert_eq!(payload.events[0].title, "SHOWN");
    assert_eq!(payload.busy.len(), 1, "the blocking hidden event is Busy");

    // Through `prepare`: only `Feature::Plan` keeps hidden events as events.
    let mut w = w;
    w.events = events.to_vec();
    for (feature, kept) in [
        (muster_ai::Feature::Plan, true),
        (muster_ai::Feature::Brief, false),
        (muster_ai::Feature::Ask, false),
        (muster_ai::Feature::Test, false),
    ] {
        let env = MapEnv::with(&[("ANTHROPIC_API_KEY", KEY)]);
        let store = MemoryStore::new();
        let input = PrepareInput {
            cfg: &cfg(),
            feature,
            overrides: &Overrides::default(),
            env: &env,
            secrets: &store,
            workspaces: &w.workspaces,
            context: &Context::All,
            context_label: "All",
            tasks: &[],
            events: &w.events,
            grants: &[],
            month_usage: &[],
            trigger: Trigger::OnDemand,
            allow_once: false,
            limits: Limits::default(),
        };
        let p = prepare(&input, test_prompt()).unwrap();
        let sent = serde_json::to_string(&p.payload).unwrap();
        assert_eq!(
            sent.contains("HIDDEN-BLOCKING"),
            kept,
            "{feature:?}: {sent}"
        );
    }
}

/// P-96: transparent and cancelled events of an excluded workspace do not block time, so
/// they are not sent as `Busy` (same rule as the planner's `Event::blocks_time`).
#[test]
fn p96_transparent_or_cancelled_excluded_events_are_not_busy() {
    let (w, scope) = scope_world();
    let acme = w.workspaces[1].clone();
    let mut transparent = event(&acme, "T", 60, true, &[]);
    transparent.transparency = EventTransparency::Transparent;
    let mut cancelled = event(&acme, "C", 120, true, &[]);
    cancelled.status = EventStatus::Cancelled;
    let opaque = event(&acme, "O", 300, true, &[]);
    for e in [&transparent, &cancelled] {
        assert!(!e.blocks_time());
    }
    let payload = build_payload(
        &scope,
        &[],
        &[transparent, cancelled, opaque],
        Limits::default(),
    );
    assert_eq!(payload.busy.len(), 1, "{:?}", payload.busy);
}

/// P-97: a time block of an excluded task inside the request window becomes an anonymous
/// `Busy` interval; its title never leaves; blocks outside the window or without a window
/// are not sent.
#[test]
fn p97_excluded_time_blocks_become_busy_inside_the_window() {
    let (w, scope) = scope_world();
    let acme = w.workspaces[1].clone();
    let mut t = Task::new(
        DisplayId::new(7).unwrap(),
        "ACME-BLOCKED-TASK",
        acme.id,
        ts(0),
    )
    .unwrap();
    t.start_at = Some(ts(60));
    t.end_at = Some(ts(120));
    let mut far = t.clone();
    far.display_id = DisplayId::new(8).unwrap();
    far.start_at = Some(ts(60 * 24 * 30));
    far.end_at = Some(ts(60 * 24 * 30 + 60));
    let tasks = [t, far];

    let none = build_payload(&scope, &tasks, &[], Limits::default());
    assert!(none.busy.is_empty(), "no window, no task blocks");

    let limits = Limits {
        busy_window: Some((ts(0), ts(60 * 24))),
        ..Limits::default()
    };
    let payload = build_payload(&scope, &tasks, &[], limits);
    let text = serde_json::to_string(&payload).unwrap();
    assert!(!text.contains("ACME-BLOCKED-TASK"), "{text}");
    assert!(payload.tasks.is_empty());
    assert_eq!(payload.busy.len(), 1, "{text}");
}
