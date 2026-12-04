-- AgentDock store schema v4 (P3-10b): the session's launch snapshot and its permission request
-- count (schema `Session.config_snapshot`, `Session.permission_requests_received`).
--
--   sessions.config_snapshot_json          payload of the session's latest session.config_reported
--                                          (NULL: none yet)
--   sessions.permission_requests_received  number of approval.requested{source: acp_permission}
--                                          of the session
--
-- Precondition of the backfill: one authority per database (the store writes a single authority,
-- `Tx::append` rejects any other `authority_id`, src/append.rs), so `seq` orders every event.

ALTER TABLE sessions ADD COLUMN config_snapshot_json TEXT CHECK (config_snapshot_json IS NULL OR json_valid(config_snapshot_json));
ALTER TABLE sessions ADD COLUMN permission_requests_received INTEGER NOT NULL DEFAULT 0 CHECK (permission_requests_received >= 0);

-- Rows projected by an earlier build (v1 to v3), from the events they were projected from (the
-- same rules as the projector, `src/projector/apply.rs`). On a new database these statements
-- touch no row.
UPDATE sessions SET
  config_snapshot_json = (SELECT json_extract(e.envelope_json, '$.payload') FROM events e
    WHERE e.session_id = sessions.session_id AND e.type = 'session.config_reported'
    ORDER BY e.seq DESC LIMIT 1),
  permission_requests_received = (SELECT COUNT(*) FROM events e
    WHERE e.session_id = sessions.session_id AND e.type = 'approval.requested'
      AND json_extract(e.envelope_json, '$.payload.source') = 'acp_permission');
