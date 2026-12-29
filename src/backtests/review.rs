use super::invalid;
use crate::AppState;
use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use finance_client::{apis::backtest_review_api, models::BacktestVisibility};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

pub(crate) const SERIES: &str = "/api/v1/backtests/{id}/review";
pub(crate) const FILLS: &str = "/api/v1/backtests/{id}/review/fills";
pub(crate) const BLOCKED: &str = "/api/v1/backtests/{id}/review/blocked";
pub(crate) const BARS: &str = "/api/v1/backtests/{id}/review/bars";

fn visibility(state: &AppState, headers: &HeaderMap) -> Option<BacktestVisibility> {
    state
        .write_access
        .authorize_stream(headers, false)
        .is_err()
        .then_some(BacktestVisibility::Legacy)
}

fn id(path: Result<Path<i64>, PathRejection>) -> Option<i64> {
    path.ok().map(|Path(id)| id).filter(|id| *id > 0)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeriesQuery {}

pub(crate) async fn series(
    State(s): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<i64>, PathRejection>,
    query: Result<Query<SeriesQuery>, QueryRejection>,
) -> Response {
    let (Some(id), Ok(Query(_))) = (id(path), query) else {
        return invalid("Invalid backtest review query");
    };
    let visibility = visibility(&s, &headers);
    s.finance
        .read(|cfg| async move { backtest_review_api::backtest_review(&cfg, id, visibility).await })
        .await
        .map(Json)
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FillsQuery {
    cursor: Option<i64>,
    limit: Option<u32>,
    instrument_id: Option<String>,
    start: Option<String>,
    end: Option<String>,
}

pub(crate) async fn fills(
    State(s): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<i64>, PathRejection>,
    query: Result<Query<FillsQuery>, QueryRejection>,
) -> Response {
    let (Some(id), Ok(Query(query))) = (id(path), query) else {
        return invalid("Invalid backtest fill query");
    };
    let visibility = visibility(&s, &headers);
    s.finance
        .read(|cfg| {
            let query = &query;
            let (start, end) = (query.start.clone(), query.end.clone());
            async move {
                backtest_review_api::backtest_review_fills::<Box<RawValue>>(
                    &cfg,
                    id,
                    query.cursor,
                    query.limit,
                    query.instrument_id.as_deref(),
                    start,
                    end,
                    visibility,
                )
                .await
            }
        })
        .await
        .map(Json)
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BlockedQuery {
    cursor: Option<i64>,
    limit: Option<u32>,
    reason: Option<String>,
}

pub(crate) async fn blocked(
    State(s): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<i64>, PathRejection>,
    query: Result<Query<BlockedQuery>, QueryRejection>,
) -> Response {
    let (Some(id), Ok(Query(query))) = (id(path), query) else {
        return invalid("Invalid backtest blocked order query");
    };
    let visibility = visibility(&s, &headers);
    s.finance
        .read(|cfg| {
            let query = &query;
            async move {
                backtest_review_api::backtest_review_blocked(
                    &cfg,
                    id,
                    query.cursor,
                    query.limit,
                    query.reason.as_deref(),
                    visibility,
                )
                .await
            }
        })
        .await
        .map(Json)
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BarsQuery {
    instrument_id: String,
    start: Option<String>,
    end: Option<String>,
    padding: Option<u32>,
}

pub(crate) async fn bars(
    State(s): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
    query: Result<Query<BarsQuery>, QueryRejection>,
) -> Response {
    let (Some(id), Ok(Query(query))) = (id(path), query) else {
        return invalid("Invalid backtest bar query");
    };
    s.finance
        .read(|cfg| {
            let query = &query;
            let (start, end) = (query.start.clone(), query.end.clone());
            async move {
                backtest_review_api::backtest_review_bars(
                    &cfg,
                    id,
                    &query.instrument_id,
                    start,
                    end,
                    query.padding,
                    None,
                )
                .await
            }
        })
        .await
        .map(Json)
        .into_response()
}

pub(crate) fn register_openapi(spec: &mut Value, upstream: &Value) {
    for path in [SERIES, FILLS, BLOCKED, BARS] {
        let mut item = upstream["paths"][path].clone();
        let operation = &mut item["get"];
        operation["parameters"]
            .as_array_mut()
            .expect("finance review parameters")
            .retain(|parameter| parameter["name"] != "visibility");
        operation["security"] = if path == BARS {
            json!([{"adminBearer": []}, {"adminSession": []}])
        } else {
            json!([{}, {"adminBearer": []}, {"adminSession": []}])
        };
        if path != BARS {
            operation["description"] = json!(
                "Managed deployments require an administrator. On unmanaged development servers anonymous readers can review legacy jobs only."
            );
        }
        let responses = operation["responses"]
            .as_object_mut()
            .expect("finance review responses");
        responses.remove("500");
        let mut errors = vec![
            ("401", "Authentication required"),
            ("403", "Access denied"),
            ("502", "Finance response error"),
            ("503", "Finance unavailable"),
            ("504", "Finance request timed out"),
        ];
        if path == BARS {
            errors.push(("429", "Market read rate limit exceeded"));
        }
        for (status, description) in errors {
            responses.insert(status.into(), json!({
                "description": description,
                "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorBody"}}}
            }));
        }
        spec["paths"][path] = item;
    }

    let schemas = spec["components"]["schemas"]
        .as_object_mut()
        .expect("web schemas");
    for (name, schema) in upstream["components"]["schemas"]
        .as_object()
        .expect("finance schemas")
    {
        if name.starts_with("BacktestReview")
            || name.starts_with("Review")
            || name == "BenchmarkUnavailable"
        {
            assert!(schemas.insert(name.clone(), schema.clone()).is_none());
        }
    }
}
