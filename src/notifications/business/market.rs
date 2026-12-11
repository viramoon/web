use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
};

use chrono::{DateTime, TimeDelta, Utc};
use finance_client::{
    apis::market_read_api,
    models::{Message, SchemaVersion, WalRecord},
};
use rust_decimal::Decimal;
use uuid::Uuid;

use super::{Rules, emit, permitted, signal};
use crate::notifications::model::Condition;
use crate::{
    AppState,
    config::business_alerts::{BASIS_POINTS, MarketWatch as Watch, positive},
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

fn bar(record: &WalRecord, watch: &Watch) -> Option<Bar> {
    let event = &record.event;
    if event.schema_version != SchemaVersion::Variant10
        || event.instrument_id != watch.instrument
        || event.channel != watch.channel
    {
        return None;
    }
    let Message::MarketMessageOneOf(message) = event.message.as_ref() else {
        return None;
    };
    let payload = &message.payload;
    let open_nanos: i64 = parse_u64(&payload.open_ts)?.try_into().ok()?;
    let volume = Decimal::from_str_exact(&payload.volume).ok()?;
    if volume < Decimal::ZERO {
        return None;
    }
    Some(Bar {
        opened: DateTime::from_timestamp_nanos(open_nanos),
        close: positive(&payload.close)?,
        volume,
    })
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

fn evaluate(watch: &Watch, previous: Bar, current: Bar) -> Vec<(Condition, bool)> {
    let mut signals = Vec::with_capacity(4);
    if let Some(level) = watch.above.as_deref().and_then(positive)
        && (current.close <= level || previous.close <= level)
    {
        signals.push((Condition::PriceBreakout, current.close > level));
    }
    if let Some(level) = watch.below.as_deref().and_then(positive)
        && (current.close >= level || previous.close >= level)
    {
        signals.push((Condition::PriceBreakdown, current.close < level));
    }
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

#[derive(Clone, Default)]
struct Progress {
    position: Option<u64>,
    license: String,
    previous: Option<Bar>,
}

impl Bars {
    pub(super) async fn poll(
        &mut self,
        state: &AppState,
        rules: &Rules,
        watches: &[Watch],
        now: DateTime<Utc>,
    ) {
        for watch in watches {
            let generic = rules.contains_key(&Condition::MarketAnomaly)
                && (watch.move_basis_points.is_some() || watch.volume_multiple.is_some());
            if !generic && !watch.conditions().any(|cond| rules.contains_key(&cond)) {
                continue;
            }
            let key = watch.key();
            let progress = self.0.entry(key).or_default();
            if let Some(next) = read(state, rules, watch, key, progress.clone(), now).await {
                *progress = next;
            }
        }
    }
}

async fn read(
    state: &AppState,
    rules: &Rules,
    watch: &Watch,
    key: Uuid,
    mut progress: Progress,
    now: DateTime<Utc>,
) -> Option<Progress> {
    let mark = state
        .finance
        .read_market(|cfg| async move {
            market_read_api::watermarks(&cfg, &watch.source, &watch.product).await
        })
        .await
        .ok()?;
    if !permitted(&mark.access, &watch.source, &watch.product) || !mark.access.record_local {
        return Some(Progress::default());
    }
    let durable = parse_u64(&mark.watermarks.local_durable)?;
    let previous_position = progress.position.filter(|&after| {
        mark.access.license == progress.license
            && after <= durable
            && durable - after <= MAX_PENDING
    });
    let after = previous_position.unwrap_or_else(|| durable.saturating_sub(PAGE_SIZE));
    if previous_position.is_none() {
        progress.previous = None;
    }
    progress.license = mark.access.license;
    if durable == after {
        return Some(progress);
    }

    let page_end = after.saturating_add(PAGE_SIZE).min(durable);
    let page = state
        .finance
        .read_market(|cfg| async move {
            market_read_api::wal(
                &cfg,
                &watch.source,
                &watch.product,
                Some(&after.to_string()),
                Some(&page_end.to_string()),
                Some(PAGE_SIZE),
            )
            .await
        })
        .await
        .ok()?;
    if !permitted(&page.access, &watch.source, &watch.product)
        || !page.access.record_local
        || page.access.license != progress.license
        || parse_u64(&page.through)? != page_end
        || parse_u64(&page.durable_through)? < page_end
        || page.next_after.is_some()
        || page.records.len() as u64 != page_end - after
        || page.records.iter().enumerate().any(|(index, row)| {
            parse_u64(&row.position) != Some(after + index as u64 + 1)
                || row.event.source != watch.source
                || row.event.product != watch.product
                || row.event.license != progress.license
                || !crate::market_reads::event_version_matches(&row.event)
        })
    {
        return None;
    }

    let mut samples = BTreeMap::new();
    for sample in page.records.iter().filter_map(|record| bar(record, watch)) {
        samples.insert(sample.opened, sample);
    }
    let period = TimeDelta::seconds(i64::from(watch.bar_seconds));
    for (_, current) in samples {
        let closed = current.opened + period;
        if closed > now {
            return None;
        }
        if progress
            .previous
            .is_some_and(|previous| current.opened <= previous.opened)
        {
            continue;
        }
        if let Some(previous) = progress.previous
            && previous.opened + period == current.opened
            && now - closed <= period * 2
        {
            let signals = evaluate(watch, previous, current);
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
                if !emit(state, rules, signal(condition, key, closed, active)).await {
                    return None;
                }
            }
        }
        progress.previous = Some(current);
    }
    progress.position = Some(page_end);
    Some(progress)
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
