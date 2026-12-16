-- Ticket 08: recurrence series lifecycle & daily rollover (SPEC §6.7, ADR-0003).
-- Executed transactionally by the PRAGMA user_version migration runner.

-- Occurrence date represented by the series' single open instance (drives `fixed` scheduling
-- independently of per-instance date overrides made with "this instance").
ALTER TABLE recurrence_series ADD COLUMN current_occurrence TEXT;

-- Hidden template (JSON `Task` snapshot) cloned into each newly materialised instance.
ALTER TABLE recurrence_series ADD COLUMN template_json TEXT;

-- Lineage for "this and following" splits; the original series is deactivated, never rewritten.
ALTER TABLE recurrence_series ADD COLUMN split_from TEXT REFERENCES recurrence_series(id) ON DELETE SET NULL;

-- ADR-0003 invariant: at most one open (non-terminal, non-deleted) instance per series.
CREATE UNIQUE INDEX idx_tasks_series_single_open
    ON tasks(series_id)
    WHERE series_id IS NOT NULL AND deleted_at IS NULL AND status NOT IN ('done', 'cancelled');

-- Daily rollover candidate scan (§6.7).
CREATE INDEX idx_tasks_rollover
    ON tasks(scheduled_for)
    WHERE series_id IS NULL AND deleted_at IS NULL AND status NOT IN ('done', 'cancelled');
