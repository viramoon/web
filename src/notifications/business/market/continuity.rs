//! F1 positions belong to one instrument/channel, independently of product WAL positions.
use super::{Bar, Observation, PAGE_SIZE, Watch, parse_u64, positive};
use chrono::{DateTime, TimeDelta, Utc};
use finance_client::models::{
    ClosedBar, ConnectionState, Event, MarketMessage, Message, WalRecord,
};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};

type Position = (u64, u64);

#[derive(Clone, Copy)]
struct Sample {
    position: Position,
    bar: Bar,
}

#[derive(Clone, Default)]
pub(super) struct Chain {
    last: Option<(Position, [u8; 32])>,
    previous: Option<Sample>,
    // Consecutive positions from the baseline up to (excluding) last.
    // Retain at most one page of digests, even on a feed of only heartbeats.
    trail: Vec<[u8; 32]>,
}

// The partition and license are checked before scanning. Only the receipt
// clock may change on replay. Retain a digest, not an entire event payload.
fn evidence(event: &Event) -> Option<[u8; 32]> {
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            &event.asset_kind,
            &event.venue,
            &event.schema_version,
            &event.cursor,
            &event.revision,
            &event.native_id,
            &event.exchange_ts,
            &event.first_available_ts,
            &event.message,
        ),
    )
    .ok()?;
    Some(digest.finalize().into())
}

fn utc(raw: &str) -> Option<DateTime<Utc>> {
    Some(DateTime::from_timestamp_nanos(
        parse_u64(raw)?.try_into().ok()?,
    ))
}

fn bar(event: &Event, row: &ClosedBar, period: TimeDelta) -> Option<Bar> {
    let opened = utc(&row.open_ts)?;
    let exchange = utc(event.exchange_ts.as_deref()?)?;
    let close = positive(&row.close)?;
    let open = Decimal::from_str_exact(&row.open).ok()?;
    let low = Decimal::from_str_exact(&row.low).ok()?;
    let high = Decimal::from_str_exact(&row.high).ok()?;
    let volume = Decimal::from_str_exact(&row.volume).ok()?;
    (event.revision == "0"
        && opened < exchange
        && exchange <= opened + period
        && low <= open.min(close)
        && high >= open.max(close)
        && volume >= Decimal::ZERO)
        .then_some(Bar {
            opened,
            close,
            volume,
        })
}

impl Chain {
    fn retained(&self, position: Position) -> Option<[u8; 32]> {
        if let Some((id, digest)) = self.last
            && position == id
        {
            return Some(digest);
        }
        let (epoch, first) = self.previous?.position;
        if position.0 != epoch {
            return None;
        }
        let offset = usize::try_from(position.1.checked_sub(first)?).ok()?;
        self.trail.get(offset).copied()
    }

    fn remember(
        &mut self,
        previous: Option<Sample>,
        last: Option<Position>,
        seen: &HashMap<Position, &Event>,
    ) -> Option<()> {
        if previous.map(|p| p.position) != self.previous.map(|p| p.position) {
            self.trail.clear();
        }
        if let Some(sample) = previous {
            let (epoch, first) = sample.position;
            let count = last?.1.checked_sub(first)?.min(PAGE_SIZE);
            for offset in self.trail.len() as u64..count {
                let id = (epoch, first + offset);
                let digest = match seen.get(&id) {
                    Some(event) => evidence(event)?,
                    None => self.last.filter(|(position, _)| *position == id)?.1,
                };
                self.trail.push(digest);
            }
        }
        if let Some(position) = last
            && let Some(event) = seen.get(&position)
        {
            self.last = Some((position, evidence(event)?));
        }
        self.previous = previous;
        Some(())
    }

    /// Work on a copy. The caller commits this chain with the WAL cursor
    /// only after every resulting signal has been persisted for this watch.
    pub(super) fn observations(
        &mut self,
        records: &[WalRecord],
        watch: &Watch,
        now: DateTime<Utc>,
    ) -> Option<Vec<Observation>> {
        let period = TimeDelta::seconds(i64::from(watch.bar_seconds));
        let mut prior = self.last.map(|(position, _)| position);
        // Keep the incoming digests intact until late repeats are checked.
        let mut previous = self.previous;
        let mut seen: HashMap<Position, &Event> = HashMap::new();
        let mut rejected = BTreeSet::new();
        let mut candidates = Vec::new();
        for record in records {
            let event = record.event.as_ref();
            if event.instrument_id != watch.instrument || event.channel != watch.channel {
                continue;
            }
            let epoch = parse_u64(&event.epoch).filter(|&value| value != 0)?;
            let seq = parse_u64(&event.seq)?;
            let position = (epoch, seq);
            if let Some(last) = prior {
                if position <= last {
                    let known = match seen.get(&position) {
                        Some(other) => Some(evidence(other)?),
                        None => self.retained(position),
                    };
                    if let Some(digest) = known
                        && evidence(event)? == digest
                    {
                        continue;
                    }
                    // An unverifiable backstep cannot establish continuity.
                    rejected.insert(position);
                    previous = None;
                    continue;
                }
                if epoch != last.0 || last.1.checked_add(1) != Some(seq) {
                    previous = None;
                }
            }
            prior = Some(position);
            seen.insert(position, event);
            match event.message.as_ref() {
                Message::MessageOneOf3(_) | Message::MessageOneOf4(_) => previous = None,
                Message::MessageOneOf6(status)
                    if status.payload.state == ConnectionState::Disconnected =>
                {
                    previous = None;
                }
                Message::MessageOneOf2(correction) => {
                    let target = (
                        parse_u64(&correction.payload.target_epoch)?,
                        parse_u64(&correction.payload.target_seq)?,
                    );
                    // F1 revisions refer to an earlier position, possibly in an older epoch.
                    // Never retain a baseline from a page that contradicts this ordering.
                    if target.0 == 0 || target >= position || parse_u64(&event.revision)? == 0 {
                        return None;
                    }
                    if !matches!(
                        correction.payload.replacement.as_ref(),
                        MarketMessage::MarketMessageOneOf(_)
                    ) {
                        continue;
                    }
                    rejected.insert(target);
                    if previous.is_some_and(|bar| bar.position == target) {
                        previous = None;
                    }
                }
                Message::MarketMessageOneOf(message) => {
                    let Some(current) = bar(event, &message.payload, period) else {
                        previous = None;
                        continue;
                    };
                    let closed = current.opened + period;
                    if closed > now || utc(&event.first_available_ts)? > now {
                        return None;
                    }
                    let sample = Sample {
                        position,
                        bar: current,
                    };
                    if now - closed <= period * 2 {
                        let adjacent = previous.filter(|p| p.bar.opened + period == current.opened);
                        candidates.push((adjacent, sample));
                    }
                    previous = Some(sample);
                }
                _ => {}
            }
        }
        self.remember(previous, prior, &seen)?;
        // The close can confirm a return on its own. A crossing also needs
        // the previous bar and every intervening heartbeat to be trustworthy.
        Some(
            candidates
                .into_iter()
                .filter(|(_, current)| !rejected.contains(&current.position))
                .map(|(previous, current)| Observation {
                    previous: previous
                        .filter(|p| {
                            rejected
                                .range(p.position..current.position)
                                .next()
                                .is_none()
                        })
                        .map(|p| p.bar),
                    current: current.bar,
                })
                .collect(),
        )
    }
}
