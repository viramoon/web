use serde::{Deserialize, Deserializer, Serialize, de};
use utoipa::{
    PartialSchema, ToSchema,
    openapi::{
        RefOr,
        schema::{ObjectBuilder, Schema, Type},
    },
};

// Identifier grammar from finance protocol/v1. Registry membership is a separate
// check that requires a finance instrument discovery contract.
pub(crate) const INSTRUMENT_ID_PATTERN: &str = concat!(
    r"^(?=[A-Z0-9_.-]{1,96}\.[A-Z0-9][A-Z0-9_-]{0,31}(?![\s\S]))",
    r"[A-Z0-9][A-Z0-9_-]*(?:\.[A-Z0-9][A-Z0-9_-]*)*\.[A-Z0-9][A-Z0-9_-]{0,31}(?![\s\S])"
);

pub(crate) fn valid_instrument_id(value: &str) -> bool {
    fn upper_digit(byte: u8) -> bool {
        byte.is_ascii_uppercase() || byte.is_ascii_digit()
    }
    fn segment(value: &str) -> bool {
        let mut bytes = value.bytes();
        bytes.next().is_some_and(upper_digit)
            && bytes.all(|byte| upper_digit(byte) || matches!(byte, b'_' | b'-'))
    }
    value.rsplit_once('.').is_some_and(|(local, venue)| {
        local.len() <= 96 && venue.len() <= 32 && local.split('.').all(segment) && segment(venue)
    })
}

pub(crate) fn radar_root(s: &str) -> bool {
    (1..=24).contains(&s.len())
        && s.as_bytes()[0].is_ascii_uppercase()
        && s.bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-'))
        && !s.contains("..")
        && !s
            .strip_prefix("DU")
            .or_else(|| s.strip_prefix('U'))
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
}
// Keep the dated contracts in sync with finance-ib's market/reference.rs.
// Only 6E needs a numeric first character. Option roots remain alphabetic.
pub(crate) fn future_expiry(symbol: &str) -> Option<chrono::NaiveDate> {
    let (family, date) = symbol.split_once('-')?;
    if !matches!(
        family,
        "VX" | "VXM" | "ES" | "NQ" | "RTY" | "SOFR" | "6E" | "YM" | "ZN" | "ZB" | "GC" | "CL"
    ) || date.len() != 8
        || !date.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    chrono::NaiveDate::parse_from_str(date, "%Y%m%d").ok()
}
pub(crate) fn radar_symbol(symbol: &str) -> bool {
    radar_root(symbol) || (symbol.starts_with("6E-") && future_expiry(symbol).is_some())
}
pub(crate) fn valid_gap_symbol(symbol: &str, allow_futures: bool) -> bool {
    radar_symbol(symbol)
        && !symbol.ends_with(['.', '-'])
        && (allow_futures || future_expiry(symbol).is_none())
}

pub(crate) fn valid_token(value: &str) -> bool {
    fn lower_digit(byte: u8) -> bool {
        byte.is_ascii_lowercase() || byte.is_ascii_digit()
    }
    let mut bytes = value.bytes();
    value.len() <= 64
        && bytes.next().is_some_and(lower_digit)
        && bytes.all(|byte| lower_digit(byte) || matches!(byte, b'_' | b'-' | b'.'))
}

pub(crate) fn parse_u64(value: &str) -> Option<u64> {
    // Rust's unsigned parser also accepts leading '+' and zeroes. A canonical
    // nonzero integer starts with 1..9. The parser checks the rest and overflow.
    match value.as_bytes() {
        b"0" => Some(0),
        [b'1'..=b'9', ..] => value.parse().ok(),
        _ => None,
    }
}

#[derive(Clone, Serialize, ToSchema)]
#[serde(transparent)]
#[schema(value_type = String, pattern = r"^[a-z0-9][a-z0-9_.-]{0,63}(?![\s\S])")]
pub(crate) struct ProductToken(String);

impl ProductToken {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for ProductToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if valid_token(&value) {
            Ok(Self(value))
        } else {
            Err(de::Error::custom("invalid market token"))
        }
    }
}

#[derive(Clone, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct InstrumentId(String);

impl PartialSchema for InstrumentId {
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .pattern(Some(INSTRUMENT_ID_PATTERN))
            .into()
    }
}

impl ToSchema for InstrumentId {}

impl InstrumentId {
    pub(crate) fn parse(value: String) -> Option<Self> {
        valid_instrument_id(&value).then_some(Self(value))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for InstrumentId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?)
            .ok_or_else(|| de::Error::custom("invalid instrument identifier"))
    }
}

#[cfg(test)]
mod tests {
    use super::parse_u64;

    #[test]
    fn accepts_only_canonical_unsigned_decimal_strings() {
        for number in [0, 1, 9, 10, 100, u64::MAX - 1, u64::MAX] {
            let plain = number.to_string();
            assert_eq!(parse_u64(&plain), Some(number));
            for extra in ["+", "-", " ", "0", "0x", "０"] {
                assert_eq!(parse_u64(&format!("{extra}{plain}")), None);
            }
        }
        for invalid in ["", "1 ", "1.0", "1_0", "1e0", "1\n", "18446744073709551616"] {
            assert_eq!(parse_u64(invalid), None);
        }
    }
}
