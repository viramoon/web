use serde::Deserialize;
use std::path::PathBuf;

pub(crate) const MONTHLY_LIMIT: i64 = 100_000_000;

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarProviderSettings {
    pub(crate) key_file: Option<PathBuf>,
    pub(crate) model: Option<String>,
    pub(crate) request_ceiling_microusd: Option<i64>,
}

impl CalendarProviderSettings {
    pub(crate) fn load(get: &impl Fn(&str) -> Option<String>) -> Self {
        Self {
            key_file: get("WEB_OPENAI_CALENDAR_KEY_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            model: get("WEB_OPENAI_CALENDAR_MODEL").filter(|v| !v.is_empty() && v.len() <= 100),
            request_ceiling_microusd: get("WEB_OPENAI_CALENDAR_RESERVE_MICROUSD")
                .and_then(|v| v.parse().ok())
                .filter(|v| (1..=MONTHLY_LIMIT).contains(v)),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.key_file
            .as_ref()
            .is_some_and(|path| path.is_absolute())
            && self.model.is_some()
            && self.request_ceiling_microusd.is_some()
    }
}
