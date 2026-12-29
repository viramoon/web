use crate::{AppState, ErrorBody, api_error, finance::Fault, research};
use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use finance_client::{
    apis::{jobs_api, research_api},
    models,
};
use serde::Deserialize;
use serde_json::{Map, Value};

pub(crate) mod poll;
pub(crate) mod review;

const DEFAULT_PAGE_LIMIT: u32 = 20;
const MAX_PAGE_LIMIT: u32 = 100;

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Submission {
    Legacy(LegacySubmission),
    Bundle(BundleSubmission),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacySubmission {
    strategy: String,
    instrument: String,
    start: String,
    end: String,
    params: Map<String, Value>,
}

impl LegacySubmission {
    fn into_request(self) -> Option<models::JobRequest> {
        if self
            .params
            .keys()
            .any(|k| !matches!(k.as_str(), "fast_period" | "slow_period" | "shares"))
        {
            return None;
        }
        let params =
            serde_json::from_value::<models::StrategyParams>(Value::Object(self.params)).ok()?;
        Some(models::JobRequest::new(
            self.end,
            self.instrument,
            params,
            self.start,
            self.strategy,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundleSubmission {
    strategy: models::BundleStrategy,
    start: String,
    end: String,
    source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Inline {
        format: models::StrategyFormat,
        content: String,
    },
    Registered {
        id: String,
        version: String,
    },
}

impl BundleSubmission {
    fn into_request(self) -> Option<models::BundleSubmission> {
        let source = match self.source {
            Source::Inline { format, content } => {
                if content.len() > research::MAX_DOCUMENT_BYTES {
                    return None;
                }
                let source = models::StrategySourceOneOf::new(
                    content,
                    format,
                    models::strategy_source_one_of::Kind::Inline,
                );
                models::StrategySource::StrategySourceOneOf(Box::new(source))
            }
            Source::Registered { id, version } => {
                let source = models::StrategySourceOneOf1::new(
                    id,
                    models::strategy_source_one_of_1::Kind::Registered,
                    version,
                );
                models::StrategySource::StrategySourceOneOf1(Box::new(source))
            }
        };
        Some(models::BundleSubmission::new(
            self.end,
            source,
            self.start,
            self.strategy,
        ))
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    limit: Option<u32>,
    cursor: Option<i64>,
    include_summary: Option<bool>,
}

impl ListQuery {
    fn valid(self) -> bool {
        self.limit
            .is_none_or(|limit| (1..=MAX_PAGE_LIMIT).contains(&limit))
            && self.cursor.is_none_or(|id| id >= 0)
    }
}

fn invalid(message: &str) -> Response {
    api_error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", message)
}

pub(crate) fn lookup_key(headers: &HeaderMap) -> Option<&str> {
    let mut keys = headers.get_all("Idempotency-Key").iter();
    keys.next().and_then(|v| v.to_str().ok()).filter(|v| {
        (1..=128).contains(&v.len())
            && v.bytes().all(|c| c.is_ascii_graphic())
            && keys.next().is_none()
    })
}

fn accepted_job(accepted: models::Accepted) -> Result<Json<models::Accepted>, Fault> {
    if accepted.id > 0 {
        Ok(Json(accepted))
    } else {
        Err(Fault::invalid_response())
    }
}

#[utoipa::path(post, path = "/api/v1/backtests", security(("adminBearer" = []), ("adminSession" = [])),
    params(("Idempotency-Key" = String, Header, description="Stable key, 1..128 visible ASCII characters"),
        ("Origin" = Option<String>, Header, description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin"),
        ("X-CSRF-Token" = Option<String>, Header, description="Required with the session cookie")),
    request_body = ref("#/components/schemas/SubmitRequest"),
    responses((status=202,body=ref("#/components/schemas/Accepted")), (status=401,body=ErrorBody),
    (status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn submit(
    State(s): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Submission>, JsonRejection>,
) -> Response {
    let Some(key) = lookup_key(&headers) else {
        return invalid("One Idempotency-Key with 1..128 visible ASCII characters is required");
    };
    let input = match body {
        Ok(Json(Submission::Legacy(input))) => {
            let Some(input) = input.into_request() else {
                return invalid("Invalid backtest submission");
            };
            models::SubmitRequest::JobRequest(Box::new(input))
        }
        Ok(Json(Submission::Bundle(input))) => {
            let Some(input) = input.into_request() else {
                return research::document_too_large();
            };
            models::SubmitRequest::BundleSubmission(Box::new(input))
        }
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return e.into_response(),
        Err(_) => return invalid("Invalid backtest submission"),
    };
    s.finance
        .write(|cfg| {
            let request = input.clone();
            async move { jobs_api::submit(&cfg, key, request).await }
        })
        .await
        .and_then(accepted_job)
        .map(|job| (StatusCode::ACCEPTED, job))
        .into_response()
}

#[utoipa::path(get, path = "/api/v1/backtests/by-key", security(("adminBearer" = []), ("adminSession" = [])),
    params(("Idempotency-Key" = String, Header, description="Exact attempted submission key")),
    responses((status=200,body=ref("#/components/schemas/Accepted")),(status=401,body=ErrorBody),
    (status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=422,body=ErrorBody),
    (status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn by_key(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let Some(key) = lookup_key(&headers) else {
        return invalid("One Idempotency-Key with 1..128 visible ASCII characters is required");
    };
    s.finance
        .read(|cfg| async move { jobs_api::by_key(&cfg, key).await })
        .await
        .and_then(accepted_job)
        .into_response()
}

#[utoipa::path(get, path = "/api/v1/backtests/datasets",
    description = "Managed deployments require an administrator. Unmanaged development servers also allow anonymous reads.",
    security((), ("adminBearer" = []), ("adminSession" = [])),
    responses((status=200,body=ref("#/components/schemas/DatasetList")),
    (status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=502,body=ErrorBody),
        (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn datasets(State(s): State<AppState>) -> Response {
    s.finance
        .read(|cfg| async move { research_api::datasets(&cfg).await })
        .await
        .map(Json)
        .into_response()
}

fn is_legacy(job: &models::Job) -> bool {
    matches!(job.request.as_ref(), models::JobRequestView::JobRequest(request)
        if matches!(request.strategy.as_str(), "DemoStrategy" | "SmaCrossover"))
}

#[utoipa::path(get, path = "/api/v1/backtests/{id}", params(("id" = i64, Path)),
    description = "Managed deployments require an administrator. Only unmanaged development servers expose legacy jobs anonymously. StrategyBundle jobs are visible to administrators.",
    security((), ("adminBearer" = []), ("adminSession" = [])),
    responses((status=200,body=ref("#/components/schemas/Job")),
    (status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),
    (status=422,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn detail(
    State(s): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<i64>, PathRejection>,
) -> Response {
    let Ok(Path(id)) = path else {
        return invalid("Invalid backtest id");
    };
    s.finance
        .read(|cfg| async move { jobs_api::detail(&cfg, id).await })
        .await
        .map(|job| {
            detail_response(
                job,
                s.write_access.authorize_stream(&headers, false).is_ok(),
            )
        })
        .into_response()
}

fn detail_response(job: models::Job, administrator: bool) -> Response {
    if !administrator && !is_legacy(&job) {
        return api_error(StatusCode::NOT_FOUND, "job_not_found", "No such job");
    }
    if job.id <= 0 {
        return Fault::invalid_response().into_response();
    }
    Json(job).into_response()
}

pub(crate) const WORKER_STATUS: &str = "/api/v1/backtests/worker-status";
pub(crate) const CANCEL: &str = "/api/v1/backtests/{id}/cancel";
pub(crate) const CANCEL_TIMEOUT_HINT: &str =
    "Cancellation outcome unknown; read GET /api/v1/backtests/{id} before retrying";

fn worker_status_response(status: models::WorkerStatus) -> Result<models::WorkerStatus, Fault> {
    let counts_consistent = status
        .leased_running
        .checked_add(status.unleased_running)
        .is_some_and(|sum| sum == status.running);
    let idle_without_queue = status.queue_present || (status.queued == 0 && status.running == 0);
    if !counts_consistent
        || !idle_without_queue
        || chrono::DateTime::parse_from_rfc3339(&status.as_of).is_err()
    {
        return Err(Fault::invalid_response());
    }
    Ok(status)
}

#[utoipa::path(get, path = "/api/v1/backtests/worker-status",
    description = "Administrator-only queue and lease counts. Counts do not report worker process liveness; `running` equals `leased_running + unleased_running`.",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status=200,body=ref("#/components/schemas/WorkerStatus")),(status=401,body=ErrorBody),
    (status=403,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn worker_status(State(s): State<AppState>) -> Response {
    s.finance
        .read(|cfg| async move { jobs_api::backtest_worker_status(&cfg).await })
        .await
        .and_then(worker_status_response)
        .map(Json)
        .into_response()
}

#[utoipa::path(post, path = "/api/v1/backtests/{id}/cancel", params(("id" = i64, Path, description = "Positive job id"),
        ("Origin" = Option<String>, Header, description="Required with the session cookie: configured HTTPS origin or matching HTTP loopback origin"),
        ("X-CSRF-Token" = Option<String>, Header, description="Required with the session cookie")),
    description = "Cancel one queued or running job. The request is forwarded to finance exactly once. A cancelled job keeps the legacy `failed` status with a distinct error code. After 504, read GET /api/v1/backtests/{id} before retrying.",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status=200,body=ref("#/components/schemas/Job")),(status=401,body=ErrorBody),
    (status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),
    (status=422,body=ErrorBody),(status=429,body=ErrorBody),(status=502,body=ErrorBody),
    (status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn cancel(
    State(s): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Response {
    let id = match path {
        Ok(Path(id)) if id > 0 => id,
        _ => return invalid("Invalid backtest id"),
    };
    s.finance
        .post_once(|cfg| async move { jobs_api::cancel_backtest(&cfg, id).await })
        .await
        .map_err(|fault| fault.with_timeout_hint(CANCEL_TIMEOUT_HINT))
        .and_then(|job| {
            if job.id == id {
                Ok(Json(job))
            } else {
                Err(Fault::invalid_response())
            }
        })
        .into_response()
}

#[utoipa::path(get, path = "/api/v1/backtests",
    description = "Managed deployments require an administrator. On unmanaged development servers anonymous readers see only DemoStrategy and SmaCrossover jobs. Administrators can read the full queue. A non-null next_cursor is the last returned job id and indicates another visible job.",
    security((), ("adminBearer" = []), ("adminSession" = [])),
    params(("limit" = Option<u32>, Query, description="1..100, default 20"),
        ("cursor" = Option<i64>, Query, description="Exclusive last id in ascending order"),
        ("include_summary" = Option<bool>, Query, description="Defaults to true. Set false to return null summaries in the list.")),
    responses((status=200,body=ref("#/components/schemas/Page")),
    (status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=422,body=ErrorBody),
    (status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn list(
    State(s): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Response {
    let query = match query {
        Ok(Query(query)) if query.valid() => query,
        _ => return invalid("Invalid pagination"),
    };
    let administrator = s.write_access.authorize_stream(&headers, false).is_ok();
    list_page(query, administrator, |query, visibility| async move {
        s.finance
            .list_backtests(
                query.limit,
                query.cursor,
                visibility,
                query.include_summary != Some(false),
            )
            .await
    })
    .await
    .map(Json)
    .into_response()
}

async fn list_page<Fut>(
    query: ListQuery,
    administrator: bool,
    fetch: impl FnOnce(ListQuery, Option<models::BacktestVisibility>) -> Fut,
) -> Result<models::Page, Fault>
where
    Fut: Future<Output = Result<models::Page, Fault>>,
{
    let visibility = (!administrator).then_some(models::BacktestVisibility::Legacy);
    let page = fetch(query, visibility).await?;
    if page.items.len() > query.limit.unwrap_or(DEFAULT_PAGE_LIMIT) as usize {
        return Err(Fault::invalid_response());
    }
    let mut previous = query.cursor.unwrap_or(0);
    for job in &page.items {
        if job.id <= previous || (!administrator && !is_legacy(job)) {
            return Err(Fault::invalid_response());
        }
        previous = job.id;
    }
    // A cursor must identify a job actually visible on this page.
    let next_cursor = page.next_cursor.flatten();
    if let Some(next) = next_cursor
        && page.items.last().map(|job| job.id) != Some(next)
    {
        return Err(Fault::invalid_response());
    }
    // The generated field is optional and nullable. Return an explicit null on the last page.
    Ok(models::Page {
        items: page.items,
        next_cursor: Some(next_cursor),
    })
}

#[cfg(test)]
mod tests;
