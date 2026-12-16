-- 0004: Focus sessions, single active timer invariant, and notification de-duplication
-- (SPEC §6.8, §11 #1, #2; ticket 10).

-- ---------------------------------------------------------------------------
-- Single active timer: at most one `time_entries` row may have `end_at IS NULL`.
-- Close any legacy extra running rows (keeping the most recently started) before
-- adding the unique partial index.
-- ---------------------------------------------------------------------------

UPDATE time_entries
SET end_at = start_at
WHERE end_at IS NULL
  AND id NOT IN (
      SELECT id FROM time_entries
      WHERE end_at IS NULL
      ORDER BY start_at DESC, id DESC
      LIMIT 1
  );

DROP INDEX IF EXISTS idx_time_entries_running;
CREATE UNIQUE INDEX idx_time_entries_single_running
    ON time_entries((end_at IS NULL)) WHERE end_at IS NULL;
CREATE INDEX idx_time_entries_start_at ON time_entries(start_at);

-- ---------------------------------------------------------------------------
-- Focus / Pomodoro sessions. Logged work time lives in `time_entries`
-- (source = 'focus', one row per un-paused segment); this table holds the
-- countdown state so a session survives TUI exit, crashes, and restarts.
-- ---------------------------------------------------------------------------

CREATE TABLE focus_sessions (
    id               TEXT PRIMARY KEY NOT NULL,
    task_id          TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    kind             TEXT NOT NULL CHECK (kind IN ('work', 'short_break', 'long_break')),
    planned_secs     INTEGER NOT NULL CHECK (planned_secs > 0),
    -- Completed work sessions in the current Pomodoro cycle before this session started.
    cycle_index      INTEGER NOT NULL DEFAULT 0 CHECK (cycle_index >= 0),
    started_at       TEXT NOT NULL,
    -- Start of the current un-paused segment; NULL while paused.
    segment_start    TEXT,
    -- Seconds accumulated by previously closed segments (paused time excluded).
    accumulated_secs INTEGER NOT NULL DEFAULT 0 CHECK (accumulated_secs >= 0),
    ended_at         TEXT,
    completed        INTEGER NOT NULL DEFAULT 0 CHECK (completed IN (0, 1))
);

CREATE INDEX idx_focus_sessions_task_id ON focus_sessions(task_id);
CREATE UNIQUE INDEX idx_focus_sessions_single_active
    ON focus_sessions((ended_at IS NULL)) WHERE ended_at IS NULL;

-- ---------------------------------------------------------------------------
-- Delivered notification keys, so reminders fire once across restarts and
-- across concurrent processes sharing the database.
-- ---------------------------------------------------------------------------

CREATE TABLE notification_log (
    key      TEXT PRIMARY KEY NOT NULL,
    kind     TEXT NOT NULL,
    fired_at TEXT NOT NULL
);

CREATE INDEX idx_notification_log_fired_at ON notification_log(fired_at);
