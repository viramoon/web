//! Shared bounded discovery and round-robin detail reads. Each consumer owns
//! its cursor and acknowledges progress only after handling the observations.
use super::{ListQuery, list_page};
use crate::finance::Finance;
use axum::http::StatusCode;
use finance_client::{apis::jobs_api, models::Job};
use futures_util::future::join_all;
use std::time::Duration;
use tokio::time::timeout;

// Matches finance's queued + running capacity. A list page can include terminal
// jobs even when all of our previously observed jobs are still pending.
pub(crate) const ACTIVE_JOBS: usize = 128;
const JOB_PAGE: u32 = 32;
const JOB_CHECKS: usize = 8;

pub(crate) enum Observation<T> {
    Found(T),
    Removed,
    Unavailable,
}

pub(crate) async fn read<T: From<Job>>(
    finance: &Finance,
    cursor: Option<i64>,
    active: impl Iterator<Item = i64>,
    budget: Duration,
) -> (Vec<Observation<T>>, Vec<T>) {
    let details = join_all(active.take(JOB_CHECKS).map(|id| async move {
        let observed = timeout(
            budget,
            finance.read(|cfg| async move { jobs_api::detail(&cfg, id).await }),
        )
        .await;
        match observed {
            Ok(Ok(job)) if job.id == id => Observation::Found(T::from(job)),
            Ok(Err(fault)) if fault.status == StatusCode::NOT_FOUND => Observation::Removed,
            _ => Observation::Unavailable,
        }
    }));
    let query = ListQuery {
        limit: Some(JOB_PAGE),
        cursor,
        include_summary: Some(false),
    };
    let page = list_page(query, true, |query, visibility| {
        finance.list_backtests(query.limit, query.cursor, visibility, false)
    });
    let (details, page) = tokio::join!(details, timeout(budget, page));
    let discovered = match page {
        Ok(Ok(page)) => page.items.into_iter().map(T::from).collect(),
        _ => Vec::new(),
    };
    (details, discovered)
}
