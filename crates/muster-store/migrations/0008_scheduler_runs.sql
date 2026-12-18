-- 0008: Background scheduler job-run log (SPEC §6.8, §13.2; ADR-0004/0007; ticket 15).
--
-- Every scheduled job run by the lease holder (`muster daemon` or the lease-holding TUI) is
-- claimed here before it starts. The claim is a single conditional INSERT, so even two processes
-- racing for the same job cannot both run it inside one cadence window, and the next lease
-- holder continues the cadence instead of re-running jobs the previous holder just finished.

CREATE TABLE scheduler_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    job         TEXT NOT NULL,
    holder      TEXT NOT NULL,
    pid         INTEGER NOT NULL,
    started_at  TEXT NOT NULL,
    finished_at TEXT,
    outcome     TEXT NOT NULL DEFAULT 'running'
        CHECK (outcome IN ('running', 'ok', 'error', 'skipped')),
    detail      TEXT
);

CREATE INDEX idx_scheduler_runs_job_started ON scheduler_runs(job, started_at);
