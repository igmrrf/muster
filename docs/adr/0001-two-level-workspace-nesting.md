# Two-level workspace nesting with context rollup

Workspaces support an optional `parent_id` capped at two levels (top-level workspace → child workspace, such as `@umbrella` → `@umbrella/api-service`), with no grandchildren. Selecting a parent context rolls up its children, and child workspaces inherit `work_hours` and `ai` privacy settings unless overridden. We rejected both flat-only (cannot group products/services under a company with separate integrations) and arbitrary-depth trees (requires recursive CTEs and complex breadcrumb/inheritance UX).
