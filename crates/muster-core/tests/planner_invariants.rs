//! Planner invariants (SPEC §6.6, AC1/AC2): `validate_proposal` rejection table, negative cases
//! (empty pool, opaque all-day, excluded statuses, DST days), `S` placement, and `proptest`
//! properties (no overlaps, no work-hours / cap / buffer violations, topological order, no
//! splitting) over randomly generated days.

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use muster_core::timeblock::local_ts;
use muster_core::workspace::{DaySchedule, TimeWindow, Weekday, WorkHours};
use muster_core::{
    DisplayId, Energy, Event, EventId, EventStatus, EventTransparency, Interval, PlanInput,
    PlanSpan, PlanWorkspace, PlannerConfig, Proposal, ProposalViolation, ProposedBlock, Task,
    TaskId, TaskStatus, UnplacedReason, Workspace, WorkspaceId, WorkspaceKind, plan,
    schedule_next_slot, validate_proposal,
};
use proptest::prelude::*;

const MON: Date = date(2026, 12, 14);

fn ny() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at_tz(tz: &TimeZone, d: Date, h: i8, m: i8) -> Timestamp {
    local_ts(d, Time::constant(h, m, 0, 0), tz).unwrap()
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    at_tz(&ny(), d, h, m)
}

fn ws(slug: &str, kind: WorkspaceKind) -> Workspace {
    Workspace::new(slug, slug, kind, None, at(date(2026, 1, 1), 9, 0)).unwrap()
}

fn task(n: u64, title: &str, ws: WorkspaceId, status: TaskStatus, est: Option<u32>) -> Task {
    let mut t = Task::new(
        DisplayId::new(n).unwrap(),
        title,
        ws,
        at(date(2026, 12, 1), 9, 0),
    )
    .unwrap();
    t.status = status;
    t.estimate_min = est;
    t.urgency = 100.0 - n as f64;
    t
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

struct Fixture {
    tz: TimeZone,
    now: Timestamp,
    workspaces: Vec<PlanWorkspace>,
    tasks: Vec<Task>,
    events: Vec<Event>,
    context: Option<HashSet<WorkspaceId>>,
    rejected: HashSet<TaskId>,
    cfg: PlannerConfig,
}

impl Fixture {
    fn new(now: Timestamp, workspaces: &[Workspace], tasks: Vec<Task>, events: Vec<Event>) -> Self {
        Self {
            tz: ny(),
            now,
            workspaces: PlanWorkspace::resolve_all(workspaces),
            tasks,
            events,
            context: None,
            rejected: HashSet::new(),
            cfg: PlannerConfig::default(),
        }
    }

    fn input(&self) -> PlanInput<'_> {
        PlanInput {
            now: self.now,
            tz: self.tz.clone(),
            workspaces: &self.workspaces,
            tasks: &self.tasks,
            events: &self.events,
            context: self.context.clone(),
            rejected: self.rejected.clone(),
            config: &self.cfg,
        }
    }

    fn plan(&self, span: PlanSpan) -> Proposal {
        plan(&self.input(), span)
    }

    fn by_title(&self, title: &str) -> &Task {
        self.tasks.iter().find(|t| t.title == title).unwrap()
    }

    fn block(&self, title: &str, s: Timestamp, e: Timestamp) -> ProposedBlock {
        let t = self.by_title(title);
        ProposedBlock {
            task_id: t.id,
            display_id: t.display_id,
            title: t.title.clone(),
            workspace_id: t.workspace_id,
            date: muster_core::timeblock::local_date(s, &self.tz),
            interval: Interval::new(s, e).unwrap(),
            estimate_assumed: false,
            off_peak: false,
            past_due: false,
            energy: None,
            effective_urgency: t.urgency,
        }
    }

    fn violations(&self, span: PlanSpan, blocks: &[ProposedBlock]) -> Vec<ProposalViolation> {
        validate_proposal(&self.input(), span, blocks)
            .err()
            .unwrap_or_default()
    }
}

/// Mon 2026-12-14 (NY): event 11:00-11:30, existing block 14:00-15:00, tasks A (60m),
/// B (30m, depends on A), Q (quick win 15m), W (waiting), C (already blocked), S (scheduled Tue).
fn table_fixture() -> Fixture {
    let acme = ws("acme", WorkspaceKind::Company);
    let a = task(1, "A", acme.id, TaskStatus::Next, Some(60));
    let mut b = task(2, "B", acme.id, TaskStatus::Next, Some(30));
    b.depends_on = vec![a.id];
    let q = task(3, "Q", acme.id, TaskStatus::Next, Some(10));
    let w = task(4, "W", acme.id, TaskStatus::Waiting, Some(30));
    let mut c = task(5, "C", acme.id, TaskStatus::Todo, Some(60));
    c.start_at = Some(at(MON, 14, 0));
    c.end_at = Some(at(MON, 15, 0));
    let mut s = task(6, "S", acme.id, TaskStatus::Todo, Some(30));
    s.scheduled_for = Some(date(2026, 12, 15));
    let events = vec![event(acme.id, "Sync", at(MON, 11, 0), at(MON, 11, 30))];
    Fixture::new(at(MON, 8, 0), &[acme], vec![a, b, q, w, c, s], events)
}

/// `(name, blocks, expected violation predicate)` row of the rejection table.
type Case = (
    &'static str,
    Vec<ProposedBlock>,
    Box<dyn Fn(&ProposalViolation) -> bool>,
);

fn has(v: &[ProposalViolation], pred: impl Fn(&ProposalViolation) -> bool) -> bool {
    v.iter().any(pred)
}

#[test]
fn validator_accepts_planner_output_and_valid_hand_schedule() {
    let f = table_fixture();
    let day = PlanSpan::day(MON);
    let p = f.plan(day);
    assert!(!p.blocks.is_empty());
    validate_proposal(&f.input(), day, &p.blocks).unwrap();
    let ok = [
        f.block("A", at(MON, 9, 0), at(MON, 10, 0)),
        f.block("B", at(MON, 10, 0), at(MON, 10, 30)),
        f.block("Q", at(MON, 10, 30), at(MON, 10, 45)),
    ];
    validate_proposal(&f.input(), day, &ok).unwrap();
    validate_proposal(&f.input(), day, &[]).unwrap();
}

#[test]
fn validator_rejection_table() {
    let f = table_fixture();
    let day = PlanSpan::day(MON);
    let cases: Vec<Case> = vec![
        (
            "occupied slot (event)",
            vec![f.block("A", at(MON, 11, 0), at(MON, 12, 0))],
            Box::new(
                |v| matches!(v, ProposalViolation::OccupiedSlot { with, .. } if with.contains("Sync")),
            ),
        ),
        (
            "event buffer",
            vec![f.block("A", at(MON, 11, 35), at(MON, 12, 35))],
            Box::new(|v| matches!(v, ProposalViolation::Buffer { buffer_min: 10, .. })),
        ),
        (
            "outside work hours",
            vec![f.block("A", at(MON, 8, 0), at(MON, 9, 0))],
            Box::new(|v| matches!(v, ProposalViolation::OutsideWorkHours { .. })),
        ),
        (
            "occupied slot (existing block)",
            vec![f.block("A", at(MON, 14, 30), at(MON, 15, 30))],
            Box::new(
                |v| matches!(v, ProposalViolation::OccupiedSlot { with, .. } if with.contains("block `C`")),
            ),
        ),
        (
            "overlapping proposed blocks",
            vec![
                f.block("A", at(MON, 9, 0), at(MON, 10, 0)),
                f.block("Q", at(MON, 9, 30), at(MON, 9, 45)),
            ],
            Box::new(
                |v| matches!(v, ProposalViolation::OccupiedSlot { with, .. } if with.contains("proposed")),
            ),
        ),
        (
            "dependency order",
            vec![
                f.block("B", at(MON, 9, 0), at(MON, 9, 30)),
                f.block("A", at(MON, 9, 30), at(MON, 10, 30)),
            ],
            Box::new(|v| matches!(v, ProposalViolation::DependencyOrder { .. })),
        ),
        (
            "dependent scheduled while prerequisite unscheduled",
            vec![f.block("B", at(MON, 9, 0), at(MON, 9, 30))],
            Box::new(|v| matches!(v, ProposalViolation::DependencyOrder { .. })),
        ),
        (
            "split into two blocks",
            vec![
                f.block("A", at(MON, 9, 0), at(MON, 9, 30)),
                f.block("A", at(MON, 12, 0), at(MON, 12, 30)),
            ],
            Box::new(|v| matches!(v, ProposalViolation::Split { blocks: 2, .. })),
        ),
        (
            "partial block (wrong duration)",
            vec![f.block("A", at(MON, 9, 0), at(MON, 9, 45))],
            Box::new(|v| {
                matches!(
                    v,
                    ProposalViolation::WrongDuration {
                        expected_min: 60,
                        actual_min: 45,
                        ..
                    }
                )
            }),
        ),
        (
            "below min block",
            vec![f.block("A", at(MON, 9, 0), at(MON, 9, 20))],
            Box::new(|v| matches!(v, ProposalViolation::BelowMinBlock { min_min: 25, .. })),
        ),
        (
            "quick win below 15m floor",
            vec![f.block("Q", at(MON, 9, 0), at(MON, 9, 10))],
            Box::new(|v| matches!(v, ProposalViolation::BelowMinBlock { min_min: 15, .. })),
        ),
        (
            "off grid",
            vec![f.block("A", at(MON, 9, 2), at(MON, 10, 2))],
            Box::new(|v| matches!(v, ProposalViolation::OffGrid { .. })),
        ),
        (
            "not plannable (waiting)",
            vec![f.block("W", at(MON, 9, 0), at(MON, 9, 30))],
            Box::new(|v| matches!(v, ProposalViolation::NotPlannable { .. })),
        ),
        (
            "not plannable (already blocked)",
            vec![f.block("C", at(MON, 9, 0), at(MON, 10, 0))],
            Box::new(
                |v| matches!(v, ProposalViolation::NotPlannable { reason, .. } if reason.contains("time-blocked")),
            ),
        ),
        (
            "outside span",
            vec![f.block(
                "A",
                at(date(2026, 12, 15), 9, 0),
                at(date(2026, 12, 15), 10, 0),
            )],
            Box::new(|v| matches!(v, ProposalViolation::OutsideSpan { .. })),
        ),
    ];
    for (name, blocks, pred) in cases {
        let v = f.violations(day, &blocks);
        assert!(has(&v, &pred), "{name}: expected violation, got {v:?}");
    }

    // P-41: task buffer between two proposed blocks (task_buffer_min > 0).
    let mut buffered = table_fixture();
    buffered.cfg.task_buffer_min = 20;
    let v = buffered.violations(
        day,
        &[
            buffered.block("A", at(MON, 9, 0), at(MON, 10, 0)),
            buffered.block("Q", at(MON, 10, 0), at(MON, 10, 15)),
        ],
    );
    assert!(
        has(&v, |v| matches!(
            v,
            ProposalViolation::Buffer { buffer_min: 20, .. }
        )),
        "task buffer: {v:?}"
    );

    // Unknown task.
    let mut ghost = f.block("A", at(MON, 9, 0), at(MON, 10, 0));
    ghost.task_id = TaskId::new();
    assert!(has(&f.violations(day, &[ghost]), |v| matches!(
        v,
        ProposalViolation::UnknownTask { .. }
    )));

    // Before now (today cutoff).
    let mut late = table_fixture();
    late.now = at(MON, 10, 2);
    let v = late.violations(day, &[late.block("A", at(MON, 10, 0), at(MON, 11, 0))]);
    assert!(
        has(&v, |v| matches!(v, ProposalViolation::BeforeNow { .. })),
        "{v:?}"
    );

    // Pulled earlier than an explicit future scheduled_for (week span).
    let week = PlanSpan {
        start: MON,
        days: 7,
    };
    let v = f.violations(week, &[f.block("S", at(MON, 9, 0), at(MON, 9, 30))]);
    assert!(
        has(&v, |v| matches!(v, ProposalViolation::TooEarly { .. })),
        "{v:?}"
    );

    // Daily focus cap (60m cap, 60m existing block).
    let mut capped = table_fixture();
    let mut wh = WorkHours::default_work();
    for s in wh.days.values_mut() {
        s.daily_focus_cap_min = 60;
    }
    capped.workspaces[0].work_hours = wh;
    let v = capped.violations(day, &[capped.block("A", at(MON, 9, 0), at(MON, 10, 0))]);
    assert!(
        has(&v, |v| matches!(
            v,
            ProposalViolation::CapExceeded {
                used_min: 120,
                cap_min: 60,
                ..
            }
        )),
        "{v:?}"
    );
    // ... and the planner itself never exceeds it.
    let p = capped.plan(day);
    assert!(p.blocks.is_empty());
    assert!(
        p.unplaced
            .iter()
            .any(|u| matches!(u.reason, UnplacedReason::CapReached { .. }))
    );
    // Every violation renders a readable one-liner.
    assert!(v.iter().all(|x| !x.to_string().is_empty()));
}

#[test]
fn empty_candidate_pool_is_nothing_to_plan() {
    let acme = ws("acme", WorkspaceKind::Company);
    let f = Fixture::new(at(MON, 8, 0), &[acme], Vec::new(), Vec::new());
    let p = f.plan(PlanSpan::day(MON));
    assert!(p.is_empty());
    assert!(p.load.is_empty());
    // A past day is never planned either.
    let p = f.plan(PlanSpan::day(date(2026, 12, 1)));
    assert!(p.is_empty());
}

#[test]
fn opaque_all_day_event_blocks_the_day_and_transparent_does_not() {
    let acme = ws("acme", WorkspaceKind::Company);
    let personal = ws("personal", WorkspaceKind::Personal);
    let t = task(1, "Write doc", acme.id, TaskStatus::Next, Some(60));
    let mut ooo = event(
        personal.id,
        "OOO",
        at(MON, 0, 0),
        at(date(2026, 12, 15), 0, 0),
    );
    ooo.all_day = true;
    let mut f = Fixture::new(at(MON, 8, 0), &[acme.clone(), personal], vec![t], vec![ooo]);
    let p = f.plan(PlanSpan::day(MON));
    assert!(
        p.blocks.is_empty(),
        "opaque all-day (any workspace) blocks the day"
    );
    assert_eq!(p.unplaced[0].reason, UnplacedReason::NoFreeSlot);
    f.events[0].transparency = EventTransparency::Transparent;
    let p = f.plan(PlanSpan::day(MON));
    assert_eq!(p.blocks.len(), 1);
    // A provider all-day stored at UTC midnight is still the right civil day.
    let mut utc = f.events[0].clone();
    utc.transparency = EventTransparency::Opaque;
    utc.start = Timestamp::from_second(at(MON, 0, 0).as_second() - 5 * 3600).unwrap(); // 2026-12-14T00:00Z
    utc.end = utc.start.checked_add(24.hours()).unwrap();
    f.events = vec![utc];
    assert!(f.plan(PlanSpan::day(MON)).blocks.is_empty());
    assert_eq!(f.plan(PlanSpan::day(date(2026, 12, 15))).blocks.len(), 1);
}

#[test]
fn excluded_statuses_blocked_and_rejected_tasks_never_appear() {
    let acme = ws("acme", WorkspaceKind::Company);
    let mk = |n, title, status| task(n, title, acme.id, status, Some(30));
    let mut blocked = mk(1, "Already blocked", TaskStatus::Next);
    blocked.start_at = Some(at(MON, 9, 0));
    blocked.end_at = Some(at(MON, 9, 30));
    let mut deferred = mk(7, "Deferred", TaskStatus::Next);
    deferred.defer_until = Some(at(date(2026, 12, 20), 9, 0));
    let mut deleted = mk(8, "Deleted", TaskStatus::Next);
    deleted.deleted_at = Some(at(MON, 7, 0));
    let plain_todo = mk(9, "Plain todo no date", TaskStatus::Todo);
    let tasks = vec![
        blocked,
        mk(2, "Inbox", TaskStatus::Inbox),
        mk(3, "Waiting", TaskStatus::Waiting),
        mk(4, "Someday", TaskStatus::Someday),
        mk(5, "Done", TaskStatus::Done),
        mk(6, "Cancelled", TaskStatus::Cancelled),
        deferred,
        deleted,
        plain_todo,
        mk(10, "Rejected", TaskStatus::Next),
        mk(11, "Kept", TaskStatus::InProgress),
    ];
    let mut f = Fixture::new(at(MON, 8, 0), &[acme], tasks, Vec::new());
    f.rejected.insert(f.by_title("Rejected").id);
    let p = f.plan(PlanSpan::day(MON));
    let titles: HashSet<&str> = p
        .blocks
        .iter()
        .map(|b| b.title.as_str())
        .chain(p.unplaced.iter().map(|u| u.title.as_str()))
        .collect();
    assert_eq!(titles, HashSet::from(["Kept"]));
    // Kept is placed after the existing 09:00-09:30 block (no double-booking).
    assert_eq!(p.blocks[0].interval.start, at(MON, 9, 30));
}

#[test]
fn context_filters_candidates_but_all_workspace_events_block() {
    let acme = ws("acme", WorkspaceKind::Company);
    let personal = ws("personal", WorkspaceKind::Personal);
    let work = task(1, "Work", acme.id, TaskStatus::Next, Some(60));
    let home = task(2, "Home", personal.id, TaskStatus::Next, Some(30));
    let dentist = event(personal.id, "Dentist", at(MON, 9, 0), at(MON, 12, 0));
    let mut f = Fixture::new(
        at(MON, 8, 0),
        &[acme.clone(), personal],
        vec![work, home],
        vec![dentist],
    );
    f.context = Some(HashSet::from([acme.id]));
    let p = f.plan(PlanSpan::day(MON));
    assert_eq!(p.blocks.len(), 1);
    assert_eq!(p.blocks[0].title, "Work");
    assert_eq!(p.blocks[0].interval.start, at(MON, 12, 10));
}

#[test]
fn dependency_cascade_and_cycles_are_reported() {
    let acme = ws("acme", WorkspaceKind::Company);
    let big = task(1, "Huge prereq", acme.id, TaskStatus::Next, Some(600));
    let mut dep = task(2, "Dependent", acme.id, TaskStatus::Next, Some(30));
    dep.depends_on = vec![big.id];
    let mut c1 = task(3, "Cycle one", acme.id, TaskStatus::Next, Some(30));
    let mut c2 = task(4, "Cycle two", acme.id, TaskStatus::Next, Some(30));
    c1.depends_on = vec![c2.id];
    c2.depends_on = vec![c1.id];
    let f = Fixture::new(at(MON, 8, 0), &[acme], vec![big, dep, c1, c2], Vec::new());
    let p = f.plan(PlanSpan::day(MON));
    assert!(p.blocks.is_empty());
    let reason = |t: &str| {
        p.unplaced
            .iter()
            .find(|u| u.title == t)
            .unwrap()
            .reason
            .to_string()
    };
    assert!(reason("Huge prereq").starts_with("needs 10h; max slot 9h"));
    assert_eq!(reason("Dependent"), "blocked by Huge prereq");
    assert!(reason("Cycle one").starts_with("blocked by Cycle"));
    assert!(reason("Cycle two").starts_with("blocked by Cycle"));
}

#[test]
fn timed_deadline_prefers_before_due_then_flags_past_due() {
    let acme = ws("acme", WorkspaceKind::Company);
    let mut t = task(1, "Before noon", acme.id, TaskStatus::Todo, Some(60));
    t.energy = Some(Energy::Low); // low band starts 15:30, but the 12:00 deadline wins
    t.due_at = Some(at(MON, 12, 0));
    t.due_has_time = true;
    let mut late = task(2, "Impossible", acme.id, TaskStatus::Todo, Some(60));
    late.due_at = Some(at(MON, 9, 30));
    late.due_has_time = true;
    let f = Fixture::new(at(MON, 8, 0), &[acme], vec![t, late], Vec::new());
    let p = f.plan(PlanSpan::day(MON));
    let b = |title: &str| p.blocks.iter().find(|b| b.title == title).unwrap().clone();
    assert_eq!(b("Before noon").interval.start, at(MON, 9, 0));
    assert!(b("Before noon").off_peak && !b("Before noon").past_due);
    assert!(b("Impossible").past_due);
    validate_proposal(&f.input(), PlanSpan::day(MON), &p.blocks).unwrap();
}

#[test]
fn schedule_next_slot_bypasses_cap_and_respects_now_and_buffers() {
    let acme = ws("acme", WorkspaceKind::Company);
    let mut existing = task(1, "Existing", acme.id, TaskStatus::Todo, Some(360));
    existing.start_at = Some(at(MON, 9, 0));
    existing.end_at = Some(at(MON, 15, 0)); // 6h: cap already reached
    let target = task(2, "Target", acme.id, TaskStatus::Next, Some(45));
    let meeting = event(acme.id, "Meeting", at(MON, 15, 30), at(MON, 16, 0));
    let mut f = Fixture::new(
        at(MON, 15, 2),
        &[acme],
        vec![existing, target],
        vec![meeting],
    );
    let id = f.by_title("Target").id;
    // Planner: cap reached.
    let p = f.plan(PlanSpan::day(MON));
    assert!(matches!(
        p.unplaced[0].reason,
        UnplacedReason::CapReached { .. }
    ));
    // S: 15:05-15:20 too small (buffer to 15:20), meeting buffered until 16:10.
    let b = schedule_next_slot(&f.input(), id, MON).unwrap();
    assert_eq!(
        (b.interval.start, b.interval.end),
        (at(MON, 16, 10), at(MON, 16, 55))
    );
    // Past day refused; no room left -> reason.
    assert!(schedule_next_slot(&f.input(), id, date(2026, 12, 13)).is_err());
    f.now = at(MON, 17, 30);
    assert_eq!(
        schedule_next_slot(&f.input(), id, MON).unwrap_err(),
        UnplacedReason::TooLarge {
            needs_min: 45,
            max_slot_min: 30
        }
    );
}

/// P-40: gaps shorter than `quick_win_min` are unusable, so they never count as the "max slot"
/// of the breakdown hint (the day reports `no free slot`), and a cap already used up wins.
#[test]
fn p40_breakdown_hint_ignores_unusable_gaps_and_cap_reached_wins() {
    // Company day 09:00-18:00: an existing block fills the morning, a meeting (+10m buffers)
    // fills the afternoon, leaving only 17:55-18:00 (5m).
    let acme = ws("acme", WorkspaceKind::Company);
    let mut morning = task(1, "Morning", acme.id, TaskStatus::Todo, Some(180));
    morning.start_at = Some(at(MON, 9, 0));
    morning.end_at = Some(at(MON, 12, 0));
    let target = task(2, "Target", acme.id, TaskStatus::Next, Some(30));
    let meeting = event(acme.id, "Offsite", at(MON, 12, 10), at(MON, 17, 45));
    let f = Fixture::new(at(MON, 8, 0), &[acme], vec![morning, target], vec![meeting]);
    let p = f.plan(PlanSpan::day(MON));
    assert_eq!(p.unplaced.len(), 1, "{p:?}");
    assert_eq!(p.unplaced[0].reason, UnplacedReason::NoFreeSlot);
    let id = f.by_title("Target").id;
    assert_eq!(
        schedule_next_slot(&f.input(), id, MON).unwrap_err(),
        UnplacedReason::NoFreeSlot
    );

    // Personal weekday 18:30-21:30, cap 2h: an existing 2h05m block already used the cap, so
    // the cap is the reason, not "needs 1h; max slot 55m".
    let personal = ws("personal", WorkspaceKind::Personal);
    let mut evening = task(1, "Evening", personal.id, TaskStatus::Todo, Some(125));
    evening.start_at = Some(at(MON, 18, 30));
    evening.end_at = Some(at(MON, 20, 35));
    let big = task(2, "Big", personal.id, TaskStatus::Next, Some(60));
    let f = Fixture::new(at(MON, 8, 0), &[personal], vec![evening, big], Vec::new());
    let p = f.plan(PlanSpan::day(MON));
    assert_eq!(p.unplaced.len(), 1, "{p:?}");
    assert!(
        matches!(
            p.unplaced[0].reason,
            UnplacedReason::CapReached { cap_min: 120, .. }
        ),
        "{:?}",
        p.unplaced[0].reason
    );
}

/// P-43: `S` never places a dependent before its time-blocked open prerequisite ends.
#[test]
fn p43_s_starts_after_a_blocked_prerequisite() {
    let acme = ws("acme", WorkspaceKind::Company);
    let mut pre = task(1, "Prereq", acme.id, TaskStatus::Todo, Some(60));
    pre.start_at = Some(at(MON, 13, 0));
    pre.end_at = Some(at(MON, 14, 0));
    let mut dep = task(2, "Dependent", acme.id, TaskStatus::Next, Some(30));
    dep.depends_on = vec![pre.id];
    let mut f = Fixture::new(at(MON, 8, 0), &[acme], vec![pre, dep], Vec::new());
    let id = f.by_title("Dependent").id;
    let b = schedule_next_slot(&f.input(), id, MON).unwrap();
    assert_eq!(b.interval.start, at(MON, 14, 0), "{b:?}");
    // With a task buffer the dependent also keeps it after the prerequisite.
    f.cfg.task_buffer_min = 10;
    let b = schedule_next_slot(&f.input(), id, MON).unwrap();
    assert_eq!(b.interval.start, at(MON, 14, 10), "{b:?}");
    // A done prerequisite no longer constrains it.
    f.tasks[0].status = TaskStatus::Done;
    let b = schedule_next_slot(&f.input(), id, MON).unwrap();
    assert_eq!(b.interval.start, at(MON, 9, 0), "{b:?}");
}

fn custom_hours(day: Weekday, start: (i8, i8), end: (i8, i8), cap: u16) -> WorkHours {
    let mut days = BTreeMap::new();
    days.insert(
        day,
        DaySchedule {
            windows: vec![
                TimeWindow::new(
                    Time::constant(start.0, start.1, 0, 0),
                    Time::constant(end.0, end.1, 0, 0),
                )
                .unwrap(),
            ],
            daily_focus_cap_min: cap,
        },
    );
    WorkHours { days }
}

#[test]
fn dst_transition_days_yield_no_overlaps() {
    let tz = ny();
    for (day, label) in [
        (date(2026, 3, 8), "spring forward"),
        (date(2026, 11, 1), "fall back"),
    ] {
        let mut w = ws("night", WorkspaceKind::Company);
        // 00:00-06:00 local spans the 02:00 transition (5h real on spring day, 7h on fall day).
        w.work_hours = Some(custom_hours(Weekday::Sun, (0, 0), (6, 0), 600));
        let tasks: Vec<Task> = (1..=10)
            .map(|n| task(n, &format!("Night {n}"), w.id, TaskStatus::Next, Some(45)))
            .collect();
        let mut f = Fixture::new(
            at_tz(&tz, day.yesterday().unwrap(), 12, 0),
            &[w],
            tasks,
            Vec::new(),
        );
        f.tz = tz.clone();
        let span = PlanSpan::day(day);
        let p = f.plan(span);
        validate_proposal(&f.input(), span, &p.blocks).unwrap_or_else(|v| panic!("{label}: {v:?}"));
        for (i, a) in p.blocks.iter().enumerate() {
            for b in p.blocks.iter().skip(i + 1) {
                assert!(!a.interval.overlaps(&b.interval), "{label}: overlap");
            }
            assert_eq!(a.duration_min(), 45);
        }
        let window_min = muster_core::timeblock::day_bounds(day, &tz)
            .map(|_| ())
            .is_ok();
        assert!(window_min);
        let expected = if label == "spring forward" { 6 } else { 9 };
        assert_eq!(
            p.blocks.len(),
            expected,
            "{label}: real minutes fill exactly"
        );
    }
}

// ---------------------------------------------------------------------------
// proptest
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct GenTask {
    est: Option<u32>,
    energy: Option<u8>,
    status: u8,
    urgency: u32,
    personal: bool,
    scheduled: Option<u8>,
    due: Option<(u8, bool, u16)>,
    dep: Option<usize>,
    /// P-41: `defer_until` as `(day offset, minute)`.
    defer: Option<(u8, u16)>,
}

#[derive(Debug, Clone)]
struct GenDay {
    tasks: Vec<GenTask>,
    /// `(day offset, start minute, length, personal workspace, kind)`; kind 0 = opaque timed,
    /// 1 = opaque all-day, 2 = transparent, 3 = cancelled (P-41).
    events: Vec<(u8, u16, u16, bool, u8)>,
    existing: Vec<(u16, u16)>,
    now_min: u16,
    week: bool,
    buffer: u32,
    /// P-41: random event buffer, random daily caps (acme, personal) and a DST start date.
    event_buffer: u32,
    caps: (Option<u16>, Option<u16>),
    start: u8,
}

/// Plan start dates: a plain week, the US spring-forward week and the fall-back week (P-41).
const STARTS: [Date; 3] = [MON, date(2027, 3, 8), date(2026, 10, 26)];

fn gen_task() -> impl Strategy<Value = GenTask> {
    (
        proptest::option::weighted(0.8, 5u32..300),
        proptest::option::of(0u8..3),
        0u8..6,
        0u32..40,
        any::<bool>(),
        proptest::option::weighted(0.3, 0u8..7),
        proptest::option::weighted(0.4, (0u8..9, any::<bool>(), 480u16..1200)),
        proptest::option::weighted(0.3, 0usize..12),
        proptest::option::weighted(0.25, (0u8..7, 0u16..1440)),
    )
        .prop_map(
            |(est, energy, status, urgency, personal, scheduled, due, dep, defer)| GenTask {
                est,
                energy,
                status,
                urgency,
                personal,
                scheduled,
                due,
                dep,
                defer,
            },
        )
}

fn gen_day() -> impl Strategy<Value = GenDay> {
    (
        proptest::collection::vec(gen_task(), 0..14),
        proptest::collection::vec(
            (0u8..7, 420u16..1260, 15u16..180, any::<bool>(), 0u8..4),
            0..8,
        ),
        proptest::collection::vec((480u16..1140, 15u16..120), 0..3),
        300u16..1320,
        any::<bool>(),
        prop_oneof![Just(0u32), Just(5u32), Just(10u32)],
        (
            prop_oneof![Just(0u32), Just(5u32), Just(10u32), Just(15u32)],
            proptest::option::weighted(0.5, 30u16..480),
            proptest::option::weighted(0.5, 30u16..300),
            0u8..3,
        ),
    )
        .prop_map(
            |(
                tasks,
                events,
                existing,
                now_min,
                week,
                buffer,
                (event_buffer, cap_a, cap_p, start),
            )| {
                GenDay {
                    tasks,
                    events,
                    existing,
                    now_min,
                    week,
                    buffer,
                    event_buffer,
                    caps: (cap_a, cap_p),
                    start,
                }
            },
        )
}

fn minute(d: Date, m: u16) -> Timestamp {
    at(
        d,
        i8::try_from(m / 60).unwrap(),
        i8::try_from(m % 60).unwrap(),
    )
}

fn build(g: &GenDay) -> (Fixture, PlanSpan) {
    let start = STARTS[usize::from(g.start)];
    let acme = ws("acme", WorkspaceKind::Company);
    let personal = ws("personal", WorkspaceKind::Personal);
    let statuses = [
        TaskStatus::Todo,
        TaskStatus::Next,
        TaskStatus::InProgress,
        TaskStatus::Inbox,
        TaskStatus::Waiting,
        TaskStatus::Next,
    ];
    let energies = [Energy::Low, Energy::Medium, Energy::High];
    let mut tasks: Vec<Task> = Vec::new();
    for (i, gt) in g.tasks.iter().enumerate() {
        let wsid = if gt.personal { personal.id } else { acme.id };
        let mut t = task(
            i as u64 + 1,
            &format!("T{i}"),
            wsid,
            statuses[gt.status as usize],
            gt.est,
        );
        t.urgency = f64::from(gt.urgency);
        t.energy = gt.energy.map(|e| energies[e as usize]);
        t.scheduled_for = gt
            .scheduled
            .map(|o| start.checked_add(i64::from(o).days()).unwrap());
        if let Some((off, timed, m)) = gt.due {
            let d = start.checked_add((i64::from(off) - 2).days()).unwrap();
            t.due_at = Some(minute(d, m));
            t.due_has_time = timed;
        }
        if let Some((off, m)) = gt.defer {
            let d = start.checked_add(i64::from(off).days()).unwrap();
            t.defer_until = Some(minute(d, m.min(1439)));
        }
        if let Some(dep) = gt.dep
            && dep < i
        {
            t.depends_on = vec![tasks[dep].id];
        }
        tasks.push(t);
    }
    for (j, (s, len)) in g.existing.iter().enumerate() {
        let mut t = task(
            100 + j as u64,
            &format!("E{j}"),
            acme.id,
            TaskStatus::Todo,
            Some(u32::from(*len)),
        );
        t.start_at = Some(minute(start, *s));
        t.end_at = Some(minute(start, (*s + *len).min(1439)));
        tasks.push(t);
    }
    let events = g
        .events
        .iter()
        .map(|(off, s, len, personal_ws, kind)| {
            let d = start.checked_add(i64::from(*off).days()).unwrap();
            let wsid = if *personal_ws { personal.id } else { acme.id };
            let mut ev = event(wsid, "Ev", minute(d, *s), minute(d, (*s + *len).min(1439)));
            match kind {
                1 => {
                    ev.all_day = true;
                    ev.start = minute(d, 0);
                    ev.end = local_ts(d.tomorrow().unwrap(), Time::midnight(), &ny()).unwrap();
                }
                2 => ev.transparency = EventTransparency::Transparent,
                3 => ev.status = EventStatus::Cancelled,
                _ => {}
            }
            ev
        })
        .collect();
    let mut f = Fixture::new(minute(start, g.now_min), &[acme, personal], tasks, events);
    f.cfg.task_buffer_min = g.buffer;
    f.cfg.event_buffer_min = g.event_buffer;
    for (pw, cap) in f.workspaces.iter_mut().zip([g.caps.0, g.caps.1]) {
        if let Some(cap) = cap {
            for day in pw.work_hours.days.values_mut() {
                day.daily_focus_cap_min = cap;
            }
        }
    }
    let span = if g.week {
        PlanSpan { start, days: 7 }
    } else {
        PlanSpan::day(start)
    };
    (f, span)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn planner_output_always_satisfies_invariants(g in gen_day()) {
        let (f, span) = build(&g);
        let p = f.plan(span);
        // Full validator: free slots, buffers, work hours, cap, deps, no splitting.
        if let Err(v) = validate_proposal(&f.input(), span, &p.blocks) {
            prop_assert!(false, "violations: {:?}", v);
        }
        // Independent checks.
        let mut seen = HashSet::new();
        for (i, a) in p.blocks.iter().enumerate() {
            prop_assert!(seen.insert(a.task_id), "task placed twice");
            for b in p.blocks.iter().skip(i + 1) {
                prop_assert!(!a.interval.overlaps(&b.interval), "proposed overlap");
            }
            for t in f.tasks.iter().filter(|t| t.start_at.is_some()) {
                let iv = Interval::new(t.start_at.unwrap(), t.end_at.unwrap()).unwrap();
                prop_assert!(!a.interval.overlaps(&iv), "overlaps existing block");
            }
        }
        // Topological order: each placed dependent starts after its placed prerequisite ends.
        let ends: HashMap<TaskId, Timestamp> = p.blocks.iter().map(|b| (b.task_id, b.interval.end)).collect();
        for b in &p.blocks {
            let t = f.tasks.iter().find(|t| t.id == b.task_id).unwrap();
            for d in &t.depends_on {
                if let Some(end) = ends.get(d) {
                    prop_assert!(*end <= b.interval.start, "dependency order");
                }
            }
        }
        // Every candidate is either placed or reported exactly once.
        let unplaced: HashSet<TaskId> = p.unplaced.iter().map(|u| u.task_id).collect();
        prop_assert_eq!(unplaced.len(), p.unplaced.len());
        prop_assert!(unplaced.is_disjoint(&seen));
        if let Err(msg) = independent_checks(&f, &p) {
            prop_assert!(false, "{}", msg);
        }
    }
}

/// P-41: work hours, caps, buffers, `defer_until` and all-day events checked from the raw
/// fixture data (wall-clock arithmetic only, no planner or validator helpers), so a bug in a
/// helper shared by the engine and `validate_proposal` cannot pass both.
fn independent_checks(f: &Fixture, p: &Proposal) -> Result<(), String> {
    let tz = &f.tz;
    let local = |ts: Timestamp| ts.to_zoned_datetime(tz.clone()).datetime();
    let existing: Vec<(WorkspaceId, Timestamp, Timestamp)> = f
        .tasks
        .iter()
        .filter_map(|t| Some((t.workspace_id, t.start_at?, t.end_at?)))
        .collect();
    let task_buf = i64::from(f.cfg.task_buffer_min) * 60;
    let ev_buf = i64::from(f.cfg.event_buffer_min) * 60;
    let gap_ok = |a: (Timestamp, Timestamp), b: (Timestamp, Timestamp), buf: i64| {
        a.1.as_second() + buf <= b.0.as_second() || b.1.as_second() + buf <= a.0.as_second()
    };
    let mut proposed_min: HashMap<(WorkspaceId, Date), i64> = HashMap::new();
    for (i, b) in p.blocks.iter().enumerate() {
        let (s, e) = (b.interval.start, b.interval.end);
        let (ls, le) = (local(s), local(e));
        let task = f.tasks.iter().find(|t| t.id == b.task_id).unwrap();
        let ws = f
            .workspaces
            .iter()
            .find(|w| w.id == b.workspace_id)
            .unwrap();
        // Work hours: inside one window of that weekday, on one local date.
        let Some(day) = ws.work_hours.days.get(&Weekday::from(ls.date().weekday())) else {
            return Err(format!("{}: no work hours on {}", b.title, ls.date()));
        };
        let inside = le.date() == ls.date()
            && day
                .windows
                .iter()
                .any(|w| ls.time() >= w.start && le.time() <= w.end);
        if !inside {
            return Err(format!("{}: {ls}..{le} outside work hours", b.title));
        }
        *proposed_min.entry((ws.id, ls.date())).or_default() +=
            (e.as_second() - s.as_second()) / 60;
        if let Some(defer) = task.defer_until
            && s < defer
        {
            return Err(format!("{}: starts before defer_until", b.title));
        }
        for ev in f.events.iter().filter(|ev| {
            ev.blocks_planner
                && ev.status != EventStatus::Cancelled
                && ev.transparency != EventTransparency::Transparent
        }) {
            if ev.all_day {
                if local(ev.start).date() == ls.date() {
                    return Err(format!("{}: on an opaque all-day event day", b.title));
                }
            } else if !gap_ok((s, e), (ev.start, ev.end), ev_buf) {
                return Err(format!("{}: within the event buffer", b.title));
            }
        }
        for (_, es, ee) in &existing {
            if !gap_ok((s, e), (*es, *ee), task_buf) {
                return Err(format!("{}: within the task buffer of a block", b.title));
            }
        }
        for o in p.blocks.iter().skip(i + 1) {
            if !gap_ok((s, e), (o.interval.start, o.interval.end), task_buf) {
                return Err(format!("{} / {}: within the task buffer", b.title, o.title));
            }
        }
    }
    // Daily focus cap: existing blocks of the day plus proposed minutes.
    for ((wsid, date), proposed) in proposed_min {
        let ws = f.workspaces.iter().find(|w| w.id == wsid).unwrap();
        let cap = ws
            .work_hours
            .days
            .get(&Weekday::from(date.weekday()))
            .map_or(0, |d| i64::from(d.daily_focus_cap_min));
        let existing_min: i64 = existing
            .iter()
            .filter(|(w, es, _)| *w == wsid && local(*es).date() == date)
            .map(|(_, es, ee)| (ee.as_second() - es.as_second()) / 60)
            .sum();
        if existing_min + proposed > cap {
            return Err(format!(
                "{} on {date}: {existing_min}m existing + {proposed}m proposed > cap {cap}m",
                ws.slug
            ));
        }
    }
    Ok(())
}
