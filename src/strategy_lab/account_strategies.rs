//! The owner projection is independent of the research catalog and of legacy
//! single-window execution. No broker account, path or raw input is returned.
use super::{
    Action, Failure, invoke,
    wire::{decimal, sha},
};
use crate::{
    AppState, ErrorBody,
    accounts::{alias, contains_account_identifier},
    decisions::is_u64_text,
    subaccounts::{valid_strategy_id, valid_strategy_version},
};
use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State, rejection::BytesRejection},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::value::RawValue;
use std::collections::{HashMap, HashSet};
use utoipa::ToSchema;

const MAX_ROWS: usize = 512;
const MAX_EXACT_INTEGER: u64 = (1 << 53) - 1;

// Struct deserialization also accepts positional arrays. This projection
// requires named objects, with no duplicate, missing or additional fields.
fn rows<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    let rows = Vec::<&RawValue>::deserialize(d)?;
    if rows.len() > MAX_ROWS {
        return Err(D::Error::custom("too many rows"));
    }
    rows.into_iter()
        .map(|row| {
            if !row.get().starts_with('{') {
                return Err(D::Error::custom("object required"));
            }
            serde_json::from_str(row.get()).map_err(D::Error::custom)
        })
        .collect()
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountStrategyCatalog {
    #[schema(pattern = r"^account-strategies\.v1$")]
    schema: String,
    /// Approved choices shared by both channels, independent of order permissions.
    #[serde(deserialize_with = "rows")]
    #[schema(max_items = 512)]
    strategies: Vec<AccountStrategyChoice>,
    /// Last observation per channel and account pair. May predate a switch.
    #[serde(deserialize_with = "rows")]
    #[schema(max_items = 512)]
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
    /// Exact selected run ID or independently approved declaration digest.
    #[schema(pattern = r"^[a-f0-9]{64}$")]
    strategy_digest: String,
    #[schema(min_length = 1, max_length = 192)]
    title: String,
    kind: AccountStrategyKind,
    instrument: String,
    #[schema(pattern = r"^(1d|1m)$")]
    frequency: String,
    /// Null for a variable holding period.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, minimum = 1, maximum = 100000)]
    holding_bars: Option<u32>,
    #[schema(min_items = 1, max_items = 32)]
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
    #[schema(minimum = 1, maximum = 9007199254740991_u64)]
    requested: u64,
    #[schema(maximum = 9007199254740991_u64)]
    filled: u64,
    #[schema(pattern = r"^[1-9][0-9]{0,18}$")]
    at_ns: String,
}

impl AccountLastOrder {
    fn valid(&self) -> bool {
        valid_time(&self.at_ns)
            && (1..=MAX_EXACT_INTEGER).contains(&self.requested)
            && match self.status {
                AccountOrderResult::Filled => self.filled == self.requested,
                AccountOrderResult::Cancelled => self.filled == 0,
                AccountOrderResult::PartiallyFilledCancelled => {
                    (1..self.requested).contains(&self.filled)
                }
            }
    }
}

fn last_order<'de, D: Deserializer<'de>>(d: D) -> Result<Option<AccountLastOrder>, D::Error> {
    Option::<&RawValue>::deserialize(d)?
        .map(|raw| {
            if !raw.get().starts_with('{') {
                return Err(D::Error::custom("order object required"));
            }
            serde_json::from_str(raw.get()).map_err(D::Error::custom)
        })
        .transpose()
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AccountStrategyReceipt {
    channel: AccountStrategyChannel,
    account_id: String,
    sub_account_id: String,
    strategy_id: String,
    strategy_version: String,
    #[schema(pattern = r"^[a-f0-9]{64}$")]
    strategy_digest: String,
    #[schema(maximum = 9007199254740991_u64)]
    binding_revision: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true)]
    instrument: Option<String>,
    #[schema(max_items = 32)]
    inputs: Vec<String>,
    status: AccountStrategyStatus,
    /// Machine code. commission_over_reserve indicates a booked fill that needs reconciliation.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, pattern = r"^[a-z][a-z0-9_]{0,79}$")]
    reason: Option<String>,
    /// UTC nanoseconds, as exact text.
    #[schema(pattern = r"^[1-9][0-9]{0,18}$")]
    at_ns: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, pattern = r"^[1-9][0-9]{0,18}$")]
    signal_ns: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, maximum = 9007199254740991_u64)]
    held: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, maximum = 9007199254740991_u64)]
    target: Option<u64>,
    /// Positive decimal text. The account ledger remains authoritative.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, pattern = r"^[0-9]{1,64}(\.[0-9]{1,128})?$")]
    stop_price: Option<String>,
    /// Last terminal order for this binding. Older workers may omit it.
    #[serde(default, deserialize_with = "last_order")]
    last_order: Option<AccountLastOrder>,
}

fn title(s: &str) -> bool {
    !s.trim().is_empty()
        && s.chars().count() <= 192
        && !s.chars().any(char::is_control)
        && !contains_account_identifier(s)
        && !s.contains("://")
        && !s.contains('\\')
        && !s.split_whitespace().any(|word| {
            ["/", "~/", "./", "../"]
                .iter()
                .any(|prefix| word.starts_with(prefix))
        })
}

fn dependencies(instrument: Option<&str>, inputs: &[String]) -> bool {
    let Some(target) = instrument else {
        return inputs.is_empty();
    };
    let mut seen = HashSet::new();
    (1..=32).contains(&inputs.len())
        && inputs.iter().all(|s| {
            (1..=128).contains(&s.len())
                && s.as_bytes()[0].is_ascii_alphanumeric()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                && !contains_account_identifier(s)
                && seen.insert(s.as_str())
        })
        && seen.contains(target)
}

fn positive_price(s: &str) -> bool {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    decimal(s)
        && whole.len() <= 64
        && fraction.len() <= 128
        && !s.starts_with('-')
        && s.bytes().any(|b| matches!(b, b'1'..=b'9'))
}

fn valid_time(s: &str) -> bool {
    s.len() <= 19 && s != "0" && is_u64_text(s)
}

fn reason(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !contains_account_identifier(s)
}

impl AccountStrategyCatalog {
    fn valid(&self) -> bool {
        let mut choices = HashMap::new();
        let mut receipts = HashSet::new();
        self.schema == "account-strategies.v1"
            && self.strategies.iter().all(|s| {
                valid_strategy_id(&s.strategy_id)
                    && valid_strategy_version(&s.strategy_version)
                    && sha(&s.strategy_digest)
                    && title(&s.title)
                    && matches!(s.frequency.as_str(), "1d" | "1m")
                    && s.holding_bars.is_none_or(|n| (1..=100000).contains(&n))
                    && dependencies(Some(&s.instrument), &s.inputs)
                    && choices
                        .insert((&s.strategy_id, &s.strategy_version, &s.strategy_digest), s)
                        .is_none()
            })
            && self.receipts.iter().all(|r| {
                // A retired strategy may still have an outstanding receipt. If
                // resolution succeeded, an exact choice must have the same inputs.
                let choice =
                    choices.get(&(&r.strategy_id, &r.strategy_version, &r.strategy_digest));
                alias(&r.account_id)
                    && !contains_account_identifier(&r.account_id)
                    && alias(&r.sub_account_id)
                    && !contains_account_identifier(&r.sub_account_id)
                    && valid_strategy_id(&r.strategy_id)
                    && valid_strategy_version(&r.strategy_version)
                    && sha(&r.strategy_digest)
                    && r.binding_revision <= MAX_EXACT_INTEGER
                    && dependencies(r.instrument.as_deref(), &r.inputs)
                    && r.instrument.as_ref().is_none_or(|v| {
                        choice.is_none_or(|s| &s.instrument == v && s.inputs == r.inputs)
                    })
                    && r.reason.as_deref().is_none_or(reason)
                    && (r.reason.as_deref() != Some("commission_over_reserve")
                        || matches!(r.status, AccountStrategyStatus::ReconcileRequired))
                    && valid_time(&r.at_ns)
                    && r.signal_ns.as_deref().is_none_or(valid_time)
                    && r.held.is_none_or(|n| n <= MAX_EXACT_INTEGER)
                    && r.target.is_none_or(|n| n <= MAX_EXACT_INTEGER)
                    && r.stop_price.as_deref().is_none_or(positive_price)
                    && r.last_order.as_ref().is_none_or(AccountLastOrder::valid)
                    && receipts.insert((&r.channel, &r.account_id, &r.sub_account_id))
            })
    }
}

async fn catalog(s: &AppState) -> Result<Json<AccountStrategyCatalog>, Failure> {
    if !s.config.accounts_enabled {
        return Err(Failure::Unavailable);
    }
    invoke(
        s,
        Action::AccountStrategies,
        b"{}",
        AccountStrategyCatalog::valid,
    )
    .await
}

pub(crate) async fn approved_strategy(
    s: &AppState,
    version_ref: &str,
    digest: &str,
) -> Result<bool, Response> {
    let selected = catalog(s).await.map_err(IntoResponse::into_response)?;
    Ok(selected.strategies.iter().any(|strategy| {
        strategy.strategy_digest == digest
            && version_ref.split_once("@v")
                == Some((&strategy.strategy_id, &strategy.strategy_version))
    }))
}

#[utoipa::path(get,path="/api/v1/strategy-lab/account-strategies",operation_id="strategyLabAccountStrategies",security(("adminBearer"=[]),("adminSession"=[])),
    description="Read approved account strategies and last observations. Match channel, entity, sub-account, strategy, digest and revision before displaying a receipt. Does not authorize or submit orders.",
    responses((status=200,body=AccountStrategyCatalog),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),
    (status=429,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn read(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<AccountStrategyCatalog>, Failure> {
    if query.is_some() || !body.is_ok_and(|b| b.is_empty()) {
        return Err(Failure::Invalid);
    }
    catalog(&s).await
}
