//! Unit + property tests for the §6.5 query language (`cargo test -p muster-core query`).

use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use proptest::prelude::*;

use super::*;
use crate::entities::{Category, Project, Tag};
use crate::id::{CategoryId, DisplayId, ProjectId, SeriesId, TagId};
use crate::task::{ExternalRef, Task};
use crate::workspace::{Workspace, WorkspaceKind};

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

const TODAY: Date = date(2026, 12, 16); // Wednesday

fn now() -> Timestamp {
    // 2026-12-16T12:00:00Z
    "2026-12-16T12:00:00Z".parse().unwrap()
}

fn ts(raw: &str) -> Timestamp {
    raw.parse().unwrap()
}

struct Fixture {
    workspaces: Vec<Workspace>,
    projects: Vec<Project>,
    categories: Vec<Category>,
    tags: Vec<Tag>,
}

impl Fixture {
    fn new() -> Self {
        let personal =
            Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now()).unwrap();
        let acme =
            Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, now()).unwrap();
        let api = Workspace::new(
            "Api Service",
            "acme/api",
            WorkspaceKind::Product,
            Some(acme.id),
            now(),
        )
        .unwrap();
        let payments = Project {
            id: ProjectId::new(),
            workspace_id: acme.id,
            name: "Payments V2".to_owned(),
            slug: "payments".to_owned(),
            description: String::new(),
            color: None,
            icon: None,
            archived: false,
            position: 1.0,
            created_at: now(),
            updated_at: now(),
        };
        let tech = Category {
            id: CategoryId::new(),
            name: "Technical".to_owned(),
            color: None,
            icon: None,
            position: 1.0,
        };
        let tags = ["review", "area/sub", "area", "backend"]
            .iter()
            .map(|n| Tag {
                id: TagId::new(),
                name: (*n).to_owned(),
                color: None,
            })
            .collect();
        Self {
            workspaces: vec![personal, acme, api],
            projects: vec![payments],
            categories: vec![tech],
            tags,
        }
    }

    fn ws(&self, slug: &str) -> &Workspace {
        self.workspaces.iter().find(|w| w.slug == slug).unwrap()
    }

    fn tag(&self, name: &str) -> TagId {
        self.tags.iter().find(|t| t.name == name).unwrap().id
    }

    fn task(&self, n: u64, title: &str) -> Task {
        let mut t = Task::new(
            DisplayId::new(n).unwrap(),
            title,
            self.ws("personal").id,
            ts("2026-12-01T10:00:00Z"),
        )
        .unwrap();
        t.status = TaskStatus::Todo;
        t
    }

    fn ctx(&self, tasks: &[Task]) -> EvalContext {
        EvalContext::new(
            now(),
            TODAY,
            TimeZone::UTC,
            &self.workspaces,
            &self.projects,
            &self.categories,
            &self.tags,
            tasks,
        )
    }
}

fn ext_ref(provider: &str) -> ExternalRef {
    ExternalRef {
        provider: provider.to_owned(),
        account_id: None,
        id: "org/repo#1".to_owned(),
        url: None,
        synced_at: None,
        remote_status: None,
        remote_mapped: None,
        assigned_to_me: true,
    }
}

fn q(input: &str) -> Query {
    parse_query(input).unwrap_or_else(|e| panic!("`{input}` should parse: {e}"))
}

fn pred(input: &str) -> Predicate {
    match q(input).expr {
        Some(Expr::Pred(p)) => p,
        other => panic!("expected single predicate for `{input}`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

#[test]
fn query_parses_every_comparison_operator() {
    assert_eq!(
        pred("priority:high"),
        Predicate::Priority(CmpOp::Eq, Priority::High)
    );
    assert_eq!(
        pred("priority:>low"),
        Predicate::Priority(CmpOp::Gt, Priority::Low)
    );
    assert_eq!(
        pred("priority:<urgent"),
        Predicate::Priority(CmpOp::Lt, Priority::Urgent)
    );
    assert_eq!(
        pred("priority:>=high"),
        Predicate::Priority(CmpOp::Ge, Priority::High)
    );
    assert_eq!(
        pred("priority:<=2"),
        Predicate::Priority(CmpOp::Le, Priority::Medium)
    );
    assert_eq!(
        pred("est:<30m"),
        Predicate::Estimate(EstMatch::Cmp(CmpOp::Lt, 30))
    );
    assert_eq!(
        pred("est:>=1h30m"),
        Predicate::Estimate(EstMatch::Cmp(CmpOp::Ge, 90))
    );
    assert_eq!(
        pred("due:<=eow"),
        Predicate::Date(
            DateField::Due,
            DateMatch::Cmp(CmpOp::Le, DateValue::EndOfWeek)
        )
    );
    assert_eq!(
        pred("updated:>-2d"),
        Predicate::Date(
            DateField::Updated,
            DateMatch::Cmp(
                CmpOp::Gt,
                DateValue::Offset {
                    amount: -2,
                    unit: OffsetUnit::Day
                }
            )
        )
    );
}

#[test]
fn query_parses_sigils_fields_and_aliases() {
    assert_eq!(pred("@acme"), Predicate::Workspace("acme".into()));
    assert_eq!(pred("ws:@acme"), Predicate::Workspace("acme".into()));
    assert_eq!(
        pred("+payments"),
        Predicate::Project(Some("payments".into()))
    );
    assert_eq!(pred("proj:none"), Predicate::Project(None));
    assert_eq!(pred("#review"), Predicate::Tag(Some("review".into())));
    assert_eq!(
        pred("tag:#area/sub"),
        Predicate::Tag(Some("area/sub".into()))
    );
    assert_eq!(
        pred("^technical"),
        Predicate::Category(Some("technical".into()))
    );
    assert_eq!(pred("cat:none"), Predicate::Category(None));
    assert_eq!(pred("@\"my ws\""), Predicate::Workspace("my ws".into()));
    assert_eq!(pred("status:open"), Predicate::Status(StatusMatch::Open));
    assert_eq!(
        pred("status:in_progress"),
        Predicate::Status(StatusMatch::Is(TaskStatus::InProgress))
    );
    assert_eq!(
        pred("status:blocked"),
        Predicate::Status(StatusMatch::Blocked)
    );
    assert_eq!(pred("is:assigned"), Predicate::Is(IsFlag::Assigned));
    assert_eq!(pred("is:blocked"), Predicate::Is(IsFlag::Blocked));
    assert_eq!(
        pred("ext:github"),
        Predicate::External(ExtMatch::Provider("github".into()))
    );
    assert_eq!(pred("ext:none"), Predicate::External(ExtMatch::None));
    assert_eq!(pred("energy:low"), Predicate::Energy(Energy::Low));
    assert_eq!(pred("text:\"webhook\""), Predicate::Text("webhook".into()));
    assert_eq!(
        pred("\"webhook retry\""),
        Predicate::Text("webhook retry".into())
    );
    assert_eq!(pred("webhook"), Predicate::Text("webhook".into()));
    assert_eq!(
        pred("due:none"),
        Predicate::Date(DateField::Due, DateMatch::None)
    );
    assert_eq!(
        pred("sched:any"),
        Predicate::Date(DateField::Scheduled, DateMatch::Any)
    );
    // Quoted keywords are literal names, not `none`.
    assert_eq!(
        pred("proj:\"none\""),
        Predicate::Project(Some("none".into()))
    );
    // Keys are case-insensitive.
    assert_eq!(pred("STATUS:Open"), Predicate::Status(StatusMatch::Open));
}

#[test]
fn query_spec_examples_parse() {
    for example in [
        "status:open @acme +payments #review due:<=eow -#someday",
        "priority:>=high and (due:today or sched:today)",
        "ext:github is:assigned updated:>-2d",
        "text:\"webhook\"  est:<30m  energy:low",
        "due:tomorrow or due:+1w or due:-3d or due:eom",
    ] {
        q(example);
    }
}

#[test]
fn query_boolean_precedence_and_parentheses() {
    let a = || Expr::Pred(Predicate::Tag(Some("a".into())));
    let b = || Expr::Pred(Predicate::Tag(Some("b".into())));
    let c = || Expr::Pred(Predicate::Tag(Some("c".into())));
    // `and` (explicit or implicit) binds tighter than `or`.
    assert_eq!(
        q("#a or #b #c").expr,
        Some(Expr::Or(vec![a(), Expr::And(vec![b(), c()])]))
    );
    assert_eq!(
        q("#a or #b and #c").expr,
        Some(Expr::Or(vec![a(), Expr::And(vec![b(), c()])]))
    );
    assert_eq!(
        q("(#a or #b) #c").expr,
        Some(Expr::And(vec![Expr::Or(vec![a(), b()]), c()]))
    );
    assert_eq!(
        q("#a AND #b OR #c").expr,
        Some(Expr::Or(vec![Expr::And(vec![a(), b()]), c()]))
    );
    // Negation forms.
    assert_eq!(q("-#a").expr, Some(Expr::Not(Box::new(a()))));
    assert_eq!(q("not #a").expr, Some(Expr::Not(Box::new(a()))));
    assert_eq!(
        q("-(#a or #b)").expr,
        Some(Expr::Not(Box::new(Expr::Or(vec![a(), b()]))))
    );
    assert_eq!(
        q("--#a").expr,
        Some(Expr::Not(Box::new(Expr::Not(Box::new(a())))))
    );
    // Empty query matches everything.
    assert!(q("   ").is_empty());
}

#[test]
fn query_relative_dates_resolve_against_today() {
    let resolve = |s: &str| match pred(&format!("due:{s}")) {
        Predicate::Date(_, DateMatch::Cmp(_, v)) => v.resolve(TODAY).unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(resolve("today"), date(2026, 12, 16));
    assert_eq!(resolve("tomorrow"), date(2026, 12, 17));
    assert_eq!(resolve("yesterday"), date(2026, 12, 15));
    assert_eq!(resolve("eow"), date(2026, 12, 18));
    assert_eq!(resolve("sow"), date(2026, 12, 14));
    assert_eq!(resolve("eom"), date(2026, 12, 31));
    assert_eq!(resolve("som"), date(2026, 12, 1));
    assert_eq!(resolve("-3d"), date(2026, 12, 13));
    assert_eq!(resolve("+1w"), date(2026, 12, 23));
    assert_eq!(resolve("+2m"), date(2027, 2, 16));
    assert_eq!(resolve("2026-01-05"), date(2026, 1, 5));
    // eow is the work-week Friday (§6.1): Friday itself, then next Friday on
    // the weekend.
    let eow = |d| DateValue::EndOfWeek.resolve(d).unwrap();
    assert_eq!(eow(date(2026, 12, 14)), date(2026, 12, 18));
    assert_eq!(eow(date(2026, 12, 18)), date(2026, 12, 18));
    assert_eq!(eow(date(2026, 12, 19)), date(2026, 12, 25));
    assert_eq!(eow(date(2026, 12, 20)), date(2026, 12, 25));
}

#[test]
fn query_eow_agrees_with_quick_add_eow_alias() {
    use crate::quick_add::{QuickAddContext, parse_quick_add};
    // One morning on every weekday of a week: quick-add `due:eow` must land on
    // the date that `due:<=eow` / `due:eow` resolve to (R1-3).
    for day in 14..=20 {
        let today = date(2026, 12, day);
        let now = today
            .at(9, 0, 0, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .unwrap();
        let ctx = QuickAddContext::new(now);
        let parsed = parse_quick_add("Send invoice due:eow", &ctx).unwrap();
        let due_day = parsed.due_at.expect("eow sets a due date").date();
        assert_eq!(
            Some(due_day),
            DateValue::EndOfWeek.resolve(today),
            "eow mismatch on {today}"
        );
    }
}

#[test]
fn query_invalid_inputs_return_typed_errors() {
    let err = |s: &str| parse_query(s).expect_err(s);
    assert!(matches!(
        err("text:\"oops"),
        QueryError::UnterminatedQuote { pos: 6 }
    ));
    assert!(matches!(
        err("(#a or #b"),
        QueryError::UnclosedParen { pos: 1 }
    ));
    assert!(matches!(
        err("#a)"),
        QueryError::UnexpectedCloseParen { pos: 3 }
    ));
    assert!(matches!(err("()"), QueryError::MissingOperand { .. }));
    assert!(matches!(err("#a and"), QueryError::MissingOperand { .. }));
    assert!(matches!(err("#a or"), QueryError::MissingOperand { .. }));
    assert!(matches!(err("-"), QueryError::MissingOperand { .. }));
    assert!(matches!(err("or #a"), QueryError::UnexpectedToken { .. }));
    assert!(matches!(err("colour:red"), QueryError::UnknownField { .. }));
    assert!(matches!(err(":red"), QueryError::UnknownField { .. }));
    assert!(matches!(err("status:"), QueryError::EmptyValue { .. }));
    assert!(matches!(err("@"), QueryError::EmptyValue { .. }));
    assert!(matches!(
        err("status:bogus"),
        QueryError::InvalidValue { .. }
    ));
    assert!(matches!(
        err("priority:>=extreme"),
        QueryError::InvalidValue { .. }
    ));
    assert!(matches!(
        err("due:someday"),
        QueryError::InvalidValue { .. }
    ));
    assert!(matches!(err("est:<soon"), QueryError::InvalidValue { .. }));
    assert!(matches!(err("energy:max"), QueryError::InvalidValue { .. }));
    assert!(matches!(err("is:pinned"), QueryError::InvalidValue { .. }));
    assert!(matches!(
        err("text:\"!!!\""),
        QueryError::InvalidValue { .. }
    ));
    assert!(matches!(
        err("status:>open"),
        QueryError::UnsupportedOperator { .. }
    ));
    assert!(matches!(
        err("due:>none"),
        QueryError::UnsupportedOperator { .. }
    ));
    assert!(matches!(
        err("tag:<x"),
        QueryError::UnsupportedOperator { .. }
    ));
    let deep = format!("{}#a{}", "(".repeat(100), ")".repeat(100));
    assert!(matches!(err(&deep), QueryError::TooDeep { .. }));
    let negs = format!("{}#a", "-".repeat(100));
    assert!(matches!(err(&negs), QueryError::TooDeep { .. }));
    let long = "#a ".repeat(MAX_QUERY_LEN);
    assert!(matches!(err(&long), QueryError::TooLong { .. }));
    // Errors render human-readable messages.
    assert!(
        err("colour:red")
            .to_string()
            .contains("unknown field `colour`")
    );
}

#[test]
fn query_display_is_canonical_and_reparses() {
    for input in [
        "status:open @acme +payments #review due:<=eow -#someday",
        "priority:>=high and (due:today or sched:today)",
        "ext:github is:assigned updated:>-2d",
        "text:\"web \\\"hook\\\"\" est:<30m energy:low",
        "ws:\"my ws\" proj:none tag:none cat:none est:none ext:any",
        "completed:>=-7d created:2026-01-05",
    ] {
        let parsed = q(input);
        let printed = parsed.to_string();
        assert_eq!(
            q(&printed),
            parsed,
            "round-trip of `{input}` via `{printed}`"
        );
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

#[test]
fn query_evaluates_each_predicate_kind() {
    let fx = Fixture::new();
    let mut a = fx.task(1, "Fix webhook retry backoff");
    a.workspace_id = fx.ws("acme/api").id;
    a.project_id = Some(fx.projects[0].id);
    a.category_id = Some(fx.categories[0].id);
    a.tags = vec![fx.tag("review"), fx.tag("area/sub")];
    a.priority = Priority::High;
    a.due_at = Some(ts("2026-12-16T17:00:00Z"));
    a.scheduled_for = Some(date(2026, 12, 18));
    a.estimate_min = Some(20);
    a.energy = Some(Energy::Low);
    a.external_ref = Some(ext_ref("GitHub"));
    a.updated_at = ts("2026-12-15T08:00:00Z");

    let mut b = fx.task(2, "Write quarterly plan");
    b.status = TaskStatus::Waiting;
    b.due_at = Some(ts("2026-12-10T09:00:00Z"));
    b.depends_on = vec![a.id];
    b.series_id = Some(SeriesId::new());
    b.parent_id = Some(a.id);
    b.description = "Draft for the webhooks team".to_owned();

    let mut c = fx.task(3, "Renew passport");
    c.status = TaskStatus::Done;
    c.completed_at = Some(ts("2026-12-14T10:00:00Z"));
    c.defer_until = Some(ts("2026-12-20T09:00:00Z"));

    let tasks = vec![a.clone(), b.clone(), c.clone()];
    let ctx = fx.ctx(&tasks);
    let hits = |input: &str| -> Vec<u64> {
        let query = q(input);
        tasks
            .iter()
            .filter(|t| query.matches(t, &ctx))
            .map(|t| t.display_id.get())
            .collect()
    };

    assert_eq!(hits("status:open"), vec![1, 2]);
    assert_eq!(hits("status:closed"), vec![3]);
    assert_eq!(hits("status:waiting"), vec![2]);
    assert_eq!(hits("status:blocked"), vec![2]);
    assert_eq!(hits("is:blocked"), vec![2]);
    assert_eq!(hits("priority:>=high"), vec![1]);
    assert_eq!(hits("priority:<medium"), vec![2, 3]);
    // Parent workspace rolls up children; child slug matches only itself.
    assert_eq!(hits("@acme"), vec![1]);
    assert_eq!(hits("@ACME/api"), vec![1]);
    assert_eq!(hits("@personal"), vec![2, 3]);
    assert_eq!(hits("+payments"), vec![1]);
    assert_eq!(hits("+\"payments v2\""), vec![1]);
    assert_eq!(hits("proj:none"), vec![2, 3]);
    assert_eq!(hits("#review"), vec![1]);
    assert_eq!(hits("#area"), vec![1], "hierarchical tag prefix");
    assert_eq!(
        hits("#are"),
        Vec::<u64>::new(),
        "prefix must end on a segment"
    );
    assert_eq!(hits("tag:none"), vec![2, 3]);
    assert_eq!(hits("^technical"), vec![1]);
    assert_eq!(hits("due:today"), vec![1]);
    assert_eq!(hits("due:<today"), vec![2]);
    assert_eq!(hits("due:<=eow"), vec![1, 2]);
    assert_eq!(hits("due:none"), vec![3]);
    assert_eq!(
        hits("-due:<today"),
        vec![1, 3],
        "negation includes undated tasks"
    );
    assert_eq!(hits("sched:>today"), vec![1]);
    assert_eq!(hits("updated:>-2d"), vec![1]);
    assert_eq!(hits("completed:>=-7d"), vec![3]);
    assert_eq!(hits("est:<30m"), vec![1]);
    assert_eq!(hits("est:none"), vec![2, 3]);
    assert_eq!(hits("energy:low"), vec![1]);
    assert_eq!(hits("ext:github"), vec![1]);
    assert_eq!(hits("ext:none"), vec![2, 3]);
    assert_eq!(hits("is:assigned"), vec![1]);
    assert_eq!(hits("is:external"), vec![1]);
    assert_eq!(hits("is:overdue"), vec![2]);
    assert_eq!(hits("is:recurring"), vec![2]);
    assert_eq!(hits("is:subtask"), vec![2]);
    assert_eq!(hits("is:deferred"), vec![3]);
    assert_eq!(
        hits("text:\"webhook\""),
        vec![1, 2],
        "title or description, prefix"
    );
    assert_eq!(hits("\"webhook retry\""), vec![1]);
    assert_eq!(
        hits("\"retry webhook\""),
        Vec::<u64>::new(),
        "phrase order matters"
    );
    assert_eq!(hits("webhook -#review"), vec![2]);
    assert_eq!(
        hits("(status:waiting or status:done) -is:deferred"),
        vec![2]
    );
    assert_eq!(
        hits("priority:>=high and (due:today or sched:today)"),
        vec![1]
    );
    assert_eq!(hits(""), vec![1, 2, 3]);
}

#[test]
fn query_text_matching_follows_fts_token_semantics() {
    assert!(text_matches("web", "Fix webhook retry"));
    assert!(text_matches("FIX web", "Fix webhook retry"));
    assert!(!text_matches("hook", "Fix webhook retry"));
    assert!(text_matches("a-b", "a b c"));
    assert!(!text_matches("!!!", "anything"));
    assert_eq!(
        text_tokens("Héllo, wörld_42!"),
        vec!["héllo", "wörld", "42"]
    );
    // P-06: only the in-memory matcher folds; the FTS builders' tokens stay unfolded.
    assert_eq!(
        folded_text_tokens("Héllo, wörld_42!"),
        vec!["hello", "world", "42"]
    );
}

/// Ticket 28 P-06: the in-memory `text:` match (the TUI `/` filter) folds diacritics both ways,
/// including a mark typed as a separate combining code point, and keeps non-Latin scripts.
#[test]
fn p06_text_match_folds_diacritics_both_ways() {
    assert!(text_matches("cafe", "café menu"));
    assert!(text_matches("café", "Cafe menu"));
    assert!(text_matches("CAFÉ me", "cafe\u{301} menu"));
    assert!(text_matches("creme brulee", "Crème brûlée"));
    assert!(text_matches("naive", "naïve plan"));
    assert!(!text_matches("cafe", "coffee"));
    assert_eq!(text_tokens("cafe\u{301} menu"), vec!["café", "menu"]);
    assert_eq!(folded_text_tokens("cafe\u{301} menu"), vec!["cafe", "menu"]);
    assert!(text_matches("istanbul", "İstanbul trip"));
}

/// Ticket 28 P-06 (review-2 R2-1): only Latin letters with one diacritic fold, like FTS5
/// `unicode61` with `remove_diacritics=1`; every other script keeps its distinct letters.
#[test]
fn p06_fold_is_latin_only_like_unicode61() {
    assert_eq!(
        folded_text_tokens("日本語 Ελληνικά"),
        vec!["日本語", "ελληνικά"]
    );
    for (needle, hay) in [
        ("йогурт", "Купить йогурт"),
        ("ελληνικά", "Μάθημα Ελληνικά"),
        ("がっこう", "がっこう に いく"),
        ("회의록", "회의록 정리"),
        ("हिन्दी", "हिन्दी पाठ"),
        ("tiếng việt", "Học tiếng Việt"),
        ("ΜΆΘΗΜΑ", "μάθημα"),
        ("λογοσ", "Λόγος λογος"),
    ] {
        assert!(text_matches(needle, hay), "{needle} in {hay}");
    }
    for (needle, hay) in [
        ("иогурт", "Купить йогурт"),
        ("ελληνικα", "Μάθημα Ελληνικά"),
        ("かっこう", "がっこう に いく"),
        ("tieng", "Học tiếng Việt"),
    ] {
        assert!(!text_matches(needle, hay), "{needle} must not match {hay}");
    }
    // One mark on an ASCII letter folds; two marks (Vietnamese ệ) do not, as in FTS5.
    assert_eq!(folded_text_tokens("Ơn ŞĂ"), vec!["on", "sa"]);
    assert_eq!(folded_text_tokens("Việt"), vec!["việt"]);
}

#[test]
fn query_builtin_smart_lists_have_exact_names_and_parse() {
    let names: Vec<&str> = BUILTIN_SMART_LISTS.iter().map(|d| d.name).collect();
    assert_eq!(
        names,
        [
            "Next up",
            "Today",
            "Overdue",
            "This week",
            "Waiting",
            "Someday",
            "No due date",
            "Quick wins",
            "Low energy",
            "Assigned to me (external)",
            "Recently completed",
        ]
    );
    for def in BUILTIN_SMART_LISTS {
        q(def.query);
        assert!(
            crate::id::SavedViewId::from_str(def.id).is_ok(),
            "{} id",
            def.name
        );
        assert!(is_builtin_smart_list(def.id));
    }
    assert!(!is_builtin_smart_list("01ARZ3NDEKTSV4RRFFQ69G5FAV"));
    assert_eq!(SortKey::from_stored(Some("urgency")), SortKey::Urgency);
    assert_eq!(SortKey::from_stored(Some("bogus")), SortKey::Position);
}

#[test]
fn query_smart_list_semantics_on_fixture() {
    let fx = Fixture::new();
    let mut next = fx.task(1, "Next action");
    next.status = TaskStatus::Next;
    let mut inbox = fx.task(2, "Captured");
    inbox.status = TaskStatus::Inbox;
    let mut quick = fx.task(3, "Quick");
    quick.estimate_min = Some(10);
    quick.energy = Some(Energy::Low);
    quick.due_at = Some(ts("2026-12-18T12:00:00Z")); // Friday = eow
    let mut overdue = fx.task(4, "Late");
    overdue.due_at = Some(ts("2026-12-15T12:00:00Z"));
    let mut sched_today = fx.task(5, "Planned");
    sched_today.scheduled_for = Some(TODAY);
    let mut waiting = fx.task(6, "Waiting on vendor");
    waiting.status = TaskStatus::Waiting;
    let mut someday = fx.task(7, "Learn piano");
    someday.status = TaskStatus::Someday;
    let mut done = fx.task(8, "Shipped");
    done.status = TaskStatus::Done;
    done.completed_at = Some(ts("2026-12-12T12:00:00Z"));
    let mut old_done = fx.task(9, "Ancient");
    old_done.status = TaskStatus::Done;
    old_done.completed_at = Some(ts("2026-11-01T12:00:00Z"));
    let mut assigned = fx.task(10, "Review PR");
    assigned.external_ref = Some(ext_ref("github"));
    let mut blocked = fx.task(11, "Blocked quick");
    blocked.estimate_min = Some(5);
    blocked.depends_on = vec![next.id];

    let tasks = vec![
        next,
        inbox,
        quick,
        overdue,
        sched_today,
        waiting,
        someday,
        done,
        old_done,
        assigned,
        blocked,
    ];
    let ctx = fx.ctx(&tasks);
    let list = |name: &str| -> Vec<u64> {
        let def = BUILTIN_SMART_LISTS.iter().find(|d| d.name == name).unwrap();
        let query = q(def.query);
        tasks
            .iter()
            .filter(|t| query.matches(t, &ctx))
            .map(|t| t.display_id.get())
            .collect()
    };
    assert_eq!(list("Next up"), vec![1, 3, 4, 5, 10]);
    assert_eq!(list("Today"), vec![5]);
    assert_eq!(list("Overdue"), vec![4]);
    assert_eq!(list("This week"), vec![3, 4, 5]);
    assert_eq!(list("Waiting"), vec![6]);
    assert_eq!(list("Someday"), vec![7]);
    assert_eq!(list("No due date"), vec![1, 2, 5, 6, 10, 11]);
    assert_eq!(list("Quick wins"), vec![3]);
    assert_eq!(list("Low energy"), vec![3]);
    assert_eq!(list("Assigned to me (external)"), vec![10]);
    assert_eq!(list("Recently completed"), vec![8]);
}

// ---------------------------------------------------------------------------
// Property tests
// ---------------------------------------------------------------------------

fn arb_name() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("acme".to_owned()),
        Just("acme/api".to_owned()),
        Just("personal".to_owned()),
        Just("payments".to_owned()),
        Just("review".to_owned()),
        Just("area".to_owned()),
        Just("area/sub".to_owned()),
        Just("technical".to_owned()),
        Just("my ws".to_owned()),
        Just("it's; drop".to_owned()),
        "[a-z][a-z0-9_-]{0,6}",
    ]
}

fn arb_op() -> impl Strategy<Value = CmpOp> {
    prop_oneof![
        Just(CmpOp::Eq),
        Just(CmpOp::Gt),
        Just(CmpOp::Lt),
        Just(CmpOp::Ge),
        Just(CmpOp::Le)
    ]
}

fn arb_status() -> impl Strategy<Value = TaskStatus> {
    proptest::sample::select(TaskStatus::ALL.to_vec())
}

fn arb_priority() -> impl Strategy<Value = Priority> {
    proptest::sample::select(vec![
        Priority::None,
        Priority::Low,
        Priority::Medium,
        Priority::High,
        Priority::Urgent,
    ])
}

fn arb_date_value() -> impl Strategy<Value = DateValue> {
    prop_oneof![
        Just(DateValue::Today),
        Just(DateValue::Tomorrow),
        Just(DateValue::Yesterday),
        Just(DateValue::StartOfWeek),
        Just(DateValue::EndOfWeek),
        Just(DateValue::StartOfMonth),
        Just(DateValue::EndOfMonth),
        (
            -60i32..60,
            prop_oneof![
                Just(OffsetUnit::Day),
                Just(OffsetUnit::Week),
                Just(OffsetUnit::Month)
            ]
        )
            .prop_map(|(amount, unit)| DateValue::Offset { amount, unit }),
        (2020i16..2030, 1i8..=12, 1i8..=28)
            .prop_map(|(y, m, d)| DateValue::Absolute(date(y, m, d))),
    ]
}

fn arb_date_field() -> impl Strategy<Value = DateField> {
    prop_oneof![
        Just(DateField::Due),
        Just(DateField::Scheduled),
        Just(DateField::Created),
        Just(DateField::Updated),
        Just(DateField::Completed),
    ]
}

fn arb_predicate() -> impl Strategy<Value = Predicate> {
    prop_oneof![
        prop_oneof![
            Just(StatusMatch::Open),
            Just(StatusMatch::Closed),
            Just(StatusMatch::Blocked),
            arb_status().prop_map(StatusMatch::Is),
        ]
        .prop_map(Predicate::Status),
        (arb_op(), arb_priority()).prop_map(|(o, p)| Predicate::Priority(o, p)),
        arb_name().prop_map(Predicate::Workspace),
        proptest::option::of(arb_name()).prop_map(Predicate::Project),
        proptest::option::of(arb_name()).prop_map(Predicate::Tag),
        proptest::option::of(arb_name()).prop_map(Predicate::Category),
        (
            arb_date_field(),
            prop_oneof![
                Just(DateMatch::None),
                Just(DateMatch::Any),
                (arb_op(), arb_date_value()).prop_map(|(o, v)| DateMatch::Cmp(o, v)),
            ]
        )
            .prop_map(|(f, m)| Predicate::Date(f, m)),
        prop_oneof![
            Just(EstMatch::None),
            Just(EstMatch::Any),
            (arb_op(), 0u32..600).prop_map(|(o, m)| EstMatch::Cmp(o, m)),
        ]
        .prop_map(Predicate::Estimate),
        proptest::sample::select(vec![Energy::Low, Energy::Medium, Energy::High])
            .prop_map(Predicate::Energy),
        prop_oneof![
            Just(ExtMatch::Any),
            Just(ExtMatch::None),
            Just(ExtMatch::Provider("github".into())),
            Just(ExtMatch::Provider("jira".into())),
        ]
        .prop_map(Predicate::External),
        proptest::sample::select(vec![
            IsFlag::Assigned,
            IsFlag::Blocked,
            IsFlag::Overdue,
            IsFlag::External,
            IsFlag::Recurring,
            IsFlag::Subtask,
            IsFlag::Deferred,
        ])
        .prop_map(Predicate::Is),
        prop_oneof![
            Just("webhook".to_owned()),
            Just("webhook retry".to_owned()),
            Just("plan".to_owned()),
            Just("say \"hi\" \\ there".to_owned()),
            "[a-z]{1,5}",
        ]
        .prop_map(Predicate::Text),
    ]
}

fn arb_expr() -> impl Strategy<Value = Expr> {
    arb_predicate()
        .prop_map(Expr::Pred)
        .prop_recursive(4, 24, 4, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 2..4).prop_map(Expr::And),
                proptest::collection::vec(inner.clone(), 2..4).prop_map(Expr::Or),
                inner.prop_map(|e| Expr::Not(Box::new(e))),
            ]
        })
}

fn arb_task(fx: &Fixture) -> impl Strategy<Value = Task> + use<> {
    let ws_ids: Vec<_> = fx.workspaces.iter().map(|w| w.id).collect();
    let proj_ids: Vec<_> = fx.projects.iter().map(|p| p.id).collect();
    let cat_ids: Vec<_> = fx.categories.iter().map(|c| c.id).collect();
    let tag_ids: Vec<_> = fx.tags.iter().map(|t| t.id).collect();
    let titles = vec![
        "Fix webhook retry",
        "Plan quarter",
        "Say hi there",
        "Review webhooks plan",
        "abc",
    ];
    (
        arb_status(),
        arb_priority(),
        proptest::sample::select(ws_ids),
        proptest::option::of(proptest::sample::select(proj_ids)),
        proptest::option::of(proptest::sample::select(cat_ids)),
        proptest::sample::subsequence(tag_ids, 0..3),
        proptest::option::of(-20i64..20),
        proptest::option::of(-20i64..20),
        proptest::option::of(0u32..120),
        proptest::option::of(proptest::sample::select(vec![
            Energy::Low,
            Energy::Medium,
            Energy::High,
        ])),
        proptest::option::of((
            proptest::sample::select(vec!["github", "GitHub", "jira"]),
            any::<bool>(),
        )),
        (proptest::sample::select(titles), any::<bool>()),
    )
        .prop_map(
            |(
                status,
                priority,
                ws,
                proj,
                cat,
                tags,
                due_off,
                sched_off,
                est,
                energy,
                ext,
                (title, recurring),
            )| {
                let mut t = Task::new(DisplayId::new(1).unwrap(), title, ws, now()).unwrap();
                t.status = status;
                t.priority = priority;
                t.project_id = proj;
                t.category_id = cat;
                t.tags = tags;
                t.due_at = due_off.map(|d| {
                    now()
                        .checked_add(jiff::SignedDuration::from_hours(d * 24))
                        .unwrap()
                });
                t.scheduled_for =
                    sched_off.map(|d| TODAY.checked_add(jiff::Span::new().days(d)).unwrap());
                t.estimate_min = est;
                t.energy = energy;
                t.external_ref = ext.map(|(p, assigned)| {
                    let mut r = ext_ref(p);
                    r.assigned_to_me = assigned;
                    r
                });
                if recurring {
                    t.series_id = Some(SeriesId::new());
                }
                if status == TaskStatus::Done {
                    t.completed_at = Some(now());
                }
                t
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn query_parser_never_panics_on_arbitrary_input(input in any::<String>()) {
        let _ = parse_query(&input);
    }

    #[test]
    fn query_parser_never_panics_on_query_shaped_input(
        input in "[-()\"\\\\ :<>=@+#^a-z0-9!./]{0,64}"
    ) {
        let _ = parse_query(&input);
    }

    #[test]
    fn query_display_round_trips(expr in arb_expr()) {
        let query = Query { expr: Some(expr) };
        let printed = query.to_string();
        let reparsed = parse_query(&printed);
        prop_assert_eq!(reparsed, Ok(query), "printed: {}", printed);
    }

    #[test]
    fn query_boolean_algebra_laws_hold(
        a in arb_expr(),
        b in arb_expr(),
        tasks in proptest::collection::vec(arb_task(&Fixture::new()), 1..6),
    ) {
        // Fixture IDs differ between runs of Fixture::new(); evaluation must still not panic and
        // the boolean laws are independent of lookup hits.
        let fx = Fixture::new();
        let ctx = fx.ctx(&tasks);
        for t in &tasks {
            let ea = a.matches(t, &ctx);
            let eb = b.matches(t, &ctx);
            prop_assert_eq!(Expr::Not(Box::new(a.clone())).matches(t, &ctx), !ea);
            prop_assert_eq!(Expr::And(vec![a.clone(), b.clone()]).matches(t, &ctx), ea && eb);
            prop_assert_eq!(Expr::Or(vec![a.clone(), b.clone()]).matches(t, &ctx), ea || eb);
            // De Morgan.
            prop_assert_eq!(
                Expr::Not(Box::new(Expr::And(vec![a.clone(), b.clone()]))).matches(t, &ctx),
                Expr::Or(vec![
                    Expr::Not(Box::new(a.clone())),
                    Expr::Not(Box::new(b.clone())),
                ])
                .matches(t, &ctx)
            );
        }
    }

    #[test]
    fn query_evaluation_is_stable_under_round_trip(
        expr in arb_expr(),
        tasks in proptest::collection::vec(arb_task(&FIXTURE.with(Clone::clone)), 1..6),
    ) {
        FIXTURE.with(|fx| {
            let ctx = fx.ctx(&tasks);
            let query = Query { expr: Some(expr) };
            let reparsed = parse_query(&query.to_string()).unwrap();
            for t in &tasks {
                prop_assert_eq!(query.matches(t, &ctx), reparsed.matches(t, &ctx));
            }
            Ok(())
        })?;
    }
}

thread_local! {
    static FIXTURE: Fixture = Fixture::new();
}

impl Clone for Fixture {
    fn clone(&self) -> Self {
        Self {
            workspaces: self.workspaces.clone(),
            projects: self.projects.clone(),
            categories: self.categories.clone(),
            tags: self.tags.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// is:overdue honours due_has_time (SPEC §6.1)
// ---------------------------------------------------------------------------

/// Evaluate `query` over `tasks` at `now` in `tz` (with `today` derived from `now` in `tz`).
fn hits_at(fx: &Fixture, tasks: &[Task], query: &str, now: Timestamp, tz: &TimeZone) -> Vec<u64> {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let ctx = EvalContext::new(
        now,
        today,
        tz.clone(),
        &fx.workspaces,
        &fx.projects,
        &fx.categories,
        &fx.tags,
        tasks,
    );
    let query = q(query);
    tasks
        .iter()
        .filter(|t| query.matches(t, &ctx))
        .map(|t| t.display_id.get())
        .collect()
}

#[test]
fn query_is_overdue_honours_due_has_time() {
    // Local zone UTC+1: a date-only due on Dec 16 is stored at local midnight = Dec 15 23:00Z.
    let tz = TimeZone::fixed(jiff::tz::offset(1));
    let fx = Fixture::new();
    let mut date_today = fx.task(1, "Date-only due today");
    date_today.due_at = Some(ts("2026-12-15T23:00:00Z"));
    let mut date_yesterday = fx.task(2, "Date-only due yesterday");
    date_yesterday.due_at = Some(ts("2026-12-14T23:00:00Z"));
    let mut timed_past = fx.task(3, "Timed due an hour ago");
    timed_past.due_at = Some(ts("2026-12-16T11:00:00Z"));
    timed_past.due_has_time = true;
    let mut timed_future = fx.task(4, "Timed due later today");
    timed_future.due_at = Some(ts("2026-12-16T13:00:00Z"));
    timed_future.due_has_time = true;
    let mut done_late = fx.task(5, "Closed date-only due yesterday");
    done_late.due_at = Some(ts("2026-12-14T23:00:00Z"));
    done_late.status = TaskStatus::Done;
    let tasks = vec![
        date_today,
        date_yesterday,
        timed_past,
        timed_future,
        done_late,
    ];

    // 13:00 local on Dec 16.
    let noon = ts("2026-12-16T12:00:00Z");
    assert_eq!(hits_at(&fx, &tasks, "is:overdue", noon, &tz), vec![2, 3]);
    assert_eq!(
        hits_at(&fx, &tasks, "due:today", noon, &tz),
        vec![1, 3, 4],
        "date-only due today is in Today, not Overdue"
    );
    let def = BUILTIN_SMART_LISTS
        .iter()
        .find(|d| d.name == "Overdue")
        .unwrap();
    assert_eq!(hits_at(&fx, &tasks, def.query, noon, &tz), vec![2, 3]);

    // Local-midnight boundary: 23:59:59 local on Dec 16 vs 00:00:00 local on Dec 17.
    let before_midnight = ts("2026-12-16T22:59:59Z");
    assert_eq!(
        hits_at(&fx, &tasks, "is:overdue", before_midnight, &tz),
        vec![2, 3, 4]
    );
    let at_midnight = ts("2026-12-16T23:00:00Z");
    assert_eq!(
        hits_at(&fx, &tasks, "is:overdue", at_midnight, &tz),
        vec![1, 2, 3, 4],
        "date-only due becomes overdue at 00:00 local the next day"
    );
    // Same instants in UTC: the Dec 16 date-only due is a Dec 15 date there, so overdue.
    assert_eq!(
        hits_at(&fx, &tasks, "is:overdue", noon, &TimeZone::UTC),
        vec![1, 2, 3]
    );
}

#[test]
fn task_is_overdue_at_matches_spec_rule() {
    let tz = TimeZone::fixed(jiff::tz::offset(1));
    let fx = Fixture::new();
    let mut task = fx.task(1, "Due");
    task.due_at = Some(ts("2026-12-15T23:00:00Z")); // Dec 16 00:00 local
    let at = |raw: &str| {
        let now = ts(raw);
        (now, now.to_zoned_datetime(tz.clone()).date())
    };
    let (now, today) = at("2026-12-16T22:59:59Z");
    assert!(!task.is_overdue_at(now, today, &tz), "date-only, same day");
    let (now, today) = at("2026-12-16T23:00:00Z");
    assert!(task.is_overdue_at(now, today, &tz), "date-only, next day");
    task.due_has_time = true;
    let (now, today) = at("2026-12-15T22:59:59Z");
    assert!(!task.is_overdue_at(now, today, &tz), "timed, before due");
    let (now, today) = at("2026-12-15T23:00:01Z");
    assert!(task.is_overdue_at(now, today, &tz), "timed, after due");
    task.status = TaskStatus::Cancelled;
    assert!(
        !task.is_overdue_at(now, today, &tz),
        "closed tasks are never overdue"
    );
    task.status = TaskStatus::Todo;
    task.due_at = None;
    assert!(!task.is_overdue_at(now, today, &tz), "no due date");
}

/// Ticket 28 P-102: `ext:jira` matches tasks linked through the `atlassian` provider id (how
/// Jira issues are stored), and `ext:atlassian` matches the reverse.
#[test]
fn p102_ext_jira_is_an_alias_of_atlassian() {
    let fx = Fixture::new();
    let mut jira = fx.task(1, "Jira story");
    jira.external_ref = Some(ext_ref("atlassian"));
    let mut legacy = fx.task(2, "Old jira row");
    legacy.external_ref = Some(ext_ref("jira"));
    let mut gh = fx.task(3, "GitHub issue");
    gh.external_ref = Some(ext_ref("github"));
    let tasks = vec![jira, legacy, gh];
    let ctx = fx.ctx(&tasks);
    let hits = |input: &str| -> Vec<u64> {
        let query = q(input);
        tasks
            .iter()
            .filter(|t| query.matches(t, &ctx))
            .map(|t| t.display_id.get())
            .collect()
    };
    assert_eq!(hits("ext:jira"), vec![1, 2]);
    assert_eq!(hits("ext:Jira"), vec![1, 2]);
    assert_eq!(hits("ext:atlassian"), vec![1, 2]);
    assert_eq!(hits("ext:github"), vec![3]);
    assert_eq!(hits("ext:linear"), Vec::<u64>::new());
}
