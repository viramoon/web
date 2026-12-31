//! Closed, local projection. The gateway never opens the host's credentials,
//! provider databases, logs, or the Drive archive to answer this request.
use super::read_snapshot;
use crate::{AppState, ErrorBody, api_error, market_types::valid_gap_symbol};
use axum::{
    Json,
    extract::{RawQuery, State},
    http::StatusCode,
    response::Response,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::Path,
};
use utoipa::ToSchema;

#[derive(Debug, Serialize, ToSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ProductionState {
    Unmanaged,
    Unconfigured,
    Current,
    Stale,
    Invalid,
}

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
enum ProductionComponent {
    Gateway,
    Databento,
    Terminal,
    Drive,
    Universe,
    Radar,
    Ibkr,
    Theta,
    Options,
    Macro,
    Archive,
    Research,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ProductionServiceState {
    Unconfigured,
    Waiting,
    Starting,
    Running,
    Recovering,
    Attention,
    Retrying,
    Disabled,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ProductionService {
    component: ProductionComponent,
    state: ProductionServiceState,
}

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
enum ProductionProduct {
    Databento,
    #[serde(alias = "ib")]
    Ibkr,
    #[serde(alias = "options")]
    Theta,
    #[serde(alias = "tape")]
    Flow,
    #[serde(alias = "events")]
    Macro,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ProductionCoverage {
    product: ProductionProduct,
    first_day: Option<NaiveDate>,
    last_day: Option<NaiveDate>,
    completed: u64,
    pending: u64,
    gaps: u64,
    blocked: u64,
    archived: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_data_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_archive_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    research_snapshot_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_retry_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backlog_by_cause: Option<BTreeMap<String, u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample_gap_symbols: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ProductionStorage {
    budget_mib: u64,
    used_mib: u64,
    free_mib: u64,
    total_mib: u64,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ProductionResearchDispatcher {
    status: ProductionServiceState,
    active_colab_sessions: u32,
    max_colab_sessions: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_orphan_reap_at: Option<DateTime<Utc>>,
    reaped_orphans: u64,
    online_research_nodes: u32,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ProductionDetail {
    services: Vec<ProductionService>,
    coverage: Vec<ProductionCoverage>,
    symbols: u32,
    /// Absent on older hosts. False denotes unavailable evidence, never an empty roster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    symbols_known: Option<bool>,
    storage: ProductionStorage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    research_dispatcher: Option<ProductionResearchDispatcher>,
}

fn valid_cause_slug(key: &str) -> bool {
    (1..=48).contains(&key.len())
        && key.as_bytes()[0].is_ascii_lowercase()
        && !key.ends_with(['_', '-'])
        && !key.contains("__")
        && !key.contains("--")
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !matches!(
            key,
            "password" | "api_key" | "api_token" | "access_token" | "client_secret"
        )
}

impl ProductionDetail {
    fn valid(&self, now: DateTime<Utc>) -> bool {
        let mut services = HashSet::new();
        let mut products = HashSet::new();
        let storage = &self.storage;
        let exact = |v: u64| v < (1 << 53);
        let min_epoch = DateTime::<Utc>::from_timestamp(946_684_800, 0).unwrap();
        let latest_allowed = now + chrono::Duration::seconds(5);
        let max_retry = now + chrono::Duration::days(366);
        let valid_observed =
            |ts: Option<DateTime<Utc>>| ts.is_none_or(|t| t >= min_epoch && t <= latest_allowed);
        (self.symbols_known != Some(false) || self.symbols == 0)
            && !self.services.is_empty()
            && self.services.iter().all(|s| services.insert(s.component))
            && self.coverage.iter().all(|c| {
                products.insert(c.product)
                    && c.first_day.is_some() == c.last_day.is_some()
                    && c.first_day <= c.last_day
                    && [c.completed, c.pending, c.gaps, c.blocked, c.archived]
                        .into_iter()
                        .all(exact)
                    && valid_observed(c.latest_data_at)
                    && valid_observed(c.verified_archive_at)
                    && valid_observed(c.research_snapshot_at)
                    && c.next_retry_at
                        .is_none_or(|t| t >= min_epoch && t <= max_retry)
                    && c.backlog_by_cause.as_ref().is_none_or(|causes| {
                        causes.len() <= 32
                            && causes
                                .iter()
                                .all(|(slug, count)| valid_cause_slug(slug) && exact(*count))
                    })
                    && c.sample_gap_symbols.as_ref().is_none_or(|symbols| {
                        let mut seen = HashSet::new();
                        symbols.len() <= 32
                            && symbols.iter().all(|s| {
                                valid_gap_symbol(s, c.product == ProductionProduct::Ibkr)
                                    && seen.insert(s.as_str())
                            })
                    })
            })
            && storage.free_mib <= storage.total_mib
            && [storage.budget_mib, storage.used_mib, storage.total_mib]
                .into_iter()
                .all(exact)
            && self.research_dispatcher.as_ref().is_none_or(|d| {
                d.active_colab_sessions <= d.max_colab_sessions
                    && d.max_colab_sessions <= 1024
                    && d.online_research_nodes <= 1024
                    && exact(d.reaped_orphans)
                    && valid_observed(d.last_orphan_reap_at)
            })
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ProductionStatus {
    state: ProductionState,
    observed_at: Option<DateTime<Utc>>,
    detail: Option<ProductionDetail>,
}

impl ProductionStatus {
    fn empty(state: ProductionState) -> Self {
        Self {
            state,
            observed_at: None,
            detail: None,
        }
    }

    fn read(dir: Option<&Path>, now: DateTime<Utc>) -> Self {
        use ProductionState::*;
        let Some(dir) = dir else {
            return Self::empty(Unmanaged);
        };
        let missing = |e: std::io::Error| {
            Self::empty(if e.kind() == ErrorKind::NotFound {
                Unconfigured
            } else {
                Invalid
            })
        };
        let meta = match dir.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) => return missing(e),
        };
        if !meta.is_dir()
            || meta.mode() & 0o077 != 0
            || meta.uid() != rustix::process::geteuid().as_raw()
            || fs::canonicalize(dir).as_deref().ok() != Some(dir)
        {
            return Self::empty(Invalid);
        }
        let file = dir.join("status.json");
        if let Err(e) = file.symlink_metadata() {
            return missing(e);
        }
        let Some((detail, time)) = read_snapshot::<ProductionDetail>(&file, 16 * 1024) else {
            return Self::empty(Invalid);
        };
        if !detail.valid(now) || time > now + chrono::Duration::seconds(5) {
            return Self::empty(Invalid);
        }
        Self {
            state: if now - time > chrono::Duration::seconds(120) {
                Stale
            } else {
                Current
            },
            observed_at: Some(time),
            detail: Some(detail),
        }
    }
}

#[utoipa::path(get, path = "/api/v1/system/production",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status = 200, body = ProductionStatus), (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 504, body = ErrorBody)))]
pub(crate) async fn production_status(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<ProductionStatus>, Response> {
    if query.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_query",
            "This endpoint accepts no parameters",
        ));
    }
    let dir = state.config.ops.production_dir.clone();
    Ok(Json(
        tokio::task::spawn_blocking(move || ProductionStatus::read(dir.as_deref(), Utc::now()))
            .await
            .unwrap_or_else(|_| ProductionStatus::empty(ProductionState::Invalid)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use serde_json::json;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn private_summary_rejects_unknown_fields_and_distinguishes_stale_or_missing_data() {
        use ProductionState::*;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let status = dir.join("status.json");
        let read = |delta| {
            ProductionStatus::read(Some(dir), Utc::now() + chrono::Duration::seconds(delta))
        };
        assert_eq!(read(0).state, Unconfigured);
        let detail = json!({
            "services":[{"component":"gateway","state":"unconfigured"},{"component":"theta","state":"running"}],
            "symbols":8,
            "storage":{"budget_mib":100,"used_mib":58,"free_mib":100,"total_mib":512},
            "coverage":[{"product":"flow","first_day":"2024-04-01","last_day":"2024-04-03",
                "completed":1,"blocked":0,"pending":2,"gaps":1,"archived":1}]
        });
        fs::write(&status, detail.to_string()).unwrap();
        assert_eq!(read(0).state, Current);
        assert_eq!(read(122).state, Stale);
        assert_eq!(read(-20).state, Invalid);
        assert_eq!(read(0).detail.unwrap().symbols, 8);
        let mut equities = detail.clone();
        equities["services"][0]["component"] = json!("databento");
        equities["coverage"][0]["product"] = json!("databento");
        equities["symbols_known"] = json!(true);
        fs::write(&status, equities.to_string()).unwrap();
        assert_eq!(read(0).detail.unwrap().symbols_known, Some(true));
        equities["symbols_known"] = json!(false);
        fs::write(&status, equities.to_string()).unwrap();
        assert_eq!(read(0).state, Invalid);
        equities["symbols"] = json!(0);
        fs::write(&status, equities.to_string()).unwrap();
        assert_eq!(read(0).detail.unwrap().symbols_known, Some(false));
        for (field, value) in [
            (
                "/services/0",
                json!({"component":"gateway","state":"running","extra":"private"}),
            ),
            ("/services/0/state", json!("private")),
            ("/services/0/component", json!("theta")),
            ("/storage/free_mib", json!(513)),
            ("/coverage/0/gaps", json!(1u64 << 53)),
            ("/coverage/0/last_day", json!("2024-03-31")),
        ] {
            let mut invalid = detail.clone();
            *invalid.pointer_mut(field).unwrap() = value;
            fs::write(&status, invalid.to_string()).unwrap();
            assert_eq!(read(0).state, Invalid);
            assert!(read(0).detail.is_none());
        }
        fs::write(&status, " ".repeat(16 * 1024) + &detail.to_string()).unwrap();
        assert_eq!(read(0).state, Invalid);
        let other = dir.join("other");
        fs::write(&other, detail.to_string()).unwrap();
        fs::remove_file(&status).unwrap();
        symlink(&other, &status).unwrap();
        assert_eq!(read(0).state, Invalid);
        fs::remove_file(&status).unwrap();
        fs::rename(other, &status).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(read(0).state, Invalid);
    }

    #[test]
    fn supervised_mode_requires_a_fixed_local_endpoint_and_nonpublic_directory() {
        let config = |dir: &str, url: &str| {
            Settings::load(Path::new("config"), |name| match name {
                "WEB_STATIC_ROOT" => Some("/public".into()),
                "WEB_PRODUCTION_DIR" => Some(dir.into()),
                "FINANCE_BASE_URL" => Some(url.into()),
                _ => None,
            })
        };
        for path in ["relative", "/public/private", "/dir/../private"] {
            assert!(config(path, "http://127.0.0.1:5010").is_err());
        }
        assert!(config("/private", "https://external.invalid").is_err());
        let local = config("/private", "http://127.0.0.1:5010").unwrap();
        assert_eq!(
            local.finance.radar_socket.as_deref(),
            Some(Path::new("/private/radar.sock"))
        );
    }

    #[test]
    fn v1_snapshot_parses_identically_and_omits_unset_v2_fields() {
        use ProductionState::*;
        assert_eq!(ProductionStatus::read(None, Utc::now()).state, Unmanaged);
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let status = dir.join("status.json");
        assert_eq!(
            ProductionStatus::read(Some(dir), Utc::now()).state,
            Unconfigured
        );
        let v1 = json!({
            "services":[{"component":"gateway","state":"running"},{"component":"archive","state":"running"}],
            "symbols":12,
            "storage":{"budget_mib":2048,"used_mib":512,"free_mib":4096,"total_mib":8192},
            "coverage":[
                {"product":"ibkr","first_day":"2024-01-02","last_day":"2024-04-03",
                 "completed":60,"pending":1,"gaps":0,"blocked":0,"archived":59}
            ]
        });
        fs::write(&status, v1.to_string()).unwrap();
        let now = Utc::now();
        let current = serde_json::to_value(ProductionStatus::read(Some(dir), now)).unwrap();
        assert_eq!(current["state"], "current");
        assert!(current["detail"].get("research_dispatcher").is_none());
        let cov = current["detail"]["coverage"][0].as_object().unwrap();
        for optional_key in [
            "latest_data_at",
            "verified_archive_at",
            "research_snapshot_at",
            "next_retry_at",
            "backlog_by_cause",
            "sample_gap_symbols",
        ] {
            assert!(!cov.contains_key(optional_key));
        }
        let stale = serde_json::to_value(ProductionStatus::read(
            Some(dir),
            now + chrono::Duration::seconds(121),
        ))
        .unwrap();
        assert_eq!(stale["state"], "stale");
        assert_eq!(stale["detail"], current["detail"]);
    }

    #[test]
    fn extended_v2_watermarks_retry_backlog_and_dispatcher_enforce_closed_tokens() {
        use ProductionState::*;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let status = dir.join("status.json");
        let now = Utc::now();
        let past = (now - chrono::Duration::minutes(5)).to_rfc3339();
        let archive_ts = (now - chrono::Duration::minutes(10)).to_rfc3339();
        let snap_ts = (now - chrono::Duration::minutes(15)).to_rfc3339();
        let retry_ts = (now + chrono::Duration::minutes(3)).to_rfc3339();
        let reap_ts = (now - chrono::Duration::minutes(2)).to_rfc3339();

        let v2 = json!({
            "services":[
                {"component":"gateway","state":"running"},
                {"component":"research","state":"running"}
            ],
            "symbols":42,
            "storage":{"budget_mib":4096,"used_mib":1024,"free_mib":8192,"total_mib":16384},
            "coverage":[
                {
                    "product":"ib",
                    "first_day":"2024-01-02",
                    "last_day":"2024-04-03",
                    "completed":60,
                    "pending":3,
                    "gaps":2,
                    "blocked":0,
                    "archived":57,
                    "latest_data_at":past,
                    "verified_archive_at":archive_ts,
                    "research_snapshot_at":snap_ts,
                    "next_retry_at":retry_ts,
                    "backlog_by_cause":{"rate_limit":2,"settled_sparse":1},
                    "sample_gap_symbols":["SPY","BRK.B","VX-20260415","6E-20260416"]
                },
                {
                    "product":"options",
                    "first_day":"2024-01-02",
                    "last_day":"2024-04-03",
                    "completed":50,
                    "pending":1,
                    "gaps":0,
                    "blocked":0,
                    "archived":49,
                    "latest_data_at":past
                },
                {
                    "product":"tape",
                    "first_day":null,
                    "last_day":null,
                    "completed":0,
                    "pending":0,
                    "gaps":0,
                    "blocked":0,
                    "archived":0
                },
                {
                    "product":"events",
                    "first_day":"2024-01-02",
                    "last_day":"2024-04-01",
                    "completed":12,
                    "pending":0,
                    "gaps":0,
                    "blocked":0,
                    "archived":12,
                    "verified_archive_at":archive_ts,
                    "research_snapshot_at":snap_ts
                }
            ],
            "research_dispatcher":{
                "status":"running",
                "active_colab_sessions":2,
                "max_colab_sessions":4,
                "last_orphan_reap_at":reap_ts,
                "reaped_orphans":3,
                "online_research_nodes":1
            }
        });
        fs::write(&status, v2.to_string()).unwrap();
        let parsed = ProductionStatus::read(Some(dir), Utc::now());
        assert_eq!(parsed.state, Current);
        let wire = serde_json::to_value(&parsed).unwrap();
        assert_eq!(wire["detail"]["coverage"][0]["product"], "ibkr");
        assert_eq!(wire["detail"]["coverage"][1]["product"], "theta");
        assert_eq!(wire["detail"]["coverage"][2]["product"], "flow");
        assert_eq!(wire["detail"]["coverage"][3]["product"], "macro");
        assert_eq!(
            wire["detail"]["coverage"][0]["backlog_by_cause"]["rate_limit"],
            2
        );
        assert_eq!(
            wire["detail"]["research_dispatcher"]["active_colab_sessions"],
            2
        );
        assert_eq!(
            ProductionStatus::read(Some(dir), Utc::now() + chrono::Duration::seconds(125)).state,
            Stale
        );

        let future_obs = (Utc::now() + chrono::Duration::seconds(60)).to_rfc3339();
        let far_retry = (Utc::now() + chrono::Duration::days(400)).to_rfc3339();
        for (pointer, bad_value) in [
            ("/coverage/1/product", json!("ibkr")),
            ("/coverage/0/extra_key", json!(1)),
            ("/research_dispatcher/extra_key", json!(true)),
            ("/coverage/0/backlog_by_cause", json!({"/var/lib/db": 1})),
            ("/coverage/0/backlog_by_cause", json!({"RateLimit": 1})),
            ("/coverage/0/backlog_by_cause", json!({"api_token": 1})),
            (
                "/coverage/0/backlog_by_cause",
                json!({"rate_limit": 1u64 << 53}),
            ),
            ("/coverage/0/sample_gap_symbols", json!(["/etc/shadow"])),
            ("/coverage/0/sample_gap_symbols", json!(["../private"])),
            ("/coverage/0/sample_gap_symbols", json!(["DU1234567"])),
            ("/coverage/0/sample_gap_symbols", json!(["U7654321"])),
            ("/coverage/0/sample_gap_symbols", json!(["Bearer_secret"])),
            ("/coverage/0/sample_gap_symbols", json!(["SPY", "SPY"])),
            ("/coverage/0/sample_gap_symbols", json!(["6E-20250229"])),
            ("/coverage/0/sample_gap_symbols", json!(["6E-202502"])),
            ("/coverage/0/sample_gap_symbols", json!(["7E-20250228"])),
            ("/coverage/0/latest_data_at", json!(future_obs)),
            ("/coverage/0/verified_archive_at", json!(future_obs)),
            ("/coverage/0/research_snapshot_at", json!(future_obs)),
            ("/coverage/0/next_retry_at", json!(far_retry)),
            ("/research_dispatcher/active_colab_sessions", json!(5)),
            (
                "/research_dispatcher/last_orphan_reap_at",
                json!(future_obs),
            ),
            ("/research_dispatcher/reaped_orphans", json!(1u64 << 53)),
        ] {
            let mut invalid = v2.clone();
            if let Some(slot) = invalid.pointer_mut(pointer) {
                *slot = bad_value;
            } else {
                let (parent_ptr, key) = pointer.rsplit_once('/').unwrap();
                invalid
                    .pointer_mut(parent_ptr)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(key.into(), bad_value);
            }
            fs::write(&status, invalid.to_string()).unwrap();
            let rejected = ProductionStatus::read(Some(dir), Utc::now());
            assert_eq!(rejected.state, Invalid, "failed to reject {pointer}");
            assert!(rejected.detail.is_none());
        }
    }
}
