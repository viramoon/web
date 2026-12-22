//! Event diagnostics are a closed alternative to daily cross-sectional metrics.
use super::*;
use std::collections::HashMap;

fn exclusions(count: u32, reasons: &HashMap<String, u32>) -> bool {
    reasons.len() <= 32
        && reasons.iter().all(|(name, number)| {
            *number != 0
                && matches!(
                    name.as_str(),
                    "unsettled"
                        | "unscored"
                        | "missing_partition"
                        | "withdrawn"
                        | "insufficient_evidence"
                        | "untradable"
                        | "overlap"
                        | "expiry_mismatch"
                        | "iv_outside_quote"
                        | "self_report"
                        | "horizon_mismatch"
                        | "flat_surprise"
                        | "unchanged_decision"
                        | "outside_session"
                        | "incomplete_window"
                        | "missing_verified_first"
                        | "missing_comparable_snapshot"
                        | "non_point_value"
                        | "incomplete_tradable_window"
                )
        })
        && reasons.values().map(|n| u64::from(*n)).sum::<u64>() == u64::from(count)
}

fn valid_gaps(gaps: &models::EventGaps, p: &models::StudyProgress, trials: u64) -> bool {
    p.permission != "unknown"
        && p.conflicts == 0
        && p.pending.is_empty()
        && p.accepted.len() as u64 == trials
        && (1..=1_000_000).contains(&(u64::from(gaps.evaluated) + u64::from(gaps.excluded)))
        && exclusions(gaps.excluded, &gaps.exclusions)
        && match gaps.phase.as_str() {
            "validation" => p.accepted.iter().all(|lag| gaps.evaluated < *lag),
            "holdout" => {
                gaps.evaluated == 0
                    && u64::from(p.attempts)
                        > trials + u64::from(p.duplicates) + u64::from(p.failures)
            }
            _ => false,
        }
}

fn optional(v: &Option<Option<String>>) -> Option<&str> {
    v.as_ref().and_then(|v| v.as_deref())
}

fn probability(v: &Option<Option<String>>, expected: bool) -> bool {
    let text = optional(v);
    text.is_some() == expected
        && text.is_none_or(|s| bounds(s).is_some_and(|n| n.sign >= 0 && n.within_unit))
}

// Python rounds each ratio to 34 significant digits, half to even. Seven
// leading digits suffice to locate the only possible count (n <= 1_000_000).
// Divide again one digit at a time to verify the entire rounded coefficient.
// This avoids floats, as well as a 10^39 intermediate for the smallest rate.
fn hit_count(text: &str, n: u32) -> Option<u32> {
    let rate = bounds(text)?;
    if !(1..=1_000_000).contains(&n) || rate.sign < 0 || !rate.within_unit {
        return None;
    }
    if rate.sign == 0 {
        return Some(0);
    }
    if rate.width < -5 || rate.digits.len() > 34 {
        return None;
    }
    let mantissa = rate.digits.parse::<u128>().ok()? * 10_u128.pow(34 - rate.digits.len() as u32);
    let total = u128::from(n);
    let prefix = mantissa / 10_u128.pow(27);
    let scale = 10_u128.pow((7 - rate.width) as u32);
    let hits = (prefix * total + scale / 2) / scale;
    let mut quotient = hits / total;
    let mut remainder = hits % total;
    for _ in 0..(34 - rate.width) {
        remainder *= 10;
        quotient = quotient.checked_mul(10)?.checked_add(remainder / total)?;
        remainder %= total;
    }
    if 2 * remainder > total || (2 * remainder == total && !quotient.is_multiple_of(2)) {
        quotient += 1;
    }
    (quotient == mantissa).then_some(hits as u32)
}

fn pairs_match(f: &models::EventFinding) -> bool {
    let count = |text| hit_count(optional(text)?, f.evaluated);
    let (Some(a), Some(b)) = (count(&f.hit_rate), count(&f.baseline_rate)) else {
        return false;
    };
    let least = f.evaluated.saturating_sub(a + b);
    let most = f.evaluated - a.max(b);
    (least..=most).contains(&f.joint_misses)
}

fn valid_finding(f: &models::EventFinding, doc: &Value, verdict: &str) -> bool {
    let checkpoint = optional(&f.checkpoint);
    let score = optional(&f.score);
    let net = optional(&f.mean_net_return);
    let brier = doc["baseline"] == "matched-probability-v1";
    let category = doc["category"].as_str();
    let rejected = [score, net]
        .into_iter()
        .flatten()
        .any(|s| bounds(s).is_some_and(|v| v.sign <= 0));
    f.evaluated > 0
        && u64::from(f.evaluated) + u64::from(f.excluded) <= 1_000_000
        && pairs_match(f)
        && f.overlapping <= f.excluded
        && exclusions(f.excluded, &f.exclusions)
        && f.exclusions.get("overlap").copied().unwrap_or(0) == f.overlapping
        && checkpoint.is_some() == matches!(category, Some("macro" | "earnings" | "news"))
        && checkpoint.is_none_or(|s| hex(s, 64))
        && f.development_sha256 != f.holdout_sha256
        && [
            &f.source_sha256,
            &f.development_sha256,
            &f.holdout_sha256,
            &f.code_sha256,
        ]
        .into_iter()
        .all(|s| hex(s, 64))
        && probability(&f.brier, brier)
        && probability(&f.baseline_brier, brier)
        && score.is_some() == (f.evaluated >= f.chosen_lag)
        && score.is_none_or(|s| bounds(s).is_some_and(|n| n.within_unit))
        && net.is_some() != matches!(category, Some("prediction" | "drawdown"))
        && net.is_none_or(|s| bounds(s).is_some())
        && (doc["snapshot"] == "synthetic" || (verdict == "rejected") == rejected)
}

// This check intentionally does not consult the library. It protects GET and
// cancellation receipts even when access to the linked publication has ended.
pub(super) fn valid_summary(
    p: &models::StudyProgress,
    doc: &Value,
    lags: &[Value],
    trials: u64,
) -> bool {
    let daily = p.finding.as_ref().and_then(|v| v.as_deref());
    let finding = p.event_finding.as_ref().and_then(|v| v.as_deref());
    let gaps = p.event_gaps.as_ref().and_then(|v| v.as_deref());
    let event = doc["schema"] == "research.v3";
    let no_score = event && p.status == "blocked" && p.reason == "no_score";
    if gaps.is_some() != no_score || gaps.is_some_and(|g| !valid_gaps(g, p, trials)) {
        return false;
    }
    if p.status != "complete" {
        return daily.is_none() && finding.is_none();
    }
    let (lag, tied, boundary) = match (event, daily, finding) {
        (false, Some(f), None) if valid_metrics(f) => (f.chosen_lag, f.tied, f.at_boundary),
        (true, None, Some(f)) if valid_finding(f, doc, &p.verdict) => {
            (f.chosen_lag, f.tied, f.at_boundary)
        }
        _ => return false,
    };
    p.accepted.contains(&lag)
        && (1..=trials).contains(&u64::from(tied))
        && boundary
            == (lags.first().is_some_and(|v| v == lag) || lags.last().is_some_and(|v| v == lag))
}

#[test]
fn recover_integer_observations_from_decimal_and_exponent_text() {
    for (text, n, hits) in [
        ("-0E+6", 1, 0),
        ("1.00E-6", 1_000_000, 1),
        ("1", 1_000_000, 1_000_000),
        ("0.1428571428571428571428571428571429", 7, 1),
        ("0.01980198019801980198019801980198020", 101, 2),
        ("0.9800369401108203324609973829921490", 999_997, 980_034),
        ("0.000001000001000001000001000001000001000", 999_999, 1),
    ] {
        assert_eq!(hit_count(text, n), Some(hits));
    }
    for text in [
        "1E-7",
        "1E-99999",
        "-1",
        "0.000000999999999999999999999999999999999",
        "0.33333333333333333333333333333333333",
    ] {
        assert_eq!(hit_count(text, 1_000_000), None);
    }
}
