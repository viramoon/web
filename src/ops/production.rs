//! Closed, local projection. The gateway never opens the host's credentials,
//! provider databases, logs, or the Drive archive to answer this request.
use super::read_snapshot;
use crate::{AppState, ErrorBody, api_error};
use axum::{
    Json,
    extract::{RawQuery, State},
    http::StatusCode,
    response::Response,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, io::ErrorKind, os::unix::fs::MetadataExt, path::Path};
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
    Ibkr,
    Theta,
    Flow,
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
struct ProductionDetail {
    services: Vec<ProductionService>,
    coverage: Vec<ProductionCoverage>,
    symbols: u32,
    storage: ProductionStorage,
}

impl ProductionDetail {
    fn valid(&self) -> bool {
        let mut services = HashSet::new();
        let mut products = HashSet::new();
        let storage = &self.storage;
        let exact = |v: u64| v < (1 << 53);
        !self.services.is_empty()
            && self.services.iter().all(|s| services.insert(s.component))
            && self.coverage.iter().all(|c| {
                products.insert(c.product)
                    && c.first_day.is_some() == c.last_day.is_some()
                    && c.first_day <= c.last_day
                    && [c.completed, c.pending, c.gaps, c.blocked, c.archived]
                        .into_iter()
                        .all(exact)
            })
            && storage.free_mib <= storage.total_mib
            && [storage.budget_mib, storage.used_mib, storage.total_mib]
                .into_iter()
                .all(exact)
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
        if !detail.valid() || time > now + chrono::Duration::seconds(5) {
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
}
