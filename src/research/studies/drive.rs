//! The canonical JSON is a closed status summary, never the submitted
//! manifest. The manifest digest identifies the task across status updates.
use super::{digits, hex};
use chrono::{Datelike, NaiveDate};
use finance_client::models::{StudyEntry, StudyProgress};
use serde_json::Value;

fn date(value: &Value) -> Option<NaiveDate> {
    let text = value.as_str()?;
    let date = text.parse::<NaiveDate>().ok()?;
    ((2007..=2100).contains(&date.year()) && date.to_string() == text).then_some(date)
}

fn task_id(id: &str) -> bool {
    if !(1..=64).contains(&id.len())
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return false;
    }
    // Account-shaped identifiers must not become browser-visible task names.
    let upper = id.to_ascii_uppercase();
    !upper
        .strip_prefix("DU")
        .or_else(|| upper.strip_prefix('U'))
        .is_some_and(digits)
}

pub(super) fn manifest(entry: &StudyEntry, doc: &Value) -> Option<String> {
    let plan = &entry.plan;
    let id = doc["task_id"].as_str()?;
    let digest = doc["manifest_sha256"].as_str()?;
    let symbols = doc["symbol_count"].as_u64()?;
    let options = doc["option_count"].as_u64()?;
    let progress = entry.progress.as_ref()?.as_deref()?;
    // The caller already checked schema, canonical ordering and plan.digest.
    let valid = doc.as_object()?.len() == 12
        && hex(digest, 64)
        && task_id(id)
        && id == plan.research_id
        && date(&doc["start_date"])? <= date(&doc["end_date"])?
        && (1..=1_u64 << 40).contains(&doc["expires_at"].as_u64()?)
        && (60..=86400).contains(&doc["timeout_seconds"].as_u64()?)
        && matches!(doc["frequency"].as_str()?, "1m" | "1d")
        && matches!(
            doc["hardware"].as_str()?,
            "CPU" | "T4" | "L4" | "A100" | "H100"
        )
        && doc["allow_partial_symbols"].is_boolean()
        && symbols <= 500
        && options <= 500
        && symbols + options > 0
        && plan.version == 1
        && plan.rounds == 1
        && plan.max_attempts == 1
        && entry.revision == 0
        && entry.actions.is_empty()
        && entry.attempt_limit == 1
        && entry.priority <= 1000
        && entry.state == progress.status
        && super::opt_field(&progress.start_date).is_none_or(|d| doc["start_date"] == *d)
        && super::opt_field(&progress.end_date).is_none_or(|d| doc["end_date"] == *d)
        && super::opt_field(&progress.frequency).is_none_or(|f| doc["frequency"] == *f)
        && super::opt_field(&progress.instrument_count)
            .is_none_or(|&n| u64::from(n) == symbols + options)
        && valid_progress(progress, symbols + options);
    valid.then(|| digest.to_owned())
}

fn coverage(p: &StudyProgress, total: u64) -> bool {
    let mut parts = p.coverage.split('/');
    let mut count = || {
        let part = parts.next()?;
        if !digits(part) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let (Some(verified), Some(required), Some(excluded)) = (count(), count(), count()) else {
        return false;
    };
    let ready = matches!(
        p.status.as_str(),
        "READY_FOR_COLAB" | "RUNNING_COLAB" | "COMPLETED"
    );
    parts.next().is_none()
        && verified <= required
        && required <= 100_000
        && excluded <= total
        && (!ready || (required > 0 && verified == required))
        && sources(p, verified, required)
}

fn valid_progress(p: &StudyProgress, total: u64) -> bool {
    p.revision == 0
        && super::opt_field(&p.matrix_finding).is_none()
        && (1..=chrono::Utc::now().timestamp() + 60).contains(&p.synced_at)
        && (1..=32).contains(&p.status.len())
        && p.status.as_bytes()[0].is_ascii_uppercase()
        && p.status
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'_')
        && matches!(
            p.reason.as_str(),
            "none"
                | "resources"
                | "expired"
                | "conflict"
                | "permission"
                | "not_entitled"
                | "denied"
                | "parameters"
                | "oversized"
                | "contract"
                | "invalid"
                | "unlisted"
                | "outside_lifecycle"
                | "retry_exhausted"
                | "unreported"
                | "partial_symbols"
                | "input"
                | "offline"
                | "failed"
                | "timeout"
                | "cancelled"
                | "unconfigured"
                | "verifying_release"
        )
        && coverage(p, total)
        && p.accepted.is_empty()
        && p.pending.is_empty()
        && p.sessions.is_empty()
        && p.attempts <= 1
        && p.failures <= 1
        && p.conflicts <= 1
        && p.duplicates == 0
        && p.permission == "unknown"
        && p.paper == "unknown"
        && p.verdict == "unknown"
        && p.resource_trend == "unknown"
        && (p.report.is_empty() || hex(&p.report, 64))
        && p.finding.as_ref().is_none_or(Option::is_none)
        && p.event_finding.as_ref().is_none_or(Option::is_none)
        && p.event_gaps.as_ref().is_none_or(Option::is_none)
}

// Older stock feeds have no public source mapping. An explicit subset can
// therefore total less than the manifest coverage, never more.
fn sources(p: &StudyProgress, verified: u64, required: u64) -> bool {
    let Some(rows) = p.source_coverage.as_deref() else {
        return true;
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut missing = 0;
    let mut ready = 0;
    rows.len() <= 4
        && rows.iter().all(|r| {
            if !matches!(
                r.source.as_str(),
                "databento" | "thetadata" | "ibkr_reference" | "drive_macro"
            ) || !seen.insert(&r.source)
                || r.verified > r.required
                || r.required > 100_000
            {
                return false;
            }
            ready += u64::from(r.verified);
            missing += u64::from(r.required - r.verified);
            let code = super::opt_field(&r.code).map(String::as_str);
            match r.state.as_str() {
                "ready" => {
                    r.required > 0
                        && r.verified == r.required
                        && code.is_none_or(|v| v == "verified")
                }
                "pending" => {
                    r.required > 0 && r.verified == 0 && code.is_none_or(|v| v == "missing")
                }
                "partial" => {
                    r.required > 0
                        && (code == Some("partial_symbols")
                            || r.verified > 0
                                && r.verified < r.required
                                && code.is_none_or(|v| v == "syncing"))
                }
                "unknown" => code.is_none(),
                "blocked" => {
                    (r.required == 0 || r.verified < r.required)
                        && code.is_none_or(|v| {
                            matches!(
                                v,
                                "permission"
                                    | "not_entitled"
                                    | "denied"
                                    | "parameters"
                                    | "oversized"
                                    | "contract"
                                    | "invalid"
                                    | "unlisted"
                                    | "outside_lifecycle"
                                    | "retry_exhausted"
                                    | "unreported"
                                    | "unconfigured"
                                    | "resources"
                                    | "offline"
                                    | "failed"
                                    | "timeout"
                                    | "partial_symbols"
                            )
                        })
                }
                _ => false,
            }
        })
        && ready <= verified
        && missing <= required - verified
}
