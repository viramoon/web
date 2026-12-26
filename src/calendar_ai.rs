//! Pulls candidate calendar events through a replaceable provider. Browser reads use the cache.
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::types::Json as DbJson;
use std::time::Duration;
use tokio::sync::watch;
use utoipa::ToSchema;
use uuid::Uuid;

pub use crate::config::CalendarProviderSettings;
use crate::{
    AppState, api_error,
    config::CALENDAR_MONTHLY_LIMIT,
    database::{Database, background_query},
    market_event::MarketEvent,
};

mod evidence;
mod openai;
pub use evidence::run_evidence;

pub(crate) const PATH: &str = "/api/v1/market/calendar/external";
const MAXIMUM_FEED_AGE_HOURS: i64 = 12;
const POLL_EVERY: Duration = Duration::from_secs(60);

trait EventProvider {
    async fn pull(&self, now: DateTime<Utc>) -> Result<Vec<MarketEvent>, PullError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PullError;

#[derive(Serialize, ToSchema, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum CalendarFeedStatus {
    Disconnected,
    Empty,
    Ready,
    Stale,
}

#[derive(Serialize, ToSchema)]
struct ExternalCalendarPage {
    status: CalendarFeedStatus,
    events: Vec<MarketEvent>,
    fetched_at: Option<DateTime<Utc>>,
    budget_exhausted: bool,
}

struct SavedFeed {
    events: Vec<MarketEvent>,
    fetched_at: Option<DateTime<Utc>>,
    outcome: String,
}

impl SavedFeed {
    fn page(self, enabled: bool, now: DateTime<Utc>) -> ExternalCalendarPage {
        let status = if self.fetched_at.is_some() {
            if !enabled
                || matches!(self.outcome.as_str(), "failed" | "budget_exhausted")
                || self.fetched_at.is_some_and(|at| {
                    now.signed_duration_since(at).num_hours() >= MAXIMUM_FEED_AGE_HOURS
                })
            {
                CalendarFeedStatus::Stale
            } else {
                CalendarFeedStatus::Ready
            }
        } else if enabled {
            CalendarFeedStatus::Empty
        } else {
            CalendarFeedStatus::Disconnected
        };
        ExternalCalendarPage {
            status,
            events: self.events,
            fetched_at: self.fetched_at,
            budget_exhausted: self.outcome == "budget_exhausted",
        }
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(external_calendar))
}

#[utoipa::path(get, path="/api/v1/market/calendar/external",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status=200, body=ExternalCalendarPage), (status=401, body=crate::ErrorBody),
        (status=503, body=crate::ErrorBody)))]
pub(crate) async fn external_calendar(State(state): State<AppState>) -> Response {
    let enabled = state.config.calendar_provider.enabled();
    let feed = db_feed(&state.db).await;
    match feed {
        Ok(feed) => Json(feed.page(enabled, Utc::now())).into_response(),
        Err(_) if !enabled => Json(
            SavedFeed {
                events: Vec::new(),
                fetched_at: None,
                outcome: "never".into(),
            }
            .page(false, Utc::now()),
        )
        .into_response(),
        Err(_) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "calendar_cache_unavailable",
            "Calendar cache unavailable",
        ),
    }
}

async fn db_feed(db: &Database) -> Result<SavedFeed, sqlx::Error> {
    let mut connection = db.connection().await?;
    let row = sqlx::query_as::<_, (DbJson<Vec<MarketEvent>>, Option<DateTime<Utc>>, String)>(
        "SELECT events, fetched_at, outcome FROM app.market_calendar_external WHERE singleton",
    )
    .fetch_optional(&mut *connection)
    .await?;
    let (DbJson(events), fetched_at, outcome) =
        row.unwrap_or_else(|| (DbJson(Vec::new()), None, "never".into()));
    Ok(SavedFeed {
        events,
        fetched_at,
        outcome,
    })
}

fn month_window(now: DateTime<Utc>) -> (NaiveDate, DateTime<Utc>) {
    let month = now
        .date_naive()
        .with_day(1)
        .expect("every month has a first day");
    let next = month
        .checked_add_months(Months::new(1))
        .expect("current date is representable");
    (
        month,
        next.and_hms_opt(0, 0, 0).expect("midnight").and_utc(),
    )
}

/// Serialize calendar and evidence costs on the same UTC month row, even
/// on first use. Never release a reservation following an uncertain response.
async fn book(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    month: NaiveDate,
    ceiling: i64,
    limit: i64,
) -> Result<Option<i64>, sqlx::Error> {
    if !(1..=CALENDAR_MONTHLY_LIMIT).contains(&ceiling)
        || !(0..=CALENDAR_MONTHLY_LIMIT).contains(&limit)
        || ceiling > limit
    {
        return Ok(None);
    }
    sqlx::query_scalar(
        "INSERT INTO app.market_calendar_budget (month_start, reserved_microusd) VALUES ($1, $2)
         ON CONFLICT (month_start) DO UPDATE
         SET reserved_microusd = app.market_calendar_budget.reserved_microusd + EXCLUDED.reserved_microusd
         WHERE app.market_calendar_budget.reserved_microusd + EXCLUDED.reserved_microusd <= $3
         RETURNING reserved_microusd",
    )
    .bind(month).bind(ceiling).bind(limit).fetch_optional(&mut **transaction).await
}

async fn reserve(
    db: &Database,
    now: DateTime<Utc>,
    ceiling: i64,
    limit: i64,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut connection = db.transaction_connection().await?;
    let mut transaction = connection.begin().await?;
    sqlx::query(
        "INSERT INTO app.market_calendar_external (singleton) VALUES (TRUE) ON CONFLICT DO NOTHING",
    )
    .execute(&mut *transaction)
    .await?;
    let due: bool = sqlx::query_scalar(
        "SELECT next_pull_at <= $1 FROM app.market_calendar_external WHERE singleton FOR UPDATE",
    )
    .bind(now)
    .fetch_one(&mut *transaction)
    .await?;
    if !due {
        transaction.commit().await?;
        return Ok(None);
    }
    let (month, next_month) = month_window(now);
    let booked = book(&mut transaction, month, ceiling, limit).await?;
    let attempt = if booked.is_some() {
        let id = Uuid::new_v4();
        sqlx::query("UPDATE app.market_calendar_external SET next_pull_at = $1::timestamptz + interval '4 hours', attempt_id = $2 WHERE singleton")
            .bind(now).bind(id).execute(&mut *transaction).await?;
        Some(id)
    } else {
        sqlx::query("UPDATE app.market_calendar_external SET next_pull_at = $1, outcome = 'budget_exhausted' WHERE singleton")
            .bind(next_month).execute(&mut *transaction).await?;
        None
    };
    transaction.commit().await?;
    if let Some(reserved_microusd) = booked
        && limit - reserved_microusd <= CALENDAR_MONTHLY_LIMIT / 5
    {
        tracing::warn!(
            reserved_microusd,
            available_microusd = limit - reserved_microusd,
            "calendar and macro budget at eighty percent or above"
        );
    }
    Ok(attempt)
}

async fn finish(
    db: &Database,
    attempt: Uuid,
    fetched_at: DateTime<Utc>,
    result: Result<Vec<MarketEvent>, PullError>,
) -> Result<(), sqlx::Error> {
    let mut connection = db.connection().await?;
    match result {
        Ok(mut events) => {
            // Keep recent published candidates available on the historical chart axis.
            let prior = sqlx::query_scalar::<_, DbJson<Vec<MarketEvent>>>("SELECT events FROM app.market_calendar_external WHERE singleton")
                .fetch_one(&mut *connection).await?.0;
            let since = fetched_at - chrono::TimeDelta::days(7);
            events.extend(prior.into_iter().filter(|event| event.starts_at >= since && event.starts_at < fetched_at));
            events.sort_by(|left, right| left.starts_at.cmp(&right.starts_at).then_with(|| left.id.cmp(&right.id)));
            events.dedup_by(|left, right| left.id == right.id);
            sqlx::query("UPDATE app.market_calendar_external SET events = $2, fetched_at = $3, outcome = 'ready', attempt_id = NULL WHERE singleton AND attempt_id = $1")
                .bind(attempt).bind(DbJson(events)).bind(fetched_at).execute(&mut *connection).await?
        }
        Err(_) => sqlx::query("UPDATE app.market_calendar_external SET outcome = 'failed', attempt_id = NULL WHERE singleton AND attempt_id = $1")
            .bind(attempt).execute(&mut *connection).await?,
    };
    Ok(())
}

async fn refresh<P: EventProvider>(
    db: &Database,
    provider: &P,
    now: DateTime<Utc>,
    ceiling: i64,
    limit: i64,
) -> Result<(), sqlx::Error> {
    if let Some(attempt) = background_query(reserve(db, now, ceiling, limit)).await?? {
        let result = provider.pull(now).await;
        background_query(finish(db, attempt, now, result)).await??;
    }
    Ok(())
}

pub async fn run(
    db: Database,
    config: CalendarProviderSettings,
    mut shutdown: watch::Receiver<bool>,
) {
    if !config.enabled() {
        return;
    }
    let (Some(key_file), Some(model)) = (config.key_file.clone(), config.model.clone()) else {
        return;
    };
    let limit = CALENDAR_MONTHLY_LIMIT - config.other_reserved;
    let Ok(provider) = openai::OpenAi::new(key_file, model) else {
        return;
    };
    let mut timer = tokio::time::interval(POLL_EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while !*shutdown.borrow() {
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => break,
            _ = timer.tick() => {},
        }
        let now = Utc::now();
        let Some(ceiling) = config.ceiling(now) else {
            return;
        };
        // Do not debit a disconnected provider. The key is opened again
        // just before dispatch so key rotation still takes effect.
        if provider.key().await.is_err() {
            continue;
        }
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => break,
            result = refresh(&db, &provider, now, ceiling,limit) => if result.is_err() {
                tracing::warn!("external calendar storage unavailable");
            },
        }
    }
}

pub(crate) fn register_openapi(spec: &mut Value) {
    use crate::market_event::{
        MarketEventImpact, MarketEventKind, MarketEventScope, MarketEventSource, MarketEventStatus,
    };
    use utoipa::OpenApi as _;
    #[derive(utoipa::OpenApi)]
    #[openapi(
        paths(external_calendar),
        components(schemas(
            ExternalCalendarPage,
            CalendarFeedStatus,
            MarketEvent,
            MarketEventImpact,
            MarketEventKind,
            MarketEventScope,
            MarketEventSource,
            MarketEventStatus
        ))
    )]
    struct CalendarApi;
    let api = serde_json::to_value(CalendarApi::openapi()).expect("calendar OpenAPI serializes");
    spec["paths"][PATH] = api["paths"][PATH].clone();
    spec["components"]["schemas"]
        .as_object_mut()
        .expect("OpenAPI schemas")
        .extend(
            api["components"]["schemas"]
                .as_object()
                .expect("calendar schemas")
                .clone(),
        );
}

const COVERAGE_DAYS: Days = Days::new(75);

#[cfg(test)]
mod tests;
