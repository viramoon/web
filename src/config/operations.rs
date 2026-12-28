use super::ConfigError;
use serde::Deserialize;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpsConfig {
    #[serde(default)]
    pub(crate) connections: ConnectionConfig,
    pub(crate) backup_status_file: Option<PathBuf>,
    pub(crate) backup_restore_file: Option<PathBuf>,
    pub(crate) quality_status_file: Option<PathBuf>,
    pub(crate) research_library_file: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) production_dir: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) guest_board_dir: Option<PathBuf>,
}

impl OpsConfig {
    // A missing publication directory must not restore legacy public access
    // or permit private display preferences to change collector demand.
    pub(crate) fn managed(&self) -> bool {
        self.production_dir.is_some() || self.guest_board_dir.is_some()
    }

    pub(crate) fn overlay(
        &mut self,
        get: &impl Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        for (slot, key) in [
            (&mut self.connections.market_api, "WEB_PROBE_MARKET_API"),
            (&mut self.connections.broker_api, "WEB_PROBE_BROKER_API"),
            (&mut self.connections.ibkr, "WEB_PROBE_IBKR"),
            (&mut self.connections.thetadata, "WEB_PROBE_THETADATA"),
        ] {
            if let Some(value) = get(key) {
                *slot = Some(value);
            }
        }
        if let Some(value) = get("WEB_PROBE_GOOGLE_DRIVE") {
            self.connections.google_drive =
                value.parse().map_err(|_| "invalid Drive probe switch")?;
        }
        for (destination, key) in [
            (&mut self.backup_status_file, "WEB_BACKUP_STATUS_FILE"),
            (&mut self.backup_restore_file, "WEB_BACKUP_RESTORE_FILE"),
            (&mut self.quality_status_file, "WEB_QUALITY_STATUS_FILE"),
            (&mut self.research_library_file, "WEB_RESEARCH_LIBRARY_FILE"),
            (&mut self.production_dir, "WEB_PRODUCTION_DIR"),
            (&mut self.guest_board_dir, "WEB_GUEST_BOARD_DIR"),
        ] {
            if let Some(path) = get(key) {
                *destination = Some(PathBuf::from(path));
            }
        }
        Ok(())
    }

    pub(crate) fn validate(&self, static_root: &Path) -> Result<(), ConfigError> {
        for endpoint in [
            &self.connections.market_api,
            &self.connections.broker_api,
            &self.connections.ibkr,
            &self.connections.thetadata,
        ]
        .into_iter()
        .flatten()
        {
            if !valid_endpoint(endpoint) {
                return Err("invalid dependency probe endpoint".into());
            }
        }
        if self.backup_restore_file.is_some() && self.backup_status_file.is_none() {
            return Err("backup restore status requires a backup status file".into());
        }
        for path in [
            self.backup_status_file.as_deref(),
            self.backup_restore_file.as_deref(),
            self.quality_status_file.as_deref(),
            self.research_library_file.as_deref(),
            self.production_dir.as_deref(),
            self.guest_board_dir.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !path.is_absolute()
                || path.file_name().is_none()
                || path.components().any(|part| part == Component::ParentDir)
                || path.starts_with(static_root)
                || fs::canonicalize(static_root)
                    .ok()
                    .zip(
                        path.parent()
                            .and_then(|parent| fs::canonicalize(parent).ok()),
                    )
                    .is_some_and(|(root, parent)| parent.starts_with(root))
            {
                return Err(
                    "operations status files require absolute paths outside the static root".into(),
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ConnectionConfig {
    pub market_api: Option<String>,
    pub broker_api: Option<String>,
    pub ibkr: Option<String>,
    pub thetadata: Option<String>,
    pub google_drive: bool,
}

// Only operators define targets. Plaintext probes may reach loopback services only.
fn valid_endpoint(value: &str) -> bool {
    if let Some(address) = value.strip_prefix("tcp://") {
        return address
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|socket| socket.ip().is_loopback() && socket.port() != 0);
    }
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    url.host().is_some()
        && (url.scheme() == "https" || (url.scheme() == "http" && local))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.port() != Some(0)
}
