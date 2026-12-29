//! Read-only Finance projections. Never forward opaque upstream errors,
//! local credentials, task payloads or arbitrary metadata.
mod drive;
mod events;
mod page;
mod telemetry;
mod trials;
mod v4;

use super::*;
use crate::finance::Fault;
use finance_client::apis::research_plans_api as upstream;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const STUDIES: &str = "/api/v1/research/plans";
const LIMIT: usize = 16 * 1024;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route(STUDIES, get(index))
}

fn failed(fault: Fault) -> Response {
    use StatusCode as S;
    match fault.status {
        S::BAD_REQUEST => page::invalid(),
        S::NOT_FOUND | S::METHOD_NOT_ALLOWED => api_error(
            S::SERVICE_UNAVAILABLE,
            "study_unavailable",
            "Research plans are unavailable with this Finance version",
        ),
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

fn opt_field<T>(v: &Option<Option<T>>) -> Option<&T> {
    v.as_ref().and_then(Option::as_ref)
}

fn valid_lifecycle_stage(stage: &str) -> bool {
    matches!(
        stage,
        "draft" | "registered" | "published" | "claimed" | "verified_complete"
    )
}

fn matrix_request(entry: &models::StudyEntry) -> Option<v4::V4Request> {
    let plan = &entry.plan;
    let (req, canonical) = v4::compile_canonical(&plan.canonical)?;
    (canonical == plan.canonical
        && req.research_id == plan.research_id
        && req.version == plan.version
        && plan.rounds
            == req
                .search_space
                .trials
                .div_ceil(req.search_space.batch_size)
        && plan.max_attempts == req.budget.max_attempts
        && opt_field(&plan.schema_version).is_none_or(|s| s == v4::SCHEMA_V4)
        && opt_field(&plan.task_type).is_none_or(|t| t == &req.task_type)
        && opt_field(&plan.request_id).is_none_or(|id| id == &req.request_id)
        && opt_field(&plan.lifecycle_stage).is_none_or(|stage| valid_lifecycle_stage(stage))
        && opt_field(&entry.lifecycle_stage)
            .is_none_or(|stage| valid_lifecycle_stage(stage) && stage != "draft"))
    .then_some(req)
}

fn safe_plan(plan: &models::StudyPreview, doc: &Value) -> bool {
    if !safe_declaration(doc) {
        return false;
    }
    let trials = doc["trials"].as_u64().unwrap();
    doc["research_id"] == plan.research_id
        && doc["version"] == plan.version
        && u64::from(plan.rounds) == trials.div_ceil(doc["batch_size"].as_u64().unwrap())
        && u64::from(plan.max_attempts) == trials + 1 + doc["retries"].as_u64().unwrap()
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
        && (state == entry.state || telemetry::dispatch_stop(entry))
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

// Conflicting Drive manifests can share a task ID. Neither should
// shadow a historical plan that happens to have the same name.
#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum StudyKey {
    Historical(String, u32),
    Manifest(String),
    Request(String, String),
}

fn checked_key(entry: &mut models::StudyEntry, query: &page::List) -> Option<StudyKey> {
    let plan = &entry.plan;
    let raw = &plan.canonical;
    if raw.len() > v4::MAX_V4_BYTES
        || format!("{:x}", Sha256::digest(raw.as_bytes())) != plan.digest
    {
        return None;
    }
    let doc: Value = serde_json::from_str(raw).ok()?;
    if !query.matches(entry, doc["schema"].as_str()?)
        || !telemetry::entry(entry, doc["schema"].as_str()?)
    {
        return None;
    }
    let matrix = if doc["schema"] == v4::SCHEMA_V4 {
        Some(matrix_request(entry)?)
    } else {
        if raw.len() > LIMIT
            || opt_field(&plan.schema_version).is_some()
            || opt_field(&plan.task_type).is_some()
            || opt_field(&plan.request_id).is_some()
            || opt_field(&plan.lifecycle_stage).is_some()
            || opt_field(&entry.lifecycle_stage).is_some()
        {
            return None;
        }
        // Byte equality also rejects duplicate keys, escaped aliases and whitespace.
        let sorted = doc.as_object()?.iter().collect::<BTreeMap<_, _>>();
        if serde_json::to_string(&sorted).ok()? != *raw {
            return None;
        }
        if doc["schema"] == "colab-task.v1" {
            return drive::manifest(entry, &doc).map(StudyKey::Manifest);
        }
        if !safe_plan(plan, &doc) {
            return None;
        }
        None
    };
    if !matches_journal(entry, &doc) {
        return None;
    }
    // SDK rounds of one research project can share the same version.
    let key = match opt_field(&plan.request_id) {
        Some(id) => StudyKey::Request(plan.research_id.clone(), id.clone()),
        None => StudyKey::Historical(plan.research_id.clone(), plan.version),
    };
    let Some(p) = entry.progress.as_ref().and_then(|v| v.as_deref()) else {
        return Some(key);
    };
    let valid = if let Some(req) = matrix {
        p.revision == entry.revision && v4::valid_summary(p, &req, &plan.digest)
    } else {
        opt_field(&p.matrix_finding).is_none() && safe_progress(p, &doc, entry.revision)
    };
    // A contradictory projection must neither override a verified stop nor
    // hide the journal, the current revision or the rest of the inbox.
    if !matches_control(entry, p) || (entry.state == "cancelled" && !valid) {
        entry.progress = None;
        entry.dispositions = None;
        entry.held_reasons = None;
        return Some(key);
    }
    valid.then_some(key)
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

async fn index(
    State(s): State<AppState>,
    query: Result<Query<page::List>, QueryRejection>,
) -> Result<Json<models::StudyIndex>, Response> {
    let Ok(Query(q)) = query else {
        return Err(page::invalid());
    };
    if !q.valid() {
        return Err(page::invalid());
    }
    let query = &q;
    let mut items = s
        .finance
        .read(|cfg| async move {
            upstream::list_studies(
                &cfg,
                query.schema.as_deref(),
                query.state.as_deref(),
                query.study_id.as_deref(),
                query.limit.map(u32::from),
                query.after.as_deref(),
            )
            .await
        })
        .await
        .map_err(failed)?;
    let mut keys = BTreeSet::new();
    let mut digests = BTreeSet::new();
    if items.items.len() > usize::from(q.limit.unwrap_or(64))
        || opt_field(&items.next_cursor).is_some_and(|next| {
            !hex(next, 64) || Some(next) == q.after.as_ref() || items.items.is_empty()
        })
        || !items.items.iter_mut().all(|e| {
            digests.insert(e.plan.digest.clone())
                && checked_key(e, query).is_some_and(|key| keys.insert(key))
        })
    {
        return Err(Fault::invalid_response().into_response());
    }
    Ok(Json(items))
}
