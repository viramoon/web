use std::collections::HashMap;

use chrono::{DateTime, TimeDelta, Utc};
use finance_client::{
    apis::{market_options_analytics_api, market_options_flow_api},
    models::{
        DealerScenario, ExposureReport, FlowObservation, GammaFlip, ObservationEvidence,
        OptionExposureResponse, OptionFlowObservationPage, OptionFlowVerificationPage, TradeStatus,
    },
};
use rust_decimal::Decimal;

use super::{Rules, emit, permitted, signal, subject, timestamp};
use crate::{
    AppState,
    config::business_alerts::{ExposureWatch, PremiumSource, PremiumWatch, positive},
    notifications::model::Condition,
};

const EXPOSURE_CONDITIONS: [Condition; 3] = [
    Condition::GammaFlipTouch,
    Condition::CallWallTouch,
    Condition::PutWallTouch,
];
const PREMIUM_PAGE_SIZE: u64 = 100;
const PREMIUM_MAX_PAGES: usize = 8;

type VerificationWindow = (i32, DateTime<Utc>, DateTime<Utc>);

struct VerificationCursor {
    verified_at: DateTime<Utc>,
    offset: u64,
}

#[derive(Default)]
pub(super) struct Premiums(HashMap<VerificationWindow, VerificationCursor>);

impl Premiums {
    pub(super) async fn poll(
        &mut self,
        state: &AppState,
        rules: &Rules,
        watches: &[PremiumWatch],
        now: DateTime<Utc>,
    ) {
        if !rules.contains_key(&Condition::OptionPremiumSpike) {
            return;
        }
        'contract: for watch in watches {
            let Some(minimum) = positive(&watch.minimum) else {
                continue;
            };
            let (start, end) = match watch.source {
                PremiumSource::Observation { lookback_seconds } => {
                    (now - TimeDelta::seconds(i64::from(lookback_seconds)), now)
                }
                PremiumSource::Verification { start, end } if end <= now => (start, end),
                _ => continue,
            };
            // Only fixed verification windows have a stable offset between polls.
            let window = (watch.con_id, start, end);
            let mut offset = self.0.get(&window).map(|cursor| cursor.offset);
            for _ in 0..PREMIUM_MAX_PAGES {
                let Some(page) = premium_page(state, watch, start, end, offset).await else {
                    break;
                };
                if let Some(cursor) = self.0.get(&window)
                    && Some(cursor.verified_at) != page.verified_at
                {
                    // A replacement report can have different rows before this offset.
                    self.0.remove(&window);
                    offset = None;
                    continue;
                }
                for sample in page.samples {
                    if sample.premium < minimum || !(start..end).contains(&sample.observed) {
                        continue;
                    }
                    let mut event = signal(Condition::OptionPremiumSpike, sample.key, now, true);
                    event.window_start = sample.observed;
                    if !emit(state, rules, event).await {
                        continue 'contract;
                    }
                }
                match page.next_offset {
                    Some(next) if next > offset.unwrap_or(0) => {
                        offset = Some(next);
                        // Advance only after all signals on this page were persisted.
                        if let Some(verified_at) = page.verified_at {
                            self.0.insert(
                                window,
                                VerificationCursor {
                                    verified_at,
                                    offset: next,
                                },
                            );
                        }
                    }
                    None => {
                        self.0.remove(&window);
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
}

struct PremiumSample {
    key: uuid::Uuid,
    observed: DateTime<Utc>,
    premium: Decimal,
}

struct PremiumPage {
    verified_at: Option<DateTime<Utc>>,
    samples: Vec<PremiumSample>,
    next_offset: Option<u64>,
}

fn observed_premium(clue: &FlowObservation, con_id: i32) -> Option<PremiumSample> {
    if clue.con_id != con_id || clue.generation.is_empty() || clue.rule_version.is_empty() {
        return None;
    }
    let ObservationEvidence::ObservationEvidenceOneOf(observation) = clue.observation.as_ref()
    else {
        return None;
    };
    let premium = positive(
        observation
            .evidence
            .estimated_premium
            .as_ref()?
            .as_deref()?,
    )?;
    let observed = timestamp(&clue.observed_at)?;
    let key = subject(&[
        "observed-option-premium",
        &con_id.to_string(),
        &observed.to_rfc3339(),
        &clue.generation,
        &clue.rule_version,
        &observation.evidence.earlier_cumulative_volume.value,
        &observation.evidence.later_cumulative_volume.value,
    ]);
    Some(PremiumSample {
        key,
        observed,
        premium,
    })
}

async fn premium_page(
    state: &AppState,
    watch: &PremiumWatch,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    offset: Option<u64>,
) -> Option<PremiumPage> {
    let contract = watch.con_id as u32;
    let same_window = |con_id: i32, from: &str, through: &str, rows: usize| {
        con_id == watch.con_id
            && timestamp(from) == Some(start)
            && timestamp(through) == Some(end)
            && rows <= PREMIUM_PAGE_SIZE as usize
    };
    let (samples, next_offset, verified_at) = match watch.source {
        PremiumSource::Observation { .. } => {
            let page: OptionFlowObservationPage = state
                .finance
                .read_optional_market(|cfg| async move {
                    market_options_flow_api::observations(
                        &cfg,
                        contract,
                        start.to_rfc3339(),
                        end.to_rfc3339(),
                        offset,
                        Some(PREMIUM_PAGE_SIZE),
                    )
                    .await
                })
                .await
                .ok()?;
            if !permitted(&page.access, "ibkr", "opra")
                || !same_window(page.con_id, &page.start, &page.end, page.items.len())
            {
                return None;
            }
            let as_of = timestamp(&page.as_of)?;
            let samples = page
                .items
                .iter()
                .filter_map(|item| observed_premium(&item.clue, watch.con_id))
                .filter(|sample| sample.observed <= as_of)
                .collect();
            (samples, page.next_offset, None)
        }
        PremiumSource::Verification { .. } => {
            let page: OptionFlowVerificationPage = state
                .finance
                .read_optional_market(|cfg| async move {
                    market_options_flow_api::verification(
                        &cfg,
                        contract,
                        start.to_rfc3339(),
                        end.to_rfc3339(),
                        offset,
                        Some(PREMIUM_PAGE_SIZE),
                    )
                    .await
                })
                .await
                .ok()?;
            if !permitted(&page.access, "ibkr", "opra-history")
                || !same_window(page.con_id, &page.start, &page.end, page.trades.len())
            {
                return None;
            }
            let samples = page
                .trades
                .iter()
                .filter_map(|verified| {
                    let trade = &verified.trade;
                    if verified.status != TradeStatus::Active || trade.occurrence == 0 {
                        return None;
                    }
                    let premium = positive(verified.premium.as_ref()?.as_deref()?)?;
                    let observed = timestamp(&trade.row.occurred_at)?;
                    let key = subject(&[
                        "verified-option-premium",
                        &watch.con_id.to_string(),
                        &observed.to_rfc3339(),
                        &trade.occurrence.to_string(),
                    ]);
                    Some(PremiumSample {
                        key,
                        observed,
                        premium,
                    })
                })
                .collect();
            (
                samples,
                page.next_offset,
                Some(timestamp(&page.verified_at)?),
            )
        }
    };
    Some(PremiumPage {
        verified_at,
        samples,
        next_offset,
    })
}

type Level = (Decimal, Decimal);

struct Snapshot {
    spot: Decimal,
    observed: DateTime<Utc>,
    levels: [Option<Vec<Level>>; 3],
}

fn snapshot(report: &ExposureReport, now: DateTime<Utc>) -> Option<Snapshot> {
    let coverage = &report.all.coverage;
    let as_of = timestamp(&report.as_of)?;
    let observed = timestamp(&report.spot.observed_at)?;
    let limit = TimeDelta::seconds(i64::from(report.timing.max_spot_age_seconds));
    if report.scenario != DealerScenario::CallLongPutShort
        || coverage.partial
        || !coverage.universe_complete
        || coverage.valid_contracts == 0
        || observed > as_of
        || as_of > now
        || now - observed > limit
    {
        return None;
    }
    let spot = positive(&report.spot.value)?;
    let flip = match report.all.flip.as_ref() {
        GammaFlip::GammaFlipOneOf(_) => None,
        GammaFlip::GammaFlipOneOf1(_) => Some(Vec::new()),
        GammaFlip::GammaFlipOneOf2(result) => result
            .crossings
            .iter()
            .map(|crossing| {
                let lower = positive(&crossing.lower_spot)?;
                let upper = positive(&crossing.upper_spot)?;
                (lower <= upper).then_some((lower, upper))
            })
            .collect(),
    };
    let wall = |wall: &Option<Option<Box<finance_client::models::Wall>>>| {
        let price = positive(&wall.as_ref()?.as_ref()?.strike)?;
        Some(vec![(price, price)])
    };
    let walls = &report.all.walls;
    Some(Snapshot {
        spot,
        observed,
        levels: [
            flip,
            wall(&walls.largest_positive),
            wall(&walls.most_negative),
        ],
    })
}

fn touched(previous: Option<&Snapshot>, current: &Snapshot, index: usize) -> Option<bool> {
    let level = current.levels[index].as_ref()?;
    let previous_spot = previous
        .filter(|previous| previous.levels[index].as_ref() == Some(level))
        .map_or(current.spot, |previous| previous.spot);
    let low = previous_spot.min(current.spot);
    let high = previous_spot.max(current.spot);
    Some(
        level
            .iter()
            .any(|&(lower, upper)| low <= upper && lower <= high),
    )
}

#[derive(Default)]
pub(super) struct Exposure(HashMap<String, Snapshot>);

impl Exposure {
    pub(super) async fn poll(
        &mut self,
        state: &AppState,
        rules: &Rules,
        watches: &[ExposureWatch],
        now: DateTime<Utc>,
    ) {
        if !EXPOSURE_CONDITIONS
            .iter()
            .any(|condition| rules.contains_key(condition))
        {
            return;
        }
        for watch in watches {
            let response: Result<OptionExposureResponse, _> = state
                .finance
                .read_optional_market(|cfg| async move {
                    market_options_analytics_api::exposure(
                        &cfg,
                        &watch.underlying,
                        None,
                        Some("call_long_put_short"),
                    )
                    .await
                })
                .await;
            let Ok(response) = response else {
                continue;
            };
            if !permitted(&response.access, "ibkr", "opra")
                || response.report.underlying_id != watch.underlying
            {
                self.0.remove(&watch.underlying);
                continue;
            }
            let Some(current) = snapshot(&response.report, now) else {
                continue;
            };
            let window = TimeDelta::seconds(i64::from(response.report.timing.max_spot_age_seconds));
            let previous = self.0.get(&watch.underlying);
            if previous.is_some_and(|previous| previous.observed >= current.observed) {
                continue;
            }
            let previous =
                previous.filter(|previous| current.observed - previous.observed <= window);
            let key = subject(&["option-exposure", &watch.underlying]);
            let mut applied = true;
            for (index, condition) in EXPOSURE_CONDITIONS.into_iter().enumerate() {
                if let Some(touch) = touched(previous, &current, index)
                    && !emit(
                        state,
                        rules,
                        signal(condition, key, current.observed, touch),
                    )
                    .await
                {
                    applied = false;
                    break;
                }
            }
            if applied {
                self.0.insert(watch.underlying.clone(), current);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use finance_client::models::{
        ExposureView, FlipCrossing, GammaFlipOneOf2, ProductPolicy, Wall, gamma_flip_one_of_2,
    };

    #[test]
    fn touches_verified_flip_ranges_and_signed_walls_with_exact_spot() {
        let observed = "2026-05-01T12:00:00Z";
        let report = |value: &str| {
            let mut view = ExposureView::default();
            view.coverage.universe_complete = true;
            view.coverage.valid_contracts = 1;
            view.flip = Box::new(GammaFlip::GammaFlipOneOf2(Box::new(GammaFlipOneOf2::new(
                vec![FlipCrossing::new("99.1".into(), "99.2".into())],
                gamma_flip_one_of_2::Status::Crossings,
            ))));
            view.walls.largest_positive = Some(Some(Box::new(Wall::new(
                "1".into(),
                "100.00000000000001".into(),
            ))));
            view.walls.most_negative = Some(Some(Box::new(Wall::new("-1".into(), "90.1".into()))));
            let mut report = ExposureReport {
                scenario: DealerScenario::CallLongPutShort,
                all: Box::new(view),
                as_of: observed.into(),
                ..Default::default()
            };
            report.spot.value = value.into();
            report.spot.observed_at = observed.into();
            report.timing.max_spot_age_seconds = 30;
            report
        };

        let now = timestamp(observed).unwrap();
        let before = snapshot(&report("89.99"), now).unwrap();
        let flip = snapshot(&report("99.199999999999999999999"), now).unwrap();
        let outside = snapshot(&report("100.000000000000011"), now).unwrap();
        let wall = snapshot(&report("100.00000000000001"), now).unwrap();
        assert_eq!(touched(Some(&before), &flip, 2), Some(true));
        assert_eq!(touched(None, &flip, 0), Some(true));
        assert_eq!(touched(None, &outside, 1), Some(false));
        assert_eq!(touched(None, &wall, 1), Some(true));
        assert!(snapshot(&report("99.2"), now + TimeDelta::seconds(31)).is_none());
        let mut incomplete = report("99.2");
        incomplete.all.coverage.partial = true;
        assert!(snapshot(&incomplete, now).is_none());

        let display_only = ProductPolicy {
            source: "ibkr".into(),
            product: "opra".into(),
            license: "synthetic".into(),
            display_live: true,
            ..Default::default()
        };
        assert!(!permitted(&display_only, "ibkr", "opra"));
        assert!(permitted(
            &ProductPolicy {
                derive_non_display: true,
                ..display_only
            },
            "ibkr",
            "opra"
        ));
    }

    #[test]
    fn option_premium_requires_estimated_amount_and_contract_match() {
        let clue = FlowObservation {
            con_id: 1,
            generation: "synthetic-generation".into(),
            rule_version: "synthetic-rule".into(),
            observed_at: "2026-05-01T00:00:00Z".into(),
            observation: Box::new(ObservationEvidence::ObservationEvidenceOneOf(Box::new(
                finance_client::models::ObservationEvidenceOneOf {
                    evidence: Box::new(finance_client::models::VolumeIncrease {
                        estimated_premium: Some(Some("1000000.000000000000000001".into())),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let estimate = observed_premium(&clue, 1).unwrap();
        assert!(estimate.premium > positive("1000000.000000000000000000").unwrap());
        assert!(observed_premium(&clue, 2).is_none());
    }

    #[test]
    fn same_time_premium_increments_have_distinct_replayable_keys() {
        let key = |earlier: &str, later: &str| {
            let time = "2026-05-01T00:00:00Z";
            let mut observation = finance_client::models::ObservationEvidenceOneOf::default();
            let evidence = &mut observation.evidence;
            evidence.estimated_premium = Some(Some("10".into()));
            evidence.earlier_cumulative_volume.value = earlier.into();
            evidence.later_cumulative_volume.value = later.into();
            evidence.earlier_cumulative_volume.received_at = time.into();
            evidence.later_cumulative_volume.received_at = time.into();
            let clue = FlowObservation {
                con_id: 1,
                generation: "synthetic-generation".into(),
                rule_version: "synthetic-rule".into(),
                observed_at: time.into(),
                observation: Box::new(ObservationEvidence::ObservationEvidenceOneOf(Box::new(
                    observation,
                ))),
                ..Default::default()
            };
            observed_premium(&clue, 1).unwrap().key
        };
        assert_ne!(key("10", "11"), key("11", "12"));
        assert_eq!(key("10", "11"), key("10", "11"));
    }
}
