use crate::{
    ErrorBody, ErrorDetail, ErrorLocation,
    circuit::Circuit,
    config::{ConfigError, FinanceConfig},
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use finance_client::{
    apis::{
        Error,
        configuration::Configuration,
        default_api::{self, ReadyError},
        jobs_api, market_options_demand_api, option_flow_stream_api,
    },
    models,
};
use serde::Serialize;
use serde_json::value::RawValue;
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use utoipa::ToSchema;

#[derive(Clone, Serialize, ToSchema)]
pub struct FinanceStatus {
    pub ok: bool,
    pub latency_ms: u64,
    /// Research circuit label kept for existing clients; equals `circuits.research.phase`.
    pub circuit: String,
    pub circuits: FinanceCircuits,
}

/// Phase of one finance route-group circuit breaker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CircuitPhase {
    Closed,
    Open,
    HalfOpen,
}

/// Snapshot of one circuit: phase plus consecutive unreachable outcomes since the last success.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct CircuitStatus {
    pub phase: CircuitPhase,
    pub consecutive_failures: u32,
}

impl From<&Circuit> for CircuitStatus {
    fn from(circuit: &Circuit) -> Self {
        let (label, consecutive_failures) = circuit.snapshot();
        let phase = match label {
            "open" => CircuitPhase::Open,
            "half_open" => CircuitPhase::HalfOpen,
            _ => CircuitPhase::Closed,
        };
        Self {
            phase,
            consecutive_failures,
        }
    }
}

/// Independent circuits for research jobs, market reads, private accounts and the live radar.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct FinanceCircuits {
    pub research: CircuitStatus,
    pub market: CircuitStatus,
    pub accounts: CircuitStatus,
    pub radar: RadarCircuitStatus,
}

/// Radar circuit. Without a dedicated radar socket radar reads share the market circuit.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct RadarCircuitStatus {
    pub phase: CircuitPhase,
    pub consecutive_failures: u32,
    /// True when radar reads use a dedicated Unix socket and their own circuit.
    pub independent: bool,
}

pub struct Fault {
    pub status: StatusCode,
    detail: ErrorDetail,
    transient: bool,
}

impl Fault {
    fn new(status: StatusCode, code: &str, message: &str, transient: bool) -> Self {
        Self {
            status,
            detail: ErrorDetail::new(code, message),
            transient,
        }
    }

    fn unavailable() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "finance_unavailable",
            "Finance is unavailable",
            true,
        )
    }

    fn timeout() -> Self {
        Self::new(
            StatusCode::GATEWAY_TIMEOUT,
            "finance_timeout",
            "Finance request timed out",
            true,
        )
    }

    pub(crate) fn invalid_response() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "finance_invalid_response",
            "Invalid finance response",
            true,
        )
    }

    pub(crate) fn stream_transport(error: reqwest::Error) -> Self {
        Self::upstream(Error::<()>::Reqwest(error))
    }

    pub(crate) fn stream_status(status: StatusCode) -> Self {
        match status {
            StatusCode::BAD_REQUEST => Self::new(
                status,
                "finance_request_rejected",
                "Finance rejected the stream request",
                false,
            ),
            StatusCode::SERVICE_UNAVAILABLE => Self::unavailable(),
            StatusCode::GATEWAY_TIMEOUT => Self::timeout(),
            _ => Self::invalid_response(),
        }
    }

    pub(crate) fn upstream<E>(err: Error<E>) -> Self {
        match err {
            Error::Reqwest(e) if e.is_timeout() => Self::timeout(),
            Error::Reqwest(e) if e.is_connect() => Self::unavailable(),
            Error::ResponseError(r) if r.status.is_client_error() => {
                let parsed = serde_json::from_str::<models::ErrorBody>(&r.content).ok();
                if let Some(error) = parsed {
                    let error = error.error;
                    Self {
                        status: r.status,
                        detail: ErrorDetail {
                            code: error.code,
                            message: error.message,
                            path: error.path.flatten(),
                            location: error.location.flatten().map(|location| ErrorLocation {
                                line: location.line,
                                column: location.column,
                            }),
                        },
                        transient: false,
                    }
                } else {
                    Self::new(
                        r.status,
                        "finance_request_rejected",
                        "Finance rejected the request",
                        false,
                    )
                }
            }
            Error::ResponseError(r) if r.status == StatusCode::SERVICE_UNAVAILABLE => {
                Self::unavailable()
            }
            Error::ResponseError(r) if r.status == StatusCode::GATEWAY_TIMEOUT => Self::timeout(),
            Error::Serde(_) => Self::invalid_response(),
            _ => Self::new(
                StatusCode::BAD_GATEWAY,
                "finance_upstream_error",
                "Finance request failed",
                true,
            ),
        }
    }

    fn subscription_demand<E>(error: Error<E>) -> Self {
        match error {
            Error::ResponseError(response) if response.status == StatusCode::BAD_REQUEST => {
                Self::new(
                    StatusCode::BAD_REQUEST,
                    "subscription_demand_invalid",
                    "Finance rejected the saved subscription demand",
                    false,
                )
            }
            Error::ResponseError(response) if !response.status.is_server_error() => {
                Self::invalid_response()
            }
            error => Self::upstream(error),
        }
    }

    pub fn write_error(self) -> Self {
        self.with_timeout_hint(
            "Submission outcome unknown; query by Idempotency-Key before retrying",
        )
    }

    pub(crate) fn with_timeout_hint(mut self, hint: &str) -> Self {
        if self.status == StatusCode::GATEWAY_TIMEOUT {
            self.detail.message = hint.into();
        }
        self
    }

    pub(crate) fn code(&self) -> &str {
        &self.detail.code
    }

    fn subaccount_upstream<E>(err: Error<E>) -> Self {
        match err {
            Error::Reqwest(e) if e.is_timeout() => Self::timeout(),
            Error::Reqwest(e) if e.is_connect() => Self::unavailable(),
            Error::ResponseError(r) => match r.status {
                StatusCode::SERVICE_UNAVAILABLE => {
                    let code = serde_json::from_str::<models::ErrorBody>(&r.content)
                        .ok()
                        .map(|b| b.error.code);
                    if code.as_deref() == Some("subaccounts_disabled") {
                        Self::new(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "subaccounts_disabled",
                            "Private sub-accounts API is disabled on finance",
                            false,
                        )
                    } else {
                        Self::unavailable()
                    }
                }
                StatusCode::GATEWAY_TIMEOUT => Self::timeout(),
                status @ (StatusCode::BAD_REQUEST
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::CONFLICT) => {
                    let upstream_code = serde_json::from_str::<models::ErrorBody>(&r.content)
                        .ok()
                        .map(|b| b.error.code);
                    let (code, message) =
                        sanitized_subaccount_client_error(status, upstream_code.as_deref());
                    Self::new(status, code, message, false)
                }
                _ => Self::invalid_response(),
            },
            Error::Serde(_) => Self::invalid_response(),
            _ => Self::new(
                StatusCode::BAD_GATEWAY,
                "finance_upstream_error",
                "Finance request failed",
                true,
            ),
        }
    }
}

fn sanitized_subaccount_client_error(
    status: StatusCode,
    upstream_code: Option<&str>,
) -> (&'static str, &'static str) {
    match upstream_code {
        Some("over_allocation") => (
            "over_allocation",
            "Sum of virtual sub-account allocations exceeds verified capital",
        ),
        Some("allocation_below_committed") => (
            "allocation_below_committed",
            "Proposed allocation is below reserved cash and locked position cost",
        ),
        Some("parent_child_dominance_violation") => (
            "parent_child_dominance_violation",
            "Child risk profile or allocation violates parent risk dominance constraints",
        ),
        Some("immutable_risk_profile_conflict") => (
            "immutable_risk_profile_conflict",
            "Risk profile version already registered with a different digest",
        ),
        Some("profile_digest_mismatch") => (
            "profile_digest_mismatch",
            "Provided risk profile digest does not match canonical SHA-256",
        ),
        Some("confirmation_mismatch") if status == StatusCode::CONFLICT => (
            "confirmation_mismatch",
            "Read the current account and strategy binding before confirming again",
        ),
        Some("switch_state_changed_read_first") if status == StatusCode::CONFLICT => (
            "switch_state_changed_read_first",
            "Read the current binding revision and pending strategy before handoff",
        ),
        Some("live_grant_requires_enable") if status == StatusCode::BAD_REQUEST => (
            "live_grant_requires_enable",
            "A temporary grant is only permitted when enabling execution",
        ),
        Some("strategy_switch_required") => (
            "strategy_switch_required",
            "Sub-account already has an active strategy binding; use strategy-switch",
        ),
        Some("strategy_switch_in_progress") => (
            "strategy_switch_in_progress",
            "Cannot change execution mode while a strategy switch is in progress",
        ),
        Some("in_flight_orders_pending") => (
            "in_flight_orders_pending",
            "Cannot complete strategy switch while open in-flight orders remain",
        ),
        Some("no_active_strategy_switch") => (
            "no_active_strategy_switch",
            "Sub-account does not have an active strategy switch in progress",
        ),
        Some("missing_pending_strategy") => (
            "missing_pending_strategy",
            "Pending target strategy is missing for switch completion",
        ),
        Some("missing_handoff_mode") => (
            "missing_handoff_mode",
            "handoff_mode (retain_legacy or transfer_to_new_binding) is required",
        ),
        Some("invalid_handoff_mode") => (
            "invalid_handoff_mode",
            "handoff_mode must be retain_legacy or transfer_to_new_binding",
        ),
        Some("stop_new_orders_active") => (
            "stop_new_orders_active",
            "An active stop_new_orders fence blocks enabling automated execution",
        ),
        Some("reconciliation_or_quarantine_block") => (
            "reconciliation_or_quarantine_block",
            "Cannot enable execution while reconciliation conflict or external quarantine is active",
        ),
        Some("initial_funding_unverified") if status == StatusCode::CONFLICT => (
            "initial_funding_unverified",
            "Cannot issue Live grant or enable execution before initial USD Cash funding is verified",
        ),
        Some("missing_parent_risk_profile") => (
            "missing_parent_risk_profile",
            "Entity parent risk profile must be bound before this operation",
        ),
        Some("missing_child_risk_profile") => (
            "missing_child_risk_profile",
            "Sub-account child risk profile must be bound before enabling execution",
        ),
        Some("missing_strategy_binding") => (
            "missing_strategy_binding",
            "A strategy version must be bound before setting signal_only or execution_enabled",
        ),
        Some("live_authorization_missing") => (
            "live_authorization_missing",
            "Explicit active Live authorization grant (persistent or non-expired temporary) is required",
        ),
        Some("live_authorization_expired") => (
            "live_authorization_expired",
            "Temporary Live authorization grant has expired",
        ),
        Some("live_authorization_account_changed") => (
            "live_authorization_account_changed",
            "Bound Live broker account changed; re-authorize Live execution",
        ),
        Some("live_authorization_profile_changed") => (
            "live_authorization_profile_changed",
            "Entity parent risk profile changed; re-authorize Live execution",
        ),
        Some("reconcile_open_orders_required") if status == StatusCode::CONFLICT => (
            "reconcile_open_orders_required",
            "Uncertain open orders must be reconciled before enabling execution",
        ),
        Some("live_preflight_required") => (
            "live_preflight_required",
            "Live preflight verification must pass before arming execution",
        ),
        Some("read_only_market_gateway_required") => (
            "read_only_market_gateway_required",
            "Live market gateway must maintain ReadOnlyApi=yes",
        ),
        Some("live_authorization_stale_issuance") => (
            "live_authorization_stale_issuance",
            "Live authorization issuance timestamp is stale or in the future",
        ),
        Some("live_environment_required") => (
            "live_environment_required",
            "live_grant is only valid for live environment accounts",
        ),
        Some("unknown_entity_account") => ("unknown_entity_account", "Entity account not found"),
        Some("unknown_sub_account") => ("unknown_sub_account", "Virtual sub-account not found"),
        Some("invalid_ratio_sum") => (
            "invalid_ratio_sum",
            "Sum of allocation ratios must not exceed 1",
        ),
        Some("missing_symbol_limit") => (
            "missing_symbol_limit",
            "At least one of max_symbol_notional or max_symbol_weight is required",
        ),
        Some("invalid_max_symbol_weight") => (
            "invalid_max_symbol_weight",
            "max_symbol_weight must be in (0, 1]",
        ),
        Some("invalid_max_drawdown_bps") => (
            "invalid_max_drawdown_bps",
            "max_drawdown_bps must be in (0, 10000]",
        ),
        Some("non_positive_limit") => ("non_positive_limit", "Risk limit must be positive"),
        Some("negative_limit") => ("negative_limit", "Risk limit must be non-negative"),
        Some("invalid_ttl_ns") => ("invalid_ttl_ns", "Live grant ttl_ns must be in 1..=8h"),
        Some("invalid_issued_ns") => ("invalid_issued_ns", "Live grant issued_ns must be positive"),
        _ => match status {
            StatusCode::BAD_REQUEST => {
                ("invalid_subaccount_request", "Invalid sub-account request")
            }
            StatusCode::FORBIDDEN => (
                "subaccount_action_forbidden",
                "Sub-account action forbidden",
            ),
            StatusCode::NOT_FOUND => ("account_unavailable", "Account unavailable"),
            _ => ("subaccount_state_conflict", "Sub-account state conflict"),
        },
    }
}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        (self.status, Json(ErrorBody { error: self.detail })).into_response()
    }
}

#[derive(Clone)]
pub struct Finance {
    radar_client: Option<Arc<Self>>,
    connection: Arc<Configuration>,
    stream_connection: Arc<Configuration>,
    probe_client: Option<reqwest::Client>,
    policy: FinanceConfig,
    research_circuit: Circuit,
    market_circuit: Circuit,
    accounts_circuit: Circuit,
}

impl Finance {
    pub fn new(config: &FinanceConfig) -> Result<Self, ConfigError> {
        let mut core = Self::build(config, |builder| builder)?;
        if let Some(socket) = &config.radar_socket {
            core.radar_client = Some(Arc::new(Self::new_for_unix_socket(config, socket)?));
        }
        Ok(core)
    }

    // A supervised live feed has its own circuit. Losing it must never route
    // a live query to the replay domain or open the job/account circuits.
    pub(crate) fn radar(&self) -> &Self {
        self.radar_client.as_deref().unwrap_or(self)
    }

    pub(crate) fn new_for_unix_socket(
        config: &FinanceConfig,
        path: &std::path::Path,
    ) -> Result<Self, ConfigError> {
        Self::build(config, |builder| builder.unix_socket(path))
    }

    fn build(
        config: &FinanceConfig,
        configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> Result<Self, ConfigError> {
        let local = loopback_endpoint(&config.base_url);
        let builder = || {
            let builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_millis(config.connect_timeout_ms));
            configure(if local { builder.no_proxy() } else { builder })
        };
        let client = builder()
            .timeout(Duration::from_millis(config.request_timeout_ms))
            .build()?;
        let probe_client = local.then(|| client.clone());
        let connection = Configuration {
            base_path: config.base_url.trim_end_matches('/').into(),
            client,
            user_agent: Some(concat!("web/", env!("WEB_BUILD_VERSION")).into()),
            basic_auth: None,
            oauth_access_token: None,
            bearer_access_token: None,
            api_key: None,
        };
        let stream_connection = Configuration {
            client: builder().build()?,
            ..connection.clone()
        };
        let circuit = |group| {
            Circuit::new(
                group,
                config.circuit_failure_threshold,
                Duration::from_millis(config.circuit_open_ms),
            )
        };
        Ok(Self {
            radar_client: None,
            connection: Arc::new(connection),
            stream_connection: Arc::new(stream_connection),
            probe_client,
            policy: config.clone(),
            research_circuit: circuit("research"),
            market_circuit: circuit("market"),
            accounts_circuit: circuit("accounts"),
        })
    }

    pub(crate) fn integration_probe_client(&self) -> Option<(&reqwest::Client, &str)> {
        Some((self.probe_client.as_ref()?, &self.connection.base_path))
    }

    /// Apply the market circuit and finance request deadline to stream establishment only.
    pub(crate) async fn open_stream<T>(
        &self,
        open: impl AsyncFnOnce(&Configuration) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let permit = self.market_circuit.admit().ok_or_else(Fault::unavailable)?;
        let deadline = Duration::from_millis(self.policy.request_timeout_ms);
        let result = tokio::time::timeout(deadline, open(&self.stream_connection))
            .await
            .unwrap_or_else(|_| Err(Fault::timeout()));
        permit.finish(!result.as_ref().is_err_and(|fault| fault.transient));
        result
    }

    /// Idempotent reads for backtests, strategies, and research may back off and retry.
    pub async fn read<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        self.execute(
            &self.research_circuit,
            call,
            self.policy.max_retries,
            self.policy.request_timeout_ms,
            Fault::upstream,
        )
        .await
    }

    pub(crate) async fn list_backtests(
        &self,
        limit: Option<u32>,
        cursor: Option<i64>,
        visibility: Option<models::BacktestVisibility>,
        include_summary: bool,
    ) -> Result<models::Page, Fault> {
        let summary_filter = (!include_summary).then_some(false);
        let response = self
            .read(|cfg| async move {
                jobs_api::list(&cfg, limit, cursor, visibility, summary_filter).await
            })
            .await;
        if include_summary {
            return response;
        }

        let mut page = match response {
            // Older finance binaries reject unknown pagination fields. Retry
            // that specific rejection once during mixed-version deployment.
            Err(fault)
                if fault.status == StatusCode::UNPROCESSABLE_ENTITY
                    && fault.detail.code == "invalid_request"
                    && fault.detail.message == "Invalid pagination" =>
            {
                self.execute(
                    &self.research_circuit,
                    |cfg| async move { jobs_api::list(&cfg, limit, cursor, visibility, None).await },
                    0,
                    self.policy.request_timeout_ms,
                    Fault::upstream,
                )
                .await?
            }
            result => result?,
        };
        for job in &mut page.items {
            job.summary = Some(None);
        }
        Ok(page)
    }

    /// Keep private reads on the local non-proxied client and independent of
    /// the market and research circuits. Never forward provider error bodies.
    pub(crate) async fn read_accounts<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        if self.probe_client.is_none() {
            return Err(Fault::unavailable());
        }
        self.execute(
            &self.accounts_circuit,
            call,
            0,
            self.policy.request_timeout_ms,
            |err| match err {
                Error::ResponseError(response) => match response.status {
                    StatusCode::BAD_REQUEST => Fault::new(
                        StatusCode::BAD_REQUEST,
                        "invalid_account_query",
                        "Invalid account filter",
                        false,
                    ),
                    StatusCode::NOT_FOUND => Fault::new(
                        StatusCode::NOT_FOUND,
                        "account_unavailable",
                        "Account unavailable",
                        false,
                    ),
                    StatusCode::SERVICE_UNAVAILABLE => Fault::unavailable(),
                    StatusCode::GATEWAY_TIMEOUT => Fault::timeout(),
                    _ => Fault::invalid_response(),
                },
                Error::Reqwest(e) if e.is_timeout() => Fault::timeout(),
                Error::Reqwest(e) if e.is_connect() => Fault::unavailable(),
                _ => Fault::invalid_response(),
            },
        )
        .await
    }

    /// Single-attempt loopback call for sub-account projections and controlled
    /// mutations on the isolated accounts circuit. Never retries and only emits
    /// whitelisted, sanitized domain error codes without raw upstream payloads.
    pub(crate) async fn call_subaccounts<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        if self.probe_client.is_none() {
            return Err(Fault::unavailable());
        }
        self.execute(
            &self.accounts_circuit,
            call,
            0,
            self.policy.request_timeout_ms,
            Fault::subaccount_upstream,
        )
        .await
    }

    pub(crate) async fn read_market<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        self.execute(
            &self.market_circuit,
            call,
            self.policy.max_retries,
            self.policy.request_timeout_ms,
            Fault::upstream,
        )
        .await
    }

    /// An explicitly unconfigured option source is a valid response from finance.
    /// Keep the browser's 503 outside the retry loop and the circuit accounting.
    pub(crate) async fn read_optional_market<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        self.read_market(|cfg| {
            let request = call(cfg);
            async move { classify_optional_market_read(request.await) }
        })
        .await?
        .ok_or_else(Fault::unavailable)
    }

    /// A cold OI lookup can require two historical requests. Share the existing
    /// market breaker, but use one bounded attempt and no duplicate upstream work.
    pub(crate) async fn read_radar_interest<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: FnOnce(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        let permit = self.market_circuit.admit().ok_or_else(Fault::unavailable)?;
        let request = call(Arc::clone(&self.stream_connection));
        let result = match tokio::time::timeout(Duration::from_secs(10), request).await {
            Ok(v) => classify_optional_market_read(v).map_err(Fault::upstream),
            Err(_) => Err(Fault::timeout()),
        };
        permit.finish(!result.as_ref().is_err_and(|fault| fault.transient));
        result?.ok_or_else(Fault::unavailable)
    }

    pub(crate) async fn get_subscription_demand(
        &self,
    ) -> Result<models::SubscriptionDemandStatus, Fault> {
        self.execute(
            &self.market_circuit,
            |cfg| async move { market_options_demand_api::get_subscription_demand(&cfg).await },
            0,
            self.policy.request_timeout_ms,
            Fault::subscription_demand,
        )
        .await
    }

    pub(crate) async fn put_subscription_demand(
        &self,
        watchlist: Vec<String>,
        depth_focus: Option<String>,
    ) -> Result<(models::SubscriptionDemandStatus, bool), Fault> {
        let request = models::SubscriptionDemandRequest {
            allow_partial: Some(true),
            watchlist: Some(watchlist),
            depth_focus: Some(depth_focus),
        };
        self.execute(
            &self.market_circuit,
            |cfg| {
                let mut request = request.clone();
                async move {
                    let partial =
                        market_options_demand_api::put_subscription_demand(&cfg, request.clone())
                            .await;
                    // An older producer rejects the unknown partial-mode field before any write.
                    // A completed validation error is the only safe compatibility fallback.
                    if matches!(&partial, Err(Error::ResponseError(response))
                        if response.status == StatusCode::BAD_REQUEST
                            && serde_json::from_str::<models::ErrorBody>(&response.content)
                                .is_ok_and(|body| body.error.code == "subscription_demand_invalid"))
                    {
                        request.allow_partial = None;
                        return market_options_demand_api::put_subscription_demand(&cfg, request)
                            .await
                            .map(|status| (status, false));
                    }
                    partial.map(|status| (status, true))
                }
            },
            0,
            self.policy.request_timeout_ms,
            Fault::subscription_demand,
        )
        .await
        .map_err(|fault| {
            fault.with_timeout_hint(
                "Check saved market preferences and subscription demand before retrying",
            )
        })
    }

    pub(crate) async fn option_flow_snapshot(
        &self,
        con_id: u32,
        start: String,
        end: String,
    ) -> Result<Box<RawValue>, Fault> {
        self.read_optional_market(|cfg| {
            let (start, end) = (start.clone(), end.clone());
            async move { option_flow_stream_api::snapshot(&cfg, con_id, start, end).await }
        })
        .await
    }

    pub async fn write<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        self.post_once(call).await.map_err(Fault::write_error)
    }

    pub(crate) async fn post_once<T, E, F, Fut>(&self, call: F) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        self.execute(
            &self.research_circuit,
            call,
            0,
            self.policy.request_timeout_ms,
            Fault::upstream,
        )
        .await
    }

    async fn execute<T, E, F, Fut>(
        &self,
        circuit: &Circuit,
        call: F,
        retries: u32,
        timeout_ms: u64,
        map_error: impl Fn(Error<E>) -> Fault,
    ) -> Result<T, Fault>
    where
        F: Fn(Arc<Configuration>) -> Fut,
        Fut: Future<Output = Result<T, Error<E>>>,
    {
        let permit = circuit.admit().ok_or_else(Fault::unavailable)?;
        let retry_limit = if permit.is_trial { 0 } else { retries };
        let mut attempt = 0;
        loop {
            if !permit.active() {
                return Err(Fault::unavailable());
            }
            let request = call(Arc::clone(&self.connection));
            let result =
                match tokio::time::timeout(Duration::from_millis(timeout_ms), request).await {
                    Ok(result) => result.map_err(&map_error),
                    Err(_) => Err(Fault::timeout()),
                };
            let transient = result.as_ref().is_err_and(|error| error.transient);
            if !transient || attempt == retry_limit {
                permit.finish(!transient);
                return result;
            }
            let cap = self.policy.backoff_ms * (1 << attempt);
            let wait = cap / 2 + fastrand::u64(0..=cap - cap / 2);
            attempt += 1;
            tracing::debug!(attempt, delay_ms = wait, "retrying finance GET");
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
    }

    pub fn circuit_state(&self) -> &'static str {
        self.research_circuit.label()
    }

    /// Snapshot the four route-group circuits without performing any I/O.
    pub fn circuits(&self) -> FinanceCircuits {
        let radar = CircuitStatus::from(&self.radar().market_circuit);
        FinanceCircuits {
            research: (&self.research_circuit).into(),
            market: (&self.market_circuit).into(),
            accounts: (&self.accounts_circuit).into(),
            radar: RadarCircuitStatus {
                phase: radar.phase,
                consecutive_failures: radar.consecutive_failures,
                independent: self.radar_client.is_some(),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn market_circuit_state(&self) -> &'static str {
        self.market_circuit.label()
    }

    pub(crate) async fn market_reachable(&self) -> bool {
        self.readiness(&self.market_circuit).await.is_ok()
    }

    async fn readiness(&self, circuit: &Circuit) -> Result<bool, Fault> {
        // The health budget is independent of normal GET retries.
        self.execute(
            circuit,
            |cfg| async move { classify_readiness(default_api::ready(&cfg).await) },
            0,
            self.policy.ready_timeout_ms,
            Fault::upstream,
        )
        .await
    }

    pub async fn probe(&self) -> (FinanceStatus, bool) {
        let start = Instant::now();
        let response = self.readiness(&self.research_circuit).await;
        let reachable = response.is_ok();
        (
            FinanceStatus {
                ok: response.unwrap_or(false),
                latency_ms: start.elapsed().as_millis() as u64,
                circuit: self.circuit_state().into(),
                circuits: self.circuits(),
            },
            reachable,
        )
    }
}

fn classify_readiness(
    response: Result<models::Health, Error<ReadyError>>,
) -> Result<bool, Error<ReadyError>> {
    match response {
        Ok(_) => Ok(true),
        // The generated error enum matches the body without checking the HTTP status.
        Err(Error::ResponseError(r))
            if r.status == StatusCode::SERVICE_UNAVAILABLE
                && matches!(r.entity, Some(ReadyError::Status503(_))) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn source_unavailable(content: &str) -> bool {
    // The generated model validates required fields, field types and duplicates.
    // Serde also accepts positional arrays for structs. Only a matching code
    // needs a second check of the JSON object shapes, including optional location.
    serde_json::from_str::<models::ErrorBody>(content)
        .is_ok_and(|body| body.error.code == "market_read_source_unavailable")
        && serde_json::from_str::<serde_json::Value>(content).is_ok_and(|body| {
            let error = &body["error"];
            error.is_object() && (error["location"].is_null() || error["location"].is_object())
        })
}

fn classify_optional_market_read<T, E>(
    response: Result<T, Error<E>>,
) -> Result<Option<T>, Error<E>> {
    match response {
        // F10c, F10d and F16 share this explicit business error. Other 5xx still fail.
        Err(Error::ResponseError(r))
            if r.status == StatusCode::SERVICE_UNAVAILABLE && source_unavailable(&r.content) =>
        {
            Ok(None)
        }
        response => response.map(Some),
    }
}

pub(crate) fn loopback_endpoint(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && match url.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_subscription_demand::upstream_error_body;
    use axum::body::to_bytes;
    use finance_client::apis::{
        ResponseContent, market_options_demand_api::PutSubscriptionDemandError,
        option_flow_stream_api::SnapshotError,
    };
    use serde_json::json;

    #[tokio::test]
    async fn supervised_radar_uses_the_private_socket_without_replacing_core() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::{TcpListener, UnixListener},
        };
        let root = tempfile::tempdir().unwrap();
        let core = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = core.local_addr().unwrap();
        let socket = root.path().join("radar.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let settings =
            crate::config::Settings::load(std::path::Path::new("config"), |key| match key {
                "FINANCE_BASE_URL" => Some(format!("http://{address}")),
                "WEB_PRODUCTION_DIR" => Some(root.path().to_str().unwrap().into()),
                _ => None,
            })
            .unwrap();
        let finance = Finance::new(&settings.finance).unwrap();
        let worker = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /api/v1/market/radar "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nlive")
                .await
                .unwrap();
        });
        let client = &finance.radar().connection;
        let live = format!("{}/api/v1/market/radar", client.base_path);
        let reply = client.client.get(&live).send().await.unwrap();
        assert_eq!(reply.text().await.unwrap(), "live");
        worker.await.unwrap();
        assert!(client.client.get(live).send().await.is_err());
        let server = tokio::spawn(async move {
            let (mut stream, _) = core.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /readyz "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ncore")
                .await
                .unwrap();
        });
        let reply = finance
            .connection
            .client
            .get(format!("http://{address}/readyz"))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.text().await.unwrap(), "core");
        server.await.unwrap();
    }

    #[test]
    fn subaccount_confirmation_errors_keep_only_the_expected_code() {
        for (status, code, expected) in [
            (409, "confirmation_mismatch", "confirmation_mismatch"),
            (
                409,
                "switch_state_changed_read_first",
                "switch_state_changed_read_first",
            ),
            (
                400,
                "live_grant_requires_enable",
                "live_grant_requires_enable",
            ),
            (409, "private_detail", "subaccount_state_conflict"),
            (400, "confirmation_mismatch", "invalid_subaccount_request"),
        ] {
            let body = serde_json::json!({"error":{"code":code,"message":"private_detail"}});
            let upstream =
                failure(StatusCode::from_u16(status).unwrap(), &body.to_string()).unwrap_err();
            let error = Fault::subaccount_upstream(upstream);
            assert_eq!(error.status.as_u16(), status);
            assert_eq!(error.detail.code, expected);
            assert!(!error.detail.message.contains("private_detail"));
            assert!(error.detail.path.is_none() && error.detail.location.is_none());
            assert!(!error.transient);
        }
    }

    #[test]
    fn subscription_demand_errors_never_copy_finance_fields() {
        for (upstream, status, code, transient) in [
            (201, 502, "finance_invalid_response", true),
            (302, 502, "finance_invalid_response", true),
            (400, 400, "subscription_demand_invalid", false),
            (404, 502, "finance_invalid_response", true),
            (500, 502, "finance_upstream_error", true),
            (503, 503, "finance_unavailable", true),
            (504, 504, "finance_timeout", true),
        ] {
            let error = Fault::subscription_demand::<PutSubscriptionDemandError>(
                Error::ResponseError(ResponseContent {
                    status: StatusCode::from_u16(upstream).unwrap(),
                    content: upstream_error_body().to_string(),
                    entity: None,
                }),
            );
            assert_eq!(error.status.as_u16(), status);
            assert_eq!(error.detail.code, code);
            assert!(!error.detail.message.contains("fixture"));
            assert!(error.detail.path.is_none());
            assert!(error.detail.location.is_none());
            assert_eq!(error.transient, transient);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn w17_both_circuits_use_existing_profile_defaults() {
        for (profile, threshold, cooldown_ms) in [("cloudbox", 3, 10_000), ("stable", 5, 5_000)] {
            let config = crate::config::Settings::load(std::path::Path::new("config"), |key| {
                (key == "FERTILE_PROFILE").then(|| profile.to_owned())
            })
            .unwrap()
            .finance;
            assert_eq!(config.circuit_failure_threshold, threshold);
            assert_eq!(config.circuit_open_ms, cooldown_ms);
            let finance = Finance::new(&config).unwrap();
            for (group, circuit) in [
                ("market", &finance.market_circuit),
                ("research", &finance.research_circuit),
            ] {
                for _ in 1..threshold {
                    circuit.admit().unwrap().finish(false);
                    assert_eq!(circuit.label(), "closed");
                }
                circuit.admit().unwrap().finish(false);
                assert_eq!(circuit.label(), "open");
                assert!(circuit.admit().is_none());

                tokio::time::advance(Duration::from_millis(cooldown_ms - 1)).await;
                assert!(
                    circuit.admit().is_none(),
                    "{profile}/{group} opened its trial too early"
                );
                tokio::time::advance(Duration::from_millis(1)).await;
                let trial = circuit.admit().unwrap_or_else(|| {
                    panic!("{profile}/{group} must admit a trial at {cooldown_ms} ms")
                });
                assert!(trial.is_trial);
                assert_eq!(circuit.label(), "half_open");
                assert!(circuit.admit().is_none());
                trial.finish(true);
                assert_eq!(circuit.label(), "closed");
            }
        }
    }

    #[tokio::test]
    async fn w17_open_group_only_blocks_its_own_calls() {
        let mut config = crate::config::Settings::load(std::path::Path::new("config"), |_| None)
            .unwrap()
            .finance;
        config.circuit_failure_threshold = 1;
        config.max_retries = 0;
        let market_failure = |_| async {
            Err::<(), Error<()>>(Error::ResponseError(ResponseContent {
                status: StatusCode::SERVICE_UNAVAILABLE,
                content: String::new(),
                entity: None,
            }))
        };
        let research_failure = |_| async {
            Err::<(), Error<()>>(Error::Io(std::io::Error::other("Synthetic failure")))
        };

        let finance = Finance::new(&config).unwrap();
        let fault = finance.read_market(market_failure).await.err().unwrap();
        assert_eq!(fault.detail.code, "finance_unavailable");
        assert_eq!(finance.market_circuit_state(), "open");
        assert!(
            finance
                .read(|_| async { Ok::<(), Error<()>>(()) })
                .await
                .is_ok()
        );
        assert_eq!(finance.circuit_state(), "closed");
        assert!(
            finance
                .read_market::<(), (), _, _>(|_| async {
                    panic!("the open market circuit must short-circuit the request");
                })
                .await
                .is_err()
        );
        assert!(
            finance
                .open_stream::<()>(async |_| {
                    panic!("the open market circuit must short-circuit stream establishment");
                })
                .await
                .is_err_and(|fault| fault.detail.code == "finance_unavailable")
        );

        let finance = Finance::new(&config).unwrap();
        let fault = finance.read(research_failure).await.err().unwrap();
        assert_eq!(fault.detail.code, "finance_upstream_error");
        assert_eq!(finance.circuit_state(), "open");
        assert!(
            finance
                .read_market(|_| async { Ok::<(), Error<()>>(()) })
                .await
                .is_ok()
        );
        assert_eq!(finance.market_circuit_state(), "closed");
    }

    #[tokio::test]
    async fn disabled_f16_snapshot_does_not_retry_or_trip_the_finance_circuit() {
        let mut config = crate::config::Settings::load(std::path::Path::new("config"), |_| None)
            .unwrap()
            .finance;
        config.circuit_failure_threshold = 2;
        config.max_retries = 1;
        config.backoff_ms = 1;
        let finance = Finance::new(&config).unwrap();
        let attempts = std::cell::Cell::new(0);
        let snapshot_failure = |code| {
            attempts.set(attempts.get() + 1);
            std::future::ready(classify_optional_market_read::<(), SnapshotError>(Err(
                Error::ResponseError(ResponseContent {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    content: json!({"error": {"code": code, "message": "Synthetic failure"}})
                        .to_string(),
                    entity: None,
                }),
            )))
        };

        for _ in 0..3 {
            let result = finance
                .read_market(|_| snapshot_failure("market_read_source_unavailable"))
                .await;
            assert!(matches!(result, Ok(None)));
        }
        assert_eq!(attempts.get(), 3);
        assert_eq!(finance.market_circuit_state(), "closed");

        for _ in 0..2 {
            let result = finance
                .read_market(|_| snapshot_failure("service_unavailable"))
                .await;
            assert!(
                matches!(result, Err(fault) if fault.status == StatusCode::SERVICE_UNAVAILABLE)
            );
        }
        assert_eq!(attempts.get(), 7);
        assert_eq!(finance.market_circuit_state(), "open");
    }

    const UNCONFIGURED: &str = r#"{"error":{"code":"market_read_source_unavailable","message":"Synthetic source absent"}}"#;

    fn failure(status: StatusCode, body: &str) -> Result<(), Error<()>> {
        Err(Error::ResponseError(ResponseContent {
            status,
            content: body.into(),
            entity: None,
        }))
    }

    #[tokio::test(start_paused = true)]
    async fn radar_interest_uses_one_bounded_attempt_for_both_days() {
        let mut config = crate::config::Settings::load(std::path::Path::new("config"), |_| None)
            .unwrap()
            .finance;
        config.request_timeout_ms = 2_000;
        config.max_retries = 2;
        let finance = Finance::new(&config).unwrap();
        let attempts = std::cell::Cell::new(0);
        let lookup = |seconds| {
            attempts.set(attempts.get() + 1);
            async move {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                Ok::<_, Error<()>>(())
            }
        };
        assert!(finance.read_radar_interest(|_| lookup(5)).await.is_ok());
        let result = finance.read_radar_interest(|_| lookup(11)).await;
        assert!(matches!(result, Err(fault) if fault.status == StatusCode::GATEWAY_TIMEOUT));
        assert_eq!(attempts.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn optional_market_source_preserves_profile_retries_and_half_open_recovery() {
        for (profile, threshold) in [("cloudbox", 3), ("stable", 5)] {
            let config = crate::config::Settings::load(std::path::Path::new("config"), |key| {
                (key == "FERTILE_PROFILE").then(|| profile.to_owned())
            })
            .unwrap()
            .finance;
            let finance = Finance::new(&config).unwrap();
            let calls = std::cell::Cell::new(0);
            let respond = |body| {
                calls.set(calls.get() + 1);
                std::future::ready(failure(StatusCode::SERVICE_UNAVAILABLE, body))
            };
            let absent = |_| respond(UNCONFIGURED);
            let outage =
                |_| respond(r#"{"error":{"code":"unavailable","message":"Synthetic outage"}}"#);

            for _ in 0..threshold {
                let fault = finance.read_optional_market(absent).await.unwrap_err();
                assert_eq!(fault.status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(fault.detail.code, "finance_unavailable");
            }
            assert_eq!(calls.get(), threshold);
            assert_eq!(finance.market_circuit_state(), "closed");

            // A valid business response breaks a run of transport failures.
            assert!(finance.read_optional_market(outage).await.is_err());
            assert!(finance.read_optional_market(absent).await.is_err());
            assert_eq!(calls.get(), threshold + 4);
            calls.set(0);
            for read in 1..=threshold {
                assert_eq!(finance.market_circuit_state(), "closed");
                assert!(finance.read_optional_market(outage).await.is_err());
                assert_eq!(calls.get(), read * 3);
            }
            assert_eq!(finance.market_circuit_state(), "open");
            assert!(finance.read_optional_market(absent).await.is_err());
            assert_eq!(calls.get(), threshold * 3);
            tokio::time::advance(Duration::from_millis(config.circuit_open_ms)).await;
            assert!(finance.read_optional_market(absent).await.is_err());
            assert_eq!(calls.get(), threshold * 3 + 1);
            assert_eq!(finance.market_circuit_state(), "closed");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn optional_market_source_requires_a_matching_status_body_and_route() {
        let mut config = crate::config::Settings::load(std::path::Path::new("config"), |_| None)
            .unwrap()
            .finance;
        config.circuit_failure_threshold = 1;
        for location in [json!(null), json!({"line": 2, "column": 3})] {
            let body = json!({"error": {"code": "market_read_source_unavailable",
                "message": "Synthetic error", "location": location}});
            assert!(source_unavailable(&body.to_string()));
        }
        for (status, body) in [
            (StatusCode::INTERNAL_SERVER_ERROR, UNCONFIGURED),
            (StatusCode::SERVICE_UNAVAILABLE, ""),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":{"code":"market_read_source_unavailable","message":"Synthetic error","location":[1,2]}}"#,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":{"code":"other","code":"market_read_source_unavailable","message":"Synthetic error"}}"#,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"[{"code":"market_read_source_unavailable","message":"Synthetic error"}]"#,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":["market_read_source_unavailable",null,"Synthetic error",null]}"#,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":{"code":"market_read_source_unavailable"}}"#,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":{"code":"other","message":"market_read_source_unavailable"}}"#,
            ),
        ] {
            let finance = Finance::new(&config).unwrap();
            assert!(
                finance
                    .read_optional_market(|_| std::future::ready(failure(status, body)))
                    .await
                    .is_err()
            );
            assert_eq!(finance.market_circuit_state(), "open");
        }
        let finance = Finance::new(&config).unwrap();
        assert!(
            finance
                .read_market(|_| std::future::ready(failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    UNCONFIGURED
                )))
                .await
                .is_err()
        );
        assert_eq!(finance.market_circuit_state(), "open");
    }

    #[tokio::test]
    async fn loopback_finance_client_ignores_environment_proxy() {
        const TEST: &str = "finance::tests::loopback_finance_client_ignores_environment_proxy";
        const DIRECT_PORT: &str = "WEB_TEST_FINANCE_DIRECT_PORT";
        if let Ok(port) = std::env::var(DIRECT_PORT) {
            let port: u16 = port.parse().unwrap();
            let base_url = format!("http://127.0.0.1:{port}");
            let mut config =
                crate::config::Settings::load(std::path::Path::new("config"), |_| None)
                    .unwrap()
                    .finance;
            config.base_url = base_url.clone();
            // Check that a client using environment proxies would hit the local proxy.
            let through_proxy = reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap()
                .get(format!("{base_url}/healthz/ready"))
                .send()
                .await
                .unwrap();
            assert_eq!(through_proxy.status(), StatusCode::BAD_GATEWAY);

            let (status, reachable) = Finance::new(&config).unwrap().probe().await;
            assert!(reachable && status.ok);
            return;
        }

        let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct_port = direct.local_addr().unwrap().port();
        let origin_task = tokio::spawn(async {
            let routes = axum::Router::new().route(
                "/healthz/ready",
                axum::routing::get(|| async { Json(json!({"status":"ok","checks":[]})) }),
            );
            axum::serve(direct, routes).await.unwrap();
        });
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let proxy_task = tokio::spawn(async {
            let routes = axum::Router::new().fallback(|| async { StatusCode::BAD_GATEWAY });
            axum::serve(proxy, routes).await.unwrap();
        });
        let result = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env_clear()
            .env(DIRECT_PORT, direct_port.to_string())
            .env("http_proxy", &proxy_url)
            .env("HTTP_PROXY", &proxy_url)
            .output()
            .await
            .unwrap();
        origin_task.abort();
        proxy_task.abort();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    #[tokio::test]
    async fn strategy_diagnostics_keep_redacted_path_and_source_coordinates() {
        let diagnostic = json!({"error": {
            "code": "UNKNOWN_FIELD", "message": "Unknown field", "path": "/spec/<key>",
            "location": {"line": 3, "column": 5}
        }});
        let response = Fault::upstream(Error::<()>::ResponseError(ResponseContent {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            content: diagnostic.to_string(),
            entity: None,
        }))
        .into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            diagnostic
        );
    }

    #[test]
    fn finance_readiness_requires_http_503_to_accept_a_not_ready_health_body() {
        let health = models::Health::new(Vec::new(), "degraded".into());
        let body = serde_json::to_string(&health).unwrap();
        let upstream_error = |status, content: &str| {
            Err(Error::ResponseError(ResponseContent {
                status,
                content: content.into(),
                entity: serde_json::from_str(content).ok(),
            }))
        };

        assert!(matches!(classify_readiness(Ok(health)), Ok(true)));
        assert!(classify_readiness(upstream_error(StatusCode::BAD_GATEWAY, &body)).is_err());
        assert!(matches!(
            classify_readiness(upstream_error(StatusCode::SERVICE_UNAVAILABLE, &body)),
            Ok(false)
        ));
        assert!(classify_readiness(upstream_error(StatusCode::SERVICE_UNAVAILABLE, "{}")).is_err());
    }
}
