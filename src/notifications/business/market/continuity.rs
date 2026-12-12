//! F1 positions belong to one instrument/channel, independently of product WAL positions.
use super::{Bar, Watch, parse_u64, positive};
use chrono::{DateTime, TimeDelta, Utc};
use finance_client::models::{
    ClosedBar, ConnectionState, Event, MarketMessage, Message, WalRecord,
};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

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
    /// Work on a copy. The caller commits this chain with the WAL cursor
    /// only after every resulting signal has been persisted for this watch.
    pub(super) fn pairs(
        &mut self,
        records: &[WalRecord],
        watch: &Watch,
        now: DateTime<Utc>,
    ) -> Option<Vec<(Bar, Bar)>> {
        let period = TimeDelta::seconds(i64::from(watch.bar_seconds));
        let mut prior = self.last.map(|(position, _)| position);
        let mut seen: HashMap<Position, &Event> = HashMap::new();
        let mut rejected = HashSet::new();
        let mut pairs = Vec::new();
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
                        None => self
                            .last
                            .filter(|(id, _)| *id == position)
                            .map(|(_, digest)| digest),
                    };
                    if let Some(digest) = known {
                        if evidence(event)? == digest {
                            continue;
                        }
                        rejected.insert(position);
                    }
                    self.previous = None;
                    continue;
                }
                if epoch != last.0 || last.1.checked_add(1) != Some(seq) {
                    self.previous = None;
                }
            }
            prior = Some(position);
            seen.insert(position, event);
            match event.message.as_ref() {
                Message::MessageOneOf3(_) | Message::MessageOneOf4(_) => self.previous = None,
                Message::MessageOneOf6(status)
                    if status.payload.state == ConnectionState::Disconnected =>
                {
                    self.previous = None;
                }
                Message::MessageOneOf2(correction)
                    if matches!(
                        correction.payload.replacement.as_ref(),
                        MarketMessage::MarketMessageOneOf(_)
                    ) =>
                {
                    let target = (
                        parse_u64(&correction.payload.target_epoch)?,
                        parse_u64(&correction.payload.target_seq)?,
                    );
                    rejected.insert(target);
                    if self.previous.is_some_and(|bar| bar.position == target) {
                        self.previous = None;
                    }
                }
                Message::MarketMessageOneOf(message) => {
                    let Some(current) = bar(event, &message.payload, period) else {
                        self.previous = None;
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
                    if let Some(previous) = self.previous
                        && previous.bar.opened + period == current.opened
                        && now - closed <= period * 2
                    {
                        pairs.push((previous, sample));
                    }
                    self.previous = Some(sample);
                }
                _ => {}
            }
        }
        if let Some(position) = prior
            && let Some(event) = seen.get(&position)
        {
            self.last = Some((position, evidence(event)?));
        }
        // A correction or conflicting repeat later in the same page can
        // invalidate either side of a crossing before it reaches the outbox.
        Some(
            pairs
                .into_iter()
                .filter(|(a, b)| !rejected.contains(&a.position) && !rejected.contains(&b.position))
                .map(|(a, b)| (a.bar, b.bar))
                .collect(),
        )
    }
}
