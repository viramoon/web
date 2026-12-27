use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::PathBuf;

pub(crate) const TOOL_LIMIT: i64 = 3;
pub(crate) const OUTPUT_LIMIT: i64 = 6000;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RateCard {
    model: String,
    valid_until: DateTime<Utc>,
    input_per_million_microusd: i64,
    cached_input_per_million_microusd: Option<i64>,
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
    rate_card: Option<RateCard>,
    pub(crate) evidence_enabled: bool,
}

impl CalendarProviderSettings {
    pub(crate) fn load(get: &impl Fn(&str) -> Option<String>) -> Self {
        Self {
            key_file: get("WEB_OPENAI_CALENDAR_KEY_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            model: get("WEB_OPENAI_CALENDAR_MODEL").filter(|v| !v.is_empty() && v.len() <= 100),
            rate_card: get("WEB_OPENAI_RATE_CARD").and_then(|v| serde_json::from_str(&v).ok()),
            evidence_enabled: get("WEB_MACRO_EVIDENCE_ENABLED").as_deref() == Some("1"),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.valid_at(Utc::now())
    }

    /// Quote the response, not the request ceiling. Round once per request.
    pub(crate) fn estimate(
        &self,
        input: i64,
        cached: i64,
        output: i64,
        searches: i64,
    ) -> Option<i64> {
        let card = self.rate_card.as_ref()?;
        if input < 0 || !(0..=input).contains(&cached) || output < 0 || searches < 0 {
            return None;
        }
        let cached_rate = card
            .cached_input_per_million_microusd
            .unwrap_or(card.input_per_million_microusd);
        let tokens = i128::from(input - cached) * i128::from(card.input_per_million_microusd)
            + i128::from(cached) * i128::from(cached_rate)
            + i128::from(output) * i128::from(card.output_per_million_microusd);
        let cost = i64::try_from((tokens + 999_999) / 1_000_000).ok()?;
        cost.checked_add(searches.checked_mul(card.search_microusd)?)
    }

    pub(crate) fn valid_at(&self, now: DateTime<Utc>) -> bool {
        let Some(card) = self.rate_card.as_ref() else {
            return false;
        };
        self.key_file
            .as_ref()
            .is_some_and(|file| file.is_absolute())
            && self.model.as_ref() == Some(&card.model)
            && card.valid_until > now + chrono::TimeDelta::minutes(1)
            && card.input_per_million_microusd > 0
            && card
                .cached_input_per_million_microusd
                .is_none_or(|price| (0..=card.input_per_million_microusd).contains(&price))
            && card.output_per_million_microusd > 0
            && card.search_microusd > 0
            && card.max_input_tokens > 0
            && card
                .max_input_tokens
                .checked_mul(TOOL_LIMIT + 1)
                .and_then(|input| self.estimate(input, 0, OUTPUT_LIMIT, TOOL_LIMIT))
                .is_some()
    }
}
