//! Administrator-only reads. Finance provides a local, normalized projection.
//! Neither the raw venue identity nor exchange credentials belong in Web.
use crate::{AppState, api_error, finance::Fault};
use axum::{
    Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::Utc;
use finance_client::{
    apis::accounts_api,
    models::{AccountActivityPage, AccountDay, AccountOverview},
};
use serde::Deserialize;
use serde_json::Value;

pub(crate) const OVERVIEW: &str = "/api/v1/accounts";
pub(crate) const ACTIVITY: &str = "/api/v1/accounts/activity";

#[derive(Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub(crate) struct Selection {
    pub(crate) account: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activity {
    account: String,
    kind: String,
    symbol: Option<String>,
    strategy: Option<String>,
    group_id: Option<String>,
    from_ms: Option<i64>,
    until_ms: Option<i64>,
    limit: Option<u32>,
    cursor: Option<String>,
}

pub(crate) enum ReadError {
    Invalid,
    Missing,
    Finance(Fault),
}
impl From<Fault> for ReadError {
    fn from(f: Fault) -> Self {
        Self::Finance(f)
    }
}
impl IntoResponse for ReadError {
    fn into_response(self) -> Response {
        match self {
            Self::Invalid => api_error(
                StatusCode::BAD_REQUEST,
                "invalid_account_query",
                "Invalid account filter",
            ),
            Self::Missing => api_error(
                StatusCode::NOT_FOUND,
                "account_unavailable",
                "Account unavailable",
            ),
            Self::Finance(f) => f.into_response(),
        }
    }
}

pub(crate) fn alias(s: &str) -> bool {
    (1..=31).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !s
            .strip_prefix("du")
            .or_else(|| s.strip_prefix('u'))
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn decimal(s: &str) -> bool {
    let value = s.strip_prefix('-').unwrap_or(s);
    let (units, fraction) = value
        .split_once('.')
        .map_or((value, None), |(l, r)| (l, Some(r)));
    (1..=48).contains(&units.len())
        && (units.len() == 1 || !units.starts_with('0'))
        && units.bytes().all(|b| b.is_ascii_digit())
        && fraction
            .is_none_or(|f| (1..=32).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn name(s: &str) -> bool {
    (1..=79).contains(&s.len())
        && s.trim() == s
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:+@ -".contains(&b))
        && !contains_account_identifier(s)
}

pub(crate) fn contains_account_identifier(s: &str) -> bool {
    s.split(|c: char| !c.is_ascii_alphanumeric()).any(|term| {
        let lower = term.to_ascii_lowercase();
        lower
            .strip_prefix("0x")
            .is_some_and(|v| v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            || lower
                .strip_prefix("du")
                .or_else(|| lower.strip_prefix('u'))
                .is_some_and(|v| v.len() >= 4 && v.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn fingerprint(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn cursor(s: &str) -> bool {
    s.split_once('.').is_some_and(|(at, key)| {
        fingerprint(key)
            && at
                .parse::<i64>()
                .is_ok_and(|v| (1..4_102_444_800_000).contains(&v) && v.to_string() == at)
    })
}

// Validate the *generated model*, so fields outside the pinned contract never
// pass through. Amounts must remain exact decimal strings across both hops.
fn safe(key: &str, value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(n) => n.is_u64() && n.as_u64().is_some_and(|v| v <= 9_007_199_254_740_991),
        Value::Object(m) => m.iter().all(|(k, v)| {
            // Cash movements can be denominated in a venue-specific token.
            let token = k == "currency" && m.get("kind").and_then(Value::as_str) == Some("flow");
            safe(if token { "fee_currency" } else { k }, v)
        }),
        Value::Array(a) => a.iter().all(|v| safe(key, v)),
        Value::String(s) => match key {
            "id" | "account" => alias(s),
            "source" => matches!(
                s.as_str(),
                "ibkr"
                    | "hyperliquid"
                    | "hyperliquid_spot"
                    | "binance_usdm"
                    | "binance_spot"
                    | "statement"
            ),
            "mode" => matches!(s.as_str(), "live" | "paper" | "simulation" | "backtest"),
            "state" => matches!(
                s.as_str(),
                "disconnected" | "available" | "ready" | "stale" | "error"
            ),
            "account_type" => matches!(
                s.as_str(),
                "cash" | "margin" | "spot" | "perpetual" | "portfolio" | "unknown"
            ),
            "fee_currency" => {
                (1..=16).contains(&s.len())
                    && s.bytes().all(|v| v.is_ascii_alphanumeric())
                    && name(s)
            }
            "currency" => {
                (2..=15).contains(&s.len())
                    && s.as_bytes()[0].is_ascii_uppercase()
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            }
            "view_id" | "event_id" | "order_key" | "trace" => fingerprint(s),
            "next_cursor" => cursor(s),
            "kind" | "strategy" | "sector" | "group_id" | "name" | "symbol" | "bucket"
            | "dimension" | "day" | "asset" | "axis" | "status" | "action" => name(s),
            "issues" | "failure" | "check" => {
                (1..=48).contains(&s.len())
                    && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            }
            _ => decimal(s),
        },
    }
}

fn checked<T: serde::Serialize>(value: T) -> Result<T, ReadError> {
    if !serde_json::to_value(&value).is_ok_and(|body| safe("", &body)) {
        return Err(Fault::invalid_response().into());
    }
    Ok(value)
}

// Finance computes and verifies the return chain in exact arithmetic.
// Keep separate valuations within the same UTC date and preserve missing values.
fn valid_history(history: &[AccountDay]) -> bool {
    use crate::research::evidence::Exact;
    let text = |v: &Option<Option<String>>| v.as_ref().is_some_and(Option::is_some);
    history.len() <= 1500
        && history.windows(2).all(|w| w[0].at_ms < w[1].at_ms)
        && history.iter().enumerate().all(|(i, point)| {
            chrono::DateTime::from_timestamp_millis(point.at_ms)
                .is_some_and(|t| t.date_naive().to_string() == point.day)
                && (!text(&point.twr_return_pct) || text(&point.equity))
                && point
                    .net_cash_flow
                    .as_ref()
                    .and_then(Option::as_deref)
                    .is_none_or(|flow| {
                        i > 0
                            && point
                                .external
                                .as_ref()
                                .and_then(Option::as_deref)
                                .and_then(Exact::research)
                                .is_some_and(|v| Some(v) == Exact::research(flow))
                    })
        })
}

pub(crate) async fn read(
    s: &AppState,
    account: Option<String>,
) -> Result<AccountOverview, ReadError> {
    if account.as_deref().is_some_and(|a| !alias(a)) {
        return Err(ReadError::Invalid);
    }
    if !s.config.accounts_enabled {
        return Ok(AccountOverview::new(
            Vec::new(),
            Utc::now().timestamp_millis(),
            "disconnected".into(),
        ));
    }
    let result = s
        .finance
        .read_accounts(|cfg| {
            let selected = account.clone();
            async move { accounts_api::account_overview(&cfg, selected.as_deref()).await }
        })
        .await?;
    let mut seen = std::collections::BTreeSet::new();
    if result.accounts.len() > 24
        || result.state
            != if result.accounts.is_empty() {
                "disconnected"
            } else {
                "available"
            }
        || result.accounts.iter().any(|v| {
            !seen.insert(&v.id)
                || !valid_history(&v.history)
                || account.as_ref().is_some_and(|a| v.id != *a)
                || !matches!(v.state.as_str(), "ready" | "stale" | "error")
                || (v.state != "error" && v.as_of_ms.flatten().is_none())
        })
    {
        return Err(Fault::invalid_response().into());
    }
    checked(result)
}

async fn overview(
    State(s): State<AppState>,
    query: Result<Query<Selection>, QueryRejection>,
) -> Result<Json<AccountOverview>, ReadError> {
    let Query(q) = query.map_err(|_| ReadError::Invalid)?;
    read(&s, q.account).await.map(Json)
}

async fn activity(
    State(s): State<AppState>,
    query: Result<Query<Activity>, QueryRejection>,
) -> Result<Json<AccountActivityPage>, ReadError> {
    let Query(q) = query.map_err(|_| ReadError::Invalid)?;
    if !alias(&q.account)
        || !matches!(
            q.kind.as_str(),
            "trade" | "fill" | "order" | "flow" | "group"
        )
        || ![
            q.symbol.as_deref(),
            q.strategy.as_deref(),
            q.group_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .all(name)
        || q.from_ms.unwrap_or(0) < 0
        || q.from_ms.unwrap_or(0) >= q.until_ms.unwrap_or(4_102_444_800_000)
        || q.until_ms.is_some_and(|v| v > 4_102_444_800_000)
        || !(1..=100).contains(&q.limit.unwrap_or(50))
        || !q.cursor.as_deref().is_none_or(cursor)
    {
        return Err(ReadError::Invalid);
    }
    if !s.config.accounts_enabled {
        return Err(ReadError::Missing);
    }
    let query = &q;
    let result = s
        .finance
        .read_accounts(|cfg| async move {
            accounts_api::account_activity(
                &cfg,
                &query.account,
                &query.kind,
                query.symbol.as_deref(),
                query.strategy.as_deref(),
                query.group_id.as_deref(),
                query.from_ms,
                query.until_ms,
                query.limit,
                query.cursor.as_deref(),
            )
            .await
        })
        .await?;
    if result.account != q.account
        || !matches!(result.state.as_str(), "ready" | "stale" | "error")
        || result.items.len() > q.limit.unwrap_or(50) as usize
        || result.items.iter().any(|row| {
            row.kind != q.kind
                || q.symbol
                    .as_ref()
                    .is_some_and(|v| row.symbol.as_ref().and_then(Option::as_ref) != Some(v))
                || q.strategy
                    .as_ref()
                    .is_some_and(|v| row.strategy.as_ref().and_then(Option::as_ref) != Some(v))
                || q.group_id
                    .as_ref()
                    .is_some_and(|v| row.group_id.as_ref().and_then(Option::as_ref) != Some(v))
                || row.at_ms < q.from_ms.unwrap_or(0)
                || row.at_ms >= q.until_ms.unwrap_or(4_102_444_800_000)
        })
    {
        return Err(Fault::invalid_response().into());
    }
    checked(result).map(Json)
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(OVERVIEW, get(overview))
        .route(ACTIVITY, get(activity))
        .merge(crate::subaccounts::account_routes())
}

pub(crate) fn register_openapi(spec: &mut Value, upstream: &Value) {
    for (path, id) in [(OVERVIEW, "accountOverview"), (ACTIVITY, "accountActivity")] {
        crate::market_reads::register_read_operation(spec, upstream, path, path, id);
        crate::market_options::register_referenced_schemas(
            &upstream["paths"][path]["get"]["responses"]["200"],
            &mut spec["components"]["schemas"],
            &upstream["components"]["schemas"],
        );
    }
    crate::subaccounts::register_openapi(spec, upstream);
}

#[cfg(test)]
mod tests;
