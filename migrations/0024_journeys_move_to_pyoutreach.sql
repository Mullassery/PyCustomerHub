-- Journeys now run only in PyOutreach. The engine here was temporary.
--
-- Removing its tables would destroy data, so this stops if they hold any.
DO $$
DECLARE
    t text;
    used boolean;
BEGIN
    FOREACH t IN ARRAY ARRAY['journeys', 'journey_runs', 'messages_sent', 'message_templates', 'channels', 'contact_policies'] LOOP
        EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I)', t) INTO used;
        IF used THEN
            RAISE EXCEPTION 'PyCustomerHub no longer runs journeys, and table "%" still has data', t
                USING HINT = 'Let running journeys finish on the previous version, save what you need (api config-export, pg_dump), rebuild the journeys in PyOutreach, empty the tables, and start again. See docs/PYOUTREACH.md.';
        END IF;
    END LOOP;
END $$;

DROP TABLE messages_sent, contact_policies, journey_run_events, journey_runs, journeys, message_templates, channels;

-- What PyOutreach has to be told. Triggers write here in the transaction that
-- makes the change, so a crash cannot lose a notice. The worker sends each
-- one and deletes it. Nothing is written unless PyOutreach is connected.
CREATE TABLE outreach_settings (
    only_row  boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    enabled   boolean NOT NULL
);
INSERT INTO outreach_settings (enabled) VALUES (false);

CREATE TABLE outreach_outbox (
    id               uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    seq              bigint GENERATED ALWAYS AS IDENTITY,
    tenant_id        uuid NOT NULL,
    profile_id       uuid NOT NULL,
    message          jsonb NOT NULL,
    attempts         integer NOT NULL DEFAULT 0,
    next_attempt_at  timestamptz NOT NULL DEFAULT now(),
    -- Set when PyOutreach refused the notice for good.
    failed_at        timestamptz,
    last_error       text,
    created_at       timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX outreach_outbox_due_idx ON outreach_outbox (next_attempt_at) WHERE failed_at IS NULL;
CREATE INDEX outreach_outbox_profile_idx ON outreach_outbox (tenant_id, profile_id);

CREATE FUNCTION outreach_enqueue(tenant uuid, profile uuid, kind text, fields jsonb) RETURNS void LANGUAGE sql AS $$
    INSERT INTO outreach_outbox (tenant_id, profile_id, message)
    SELECT tenant, profile, jsonb_build_object('type', kind, 'tenant_id', tenant, 'profile_id', profile) || fields
    WHERE (SELECT enabled FROM outreach_settings);
$$;

CREATE FUNCTION outreach_on_event() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM outreach_enqueue(NEW.tenant_id, NEW.profile_id, 'event.resolved', jsonb_build_object('event',
        jsonb_build_object('event_id', NEW.id, 'event_type', NEW.event_type, 'timestamp', NEW.occurred_at, 'data', NEW.data)));
    RETURN NULL;
END $$;
CREATE TRIGGER outreach_event AFTER INSERT ON events FOR EACH ROW EXECUTE FUNCTION outreach_on_event();

CREATE FUNCTION outreach_on_membership() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM outreach_enqueue(NEW.tenant_id, NEW.profile_id, 'audience.' || NEW.kind,
        jsonb_build_object('audience_id', NEW.audience_id, 'occurred_at', NEW.created_at));
    RETURN NULL;
END $$;
CREATE TRIGGER outreach_membership AFTER INSERT ON audience_membership_events
    FOR EACH ROW EXECUTE FUNCTION outreach_on_membership();

CREATE FUNCTION outreach_on_merge() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM outreach_enqueue(NEW.tenant_id, NEW.profile_id, 'profile.merged',
        jsonb_build_object('merged_profile_id', NEW.previous_profile_id));
    RETURN NULL;
END $$;
CREATE TRIGGER outreach_merge AFTER INSERT ON identity_audit
    FOR EACH ROW WHEN (NEW.kind = 'merged') EXECUTE FUNCTION outreach_on_merge();

-- The other route: PyReverseETL reads this view and syncs new rows to
-- PyOutreach. ids and times are text because PyReverseETL reads native uuid
-- columns as null.
CREATE VIEW pyoutreach_audience_changes AS
SELECT id::text          AS id,
       tenant_id::text   AS tenant_id,
       audience_id::text AS audience_id,
       profile_id::text  AS profile_id,
       kind,
       to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at
FROM audience_membership_events;
