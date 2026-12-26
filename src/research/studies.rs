//! Private transport for the research inbox. Finance owns plan compilation.
//! Never forward opaque upstream errors, local credentials or arbitrary metadata.
mod events;
mod v4;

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
    let documents = Router::new()
        .route(STUDIES, get(index).post(register))
        .route(STUDY_PREVIEW, post(preview))
        .layer(DefaultBodyLimit::max(v4::MAX_DOC_BYTES));
    Router::new().merge(documents).route(
        STUDY_CONTROL,
        post(control).layer(DefaultBodyLimit::max(LIMIT)),
    )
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

pub(super) fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn action(name: &str, value: u32) -> bool {
    match name {
        "pause" | "resume" | "cancel" => value == 0,
        "priority" => value <= 9,
        "lower_budget" => value < 128,
        _ => false,
    }
}

// The outer document remains byte-for-byte unchanged. For permission checks
// and comparisons, reject duplicate names (including escaped variants) before
// looking up schema, snapshot or any identity. No legal value is a nested map.
struct Fields(BTreeMap<String, Value>);

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Unique;
        impl<'de> serde::de::Visitor<'de> for Unique {
            type Value = Fields;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a study declaration")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Fields, M::Error> {
                let mut fields = BTreeMap::new();
                while let Some((key, value)) = map.next_entry()? {
                    if fields.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate study field"));
                    }
                }
                Ok(Fields(fields))
            }
        }
        d.deserialize_map(Unique)
    }
}

fn opt_field<T>(v: &Option<Option<T>>) -> Option<&T> {
    v.as_ref().and_then(Option::as_ref)
}

fn valid_lifecycle_stage(stage: &str) -> bool {
    matches!(
        stage,
        "draft" | "registered" | "published" | "claimed" | "verified_complete"
    )
}

fn matches_request(doc: &models::StudyDocument, plan: &models::StudyPreview) -> bool {
    if v4::is_v4_candidate(&doc.content) {
        return v4::compile_canonical(&doc.content)
            .is_some_and(|(_, canonical)| canonical == plan.canonical);
    }
    serde_json::from_str::<Fields>(&doc.content)
        .ok()
        .and_then(|fields| serde_json::to_string(&fields.0).ok())
        .is_some_and(|canonical| canonical == plan.canonical)
}

fn safe_preview(preview: &models::StudyPreview) -> bool {
    let raw = &preview.canonical;
    if format!("{:x}", Sha256::digest(raw.as_bytes())) != preview.digest {
        return false;
    }
    if v4::is_v4_candidate(raw) {
        let Some((req, canonical)) = v4::compile_canonical(raw) else {
            return false;
        };
        return canonical == *raw
            && req.research_id == preview.research_id
            && req.version == preview.version
            && preview.rounds
                == req
                    .search_space
                    .trials
                    .div_ceil(req.search_space.batch_size)
            && preview.max_attempts == req.budget.max_attempts
            && opt_field(&preview.schema_version).is_none_or(|s| s == v4::SCHEMA_V4)
            && opt_field(&preview.task_type).is_none_or(|t| t == &req.task_type)
            && opt_field(&preview.request_id).is_none_or(|id| id == &req.request_id)
            && opt_field(&preview.lifecycle_stage)
                .is_none_or(|stage| valid_lifecycle_stage(stage));
    }
    if raw.len() > LIMIT
        || opt_field(&preview.schema_version).is_some()
        || opt_field(&preview.task_type).is_some()
        || opt_field(&preview.request_id).is_some()
        || opt_field(&preview.lifecycle_stage).is_some()
    {
        return false;
    }
    let Ok(doc @ Value::Object(_)) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    if !safe_declaration(&doc) {
        return false;
    }
    let trials = doc["trials"].as_u64().unwrap();
    doc["research_id"] == preview.research_id
        && doc["version"] == preview.version
        && u64::from(preview.rounds) == trials.div_ceil(doc["batch_size"].as_u64().unwrap())
        && u64::from(preview.max_attempts) == trials + 1 + doc["retries"].as_u64().unwrap()
        && serde_json::to_string(&doc.as_object().unwrap().iter().collect::<BTreeMap<_, _>>())
            .is_ok_and(|s| s == *raw)
}

fn safe_declaration(doc: &Value) -> bool {
    let (Some(fields), Some(id)) = (doc.as_object(), doc["research_id"].as_str()) else {
        return false;
    };
    let (Some(train), Some(validation), Some(trials), Some(size), Some(retries)) = (
        doc["train"].as_u64(),
        doc["validation"].as_u64(),
        doc["trials"].as_u64(),
        doc["batch_size"].as_u64(),
        doc["retries"].as_u64(),
    ) else {
        return false;
    };
    let version_ok = match (doc["schema"].as_str(), fields.len()) {
        (Some("research.v2"), 19) => doc["template"] == "daily-ridge-v1",
        (Some("research.v3"), 30) => {
            doc["card_digest"].as_str().is_some_and(|s| hex(s, 64))
                && study_scope::valid_request(doc)
        }
        _ => false,
    };
    version_ok
        && (1..=48).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && doc["version"]
            .as_u64()
            .is_some_and(|v| (1..=1_000_000).contains(&v))
        && (5..=12_000).contains(&train)
        && (3..=12_000).contains(&validation)
        && (doc["snapshot"] != "synthetic" || train + validation <= 117)
        && doc["seed"].as_u64().is_some_and(|n| n <= i32::MAX as u64)
        && doc["priority"].as_u64().is_some_and(|n| n <= 9)
        && doc["expires_at"]
            .as_i64()
            .is_some_and(|n| (1..=1_i64 << 40).contains(&n))
        && (1..=12).contains(&trials)
        && (1..=trials).contains(&size)
        && retries <= 4
        && doc["snapshot"]
            .as_str()
            .is_some_and(|s| s == "synthetic" || hex(s, 64))
        && doc["cpu_fallback"]
            .as_bool()
            .is_some_and(|fallback| !fallback || doc["compute"] == "prefer_gpu")
        && matches!(doc["budget"].as_str(), Some("exclusive" | "bounded"))
        && matches!(
            doc["compute"].as_str(),
            Some("cpu" | "data_local" | "gpu_only" | "prefer_gpu")
        )
        && matches!(
            doc["method"].as_str(),
            Some("grid" | "sobol" | "random" | "bayes")
        )
        && doc["cost_bps"].as_str().is_some_and(cost)
        && doc["lookbacks"].as_array().is_some_and(|a| {
            (trials as usize..=12).contains(&a.len())
                && a.windows(2).all(|v| v[0].as_u64() < v[1].as_u64())
                && a.iter().all(|v| {
                    v.as_u64()
                        .is_some_and(|x| (2..=252).contains(&x) && x + 3 <= train)
                })
        })
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn cost(text: &str) -> bool {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    !text.ends_with('.')
        && digits(whole)
        && (whole.len() == 1 || !whole.starts_with('0'))
        && fraction.len() <= 16
        && fraction.bytes().all(|b| b.is_ascii_digit())
        && (whole.len() <= 3 || (whole == "1000" && fraction.trim_matches('0').is_empty()))
}

// The research context can exceed rust_decimal's precision. Compare the
// position of the first nonzero digit with the decimal point after applying
// the exponent. Do not round away a violation at the last significant digit.
struct Bounds {
    digits: String,
    width: i32,
    sign: i8,
    within_unit: bool,
}

fn bounds(text: &str) -> Option<Bounds> {
    if text.len() > 96 {
        return None;
    }
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, shift) = match unsigned.split_once('E') {
        None => (unsigned, 0),
        Some((m, exp)) => {
            let n = exp.strip_prefix(['+', '-']).unwrap_or(exp);
            if n.len() > 5 || !digits(n) {
                return None;
            }
            (m, exp.parse::<i32>().ok()?)
        }
    };
    let (whole, fractional) = match mantissa.split_once('.') {
        None => (mantissa, ""),
        Some((a, b)) if b.len() <= 40 && digits(b) => (a, b),
        _ => return None,
    };
    if !digits(whole) || whole.len() > 40 {
        return None;
    }
    let all = format!("{whole}{fractional}");
    let significant = all.trim_start_matches('0');
    if significant.is_empty() {
        return Some(Bounds {
            digits: String::new(),
            width: 0,
            sign: 0,
            within_unit: true,
        });
    }
    let width = whole.len() as i32 + shift - (all.len() - significant.len()) as i32;
    Some(Bounds {
        digits: significant.trim_end_matches('0').to_owned(),
        width,
        sign: if text.starts_with('-') { -1 } else { 1 },
        within_unit: width < 1 || (width == 1 && significant.trim_end_matches('0') == "1"),
    })
}

fn valid_metrics(f: &models::StudyFinding) -> bool {
    f.rank_ic
        .as_ref()
        .and_then(|v| v.as_deref())
        .is_none_or(|s| bounds(s).is_some_and(|v| v.within_unit))
        && bounds(&f.drawdown).is_some_and(|v| v.sign <= 0 && v.within_unit)
        && bounds(&f.turnover).is_some_and(|v| v.sign >= 0)
        && [&f.net_return, &f.benchmark]
            .iter()
            .all(|s| bounds(s).is_some_and(|v| v.sign >= 0 || v.within_unit))
}

// Reconstruct the view to avoid reporting a cancellation, priority change,
// or lower ceiling before its revision actually appears in the journal.
fn matches_journal(entry: &models::StudyEntry, doc: &Value) -> bool {
    let mut state = "active";
    let mut limit = entry.plan.max_attempts;
    let initial_priority = if doc["schema"] == v4::SCHEMA_V4 {
        doc["budget"]["priority"].as_u64()
    } else {
        doc["priority"].as_u64()
    };
    let mut priority = initial_priority.unwrap_or(u64::MAX);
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

// The producer rebuilds attempts before cancellation, but stops before
// selecting candidates or reporting any result. A pause happens later and
// may retain a reverified report, a no-score diagnosis or an expired study.
fn matches_control(entry: &models::StudyEntry, p: &models::StudyProgress) -> bool {
    let pair = (p.status.as_str(), p.reason.as_str());
    match entry.state.as_str() {
        "cancelled" => {
            p.accepted.is_empty()
                && p.pending.is_empty()
                && p.duplicates == 0
                && match pair {
                    ("cancelled", "cancelled") | ("blocked", "permission") => p.conflicts == 0,
                    ("review", "conflict") => true,
                    _ => false,
                }
        }
        "paused" => matches!(
            pair,
            ("paused", "paused")
                | ("complete", "none")
                | ("expired", "expired")
                | ("blocked", "no_score" | "permission")
                | ("review", "conflict" | "divergence" | "unverified")
        ),
        // Lowering the ceiling to zero stops new work without revoking
        // previously verified reports, exclusion counts or diagnostics.
        "active" => {
            (entry.attempt_limit != 0 || !matches!(pair.0, "queued" | "running"))
                && !matches!(
                    pair,
                    ("cancelled" | "paused", _) | (_, "cancelled" | "paused")
                )
        }
        _ => false,
    }
}

fn safe_entry(entry: &mut models::StudyEntry) -> bool {
    let Ok(doc) = serde_json::from_str::<Value>(&entry.plan.canonical) else {
        return false;
    };
    if !safe_preview(&entry.plan) || !matches_journal(entry, &doc) {
        return false;
    }
    let is_v4 = doc["schema"] == v4::SCHEMA_V4;
    if is_v4 {
        if opt_field(&entry.lifecycle_stage)
            .is_some_and(|stage| !valid_lifecycle_stage(stage) || stage == "draft")
        {
            return false;
        }
    } else if opt_field(&entry.lifecycle_stage).is_some() {
        return false;
    }
    let Some(p) = entry.progress.as_ref().and_then(|v| v.as_deref()) else {
        return true;
    };
    let valid = if is_v4 {
        p.revision == entry.revision
            && v4::compile_canonical(&entry.plan.canonical)
                .is_some_and(|(req, _)| v4::valid_summary(p, &req, &entry.plan.digest))
    } else {
        safe_progress(p, &doc, entry.revision)
    };
    // A contradictory projection must neither override a verified stop nor
    // hide the journal, the current revision or the rest of the inbox.
    if !matches_control(entry, p) || (entry.state == "cancelled" && !valid) {
        entry.progress = None;
        return true;
    }
    valid
}

fn safe_progress(p: &models::StudyProgress, doc: &Value, revision: u32) -> bool {
    let mut unique = BTreeSet::new();
    let complete = p.status == "complete";
    let synthetic = doc["snapshot"] == "synthetic";
    let trials = doc["trials"].as_u64().unwrap_or(0);
    let Some(lags) = doc["lookbacks"].as_array() else {
        return false;
    };
    p.revision == revision
        && (1..=chrono::Utc::now().timestamp() + 60).contains(&p.synced_at)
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
        && events::valid_summary(p, doc, lags, trials)
        && if complete {
            hex(&p.report, 64)
                && p.reason == "none"
                && p.pending.is_empty()
                && p.conflicts == 0
                && p.accepted.len() as u64 == trials
                && ((synthetic && p.verdict == "simulation")
                    || (!synthetic && matches!(p.verdict.as_str(), "inconclusive" | "rejected")))
        } else {
            p.verdict == "unknown" && p.report.is_empty()
        }
}

async fn read_index(s: &AppState) -> Result<models::StudyIndex, Response> {
    let mut items = s
        .finance
        .read(|cfg| async move { upstream::list_studies(&cfg).await })
        .await
        .map_err(|fault| failed(fault, false, false))?;
    let mut keys = BTreeSet::new();
    if items.items.len() > 64
        || !items
            .items
            .iter_mut()
            .all(|e| safe_entry(e) && keys.insert((&e.plan.research_id, e.plan.version)))
    {
        return Err(Fault::invalid_response().into_response());
    }
    Ok(items)
}

async fn index(State(s): State<AppState>) -> Response {
    read_index(&s).await.map(Json).into_response()
}

// Never acquire a library lock to list, pause, cut a budget or cancel.
// Re-read the current grant on each new submission, even after a preview.
async fn authorize(
    s: &AppState,
    raw: &str,
    preview: bool,
) -> Result<Option<std::fs::File>, Response> {
    if v4::is_v4_candidate(raw) {
        return if preview || v4::compile_canonical(raw).is_some() {
            Ok(None)
        } else {
            Err(invalid())
        };
    }
    let doc = match serde_json::from_str::<Fields>(raw) {
        Ok(fields) => Value::Object(fields.0.into_iter().collect()),
        // Preview is side-effect free. Send malformed text unchanged to the
        // compiler, but never accept a successful response to ambiguous input.
        Err(_) if preview => return Ok(None),
        Err(_) => return Err(invalid()),
    };
    if doc["schema"] != "research.v3" {
        return if preview || safe_declaration(&doc) {
            Ok(None)
        } else {
            Err(invalid())
        };
    }
    if !safe_declaration(&doc)
        || doc["expires_at"]
            .as_i64()
            .is_none_or(|v| v <= chrono::Utc::now().timestamp())
    {
        return Err(invalid());
    }
    let (lock, library) = library::read_locked(s).await?;
    if !library.permits(&doc) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "study_not_permitted",
            "Verify the current research card and data permissions",
        ));
    }
    Ok(Some(lock))
}

async fn authorize_control(s: &AppState, c: &Control) -> Result<Option<std::fs::File>, Response> {
    if !matches!(c.action.as_str(), "resume" | "priority") {
        return Ok(None);
    }
    let index = read_index(s).await?;
    let Some(item) = index.items.iter().find(|e| e.plan.digest == c.digest) else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "study_missing",
            "Study unavailable. Read the current index",
        ));
    };
    authorize(s, &item.plan.canonical, false).await
}

fn request(body: Body) -> Result<models::StudyDocument, StatusCode> {
    let Json(raw) = body.map_err(|e| e.status())?;
    let text = raw.get();
    if !text.trim_start().starts_with('{') {
        return Err(if text.len() > LIMIT {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        });
    }
    if text.len() > LIMIT {
        let doc: Document =
            serde_json::from_str(text).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        if !v4::is_v4_candidate(&doc.content) {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        return Ok(models::StudyDocument::new(doc.content));
    }
    let doc: Document = serde_json::from_str(text).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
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
    let _lock = match authorize(&s, &input.content, true).await {
        Ok(lock) => lock,
        Err(response) => return response,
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

fn checked_entry(mut entry: models::StudyEntry) -> Result<models::StudyEntry, Fault> {
    safe_entry(&mut entry)
        .then_some(entry)
        .ok_or_else(Fault::invalid_response)
}

async fn register(State(s): State<AppState>, body: Body) -> Response {
    let input = match request(body) {
        Ok(v) => v,
        Err(status) => return rejected(status),
    };
    let _lock = match authorize(&s, &input.content, false).await {
        Ok(lock) => lock,
        Err(response) => return response,
    };
    match s
        .finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { upstream::register_study(&cfg, input).await }
        })
        .await
        .and_then(checked_entry)
    {
        Ok(v) if matches_request(&input, &v.plan) => Json(v).into_response(),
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
    let _lock = match authorize_control(&s, &c).await {
        Ok(lock) => lock,
        Err(response) => return response,
    };
    let input = models::StudyControl::new(c.action, c.digest, c.expected_revision, c.value);
    match s
        .finance
        .post_once(|cfg| {
            let input = input.clone();
            async move { upstream::control_study(&cfg, input).await }
        })
        .await
        .and_then(checked_entry)
    {
        Ok(v)
            if v.plan.digest == input.digest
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
