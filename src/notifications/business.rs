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
use finance_client::models::{Job, JobStatus};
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
use crate::{
    AppState,
    backtests::poll::{self, ACTIVE_JOBS, Observation},
    config::business_alerts::subject,
    database::background_query,
};

const POLL_INTERVAL: Duration = Duration::from_secs(15);
type Rules = HashMap<Condition, Vec<Uuid>>;

pub async fn monitor(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let config = &state.config.business_alerts;
    let mut tick = interval(POLL_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut jobs = Jobs::default();
    let mut bars = market::Bars::default();
    let mut exposure = options::Exposure::default();
    let mut premiums = options::Premiums::default();
    loop {
        tokio::select! {
            biased;
            () = async { let _ = shutdown.wait_for(|stopping| *stopping).await; } => return,
            _ = async {
                tick.tick().await;
                let rules = background_query(async {
                    let mut connection = state.db.connection().await?;
                    sqlx::query_as::<_, (Condition, Uuid)>(
                        "SELECT condition, id FROM app.notification_rules WHERE enabled ORDER BY id",
                    ).fetch_all(&mut *connection).await
                }).await;
                let Ok(Ok(rules)) = rules else { return; };
                let mut by_condition = Rules::new();
                for (condition, id) in rules {
                    by_condition.entry(condition).or_default().push(id);
                }
                let now = Utc::now();
                tokio::join!(
                    jobs.poll(&state, &by_condition, config.backtests_created_after, now),
                    bars.poll(&state, &by_condition, &config.market, now),
                    premiums.poll(&state, &by_condition, &config.premiums, now),
                    exposure.poll(&state, &by_condition, &config.exposure, now),
                );
            } => {}
        }
    }
}

async fn emit(state: &AppState, rules: &Rules, signal: AlertSignal) -> bool {
    let Some(ids) = rules.get(&signal.condition) else {
        return true;
    };
    for &id in ids {
        let result = background_query(record_business_signal(&state.db, id, signal)).await;
        if !matches!(result, Ok(Ok(()))) {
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
        let (details, discovered) = poll::read::<Job>(
            &state.finance,
            self.cursor,
            self.active.iter().copied(),
            Duration::from_millis(state.config.server.request_timeout_ms),
        )
        .await;
        for detail in details {
            let id = self.active.pop_front().expect("checked an active job");
            let keep = match detail {
                Observation::Found(job) => !matches!(
                    check_job(state, rules, &job, cutoff, now).await,
                    JobCheck::Done
                ),
                Observation::Removed => false,
                Observation::Unavailable => true,
            };
            if keep {
                self.active.push_back(id);
            }
        }

        for job in discovered {
            match check_job(state, rules, &job, cutoff, now).await {
                JobCheck::Follow if self.active.len() == ACTIVE_JOBS => break,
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
