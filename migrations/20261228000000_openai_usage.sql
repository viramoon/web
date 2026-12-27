-- Aggregate both callers by UTC request day. Historical reservations cannot
-- establish usage, so no rows are seeded from the monthly budget ledger.
CREATE TABLE app.openai_daily_usage (
    day DATE PRIMARY KEY,
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    measured BIGINT NOT NULL DEFAULT 0 CHECK (measured >= 0),
    input_tokens BIGINT NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    cached_input_tokens BIGINT NOT NULL DEFAULT 0 CHECK (cached_input_tokens BETWEEN 0 AND input_tokens),
    output_tokens BIGINT NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    search_calls BIGINT NOT NULL DEFAULT 0 CHECK (search_calls >= 0),
    estimated_microusd BIGINT NOT NULL DEFAULT 0 CHECK (estimated_microusd >= 0),
    -- Only explicit credit_balance_exhausted responses qualify.
    exhausted BIGINT NOT NULL DEFAULT 0 CHECK (exhausted >= 0),
    CHECK (measured <= attempts - exhausted)
);

CREATE VIEW app.openai_usage_30d AS
WITH days AS (
    SELECT (CURRENT_TIMESTAMP AT TIME ZONE 'UTC')::date - days_ago AS day
    FROM generate_series(1, 30) AS series(days_ago)
)
SELECT days.day, u.attempts, u.measured, u.exhausted,
       u.attempts - u.measured - u.exhausted AS unknown_attempts,
       u.input_tokens, u.cached_input_tokens, u.output_tokens, u.search_calls,
       CASE WHEN u.measured > 0 OR u.attempts = u.exhausted THEN u.estimated_microusd END AS estimated_microusd,
       CASE WHEN u.measured > 0 OR u.attempts = u.exhausted THEN u.estimated_microusd * 0.000001 END AS estimated_usd
FROM days
LEFT JOIN app.openai_daily_usage AS u USING (day)
ORDER BY days.day;

-- Clear the old wait-until-next-month marker once. Keep the last cached feed
-- and its stale status. Only future provider responses may set this flag.
UPDATE app.market_calendar_external
SET next_pull_at = '-infinity', outcome = 'failed', attempt_id = NULL
WHERE outcome = 'budget_exhausted';
