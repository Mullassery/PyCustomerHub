-- Merge policy across sources (Section 10).
--
-- `source_type` lets a policy name a group of sources (`@crm`, `@streaming`)
-- instead of every SDK and connector. Rows written before this column existed
-- get '' and are matched by source name only.
ALTER TABLE profile_field_provenance
    ADD COLUMN source_type text NOT NULL DEFAULT '';

-- Every time two sources disagree on a field, whichever side wins. Nothing
-- reads this to build a profile; it exists so a team can see where the CRM
-- and the web/mobile streams disagree and tune the policy, and so a losing
-- value is never silently gone.
CREATE TABLE profile_field_conflicts (
    id                   uuid PRIMARY KEY,
    tenant_id            uuid NOT NULL,
    profile_id           uuid NOT NULL,
    mixin_key            text NOT NULL,
    field_path           text NOT NULL,
    winning_value        jsonb NOT NULL,
    winning_source       text NOT NULL,
    winning_observed_at  timestamptz NOT NULL,
    losing_value         jsonb NOT NULL,
    losing_source        text NOT NULL,
    losing_observed_at   timestamptz NOT NULL,
    applied_policy       text NOT NULL,
    -- 'ingest': an event disagreed with the current value.
    -- 'profile_merge': two profiles became one (e.g. an anonymous session
    -- was identified) and held different values.
    reason               text NOT NULL CHECK (reason IN ('ingest', 'profile_merge')),
    created_at           timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX profile_field_conflicts_profile_idx
    ON profile_field_conflicts (tenant_id, profile_id, created_at DESC);
CREATE INDEX profile_field_conflicts_field_idx
    ON profile_field_conflicts (tenant_id, mixin_key, field_path);

-- Re-pointing a merged profile's events and audience memberships.
CREATE INDEX IF NOT EXISTS events_tenant_profile_idx ON events (tenant_id, profile_id);
