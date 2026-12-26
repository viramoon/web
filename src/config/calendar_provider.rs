use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::PathBuf;

pub(crate) const MONTHLY_LIMIT: i64 = 100_000_000;
pub(crate) const TOOL_LIMIT: i64 = 3;
pub(crate) const OUTPUT_LIMIT: i64 = 6000;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RateCard {
    model: String,
    valid_until: DateTime<Utc>,
    input_per_million_microusd: i64,
    output_per_million_microusd: i64,
    search_microusd: i64,
    // Use the entire billable model context, including retrieval, on each turn.
    max_input_tokens: i64,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarProviderSettings {
    pub(crate) key_file: Option<PathBuf>,
    pub(crate) model: Option<String>,
    request_ceiling_microusd: Option<i64>,
    rate_card: Option<RateCard>,
    pub(crate) other_reserved: i64,
    pub(crate) evidence_enabled: bool,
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
            rate_card: get("WEB_OPENAI_RATE_CARD").and_then(|v| serde_json::from_str(&v).ok()),
            other_reserved: get("WEB_OPENAI_OTHER_RESERVED_MICROUSD")
                .map_or(0, |v| v.parse().unwrap_or(-1)),
            evidence_enabled: get("WEB_MACRO_EVIDENCE_ENABLED").as_deref() == Some("1"),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.ceiling(Utc::now()).is_some()
    }

    /// Re-evaluate the approved price horizon immediately before every reservation.
    pub(crate) fn ceiling(&self, now: DateTime<Utc>) -> Option<i64> {
        let card = self.rate_card.as_ref()?;
        if !self.key_file.as_ref()?.is_absolute()
            || self.model.as_ref()? != &card.model
            || card.valid_until <= now + chrono::TimeDelta::minutes(1)
            || !(0..=MONTHLY_LIMIT).contains(&self.other_reserved)
            || card.input_per_million_microusd <= 0
            || card.output_per_million_microusd <= 0
            || card.search_microusd <= 0
            || card.max_input_tokens <= 0
        {
            return None;
        }
        let input = card
            .max_input_tokens
            .checked_mul(TOOL_LIMIT + 1)?
            .checked_mul(card.input_per_million_microusd)?;
        let output = OUTPUT_LIMIT.checked_mul(card.output_per_million_microusd)?;
        let token_cost = input.checked_add(output)?.checked_add(999_999)? / 1_000_000;
        let total = token_cost.checked_add(TOOL_LIMIT.checked_mul(card.search_microusd)?)?;
        Some(total.max(self.request_ceiling_microusd?))
    }
}
