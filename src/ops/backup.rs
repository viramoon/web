use super::{OpsConfig, read_snapshot};
use crate::{AppState, ErrorBody};
use axum::{Json, extract::State};
use chrono::{DateTime, NaiveDateTime, TimeDelta, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

// The producer state keeps one copied-record digest per point of the verified
// disaster chain and the hourly ancestry of the active target. Leave room for
// a long hourly chain; the restore receipt stays small.
const REMOTE_STATUS_MAX_BYTES: u64 = 256 * 1024;
const RESTORE_RECEIPT_MAX_BYTES: u64 = 16 * 1024;
const POINT_FORMAT: &str = "%Y%m%dT%H%M%S%.6fZ";
const RECOVERY_POINT_OBJECTIVE: TimeDelta = TimeDelta::hours(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BackupState {
    Disabled,
    Unavailable,
    NoVerifiedPoint,
    Healthy,
    Degraded,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BackupStatus {
    state: BackupState,
    /// Modification time of the last valid T2b state file observation.
    observed_at: Option<DateTime<Utc>>,
    last_recoverable_point: Option<String>,
    last_recoverable_at: Option<DateTime<Utc>>,
    last_full_at: Option<DateTime<Utc>>,
    last_hourly_at: Option<DateTime<Utc>>,
    age_seconds: Option<i64>,
    /// Whether an enabled backup has an unavailable, degraded or overdue recovery point.
    alert: bool,
    /// The latest T2b producer observation reported an error or invalid recovery chain.
    degraded: bool,
    last_isolated_restore: Option<IsolatedRestore>,
    /// Active-target coverage summary from the producer state. Null without a valid observation.
    coverage: Option<BackupCoverage>,
    /// Latest disaster-recovery point whose publication records were verified on an
    /// independent copy by the producer. Null when not configured, absent or inconsistent.
    disaster_recovery: Option<DisasterRecovery>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CoverageStatus {
    /// The state binds a full point (and hourly ancestry) to the active backup target.
    Observed,
    /// An older producer recorded points without binding them to a target or hourly ancestry.
    Legacy,
    /// No coverage for the active target has been recorded.
    Missing,
}

/// Coverage summary. Producer identities, profiles and journal paths are never returned.
#[derive(Serialize, ToSchema)]
pub(crate) struct BackupCoverage {
    status: CoverageStatus,
    current_recoverable_point: Option<String>,
    current_recoverable_at: Option<DateTime<Utc>>,
    current_full_at: Option<DateTime<Utc>>,
    current_hourly_at: Option<DateTime<Utc>>,
    /// Number of hourly points between the full point and `current_hourly_at`, inclusive of the latter.
    hourly_chain_length: u32,
    age_seconds: Option<i64>,
    /// Coverage is not observed, older than one hour, in the future, or the producer is degraded.
    alert: bool,
}

/// Disaster-recovery point summary. Copy, target and profile identities are never returned.
#[derive(Serialize, ToSchema)]
pub(crate) struct DisasterRecovery {
    point: String,
    recoverable_at: DateTime<Utc>,
    verified_at: DateTime<Utc>,
    age_seconds: i64,
    /// Number of copied publication records verified for the recovery chain.
    chain_records: u32,
    /// The point is older than one hour or the producer is degraded.
    alert: bool,
}

/// Stable fields from backup status for operational change notifications.
#[derive(Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct BackupUpdate {
    state: BackupState,
    observed_at: Option<DateTime<Utc>>,
    last_recoverable_at: Option<DateTime<Utc>>,
    last_full_at: Option<DateTime<Utc>>,
    last_hourly_at: Option<DateTime<Utc>>,
    last_isolated_restore_at: Option<DateTime<Utc>>,
    alert: bool,
    degraded: bool,
}

impl From<BackupStatus> for BackupUpdate {
    fn from(status: BackupStatus) -> Self {
        Self {
            state: status.state,
            observed_at: status.observed_at,
            last_recoverable_at: status.last_recoverable_at,
            last_full_at: status.last_full_at,
            last_hourly_at: status.last_hourly_at,
            last_isolated_restore_at: status
                .last_isolated_restore
                .map(|restore| restore.restored_at),
            alert: status.alert,
            degraded: status.degraded,
        }
    }
}

#[derive(Serialize, ToSchema)]
struct IsolatedRestore {
    point: String,
    recoverable_at: DateTime<Utc>,
    restored_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct RemoteStatusFile {
    remote_id: String,
    last_point: Option<PointId>,
    full: Option<PointId>,
    hourly: Option<PointId>,
    #[serde(default)]
    degraded: bool,
    // Newer producer fields stay untyped so a malformed optional section only
    // hides its own summary instead of the whole recovery status.
    #[serde(default)]
    profile: Option<Value>,
    #[serde(default)]
    coverage: Option<Value>,
    #[serde(default)]
    disaster: Option<Value>,
}

#[derive(Deserialize)]
struct RestoreFile {
    remote_id: String,
    point: PointReference,
    restored_at: PointId,
}

#[derive(Deserialize)]
struct PointReference {
    id: PointId,
    sha256: String,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
struct PointId {
    time: DateTime<Utc>,
    id: String,
}

impl TryFrom<String> for PointId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        let time = NaiveDateTime::parse_from_str(&id, POINT_FORMAT)
            .ok()
            .filter(|time| time.nanosecond() < 1_000_000_000)
            .filter(|time| time.format(POINT_FORMAT).to_string() == id)
            .ok_or("invalid recovery point timestamp")?
            .and_utc();
        Ok(Self { time, id })
    }
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn digest_value(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|value| digest(value))
}

fn point_value(value: Option<&Value>) -> Result<Option<PointId>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) => PointId::try_from(id.clone()).map(Some).map_err(|_| ()),
        Some(_) => Err(()),
    }
}

/// Key of a point in the producer's publication journal.
fn point_key(point: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"fertile-age-point-v1\0");
    hasher.update(point.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn overdue(age: Option<TimeDelta>) -> bool {
    age.is_none_or(|age| age < TimeDelta::zero() || age > RECOVERY_POINT_OBJECTIVE)
}

struct ActiveCoverage {
    instance_id: String,
    full: Option<PointId>,
    hourly: Option<PointId>,
    hourly_parents: Option<usize>,
}

/// Mirror the producer's structural checks. Journal files and the active target
/// are local to the producer, so the gateway reports an observation, not a verification.
fn active_coverage(native: &RemoteStatusFile) -> Option<ActiveCoverage> {
    digest_value(native.profile.as_ref())?;
    let coverage = native.coverage.as_ref()?.as_object()?;
    let instance_id = digest_value(coverage.get("instance_id"))?.to_owned();
    let full = point_value(coverage.get("full")).ok()?;
    let hourly = point_value(coverage.get("hourly")).ok()?;
    let hourly_parents = match coverage.get("hourly_parents") {
        None => None,
        Some(Value::Array(parents)) if !parents.is_empty() => {
            let mut child = hourly.as_ref()?;
            let parents = parents
                .iter()
                .map(|parent| point_value(Some(parent)).ok().flatten())
                .collect::<Option<Vec<_>>>()?;
            for parent in parents.iter().rev() {
                if parent >= child {
                    return None;
                }
                child = parent;
            }
            Some(parents.len())
        }
        Some(_) => return None,
    };
    Some(ActiveCoverage {
        instance_id,
        full,
        hourly,
        hourly_parents,
    })
}

fn coverage_summary(
    native: &RemoteStatusFile,
    active: Option<&ActiveCoverage>,
    now: DateTime<Utc>,
) -> BackupCoverage {
    let status = match active {
        _ if native.profile.is_none() && native.last_point.is_some() => CoverageStatus::Legacy,
        Some(active) if active.hourly.is_some() && active.hourly_parents.is_none() => {
            CoverageStatus::Legacy
        }
        Some(active) if active.full.is_some() => CoverageStatus::Observed,
        _ => CoverageStatus::Missing,
    };
    let current = active.filter(|_| status == CoverageStatus::Observed);
    let latest = current.and_then(|active| active.full.as_ref().max(active.hourly.as_ref()));
    let age = latest.map(|point| now - point.time);
    BackupCoverage {
        status,
        current_recoverable_point: latest.map(|point| point.id.clone()),
        current_recoverable_at: latest.map(|point| point.time),
        current_full_at: current.and_then(|active| active.full.as_ref().map(|point| point.time)),
        current_hourly_at: current
            .and_then(|active| active.hourly.as_ref().map(|point| point.time)),
        hourly_chain_length: current
            .filter(|active| active.hourly.is_some())
            .map_or(0, |active| {
                u32::try_from(active.hourly_parents.unwrap_or(0) + 1).unwrap_or(u32::MAX)
            }),
        age_seconds: age.map(|age| age.num_seconds()),
        alert: overdue(age) || native.degraded,
    }
}

fn disaster_summary(
    native: &RemoteStatusFile,
    active: Option<&ActiveCoverage>,
    now: DateTime<Utc>,
) -> Option<DisasterRecovery> {
    let observation = native.disaster.as_ref()?.as_object()?;
    let profile = digest_value(native.profile.as_ref())?;
    let point = point_value(observation.get("point")).ok()??;
    let verified_at = point_value(observation.get("verified_at")).ok()??;
    let records = observation.get("records")?.as_object()?;
    let consistent = digest_value(observation.get("copy_id")).is_some()
        && digest_value(observation.get("scope")) == Some(profile)
        && digest_value(observation.get("instance_id"))
            == active.map(|active| active.instance_id.as_str())
        && point.time <= verified_at.time
        && verified_at.time <= now
        && records.contains_key(&point_key(&point.id))
        && records
            .iter()
            .all(|(key, expected)| digest(key) && digest_value(Some(expected)).is_some());
    if !consistent {
        return None;
    }
    let age = now - point.time;
    Some(DisasterRecovery {
        recoverable_at: point.time,
        point: point.id,
        verified_at: verified_at.time,
        age_seconds: age.num_seconds(),
        chain_records: u32::try_from(records.len()).unwrap_or(u32::MAX),
        alert: overdue(Some(age)) || native.degraded,
    })
}

impl BackupStatus {
    fn without_observation(state: BackupState) -> Self {
        Self {
            alert: state != BackupState::Disabled,
            state,
            observed_at: None,
            last_recoverable_point: None,
            last_recoverable_at: None,
            last_full_at: None,
            last_hourly_at: None,
            age_seconds: None,
            degraded: false,
            last_isolated_restore: None,
            coverage: None,
            disaster_recovery: None,
        }
    }

    pub(super) fn read(config: &OpsConfig, now: DateTime<Utc>) -> Self {
        let Some(path) = config.backup_status_file.as_deref() else {
            return Self::without_observation(BackupState::Disabled);
        };
        let Some((native, observed_at)) =
            read_snapshot::<RemoteStatusFile>(path, REMOTE_STATUS_MAX_BYTES)
        else {
            return Self::without_observation(BackupState::Unavailable);
        };
        if !digest(&native.remote_id)
            || native.last_point.as_ref() != native.full.as_ref().max(native.hourly.as_ref())
        {
            return Self::without_observation(BackupState::Unavailable);
        }

        let last_isolated_restore = config
            .backup_restore_file
            .as_deref()
            .and_then(|path| read_snapshot::<RestoreFile>(path, RESTORE_RECEIPT_MAX_BYTES))
            .map(|(receipt, _)| receipt)
            .filter(|receipt| {
                receipt.remote_id == native.remote_id
                    && digest(&receipt.point.sha256)
                    && receipt.point.id.time <= receipt.restored_at.time
                    && receipt.restored_at.time <= now
            })
            .map(|receipt| IsolatedRestore {
                point: receipt.point.id.id,
                recoverable_at: receipt.point.id.time,
                restored_at: receipt.restored_at.time,
            });
        let active = active_coverage(&native);
        let coverage = coverage_summary(&native, active.as_ref(), now);
        let disaster_recovery = disaster_summary(&native, active.as_ref(), now);
        let last_recoverable_at = native.last_point.as_ref().map(|point| point.time);
        let age = last_recoverable_at.map(|time| now - time);
        let alert = native.degraded || overdue(age);
        let state = match (age, alert) {
            (None, _) => BackupState::NoVerifiedPoint,
            (Some(_), true) => BackupState::Degraded,
            (Some(_), false) => BackupState::Healthy,
        };
        Self {
            state,
            observed_at: Some(observed_at),
            last_recoverable_point: native.last_point.map(|point| point.id),
            last_recoverable_at,
            last_full_at: native.full.map(|point| point.time),
            last_hourly_at: native.hourly.map(|point| point.time),
            age_seconds: age.map(|age| age.num_seconds()),
            alert,
            degraded: native.degraded,
            last_isolated_restore,
            coverage: Some(coverage),
            disaster_recovery,
        }
    }
}

#[utoipa::path(get, path = "/api/v1/backup/status",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status = 200, body = BackupStatus), (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 504, description = "Request deadline exceeded (request_timeout)", body = ErrorBody)))]
pub(crate) async fn backup_status(State(state): State<AppState>) -> Json<BackupStatus> {
    let status =
        tokio::task::spawn_blocking(move || BackupStatus::read(&state.config.ops, Utc::now()))
            .await
            .unwrap_or_else(|_| BackupStatus::without_observation(BackupState::Unavailable));
    Json(status)
}
