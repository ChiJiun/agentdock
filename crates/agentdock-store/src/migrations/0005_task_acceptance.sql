-- P6-3: tasks.acceptance_json, the checklist of the task's latest task.acceptance_recorded (P2-8c;
-- the event carries the whole list). NULL = the task has no checklist. Read by the acceptance
-- commands and the T28 / T29 guard (AcceptanceService::unverified) without replaying events.
--
-- File number 0005: 0004 is taken by P3-10b (PR #126, session config). The version in MIGRATIONS
-- is the next free one when this file merges (CONVENTIONS / tasks README "Shared files").

ALTER TABLE tasks ADD COLUMN acceptance_json TEXT;

-- Backfill rows projected by an earlier build, from the events they were projected from (the same
-- rule as src/projector/apply.rs). On a new database this touches no row. One authority per
-- database (see 0002_attention_columns.sql), so `seq` orders the task's events.
UPDATE tasks SET acceptance_json = (
  SELECT json_extract(e.envelope_json, '$.payload.checklist') FROM events e
  WHERE e.task_id = tasks.task_id AND e.type = 'task.acceptance_recorded'
  ORDER BY e.seq DESC LIMIT 1
);
