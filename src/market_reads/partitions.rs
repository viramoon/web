//! Authorized access to finance's bounded market projection reads.

use axum::{
    Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    routing::get,
};
use finance_client::{apis::market_read_market_index_api, models};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    AppState,
    market_types::{parse_u64, valid_instrument_id, valid_token},
};

use super::{
    MarketReadError, check_display, check_product, check_record, parsed, register_read_operation,
};

const PARTITIONS: &str = "/api/v1/market/projection/market-partitions";
const RECORDS: &str = "/api/v1/market/projection/market-partition-records";

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(PARTITIONS, get(partitions))
        .route(RECORDS, get(records))
}

pub(super) fn is_private(path: &str) -> bool {
    matches!(path, PARTITIONS | RECORDS)
}

pub(super) fn register_openapi(spec: &mut Value, upstream: &Value) {
    register_read_operation(
        spec,
        upstream,
        PARTITIONS,
        PARTITIONS,
        "marketPartitionList",
    );
    register_read_operation(spec, upstream, RECORDS, RECORDS, "marketPartitionRecords");
    for name in [
        "MarketKind",
        "MarketPartition",
        "MarketPartitionCursor",
        "MarketPartitionPage",
        "MarketPartitionRecords",
    ] {
        spec["components"]["schemas"][name] = upstream["components"]["schemas"][name].clone();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PartitionQuery {
    source: String,
    product: String,
    after_instrument_id: Option<String>,
    after_channel: Option<String>,
    limit: Option<u64>,
}

async fn partitions(
    State(state): State<AppState>,
    query: Result<Query<PartitionQuery>, QueryRejection>,
) -> Result<Json<models::MarketPartitionPage>, MarketReadError> {
    let query = &parsed(query)?;
    let page = state
        .finance
        .read_market(|cfg| async move {
            market_read_market_index_api::market_partition_list(
                &cfg,
                &query.source,
                &query.product,
                query.after_instrument_id.as_deref(),
                query.after_channel.as_deref(),
                query.limit,
            )
            .await
        })
        .await?;
    check_product(&page.access, &query.source, &query.product)?;
    check_display(&page.access)?;
    let through = parse_u64(&page.projected_through).ok_or(MarketReadError::InvalidResponse)?;
    if page.items.len() as u64 > query.limit.unwrap_or(100) {
        return Err(MarketReadError::InvalidResponse);
    }
    let mut previous = query
        .after_instrument_id
        .as_deref()
        .zip(query.after_channel.as_deref());
    for item in &page.items {
        let pair = (item.instrument_id.as_str(), item.channel.as_str());
        let first = parse_u64(&item.first_available_ts);
        let last = parse_u64(&item.last_available_ts);
        let latest =
            parse_u64(&item.latest_position).filter(|&position| (1..=through).contains(&position));
        if !valid_instrument_id(pair.0)
            || !valid_token(pair.1)
            || previous.is_some_and(|prior| pair <= prior)
            || first.zip(last).is_none_or(|(first, last)| first > last)
            || latest.is_none()
            || item
                .latest_snapshot_position
                .as_deref()
                .is_some_and(|position| {
                    parse_u64(position)
                        .is_none_or(|position| position == 0 || Some(position) > latest)
                })
        {
            return Err(MarketReadError::InvalidResponse);
        }
        previous = Some(pair);
    }
    if page.next_after.as_ref().is_some_and(|next| {
        page.items.last().is_none_or(|last| {
            last.instrument_id != next.instrument_id || last.channel != next.channel
        })
    }) {
        return Err(MarketReadError::InvalidResponse);
    }
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordQuery {
    source: String,
    product: String,
    instrument_id: String,
    channel: String,
    before: Option<String>,
    through: Option<String>,
    from_ns: Option<String>,
    until_ns: Option<String>,
    until_available_ns: Option<String>,
    limit: Option<u64>,
}

async fn records(
    State(state): State<AppState>,
    query: Result<Query<RecordQuery>, QueryRejection>,
) -> Result<Json<models::MarketPartitionRecords>, MarketReadError> {
    let query = &parsed(query)?;
    let page = state
        .finance
        .read_market(|cfg| async move {
            market_read_market_index_api::market_partition_records(
                &cfg,
                &query.source,
                &query.product,
                &query.instrument_id,
                &query.channel,
                query.before.as_deref(),
                query.through.as_deref(),
                query.from_ns.as_deref(),
                query.until_ns.as_deref(),
                query.until_available_ns.as_deref(),
                query.limit,
            )
            .await
        })
        .await?;
    check_product(&page.access, &query.source, &query.product)?;
    check_display(&page.access)?;
    let through = parse_u64(&page.through).ok_or(MarketReadError::InvalidResponse)?;
    let projected = parse_u64(&page.projected_through).ok_or(MarketReadError::InvalidResponse)?;
    let before = query.before.as_deref().and_then(parse_u64);
    let until_available = query.until_available_ns.as_deref().and_then(parse_u64);
    if through > projected
        || query
            .through
            .as_deref()
            .is_some_and(|requested| requested != page.through)
        || page.records.len() as u64 > query.limit.unwrap_or(64)
    {
        return Err(MarketReadError::InvalidResponse);
    }
    let mut previous = 0;
    for record in &page.records {
        check_record(&page.access, record)?;
        let position = parse_u64(&record.position).ok_or(MarketReadError::InvalidResponse)?;
        if position <= previous
            || position > through
            || before.is_some_and(|before| position >= before)
            || until_available.is_some_and(|until| {
                parse_u64(&record.event.first_available_ts).is_none_or(|at| at >= until)
            })
            || record.event.instrument_id != query.instrument_id
            || record.event.channel != query.channel
        {
            return Err(MarketReadError::InvalidResponse);
        }
        previous = position;
    }
    if page.next_before.as_ref().is_some_and(|next| {
        page.records
            .first()
            .is_none_or(|first| &first.position != next)
    }) {
        return Err(MarketReadError::InvalidResponse);
    }
    Ok(Json(page))
}
