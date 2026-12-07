-- Canonical consent.v1 records from the CMP (PCH_CONSENT_MODE=canonical).
-- Append-only, like consent_events: one row per (subject, revision). A
-- revision lower than (or equal to, with different content) the newest one
-- held is rejected, never stored.
CREATE TABLE consent_records (
    id               uuid PRIMARY KEY,
    tenant_id        uuid NOT NULL,
    subject_id       text NOT NULL,
    consent_id       text NOT NULL,
    consent_revision bigint NOT NULL CHECK (consent_revision >= 1),
    status           text NOT NULL,
    record           jsonb NOT NULL,
    received_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, subject_id, consent_revision)
);

-- Which profile a CMP subject belongs to. The only mutable consent table:
-- an identity merge re-points the merged profile's subjects to the surviving
-- profile, so that profile is checked against every subject's latest record
-- (the most restrictive wins) and a merge can never widen consent.
CREATE TABLE consent_subjects (
    tenant_id   uuid NOT NULL,
    subject_id  text NOT NULL,
    profile_id  uuid NOT NULL,
    linked_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, subject_id)
);

CREATE INDEX consent_subjects_profile_idx ON consent_subjects (tenant_id, profile_id);
