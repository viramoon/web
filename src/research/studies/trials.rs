//! Search diagnostics describe observed trials. A training epoch is not
//! another trial. The signed declaration retains its original precision.
use super::{models, opt_field as opt, v4::V4Request};
use crate::research::evidence::{Exact, Histogram, research_label};
use std::collections::BTreeSet;

fn trial(s: &str) -> Option<Exact<'_>> {
    Exact::parse(s, 48, 80)
}

fn allowed(r: &V4Request, key: &str, value: &str) -> bool {
    if !research_label(key, 64)
        || !key.as_bytes()[0].is_ascii_lowercase()
        || !key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || !value.is_ascii()
        || !research_label(value, 128)
    {
        return false;
    }
    if r.search_space
        .param_grid
        .get(key)
        .is_some_and(|values| values.iter().any(|v| v == value))
    {
        return true;
    }
    if r.task_type != "factor_combination_search" {
        return false;
    }
    let Some(n) = trial(value) else { return false };
    match key {
        "rebalance_horizon" => value
            .parse::<u16>()
            .is_ok_and(|days| (1..=252).contains(&days)),
        "threshold" | "shrinkage" | "turnover_penalty" => n >= Exact::ZERO,
        _ => key.strip_prefix("weight_").is_some_and(|s| {
            s.parse::<usize>()
                .is_ok_and(|i| i < r.factor_refs.len() && i.to_string() == s)
                && (Exact::MINUS_ONE..=Exact::ONE).contains(&n)
        }),
    }
}

// The SDK stores the selected scalar rounded to twelve places (ties to
// even). Compare its exact coefficient without narrowing the trial itself.
fn ticks(text: &str) -> Option<i128> {
    let raw = text.strip_prefix('-').unwrap_or(text);
    let (whole, frac) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.len() > 18 {
        return None;
    }
    let padded = format!("{frac:0<12}");
    let (digits, tail) = padded.split_at(12);
    let mut value = format!("{whole}{digits}").parse::<i128>().ok()?;
    if let Some((&first, rest)) = tail.as_bytes().split_first()
        && (first > b'5' || first == b'5' && (value % 2 != 0 || rest.iter().any(|&b| b != b'0')))
    {
        value += 1;
    }
    Some(if text.starts_with('-') { -value } else { value })
}

fn primary(score: &str, main: &str) -> bool {
    if trial(score).is_none() || trial(main).is_none() {
        return false;
    }
    trial(score) == trial(main)
        || (main
            .split_once('.')
            .is_none_or(|(_, f)| f.trim_end_matches('0').len() <= 12)
            && ticks(main).is_some_and(|t| ticks(score) == Some(t)))
}

fn score<'a>(r: &V4Request, s: &'a str) -> Option<Exact<'a>> {
    trial(s).filter(|n| match r.objective.primary_metric.as_str() {
        "rank_ic" => (Exact::MINUS_ONE..=Exact::ONE).contains(n),
        "validation_huber_loss" => *n >= Exact::ZERO,
        _ => true,
    })
}

pub(super) fn valid(
    m: &models::MatrixFinding,
    r: &V4Request,
    accepted: &[u32],
    observed: bool,
) -> bool {
    let bins = m.trial_score_histogram.as_deref().unwrap_or_default();
    let top = m.top_trials.as_deref().unwrap_or_default();
    let curve = m.loss_curve.as_deref().unwrap_or_default();
    if !observed {
        return bins.is_empty() && top.is_empty() && curve.is_empty();
    }
    if !accepted.windows(2).all(|p| p[0] < p[1])
        || curve.len() > 256
        || (!curve.is_empty() && r.task_type != "deep_learning_factor")
        || !curve.windows(2).all(|p| p[0].epoch < p[1].epoch)
        || curve.iter().any(|point| {
            !(1..=256).contains(&point.epoch)
                || trial(&point.train_loss).is_none_or(|n| n < Exact::ZERO)
                || opt(&point.validation_loss)
                    .is_some_and(|loss| trial(loss).is_none_or(|n| n < Exact::ZERO))
        })
    {
        return false;
    }
    let mut validation = curve.iter().filter_map(|p| opt(&p.validation_loss));
    if validation.clone().next().is_some()
        && !validation.any(|loss| primary(loss, &m.primary_metric_value))
    {
        return false;
    }
    if bins.is_empty() {
        return !curve.is_empty() && top.is_empty();
    }
    if !((24..=64).contains(&bins.len())
        || bins.len() == 1 && trial(&bins[0].lower) == trial(&bins[0].upper))
    {
        return false;
    }
    let Some(mut hist) = Histogram::new(
        bins.iter()
            .map(|b| (b.lower.as_str(), b.upper.as_str(), b.count)),
        |v| score(r, v),
    ) else {
        return false;
    };
    if hist.total > accepted.len() as u64
        || top.len() != hist.total.min(16) as usize
        || !primary(&top[0].score, &m.primary_metric_value)
    {
        return false;
    }
    let maximize = r.objective.direction == "maximize";
    let mut seen = BTreeSet::new();
    let mut previous = None;
    top.iter().enumerate().all(|(i, t)| {
        let Some(value) = score(r, &t.score) else {
            return false;
        };
        if let Some((prior, idx)) = previous.replace((value, t.trial_index))
            && (prior == value && idx >= t.trial_index
                || maximize && prior < value
                || !maximize && prior > value)
        {
            return false;
        }
        accepted.binary_search(&t.trial_index).is_ok()
            && seen.insert(t.trial_index)
            && t.parameters.len() <= 260
            && t.parameters.iter().all(|(k, v)| allowed(r, k, v))
            && hist.consume(value, (i == 0).then_some(maximize))
    })
}
