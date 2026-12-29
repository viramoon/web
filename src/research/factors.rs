//! Check the published view. Finance owns the underlying reports and approvals.
//! A report reference is not permission to fetch a study or advance its state.
use super::{
    evidence::{Exact, research_label},
    models,
};
use models::FactorState::{
    BacktestSelectable, ObserveOnly, OutOfSampleValidation, Research, ResearchOnly,
};

fn permitted(access: &models::FactorReadAccess) -> bool {
    !access.license.trim().is_empty()
        && access.record_local
        && access.derive_non_display
        && !access.redistribute
}

fn advances(from: models::FactorState, to: models::FactorState) -> bool {
    matches!(
        (from, to),
        (Research, OutOfSampleValidation)
            | (OutOfSampleValidation, ObserveOnly)
            | (ObserveOnly, BacktestSelectable)
    )
}

fn valid_change(change: &models::Transition, state: models::FactorState) -> bool {
    let evidence = change.evidence_ref.as_ref().and_then(|v| v.as_deref());
    let forward = advances(state, change.current);
    change.previous == state
        && !change.reason.trim().is_empty()
        && (forward || advances(change.current, state))
        && (!forward || evidence.is_some())
        && evidence.is_none_or(|v| {
            !v.trim().is_empty()
                && v.strip_prefix("study:")
                    .is_none_or(|digest| super::studies::hex(digest, 64))
        })
}

pub(super) fn valid_factor(item: &models::FactorReadItem) -> bool {
    if !series::factor_reference(item)
        || !permitted(&item.access)
        || item.tradable
        || item.selectable_for_backtest != (item.state == BacktestSelectable)
    {
        return false;
    }
    match item.details.as_ref() {
        models::FactorDetails::FactorDetailsOneOf(factor) => {
            let mut state = Research;
            for change in &factor.history {
                if !valid_change(change, state) {
                    return false;
                }
                state = change.current;
            }
            // Registered once per version. Legacy definitions omit the
            // one-session default and retain their original digest.
            state == item.state
                && !factor.data_version.trim().is_empty()
                && factor.approval_horizon != Some(0)
        }
        models::FactorDetails::FactorDetailsOneOf1(_) => item.state == ResearchOnly,
    }
}

mod reports;
mod series;
pub(super) use reports::{detail_key, valid_report};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FactorScreenerQuery {
    factor_id: Option<String>,
    version: Option<String>,
    review_state: Option<models::ResearchReviewState>,
    universe: Option<String>,
    after: Option<String>,
    limit: Option<u16>,
}

fn opt<T>(v: &Option<Option<T>>) -> Option<&T> {
    v.as_ref().and_then(Option::as_ref)
}

type RankKey<'a> = (u32, &'a str, &'a str, &'a str);

fn rank_key(item: &models::FactorScreenerItem) -> RankKey<'_> {
    let r = &item.object_ref;
    (item.rank, &r.id, &r.version, &r.kind)
}

fn cursor_key(cursor: &str) -> Option<RankKey<'_>> {
    let mut parts = cursor.split('@');
    let (rank, id, version) = (parts.next()?, parts.next()?, parts.next()?);
    // Three-part cursors consumed both kinds at a tied rank. New cursors
    // distinguish the definition from its separately published panel.
    let kind = parts.next().unwrap_or("factor_panel");
    (!rank.starts_with('0')
        && rank.bytes().all(|b| b.is_ascii_digit())
        && super::lineage::valid_object_id(id)
        && super::lineage::valid_pinned_version(version)
        && matches!(kind, "factor_definition" | "factor_panel")
        && parts.next().is_none())
    .then_some((rank.parse().ok()?, id, version, kind))
}

fn valid_screener_cursor(cursor: &str) -> bool {
    cursor_key(cursor).is_some()
}

fn bounded_score(s: &str) -> bool {
    Exact::research(s).is_some_and(|d| (Exact::MINUS_ONE..=Exact::ONE).contains(&d))
}

impl FactorScreenerQuery {
    fn valid(&self) -> bool {
        let limit = self.limit.unwrap_or(50);
        (1..=100).contains(&limit)
            && self
                .factor_id
                .as_deref()
                .is_none_or(super::lineage::valid_object_id)
            && self
                .version
                .as_deref()
                .is_none_or(super::lineage::valid_pinned_version)
            && self.review_state != Some(models::ResearchReviewState::Revoked)
            && self
                .universe
                .as_deref()
                .is_none_or(super::lineage::valid_source_slug)
            && self.after.as_deref().is_none_or(valid_screener_cursor)
    }

    fn matches(&self, page: &models::FactorScreenerResponse) -> bool {
        let Some(now) = chrono::Utc::now().timestamp_nanos_opt() else {
            return false;
        };
        let limit = usize::from(self.limit.unwrap_or(50));
        if page.schema_version != 1
            || page.items.len() > limit
            || page
                .items
                .windows(2)
                .any(|p| rank_key(&p[0]) >= rank_key(&p[1]))
            || self
                .after
                .as_deref()
                .and_then(cursor_key)
                .zip(page.items.first())
                .is_some_and(|(after, first)| rank_key(first) <= after)
            || opt(&page.next_cursor).is_some_and(|cursor| {
                let Some((rank, id, version, kind)) = cursor_key(cursor) else {
                    return true;
                };
                page.items.last().is_none_or(|item| {
                    let last = rank_key(item);
                    (last.0, last.1, last.2) != (rank, id, version)
                        || (cursor.matches('@').count() == 3 && last.3 != kind)
                })
            })
        {
            return false;
        }
        let mut seen_slots = std::collections::BTreeSet::new();
        page.items.iter().all(|item| {
            let oref = &item.object_ref;
            let slot = (oref.kind.as_str(), oref.id.as_str(), oref.version.as_str());
            if !seen_slots.insert(slot)
                || item.rank == 0
                || item.tradable
                || item.review_state == models::ResearchReviewState::Revoked
                || !super::lineage::valid_object_ref(oref)
                || !matches!(oref.kind.as_str(), "factor_definition" | "factor_panel")
                || self.factor_id.as_ref().is_some_and(|fid| &oref.id != fid)
                || self
                    .version
                    .as_ref()
                    .is_some_and(|ver| &oref.version != ver)
                || self
                    .review_state
                    .is_some_and(|expected| item.review_state != expected)
                || !research_label(&item.title, 160)
                || !super::lineage::valid_study_digest(&item.study_digest)
                || !super::lineage::valid_license(&item.access)
                || !item.access.display_allowed
                || item.access.revoked.unwrap_or(false)
                || opt(&item.access.expires_at_ns).is_some_and(|expiry| *expiry <= now)
                || !bounded_score(&item.rank_ic)
                || [&item.icir, &item.net_return]
                    .into_iter()
                    .any(|v| super::lineage::exact_decimal(v).is_none())
                || !super::lineage::exact_nonnegative(&item.turnover)
                || opt(&item.gross_return)
                    .is_some_and(|v| super::lineage::exact_decimal(v).is_none())
                || opt(&item.max_pairwise_corr).is_some_and(|v| !bounded_score(v))
                || opt(&item.coverage_ratio).is_some_and(|v| {
                    Exact::research(v).is_none_or(|d| !(Exact::ZERO..=Exact::ONE).contains(&d))
                })
                || item.applicability_bounds.horizon_bars == 0
                || !super::lineage::valid_source_slug(&item.applicability_bounds.universe_id)
                || self.universe.as_ref().is_some_and(|requested| {
                    &item.applicability_bounds.universe_id != requested
                        && item.universes.as_ref().is_none_or(Vec::is_empty)
                })
                || !matches!(item.dataset_window.bar_frequency.as_str(), "1d" | "1m")
                || item.dataset_window.start.trim().is_empty()
                || item.dataset_window.end.trim().is_empty()
                || item.dataset_window.start > item.dataset_window.end
                || opt(&item.dataset_window.dataset_ref)
                    .is_some_and(|dref| !super::lineage::valid_object_ref(dref))
                || [
                    &item.applicability_bounds.min_liquidity_notional,
                    &item.applicability_bounds.max_capacity_notional,
                ]
                .into_iter()
                .filter_map(opt)
                .any(|v| !super::lineage::exact_nonnegative(v))
            {
                return false;
            }
            item.universes.as_ref().is_none_or(|universes| {
                let mut seen_univ = std::collections::BTreeSet::new();
                universes.len() <= 16
                    && universes.iter().all(|u| {
                        let mut seen_inst = std::collections::BTreeSet::new();
                        seen_univ.insert(u.id.as_str())
                            && super::lineage::valid_source_slug(&u.id)
                            && self
                                .universe
                                .as_ref()
                                .is_none_or(|expected| &u.id == expected)
                            && research_label(&u.label, 160)
                            && u.rows.len() <= 512
                            && series::section(u)
                            && u.rows.iter().all(|row| {
                                seen_inst.insert(row.instrument.as_str())
                                    && super::lineage::valid_public_instrument(&row.instrument)
                                    && row.rank > 0
                                    && opt(&row.value)
                                        .is_none_or(|v| super::lineage::exact_decimal(v).is_some())
                                    && opt(&row.percentile).is_none_or(|p| {
                                        super::lineage::exact_decimal(p).is_some_and(|d| {
                                            (Exact::ZERO..=Exact::HUNDRED).contains(&d)
                                        })
                                    })
                                    && [&row.return_5d_percent, &row.return_20d_percent]
                                        .into_iter()
                                        .filter_map(opt)
                                        .all(|r| super::lineage::exact_decimal(r).is_some())
                                    && opt(&row.traded_value)
                                        .is_none_or(|tv| super::lineage::exact_nonnegative(tv))
                            })
                    })
            })
        })
    }
}

pub(super) async fn screener(
    axum::extract::State(s): axum::extract::State<crate::AppState>,
    query: Result<
        axum::extract::Query<FactorScreenerQuery>,
        axum::extract::rejection::QueryRejection,
    >,
) -> axum::response::Response {
    use axum::{Json, http::StatusCode, response::IntoResponse};
    let invalid_query = || {
        crate::api_error(
            StatusCode::BAD_REQUEST,
            "invalid_factor_screener_query",
            "Invalid factor screener filter or pagination",
        )
    };
    let axum::extract::Query(q) = match query {
        Ok(q) => q,
        Err(_) => return invalid_query(),
    };
    if q.version
        .as_deref()
        .is_some_and(super::lineage::is_mutable_version_alias)
    {
        return crate::api_error(
            StatusCode::BAD_REQUEST,
            "mutable_version_forbidden",
            "Pinned factor version is required; mutable aliases such as 'latest' are forbidden",
        );
    }
    if !q.valid() {
        return invalid_query();
    }
    let req = &q;
    let page = match s
        .finance
        .read(|cfg| async move {
            finance_client::apis::research_index_api::factor_screener(
                &cfg,
                req.factor_id.as_deref(),
                req.version.as_deref(),
                req.review_state,
                req.universe.as_deref(),
                req.after.as_deref(),
                req.limit.map(u32::from),
            )
            .await
        })
        .await
    {
        Ok(p) => p,
        Err(fault) if fault.status == StatusCode::BAD_REQUEST => return invalid_query(),
        Err(fault) => return super::factor_failure(fault, false),
    };
    if !q.matches(&page) {
        return crate::finance::Fault::invalid_response().into_response();
    }
    Json(page).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screener_cursors_include_rank_and_optionally_kind() {
        for cursor in [
            "1@alpha/rev_5d@0.0.0-rc1",
            "1@alpha/rev_5d@v1.1234567890@factor_definition",
            "100@alpha/rev_5d@1@factor_panel",
        ] {
            assert!(valid_screener_cursor(cursor));
        }
        for bad in [
            "offset:1",
            "a@1",
            "0@a@1",
            "2@a@latest",
            "1@a@0.0.0",
            "1@a@1@bad",
            "1@a@1@factor_panel@extra",
            "3@a//b@1",
        ] {
            assert!(!valid_screener_cursor(bad));
        }
    }
}
