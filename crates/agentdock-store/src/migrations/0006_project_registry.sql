-- P2-9a: the project registry. `projects` rows come only from project.registered (INSERT),
-- project.removed (removed_at) and project.policy_tier_changed (policy_tier); a removed project
-- keeps its row so its tasks and its last tier can still be read. policy_tier NULL reads as 2
-- (a row written before this migration, or registered without a tier).
-- Schema version 6 (after P6-3's 0005_task_acceptance.sql).

ALTER TABLE projects ADD COLUMN removed_at TEXT;
ALTER TABLE projects ADD COLUMN policy_tier INTEGER CHECK (policy_tier BETWEEN 0 AND 4);

-- At most one live project per folder; a removed project frees its path. local_path is compared
-- byte for byte (BINARY): the caller canonicalizes it (P2-9b); the projector only refuses the
-- obvious non-canonical forms (lifecycle.rs `looks_canonical_path`).
CREATE UNIQUE INDEX projects_live_path ON projects(local_path) WHERE removed_at IS NULL;
