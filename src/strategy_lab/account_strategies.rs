//! Read-only account worker projection. No credentials, controls or broker identifiers.
use super::{
    Action, Failure, invoke,
    wire::{decimal, sha},
};
use crate::{
    AppState, ErrorBody,
    accounts::alias,
    decisions::is_u64_text,
    subaccounts::{valid_strategy_id, valid_strategy_version},
};
use axum::{
    Json,
    extract::{RawQuery, State},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountStrategyCatalog {
    schema: String,
    strategies: Vec<AccountStrategyChoice>,
    receipts: Vec<AccountStrategyReceipt>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum AccountStrategyKind {
    Lab,
    Declaration,
    Minute,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AccountStrategyChoice {
    strategy_id: String,
    strategy_version: String,
    strategy_digest: String,
    title: String,
    kind: AccountStrategyKind,
    instrument: String,
    frequency: String,
    holding_bars: Option<u32>,
    inputs: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
enum AccountStrategyChannel {
    Paper,
    Live,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum AccountStrategyStatus {
    Disabled,
    SignalOnly,
    Waiting,
    Submitted,
    Holding,
    Filled,
    PartiallyFilledCancelled,
    Cancelled,
    Blocked,
    ReconcileRequired,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum AccountOrderSide {
    Buy,
    Sell,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum AccountOrderResult {
    Filled,
    PartiallyFilledCancelled,
    Cancelled,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AccountLastOrder {
    status: AccountOrderResult,
    side: AccountOrderSide,
    requested: u64,
    filled: u64,
    at_ns: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AccountStrategyReceipt {
    channel: AccountStrategyChannel,
    account_id: String,
    sub_account_id: String,
    strategy_id: String,
    strategy_version: String,
    strategy_digest: String,
    binding_revision: u64,
    instrument: Option<String>,
    inputs: Vec<String>,
    status: AccountStrategyStatus,
    reason: Option<String>,
    at_ns: String,
    signal_ns: Option<String>,
    held: Option<u64>,
    target: Option<u64>,
    stop_price: Option<String>,
    last_order: Option<AccountLastOrder>,
}

fn valid_time(s: &str) -> bool {
    s.len() <= 19 && s != "0" && is_u64_text(s)
}

fn valid_inputs(target: Option<&str>, inputs: &[String]) -> bool {
    let mut names = HashSet::new();
    inputs.len() <= 32
        && inputs.iter().all(|s| {
            (1..=128).contains(&s.len())
                && s.as_bytes()[0].is_ascii_alphanumeric()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                && names.insert(s.as_str())
        })
        && target.map_or(inputs.is_empty(), |t| names.contains(t))
}

const MAX_EXACT: u64 = (1 << 53) - 1;

impl AccountLastOrder {
    fn valid(&self) -> bool {
        valid_time(&self.at_ns)
            && (1..=MAX_EXACT).contains(&self.requested)
            && match self.status {
                AccountOrderResult::Filled => self.filled == self.requested,
                AccountOrderResult::Cancelled => self.filled == 0,
                AccountOrderResult::PartiallyFilledCancelled => {
                    (1..self.requested).contains(&self.filled)
                }
            }
    }
}

impl AccountStrategyReceipt {
    fn valid(&self) -> bool {
        alias(&self.account_id)
            && alias(&self.sub_account_id)
            && valid_strategy_id(&self.strategy_id)
            && valid_strategy_version(&self.strategy_version)
            && sha(&self.strategy_digest)
            && self.binding_revision <= MAX_EXACT
            && valid_inputs(self.instrument.as_deref(), &self.inputs)
            && valid_time(&self.at_ns)
            && self.signal_ns.as_deref().is_none_or(valid_time)
            && self.reason.as_deref().is_none_or(|s| {
                (1..=80).contains(&s.len())
                    && s.as_bytes()[0].is_ascii_lowercase()
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
            && self.held.is_none_or(|n| n <= MAX_EXACT)
            && self.target.is_none_or(|n| n <= MAX_EXACT)
            && self.stop_price.as_deref().is_none_or(|s| {
                let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
                decimal(s)
                    && whole.len() <= 64
                    && fraction.len() <= 128
                    && !s.starts_with('-')
                    && s.bytes().any(|b| matches!(b, b'1'..=b'9'))
            })
            && self.last_order.as_ref().is_none_or(AccountLastOrder::valid)
    }
}

impl AccountStrategyCatalog {
    fn valid(&self) -> bool {
        let mut keys = HashSet::new();
        let mut bindings = HashSet::new();
        self.schema == "account-strategies.v1"
            && self.strategies.len() <= 512
            && self.receipts.len() <= 512
            && self.strategies.iter().all(|s| {
                valid_strategy_id(&s.strategy_id)
                    && valid_strategy_version(&s.strategy_version)
                    && sha(&s.strategy_digest)
                    && keys.insert((&s.strategy_id, &s.strategy_version, &s.strategy_digest))
                    && !s.title.trim().is_empty()
                    && s.title.chars().count() <= 192
                    && !s.title.chars().any(char::is_control)
                    && matches!(s.frequency.as_str(), "1d" | "1m")
                    && s.holding_bars.is_none_or(|n| (1..=100000).contains(&n))
                    && valid_inputs(Some(&s.instrument), &s.inputs)
            })
            && self.receipts.iter().all(|r| {
                r.valid() && bindings.insert((&r.channel, &r.account_id, &r.sub_account_id))
            })
    }
}

#[utoipa::path(get,path="/api/v1/strategy-lab/account-strategies",operation_id="strategyLabAccountStrategies",security(("adminBearer"=[]),("adminSession"=[])),
    description="Read available strategy versions and the latest Paper and Live account worker receipts. Does not authorize orders.",
    responses((status=200,body=AccountStrategyCatalog),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),
    (status=429,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn read(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<AccountStrategyCatalog>, Failure> {
    if query.is_some() {
        return Err(Failure::Invalid);
    }
    if !s.config.accounts_enabled {
        return Err(Failure::Unavailable);
    }
    invoke(
        &s,
        Action::AccountStrategies,
        b"{}",
        AccountStrategyCatalog::valid,
    )
    .await
}
