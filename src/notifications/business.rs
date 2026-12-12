//! Produce business alerts from authorized, read-only finance observations.
mod market;
mod options;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use chrono::{DateTime, Utc};
use finance_client::{
    apis::jobs_api,
    models::{Job, JobStatus},
};
use tokio::{
    sync::watch,
    time::{MissedTickBehavior, interval},
};
use uuid::Uuid;

use super::{
    model::{AlertSignal, Condition, Phase},
    store::record_business_signal,
};
pub use crate::config::BusinessAlertConfig;
use crate::{AppState, config::business_alerts::subject};

const POLL_INTERVAL: Duration = Duration::from_secs(15);
type Rules = HashMap<Condition, Vec<Uuid>>;

pub async fn monitor(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let config = &state.config.business_alerts;
    let mut tick = interval(POLL_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut jobs = Jobs::default();
    let mut bars = market::Bars::default();
    let mut exposure = options::Exposure::default();
    loop {
        tokio::select! {
            biased;
            () = async { let _ = shutdown.wait_for(|stopping| *stopping).await; } => return,
            _ = tick.tick() => {
                let mut connection = match state.db.connection().await {
                    Ok(connection) => connection,
                    Err(_) => continue,
                };
                let rules = sqlx::query_as::<_, (Condition, Uuid)>(
                    "SELECT condition, id FROM app.notification_rules WHERE enabled ORDER BY id",
                ).fetch_all(&mut *connection).await;
                drop(connection);
                let Ok(rules) = rules else { continue; };
                let mut by_condition = Rules::new();
                for (condition, id) in rules {
                    by_condition.entry(condition).or_default().push(id);
                }
                let now = Utc::now();
                tokio::join!(
                    jobs.poll(&state, &by_condition, config.backtests_created_after, now),
                    bars.poll(&state, &by_condition, &config.market, now),
                    options::poll_premiums(&state, &by_condition, &config.premiums, now),
                    exposure.poll(&state, &by_condition, &config.exposure, now),
                );
            }
        }
    }
}

async fn emit(state: &AppState, rules: &Rules, signal: AlertSignal) -> bool {
    let Some(ids) = rules.get(&signal.condition) else {
        return true;
    };
    for &id in ids {
        if record_business_signal(&state.db, id, signal).await.is_err() {
            tracing::warn!("business alert persistence failed");
            return false;
        }
    }
    true
}

fn timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn signal(
    condition: Condition,
    incident_key: Uuid,
    now: DateTime<Utc>,
    active: bool,
) -> AlertSignal {
    AlertSignal {
        condition,
        incident_key,
        window_start: now,
        observed_at: now,
        phase: if active {
            Phase::Triggered
        } else {
            Phase::Recovered
        },
    }
}

fn permitted(policy: &finance_client::models::ProductPolicy, source: &str, product: &str) -> bool {
    policy.source == source
        && policy.product == product
        && policy.derive_non_display
        && policy.display_live
        && !policy.license.is_empty()
}

#[derive(Default)]
struct Jobs {
    cursor: Option<i64>,
    active: VecDeque<i64>,
}

impl Jobs {
    async fn poll(
        &mut self,
        state: &AppState,
        rules: &Rules,
        cutoff: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) {
        let Some(cutoff) = cutoff else {
            return;
        };
        if !rules.contains_key(&Condition::BacktestCompleted) {
            return;
        }
        for _ in 0..self.active.len().min(8) {
            let Some(id) = self.active.pop_front() else {
                break;
            };
            let job = state
                .finance
                .read(|cfg| async move { jobs_api::detail(&cfg, id).await })
                .await;
            match job {
                Ok(job) if job.id == id => {
                    if !matches!(
                        check_job(state, rules, &job, cutoff, now).await,
                        JobCheck::Done
                    ) {
                        self.active.push_back(id);
                    }
                }
                Err(error) if error.status == axum::http::StatusCode::NOT_FOUND => {}
                _ => self.active.push_back(id),
            }
        }
        let limit = (128 - self.active.len()).min(32) as u32;
        if limit == 0 {
            return;
        }
        let cursor = self.cursor;
        let Ok(page) = state
            .finance
            .list_backtests(Some(limit), cursor, None, false)
            .await
        else {
            return;
        };
        let mut prior = cursor.unwrap_or(0);
        if page.items.len() > limit as usize
            || page.items.iter().any(|job| {
                let invalid = job.id <= prior;
                prior = job.id;
                invalid
            })
        {
            return;
        }

        for job in page.items {
            match check_job(state, rules, &job, cutoff, now).await {
                JobCheck::Follow => self.active.push_back(job.id),
                JobCheck::Done => {}
                JobCheck::Retry => return,
            }
            self.cursor = Some(job.id);
        }
    }
}

enum JobCheck {
    Follow,
    Done,
    Retry,
}

async fn check_job(
    state: &AppState,
    rules: &Rules,
    job: &Job,
    cutoff: DateTime<Utc>,
    now: DateTime<Utc>,
) -> JobCheck {
    let Some(created) = timestamp(&job.created_at) else {
        return JobCheck::Retry;
    };
    if created < cutoff {
        return JobCheck::Done;
    }
    match job.status {
        JobStatus::Queued | JobStatus::Running => return JobCheck::Follow,
        // Finance can return a newly completed job created after this poll started.
        JobStatus::Succeeded if created > now => return JobCheck::Follow,
        JobStatus::Failed | JobStatus::TimedOut => return JobCheck::Done,
        JobStatus::Succeeded => {}
    }
    let key = subject(&["backtest", &job.id.to_string()]);
    let mut completion = signal(Condition::BacktestCompleted, key, now, true);
    completion.window_start = created;
    if emit(state, rules, completion).await {
        JobCheck::Done
    } else {
        JobCheck::Retry
    }
}
