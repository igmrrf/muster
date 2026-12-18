//! Golden fixtures: the 5 worked example days from the planner rules (PL-01..PL-10, SPEC §6.6).
//!
//! Every example injects its own clock (`now`) and time zone, runs the pure planner, checks the
//! exact ghost blocks / unplaced reasons, and confirms the output passes `validate_proposal`.

use std::collections::HashSet;

use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::timeblock::local_ts;
use muster_core::{
    DisplayId, Energy, Event, EventId, EventStatus, EventTransparency, PlanInput, PlanSpan,
    PlanWorkspace, PlannerConfig, Proposal, Task, TaskStatus, UnplacedReason, Workspace,
    WorkspaceId, WorkspaceKind, plan, validate_proposal,
};

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    local_ts(d, Time::constant(h, m, 0, 0), &tz()).unwrap()
}

fn workspace(name: &str, slug: &str, kind: WorkspaceKind) -> Workspace {
    Workspace::new(name, slug, kind, None, at(date(2026, 1, 1), 9, 0)).unwrap()
}

struct T {
    task: Task,
}

impl T {
    fn new(n: u64, title: &str, ws: WorkspaceId, status: TaskStatus, urgency: f64) -> Self {
        let mut task = Task::new(
            DisplayId::new(n).unwrap(),
            title,
            ws,
            at(date(2026, 12, 1), 9, 0),
        )
        .unwrap();
        task.status = status;
        task.urgency = urgency;
        Self { task }
    }
    fn est(mut self, m: u32) -> Self {
        self.task.estimate_min = Some(m);
        self
    }
    fn energy(mut self, e: Energy) -> Self {
        self.task.energy = Some(e);
        self
    }
    fn due(mut self, ts: Timestamp, timed: bool) -> Self {
        self.task.due_at = Some(ts);
        self.task.due_has_time = timed;
        self
    }
    fn sched(mut self, d: Date) -> Self {
        self.task.scheduled_for = Some(d);
        self
    }
    fn block(mut self, s: Timestamp, e: Timestamp) -> Self {
        self.task.start_at = Some(s);
        self.task.end_at = Some(e);
        self
    }
    fn deps(mut self, ids: &[&Task]) -> Self {
        self.task.depends_on = ids.iter().map(|t| t.id).collect();
        self
    }
    fn done(self) -> Task {
        self.task
    }
}

fn event(ws: WorkspaceId, title: &str, s: Timestamp, e: Timestamp) -> Event {
    let id = EventId::new();
    Event {
        id,
        workspace_id: ws,
        calendar_id: "local".to_owned(),
        provider_id: id.to_string(),
        etag: None,
        title: title.to_owned(),
        start: s,
        end: e,
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: s,
        visible: true,
    }
}

fn all_day(ws: WorkspaceId, title: &str, d: Date, transparency: EventTransparency) -> Event {
    let mut e = event(ws, title, at(d, 0, 0), at(d.tomorrow().unwrap(), 0, 0));
    e.all_day = true;
    e.transparency = transparency;
    e
}

fn run(
    now: Timestamp,
    workspaces: &[Workspace],
    context: Option<&Workspace>,
    tasks: &[Task],
    events: &[Event],
    span: PlanSpan,
) -> Proposal {
    let resolved = PlanWorkspace::resolve_all(workspaces);
    let cfg = PlannerConfig::default();
    let input = PlanInput {
        now,
        tz: tz(),
        workspaces: &resolved,
        tasks,
        events,
        context: context.map(|w| HashSet::from([w.id])),
        rejected: HashSet::new(),
        config: &cfg,
    };
    let proposal = plan(&input, span);
    validate_proposal(&input, span, &proposal.blocks)
        .unwrap_or_else(|v| panic!("planner output failed validation: {v:?}"));
    proposal
}

/// `(title, HH:MM, HH:MM)` of each block in chronological order.
fn summary(p: &Proposal) -> Vec<(String, String, String)> {
    let z = tz();
    p.blocks
        .iter()
        .map(|b| {
            let s = b.interval.start.to_zoned_datetime(z.clone());
            let e = b.interval.end.to_zoned_datetime(z.clone());
            (
                b.title.clone(),
                format!("{} {:02}:{:02}", s.date(), s.hour(), s.minute()),
                format!("{:02}:{:02}", e.hour(), e.minute()),
            )
        })
        .collect()
}

fn row(title: &str, d: Date, s: &str, e: &str) -> (String, String, String) {
    (title.to_owned(), format!("{d} {s}"), e.to_owned())
}

#[test]
fn example_1_normal_workday() {
    let day = date(2026, 12, 14);
    let ws = workspace("Acme", "acme", WorkspaceKind::Company);
    let events = [
        event(ws.id, "Standup", at(day, 9, 0), at(day, 9, 30)),
        event(ws.id, "1:1 with lead", at(day, 11, 0), at(day, 11, 30)),
        event(ws.id, "Architecture sync", at(day, 14, 0), at(day, 15, 0)),
    ];
    let tasks = [
        T::new(1, "Fix webhook retry", ws.id, TaskStatus::Todo, 20.0)
            .due(at(day, 14, 0), true)
            .est(45)
            .energy(Energy::High)
            .done(),
        T::new(2, "Write Q1 roadmap draft", ws.id, TaskStatus::Next, 15.0)
            .est(90)
            .energy(Energy::Medium)
            .done(),
        T::new(3, "Triage Sentry alerts", ws.id, TaskStatus::Todo, 12.0)
            .sched(day)
            .energy(Energy::Low)
            .done(),
        T::new(4, "Review PR #482", ws.id, TaskStatus::Next, 10.0)
            .est(25)
            .energy(Energy::High)
            .done(),
    ];
    let p = run(
        at(day, 8, 30),
        std::slice::from_ref(&ws),
        Some(&ws),
        &tasks,
        &events,
        PlanSpan::day(day),
    );
    assert_eq!(
        summary(&p),
        vec![
            row("Fix webhook retry", day, "09:40", "10:25"),
            row("Review PR #482", day, "10:25", "10:50"),
            row("Write Q1 roadmap draft", day, "12:00", "13:30"),
            row("Triage Sentry alerts", day, "15:30", "16:00"),
        ]
    );
    let triage = p
        .blocks
        .iter()
        .find(|b| b.title == "Triage Sentry alerts")
        .unwrap();
    assert!(triage.estimate_assumed);
    assert_eq!(triage.duration_label(), "~30m?");
    assert!(p.blocks.iter().all(|b| !b.off_peak && !b.past_due));
    assert!(p.unplaced.is_empty());
    assert_eq!(p.total_min(), 190, "3h10m placed");
    assert_eq!(p.load.len(), 1);
    assert_eq!((p.load[0].proposed_min, p.load[0].cap_min), (190, 360));
}

#[test]
fn example_2_meeting_heavy_overflow() {
    let day = date(2026, 12, 15);
    let ws = workspace("Acme", "acme", WorkspaceKind::Company);
    let events = [
        event(ws.id, "Sprint planning", at(day, 9, 0), at(day, 10, 30)),
        event(ws.id, "Customer workshop", at(day, 12, 0), at(day, 13, 30)),
        event(ws.id, "Incident postmortem", at(day, 14, 0), at(day, 16, 0)),
        event(ws.id, "Hiring debrief", at(day, 16, 40), at(day, 18, 0)),
    ];
    let tasks = [
        T::new(
            1,
            "Refactor payout state machine",
            ws.id,
            TaskStatus::Todo,
            20.0,
        )
        .due(at(day, 23, 59), false)
        .est(120)
        .energy(Energy::High)
        .done(),
        T::new(2, "Approve Q4 invoice", ws.id, TaskStatus::Todo, 19.0)
            .due(at(day, 23, 59), false)
            .est(15)
            .energy(Energy::Low)
            .done(),
        T::new(3, "Patch KYB timeout bug", ws.id, TaskStatus::Next, 15.0)
            .est(60)
            .energy(Energy::High)
            .done(),
        T::new(4, "Update API changelog", ws.id, TaskStatus::Next, 10.0)
            .est(30)
            .energy(Energy::Low)
            .done(),
    ];
    let p = run(
        at(day, 8, 30),
        std::slice::from_ref(&ws),
        Some(&ws),
        &tasks,
        &events,
        PlanSpan::day(day),
    );
    assert_eq!(
        summary(&p),
        vec![
            row("Patch KYB timeout bug", day, "10:40", "11:40"),
            row("Approve Q4 invoice", day, "16:10", "16:25"),
        ]
    );
    assert_eq!(p.total_min(), 75, "1h15m placed");
    let reasons: Vec<(String, String)> = p
        .unplaced
        .iter()
        .map(|u| (u.title.clone(), u.reason.to_string()))
        .collect();
    assert_eq!(
        reasons,
        vec![
            (
                "Refactor payout state machine".to_owned(),
                "needs 2h; max slot 1h10m \u{2014} press B to break down".to_owned()
            ),
            ("Update API changelog".to_owned(), "no free slot".to_owned()),
        ]
    );
    assert_eq!(
        p.unplaced[0].reason,
        UnplacedReason::TooLarge {
            needs_min: 120,
            max_slot_min: 70
        }
    );
}

#[test]
fn example_3_midday_replan_with_dependency_chain() {
    let day = date(2026, 12, 16);
    let ws = workspace("Acme", "acme", WorkspaceKind::Company);
    let events = [
        event(ws.id, "Design review", at(day, 10, 0), at(day, 11, 0)),
        event(ws.id, "Team lunch", at(day, 13, 0), at(day, 14, 0)),
    ];
    let prep = T::new(9, "Client call prep", ws.id, TaskStatus::Todo, 5.0)
        .est(60)
        .block(at(day, 14, 30), at(day, 15, 30))
        .done();
    let t2 = T::new(
        2,
        "Add regression test for webhook",
        ws.id,
        TaskStatus::Next,
        14.0,
    )
    .est(45)
    .done();
    let t1 = T::new(1, "Deploy hotfix to prod", ws.id, TaskStatus::Todo, 24.0)
        .due(at(day, 16, 0), true)
        .est(30)
        .deps(&[&t2])
        .done();
    let mut t4 = T::new(
        4,
        "Wait for legal sign-off",
        ws.id,
        TaskStatus::Waiting,
        3.0,
    )
    .done();
    t4.waiting_on = Some("legal".to_owned());
    let t3 = T::new(3, "Publish release notes", ws.id, TaskStatus::Next, 13.0)
        .est(20)
        .deps(&[&t4])
        .done();
    let tasks = [t1, t2, t3, t4, prep];
    let p = run(
        at(day, 11, 12),
        std::slice::from_ref(&ws),
        Some(&ws),
        &tasks,
        &events,
        PlanSpan::day(day),
    );
    assert_eq!(
        summary(&p),
        vec![
            row("Add regression test for webhook", day, "11:15", "12:00"),
            row("Deploy hotfix to prod", day, "12:00", "12:30"),
        ]
    );
    // The prerequisite inherited the dependent's urgency (24.0) and was placed first.
    assert!(
        p.blocks
            .iter()
            .all(|b| (b.effective_urgency - 24.0).abs() < 1e-9)
    );
    // T3 is excluded (open `waiting` prerequisite), not reported as unplaced.
    assert!(p.unplaced.is_empty());
    assert_eq!(p.load.len(), 1);
    assert_eq!(p.load[0].existing_min, 60);
    assert_eq!(
        p.load[0].proposed_min, 75,
        "2h15m / 6h with the existing block"
    );
}

#[test]
fn example_4_all_context_multi_workspace() {
    let day = date(2026, 12, 17);
    let work = workspace("Acme", "acme", WorkspaceKind::Company);
    let personal = workspace("Personal", "personal", WorkspaceKind::Personal);
    let events = [
        all_day(
            work.id,
            "Company Anniversary",
            day,
            EventTransparency::Transparent,
        ),
        event(work.id, "Standup", at(day, 9, 0), at(day, 9, 30)),
        event(personal.id, "Dentist", at(day, 14, 0), at(day, 15, 0)),
    ];
    let tasks = [
        T::new(1, "Pay quarterly tax", personal.id, TaskStatus::Todo, 24.0)
            .due(at(day, 23, 59), false)
            .est(45)
            .energy(Energy::Low)
            .done(),
        T::new(2, "Spec ledger migration", work.id, TaskStatus::Next, 18.0)
            .est(120)
            .energy(Energy::High)
            .done(),
        T::new(
            3,
            "Renew passport forms",
            personal.id,
            TaskStatus::Todo,
            12.0,
        )
        .sched(day)
        .est(90)
        .done(),
        T::new(4, "Order coffee beans", personal.id, TaskStatus::Next, 8.0)
            .est(15)
            .done(),
    ];
    let p = run(
        at(day, 8, 30),
        &[work.clone(), personal.clone()],
        None,
        &tasks,
        &events,
        PlanSpan::day(day),
    );
    assert_eq!(
        summary(&p),
        vec![
            row("Spec ledger migration", day, "09:40", "11:40"),
            row("Pay quarterly tax", day, "18:30", "19:15"),
            row("Order coffee beans", day, "19:15", "19:30"),
        ]
    );
    assert_eq!(p.unplaced.len(), 1);
    assert_eq!(p.unplaced[0].title, "Renew passport forms");
    assert_eq!(
        p.unplaced[0].reason.to_string(),
        "cap reached: @personal 2h limit"
    );
    let load = |ws: WorkspaceId| p.load.iter().find(|l| l.workspace_id == ws).unwrap();
    assert_eq!(
        (load(work.id).proposed_min, load(work.id).cap_min),
        (120, 360)
    );
    assert_eq!(
        (load(personal.id).proposed_min, load(personal.id).cap_min),
        (60, 120)
    );
}

fn example_5_fixture() -> (Workspace, Vec<Task>, Vec<Event>) {
    let (mon, tue, wed) = (date(2026, 12, 21), date(2026, 12, 22), date(2026, 12, 23));
    let ws = workspace("Acme", "acme", WorkspaceKind::Company);
    let events = vec![
        all_day(ws.id, "OOO - Travel", mon, EventTransparency::Opaque),
        event(ws.id, "Team sync", at(tue, 9, 0), at(tue, 10, 0)),
        event(ws.id, "Demo", at(wed, 11, 0), at(wed, 12, 0)),
    ];
    let tasks = vec![
        T::new(1, "Ship billing v2 PR", ws.id, TaskStatus::Todo, 22.0)
            .due(at(date(2026, 12, 18), 17, 0), false)
            .est(180)
            .energy(Energy::High)
            .done(),
        T::new(2, "Write migration runbook", ws.id, TaskStatus::Todo, 21.0)
            .due(at(tue, 23, 59), false)
            .est(180)
            .energy(Energy::Medium)
            .done(),
        T::new(3, "Backfill webhook metrics", ws.id, TaskStatus::Next, 15.0)
            .est(90)
            .energy(Energy::High)
            .done(),
        T::new(4, "Prep Q4 board slides", ws.id, TaskStatus::Todo, 14.0)
            .sched(wed)
            .est(90)
            .energy(Energy::High)
            .done(),
    ];
    (ws, tasks, events)
}

fn assert_example_5(p: &Proposal) {
    let (tue, wed) = (date(2026, 12, 22), date(2026, 12, 23));
    assert_eq!(
        summary(p),
        vec![
            row("Ship billing v2 PR", tue, "10:10", "13:10"),
            row("Write migration runbook", tue, "13:10", "16:10"),
            row("Backfill webhook metrics", wed, "09:00", "10:30"),
            row("Prep Q4 board slides", wed, "12:10", "13:40"),
        ]
    );
    let slides = p
        .blocks
        .iter()
        .find(|b| b.title == "Prep Q4 board slides")
        .unwrap();
    assert!(slides.off_peak, "morning remainder too small: off-peak");
    assert!(
        p.blocks
            .iter()
            .filter(|b| b.title != "Prep Q4 board slides")
            .all(|b| !b.off_peak)
    );
    assert!(p.unplaced.is_empty());
    // Monday (opaque OOO) gets nothing; Tuesday hits the 6h cap exactly.
    assert!(p.blocks.iter().all(|b| b.date != date(2026, 12, 21)));
    let tue_load = p.load.iter().find(|l| l.date == tue).unwrap();
    assert_eq!(tue_load.proposed_min, 360);
}

#[test]
fn example_5_opaque_ooo_and_week_spillover() {
    let (ws, tasks, events) = example_5_fixture();
    let mon = date(2026, 12, 21);
    // Week mode (Mon..Sun ISO week).
    let p = run(
        at(mon, 8, 0),
        std::slice::from_ref(&ws),
        Some(&ws),
        &tasks,
        &events,
        PlanSpan {
            start: mon,
            days: 7,
        },
    );
    assert_example_5(&p);
    // The 3-day window of the worked example yields the same schedule.
    let p3 = run(
        at(mon, 8, 0),
        std::slice::from_ref(&ws),
        Some(&ws),
        &tasks,
        &events,
        PlanSpan {
            start: mon,
            days: 3,
        },
    );
    assert_example_5(&p3);
}

#[test]
fn example_5_day_mode_on_ooo_monday_places_nothing() {
    let (ws, tasks, events) = example_5_fixture();
    let mon = date(2026, 12, 21);
    let p = run(
        at(mon, 8, 0),
        std::slice::from_ref(&ws),
        Some(&ws),
        &tasks,
        &events,
        PlanSpan::day(mon),
    );
    assert!(p.blocks.is_empty());
    // The future `scheduled_for: Wed` task is not a Monday candidate at all.
    let titles: Vec<&str> = p.unplaced.iter().map(|u| u.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "Ship billing v2 PR",
            "Write migration runbook",
            "Backfill webhook metrics"
        ]
    );
    // Zero free time all day: plain `no free slot`, not a breakdown hint.
    assert!(
        p.unplaced
            .iter()
            .all(|u| u.reason == UnplacedReason::NoFreeSlot)
    );
}
