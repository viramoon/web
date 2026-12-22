//! Private transport for the research inbox. Finance owns plan compilation.
//! Never forward opaque upstream errors, local credentials or arbitrary metadata.
use super::*;
use crate::finance::Fault;
use axum::extract::DefaultBodyLimit;
use finance_client::apis::research_plans_api as upstream;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const STUDIES: &str = "/api/v1/research/plans";
pub(crate) const STUDY_PREVIEW: &str = "/api/v1/research/plans/preview";
pub(crate) const STUDY_CONTROL: &str = "/api/v1/research/plans/control";
pub(crate) const STUDY_TIMEOUT: &str =
    "Study update outcome unknown. Read the registered digest and revision before retrying";
const LIMIT: usize = 16 * 1024;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(STUDIES, get(index).post(register))
        .route(STUDY_PREVIEW, post(preview))
        .route(STUDY_CONTROL, post(control))
        .layer(DefaultBodyLimit::max(LIMIT))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    digest: String,
    expected_revision: u32,
    action: String,
    value: u32,
}

type Body = Result<Json<Box<RawValue>>, JsonRejection>;

fn invalid() -> Response {
    api_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_study",
        "Invalid research request",
    )
}

fn parse<T: DeserializeOwned>(body: Body) -> Result<T, StatusCode> {
    let Json(raw) = body.map_err(|e| e.status())?;
    // Decoding through Value first would collapse duplicate envelope fields.
    if !raw.get().trim_start().starts_with('{') {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    serde_json::from_str(raw.get()).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)
}

fn rejected(status: StatusCode) -> Response {
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        api_error(status, "body_too_large", "Research request too large")
    } else {
        invalid()
    }
}

fn failed(fault: Fault, write: bool, control: bool) -> Response {
    use StatusCode as S;
    match fault.status {
        S::NOT_FOUND if control => api_error(
            S::NOT_FOUND,
            "study_missing",
            "Study unavailable. Read the current index",
        ),
        S::NOT_FOUND | S::METHOD_NOT_ALLOWED => api_error(
            S::SERVICE_UNAVAILABLE,
            "study_unavailable",
            "Research plans are unavailable with this Finance version",
        ),
        S::CONFLICT => api_error(
            S::CONFLICT,
            "study_conflict",
            "Version or revision conflict. Read the current index",
        ),
        S::BAD_REQUEST | S::UNPROCESSABLE_ENTITY => invalid(),
        S::PAYLOAD_TOO_LARGE => rejected(fault.status),
        S::GATEWAY_TIMEOUT if write => api_error(fault.status, "finance_timeout", STUDY_TIMEOUT),
        S::GATEWAY_TIMEOUT => api_error(fault.status, "finance_timeout", "Research read timed out"),
        S::SERVICE_UNAVAILABLE => api_error(
            fault.status,
            "study_unavailable",
            "Research service is unavailable",
        ),
        _ => Fault::invalid_response().into_response(),
    }
}

fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn action(name: &str, value: u32) -> bool {
    match name {
        "pause" | "resume" | "cancel" => value == 0,
        "priority" => value <= 9,
        "lower_budget" => value < 17,
        _ => false,
    }
}

// Compare only after Finance has checked the original text, including duplicate
// keys. This comparison cannot turn a rejected document into an accepted one.
fn matches_request(doc: &models::StudyDocument, plan: &models::StudyPreview) -> bool {
    serde_json::from_str::<BTreeMap<String, Value>>(&doc.content)
        .ok()
        .and_then(|fields| serde_json::to_string(&fields).ok())
        .is_some_and(|canonical| canonical == plan.canonical)
}

// Only check the generated response boundary. User document bytes travel to
// the one compiler unchanged. The opaque JSON text returned from Finance must
// not become an unbounded carrier for arbitrary server fields.
fn safe_preview(preview: &models::StudyPreview) -> bool {
    let raw = &preview.canonical;
    let id = &preview.research_id;
    if raw.len() > LIMIT
        || format!("{:x}", Sha256::digest(raw.as_bytes())) != preview.digest
        || !(1..=48).contains(&id.len())
        || !id.as_bytes()[0].is_ascii_lowercase()
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || !(2..=17).contains(&preview.max_attempts)
        || !(1..=12).contains(&preview.rounds)
    {
        return false;
    }
    let Ok(doc @ Value::Object(_)) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(fields) = doc.as_object() else {
        return false;
    };
    let (Some(trials), Some(size), Some(retries)) = (
        doc["trials"].as_u64(),
        doc["batch_size"].as_u64(),
        doc["retries"].as_u64(),
    ) else {
        return false;
    };
    fields.len() == 19
        && (1..=1_000_000).contains(&preview.version)
        && (1..=12).contains(&trials)
        && (1..=trials).contains(&size)
        && retries <= 4
        && u64::from(preview.rounds) == trials.div_ceil(size)
        && u64::from(preview.max_attempts) == trials + 1 + retries
        && serde_json::to_string(&fields.iter().collect::<BTreeMap<_, _>>())
            .is_ok_and(|s| s == *raw)
        && doc["schema"] == "research.v2"
        && doc["template"] == "daily-ridge-v1"
        && doc["research_id"] == *id
        && doc["version"] == preview.version
        && doc["snapshot"]
            .as_str()
            .is_some_and(|s| s == "synthetic" || hex(s, 64))
        && doc["cpu_fallback"].is_boolean()
        && matches!(doc["budget"].as_str(), Some("exclusive" | "bounded"))
        && matches!(
            doc["compute"].as_str(),
            Some("cpu" | "data_local" | "gpu_only" | "prefer_gpu")
        )
        && matches!(
            doc["method"].as_str(),
            Some("grid" | "sobol" | "random" | "bayes")
        )
        && doc["cost_bps"]
            .as_str()
            .is_some_and(|s| s.len() <= 21 && decimal(s))
        && doc["lookbacks"].as_array().is_some_and(|a| {
            (trials as usize..=12).contains(&a.len())
                && a.windows(2).all(|v| v[0].as_u64() < v[1].as_u64())
                && a.iter()
                    .all(|v| v.as_u64().is_some_and(|x| (2..=252).contains(&x)))
        })
        && [
            "train",
            "validation",
            "seed",
            "trials",
            "batch_size",
            "priority",
            "retries",
            "expires_at",
        ]
        .iter()
        .all(|k| doc[*k].as_u64().is_some_and(|x| x <= (1 << 40)))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn decimal(text: &str) -> bool {
    if text.len() > 96 {
        return false;
    }
    let s = text.strip_prefix('-').unwrap_or(text);
    let number = match s.split_once('E') {
        None => s,
        Some((v, exp)) if exp.len() <= 6 && digits(exp.strip_prefix(['+', '-']).unwrap_or(exp)) => {
            v
        }
        _ => return false,
    };
    match number.split_once('.') {
        Some((a, b)) => digits(a) && digits(b),
        None => digits(number),
    }
}

// Reconstruct the view to avoid reporting a cancellation, priority change,
// or lower ceiling before its revision actually appears in the journal.
fn matches_journal(entry: &models::StudyEntry, doc: &Value) -> bool {
    let mut state = "active";
    let mut limit = entry.plan.max_attempts;
    let mut priority = doc["priority"].as_u64().unwrap_or(u64::MAX);
    let mut previous = 0;
    if priority > 9 || entry.actions.len() > 128 || entry.actions.len() != entry.revision as usize {
        return false;
    }
    for (i, c) in entry.actions.iter().enumerate() {
        if state == "cancelled"
            || c.revision as usize != i + 1
            || !action(&c.action, c.value)
            || !(1..=1_i64 << 40).contains(&c.created)
            || c.created < previous
        {
            return false;
        }
        previous = c.created;
        match c.action.as_str() {
            "cancel" => state = "cancelled",
            "pause" if state == "active" => state = "paused",
            "resume" if state == "paused" => state = "active",
            "priority" => priority = u64::from(c.value),
            "lower_budget" if c.value < limit => limit = c.value,
            _ => return false,
        }
    }
    (entry.revision < 128 || state == "cancelled")
        && state == entry.state
        && u64::from(entry.priority) == priority
        && entry.attempt_limit == limit
}

fn safe_entry(entry: &models::StudyEntry) -> bool {
    let Ok(doc) = serde_json::from_str::<Value>(&entry.plan.canonical) else {
        return false;
    };
    if !safe_preview(&entry.plan) || !matches_journal(entry, &doc) {
        return false;
    }
    let Some(p) = entry.progress.as_ref().and_then(|v| v.as_deref()) else {
        return true;
    };
    let mut unique = BTreeSet::new();
    let finding = p.finding.as_ref().and_then(|v| v.as_deref());
    let complete = p.status == "complete";
    let synthetic = doc["snapshot"] == "synthetic";
    let trials = doc["trials"].as_u64().unwrap_or(0);
    let Some(lags) = doc["lookbacks"].as_array() else {
        return false;
    };
    p.revision == entry.revision
        && (1..=1_i64 << 40).contains(&p.synced_at)
        && p.accepted.len() + p.pending.len() <= lags.len()
        && p.accepted.len() as u64 <= trials
        && u64::from(p.attempts)
            >= p.accepted.len() as u64
                + u64::from(p.failures)
                + u64::from(p.duplicates)
                + u64::from(complete)
        && p.accepted
            .iter()
            .chain(&p.pending)
            .all(|lag| lags.iter().any(|v| v == lag) && unique.insert(lag))
        && p.sessions.len() <= 64
        && p.sessions.iter().all(|s| {
            s.session.len() == 12
                && s.session.bytes().all(|b| b.is_ascii_hexdigit())
                && s.accepted <= s.attempts
                && s.attempts <= p.attempts
                && matches!(s.capability.as_str(), "cpu" | "gpu")
                && matches!(
                    s.availability.as_str(),
                    "ready" | "busy" | "incompatible" | "protected"
                )
        })
        && ((p.permission == "unknown" && !complete)
            || (synthetic && p.permission == "generated")
            || (!synthetic && p.permission == "report_approved"))
        && matches!(
            p.status.as_str(),
            "queued"
                | "running"
                | "complete"
                | "review"
                | "blocked"
                | "paused"
                | "cancelled"
                | "expired"
        )
        && matches!(
            p.reason.as_str(),
            "none"
                | "budget"
                | "ownership"
                | "expired"
                | "cancelled"
                | "paused"
                | "permission"
                | "resources"
                | "incompatible"
                | "lease"
                | "conflict"
                | "input"
                | "no_score"
                | "holdout"
                | "offline"
                | "unverified"
                | "divergence"
                | "failed"
        )
        && matches!(
            p.coverage.as_str(),
            "ready" | "review" | "blocked" | "unknown"
        )
        && matches!(p.paper.as_str(), "matched" | "review" | "unknown")
        && matches!(
            p.resource_trend.as_str(),
            "rising" | "stable" | "falling" | "unknown"
        )
        && if complete {
            hex(&p.report, 64)
                && p.reason == "none"
                && p.pending.is_empty()
                && p.conflicts == 0
                && p.accepted.len() as u64 == trials
                && ((synthetic && p.verdict == "simulation")
                    || (!synthetic && matches!(p.verdict.as_str(), "inconclusive" | "rejected")))
                && finding.is_some_and(|f| {
                    p.accepted.contains(&f.chosen_lag)
                        && (1..=trials).contains(&u64::from(f.tied))
                        && f.at_boundary
                            == (lags.first().is_some_and(|v| v == f.chosen_lag)
                                || lags.last().is_some_and(|v| v == f.chosen_lag))
                        && f.rank_ic
                            .as_ref()
                            .and_then(|v| v.as_deref())
                            .is_none_or(decimal)
                        && [&f.net_return, &f.benchmark, &f.turnover, &f.drawdown]
                            .into_iter()
                            .all(|s| decimal(s))
                })
        } else {
            p.verdict == "unknown" && p.report.is_empty() && finding.is_none()
        }
}

async fn index(State(s): State<AppState>) -> Response {
    match s
        .finance
        .read(|cfg| async move { upstream::list_studies(&cfg).await })
        .await
    {
        Ok(items)
            if items.items.len() <= 64 && {
                let mut keys = BTreeSet::new();
                items
                    .items
                    .iter()
                    .all(|e| safe_entry(e) && keys.insert((&e.plan.research_id, e.plan.version)))
            } =>
        {
            Json(items).into_response()
        }
        Ok(_) => Fault::invalid_response().into_response(),
        Err(fault) => failed(fault, false, false),
    }
}

fn request(body: Body) -> Result<models::StudyDocument, StatusCode> {
    let doc: Document = parse(body)?;
    if !doc.content.trim_start().starts_with('{') {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok(models::StudyDocument::new(doc.content))
}

async fn preview(State(s): State<AppState>, body: Body) -> Response {
    let input = match request(body) {
        Ok(v) => v,
        Err(status) => return rejected(status),
    };
    match s
        .finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { upstream::preview_study(&cfg, input).await }
        })
        .await
    {
        Ok(v) if safe_preview(&v) && matches_request(&input, &v) => Json(v).into_response(),
        Ok(_) => Fault::invalid_response().into_response(),
        Err(fault) => failed(fault, false, false),
    }
}

async fn register(State(s): State<AppState>, body: Body) -> Response {
    let input = match request(body) {
        Ok(v) => v,
        Err(status) => return rejected(status),
    };
    match s
        .finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { upstream::register_study(&cfg, input).await }
        })
        .await
    {
        Ok(v) if safe_entry(&v) && matches_request(&input, &v.plan) => Json(v).into_response(),
        Ok(_) => Fault::invalid_response().into_response(),
        Err(fault) => failed(fault, true, false),
    }
}

async fn control(State(s): State<AppState>, body: Body) -> Response {
    let c: Control = match parse(body) {
        Ok(v) => v,
        Err(status) => return rejected(status),
    };
    if !hex(&c.digest, 64) || c.expected_revision >= 128 || !action(&c.action, c.value) {
        return invalid();
    }
    let input = models::StudyControl::new(c.action, c.digest, c.expected_revision, c.value);
    match s
        .finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { upstream::control_study(&cfg, input).await }
        })
        .await
    {
        Ok(v)
            if safe_entry(&v)
                && v.plan.digest == input.digest
                && v.actions
                    .get(input.expected_revision as usize)
                    .is_some_and(|a| a.action == input.action && a.value == input.value) =>
        {
            Json(v).into_response()
        }
        Ok(_) => Fault::invalid_response().into_response(),
        Err(fault) => failed(fault, true, true),
    }
}
