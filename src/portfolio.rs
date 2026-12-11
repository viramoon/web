use crate::ErrorBody;
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Serialize, Serializer};
use utoipa::ToSchema;

pub(crate) const PATH: &str = "/api/v1/portfolio";

#[derive(Serialize, ToSchema)]
#[serde(transparent)]
#[schema(value_type = String, pattern = r"^-?[0-9]+(\.[0-9]+)?$")]
struct PortfolioDecimal(#[serde(serialize_with = "decimal_text")] Decimal);

fn decimal_text<S: Serializer>(value: &Decimal, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PortfolioDisconnectReason {
    AccountSourceUnconfigured,
}

#[derive(Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum PortfolioView {
    Disconnected {
        reason: PortfolioDisconnectReason,
    },
    // The schema includes the populated view for future authorized snapshots.
    #[allow(dead_code)]
    Available {
        snapshot: Box<PortfolioSnapshot>,
    },
}

#[derive(Serialize, ToSchema)]
pub(crate) struct PortfolioSnapshot {
    as_of: DateTime<Utc>,
    session_date: NaiveDate,
    /// Base currency for account amounts, P&L, and exposure values.
    #[schema(pattern = "^[A-Z]{3}$")]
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
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)] // The account source is not connected yet.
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
    #[schema(pattern = "^[A-Z]{3}$")]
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
    security(("adminBearer" = []), ("adminSession" = [])),
    responses(
        (status = 200, body = PortfolioView),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody)
    )
)]
pub(crate) async fn portfolio() -> Json<PortfolioView> {
    Json(PortfolioView::Disconnected {
        reason: PortfolioDisconnectReason::AccountSourceUnconfigured,
    })
}

#[cfg(test)]
mod tests;
