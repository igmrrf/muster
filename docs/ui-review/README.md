# UI review and onboarding redesign (logged for later)

Logged 2026-12-22. Nothing here is implemented or scheduled yet.
Reviews were made against commit `d3b04e7`. Capture files named in the reports were temporary and are not in the repo.

| Topic | Log | State |
|---|---|---|
| Onboarding redesign | [onboarding.md](onboarding.md) | Seven steps approved; other details proposed |
| Checklist and guided tour | [onboarding.md](onboarding.md#checklist-and-tour) | Requested; design proposed |
| Home | [home.md](home.md) | Reviewed; fixes not yet approved |
| Feeds and Trends, shared selection style | [feeds.md](feeds.md) | Reviewed; fixes not yet approved |
| Today, Inbox, Tasks, Projects, Calendar, planner, triage | [work.md](work.md) | Reviewed; fixes not yet approved |
| Settings, reviews, focus, overlays | [rest.md](rest.md) | Reviewed; fixes not yet approved |


## Combined priorities (proposed)

1. **One visible selection style for every list.** All four reviews found this. The selected row is 1.09-1.30:1
   against the background in the RGB themes, and 1.00:1 in `rail` tiles and popups. Root causes: `selected_style()`
   (`theme.rs:285`), `base_style()` used inside `surface` panels, and truncation in `rgb_to_ansi256` (`theme.rs:632`).
   Exact tokens are in [feeds.md](feeds.md). They are calculated, not yet rendered.
2. **Functional bugs found on the way.**
   - Below 160 columns, `tab` in Tasks focuses a detail pane that is not drawn, so most keys stop working ([work.md](work.md), W3).
   - The planner says "Nothing to plan" when the due tasks are still in the inbox ([rest.md](rest.md), R-3).
   - Settings offers `catppuccin`, which silently loads dusk ([rest.md](rest.md)).
   - The Inbox count includes snoozed tasks that the list hides ([work.md](work.md), W7).
3. **Home:** new default layout with an Inbox tile, and tile heights that follow content ([home.md](home.md)).
4. **Long rows** lose due date, priority and workspace without an ellipsis ([work.md](work.md), W4).
5. **Onboarding**, then **checklist and tour** ([onboarding.md](onboarding.md)).
