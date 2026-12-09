-- Retention plans applied (`api retention`). Counts only: no profile ids,
-- identities or payloads.
CREATE TABLE retention_runs (
    id            uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    target        text NOT NULL,
    action        text NOT NULL,
    rule_id       text,
    cutoff        timestamptz NOT NULL,
    rows_affected bigint NOT NULL,
    at            timestamptz NOT NULL DEFAULT now()
);
