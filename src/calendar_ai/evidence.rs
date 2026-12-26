//! Private one-shot macro candidate collection. Nothing here publishes a verified event.
use super::{book, month_window, openai};
use crate::{
    config::{CALENDAR_MONTHLY_LIMIT, CalendarProviderSettings, OUTPUT_LIMIT, TOOL_LIMIT},
    database::{Database, background_query},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

mod candidates;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Job {
    event_id: String,
    window: String,
    task: String,
    series: String,
    period: String,
    unit: String,
    scheduled_at: DateTime<Utc>,
    allowed_domains: Vec<String>,
}

fn digest(value: &impl Serialize) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).expect("bounded JSON data"))
    )
}

impl Job {
    fn validate(&self) -> Result<()> {
        let field =
            |s: &str| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control);
        if !matches!(
            self.window.as_str(),
            "pre_release" | "pre_market" | "after_close" | "follow_up" | "weekly"
        ) || !matches!(self.task.as_str(), "expectation" | "review" | "summary")
            || [&self.event_id, &self.series, &self.period, &self.unit]
                .iter()
                .any(|s| !field(s))
            || !(1..=16).contains(&self.allowed_domains.len())
            || self
                .allowed_domains
                .iter()
                .any(|host| !candidates::approved_domain(host))
        {
            return Err("invalid_job");
        }
        Ok(())
    }

    fn key(&self, now: DateTime<Utc>) -> String {
        // A rescheduled release creates a new capture window. An intraday
        // retry uses the same slot, including across UTC midnight in New York.
        let day = (self.window != "pre_release").then(|| {
            let date = now
                .with_timezone(&chrono_tz::America::New_York)
                .date_naive();
            if self.window == "weekly" {
                date.week(chrono::Weekday::Mon).first_day()
            } else {
                date
            }
        });
        digest(&(
            &self.event_id,
            &self.series,
            &self.period,
            &self.window,
            &self.task,
            self.scheduled_at,
            day,
        ))
    }
}

enum Claim {
    Dispatch(Uuid),
    Cached(Value),
    Skip(&'static str),
}

async fn claim(
    db: &Database,
    job: &Job,
    key: &str,
    now: DateTime<Utc>,
    ceiling: i64,
    limit: i64,
) -> std::result::Result<Claim, sqlx::Error> {
    let request = digest(job);
    let mut conn = db.transaction_connection().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "INSERT INTO app.macro_evidence(snapshot_id,request_sha256,retry_after)
                 VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(key)
    .bind(&request)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let (original, existing, busy) = sqlx::query_as::<_, (String, Option<Json<Value>>, bool)>(
        "SELECT request_sha256,candidates,retry_after > $2 FROM app.macro_evidence WHERE snapshot_id=$1 FOR UPDATE",
    )
    .bind(key)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    let outcome = if original != request {
        Claim::Skip("binding_conflict")
    } else if let Some(Json(saved)) = existing {
        Claim::Cached(saved)
    } else if busy {
        Claim::Skip("busy")
    } else if (job.window == "pre_release" || job.task == "expectation") && now >= job.scheduled_at
    {
        Claim::Skip("late")
    } else {
        let low = job.task == "summary";
        let cap = if low {
            (limit - CALENDAR_MONTHLY_LIMIT / 5).max(0)
        } else {
            limit
        };
        if book(&mut tx, month_window(now).0, ceiling, cap)
            .await?
            .is_some()
        {
            let id = Uuid::new_v4();
            sqlx::query(
                "UPDATE app.macro_evidence SET attempt_id=$2, attempts=attempts+1,
                         retry_after=$3::timestamptz + interval '2 minutes' WHERE snapshot_id=$1",
            )
            .bind(key)
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            Claim::Dispatch(id)
        } else if low {
            // Distinguish an exhausted budget from a deliberate priority hold,
            // including the amount reserved for other users of the project.
            let used: i64 = sqlx::query_scalar(
                "SELECT reserved_microusd FROM app.market_calendar_budget WHERE month_start=$1",
            )
            .bind(month_window(now).0)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or_default();
            if ceiling > limit - used {
                Claim::Skip("budget_exhausted")
            } else {
                Claim::Skip("deferred")
            }
        } else {
            Claim::Skip("budget_exhausted")
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

async fn finish(
    db: &Database,
    key: &str,
    id: Uuid,
    now: DateTime<Utc>,
    payload: Option<&Value>,
) -> std::result::Result<bool, sqlx::Error> {
    let mut connection = db.connection().await?;
    let updated = sqlx::query(
        "UPDATE app.macro_evidence SET candidates=$3,attempt_id=NULL,
                retry_after=$4::timestamptz + interval '1 minute'
                WHERE snapshot_id=$1 AND attempt_id=$2 AND candidates IS NULL",
    )
    .bind(key)
    .bind(id)
    .bind(payload.map(Json))
    .bind(now)
    .execute(&mut *connection)
    .await?;
    Ok(updated.rows_affected() == 1)
}

struct Outcome {
    status: &'static str,
    package: Option<Value>,
    reason: Option<&'static str>,
}

impl Outcome {
    fn saved(package: Value) -> Self {
        let missing = package["candidates"].as_array().is_none_or(|rows| {
            rows.is_empty()
                || (package["job"]["task"] == "expectation"
                    && rows.iter().all(|row| row["value"].is_null()))
        });
        Self {
            status: if missing { "missing" } else { "ready" },
            package: Some(package),
            reason: None,
        }
    }

    fn skip(status: &'static str) -> Self {
        Self {
            status,
            package: None,
            reason: None,
        }
    }
}

async fn collect<F: Future<Output = Result<Value>>>(
    db: &Database,
    job: &Job,
    clock: impl Fn() -> DateTime<Utc>,
    ceiling: i64,
    limit: i64,
    send: impl FnOnce() -> F,
) -> Result<Outcome> {
    job.validate()?;
    let now = clock();
    let key = job.key(now);
    let booking = background_query(claim(db, job, &key, now, ceiling, limit))
        .await
        .and_then(|v| v)
        .map_err(|_| "ledger_unavailable")?;
    let attempt = match booking {
        Claim::Cached(package) => return Ok(Outcome::saved(package)),
        Claim::Skip(status) => return Ok(Outcome::skip(status)),
        Claim::Dispatch(id) => id,
    };
    // A timed-out, rate-limited or unaccounted attempt remains fully charged.
    let dispatch = clock();
    let response = if month_window(dispatch).0 != month_window(now).0 {
        Err("month_changed")
    } else if (job.window == "pre_release" || job.task == "expectation")
        && dispatch >= job.scheduled_at
    {
        Err("late")
    } else {
        send().await
    };
    let captured = clock();
    let package = response.and_then(|body| candidates::package(job, &key, captured, &body));
    let committed = background_query(finish(db, &key, attempt, captured, package.as_ref().ok()))
        .await
        .and_then(|v| v)
        .map_err(|_| "ledger_unavailable")?;
    if !committed {
        return Err("attempt_superseded");
    }
    Ok(match package {
        Ok(data) => Outcome::saved(data),
        Err(reason) => Outcome {
            status: if reason == "late" { "late" } else { "failed" },
            reason: Some(reason),
            package: None,
        },
    })
}

pub(super) fn private_file(path: &Path) -> Result<Zeroizing<String>> {
    if !path.is_absolute() {
        return Err("private_input");
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "private_input")?;
    let metadata = file.metadata().map_err(|_| "private_input")?;
    if !metadata.is_file()
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
    {
        return Err("private_input");
    }
    let mut body = Zeroizing::new(String::new());
    file.take(65537)
        .read_to_string(&mut body)
        .map_err(|_| "private_input")?;
    if body.len() > 65536 {
        return Err("private_input");
    }
    Ok(body)
}

fn private_config(path: Option<&Path>) -> Result<(CalendarProviderSettings, Zeroizing<String>)> {
    let raw = path.map(private_file).transpose()?;
    let mut settings = BTreeMap::new();
    if let Some(text) = &raw {
        for line in text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let (key, value) = line.split_once('=').ok_or("invalid_private_config")?;
            if settings.insert(key, value).is_some() {
                return Err("invalid_private_config");
            }
        }
    }
    let get = |name: &str| {
        if raw.is_some() {
            settings.get(name).map(|v| v.to_string())
        } else {
            std::env::var(name).ok()
        }
    };
    let config = CalendarProviderSettings::load(&get);
    if !config.evidence_enabled {
        return Err("disabled");
    }
    let url = Zeroizing::new(
        get("DATABASE_URL")
            .filter(|s| !s.is_empty())
            .ok_or("ledger_unavailable")?,
    );
    Ok((config, url))
}

fn output_directory(path: &Path) -> Result<PathBuf> {
    let dir = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or("private_output")?;
    let meta = fs::symlink_metadata(dir).map_err(|_| "private_output")?;
    if !meta.is_dir()
        || meta.mode() & 0o777 != 0o700
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return Err("private_output");
    }
    Ok(dir.to_owned())
}

fn publish(path: &Path, package: &Value) -> Result<()> {
    let dir = output_directory(path)?;
    if path.try_exists().map_err(|_| "private_output")? {
        let existing: Value =
            serde_json::from_str(&private_file(path)?).map_err(|_| "output_conflict")?;
        return if &existing == package {
            Ok(())
        } else {
            Err("output_conflict")
        };
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|_| "private_output")?;
    serde_json::to_writer(&mut tmp, package).map_err(|_| "private_output")?;
    tmp.flush()
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "private_output")?;
    tmp.persist_noclobber(path).map_err(|_| "private_output")?;
    fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|_| "private_output")
}

async fn report(
    db: &Database,
    now: DateTime<Utc>,
    limit: i64,
    outcome: &Outcome,
) -> std::result::Result<Value, sqlx::Error> {
    let mut conn = db.connection().await?;
    let reserved: i64 = sqlx::query_scalar(
        "SELECT reserved_microusd FROM app.market_calendar_budget WHERE month_start=$1",
    )
    .bind(month_window(now).0)
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or_default();
    Ok(json!({"status":outcome.status,"reason":outcome.reason,
        "reserved_microusd":reserved,"available_microusd":(limit-reserved).max(0),
        "warning":limit-reserved<=CALENDAR_MONTHLY_LIMIT/5,
        "usage":outcome.package.as_ref().and_then(|p|p.get("usage"))}))
}

/// One local job. No HTTP route or calendar daemon is involved.
pub async fn run_evidence(job_path: &Path, output: &Path, env_file: Option<&Path>) -> Result<()> {
    let (config, url) = private_config(env_file)?;
    let job: Job = serde_json::from_str(&private_file(job_path)?).map_err(|_| "invalid_job")?;
    job.validate()?;
    output_directory(output)?;
    let now = Utc::now();
    let ceiling = config.ceiling(now).ok_or("unknown_cost")?;
    let limit = CALENDAR_MONTHLY_LIMIT - config.other_reserved;
    let key_path = config.key_file.ok_or("key_unavailable")?;
    let provider = openai::OpenAi::new(key_path, config.model.ok_or("unknown_cost")?)
        .map_err(|_| "provider_unavailable")?;
    let key = provider.key().await.map_err(|_| "key_unavailable")?;
    let request = candidates::query(&job, provider.model());
    let db = Database::new(&url, Duration::from_secs(3), Duration::from_secs(3))
        .map_err(|_| "ledger_unavailable")?;
    let outcome = collect(&db, &job, Utc::now, ceiling, limit, || {
        provider.send(&key, &request)
    })
    .await?;
    if let Some(package) = &outcome.package {
        publish(output, package)?;
    }
    let summary = background_query(report(&db, now, limit, &outcome))
        .await
        .and_then(|v| v)
        .map_err(|_| "ledger_unavailable")?;
    db.close().await;
    println!("{summary}");
    Ok(())
}
