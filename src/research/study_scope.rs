//! Closed mapping shared by the approved reading card and the v3 transport.
//! Free-form explanations (including calendar and formula) are display only.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

const DAY: u64 = 86_400_000_000_000;
const SCOPE_FIELDS: [&str; 11] = [
    "category",
    "verification",
    "visibility",
    "source_id",
    "instrument",
    "window_ns",
    "latency_ns",
    "timezone",
    "baseline",
    "train",
    "validation",
];

#[derive(Serialize, Deserialize, ToSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct StudyScope {
    category: String,
    verification: String,
    visibility: String,
    source_id: String,
    instrument: String,
    window_ns: String,
    latency_ns: String,
    timezone: String,
    baseline: String,
    train: u32,
    validation: u32,
}

pub(super) fn template(name: &str) -> bool {
    matches!(
        name,
        "prediction-audit-v1"
            | "drawdown-audit-v1"
            | "expiry-pricing-v1"
            | "intraday-direction-v1"
            | "event-surprise-v1"
            | "decision-window-v1"
            | "news-window-v1"
    )
}

pub(super) fn baseline_matches(description: &str, value: &str) -> bool {
    !matches!(
        description,
        "matched-direction-v1" | "equal-width-v1" | "matched-probability-v1"
    ) || description == value
}

fn nanos(text: &str) -> Option<u64> {
    if (text.len() > 1 && text.starts_with('0')) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok().filter(|v| *v <= i64::MAX as u64)
}

fn alias(text: &str, instrument: bool) -> bool {
    let Some(&first) = text.as_bytes().first() else {
        return false;
    };
    if instrument {
        first.is_ascii_uppercase()
            && text.len() <= 24
            && text
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    } else {
        (first.is_ascii_lowercase() || first.is_ascii_digit())
            && text.len() <= 64
            && text.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
            })
    }
}

impl StudyScope {
    pub(super) fn from_request(doc: &Value) -> Option<Self> {
        let mut fields = serde_json::Map::new();
        for name in SCOPE_FIELDS {
            fields.insert(name.to_string(), doc.get(name)?.clone());
        }
        serde_json::from_value(Value::Object(fields)).ok()
    }

    pub(super) fn approved(&self, template: &str, baseline: &str) -> bool {
        self.verification == "verified"
            && baseline_matches(baseline, &self.baseline)
            && self.valid(template, false)
    }

    fn valid(&self, template: &str, synthetic: bool) -> bool {
        let (Some(width), Some(delay)) = (nanos(&self.window_ns), nanos(&self.latency_ns)) else {
            return false;
        };
        (5..=12_000).contains(&self.train)
            && (3..=12_000).contains(&self.validation)
            && self.timezone == "UTC"
            && matches!(self.visibility.as_str(), "public" | "recorded")
            && matches!(self.verification.as_str(), "verified" | "historical")
            && alias(&self.source_id, false)
            && alias(&self.instrument, true)
            && matches!(
                (self.category.as_str(), self.baseline.as_str()),
                (_, "matched-direction-v1")
                    | ("prediction", "equal-width-v1")
                    | ("drawdown", "matched-probability-v1")
            )
            && (1..=366 * DAY).contains(&width)
            && delay <= DAY
            && (!synthetic || width + delay.max(1) <= 14_400_000_000_000)
            && match (template, self.category.as_str()) {
                ("prediction-audit-v1", "prediction")
                | ("drawdown-audit-v1", "drawdown")
                | ("expiry-pricing-v1", "expiry") => true,
                ("intraday-direction-v1", "intraday") => width == 1_800_000_000_000,
                ("news-window-v1", "news")
                | ("decision-window-v1", "macro")
                | ("event-surprise-v1", "macro" | "earnings") => self.verification == "verified",
                _ => false,
            }
    }
}

pub(super) fn valid_request(doc: &Value) -> bool {
    let Some(cutoff) = doc["as_of_ns"].as_str().and_then(nanos) else {
        return false;
    };
    let synthetic = doc["snapshot"] == "synthetic";
    matches!(doc["compute"].as_str(), Some("cpu" | "data_local"))
        && cutoff > 0
        && doc["expires_at"]
            .as_u64()
            .is_some_and(|expiry| u128::from(cutoff) <= u128::from(expiry) * 1_000_000_000)
        && (!synthetic || cutoff >= 1_704_067_200_000_000_000)
        && StudyScope::from_request(doc).is_some_and(|scope| {
            doc["template"]
                .as_str()
                .is_some_and(|template| scope.valid(template, synthetic))
        })
}
