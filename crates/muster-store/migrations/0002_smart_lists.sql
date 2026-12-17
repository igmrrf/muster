-- Muster schema v2: seed the 11 built-in smart lists (SPEC §6.5) as saved views.
-- IDs are fixed so the TUI/CLI can recognise built-ins (muster_core::BUILTIN_SMART_LISTS).
-- INSERT OR IGNORE keeps any pre-existing user view that already uses one of these names.

INSERT OR IGNORE INTO saved_views (id, name, query, layout, group_by, sort_by, pinned_to_home, position) VALUES
    ('0000000000000000000000SV01', 'Next up', 'status:open -status:inbox -status:waiting -status:someday -is:blocked', 'list', NULL, 'urgency', 0, 1.0),
    ('0000000000000000000000SV02', 'Today', 'status:open (due:today or sched:<=today)', 'list', NULL, 'urgency', 0, 2.0),
    ('0000000000000000000000SV03', 'Overdue', 'is:overdue', 'list', NULL, 'due', 0, 3.0),
    ('0000000000000000000000SV04', 'This week', 'status:open (due:<=eow or sched:<=eow)', 'list', NULL, 'due', 0, 4.0),
    ('0000000000000000000000SV05', 'Waiting', 'status:waiting', 'list', NULL, 'position', 0, 5.0),
    ('0000000000000000000000SV06', 'Someday', 'status:someday', 'list', NULL, 'position', 0, 6.0),
    ('0000000000000000000000SV07', 'No due date', 'status:open -status:someday due:none', 'list', NULL, 'urgency', 0, 7.0),
    ('0000000000000000000000SV08', 'Quick wins', 'status:open -is:blocked est:<15m', 'list', NULL, 'urgency', 0, 8.0),
    ('0000000000000000000000SV09', 'Low energy', 'status:open -is:blocked energy:low', 'list', NULL, 'urgency', 0, 9.0),
    ('0000000000000000000000SV10', 'Assigned to me (external)', 'status:open is:assigned', 'list', NULL, 'urgency', 0, 10.0),
    ('0000000000000000000000SV11', 'Recently completed', 'status:done completed:>=-7d', 'list', NULL, 'completed', 0, 11.0);
