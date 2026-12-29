//! F8 sorts serialized keys, which differ from the ranked screener cursor.
//! A shorter page can still have a successor when an evaluation is large.
use super::{Exact, models, opt, permitted, valid_factor};
use crate::research::{EvaluationQuery, FactorQuery, safe_segment};
use chrono::NaiveDate;
use std::collections::HashSet;

fn id(value: &str) -> bool {
    value.len() <= 64 && safe_segment(value) && !value.bytes().any(|b| b.is_ascii_uppercase())
}

fn version(value: &str) -> bool {
    let mut parts = value.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|s| {
            (1..=10).contains(&s.len())
                && (s == "0" || !s.starts_with('0'))
                && s.bytes().all(|b| b.is_ascii_digit())
        })
    }) && parts.next().is_none()
}

fn pagination(limit: Option<u32>, after: Option<&str>, valid: impl Fn(&str, &str) -> bool) -> bool {
    (1..=100).contains(&limit.unwrap_or(50))
        && after.is_none_or(|s| s.split_once('@').is_some_and(|(a, b)| valid(a, b)))
}

fn ordered_page<T>(
    items: &[T],
    limit: Option<u32>,
    after: Option<&str>,
    next: Option<&String>,
    key: impl Fn(&T) -> String,
) -> bool {
    if items.len() > limit.unwrap_or(50) as usize {
        return false;
    }
    let mut last = None::<String>;
    for item in items {
        let current = key(item);
        if last
            .as_deref()
            .or(after)
            .is_some_and(|prior| prior >= current.as_str())
        {
            return false;
        }
        last = Some(current);
    }
    next.is_none() || last.as_ref() == next
}

impl FactorQuery {
    pub(in crate::research) fn valid(&self) -> bool {
        pagination(self.limit, self.after.as_deref(), |name, v| {
            id(name) && version(v)
        }) && self.factor_id.as_deref().is_none_or(id)
            && self.version.as_deref().is_none_or(version)
    }

    pub(in crate::research) fn matches(&self, page: &models::FactorReadPage) -> bool {
        page.schema_version == 1
            && ordered_page(
                &page.items,
                self.limit,
                self.after.as_deref(),
                opt(&page.next_cursor),
                |item| format!("{}@{}", item.factor_id, item.version),
            )
            && page.items.iter().all(|item| {
                id(&item.factor_id)
                    && version(&item.version)
                    && self
                        .factor_id
                        .as_ref()
                        .is_none_or(|id| id == &item.factor_id)
                    && self.version.as_ref().is_none_or(|v| v == &item.version)
                    && valid_factor(item)
            })
    }
}

impl EvaluationQuery {
    pub(in crate::research) fn valid(&self, factor: &str) -> bool {
        id(factor)
            && pagination(self.limit, self.after.as_deref(), |v, name| {
                version(v) && id(name)
            })
            && self.version.as_deref().is_none_or(version)
    }

    pub(in crate::research) fn matches(
        &self,
        factor: &str,
        page: &models::FactorEvaluationPage,
    ) -> bool {
        page.schema_version == 1
            && ordered_page(
                &page.items,
                self.limit,
                self.after.as_deref(),
                opt(&page.next_cursor),
                |item| format!("{}@{}", item.version, item.evaluation_id),
            )
            && page.items.iter().all(|item| {
                factor == item.factor_id
                    && self.version.as_ref().is_none_or(|v| v == &item.version)
                    && valid_report(item)
            })
    }
}

pub(in crate::research) fn detail_key(factor: &str, evaluation: &str, v: &str) -> bool {
    id(factor) && id(evaluation) && version(v)
}

fn valid_amount(value: &Option<Option<String>>) -> bool {
    opt(value).is_none_or(|s| Exact::factor(s).is_some())
}

fn distribution(d: &models::FactorDistribution) -> bool {
    [&d.mean, &d.ratio, &d.sample_std]
        .into_iter()
        .all(valid_amount)
}

fn portfolio(p: &models::FactorPortfolioSummary) -> bool {
    [
        &p.cumulative_gross_return,
        &p.cumulative_net_return,
        &p.total_fee_fraction,
        &p.total_turnover,
    ]
    .into_iter()
    .all(valid_amount)
}

fn date(s: &str) -> Option<NaiveDate> {
    s.parse::<NaiveDate>().ok().filter(|v| v.to_string() == s)
}

fn window(w: &models::FactorWindowSummary, peers: &HashSet<(&str, &str)>) -> bool {
    date(&w.window.start)
        .zip(date(&w.window.end))
        .is_some_and(|(start, end)| start <= end)
        && valid_amount(&w.factor_coverage)
        && valid_amount(&w.scored_coverage)
        && w.ic.iter().all(|(h, d)| {
            h.parse::<u32>().is_ok_and(|v| v > 0 && h == &v.to_string()) && distribution(d)
        })
        && w.redundancy.iter().all(|(key, d)| {
            key.split_once('@').is_some_and(|key| peers.contains(&key)) && distribution(d)
        })
        && distribution(&w.gross_information)
        && distribution(&w.net_information)
        && portfolio(&w.benchmark)
        && w.quantiles.iter().all(portfolio)
}

pub(in crate::research) fn valid_report(report: &models::FactorEvaluationItem) -> bool {
    let mut peers = HashSet::new();
    detail_key(&report.factor_id, &report.evaluation_id, &report.version)
        && permitted(&report.access)
        && super::series::report_valid(report)
        && Exact::factor(&report.cost_bps).is_some()
        && report.peer_factors.iter().all(|p| {
            permitted(&p.access)
                && id(&p.factor_id)
                && version(&p.version)
                && peers.insert((p.factor_id.as_str(), p.version.as_str()))
        })
        && report.windows.iter().all(|w| window(w, &peers))
}
