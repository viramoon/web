//! One authorised matrix slice. Only Finance opens the digest-bound tiles.
//! Offsets and cell indices are global, so an intersection must use the same
//! immutable factor on both axes. Missing cells carry no implied value.
use super::{evidence::Exact, lineage::valid_object_ref, *};
use crate::finance::Fault;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Slice {
    corr_matrix_ref: String,
    row_start: Option<u32>,
    column_start: Option<u32>,
    limit: Option<u16>,
}

impl Slice {
    fn reference(&self) -> Option<models::ResearchObjectRef> {
        let (name, digest) = self
            .corr_matrix_ref
            .strip_prefix("fertile://factor_corr_matrix/")?
            .split_once('#')?;
        let (id, version) = name.split_once('@')?;
        let reference = models::ResearchObjectRef {
            kind: "factor_corr_matrix".into(),
            id: id.into(),
            version: version.into(),
            digest: digest.into(),
        };
        ((1..=64).contains(&self.limit.unwrap_or(32)) && valid_object_ref(&reference))
            .then_some(reference)
    }

    fn matches(
        &self,
        page: &models::FactorCorrelations,
        reference: &models::ResearchObjectRef,
    ) -> bool {
        let row = self.row_start.unwrap_or_default();
        let column = self.column_start.unwrap_or_default();
        let size = u32::from(self.limit.unwrap_or(32));
        let n = page.factor_count;
        if page.corr_matrix_ref.as_ref() != reference
            || page.row_start != row
            || page.column_start != column
            || row >= n
            || column >= n
            || page.rows.len() != size.min(n - row) as usize
            || page.columns.len() != size.min(n - column) as usize
            || page.cells.len() > page.rows.len() * page.columns.len()
        {
            return false;
        }
        let mut axes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (start, refs) in [(row, &page.rows), (column, &page.columns)] {
            for (offset, r) in refs.iter().enumerate() {
                let index = start + offset as u32;
                if !matches!(r.kind.as_str(), "factor_definition" | "factor_panel")
                    || !valid_object_ref(r)
                    || axes.insert(index, r).is_some_and(|old| old != r)
                    || names
                        .insert((&r.kind, &r.id, &r.version), index)
                        .is_some_and(|old| old != index)
                {
                    return false;
                }
            }
        }
        let mut previous = None;
        page.cells.iter().all(|cell| {
            let key = (cell.row, cell.column);
            cell.row <= cell.column
                && (row..row + page.rows.len() as u32).contains(&cell.row)
                && (column..column + page.columns.len() as u32).contains(&cell.column)
                && previous.replace(key).is_none_or(|last| last < key)
                && Exact::research(&cell.correlation).is_some_and(|v| {
                    (Exact::MINUS_ONE..=Exact::ONE).contains(&v)
                        && (cell.row != cell.column || v == Exact::ONE)
                })
        })
    }
}

fn invalid() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_correlation_query",
        "Expected a pinned matrix and bounded offsets",
    )
}

pub(super) async fn read(
    State(state): State<AppState>,
    query: Result<Query<Slice>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = query else {
        return invalid();
    };
    let Some(reference) = q.reference() else {
        return invalid();
    };
    let req = &q;
    match state
        .finance
        .read(|cfg| async move {
            finance_client::apis::research_index_correlations_api::factor_correlations(
                &cfg,
                &req.corr_matrix_ref,
                req.row_start,
                req.column_start,
                req.limit.map(u32::from),
            )
            .await
        })
        .await
    {
        Ok(page) if q.matches(&page, &reference) => Json(page).into_response(),
        Ok(_) => Fault::invalid_response().into_response(),
        Err(fault) => match fault.status {
            StatusCode::BAD_REQUEST => invalid(),
            StatusCode::FORBIDDEN => api_error(
                fault.status,
                "factor_display_denied",
                "Matrix display is not authorised",
            ),
            StatusCode::NOT_FOUND => api_error(
                fault.status,
                "correlation_not_published",
                "Matrix version is unavailable",
            ),
            s if s.is_client_error() => Fault::invalid_response().into_response(),
            _ => fault.into_response(),
        },
    }
}
