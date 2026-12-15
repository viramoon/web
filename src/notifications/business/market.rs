mod continuity;

use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
};

use chrono::{DateTime, TimeDelta, Utc};
use finance_client::{apis::market_read_api, models::WalRecord};
use rust_decimal::Decimal;
use uuid::Uuid;

use super::{Rules, emit, permitted, signal};
use crate::notifications::model::Condition;
use crate::{
    AppState,
    config::business_alerts::{BASIS_POINTS, MarketWatch as Watch, positive},
    market_reads::{checked_wal_page_end, event_version_matches},
    market_types::parse_u64,
};

const PAGE_SIZE: u64 = 4096;
const MAX_PENDING: u64 = 8 * PAGE_SIZE;
impl Watch {
    fn conditions(&self) -> impl Iterator<Item = Condition> {
        [
            self.above.as_ref().map(|_| Condition::PriceBreakout),
            self.below.as_ref().map(|_| Condition::PriceBreakdown),
            self.move_basis_points.map(|_| Condition::RapidPriceMove),
            self.volume_multiple.map(|_| Condition::VolumeSpike),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Copy)]
struct Bar {
    opened: DateTime<Utc>,
    close: Decimal,
    volume: Decimal,
}

struct Observation {
    previous: Option<Bar>,
    current: Bar,
}

// Compare scaled, nonnegative 96-bit decimal coefficients exactly. The
// configured multipliers fit in 16 bits, so each product fits in u128.
fn scaled_cmp(a: Decimal, a_factor: u32, b: Decimal, b_factor: u32) -> Ordering {
    let scale = a.scale().max(b.scale());
    let coefficient = |value: Decimal, factor: u32| {
        let scaled = (value.mantissa() as u128) * u128::from(factor);
        if scaled == 0 {
            "0".to_owned()
        } else {
            scaled.to_string() + &"0".repeat((scale - value.scale()) as usize)
        }
    };
    let a = coefficient(a, a_factor);
    let b = coefficient(b, b_factor);
    a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
}

// A valid close can confirm a return to the configured level on its own.
// A new crossing always needs a consecutive, trustworthy pair.
fn price_levels(watch: &Watch, previous: Option<Bar>, current: Bar) -> Vec<(Condition, bool)> {
    let mut signals = Vec::with_capacity(4);
    if let Some(level) = watch.above.as_deref().and_then(positive)
        && (current.close <= level || previous.is_some_and(|bar| bar.close <= level))
    {
        signals.push((Condition::PriceBreakout, current.close > level));
    }
    if let Some(level) = watch.below.as_deref().and_then(positive)
        && (current.close >= level || previous.is_some_and(|bar| bar.close >= level))
    {
        signals.push((Condition::PriceBreakdown, current.close < level));
    }
    signals
}

fn evaluate(watch: &Watch, previous: Bar, current: Bar) -> Vec<(Condition, bool)> {
    let mut signals = price_levels(watch, Some(previous), current);
    if let Some(points) = watch.move_basis_points {
        let up = scaled_cmp(
            current.close,
            BASIS_POINTS,
            previous.close,
            BASIS_POINTS + points,
        );
        let down = scaled_cmp(
            current.close,
            BASIS_POINTS,
            previous.close,
            BASIS_POINTS - points,
        );
        signals.push((Condition::RapidPriceMove, up.is_ge() || down.is_le()));
    }
    if let Some(multiple) = watch
        .volume_multiple
        .filter(|_| previous.volume > Decimal::ZERO)
    {
        signals.push((
            Condition::VolumeSpike,
            scaled_cmp(current.volume, 1, previous.volume, multiple).is_ge(),
        ));
    }
    signals
}

#[derive(Default)]
pub(super) struct Bars(HashMap<Uuid, Progress>);

#[derive(Default)]
struct Progress {
    position: Option<u64>,
    license: String,
    chain: continuity::Chain,
}

impl Progress {
    fn resume(&mut self, durable: u64, license: &str) -> u64 {
        if let Some(after) = self.position
            && self.license == license
            && after <= durable
            && durable - after <= MAX_PENDING
        {
            return after;
        }
        self.chain = continuity::Chain::default();
        self.license = license.to_owned();
        self.position = None;
        durable.saturating_sub(PAGE_SIZE)
    }
}

struct Product<'a> {
    source: &'a str,
    product: &'a str,
    license: &'a str,
}

enum Page {
    Retry,
    Denied,
    Ready { end: u64, records: Vec<WalRecord> },
}

impl Product<'_> {
    async fn read(&self, state: &AppState, after: u64, durable: u64) -> Page {
        let through = after.saturating_add(PAGE_SIZE).min(durable);
        let Ok(page) = state
            .finance
            .read_market(|cfg| async move {
                market_read_api::wal(
                    &cfg,
                    self.source,
                    self.product,
                    Some(&after.to_string()),
                    Some(&through.to_string()),
                    Some(PAGE_SIZE),
                )
                .await
            })
            .await
        else {
            return Page::Retry;
        };
        if !permitted(&page.access, self.source, self.product)
            || !page.access.record_local
            || page.access.license != self.license
        {
            return Page::Denied;
        }
        let Some(end) = checked_wal_page_end(&page, after, Some(through), PAGE_SIZE) else {
            return Page::Retry;
        };
        if page.records.iter().any(|row| {
            row.event.source != self.source
                || row.event.product != self.product
                || row.event.license != self.license
                || !event_version_matches(&row.event)
        }) {
            return Page::Retry;
        }
        Page::Ready {
            end,
            records: page.records,
        }
    }
}

impl Bars {
    pub(super) async fn poll(
        &mut self,
        state: &AppState,
        rules: &Rules,
        watches: &[Watch],
        now: DateTime<Utc>,
    ) {
        let mut products = BTreeMap::new();
        for watch in watches {
            let generic = rules.contains_key(&Condition::MarketAnomaly)
                && (watch.move_basis_points.is_some() || watch.volume_multiple.is_some());
            if generic || watch.conditions().any(|cond| rules.contains_key(&cond)) {
                products
                    .entry((&watch.source, &watch.product))
                    .or_insert_with(Vec::new)
                    .push(watch);
            }
        }
        for ((source, product), watches) in products {
            let Ok(mark) = state
                .finance
                .read_market(|cfg| async move {
                    market_read_api::watermarks(&cfg, source, product).await
                })
                .await
            else {
                continue;
            };
            if !permitted(&mark.access, source, product) || !mark.access.record_local {
                for watch in watches {
                    self.0.remove(&watch.key());
                }
                continue;
            }
            let Some(durable) = parse_u64(&mark.watermarks.local_durable) else {
                continue;
            };
            // Progress differs after a short page, a newly enabled rule or
            // a storage failure. Only identical read windows can share a page.
            let mut groups = BTreeMap::new();
            for watch in watches {
                let key = watch.key();
                let progress = self.0.entry(key).or_default();
                let after = progress.resume(durable, &mark.access.license);
                if after < durable {
                    groups
                        .entry(after)
                        .or_insert_with(Vec::new)
                        .push((key, watch));
                }
            }
            let product = Product {
                source,
                product,
                license: &mark.access.license,
            };
            for (after, group) in groups {
                let (end, records) = match product.read(state, after, durable).await {
                    Page::Ready { end, records } => (end, records),
                    Page::Retry => continue,
                    Page::Denied => {
                        for (key, _) in group {
                            self.0.entry(key).or_default().chain = continuity::Chain::default();
                        }
                        continue;
                    }
                };
                for (key, watch) in group {
                    let progress = self.0.entry(key).or_default();
                    let mut chain = progress.chain.clone();
                    let Some(observations) = chain.observations(&records, watch, now) else {
                        continue;
                    };
                    if publish(state, rules, watch, key, observations).await {
                        progress.position = Some(end);
                        progress.chain = chain;
                    }
                }
            }
        }
    }
}

async fn publish(
    state: &AppState,
    rules: &Rules,
    watch: &Watch,
    key: Uuid,
    observations: Vec<Observation>,
) -> bool {
    let period = TimeDelta::seconds(i64::from(watch.bar_seconds));
    for Observation { previous, current } in observations {
        let signals = match previous {
            Some(previous) => evaluate(watch, previous, current),
            None => price_levels(watch, None, current),
        };
        let anomaly = signals
            .iter()
            .filter(|(condition, _)| {
                matches!(
                    condition,
                    Condition::RapidPriceMove | Condition::VolumeSpike
                )
            })
            .map(|(_, active)| *active);
        let abnormal = generic_anomaly(anomaly, watch);
        for (condition, active) in signals
            .into_iter()
            .chain(abnormal.map(|active| (Condition::MarketAnomaly, active)))
        {
            if !emit(
                state,
                rules,
                signal(condition, key, current.opened + period, active),
            )
            .await
            {
                return false;
            }
        }
    }
    true
}

fn generic_anomaly(candidates: impl Iterator<Item = bool>, watch: &Watch) -> Option<bool> {
    let expected = usize::from(watch.move_basis_points.is_some())
        + usize::from(watch.volume_multiple.is_some());
    let mut observed = 0;
    for triggered in candidates {
        if triggered {
            return Some(true);
        }
        observed += 1;
    }
    (expected > 0 && expected == observed).then_some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BusinessAlertConfig;

    #[test]
    fn alerts_on_exact_crossings_and_ratios_without_rounded_products() {
        let watch: Watch = serde_yaml::from_str(
            "source: synthetic\nproduct: test\ninstrument: TEST.SYNTH\nchannel: bars-1m\nbar_seconds: 60\nabove: '101'\nbelow: '99'\nmove_basis_points: 100\nvolume_multiple: 2\n",
        ).unwrap();
        BusinessAlertConfig {
            market: vec![watch.clone()],
            ..BusinessAlertConfig::default()
        }
        .validate()
        .unwrap();
        let make_bar = |close, volume| Bar {
            opened: DateTime::UNIX_EPOCH,
            close: positive(close).unwrap(),
            volume: positive(volume).unwrap(),
        };
        let base = make_bar("100", "100000000000000.000000000001");
        let pending = make_bar("100.999999999999999999999", "200000000000000.000000000001");
        let exact = make_bar("101", "200000000000000.000000000002");
        let crossed = make_bar("101.000000000000000000001", "1");
        assert!(evaluate(&watch, base, pending).iter().all(|(_, hit)| !*hit));
        assert!(evaluate(&watch, base, exact).contains(&(Condition::RapidPriceMove, true)));
        assert!(evaluate(&watch, base, exact).contains(&(Condition::VolumeSpike, true)));
        assert!(evaluate(&watch, exact, crossed).contains(&(Condition::PriceBreakout, true)));
        let lower = make_bar("98.999999999999999999999", "1");
        assert!(evaluate(&watch, base, lower).contains(&(Condition::PriceBreakdown, true)));
        assert!(evaluate(&watch, base, lower).contains(&(Condition::RapidPriceMove, true)));
        assert_eq!(generic_anomaly([false].into_iter(), &watch), None);
        assert_eq!(generic_anomaly([true].into_iter(), &watch), Some(true));
    }
}
