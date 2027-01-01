pub(crate) mod business_alerts;
mod calendar_provider;
mod local_probes;
mod operations;
mod strategy_lab;

use axum::http::HeaderValue;
pub use business_alerts::BusinessAlertConfig;
pub use calendar_provider::CalendarProviderSettings;
pub(crate) use calendar_provider::{OUTPUT_LIMIT, TOOL_LIMIT};
pub use local_probes::LocalProbeConfig;
pub(crate) use local_probes::LocalProbeSlot;
pub use operations::OpsConfig;
use serde::Deserialize;
use serde_yaml::Value;
use std::{
    error::Error,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};
pub(crate) use strategy_lab::StrategyLab;
use url::Url;

pub type ConfigError = Box<dyn Error + Send + Sync>;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub server: Server,
    pub database: DatabaseConfig,
    pub finance: FinanceConfig,
    #[serde(skip)]
    pub accounts_enabled: bool,
    #[serde(skip)]
    pub(crate) holder_enabled: bool,
    pub paths: Paths,
    pub security: SecurityConfig,
    #[serde(default)]
    pub credentials: CredentialConfig,
    #[serde(default)]
    pub binance_probes_enabled: bool,
    #[serde(default)]
    pub local_probes: LocalProbeConfig,
    #[serde(default)]
    pub ops: OpsConfig,
    #[serde(default)]
    pub business_alerts: BusinessAlertConfig,
    #[serde(skip)]
    pub calendar_provider: CalendarProviderSettings,
    #[serde(skip)]
    pub(crate) strategy_lab: Option<StrategyLab>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub bind_host: IpAddr,
    pub port: u16,
    pub request_timeout_ms: u64,
    pub max_body_bytes: usize,
    pub shutdown_timeout_ms: u64,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    pub url: String,
    pub connect_timeout_ms: u64,
    pub acquire_timeout_ms: u64,
    pub auto_migrate: bool,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinanceConfig {
    #[serde(skip)]
    pub(crate) radar_socket: Option<PathBuf>,
    pub base_url: String,
    pub ready_timeout_ms: u64,
    pub required_for_ready: bool,
    pub connect_timeout_ms: u64,
    pub request_timeout_ms: u64,
    pub max_retries: u32,
    pub backoff_ms: u64,
    pub circuit_failure_threshold: u32,
    pub circuit_open_ms: u64,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub static_root: PathBuf,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    pub admin_token_file: PathBuf,
    pub max_requests: u32,
    pub window_ms: u64,
    pub public_origin: Option<String>,
    #[serde(default = "session_ttl_seconds")]
    pub session_ttl_seconds: u64,
}

pub const DEFAULT_SESSION_TTL_SECONDS: u64 = 3600;
pub const MAX_SESSION_TTL_SECONDS: u64 = 86_400;

fn session_ttl_seconds() -> u64 {
    DEFAULT_SESSION_TTL_SECONDS
}

pub(crate) fn session_origin(
    origin: Option<&str>,
    ttl: Duration,
) -> Result<Option<HeaderValue>, ConfigError> {
    if !(1..=MAX_SESSION_TTL_SECONDS).contains(&ttl.as_secs()) || ttl.subsec_nanos() != 0 {
        return Err("session lifetime must be between 1 and 86400 whole seconds".into());
    }
    origin
        .map(|origin| {
            let url = Url::parse(origin).map_err(|_| "invalid administrator session origin")?;
            if url.scheme() != "https" || url.origin().ascii_serialization() != origin {
                return Err("administrator session origin must be a canonical HTTPS origin".into());
            }
            Ok(HeaderValue::from_str(origin)?)
        })
        .transpose()
}

pub fn validate_session_settings(origin: Option<&str>, ttl: Duration) -> Result<(), ConfigError> {
    session_origin(origin, ttl).map(|_| ())
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialConfig {
    pub directory: Option<PathBuf>,
    pub recipient_public_key_file: Option<PathBuf>,
}

fn overlay(base: &mut Value, layer: Value) {
    match (base, layer) {
        (Value::Mapping(base), Value::Mapping(update)) => {
            for (k, v) in update {
                overlay(base.entry(k).or_insert(Value::Null), v);
            }
        }
        (base, update) => *base = update,
    }
}

impl Settings {
    pub fn load(dir: &Path, get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let profile = get("FERTILE_PROFILE").unwrap_or_else(|| "cloudbox".into());
        if !matches!(profile.as_str(), "cloudbox" | "stable") {
            return Err("FERTILE_PROFILE must be cloudbox or stable".into());
        }
        let mut base: Value = serde_yaml::from_str(&fs::read_to_string(dir.join("base.yaml"))?)?;
        overlay(
            &mut base,
            serde_yaml::from_str(&fs::read_to_string(dir.join(format!("{profile}.yaml")))?)?,
        );
        let mut cfg: Self = serde_yaml::from_value(base)?;
        if let Some(s) = get("WEB_BIND_HOST") {
            cfg.server.bind_host = s.parse()?;
        }
        if let Some(s) = get("WEB_PORT") {
            cfg.server.port = s.parse()?;
        }
        if let Some(s) = get("WEB_STATIC_ROOT") {
            cfg.paths.static_root = PathBuf::from(s);
        }
        cfg.accounts_enabled = match get("FERTILE_ENABLE_ACCOUNTS").as_deref() {
            None | Some("0") => false,
            Some("1") => true,
            _ => return Err("invalid FERTILE_ENABLE_ACCOUNTS".into()),
        };
        if let Some(s) = get("FINANCE_BASE_URL") {
            cfg.finance.base_url = s;
        }
        if let Some(s) = get("DATABASE_URL") {
            cfg.database.url = s;
        }
        if let Some(s) = get("WEB_AUTO_MIGRATE") {
            cfg.database.auto_migrate = s.parse()?;
        }
        if let Some(s) = get("WEB_REQUIRE_FINANCE") {
            cfg.finance.required_for_ready = s.parse()?;
        }
        if let Some(path) = get("WEB_ADMIN_TOKEN_FILE") {
            cfg.security.admin_token_file = PathBuf::from(path);
        }
        if let Some(origin) = get("WEB_PUBLIC_ORIGIN") {
            cfg.security.public_origin = Some(origin);
        }
        if let Some(seconds) = get("WEB_ADMIN_SESSION_TTL_SECONDS") {
            cfg.security.session_ttl_seconds = seconds.parse()?;
        }
        if let Some(path) = get("WEB_CREDENTIAL_DIR") {
            cfg.credentials.directory = Some(PathBuf::from(path));
        }
        if let Some(path) = get("WEB_CREDENTIAL_RECIPIENT_PUBLIC_KEY_FILE") {
            cfg.credentials.recipient_public_key_file = Some(PathBuf::from(path));
        }
        if let Some(value) = get("WEB_BINANCE_PROBES_ENABLED") {
            cfg.binance_probes_enabled = value
                .parse()
                .map_err(|_| "WEB_BINANCE_PROBES_ENABLED must be true or false")?;
        }
        cfg.local_probes.overlay(&get);
        cfg.ops.overlay(&get)?;
        cfg.finance.radar_socket = cfg
            .ops
            .production_dir
            .as_ref()
            .map(|dir| dir.join("radar.sock"));
        // A legacy market reader can locate its own socket. It cannot enable
        // host administration. Likewise host setup does not re-route quotes.
        if let Some(dir) = get("WEB_HOST_SETUP_DIR") {
            let path = PathBuf::from(dir);
            if cfg.ops.production_dir.as_ref().is_some_and(|p| p != &path) {
                return Err("inconsistent production directories".into());
            }
            cfg.ops.production_dir = Some(path);
            cfg.holder_enabled = true;
        }
        cfg.calendar_provider = CalendarProviderSettings::load(&get);
        cfg.strategy_lab = StrategyLab::load(&get, &cfg.paths.static_root)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let api = &self.server;
        if api.port == 0 || api.max_body_bytes == 0 || !self.paths.static_root.is_absolute() {
            return Err("port/body limit must be positive; static_root must be absolute".into());
        }
        if api.port == 8080 {
            return Err("port 8080 is reserved for the existing Ruler-managed website".into());
        }
        if !self.security.admin_token_file.is_absolute()
            || self.security.max_requests == 0
            || !(1..=86_400_000).contains(&self.security.window_ms)
        {
            return Err("security requires an absolute secret path, a positive request limit and a window between 1ms and one day".into());
        }
        validate_session_settings(
            self.security.public_origin.as_deref(),
            self.admin_session_ttl(),
        )?;
        match (
            self.credentials.directory.as_deref(),
            self.credentials.recipient_public_key_file.as_deref(),
        ) {
            (None, None) => {}
            (Some(dir), Some(key)) if dir.is_absolute() && key.is_absolute() => {}
            _ => return Err("both credential paths must be configured and absolute".into()),
        }
        self.local_probes.validate(&self.paths.static_root)?;
        self.ops.validate(&self.paths.static_root)?;
        self.business_alerts.validate()?;
        for ms in [
            api.request_timeout_ms,
            api.shutdown_timeout_ms,
            self.database.connect_timeout_ms,
            self.database.acquire_timeout_ms,
            self.finance.ready_timeout_ms,
            self.finance.connect_timeout_ms,
            self.finance.request_timeout_ms,
            self.finance.backoff_ms,
            self.finance.circuit_open_ms,
        ] {
            if !(1..=300_000).contains(&ms) {
                return Err("timeouts must be between 1 ms and 5 minutes".into());
            }
        }
        if self.finance.max_retries > 2 || self.finance.circuit_failure_threshold == 0 {
            return Err(
                "finance max_retries must be 0..2 and circuit threshold must be positive".into(),
            );
        }
        if self.accounts_enabled && !crate::finance::loopback_endpoint(&self.finance.base_url) {
            return Err("private accounts require loopback finance".into());
        }
        let url = Url::parse(&self.finance.base_url)?;
        if self.finance.radar_socket.is_some()
            && (!crate::finance::loopback_endpoint(&self.finance.base_url)
                || url.scheme() != "http"
                || url.path() != "/")
        {
            return Err("private radar requires a local Finance base URL".into());
        }
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("invalid FINANCE_BASE_URL".into());
        }
        let db = Url::parse(&self.database.url).map_err(|_| "invalid DATABASE_URL")?;
        if !matches!(db.scheme(), "postgres" | "postgresql") {
            return Err("DATABASE_URL must use postgres".into());
        }
        Ok(())
    }

    pub fn drain_timeout(&self) -> Duration {
        Duration::from_millis(self.server.shutdown_timeout_ms)
    }

    pub fn admin_session_ttl(&self) -> Duration {
        Duration::from_secs(self.security.session_ttl_seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_configuration_requires_canonical_origin_and_short_lifetime() {
        for invalid in [
            "http://web.example.test",
            "https://web.example.test/",
            "https://web.example.test:443",
            "https://web.example.test/path",
            "https://web.example.test?query",
            "https://web.example.test#fragment",
            "https://user@web.example.test",
            "https://WEB.example.test",
            "null",
        ] {
            assert!(validate_session_settings(Some(invalid), Duration::from_secs(300)).is_err());
        }
        for valid in [900, DEFAULT_SESSION_TTL_SECONDS, MAX_SESSION_TTL_SECONDS] {
            assert!(
                validate_session_settings(
                    Some("https://web.example.test"),
                    Duration::from_secs(valid),
                )
                .is_ok()
            );
        }
        for invalid in [
            Duration::ZERO,
            Duration::from_millis(1_500),
            Duration::from_secs(MAX_SESSION_TTL_SECONDS + 1),
        ] {
            assert!(validate_session_settings(Some("https://web.example.test"), invalid).is_err());
        }
    }

    #[test]
    fn holder_activation_is_independent_of_market_readers() {
        let config = |host: Option<&str>, radar: Option<&str>| {
            Settings::load(Path::new("config"), |key| match key {
                "WEB_PRODUCTION_DIR" => radar.map(str::to_owned),
                "WEB_HOST_SETUP_DIR" => host.map(str::to_owned),
                _ => None,
            })
        };
        let path = "/private/run/production";
        let setup = config(Some(path), None).unwrap();
        assert!(setup.holder_enabled);
        assert_eq!(setup.ops.production_dir.as_deref(), Some(Path::new(path)));
        assert!(setup.finance.radar_socket.is_none());
        let legacy = config(None, Some(path)).unwrap();
        assert!(!legacy.holder_enabled);
        assert!(legacy.finance.radar_socket.is_some());
        assert!(config(Some(path), Some("/other")).is_err());
        assert!(config(Some("relative"), None).is_err());
        assert!(config(Some(path), Some(path)).unwrap().holder_enabled);
    }

    #[test]
    fn profile_and_env_merge_then_validate() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("base.yaml"),
            include_str!("../config/base.yaml"),
        )
        .unwrap();
        fs::write(d.path().join("stable.yaml"), "server: { port: 8200 }").unwrap();
        let profile = |key: &str| (key == "FERTILE_PROFILE").then(|| "stable".into());
        let loaded = Settings::load(d.path(), profile).unwrap();
        assert_eq!(loaded.server.port, 8200);
        assert_eq!(
            loaded.security.session_ttl_seconds,
            DEFAULT_SESSION_TTL_SECONDS
        );
        assert!(loaded.admin_session_ttl() >= Duration::from_secs(3600));
        let settings = Settings::load(d.path(), |key| match key {
            "WEB_PORT" => Some("8300".into()),
            "WEB_STATIC_ROOT" => Some("/alternate".into()),
            _ => profile(key),
        })
        .unwrap();
        assert_eq!(settings.server.port, 8300);
        assert_eq!(settings.paths.static_root, Path::new("/alternate"));
        assert!(!settings.binance_probes_enabled);
        for (key, value) in [
            ("WEB_PORT", "0"),
            ("WEB_PORT", "8080"),
            ("FINANCE_BASE_URL", "file:///config"),
            ("DATABASE_URL", "file:///data"),
            ("WEB_STATIC_ROOT", "relative"),
            ("FERTILE_PROFILE", "../escape"),
            ("WEB_PUBLIC_ORIGIN", "http://example.test"),
            ("WEB_ADMIN_SESSION_TTL_SECONDS", "0"),
            ("WEB_ADMIN_SESSION_TTL_SECONDS", "86401"),
            ("WEB_CREDENTIAL_DIR", "/tmp/only-one-path"),
            ("WEB_BINANCE_PROBES_ENABLED", "on"),
        ] {
            assert!(
                Settings::load(d.path(), |k| if k == key {
                    Some(value.into())
                } else {
                    profile(k)
                })
                .is_err()
            );
        }
        fs::write(d.path().join("stable.yaml"), "server: { bad_port: 123 }").unwrap();
        assert!(Settings::load(d.path(), profile).is_err());
    }
}
