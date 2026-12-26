-- Private candidate cache and attempt fence. The monthly balance remains in
-- app.market_calendar_budget, including all reservations before this migration.
CREATE TABLE app.macro_evidence (
    snapshot_id TEXT PRIMARY KEY CHECK (snapshot_id ~ '^[0-9a-f]{64}$'),
    request_sha256 TEXT NOT NULL CHECK (request_sha256 ~ '^[0-9a-f]{64}$'),
    attempt_id UUID,
    retry_after TIMESTAMPTZ NOT NULL,
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    candidates JSONB CHECK (candidates IS NULL OR jsonb_typeof(candidates) = 'object')
);
