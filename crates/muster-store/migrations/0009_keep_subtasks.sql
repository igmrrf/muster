-- Removing a task keeps its subtasks: they become top-level tasks.
--
-- `tasks.parent_id` is ON DELETE CASCADE, and programs up to 0.1.1 delete from `tasks` without
-- releasing the subtasks first. Such a program can still run after an update: a daemon, or a window
-- that stays open. With the trigger in the database it keeps the subtasks as well.
--
-- The number is below 16 on purpose: `user_version` stays the same, so those programs still open
-- the database. The runner applies it to databases that are already past it.
CREATE TRIGGER tasks_keep_subtasks BEFORE DELETE ON tasks BEGIN
    UPDATE tasks SET parent_id = NULL WHERE parent_id = OLD.id;
END;
