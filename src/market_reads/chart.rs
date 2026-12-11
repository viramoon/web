use super::{MarketReadError, check_display, parsed, product_watermarks};
use crate::{
    AppState,
    market_types::{InstrumentId, ProductToken},
};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use chrono::{DateTime, SecondsFormat, Utc};
use finance_client::{
    apis::bars_api,
    models::{ChartBars, IndicatorCatalog},
};
use serde::Deserialize;

pub(super) async fn catalog(
    State(state): State<AppState>,
) -> Result<Json<IndicatorCatalog>, MarketReadError> {
    state
        .finance
        .read_market(|cfg| async move { bars_api::catalog(&cfg).await })
        .await
        .map(Json)
        .map_err(Into::into)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChartQuery {
    instrument_id: InstrumentId,
    source: ProductToken,
    product: ProductToken,
    timeframe: ProductToken,
    adjustment: ProductToken,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    include_provisional: Option<bool>,
    limit: Option<u16>,
    indicators: Option<String>,
}

pub(super) async fn read(
    State(state): State<AppState>,
    query: Result<Query<ChartQuery>, QueryRejection>,
) -> Result<Json<ChartBars>, MarketReadError> {
    let query = &parsed(query)?;
    if query.start >= query.end
        || query
            .limit
            .is_some_and(|limit| !(1..=1000).contains(&limit))
    {
        return Err(MarketReadError::InvalidQuery);
    }

    let source = query.source.as_str();
    let product = query.product.as_str();
    let access = product_watermarks(&state.finance, source, product)
        .await?
        .access;
    check_display(&access)?;
    let projection = state
        .finance
        .read_market(|cfg| async move {
            bars_api::chart(
                &cfg,
                query.instrument_id.as_str(),
                source,
                product,
                query.timeframe.as_str(),
                query.adjustment.as_str(),
                query.start.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                query.end.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                query.include_provisional,
                query.limit.map(u64::from),
                query.indicators.as_deref(),
            )
            .await
        })
        .await?;
    let series = &projection.series;
    if series.instrument_id != query.instrument_id.as_str()
        || series.source != source
        || series.product != product
        || series.timeframe != query.timeframe.as_str()
        || series.adjustment != query.adjustment.as_str()
        || projection.provenance.license != access.license
    {
        return Err(MarketReadError::InvalidResponse);
    }
    Ok(Json(projection))
}
