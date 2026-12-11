CREATE TABLE app.market_calendar_external (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    events JSONB NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(events) = 'array'),
    fetched_at TIMESTAMPTZ,
    next_pull_at TIMESTAMPTZ NOT NULL DEFAULT '-infinity',
    attempt_id UUID,
    outcome TEXT NOT NULL DEFAULT 'never'
        CHECK (outcome IN ('never', 'ready', 'failed', 'budget_exhausted'))
);

CREATE TABLE app.market_calendar_budget (
    month_start DATE PRIMARY KEY CHECK (EXTRACT(DAY FROM month_start) = 1),
    reserved_microusd BIGINT NOT NULL CHECK (reserved_microusd BETWEEN 0 AND 100000000)
);
