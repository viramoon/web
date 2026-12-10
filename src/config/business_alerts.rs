use super::ConfigError;
use crate::market_types::{valid_instrument_id, valid_token};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use uuid::Uuid;

const MAX_WATCHES: usize = 16;

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BusinessAlertConfig {
    pub(crate) backtests_created_after: Option<DateTime<Utc>>,
    pub(crate) market: Vec<MarketWatch>,
    pub(crate) premiums: Vec<PremiumWatch>,
    pub(crate) exposure: Vec<ExposureWatch>,
}

impl BusinessAlertConfig {
    pub fn enabled(&self) -> bool {
        self.backtests_created_after.is_some()
            || !self.market.is_empty()
            || !self.premiums.is_empty()
            || !self.exposure.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if self.market.len() + self.premiums.len() + self.exposure.len() > MAX_WATCHES {
            return Err(
                "business_alerts supports at most 16 market, premium and exposure watches combined"
                    .into(),
            );
        }
        validate_market(&self.market)?;
        validate_options(&self.premiums, &self.exposure)?;
        Ok(())
    }
}

pub(crate) const BASIS_POINTS: u32 = 10_000;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarketWatch {
    pub(crate) source: String,
    pub(crate) product: String,
    pub(crate) instrument: String,
    pub(crate) channel: String,
    pub(crate) bar_seconds: u32,
    pub(crate) above: Option<String>,
    pub(crate) below: Option<String>,
    pub(crate) move_basis_points: Option<u32>,
    pub(crate) volume_multiple: Option<u32>,
}

impl MarketWatch {
    pub(crate) fn key(&self) -> Uuid {
        subject(&[
            "market-bar",
            &self.source,
            &self.product,
            &self.instrument,
            &self.channel,
        ])
    }
}

fn validate_market(watches: &[MarketWatch]) -> Result<(), ConfigError> {
    let mut seen = HashSet::new();
    for watch in watches {
        if !valid_token(&watch.source)
            || !valid_token(&watch.product)
            || !valid_token(&watch.channel)
            || !valid_instrument_id(&watch.instrument)
            || !(1..=3600).contains(&watch.bar_seconds)
            || watch
                .above
                .as_deref()
                .is_some_and(|raw| positive(raw).is_none())
            || watch
                .below
                .as_deref()
                .is_some_and(|raw| positive(raw).is_none())
            || watch
                .move_basis_points
                .is_some_and(|move_bps| !(1..=BASIS_POINTS).contains(&move_bps))
            || watch
                .volume_multiple
                .is_some_and(|multiple| !(2..=1000).contains(&multiple))
            || (watch.above.is_none()
                && watch.below.is_none()
                && watch.move_basis_points.is_none()
                && watch.volume_multiple.is_none())
            || !seen.insert(watch.key())
        {
            return Err("invalid or duplicate business_alerts market watch".into());
        }
        if let (Some(above), Some(below)) = (
            watch.above.as_deref().and_then(positive),
            watch.below.as_deref().and_then(positive),
        ) && above <= below
        {
            return Err("business_alerts market 'above' must exceed 'below'".into());
        }
    }
    Ok(())
}

pub(crate) fn positive(value: &str) -> Option<Decimal> {
    Decimal::from_str_exact(value)
        .ok()
        .filter(|value| *value > Decimal::ZERO)
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PremiumWatch {
    pub(crate) con_id: i32,
    pub(crate) minimum: String,
    pub(crate) source: PremiumSource,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PremiumSource {
    Observation {
        lookback_seconds: u32,
    },
    Verification {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    },
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExposureWatch {
    pub(crate) underlying: String,
}

fn validate_options(
    premiums: &[PremiumWatch],
    exposures: &[ExposureWatch],
) -> Result<(), ConfigError> {
    let mut contracts = HashSet::new();
    if premiums.iter().any(|watch| {
        watch.con_id <= 0
            || positive(&watch.minimum).is_none()
            || match watch.source {
                PremiumSource::Observation { lookback_seconds } => {
                    !(60..=3600).contains(&lookback_seconds)
                }
                PremiumSource::Verification { start, end } => {
                    start >= end
                        || start.timestamp_subsec_nanos() != 0
                        || end.timestamp_subsec_nanos() != 0
                }
            }
            || !contracts.insert(watch.con_id)
    }) {
        return Err("invalid or duplicate business_alerts premium watch".into());
    }
    let mut underlyings = HashSet::new();
    if exposures.iter().any(|watch| {
        !valid_instrument_id(&watch.underlying) || !underlyings.insert(watch.underlying.as_str())
    }) {
        return Err("invalid or duplicate business_alerts exposure watch".into());
    }
    Ok(())
}

pub(crate) fn subject(parts: &[&str]) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"web.business-alert.v1");
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut bytes: [u8; 16] = hash.finalize()[..16].try_into().expect("fixed hash length");
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
