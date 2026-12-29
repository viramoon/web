use crate::{
    AppState, ErrorBody,
    accounts::{self, ReadError, Selection},
};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use chrono::{DateTime, NaiveDate, Utc};
use finance_client::models::{AccountDay, AccountHolding, AccountSummary};
#[cfg(test)]
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use utoipa::ToSchema;

pub(crate) const PATH: &str = "/api/v1/portfolio";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(transparent)]
#[schema(value_type = String, pattern = r"^-?(0|[1-9][0-9]{0,47})(\.[0-9]{1,32})?$")]
pub(crate) struct PortfolioDecimal<T: std::fmt::Display = String>(
    #[serde(serialize_with = "decimal_text")] pub(crate) T,
);

impl<'de> Deserialize<'de> for PortfolioDecimal<String> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ExactDecimalVisitor;
        impl de::Visitor<'_> for ExactDecimalVisitor {
            type Value = PortfolioDecimal<String>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an exact decimal string (never a JSON float or number)")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if accounts::decimal(value) {
                    Ok(PortfolioDecimal(value.to_owned()))
                } else {
                    Err(E::custom("invalid exact decimal string"))
                }
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                if accounts::decimal(&value) {
                    Ok(PortfolioDecimal(value))
                } else {
                    Err(E::custom("invalid exact decimal string"))
                }
            }
        }
        deserializer.deserialize_str(ExactDecimalVisitor)
    }
}

fn decimal_text<S: Serializer, T: std::fmt::Display>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PortfolioDisconnectReason {
    #[serde(rename = "account_source_unconfigured")]
    SourceUnconfigured,
    #[serde(rename = "account_selection_required")]
    SelectionRequired,
    #[serde(rename = "account_unavailable")]
    Unavailable,
}

#[derive(Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum PortfolioView {
    Disconnected { reason: PortfolioDisconnectReason },
    Available { snapshot: Box<PortfolioSnapshot> },
}

#[derive(Serialize, ToSchema)]
pub(crate) struct PortfolioSnapshot {
    /// Local alias and explicit wallet classification for the selected account.
    account_id: Option<String>,
    mode: Option<String>,
    source: Option<String>,
    account_type: Option<String>,
    as_of: DateTime<Utc>,
    session_date: NaiveDate,
    /// Base currency for account amounts, P&L, and exposure values.
    #[schema(pattern = "^[A-Z][A-Z0-9]{1,14}$")]
    currency: String,
    equity: PortfolioDecimal,
    balances: PortfolioBalances,
    daily_pnl: PortfolioPnl,
    cumulative_pnl: PortfolioPnl,
    /// Points in ascending time order, in the account's base currency.
    equity_history: Vec<PortfolioEquityPoint>,
    positions: Vec<PortfolioPosition>,
    exposure: PortfolioExposure,
}

#[derive(Serialize, ToSchema)]
struct PortfolioBalances {
    cash: PortfolioDecimal,
    margin_used: Option<PortfolioDecimal>,
    margin_available: Option<PortfolioDecimal>,
}

#[derive(Serialize, ToSchema)]
struct PortfolioPnl {
    realized: Option<PortfolioDecimal>,
    unrealized: Option<PortfolioDecimal>,
}

#[derive(Serialize, ToSchema)]
struct PortfolioEquityPoint {
    at: DateTime<Utc>,
    equity: PortfolioDecimal,
    daily_pnl: Option<PortfolioPnl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    net_cash_flow: Option<PortfolioDecimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    twr_return_pct: Option<PortfolioDecimal>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum PortfolioAssetClass {
    Stock,
    Etf,
    Crypto,
    Option,
    Other,
}

#[derive(Serialize, ToSchema)]
struct PortfolioPosition {
    instrument_id: String,
    asset_class: PortfolioAssetClass,
    sector: Option<String>,
    quantity: PortfolioDecimal,
    /// Unit costs and quote prices use the instrument quote currency.
    #[schema(pattern = "^[A-Z][A-Z0-9]{1,14}$")]
    quote_currency: String,
    average_cost: Option<PortfolioDecimal>,
    mark_price: Option<PortfolioDecimal>,
    market_value: Option<PortfolioDecimal>,
    /// Signed percent of account equity, expressed in percentage points.
    weight_pct: Option<PortfolioDecimal>,
    realized_pnl: Option<PortfolioDecimal>,
    unrealized_pnl: Option<PortfolioDecimal>,
    /// Per-contract option Greeks from the authorized source when available.
    greeks: Option<PortfolioPositionGreeks>,
}

#[derive(Serialize, ToSchema)]
struct PortfolioPositionGreeks {
    delta: Option<PortfolioDecimal>,
    gamma: Option<PortfolioDecimal>,
    theta: Option<PortfolioDecimal>,
    vega: Option<PortfolioDecimal>,
    rho: Option<PortfolioDecimal>,
}

#[derive(Serialize, ToSchema)]
struct PortfolioExposure {
    asset_classes: Vec<PortfolioAssetExposure>,
    sectors: Vec<PortfolioSectorExposure>,
}

#[derive(Serialize, ToSchema)]
struct PortfolioAssetExposure {
    asset_class: PortfolioAssetClass,
    market_value: Option<PortfolioDecimal>,
    weight_pct: Option<PortfolioDecimal>,
}

#[derive(Serialize, ToSchema)]
struct PortfolioSectorExposure {
    /// Null represents exposure without a reported sector.
    sector: Option<String>,
    market_value: Option<PortfolioDecimal>,
    weight_pct: Option<PortfolioDecimal>,
}

#[utoipa::path(
    get,
    path = "/api/v1/portfolio",
    operation_id = "get_portfolio",
    params(Selection),
    security(("adminBearer" = []), ("adminSession" = [])),
    responses(
        (status = 200, body = PortfolioView),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 400, body = ErrorBody),
        (status = 502, body = ErrorBody),
        (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)
    )
)]
pub(crate) async fn portfolio(
    State(s): State<AppState>,
    query: Result<Query<Selection>, QueryRejection>,
) -> Result<Json<PortfolioView>, ReadError> {
    let Query(selection) = query.map_err(|_| ReadError::Invalid)?;
    let requested = selection.account.is_some();
    let mut data = accounts::read(&s, selection.account).await?;
    if data.accounts.len() > 1 {
        return Ok(Json(PortfolioView::Disconnected {
            reason: PortfolioDisconnectReason::SelectionRequired,
        }));
    }
    let reason = if data.accounts.is_empty() && !requested {
        PortfolioDisconnectReason::SourceUnconfigured
    } else {
        PortfolioDisconnectReason::Unavailable
    };
    // This compatibility view has no stale/error banner. Only expose a
    // fresh, explicitly selected snapshot with all mandatory balances.
    Ok(Json(match data.accounts.pop().and_then(snapshot) {
        Some(snapshot) => PortfolioView::Available {
            snapshot: Box::new(snapshot),
        },
        None => PortfolioView::Disconnected { reason },
    }))
}

fn amount(input: Option<Option<String>>) -> Option<PortfolioDecimal> {
    input.flatten().map(PortfolioDecimal)
}

fn classify(asset: &str) -> PortfolioAssetClass {
    match asset {
        "stock" => PortfolioAssetClass::Stock,
        "etf" => PortfolioAssetClass::Etf,
        "option" => PortfolioAssetClass::Option,
        "crypto" | "spot" | "perpetual" => PortfolioAssetClass::Crypto,
        _ => PortfolioAssetClass::Other,
    }
}

fn position(h: AccountHolding, unit: &str) -> PortfolioPosition {
    let greeks = if h.currency == unit
        && [&h.delta, &h.gamma, &h.theta, &h.vega, &h.rho]
            .iter()
            .any(|x| matches!(x, Some(Some(_))))
    {
        Some(PortfolioPositionGreeks {
            delta: amount(h.delta),
            gamma: amount(h.gamma),
            theta: amount(h.theta),
            vega: amount(h.vega),
            rho: amount(h.rho),
        })
    } else {
        None
    };
    let instrument_id = if h.bucket == "net" {
        h.symbol
    } else {
        format!("{} [{}]", h.symbol, h.bucket)
    };
    let same = h.currency == unit;
    PortfolioPosition {
        instrument_id,
        asset_class: classify(&h.asset),
        sector: (h.sector != "other").then_some(h.sector),
        quantity: PortfolioDecimal(h.quantity),
        quote_currency: h.currency,
        average_cost: amount(h.cost),
        mark_price: amount(h.mark),
        market_value: amount(h.value).filter(|_| same),
        weight_pct: amount(h.weight_pct).filter(|_| same),
        realized_pnl: amount(h.realized).filter(|_| same),
        unrealized_pnl: amount(h.unrealized).filter(|_| same),
        greeks,
    }
}

fn daily(point: Option<&AccountDay>) -> PortfolioPnl {
    let row = point.filter(|v| !v.gap);
    PortfolioPnl {
        realized: amount(row.and_then(|v| v.realized.clone())),
        unrealized: amount(row.and_then(|v| v.unrealized.clone())),
    }
}

fn snapshot(a: AccountSummary) -> Option<PortfolioSnapshot> {
    if a.state != "ready" {
        return None;
    }
    let as_of = DateTime::from_timestamp_millis(a.as_of_ms.flatten()?)?;
    let mut exposure = PortfolioExposure {
        asset_classes: vec![],
        sectors: vec![],
    };
    for e in a.exposures {
        let market_value = amount(e.value);
        let weight_pct = amount(e.weight_pct);
        match e.axis.as_str() {
            "asset" => exposure.asset_classes.push(PortfolioAssetExposure {
                asset_class: classify(&e.name),
                market_value,
                weight_pct,
            }),
            "sector" => exposure.sectors.push(PortfolioSectorExposure {
                sector: (e.name != "other").then_some(e.name),
                market_value,
                weight_pct,
            }),
            _ => return None,
        }
    }
    let daily_pnl = daily(
        a.history
            .last()
            .filter(|v| v.at_ms == as_of.timestamp_millis()),
    );
    let equity_history = a
        .history
        .into_iter()
        .filter_map(|row| {
            Some(PortfolioEquityPoint {
                at: DateTime::from_timestamp_millis(row.at_ms)?,
                daily_pnl: (!row.gap).then(|| daily(Some(&row))),
                equity: amount(row.equity)?,
                net_cash_flow: amount(row.net_cash_flow),
                twr_return_pct: amount(row.twr_return_pct),
            })
        })
        .collect();
    Some(PortfolioSnapshot {
        account_id: Some(a.id),
        mode: Some(a.mode),
        source: Some(a.source),
        account_type: Some(a.account_type),
        as_of,
        session_date: as_of.date_naive(),
        equity: amount(a.equity)?,
        balances: PortfolioBalances {
            cash: amount(a.cash)?,
            margin_used: amount(a.margin_used),
            margin_available: amount(a.margin_available),
        },
        daily_pnl,
        cumulative_pnl: PortfolioPnl {
            realized: amount(a.realized),
            unrealized: amount(a.unrealized),
        },
        equity_history,
        positions: a
            .positions
            .into_iter()
            .map(|h| position(h, &a.currency))
            .collect(),
        currency: a.currency,
        exposure,
    })
}

#[cfg(test)]
mod tests;
