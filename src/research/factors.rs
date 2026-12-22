//! Check the published view. Finance owns the underlying reports and approvals.
//! A report reference is not permission to fetch a study or advance its state.
use super::models;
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
    if !permitted(&item.access)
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
            state == item.state && !factor.data_version.trim().is_empty()
        }
        models::FactorDetails::FactorDetailsOneOf1(_) => item.state == ResearchOnly,
    }
}

pub(super) fn valid_report(report: &models::FactorEvaluationItem) -> bool {
    permitted(&report.access) && report.peer_factors.iter().all(|p| permitted(&p.access))
}
