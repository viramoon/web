//! Legacy single-window controls. Their revision is an opaque hash, distinct
//! from the integer revision of an account binding.
use super::{
    Action, Failure, LabBody, invoke,
    wire::{id, sha, version},
    write_input,
};
use crate::{AppState, ErrorBody, decisions::is_u64_text};
use axum::{
    Json,
    extract::{RawQuery, State},
    http::HeaderMap,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub(crate) const EXECUTION: &str = "/api/v1/strategy-lab/execution";
pub(crate) const START: &str = "/api/v1/strategy-lab/execution/start";
pub(crate) const STOP: &str = "/api/v1/strategy-lab/execution/stop";
pub(crate) const EXECUTION_HINT: &str =
    "Outcome unknown. Read the execution state and last receipt before retrying.";

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabChannel {
    Simulate,
    Paper,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabExecutionStatus {
    Unbound,
    Inactive,
    Armed,
    Waiting,
    Executed,
    Blocked,
    Stopped,
    ReconcileRequired,
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabPhase {
    Entry,
    Stop,
    Close,
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabReceiptStatus {
    Simulated,
    Filled,
    Unchanged,
    Blocked,
    Pending,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabReceipt {
    date: NaiveDate,
    phase: LabPhase,
    status: LabReceiptStatus,
    /// UTC nanoseconds, transmitted as text without rounding.
    at_ns: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabExecutionChange {
    strategy_id: String,
    version: String,
    run_id: String,
    /// Echo the observed host channel. This is not a channel selector.
    channel: LabChannel,
    /// The revision observed immediately before confirmation.
    binding_revision: String,
    confirm: bool,
}

impl LabExecutionChange {
    fn valid(&self) -> bool {
        self.confirm
            && id(&self.strategy_id)
            && version(&self.version)
            && sha(&self.run_id)
            && sha(&self.binding_revision)
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabExecution {
    ready: bool,
    #[schema(required = true)]
    channel: Option<LabChannel>,
    #[schema(required = true)]
    binding_revision: Option<String>,
    #[schema(required = true)]
    strategy_id: Option<String>,
    #[schema(required = true)]
    version: Option<String>,
    #[schema(required = true)]
    run_id: Option<String>,
    enabled: bool,
    status: LabExecutionStatus,
    #[schema(required = true)]
    last_receipt: Option<LabReceipt>,
}

impl LabExecution {
    fn valid(&self) -> bool {
        use LabExecutionStatus::*;
        if self.status == Unbound {
            return !self.ready
                && !self.enabled
                && self.channel.is_none()
                && self.strategy_id.is_none()
                && self.version.is_none()
                && self.run_id.is_none()
                && self.binding_revision.is_none()
                && self.last_receipt.is_none();
        }
        let Some(channel) = self.channel else {
            return false;
        };
        let consistent = match self.status {
            Armed | Waiting => self.enabled,
            // An entry may leave exposure open. A completed window does not.
            Executed => self.last_receipt.is_some(),
            _ => !self.enabled,
        };
        consistent
            && self.strategy_id.as_deref().is_some_and(id)
            && self.version.as_deref().is_some_and(version)
            && self.run_id.as_deref().is_some_and(sha)
            && self.binding_revision.as_deref().is_some_and(sha)
            && self.last_receipt.as_ref().is_none_or(|r| {
                is_u64_text(&r.at_ns)
                    && r.at_ns != "0"
                    && !matches!(
                        (channel, r.status),
                        (LabChannel::Simulate, LabReceiptStatus::Filled)
                            | (LabChannel::Paper, LabReceiptStatus::Simulated)
                    )
            })
    }

    fn matches(&self, input: &LabExecutionChange, start: bool) -> bool {
        // A successful transition rotates binding_revision. Validate the new
        // revision but match the immutable channel, strategy and exact run.
        self.valid()
            && self.enabled == start
            && self.channel == Some(input.channel)
            && self.strategy_id.as_ref() == Some(&input.strategy_id)
            && self.version.as_ref() == Some(&input.version)
            && self.run_id.as_ref() == Some(&input.run_id)
    }

    fn enforce_access(&mut self, accounts: bool) {
        if self.channel == Some(LabChannel::Paper) && !accounts {
            self.ready = false;
        }
    }
}

#[utoipa::path(get,path="/api/v1/strategy-lab/execution",operation_id="strategyLabExecution",security(("adminBearer"=[]),("adminSession"=[])),
    description="Read a legacy simulate or Paper window and its last receipt. This is not an account switch or execution permit.",
    responses((status=200,body=LabExecution),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=409,body=ErrorBody),(status=422,body=ErrorBody),(status=429,body=ErrorBody),
    (status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn state(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<LabExecution>, Failure> {
    if query.is_some() {
        return Err(Failure::Invalid);
    }
    let mut state = invoke(&s, Action::Execution, b"{}", LabExecution::valid).await?;
    state.enforce_access(s.config.accounts_enabled);
    Ok(state)
}

async fn change(
    s: &AppState,
    query: Option<String>,
    headers: &HeaderMap,
    body: LabBody,
    action: Action,
) -> Result<Json<LabExecution>, Failure> {
    let (req, bytes) = write_input(s, action, query, headers, body, LabExecutionChange::valid)?;
    let start = matches!(action, Action::Start);
    let action = if start && req.channel == LabChannel::Paper {
        if !s.config.accounts_enabled {
            return Err(Failure::Forbidden);
        }
        Action::StartPaper
    } else {
        action
    };
    let mut state = invoke(s, action, &bytes, |state: &LabExecution| {
        state.matches(&req, start)
    })
    .await?;
    state.enforce_access(s.config.accounts_enabled);
    Ok(state)
}

#[utoipa::path(post,path="/api/v1/strategy-lab/execution/start",operation_id="strategyLabExecutionStart",security(("adminBearer"=[]),("adminSession"=[])),
    description="Confirm an existing legacy window only. New account strategies use the sub-account binding and mode controls.",
    params(("Idempotency-Key"=String,Header,description="Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin"=Option<String>,Header,description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin. With a bearer, if sent, must match the configured HTTPS origin"),
        ("X-CSRF-Token"=Option<String>,Header,description="Required with the session cookie")),
    request_body=LabExecutionChange,
    responses((status=200,body=LabExecution),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn start(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: LabBody,
) -> Result<Json<LabExecution>, Failure> {
    change(&s, query, &headers, body, Action::Start).await
}

#[utoipa::path(post,path="/api/v1/strategy-lab/execution/stop",operation_id="strategyLabExecutionStop",security(("adminBearer"=[]),("adminSession"=[])),
    description="Stop the matching legacy window. Does not cancel orders or liquidate positions.",
    params(("Idempotency-Key"=String,Header,description="Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin"=Option<String>,Header,description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin. With a bearer, if sent, must match the configured HTTPS origin"),
        ("X-CSRF-Token"=Option<String>,Header,description="Required with the session cookie")),
    request_body=LabExecutionChange,
    responses((status=200,body=LabExecution),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn stop(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: LabBody,
) -> Result<Json<LabExecution>, Failure> {
    change(&s, query, &headers, body, Action::Stop).await
}
