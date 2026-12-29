//! F8 references commit to the published projection, excluding mutable
//! approval history on a factor and the reference itself on a report.
use super::{Exact, models, opt};
use crate::research::{evidence::Histogram, lineage::valid_object_ref};
use chrono::NaiveDate;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn bound(
    r: &models::ResearchObjectRef,
    kind: &str,
    id: &str,
    version: &str,
    material: Value,
) -> bool {
    valid_object_ref(r)
        && r.kind == kind
        && r.id == id
        && r.version == version
        && serde_json::to_vec(&material)
            .is_ok_and(|bytes| r.digest == format!("sha256:{:x}", Sha256::digest(bytes)))
}

pub(super) fn factor_reference(item: &models::FactorReadItem) -> bool {
    opt(&item.object_ref).is_none_or(|r| {
        let mut details = json!(item.details);
        if let Some(map) = details.as_object_mut() {
            map.remove("history");
        }
        bound(
            r,
            "factor_definition",
            &item.factor_id,
            &item.version,
            json!({"factor_id":item.factor_id,"version":item.version,"details":details}),
        )
    })
}

pub(super) fn report_valid(item: &models::FactorEvaluationItem) -> bool {
    item.windows.iter().all(|w| series(w, item.quantile_count))
        && opt(&item.object_ref).is_none_or(|r| {
            let mut material = json!(item);
            if let Some(map) = material.as_object_mut() {
                map.remove("object_ref");
            }
            bound(
                r,
                "study_run",
                &format!("{}/{}", item.factor_id, item.evaluation_id),
                &item.version,
                material,
            )
        })
}

fn series(w: &models::FactorWindowSummary, quantiles: u32) -> bool {
    let ic = w.rolling_ic_series.as_deref().unwrap_or_default();
    let equity = w.quantile_equity_series.as_deref().unwrap_or_default();
    if ic.is_empty() && equity.is_empty() {
        return opt(&w.series_truncated).is_none();
    }
    if w.window.phase == models::EvaluationPhase::OutOfSample
        || w.window.start >= w.window.end
        || w.quantiles.len() != quantiles as usize
        || ic.len() > 1500 * w.ic.len()
        || equity.len() > 1500 * w.quantiles.len()
    {
        return false;
    }
    let in_window = |d: &str| {
        w.window.start.as_str() <= d
            && d <= w.window.end.as_str()
            && d.parse::<NaiveDate>().is_ok_and(|day| day.to_string() == d)
    };
    let mut samples = BTreeMap::new();
    let mut prev = None;
    for p in ic {
        if !in_window(&p.date)
            || !w.ic.contains_key(&p.horizon.to_string())
            || p.horizon == 0
            || prev
                .replace((&p.date, p.horizon))
                .is_some_and(|prior| prior >= (&p.date, p.horizon))
            || Exact::factor(&p.ic).is_none_or(|n| !(Exact::MINUS_ONE..=Exact::ONE).contains(&n))
        {
            return false;
        }
        *samples.entry((true, p.horizon)).or_insert(0usize) += 1;
    }
    let mut prev = None;
    for p in equity {
        if !in_window(&p.date)
            || !(1..=quantiles).contains(&p.quantile)
            || prev
                .replace((&p.date, p.quantile))
                .is_some_and(|prior| prior >= (&p.date, p.quantile))
            || p.equity.starts_with('-')
            || Exact::factor(&p.equity).is_none()
        {
            return false;
        }
        *samples.entry((false, p.quantile)).or_insert(0) += 1;
    }
    samples.values().all(|n| *n <= 1500)
        && (!opt(&w.series_truncated).copied().unwrap_or(false)
            || samples.values().any(|n| *n == 1500))
}

pub(super) fn section(section: &models::FactorUniverseScreener) -> bool {
    let Some(rows) = section.histogram_bins.as_ref().filter(|r| !r.is_empty()) else {
        return true;
    };
    let Some(mut bins) = Histogram::new(
        rows.iter()
            .map(|b| (b.lower.as_str(), b.upper.as_str(), b.count)),
        Exact::research,
    ) else {
        return false;
    };
    section.rows.iter().all(|row| {
        opt(&row.value).is_none_or(|v| Exact::research(v).is_some_and(|n| bins.consume(n, None)))
    })
}
