mod backup;
mod connections;
pub(crate) use connections::{__path_dependency_health, dependency_health};
mod production;
pub(crate) use production::{__path_production_status, production_status};
mod publish;
mod quality;

pub(crate) use backup::{__path_backup_status, BackupState, BackupUpdate, backup_status};
pub use publish::publish_quality;
pub(crate) use quality::{__path_quality_gaps, quality_gaps};

use crate::{AppState, config::OpsConfig};
use axum::{Router, routing::get};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

pub(crate) const PRODUCTION: &str = "/api/v1/system/production";
pub(crate) const DEPENDENCIES: &str = "/api/v1/system/dependencies";
pub(crate) const BACKUP_STATUS: &str = "/api/v1/backup/status";
pub(crate) const QUALITY_GAPS: &str = "/api/v1/quality/gaps";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            DEPENDENCIES,
            get(dependency_health).layer(axum::Extension(connections::Cache::default())),
        )
        .route(PRODUCTION, get(production_status))
        .route(BACKUP_STATUS, get(backup_status))
        .route(QUALITY_GAPS, get(quality_gaps))
}

pub(crate) fn is_private(path: &str) -> bool {
    matches!(
        path,
        PRODUCTION | DEPENDENCIES | BACKUP_STATUS | QUALITY_GAPS
    )
}

pub(crate) fn read_snapshot<T: DeserializeOwned>(
    path: &Path,
    limit: u64,
) -> Option<(T, DateTime<Utc>)> {
    let (contents, metadata) = read_snapshot_bytes(path, limit)?;
    let data = serde_json::from_slice(&contents).ok()?;
    Some((data, metadata.modified().ok()?.into()))
}

pub(crate) fn read_snapshot_bytes(path: &Path, limit: u64) -> Option<(Vec<u8>, std::fs::Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut contents = Vec::new();
    file.take(limit + 1).read_to_end(&mut contents).ok()?;
    if contents.len() as u64 != metadata.len() {
        return None;
    }
    Some((contents, metadata))
}

#[cfg(test)]
mod tests;
