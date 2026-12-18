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
const PATH_CASES: [(&str, &[&str]); 16] = [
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
                // acme board + pinned call + labs standup + 2 new blocking events.
                assert_eq!(p.payload.busy.len(), 5);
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
