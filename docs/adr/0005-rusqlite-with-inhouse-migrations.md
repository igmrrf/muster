# rusqlite with WAL mode and in-house user_version migrations

Muster uses `rusqlite` (with `bundled` SQLite, FTS5, and `jiff` support) over `sqlx`, keeping `muster-store` strictly synchronous and free of Tokio. SQLite runs in WAL mode (`journal_mode=WAL`, `busy_timeout=5000`, `foreign_keys=ON`, `synchronous=NORMAL`): async processes (TUI and daemon) offload DB work to a dedicated writer/worker thread or `spawn_blocking` so the UI never blocks on disk I/O, while local CLI commands (`mr add/ls/done/today`) open SQLite directly on the main thread with zero Tokio startup overhead. Schema migrations run via an in-house ~50-line `PRAGMA user_version` runner rather than `sqlx`, `refinery`, or `rusqlite_migration`: `sqlx` adds async/compile-time overhead with no local benefit and conflicts with `rusqlite 0.44` (`libsqlite3-sys`), while `rusqlite_migration` and `refinery` do not support `rusqlite 0.44`.

## Applied-version tracking (ticket 28, P-08)

Parallel feature branches reserve migration slots, and they merge in any order, so a lower slot
can land after a higher one. `PRAGMA user_version` alone would then skip the lower slot on every
database already past it. The runner therefore also records each applied migration in its own
bookkeeping table `schema_migrations (version, name, applied_at)` (created by the runner, not a
numbered migration) and applies every registered migration that is not recorded, in ascending
order, even below `user_version`. `user_version` keeps the highest applied version and never
moves backwards; a database newer than the binary still fails with `UnsupportedSchemaVersion`.

A database migrated before the table existed is backfilled once with every registered version
up to its `user_version` (the old rule). A dev or sandbox database that already skipped a slot
under the old runner is not repaired by this: recreate it, or apply the missing slot by hand.
