-- P2-8b: the approval projection keeps approval.requested.request_kind (NULL = permission) and
-- approval.resolved.refusal (NULL = no refusal marker), the read model's Approval.request_kind and
-- Approval.refusal. The store refuses `answered` on a non-question from request_kind; P4-5b reads
-- refusal for the denial limit. Rows written before this migration keep NULL in both, which is
-- what their events say (neither field existed).

ALTER TABLE approvals ADD COLUMN request_kind TEXT;
ALTER TABLE approvals ADD COLUMN refusal TEXT;
