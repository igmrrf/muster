//! Canonical 34 golden fixtures from `docs/quick-add-fixtures.md` (AC1)
//! plus collision, duplicate, date/time-block, and `proptest` fuzz tests (AC2–AC5).

use std::collections::HashSet;

use jiff::ZonedDateTime;
use jiff::civil::{Date, Time};
use jiff::tz::{Offset, TimeZone};
use muster_core::{
    DisplayId, Energy, KnownProject, KnownWorkspace, ParsedQuickAdd, ParsedTag, Priority,
    QuickAddContext, QuickAddError, QuickAddWarning, RecurrenceMode, RecurrenceSpec, TaskStatus,
    TokenKind, UnresolvedEntity, parse_quick_add,
};
use proptest::prelude::*;

/// Reference test environment from `docs/quick-add-fixtures.md`:
/// - `now`: `2026-12-15T10:00:00+01:00` (Tuesday, 15 Dec 2026; UTC+01:00)
/// - `active_context`: `None` ("All")
/// - `default_workspace`: `"personal"`
/// - `default_eod_time`: `17:00`
fn ref_ctx() -> QuickAddContext {
    let tz = TimeZone::fixed(Offset::constant(1));
    let now = tz
        .to_ambiguous_zoned_datetime(Date::constant(2026, 12, 15).at(10, 0, 0, 0))
        .compatible()
        .expect("valid reference now");

    let mut ctx = QuickAddContext::new(now);
    ctx.default_workspace = "personal".to_owned();
    ctx.default_eod_time = Time::constant(17, 0, 0, 0);
    ctx.known_workspaces = vec![
        KnownWorkspace::new("personal"),
        KnownWorkspace::new("umbrella"),
        KnownWorkspace {
            slug: "umbrella/api-service".to_owned(),
            ai_enabled: false,
            eod_time: None,
        },
        KnownWorkspace::new("client-acme"),
    ];
    ctx.known_projects = vec![
        KnownProject::new("payments", "umbrella"),
        KnownProject::new("Q1 Plan", "umbrella"),
        KnownProject::new("taxes", "personal"),
    ];
    ctx.known_categories = vec![
        "Technical",
        "Research",
        "Reviews",
        "Meetings",
        "Admin",
        "Errand",
        "Health",
        "Finance",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    ctx.known_tags = vec!["review", "calls", "area/backend", "kyb", "urgent-fix"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    ctx.known_task_ids = Some(
        [12, 15, 123]
            .into_iter()
            .map(|n| DisplayId::new(n).unwrap())
            .collect::<HashSet<_>>(),
    );
    ctx
}

fn ref_zoned(y: i16, m: i8, d: i8, hh: i8, mm: i8) -> ZonedDateTime {
    let tz = TimeZone::fixed(Offset::constant(1));
    tz.to_ambiguous_zoned_datetime(Date::constant(y, m, d).at(hh, mm, 0, 0))
        .compatible()
        .expect("valid zoned")
}

fn assert_spans_valid(input: &str, parsed: &ParsedQuickAdd) {
    for span in &parsed.spans {
        assert!(
            span.start <= span.end && span.end <= input.len(),
            "span out of bounds: {:?} for len {}",
            span,
            input.len()
        );
        assert!(
            input.is_char_boundary(span.start) && input.is_char_boundary(span.end),
            "span not on UTF-8 char boundary: {:?} in {:?}",
            span,
            input
        );
    }
}

fn tag_names(parsed: &ParsedQuickAdd) -> Vec<&str> {
    parsed.tags.iter().map(|t| t.name.as_str()).collect()
}

fn warning_strings(parsed: &ParsedQuickAdd) -> Vec<String> {
    parsed.warnings.iter().map(ToString::to_string).collect()
}

// ============================================================================
// 1. Basic Capture & Defaults (F01–F05)
// ============================================================================

#[test]
fn f01_plain_title_context_all() {
    let input = "Buy coffee beans";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Buy coffee beans");
    assert_eq!(p.workspace, "personal");
    assert_eq!(p.status, TaskStatus::Inbox);
    assert_eq!(p.priority, Priority::None);
    assert!(p.unresolved.is_empty());
}

#[test]
fn f02_plain_title_inherits_single_workspace_context() {
    let mut ctx = ref_ctx();
    ctx.active_context = Some("umbrella".to_owned());
    let input = "Rotate webhook signing secret";
    let p = parse_quick_add(input, &ctx).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Rotate webhook signing secret");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(p.status, TaskStatus::Inbox);
    assert_eq!(p.priority, Priority::None);
}

#[test]
fn f03_explicit_workspace_overrides_context_nested() {
    let mut ctx = ref_ctx();
    ctx.active_context = Some("personal".to_owned());
    let input = "Fix retry jitter @umbrella/api-service +payments #area/backend !3";
    let p = parse_quick_add(input, &ctx).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Fix retry jitter");
    assert_eq!(p.workspace, "umbrella/api-service");
    assert_eq!(p.project.as_deref(), Some("payments"));
    assert_eq!(tag_names(&p), vec!["area/backend"]);
    assert_eq!(p.priority, Priority::High);
    assert_eq!(p.status, TaskStatus::Inbox);
    assert!(p.unresolved.is_empty());
}

#[test]
fn f04_full_token_line() {
    let input = "Review webhook PR @umbrella +payments #review !3 due:fri 5pm ~45m every:weekday";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Review webhook PR");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(p.project.as_deref(), Some("payments"));
    assert_eq!(tag_names(&p), vec!["review"]);
    assert_eq!(p.priority, Priority::High);
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 18, 17, 0)));
    assert!(p.due_has_time);
    assert_eq!(p.estimate_min, Some(45));
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_owned(),
        })
    );
    assert_eq!(p.status, TaskStatus::Inbox);
}

#[test]
fn f05_category_scheduled_estimate_energy() {
    let input = "Write Q1 plan ^Admin sched:mon est:2h energy:high";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Write Q1 plan");
    assert_eq!(p.workspace, "personal");
    assert_eq!(p.category.as_deref(), Some("Admin"));
    assert_eq!(p.scheduled_for, Some(Date::constant(2026, 12, 21)));
    assert_eq!(p.estimate_min, Some(120));
    assert_eq!(p.energy, Some(Energy::High));
    assert_eq!(p.status, TaskStatus::Todo);
}

// ============================================================================
// 2. Priority, Estimates & Energy (F06–F08)
// ============================================================================

#[test]
fn f06_bang_count_priority_shorthands() {
    let input = "Check staging alerts !! ~1h30m";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Check staging alerts");
    assert_eq!(p.priority, Priority::Medium);
    assert_eq!(p.estimate_min, Some(90));
    assert_eq!(p.status, TaskStatus::Inbox);
}

#[test]
fn f07_word_priority_aliases_case_insensitive() {
    let input = "Patch auth middleware !URGENT energy:MED";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Patch auth middleware");
    assert_eq!(p.priority, Priority::Urgent);
    assert_eq!(p.energy, Some(Energy::Medium));
    assert_eq!(p.status, TaskStatus::Inbox);
}

#[test]
fn f08_explicit_zero_priority() {
    let input = "Clean desk !0 ~15m";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Clean desk");
    assert_eq!(p.priority, Priority::None);
    assert_eq!(p.estimate_min, Some(15));
    assert_eq!(p.status, TaskStatus::Inbox);
}

// ============================================================================
// 3. Dates, Aliases & Time Blocks (F09–F20)
// ============================================================================

#[test]
fn f09_date_only_due() {
    let input = "Submit VAT return @personal ^Finance due:2026-12-20";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Submit VAT return");
    assert_eq!(p.workspace, "personal");
    assert_eq!(p.category.as_deref(), Some("Finance"));
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 20))
    );
    assert!(!p.due_has_time);
    assert_eq!(p.status, TaskStatus::Inbox);
}

#[test]
fn f10_muster_date_alias_eow() {
    let input = "Send invoice @client-acme due:eow";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Send invoice");
    assert_eq!(p.workspace, "client-acme");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 18))
    );
    assert!(!p.due_has_time);
}

#[test]
fn f11_relative_offset_and_defer() {
    let input = "Follow up on KYB docs #kyb due:+3d defer:next mon";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Follow up on KYB docs");
    assert_eq!(tag_names(&p), vec!["kyb"]);
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 18))
    );
    assert!(!p.due_has_time);
    // Full instant, not just the date: a date-only `defer:` is the start of that day.
    assert_eq!(p.defer_until, Some(ref_zoned(2026, 12, 21, 0, 0)));
}

#[test]
fn f12_due_eod_uses_workspace_work_hours_end() {
    let input = "Reply to legal @umbrella due:eod";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Reply to legal");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 17, 0)));
    assert!(p.due_has_time);
}

#[test]
fn f13_bare_date_plus_time_block_sets_scheduled_not_due() {
    let input = "Call Ada about contract tomorrow 3pm-3:30pm @personal #calls";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Call Ada about contract");
    assert_eq!(p.workspace, "personal");
    assert_eq!(tag_names(&p), vec!["calls"]);
    assert_eq!(p.due_at, None);
    assert_eq!(p.scheduled_for, Some(Date::constant(2026, 12, 16)));
    let tb = p.time_block.as_ref().expect("time block");
    assert_eq!(tb.start, ref_zoned(2026, 12, 16, 15, 0));
    assert_eq!(tb.end, ref_zoned(2026, 12, 16, 15, 30));
    assert_eq!(p.estimate_min, Some(30));
    assert_eq!(p.status, TaskStatus::Todo);
}

#[test]
fn f14_time_block_without_date_defaults_today_and_explicit_estimate_wins() {
    let input = "Deep work on parser 14:00-16:00 ~90m";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Deep work on parser");
    assert_eq!(p.scheduled_for, Some(Date::constant(2026, 12, 15)));
    let tb = p.time_block.as_ref().expect("time block");
    assert_eq!(tb.start, ref_zoned(2026, 12, 15, 14, 0));
    assert_eq!(tb.end, ref_zoned(2026, 12, 15, 16, 0));
    assert_eq!(p.estimate_min, Some(90));
    assert_eq!(p.status, TaskStatus::Todo);
}

#[test]
fn f15_standalone_bare_date_at_end_sets_due() {
    let input = "Renew SSL cert fri 5pm";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Renew SSL cert");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 18, 17, 0)));
    assert!(p.due_has_time);
    assert_eq!(p.status, TaskStatus::Inbox);
}

#[test]
fn f16_bare_date_at_start_sets_due() {
    let input = "tomorrow Prepare board deck @umbrella";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Prepare board deck");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 16))
    );
    assert!(!p.due_has_time);
}

#[test]
fn f17_bare_date_ignored_when_due_already_set() {
    let input = "Review tomorrow migration plan due:fri";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Review tomorrow migration plan");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 18))
    );
    assert!(!p.due_has_time);
}

#[test]
fn f18_ambiguous_prose_and_bare_years_not_extracted() {
    let input = "May need to fix 2025 tax export @personal";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "May need to fix 2025 tax export");
    assert_eq!(p.workspace, "personal");
    assert_eq!(p.due_at, None);
}

#[test]
fn f19_on_alias_for_sched() {
    let input = "Draft architecture RFC on:thu ~1h";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Draft architecture RFC");
    assert_eq!(p.scheduled_for, Some(Date::constant(2026, 12, 17)));
    assert_eq!(p.estimate_min, Some(60));
    assert_eq!(p.status, TaskStatus::Todo);
}

#[test]
fn f20_greedy_due_stops_at_non_date_words() {
    let input = "due:fri Review release notes";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Review release notes");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 18))
    );
    assert!(!p.due_has_time);
}

// ============================================================================
// 4. Recurrence (`every:` / `every!:`) (F21–F25)
// ============================================================================

#[test]
fn f21_fixed_monthly_day_recurrence() {
    let input = "Pay AWS bill ^Finance due:2026-12-31 every:month on 1";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Pay AWS bill");
    assert_eq!(p.category.as_deref(), Some("Finance"));
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 31))
    );
    assert!(!p.due_has_time);
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=MONTHLY;BYMONTHDAY=1".to_owned(),
        })
    );
}

#[test]
fn f22_after_completion_recurrence() {
    let input = "Water plants @personal every!:3d";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Water plants");
    assert_eq!(p.workspace, "personal");
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::AfterCompletion,
            rrule: "FREQ=DAILY;INTERVAL=3".to_owned(),
        })
    );
}

#[test]
fn f23_multi_weekday_recurrence() {
    let input = "Team standup prep every:mon,wed,fri";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Team standup prep");
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=WEEKLY;BYDAY=MO,WE,FR".to_owned(),
        })
    );
}

#[test]
fn f24_ordinal_monthly_recurrence() {
    let input = "Security dependency audit @umbrella every:month on 1st mon";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Security dependency audit");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=MONTHLY;BYDAY=1MO".to_owned(),
        })
    );
}

#[test]
fn f25_unrecognised_recurrence_triggers_ambiguity_warning() {
    let input = "Quarterly review every:first business day of quarter";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Quarterly review");
    assert_eq!(p.recurrence, None);
    assert!(p.has_ambiguity);
    assert_eq!(
        warning_strings(&p),
        vec![
            "Unrecognised recurrence expression: 'first business day of quarter' (use ctrl-a AI parse or detail editor)"
        ]
    );
}

// ============================================================================
// 5. Waiting, Dependencies & Descriptions (F26–F28)
// ============================================================================

#[test]
fn f26_wait_sets_waiting_on_and_status_waiting() {
    let input = r#"Contract redlines wait:"Ada Lovelace" @umbrella"#;
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Contract redlines");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(p.waiting_on.as_deref(), Some("Ada Lovelace"));
    assert_eq!(p.status, TaskStatus::Waiting);
}

#[test]
fn f27_dep_accepts_hash_bare_comma_and_repeated() {
    let input = "Deploy v2 API dep:#12,15 dep:123 dep:999";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Deploy v2 API");
    assert_eq!(
        p.depends_on,
        vec![
            DisplayId::new(12).unwrap(),
            DisplayId::new(15).unwrap(),
            DisplayId::new(123).unwrap(),
        ]
    );
    assert_eq!(warning_strings(&p), vec!["Unknown dependency task #999"]);
}

#[test]
fn f28_double_slash_terminates_parsing_urls_unaffected() {
    let input = "Fix webhook crash https://sentry.io/issues/42 @umbrella // ping @ada about #482 due:tomorrow";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Fix webhook crash https://sentry.io/issues/42");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(
        p.description.as_deref(),
        Some("ping @ada about #482 due:tomorrow")
    );
    assert_eq!(p.due_at, None);
    assert!(p.tags.is_empty());
    assert!(p.spans.iter().any(|s| s.kind == TokenKind::Description));
}

// ============================================================================
// 6. Sigil Collisions, Escaping & Quoting (F29–F30)
// ============================================================================

#[test]
fn f29_numeric_hash_and_email_stay_literal() {
    let input = "Review PR #482 and email ops@umbrella.example #review";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Review PR #482 and email ops@umbrella.example");
    assert_eq!(tag_names(&p), vec!["review"]);
}

#[test]
fn f30_backslash_escaping_and_quoted_project() {
    let input = r#"Ask \@ada about \#general +"Q1 Plan" @umbrella"#;
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Ask @ada about #general");
    assert_eq!(p.workspace, "umbrella");
    assert_eq!(p.project.as_deref(), Some("Q1 Plan"));
    assert!(p.unresolved.is_empty());
}

// ============================================================================
// 7. Duplicates, Unknown Entities & Validation Errors (F31–F34)
// ============================================================================

#[test]
fn f31_duplicate_single_tokens_last_wins_and_tags_dedupe() {
    let input = "Ship release @umbrella @personal !2 !4 #review #kyb #review";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Ship release");
    assert_eq!(p.workspace, "personal");
    assert_eq!(p.priority, Priority::Urgent);
    assert_eq!(tag_names(&p), vec!["review", "kyb"]);
    assert_eq!(
        warning_strings(&p),
        vec![
            "Duplicate @workspace: using @personal (overrode @umbrella)",
            "Duplicate priority: using !4 (overrode !2)",
        ]
    );
}

#[test]
fn f32_unknown_tag_auto_creates_and_other_entities_flagged() {
    let input = "Audit ledger @umbrela +billing #ledger-v2 ^Ops";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Audit ledger");
    assert_eq!(
        p.tags,
        vec![ParsedTag {
            name: "ledger-v2".to_owned(),
            is_new: true,
        }]
    );
    assert_eq!(
        p.unresolved.workspace,
        Some(UnresolvedEntity {
            name: "umbrela".to_owned(),
            suggestion: Some("umbrella".to_owned()),
        })
    );
    assert_eq!(
        p.unresolved.project,
        Some(UnresolvedEntity {
            name: "billing".to_owned(),
            suggestion: None,
        })
    );
    assert_eq!(
        p.unresolved.category,
        Some(UnresolvedEntity {
            name: "Ops".to_owned(),
            suggestion: None,
        })
    );
}

#[test]
fn f33_empty_title_after_token_extraction_errors() {
    let err = parse_quick_add("@umbrella !3 due:tomorrow", &ref_ctx()).unwrap_err();
    assert_eq!(err, QuickAddError::EmptyTitle);
    assert_eq!(err.to_string(), "Title cannot be empty");
}

#[test]
fn f34_privacy_gate_on_ai_fallback() {
    let mut ctx = ref_ctx();
    ctx.active_context = Some("umbrella/api-service".to_owned());
    let input = "Investigate latency spike sometime next sprint";
    let p = parse_quick_add(input, &ctx).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(p.title, "Investigate latency spike sometime next sprint");
    assert_eq!(p.workspace, "umbrella/api-service");
    assert!(!p.ai_fallback_allowed);
}

// ============================================================================
// Additional AC3–AC5 Edge Cases
// ============================================================================

#[test]
fn ac3_cpp_urls_emails_numeric_hash_and_escaped_bang() {
    let input = r"Port C++ parser from https://example.com/a/b, ask ops@acme.example about #482 \!1 // raw @ws +proj !4";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_spans_valid(input, &p);
    assert_eq!(
        p.title,
        "Port C++ parser from https://example.com/a/b, ask ops@acme.example about #482 !1"
    );
    assert_eq!(p.description.as_deref(), Some("raw @ws +proj !4"));
    assert_eq!(p.workspace, "personal");
    assert_eq!(p.project, None);
    assert_eq!(p.priority, Priority::None);
    assert!(p.tags.is_empty());
}

#[test]
fn ac4_empty_and_whitespace_inputs_return_empty_title() {
    assert_eq!(
        parse_quick_add("", &ref_ctx()).unwrap_err(),
        QuickAddError::EmptyTitle
    );
    assert_eq!(
        parse_quick_add("   \t  ", &ref_ctx()).unwrap_err(),
        QuickAddError::EmptyTitle
    );
    assert_eq!(
        parse_quick_add(" // only description", &ref_ctx()).unwrap_err(),
        QuickAddError::EmptyTitle
    );
}

#[test]
fn ac5_eom_noon_and_relative_in_offsets() {
    let p_eom = parse_quick_add("Close books due:eom", &ref_ctx()).unwrap();
    assert_eq!(
        p_eom.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 31))
    );
    assert!(!p_eom.due_has_time);

    let p_noon = parse_quick_add("Lunch sync due:noon", &ref_ctx()).unwrap();
    assert_eq!(p_noon.due_at, Some(ref_zoned(2026, 12, 15, 12, 0)));
    assert!(p_noon.due_has_time);

    let p_in_h = parse_quick_add("Check deploy due:in 2h", &ref_ctx()).unwrap();
    assert_eq!(p_in_h.due_at, Some(ref_zoned(2026, 12, 15, 12, 0)));
    assert!(p_in_h.due_has_time);

    let p_in_d = parse_quick_add("Check metrics due:in 3 days", &ref_ctx()).unwrap();
    assert_eq!(
        p_in_d.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 18))
    );
    assert!(!p_in_d.due_has_time);
}

#[test]
fn ac4_duplicate_due_emits_structured_warning() {
    let p = parse_quick_add("Ship patch due:tomorrow due:fri 5pm", &ref_ctx()).unwrap();
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 18, 17, 0)));
    assert!(p.due_has_time);
    assert!(matches!(
        p.warnings.as_slice(),
        [QuickAddWarning::DuplicateToken { token, .. }] if token == "due:"
    ));
}

#[test]
fn extra_eow_weekend_and_custom_workspace_eod_order_independence() {
    let tz = TimeZone::fixed(Offset::constant(1));
    // Friday 10:00 (before 17:00 EOD) -> same Friday 2026-12-18.
    let fri_am = tz
        .to_ambiguous_zoned_datetime(Date::constant(2026, 12, 18).at(10, 0, 0, 0))
        .compatible()
        .unwrap();
    let mut ctx = ref_ctx();
    ctx.now = fri_am;
    let p = parse_quick_add("Wrap up due:eow", &ctx).unwrap();
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 18))
    );

    // Friday 17:30 (after 17:00 EOD) -> next Friday 2026-12-25.
    ctx.now = tz
        .to_ambiguous_zoned_datetime(Date::constant(2026, 12, 18).at(17, 30, 0, 0))
        .compatible()
        .unwrap();
    let p = parse_quick_add("Wrap up due:eow", &ctx).unwrap();
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 25))
    );

    // Saturday -> next Friday 2026-12-25.
    ctx.now = tz
        .to_ambiguous_zoned_datetime(Date::constant(2026, 12, 19).at(11, 0, 0, 0))
        .compatible()
        .unwrap();
    let p = parse_quick_add("Wrap up due:eow", &ctx).unwrap();
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 25))
    );

    // Custom workspace EOD applies even when @workspace appears after due:eod.
    let mut ctx2 = ref_ctx();
    ctx2.known_workspaces[1].eod_time = Some(Time::constant(18, 30, 0, 0));
    let p = parse_quick_add("due:eod Send status @umbrella", &ctx2).unwrap();
    assert_eq!(p.title, "Send status");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 18, 30)));
    assert!(p.due_has_time);
}

#[test]
fn extra_recurrence_variants_and_span_slices() {
    let input = "Review PR @umbrella +payments #review !3 due:fri 5pm ~45m every:month on last";
    let p = parse_quick_add(input, &ref_ctx()).unwrap();
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=MONTHLY;BYMONTHDAY=-1".to_owned(),
        })
    );
    let slices: Vec<(TokenKind, &str)> = p
        .spans
        .iter()
        .map(|s| (s.kind, &input[s.start..s.end]))
        .collect();
    assert_eq!(
        slices,
        vec![
            (TokenKind::Workspace, "@umbrella"),
            (TokenKind::Project, "+payments"),
            (TokenKind::Tag, "#review"),
            (TokenKind::Priority, "!3"),
            (TokenKind::Due, "due:fri 5pm"),
            (TokenKind::Estimate, "~45m"),
            (TokenKind::Recurrence, "every:month on last"),
        ]
    );

    // Valid recurrence before title does not eat following title words.
    let p2 = parse_quick_add("every:2w Clean inbox", &ref_ctx()).unwrap();
    assert_eq!(p2.title, "Clean inbox");
    assert_eq!(
        p2.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=WEEKLY;INTERVAL=2".to_owned(),
        })
    );

    // `interim` fallback parses richer English phrases behind `due:`.
    let p3 = parse_quick_add("Ship release due:friday at 5pm", &ref_ctx()).unwrap();
    assert_eq!(p3.title, "Ship release");
    assert_eq!(p3.due_at, Some(ref_zoned(2026, 12, 18, 17, 0)));
    assert!(p3.due_has_time);
}

// ============================================================================
// AC2: Regression & Proptest Fuzzing — Zero Panics & Span Invariants
// ============================================================================

#[test]
fn ac2_non_ascii_recurrence_payloads_never_panic() {
    for input in ["Task every:é", "Task every!:日本語", "Task every:2é"] {
        let p = parse_quick_add(input, &ref_ctx()).unwrap();
        assert_spans_valid(input, &p);
        assert_eq!(p.title, "Task");
        assert_eq!(p.recurrence, None);
        assert!(p.has_ambiguity);
        assert_eq!(p.warnings.len(), 1);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn prop_arbitrary_unicode_never_panics_and_preserves_span_bounds(input in "\\PC{0,160}") {
        let ctx = ref_ctx();
        if let Ok(parsed) = parse_quick_add(&input, &ctx) {
            prop_assert!(!parsed.title.trim().is_empty());
            for span in &parsed.spans {
                prop_assert!(span.start <= span.end);
                prop_assert!(span.end <= input.len());
                prop_assert!(input.is_char_boundary(span.start));
                prop_assert!(input.is_char_boundary(span.end));
            }
        }
    }

    #[test]
    fn prop_token_rich_ascii_never_panics_and_preserves_span_bounds(
        input in "[a-zA-Z0-9@#\\+\\^!~:/\\\\\"\\-_,\\. ]{0,160}"
    ) {
        let ctx = ref_ctx();
        if let Ok(parsed) = parse_quick_add(&input, &ctx) {
            prop_assert!(!parsed.title.trim().is_empty());
            for span in &parsed.spans {
                prop_assert!(span.start <= span.end);
                prop_assert!(span.end <= input.len());
                prop_assert!(input.is_char_boundary(span.start));
                prop_assert!(input.is_char_boundary(span.end));
            }
        }
    }

    #[test]
    fn prop_prefixed_unicode_payloads_never_panic_and_preserve_span_bounds(
        prefix in prop::sample::select(vec![
            "every:", "every!:", "due:", "sched:", "on:", "defer:",
            "est:", "energy:", "wait:", "dep:", "@", "+", "#", "^", "!", "~", "// ",
        ]),
        payload in "\\PC{0,32}",
        tail in "\\PC{0,24}",
    ) {
        let input = format!("Task {prefix}{payload} {tail}");
        let ctx = ref_ctx();
        if let Ok(parsed) = parse_quick_add(&input, &ctx) {
            prop_assert!(!parsed.title.trim().is_empty());
            for span in &parsed.spans {
                prop_assert!(span.start <= span.end);
                prop_assert!(span.end <= input.len());
                prop_assert!(input.is_char_boundary(span.start));
                prop_assert!(input.is_char_boundary(span.end));
            }
        }
    }
}
