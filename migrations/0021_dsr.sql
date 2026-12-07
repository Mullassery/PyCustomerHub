-- Data-subject requests (PyDSR dsr-task.v1).
--
-- erased_identities: identity hashes of erased people (the same peppered
-- hashes identity_nodes uses, never raw values). The worker drops any event
-- that carries one, so an erased person is not recreated by a later event,
-- an SDK retry or a source replay.
CREATE TABLE erased_identities (
    tenant_id   uuid NOT NULL,
    namespace   text NOT NULL,
    value_hash  text NOT NULL,
    request_id  text NOT NULL,
    erased_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, namespace, value_hash)
);

-- Art. 18 restriction ('all') and Art. 21 objection (e.g. 'direct_marketing').
-- Checked by the consent gate before any activation or journey send.
CREATE TABLE processing_restrictions (
    tenant_id   uuid NOT NULL,
    profile_id  uuid NOT NULL,
    scope       text NOT NULL,
    request_id  text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, profile_id, scope)
);

-- What was done for each task. Ids and codes only, no personal data.
CREATE TABLE dsr_task_log (
    id            uuid PRIMARY KEY,
    tenant_id     uuid NOT NULL,
    request_id    text NOT NULL,
    task_id       text NOT NULL,
    request_type  text NOT NULL,
    outcome       text NOT NULL,
    detail        text,
    profiles      integer NOT NULL DEFAULT 0,
    created_at    timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX dsr_task_log_request_idx ON dsr_task_log (tenant_id, request_id, created_at);
