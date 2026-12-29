//! Private experiments, account strategy projections and legacy window controls.
mod account_strategies;
pub(crate) use account_strategies::approved_strategy;
mod curve;
mod execution;
pub(crate) use execution::{EXECUTION, EXECUTION_HINT, START, STOP};
mod keys;
pub(crate) use keys::RequestKeys;
mod feedback;
mod identity;
mod runner;
mod studies;
mod wire;

use crate::{AppState, ErrorBody, api_error, backtests};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, RawQuery, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use utoipa::OpenApi;
use wire::*;

pub(crate) const ACCOUNT_STRATEGIES: &str = "/api/v1/strategy-lab/account-strategies";
pub(crate) const FEEDBACK: &str = "/api/v1/strategy-lab/feedback";
pub(crate) const STUDY_CURVE: &str = "/api/v1/strategy-lab/study-curve";
pub(crate) const STUDIES: &str = "/api/v1/strategy-lab/studies";
pub(crate) const CATALOG: &str = "/api/v1/strategy-lab";
pub(crate) const BACKTEST: &str = "/api/v1/strategy-lab/backtest";
pub(crate) const ACTIVATE: &str = "/api/v1/strategy-lab/activate";
pub(crate) const DEACTIVATE: &str = "/api/v1/strategy-lab/deactivate";
pub(crate) const TIMEOUT_HINT: &str =
    "Outcome unknown. Read the strategy catalog before retrying with the same request.";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(CATALOG, get(catalog))
        .route(STUDIES, get(studies::read))
        .route(ACCOUNT_STRATEGIES, get(account_strategies::read))
        .route(STUDY_CURVE, get(curve::read))
        .route(FEEDBACK, get(feedback::read))
        .route(BACKTEST, post(backtest))
        .route(ACTIVATE, post(activate))
        .route(DEACTIVATE, post(deactivate))
        .route(EXECUTION, get(execution::state))
        .route(START, post(execution::start))
        .route(STOP, post(execution::stop))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

#[derive(OpenApi)]
#[openapi(
    paths(
        catalog,
        studies::read,
        account_strategies::read,
        curve::read,
        feedback::read,
        backtest,
        activate,
        deactivate,
        execution::state,
        execution::start,
        execution::stop
    ),
    components(schemas(LabBacktest, LabActivate, LabActive, LabCatalog, LabResult))
)]
pub(crate) struct StrategyLabApi;

#[derive(Clone, Copy)]
enum Action {
    Catalog,
    Studies,
    StudyCurve,
    Feedback,
    AccountStrategies,
    Backtest,
    Activate,
    Deactivate,
    Execution,
    Start,
    StartPaper,
    Stop,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::AccountStrategies => "account-strategies",
            Self::Feedback => "feedback",
            Self::StudyCurve => "study-curve",
            Self::Studies => "studies",
            Self::Catalog => "catalog",
            Self::Backtest => "backtest",
            Self::Activate => "activate",
            Self::Deactivate => "deactivate",
            Self::Execution => "execution",
            Self::Start | Self::StartPaper => "execution-start",
            Self::Stop => "execution-stop",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Refusal {
    error: String,
}

#[derive(Debug)]
enum Failure {
    Invalid,
    Unavailable,
    NotFound,
    Forbidden,
    Conflict,
    TooLarge,
    Protocol,
    Timeout,
    ExecutionTimeout,
    Busy,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Invalid => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "Check the strategy, configuration and request headers.",
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "strategy_lab_unavailable",
                "Strategy lab is not configured or currently unavailable.",
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "The requested strategy or result was not found.",
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "The requested strategy action is not permitted.",
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "conflict",
                "Check the current strategy version and result before retrying.",
            ),
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "Request body is too large.",
            ),
            Self::Protocol => (
                StatusCode::BAD_GATEWAY,
                "invalid_strategy_response",
                "Strategy result could not be verified. Check the current state before retrying.",
            ),
            Self::ExecutionTimeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "request_timeout",
                EXECUTION_HINT,
            ),
            Self::Timeout => (StatusCode::GATEWAY_TIMEOUT, "request_timeout", TIMEOUT_HINT),
            Self::Busy => (
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "Strategy lab is busy.",
            ),
        };
        api_error(status, code, message)
    }
}

fn decode<T: DeserializeOwned>(code: Option<i32>, bytes: &[u8]) -> Result<T, Failure> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(Failure::Protocol);
    }
    match code {
        Some(0) => serde_json::from_slice(bytes).map_err(|_| Failure::Protocol),
        Some(2) => {
            let refusal: Refusal = serde_json::from_slice(bytes).map_err(|_| Failure::Protocol)?;
            Err(match refusal.error.as_str() {
                "invalid_request" => Failure::Invalid,
                "not_found" => Failure::NotFound,
                "forbidden" => Failure::Forbidden,
                "conflict" => Failure::Conflict,
                "unavailable" => Failure::Unavailable,
                _ => Failure::Protocol,
            })
        }
        _ => Err(Failure::Protocol),
    }
}

async fn invoke<T: DeserializeOwned>(
    s: &AppState,
    action: Action,
    payload: &[u8],
    check: impl FnOnce(&T) -> bool,
) -> Result<Json<T>, Failure> {
    let config = s.config.strategy_lab.as_ref().ok_or(Failure::Unavailable)?;
    let (code, bytes) = runner::run(config, action, s.config.accounts_enabled, payload)
        .await
        .map_err(|e| match (action, e) {
            (Action::Start | Action::StartPaper | Action::Stop, Failure::Timeout) => {
                Failure::ExecutionTimeout
            }
            (_, e) => e,
        })?;
    let output = decode(code, &bytes)?;
    if !check(&output) {
        return Err(Failure::Protocol);
    }
    Ok(Json(output))
}

type LabBody = Result<Json<Box<RawValue>>, JsonRejection>;

fn write_input<T: Serialize + DeserializeOwned>(
    s: &AppState,
    action: Action,
    query: Option<String>,
    headers: &HeaderMap,
    body: LabBody,
    check: impl FnOnce(&T) -> bool,
) -> Result<(T, Vec<u8>), Failure> {
    let key = backtests::lookup_key(headers).ok_or(Failure::Invalid)?;
    if query.is_some() {
        return Err(Failure::Invalid);
    }
    let Json(raw) = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Failure::TooLarge
        } else {
            Failure::Invalid
        }
    })?;
    // Derive(Deserialize) also accepts positional arrays for Rust structs.
    // Parse the typed form first (rejecting duplicate keys and numbers),
    // then require named objects for the request and nested controls.
    let input: T = serde_json::from_str(raw.get()).map_err(|_| Failure::Invalid)?;
    let named = serde_json::to_value(&input).map_err(|_| Failure::Invalid)?;
    if !check(&input)
        || serde_json::from_str::<serde_json::Value>(raw.get())
            .ok()
            .as_ref()
            != Some(&named)
    {
        return Err(Failure::Invalid);
    }
    let bytes = serde_json::to_vec(&input).map_err(|_| Failure::Invalid)?;
    let signal = matches!(action, Action::Activate | Action::Deactivate)
        .then(|| format!("{}@{}", named["strategy_id"], named["version"]));
    s.config
        .strategy_lab
        .as_ref()
        .ok_or(Failure::Unavailable)?
        .keys
        .bind(key, action, &bytes, signal.as_deref())?;
    Ok((input, bytes))
}

#[utoipa::path(get,path="/api/v1/strategy-lab",operation_id="strategyLabCatalog",security(("adminBearer"=[]),("adminSession"=[])),
    description="Private research catalog. The active preview is not the list of approved account strategies.",
    responses((status=200,body=LabCatalog),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
async fn catalog(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<LabCatalog>, Failure> {
    if query.is_some() {
        return Err(Failure::Invalid);
    }
    invoke(&s, Action::Catalog, b"{}", LabCatalog::valid).await
}

#[utoipa::path(post,path="/api/v1/strategy-lab/backtest",operation_id="strategyLabBacktest",security(("adminBearer"=[]),("adminSession"=[])),
    description="Compare a versioned strategy using Finance's configured offline data. Decimal values use text.",
    params(("Idempotency-Key"=String,Header,description="Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin"=Option<String>,Header,description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin. With a bearer, if sent, must match the configured HTTPS origin"),
        ("X-CSRF-Token"=Option<String>,Header,description="Required with the session cookie")),
    request_body=LabBacktest,
    responses((status=200,body=LabResult),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
async fn backtest(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: LabBody,
) -> Result<Json<LabResult>, Failure> {
    let (req, bytes) = write_input(
        &s,
        Action::Backtest,
        query,
        &headers,
        body,
        LabBacktest::valid,
    )?;
    invoke(&s, Action::Backtest, &bytes, |out: &LabResult| {
        out.matches(&req)
    })
    .await
}

#[utoipa::path(post,path="/api/v1/strategy-lab/activate",operation_id="strategyLabActivate",security(("adminBearer"=[]),("adminSession"=[])),
    description="Select this exact verified run for local signals and account binding. Never authorizes or submits orders.",
    params(("Idempotency-Key"=String,Header,description="Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin"=Option<String>,Header,description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin. With a bearer, if sent, must match the configured HTTPS origin"),
        ("X-CSRF-Token"=Option<String>,Header,description="Required with the session cookie")),
    request_body=LabActivate,
    responses((status=200,body=LabActive),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
async fn activate(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: LabBody,
) -> Result<Json<LabActive>, Failure> {
    let config = s.config.strategy_lab.as_ref().ok_or(Failure::Unavailable)?;
    let _guard = config.signal_switch.try_lock().map_err(|_| Failure::Busy)?;
    let (req, bytes) = write_input(
        &s,
        Action::Activate,
        query,
        &headers,
        body,
        LabActivate::valid,
    )?;
    invoke(&s, Action::Activate, &bytes, |out: &LabActive| {
        out.matches(&req, "active")
    })
    .await
}

#[utoipa::path(post,path="/api/v1/strategy-lab/deactivate",operation_id="strategyLabDeactivate",security(("adminBearer"=[]),("adminSession"=[])),
    description="Withdraw this exact run without switching accounts or submitting orders. Other selected runs remain eligible.",
    params(("Idempotency-Key"=String,Header,description="Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin"=Option<String>,Header,description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin. With a bearer, if sent, must match the configured HTTPS origin"),
        ("X-CSRF-Token"=Option<String>,Header,description="Required with the session cookie")),
    request_body=LabActivate,
    responses((status=200,body=LabActive),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
async fn deactivate(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: LabBody,
) -> Result<Json<LabActive>, Failure> {
    let config = s.config.strategy_lab.as_ref().ok_or(Failure::Unavailable)?;
    let _guard = config.signal_switch.try_lock().map_err(|_| Failure::Busy)?;
    let (req, bytes) = write_input(
        &s,
        Action::Deactivate,
        query,
        &headers,
        body,
        LabActivate::valid,
    )?;
    invoke(&s, Action::Deactivate, &bytes, |out: &LabActive| {
        out.matches(&req, "inactive")
    })
    .await
}
