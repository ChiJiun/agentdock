-- AgentDock store schema v2 (P8-1b): the facts attention items are derived from
-- (docs/contracts/attention.md; validate_fixtures.py `Replay.task_created`, `task_state_changed`,
-- `task_ack`, `session_created`, `session_state_changed`, `output_limited`, `session_ack`).
-- Attention items themselves are never stored. `sessions.outcome` and `sessions.closed_seq`
-- already exist (v1) and keep their meaning (set when the session goes closed/failed).
--
--   tasks.entered_seq         seq of the event that put the task in its current state
--                             (task.created / task.state_changed)
--   tasks.ack_seq             seq of the latest task.outcome_acknowledged (0 = never)
--   sessions.last_stop        stop reason of the last turn_ended, or 'output_limited'; NULL after
--                             the session went active / awaiting_permission (and before any turn)
--   sessions.limited_turn_id  turn named by the latest session.output_limited{turn_cancelled}
--   sessions.ack_seq          seq of the latest session.result_acknowledged (0 = never)

ALTER TABLE tasks ADD COLUMN entered_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN ack_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN last_stop TEXT;
ALTER TABLE sessions ADD COLUMN limited_turn_id TEXT;
ALTER TABLE sessions ADD COLUMN ack_seq INTEGER NOT NULL DEFAULT 0;

-- Backfill rows projected by a v1 build, from the events they were projected from (the same rules
-- as the projector, `src/projector/apply.rs`; the test `migration_backfills_columns` compares both
-- for every contract fixture). On a new database these statements touch no row.
-- Precondition: one authority per database. The subqueries compare `seq` without filtering on
-- `authority_id`, which is only meaningful because the store writes a single authority
-- (`Tx::append` rejects any other `authority_id`, src/append.rs). A multi-authority store must
-- bound every subquery by `authority_id` first.

UPDATE tasks SET
  entered_seq = COALESCE((SELECT MAX(e.seq) FROM events e
    WHERE e.task_id = tasks.task_id AND e.type IN ('task.created', 'task.state_changed')), 0),
  ack_seq = COALESCE((SELECT MAX(e.seq) FROM events e
    WHERE e.task_id = tasks.task_id AND e.type = 'task.outcome_acknowledged'), 0);

UPDATE sessions SET
  ack_seq = COALESCE((SELECT MAX(e.seq) FROM events e
    WHERE e.session_id = sessions.session_id AND e.type = 'session.result_acknowledged'), 0),
  limited_turn_id = (SELECT json_extract(e.envelope_json, '$.payload.turn_id') FROM events e
    WHERE e.session_id = sessions.session_id AND e.type = 'session.output_limited'
      AND json_extract(e.envelope_json, '$.payload.action') = 'turn_cancelled'
    ORDER BY e.seq DESC LIMIT 1),
  -- The latest state change that sets or clears last_stop decides it; a turn_ended cancel is
  -- 'output_limited' when the output limit that cancelled a turn before it named this turn
  -- (`IS`: NULL equals NULL, like the validator's `None == None`).
  last_stop = (SELECT CASE
      WHEN json_extract(e.envelope_json, '$.payload.trigger') = 'turn_ended' THEN
        CASE WHEN json_extract(e.envelope_json, '$.payload.stop_reason') = 'cancelled'
          AND (SELECT json_extract(o.envelope_json, '$.payload.turn_id') FROM events o
               WHERE o.session_id = e.session_id AND o.type = 'session.output_limited'
                 AND json_extract(o.envelope_json, '$.payload.action') = 'turn_cancelled'
                 AND o.seq < e.seq
               ORDER BY o.seq DESC LIMIT 1) IS json_extract(e.envelope_json, '$.payload.turn_id')
        THEN 'output_limited'
        ELSE json_extract(e.envelope_json, '$.payload.stop_reason') END
      ELSE NULL END
    FROM events e
    WHERE e.session_id = sessions.session_id AND e.type = 'session.state_changed'
      AND (json_extract(e.envelope_json, '$.payload.trigger') = 'turn_ended'
           OR json_extract(e.envelope_json, '$.payload.to') IN ('active', 'awaiting_permission'))
    ORDER BY e.seq DESC LIMIT 1);
