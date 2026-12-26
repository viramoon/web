CREATE TABLE app.subaccount_execution_audit (
    audit_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idempotency_key text NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 128),
    request_id uuid NOT NULL,
    operator text NOT NULL CHECK (char_length(operator) BETWEEN 1 AND 80),
    auth_via text NOT NULL CHECK (auth_via IN ('bearer', 'session')),
    target_account_id text NOT NULL CHECK (char_length(target_account_id) <= 31),
    target_sub_account_id text NOT NULL DEFAULT '' CHECK (char_length(target_sub_account_id) <= 31),
    action_kind text NOT NULL CHECK (action_kind IN (
        'allocate',
        'bind_dry_run',
        'bind',
        'set_execution_mode',
        'strategy_switch',
        'stop_new_orders'
    )),
    phase text NOT NULL CHECK (phase IN (
        'intent',
        'succeeded',
        'rejected',
        'timeout_unknown',
        'reconciled',
        'replayed'
    )),
    request_sha256 text NOT NULL CHECK (request_sha256 ~ '^[0-9a-f]{64}$'),
    binding_version text CHECK (binding_version IS NULL OR char_length(binding_version) <= 160),
    risk_profile_version text CHECK (risk_profile_version IS NULL OR char_length(risk_profile_version) <= 160),
    fence_version text CHECK (fence_version IS NULL OR char_length(fence_version) <= 160),
    confirmation_metadata jsonb NOT NULL DEFAULT '{}'::jsonb
        CHECK (jsonb_typeof(confirmation_metadata) = 'object'),
    http_status integer CHECK (http_status IS NULL OR (http_status BETWEEN 100 AND 599)),
    outcome_code text NOT NULL CHECK (char_length(outcome_code) BETWEEN 1 AND 64),
    response_snapshot jsonb CHECK (response_snapshot IS NULL OR jsonb_typeof(response_snapshot) = 'object'),
    occurred_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX subaccount_execution_audit_idempotency_idx
    ON app.subaccount_execution_audit (idempotency_key, audit_id DESC);

CREATE INDEX subaccount_execution_audit_target_idx
    ON app.subaccount_execution_audit (target_account_id, target_sub_account_id, audit_id DESC);

CREATE FUNCTION app.forbid_subaccount_execution_audit_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'app.subaccount_execution_audit is append-only';
END;
$$;

CREATE TRIGGER subaccount_execution_audit_append_only
    BEFORE UPDATE OR DELETE ON app.subaccount_execution_audit
    FOR EACH STATEMENT
    EXECUTE FUNCTION app.forbid_subaccount_execution_audit_mutation();
