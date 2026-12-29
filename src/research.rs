use crate::{AppState, api_error};
use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use finance_client::{
    apis::{bundle_jobs_api, factor_read_api, paper_strategies_api},
    models,
};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

mod correlations;
pub(crate) mod evidence;
mod factors;
mod library;
pub(crate) use library::{
    __path_research_library, __path_research_library_summary, research_library,
    research_library_summary,
};
mod lineage;
pub(crate) use lineage::valid_pinned_version;
mod studies;
mod study_scope;
use studies::STUDIES;

pub(crate) const STRATEGIES: &str = "/api/v1/strategies";
pub(crate) const VALIDATE: &str = "/api/v1/strategies/validate";
const VERSION: &str = "/api/v1/strategies/{id}/versions/{version}";
pub(crate) const PAPER: &str = "/api/v1/paper-strategies";
pub(crate) const PAPER_VALIDATE: &str = "/api/v1/paper-strategies/validate";
const PAPER_VERSION: &str = "/api/v1/paper-strategies/{id}/versions/{version}";
const PAPER_MAX_BYTES: usize = 32 * 1024;
const FACTORS: &str = "/api/v1/factors";
const CORRELATIONS: &str = "/api/v1/factors/correlations";
const FACTOR_SCREENER: &str = "/api/v1/factors/screener";
const EVALUATIONS: &str = "/api/v1/factors/{id}/evaluations";
const EVALUATION: &str = "/api/v1/factors/{id}/evaluations/{evaluation_id}";
pub(crate) const REGISTER_TIMEOUT_HINT: &str =
    "Registration outcome unknown; read the strategy version before retrying";
pub(crate) const MAX_DOCUMENT_BYTES: usize = 256 * 1024;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(library::PATH, get(research_library))
        .route(library::SUMMARY_PATH, get(research_library_summary))
        .merge(studies::routes())
        .route(lineage::RESEARCH_CATALOG, get(lineage::catalog))
        .route(lineage::RESEARCH_LINEAGE, get(lineage::lineage))
        .route(lineage::RESEARCH_CAPACITY, get(lineage::capacity))
        .route(STRATEGIES, get(versions).post(register))
        .route(VALIDATE, post(validate))
        .route(VERSION, get(version))
        .route(PAPER, get(paper_versions).post(register_paper))
        .route(PAPER_VALIDATE, post(validate_paper))
        .route(PAPER_VERSION, get(paper_version))
        .route(FACTORS, get(factors))
        .route(FACTOR_SCREENER, get(factors::screener))
        .route(CORRELATIONS, get(correlations::read))
        .route(EVALUATIONS, get(evaluations))
        .route(EVALUATION, get(evaluation))
}

pub(crate) fn is_private(path: &str) -> bool {
    matches!(
        path,
        library::PATH
            | library::SUMMARY_PATH
            | lineage::RESEARCH_CATALOG
            | lineage::RESEARCH_LINEAGE
            | lineage::RESEARCH_CAPACITY
            | STUDIES
            | STRATEGIES
            | VALIDATE
            | VERSION
            | PAPER
            | PAPER_VALIDATE
            | PAPER_VERSION
            | FACTORS
            | FACTOR_SCREENER
            | CORRELATIONS
            | EVALUATIONS
            | EVALUATION
    )
}

pub(crate) fn document_too_large() -> Response {
    api_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "body_too_large",
        "Strategy document is too large",
    )
}

fn invalid_strategy() -> Response {
    api_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_request",
        "Invalid strategy document, version or pagination",
    )
}

fn invalid_factor() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_factor_query",
        "Invalid factor identifier, version or pagination",
    )
}

// Keep user input within a single path segment before the client builds a URL.
// Finance checks the domain-specific identifier and release version formats.
fn safe_segment(segment: &str) -> bool {
    segment
        .as_bytes()
        .split_first()
        .is_some_and(|(first, rest)| {
            first.is_ascii_alphanumeric()
                && rest
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: models::StrategyFormat,
    content: String,
}

enum DocumentError {
    TooLarge,
    Invalid,
}

impl IntoResponse for DocumentError {
    fn into_response(self) -> Response {
        match self {
            Self::TooLarge => document_too_large(),
            Self::Invalid => invalid_strategy(),
        }
    }
}

fn document(
    body: Result<Json<Document>, JsonRejection>,
) -> Result<models::StrategyDocument, DocumentError> {
    match body {
        Ok(Json(input)) if input.content.len() <= MAX_DOCUMENT_BYTES => {
            Ok(models::StrategyDocument::new(input.content, input.format))
        }
        Ok(_) => Err(DocumentError::TooLarge),
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => Err(DocumentError::TooLarge),
        Err(_) => Err(DocumentError::Invalid),
    }
}

type PaperBody = Result<Json<Box<RawValue>>, JsonRejection>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PaperRequest {
    format: String,
    content: String,
}

fn paper_document(body: PaperBody) -> Result<models::StrategyDocument, DocumentError> {
    let Json(raw) = body.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            DocumentError::TooLarge
        } else {
            DocumentError::Invalid
        }
    })?;
    // Structs can also deserialize from positional arrays and unit enums
    // from objects. Keep duplicate keys visible and enforce the wire types.
    if !raw.get().trim_start().starts_with('{') {
        return Err(DocumentError::Invalid);
    }
    let input: PaperRequest =
        serde_json::from_str(raw.get()).map_err(|_| DocumentError::Invalid)?;
    let format = match input.format.as_str() {
        "json" => models::StrategyFormat::Json,
        "yaml" => models::StrategyFormat::Yaml,
        _ => return Err(DocumentError::Invalid),
    };
    if input.content.len() > PAPER_MAX_BYTES {
        return Err(DocumentError::TooLarge);
    }
    Ok(models::StrategyDocument::new(input.content, format))
}

async fn validate_paper(State(s): State<AppState>, body: PaperBody) -> Response {
    let input = match paper_document(body) {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    s.finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { paper_strategies_api::validate_paper_strategy(&cfg, input).await }
        })
        .await
        .map(Json)
        .into_response()
}

async fn register_paper(State(s): State<AppState>, body: PaperBody) -> Response {
    let input = match paper_document(body) {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    s.finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { paper_strategies_api::register_paper_strategy(&cfg, input).await }
        })
        .await
        .map(Json)
        .map_err(|fault| fault.with_timeout_hint(REGISTER_TIMEOUT_HINT))
        .into_response()
}

async fn paper_versions(State(s): State<AppState>) -> Response {
    s.finance
        .read(|cfg| async move { paper_strategies_api::paper_strategy_versions(&cfg).await })
        .await
        .map(Json)
        .into_response()
}

async fn paper_version(
    State(s): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((id, version))) = path else {
        return invalid_strategy();
    };
    if !safe_segment(&id) || !safe_segment(&version) {
        return invalid_strategy();
    }
    s.finance
        .read(|cfg| {
            let (id, version) = (&id, &version);
            async move { paper_strategies_api::paper_strategy_version(&cfg, id, version).await }
        })
        .await
        .map(Json)
        .into_response()
}

async fn validate(
    State(s): State<AppState>,
    body: Result<Json<Document>, JsonRejection>,
) -> Response {
    let input = match document(body) {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    s.finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { bundle_jobs_api::validate_strategy(&cfg, input).await }
        })
        .await
        .map(Json)
        .into_response()
}

async fn register(
    State(s): State<AppState>,
    body: Result<Json<Document>, JsonRejection>,
) -> Response {
    let input = match document(body) {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    s.finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { bundle_jobs_api::register(&cfg, input).await }
        })
        .await
        .map(Json)
        .map_err(|fault| fault.with_timeout_hint(REGISTER_TIMEOUT_HINT))
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrategyQuery {
    id: Option<String>,
    after: Option<String>,
    limit: Option<u32>,
}

async fn versions(
    State(s): State<AppState>,
    query: Result<Query<StrategyQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return invalid_strategy();
    };
    s.finance
        .read(|cfg| {
            let query = &query;
            async move {
                bundle_jobs_api::strategy_versions(
                    &cfg,
                    query.id.as_deref(),
                    query.after.as_deref(),
                    query.limit,
                )
                .await
            }
        })
        .await
        .map(Json)
        .into_response()
}

async fn version(
    State(s): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((id, version))) = path else {
        return invalid_strategy();
    };
    if !safe_segment(&id) || !safe_segment(&version) {
        return invalid_strategy();
    }
    s.finance
        .read(|cfg| {
            let (id, version) = (&id, &version);
            async move { bundle_jobs_api::strategy_version(&cfg, id, version).await }
        })
        .await
        .map(Json)
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FactorQuery {
    factor_id: Option<String>,
    version: Option<String>,
    after: Option<String>,
    limit: Option<u32>,
}

// Preserve public miss and permission states without forwarding upstream
// diagnostic strings, file paths, or arbitrary error identifiers.
fn factor_failure(fault: crate::finance::Fault, detail: bool) -> Response {
    match fault.status {
        StatusCode::BAD_REQUEST => invalid_factor(),
        StatusCode::NOT_FOUND if detail => api_error(
            fault.status,
            "factor_evaluation_not_found",
            "No published evaluation for this version",
        ),
        StatusCode::NOT_FOUND => api_error(
            fault.status,
            "factor_not_found",
            "No registered factor for this query",
        ),
        StatusCode::FORBIDDEN => api_error(
            fault.status,
            "factor_display_denied",
            "Factor display is not authorised",
        ),
        s if s.is_client_error() => crate::finance::Fault::invalid_response().into_response(),
        _ => fault.into_response(),
    }
}

async fn factors(
    State(s): State<AppState>,
    query: Result<Query<FactorQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return invalid_factor();
    };
    if !query.valid() {
        return invalid_factor();
    }
    s.finance
        .read(|cfg| {
            let query = &query;
            async move {
                factor_read_api::factor_list(
                    &cfg,
                    query.factor_id.as_deref(),
                    query.version.as_deref(),
                    query.after.as_deref(),
                    query.limit,
                )
                .await
            }
        })
        .await
        .and_then(|page| {
            if query.matches(&page) {
                Ok(page)
            } else {
                Err(crate::finance::Fault::invalid_response())
            }
        })
        .map_or_else(
            |fault| factor_failure(fault, false),
            |out| Json(out).into_response(),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvaluationQuery {
    version: Option<String>,
    after: Option<String>,
    limit: Option<u32>,
}

async fn evaluations(
    State(s): State<AppState>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<EvaluationQuery>, QueryRejection>,
) -> Response {
    let (Ok(Path(id)), Ok(Query(query))) = (path, query) else {
        return invalid_factor();
    };
    if !query.valid(&id) {
        return invalid_factor();
    }
    s.finance
        .read(|cfg| {
            let (id, query) = (&id, &query);
            async move {
                factor_read_api::factor_evaluations(
                    &cfg,
                    id,
                    query.version.as_deref(),
                    query.after.as_deref(),
                    query.limit,
                )
                .await
            }
        })
        .await
        .and_then(|page| {
            if query.matches(&id, &page) {
                Ok(page)
            } else {
                Err(crate::finance::Fault::invalid_response())
            }
        })
        .map_or_else(
            |fault| factor_failure(fault, false),
            |out| Json(out).into_response(),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactEvaluationQuery {
    version: String,
}

async fn evaluation(
    State(s): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<ExactEvaluationQuery>, QueryRejection>,
) -> Response {
    let (Ok(Path((id, evaluation_id))), Ok(Query(query))) = (path, query) else {
        return invalid_factor();
    };
    if !factors::detail_key(&id, &evaluation_id, &query.version) {
        return invalid_factor();
    }
    s.finance
        .read(|cfg| {
            let (id, evaluation_id, version) = (&id, &evaluation_id, &query.version);
            async move { factor_read_api::factor_evaluation(&cfg, id, evaluation_id, version).await }
        })
        .await
        .and_then(|page| {
            if page.schema_version == 1
                && page.item.factor_id == id
                && page.item.version == query.version
                && page.item.evaluation_id == evaluation_id
                && factors::valid_report(&page.item)
            {
                Ok(page)
            } else {
                Err(crate::finance::Fault::invalid_response())
            }
        })
        .map_or_else(|fault| factor_failure(fault, true), |out| Json(out).into_response())
}

pub(crate) fn register_openapi(spec: &mut Value, upstream: &Value) {
    let research_paths = [
        STUDIES,
        lineage::RESEARCH_CATALOG,
        lineage::RESEARCH_LINEAGE,
        lineage::RESEARCH_CAPACITY,
        STRATEGIES,
        VALIDATE,
        VERSION,
        PAPER,
        PAPER_VALIDATE,
        PAPER_VERSION,
        FACTORS,
        FACTOR_SCREENER,
        CORRELATIONS,
        EVALUATIONS,
        EVALUATION,
    ];
    for path in research_paths {
        // Pinned Finance snapshots can still advertise historical study writes.
        let mut item = if path == STUDIES {
            json!({"get": upstream["paths"][path]["get"]})
        } else {
            upstream["paths"][path].clone()
        };
        let operations = item.as_object_mut().expect("finance research path");
        for (method, operation) in operations {
            operation["security"] = json!([{"adminBearer": []}, {"adminSession": []}]);
            let responses = operation["responses"]
                .as_object_mut()
                .expect("finance research responses");
            responses.remove("500");
            for (status, description) in [
                ("401", "Authentication required"),
                ("403", "Access denied"),
                ("502", "Finance response error"),
                ("503", "Finance unavailable"),
                ("504", "Finance request timed out"),
            ] {
                responses.insert(status.into(), error_response(description));
            }
            if method == "post" {
                responses.insert(
                    "413".into(),
                    error_response("Request or strategy document too large"),
                );
                responses.insert("429".into(), error_response("Write rate limit exceeded"));
                operation["parameters"] = json!([
                    {"name":"Origin", "in":"header", "description":"Configured HTTPS origin with the session cookie", "schema":{"type":"string"}},
                    {"name":"X-CSRF-Token", "in":"header", "description":"Required with the session cookie", "schema":{"type":"string"}}
                ]);
            }
        }
        spec["paths"][path] = item;
    }

    // W4 integration evidence already uses the name StrategyPreview.
    for (path, method) in [(VALIDATE, "post"), (VERSION, "get")] {
        let reference = &mut spec["paths"][path][method]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"];
        assert_eq!(*reference, "#/components/schemas/StrategyPreview");
        *reference = json!("#/components/schemas/StrategyBundlePreview");
    }
    let upstream_schemas = &upstream["components"]["schemas"];
    {
        let schemas = spec["components"]["schemas"]
            .as_object_mut()
            .expect("web schemas");
        for name in [
            "Availability",
            "Bars",
            "BundleSubmission",
            "CanonicalObjectRef",
            "CompiledComponent",
            "CompiledPlan",
            "CompiledSleeve",
            "ConflictRules",
            "EvaluationPhase",
            "EventFinding",
            "EventGaps",
            "FactorDecimal",
            "FactorDetails",
            "FactorDistribution",
            "FactorEvaluationDetail",
            "FactorEvaluationItem",
            "FactorEvaluationPage",
            "FactorInteger",
            "FactorPeer",
            "FactorPortfolioSummary",
            "FactorReadAccess",
            "FactorReadItem",
            "FactorReadPage",
            "FactorState",
            "FactorWindowBounds",
            "FactorWindowSummary",
            "HistoricalDecision",
            "MatrixFinding",
            "PaperStrategyIndex",
            "PaperStrategyPreview",
            "PaperStrategyVersion",
            "Parameter",
            "PinnedVersion",
            "RegisteredStrategy",
            "ResolvedInputs",
            "SharpeComparison",
            "StrategyDocument",
            "StrategyFormat",
            "StrategySource",
            "StrategyVersionPage",
            "StudyAction",
            "StudyEntry",
            "StudyFinding",
            "StudyIndex",
            "StudyPreview",
            "StudyProgress",
            "StudySession",
            "SubmitRequest",
            "Transition",
            "Universe",
        ] {
            let schema = &upstream_schemas[name];
            assert!(schema.is_object(), "finance research schema {name}");
            let previous = schemas.insert(name.to_owned(), schema.clone());
            assert!(
                previous.is_none(),
                "web already defines research schema {name}"
            );
        }
        schemas.insert(
            "StrategyBundlePreview".into(),
            upstream_schemas["StrategyPreview"].clone(),
        );
        for source in schemas
            .get_mut("StrategySource")
            .expect("copied strategy source schema")["oneOf"]
            .as_array_mut()
            .expect("strategy source variants")
        {
            source["additionalProperties"] = json!(false);
        }
    }
    for path in research_paths {
        let item = spec["paths"][path].clone();
        crate::market_options::register_referenced_schemas(
            &item,
            &mut spec["components"]["schemas"],
            upstream_schemas,
        );
    }
}

fn error_response(description: &str) -> Value {
    json!({
        "description": description,
        "content": {
            "application/json": {"schema": {"$ref": "#/components/schemas/ErrorBody"}}
        }
    })
}

#[cfg(test)]
mod tests;
