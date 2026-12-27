//! Aggregate Responses API receipts, before parsing event candidates. A cached
//! result never reaches this layer. No key, source, input or response is stored.
use crate::{
    config::CalendarProviderSettings,
    database::{Database, background_query},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use std::time::Duration;

struct Receipt {
    input: i64,
    cached: i64,
    output: i64,
    searches: i64,
    cost: i64,
}

fn receipt(config: &CalendarProviderSettings, body: &Value) -> Option<Receipt> {
    let usage = &body["usage"];
    let input = usage["input_tokens"].as_i64()?;
    let output = usage["output_tokens"].as_i64()?;
    let cached = match &usage["input_tokens_details"]["cached_tokens"] {
        Value::Null => 0,
        value => value.as_i64()?,
    };
    let searches = body["output"]
        .as_array()?
        .iter()
        .filter(|item| item["type"] == "web_search_call")
        .count() as i64;
    let cost = config.estimate(input, cached, output, searches)?;
    Some(Receipt {
        input,
        cached,
        output,
        searches,
        cost,
    })
}

// Record the attempt first. Cancellation, timeouts and missing receipts leave an
// identifiable gap even if the worker exits before receiving the response.
async fn begin(db: &Database) -> Result<NaiveDate, sqlx::Error> {
    let mut conn = db.connection().await?;
    sqlx::query_scalar(
        "WITH today AS (SELECT (statement_timestamp() AT TIME ZONE 'UTC')::date AS day),
              prune AS (DELETE FROM app.openai_daily_usage WHERE day < (SELECT day - 30 FROM today))
         INSERT INTO app.openai_daily_usage AS u (day, attempts)
         SELECT day, 1 FROM today
         ON CONFLICT (day) DO UPDATE SET attempts = u.attempts + 1
         RETURNING day",
    )
    .fetch_one(&mut *conn)
    .await
}

async fn settle(db: &Database, day: NaiveDate, result: Option<Receipt>) -> Result<(), sqlx::Error> {
    let mut conn = db.connection().await?;
    if let Some(row) = result {
        sqlx::query(
            "UPDATE app.openai_daily_usage SET
                measured = measured + 1, input_tokens = input_tokens + $2,
                cached_input_tokens = cached_input_tokens + $3, output_tokens = output_tokens + $4,
                search_calls = search_calls + $5, estimated_microusd = estimated_microusd + $6
             WHERE day = $1",
        )
        .bind(day)
        .bind(row.input)
        .bind(row.cached)
        .bind(row.output)
        .bind(row.searches)
        .bind(row.cost)
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query("UPDATE app.openai_daily_usage SET exhausted = exhausted + 1 WHERE day = $1")
            .bind(day)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

pub(super) async fn track<F: Future<Output = Result<Value, &'static str>>>(
    db: &Database,
    config: &CalendarProviderSettings,
    deadline: Option<DateTime<Utc>>,
    send: impl FnOnce() -> F,
) -> Result<Value, &'static str> {
    let day = background_query(begin(db))
        .await
        .and_then(|v| v)
        .map_err(|_| "ledger_unavailable")?;
    // The ledger may have waited for another worker. Never start a late search.
    let now = Utc::now();
    let late = deadline.is_some_and(|at| now >= at);
    if late || !config.valid_at(now) {
        // We know that no HTTP request was made. Remove just our increment
        // without affecting a concurrent request for the same UTC day.
        background_query(async {
            let mut conn = db.connection().await?;
            sqlx::query("UPDATE app.openai_daily_usage SET attempts = attempts - 1 WHERE day = $1")
                .bind(day)
                .execute(&mut *conn)
                .await
        })
        .await
        .and_then(|v| v)
        .map_err(|_| "ledger_unavailable")?;
        return Err(if late { "late" } else { "unknown_cost" });
    }
    let response = send().await;
    let measured = match &response {
        Ok(body) => match receipt(config, body) {
            Some(row) => Some(row),
            None => return response,
        },
        Err("credit_balance_exhausted") => None,
        Err(_) => return response,
    };
    if background_query(settle(db, day, measured))
        .await
        .and_then(|v| v)
        .is_err()
    {
        // Keep a successful candidate to prevent a second paid retrieval.
        tracing::warn!("OpenAI usage receipt unavailable");
    }
    response
}

/// Read the last 30 complete UTC days without loading an API key or making a request.
pub async fn daily_usage(url: &str) -> Result<Value, sqlx::Error> {
    let wait = Duration::from_secs(3);
    let db = Database::new(url, wait, wait)?;
    let result = background_query(async {
        let mut conn = db.connection().await?;
        sqlx::query_scalar::<_, Value>(
            "SELECT json_agg((to_jsonb(d) || jsonb_build_object('estimated_usd', estimated_usd::text))
                         ORDER BY day) FROM app.openai_usage_30d d",
        ).fetch_one(&mut *conn).await
    }).await?;
    db.close().await;
    result
}

#[cfg(test)]
mod tests;
