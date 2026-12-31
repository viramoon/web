use super::*;
use finance_client::models::{
    self, BookDelta, BookSnapshot, BookUpdate, ConnectionState, Event, MarketMessageOneOf2,
    MarketMessageOneOf3, market_message_one_of_2, market_message_one_of_3,
};

fn query() -> WindowQuery {
    serde_json::from_value(serde_json::json!({
        "instrument_id": "SYNTH.XNYS", "source": "synthetic", "product": "book", "channel": "depth"
    }))
    .unwrap()
}

fn record(seq: u64, venue_instrument: &str, message: Message) -> WalRecord {
    WalRecord::new(
        Event {
            venue: "XNYS".into(),
            instrument_id: venue_instrument.into(),
            channel: "depth".into(),
            epoch: "1".into(),
            seq: seq.to_string(),
            message: Box::new(message),
            ..Event::default()
        },
        "1".into(),
        seq.to_string(),
    )
}

fn snapshot(seq: u64, venue_instrument: &str) -> WalRecord {
    record(
        seq,
        venue_instrument,
        Message::MarketMessageOneOf2(Box::new(MarketMessageOneOf2::new(
            market_message_one_of_2::Kind::Snapshot,
            BookSnapshot::new(
                vec![BookLevel::new("10.05".into(), "1.000".into())],
                vec![BookLevel::new("10.00".into(), "3.200".into())],
            ),
        ))),
    )
}

fn delta(seq: u64, venue_instrument: &str) -> WalRecord {
    record(
        seq,
        venue_instrument,
        Message::MarketMessageOneOf3(Box::new(MarketMessageOneOf3::new(
            market_message_one_of_3::Kind::Delta,
            BookDelta::new(vec![
                BookUpdate::new("10.000".into(), "0.000".into(), BookSide::Bid),
                BookUpdate::new("10.05".into(), "2.1000".into(), BookSide::Ask),
            ]),
        ))),
    )
}

fn status(seq: u64, state: ConnectionState) -> WalRecord {
    record(
        seq,
        "SYNTH.XNYS",
        Message::MessageOneOf6(Box::new(models::MessageOneOf6::new(
            models::message_one_of_6::Kind::Status,
            models::Status::new(state),
        ))),
    )
}

#[test]
fn connection_recovery_alone_cannot_restore_an_old_quote() {
    let instrument = "SYNTH.XNYS";
    for state in [ConnectionState::Degraded, ConnectionState::Disconnected] {
        let page = [
            snapshot(1, instrument),
            status(2, ConnectionState::Connected),
            status(3, state),
            status(4, ConnectionState::Connected),
            delta(5, instrument),
            snapshot(6, instrument),
        ];
        let read = |end| FoldedBook::read(&query(), &page[..end]).ok().unwrap();
        assert_eq!(read(2).observation.unwrap().seq, "1");
        for end in 3..=5 {
            let lost = read(end);
            assert!(matches!(lost.state(), BookState::SnapshotRequired));
            assert!(lost.levels.is_none());
        }
        let renewed = read(6);
        assert!(matches!(renewed.state(), BookState::Observed));
        assert_eq!(renewed.observation.unwrap().seq, "6");
        assert_eq!(
            renewed.levels.unwrap().into_quote().0.unwrap().price,
            "10.00"
        );
    }
}

#[test]
fn single_level_snapshots_replace_both_sides_and_validate_every_entry() {
    let mut page: Vec<_> = (1..=126).map(|seq| snapshot(seq, "SYNTH.XNYS")).collect();
    page.push(depth(127, vec![], levels_at(&["12.0100"])));
    let book = FoldedBook::read(&query(), &page).ok().unwrap();
    let (bid, ask) = book.levels.unwrap().into_quote();
    assert!(bid.is_none());
    assert_eq!(ask.unwrap().price, "12.0100");
    page.push(depth(128, vec![], vec![]));
    let empty = FoldedBook::read(&query(), &page).ok().unwrap();
    assert!(matches!(empty.state(), BookState::Observed));
    assert_eq!(empty.levels.unwrap().into_book(), (vec![], vec![]));

    for (price, quantity) in [("01", "1"), ("12", "0.000"), ("12", "-1")] {
        page[1] = depth(
            2,
            vec![BookLevel::new(price.into(), quantity.into())],
            vec![],
        );
        assert!(matches!(
            FoldedBook::read(&query(), &page),
            Err(MarketReadError::InvalidResponse)
        ));
    }
}

#[test]
fn book_uses_exact_decimal_keys_and_does_not_mix_instruments() {
    let instrument = "SYNTH.XNYS";
    let query = query();
    let page = [
        snapshot(1, instrument),
        snapshot(99, "OTHER.XNYS"),
        delta(2, instrument),
    ];
    let book = FoldedBook::read(&query, &page).ok().unwrap();
    assert!(matches!(book.state(), BookState::Observed));
    let levels = book.levels.unwrap();
    assert!(levels.bids.is_empty());
    assert_eq!(levels.asks.first_key_value().unwrap().1.quantity, "2.1000");
    assert_eq!(book.observation.unwrap().seq, "2");
}

#[test]
fn book_drops_last_snapshot_on_sequence_gap_and_recovers_only_from_snapshot() {
    let instrument = "SYNTH.XNYS";
    let query = query();
    let page = [snapshot(1, instrument), delta(3, instrument)];
    let lost = FoldedBook::read(&query, &page).ok().unwrap();
    assert!(matches!(lost.state(), BookState::SnapshotRequired));
    assert!(lost.levels.is_none());
    let recovered = [delta(3, instrument), snapshot(5, instrument)];
    let available = FoldedBook::read(&query, &recovered).ok().unwrap();
    assert!(matches!(available.state(), BookState::Observed));
    assert_eq!(available.observation.unwrap().seq, "5");
}

#[test]
fn book_reset_clears_old_levels_even_without_a_followup_delta() {
    let instrument = "SYNTH.XNYS";
    let query = query();
    let reset = record(
        2,
        instrument,
        Message::MessageOneOf4(Box::new(models::MessageOneOf4::new(
            models::message_one_of_4::Kind::Reset,
            models::Reset::new("synthetic_reset".into()),
        ))),
    );
    let page = [snapshot(1, instrument), reset];
    let book = FoldedBook::read(&query, &page).ok().unwrap();
    assert!(matches!(book.state(), BookState::SnapshotRequired));
    assert!(book.levels.is_none());
}

#[test]
fn book_conflicting_or_regressed_snapshots_cannot_restore_synchronization() {
    let instrument = "SYNTH.XNYS";
    let query = query();
    let mut conflicting = snapshot(2, instrument);
    let Message::MarketMessageOneOf2(changed) = conflicting.event.message.as_mut() else {
        unreachable!();
    };
    changed.payload.bids[0].quantity = "4.00".into();
    let conflict = [snapshot(2, instrument), conflicting, delta(3, instrument)];
    let book = FoldedBook::read(&query, &conflict).ok().unwrap();
    assert!(matches!(book.state(), BookState::SnapshotRequired));
    assert!(book.levels.is_none());

    let mut current = snapshot(2, instrument);
    current.event.epoch = "2".into();
    let regained_old_epoch = [current, snapshot(99, instrument), snapshot(100, instrument)];
    let book = FoldedBook::read(&query, &regained_old_epoch).ok().unwrap();
    assert!(matches!(book.state(), BookState::SnapshotRequired));
    assert!(book.levels.is_none());
}

fn levels_at(prices: &[&str]) -> Vec<BookLevel> {
    prices
        .iter()
        .map(|price| BookLevel::new((*price).into(), "1.0000".into()))
        .collect()
}

fn depth(seq: u64, bids: Vec<BookLevel>, asks: Vec<BookLevel>) -> WalRecord {
    record(
        seq,
        "SYNTH.XNYS",
        Message::MarketMessageOneOf2(Box::new(MarketMessageOneOf2::new(
            market_message_one_of_2::Kind::Snapshot,
            BookSnapshot::new(asks, bids),
        ))),
    )
}

#[test]
fn quote_matches_ordered_depth_and_keeps_the_last_accepted_observation() {
    let initial = depth(
        1,
        levels_at(&["9.80", "10.00", "9.9"]),
        levels_at(&["11", "10.0500", "10.300"]),
    );
    let mut change = delta(2, "SYNTH.XNYS");
    let Message::MarketMessageOneOf3(updates) = change.event.message.as_mut() else {
        unreachable!();
    };
    updates.payload.updates.push(BookUpdate::new(
        "9.9000".into(),
        "3.400".into(),
        BookSide::Bid,
    ));
    change.event.exchange_ts = Some("100".into());
    change.event.receive_ts = "101".into();
    let mut repeat = change.clone();
    repeat.position = "3".into();
    repeat.event.exchange_ts = None;
    repeat.event.receive_ts = "102".into();
    let page = [initial, change, repeat];
    let read = || FoldedBook::read(&query(), &page).ok().unwrap();
    let full = read();
    let observed = full.observation.unwrap();
    assert_eq!(observed.position, "2");
    assert_eq!(observed.exchange_ts.as_deref(), Some("100"));
    assert_eq!(observed.receive_ts, "101");
    let (bids, asks) = full.levels.unwrap().into_book();
    assert_eq!(bids.len(), 2);
    assert_eq!(bids[0], BookLevel::new("9.9000".into(), "3.400".into()));
    assert_eq!(bids[1].price, "9.80");
    assert_eq!(asks.len(), 3);
    assert_eq!(asks[0], BookLevel::new("10.05".into(), "2.1000".into()));
    assert_eq!(asks[1].price, "10.300");
    assert_eq!(asks[2].price, "11");
    let (bid, ask) = read().levels.unwrap().into_quote();
    assert_eq!(bid.as_ref(), bids.first());
    assert_eq!(ask.as_ref(), asks.first());
}

#[test]
fn rejects_bad_snapshot_levels_even_when_replaced_by_a_later_snapshot() {
    for (price, quantity) in [
        ("10.0", "1"), // Decimal duplicate of 10.00 on the same side.
        ("01", "1"),
        ("12.", "1"),
        ("+1", "1"),
        ("11", "0.00"),
        ("11", "-0.1"),
        ("11", "1e2"),
        ("11", "12345678901234567890123456789"),
    ] {
        let mut bids = levels_at(&["10.00"]);
        bids.push(BookLevel::new(price.into(), quantity.into()));
        let page = [depth(1, bids, vec![]), snapshot(2, "SYNTH.XNYS")];
        assert!(matches!(
            FoldedBook::read(&query(), &page),
            Err(MarketReadError::InvalidResponse)
        ));
    }
}

#[test]
fn each_side_can_hold_the_limit_but_an_extra_distinct_price_is_rejected() {
    let side = |start: usize| {
        (start..start + MAX_BOOK_LEVELS)
            .map(|n| BookLevel::new(n.to_string(), "1".into()))
            .collect()
    };
    let mut page = vec![depth(1, side(1), side(1 + MAX_BOOK_LEVELS))];
    let (bid, ask) = FoldedBook::read(&query(), &page)
        .ok()
        .unwrap()
        .levels
        .unwrap()
        .into_quote();
    assert_eq!(bid.unwrap().price, MAX_BOOK_LEVELS.to_string());
    assert_eq!(ask.unwrap().price, (1 + MAX_BOOK_LEVELS).to_string());
    let update = |seq, price: &str| {
        let one = BookUpdate::new(price.into(), "2.0".into(), BookSide::Bid);
        record(
            seq,
            "SYNTH.XNYS",
            Message::MarketMessageOneOf3(Box::new(MarketMessageOneOf3::new(
                market_message_one_of_3::Kind::Delta,
                BookDelta::new(vec![one]),
            ))),
        )
    };
    page.push(update(2, "1.00"));
    assert!(FoldedBook::read(&query(), &page).is_ok());
    page.push(update(3, "1.01"));
    assert!(matches!(
        FoldedBook::read(&query(), &page),
        Err(MarketReadError::InvalidResponse)
    ));
}

#[test]
fn full_wal_window_projects_the_last_updates_after_repeated_deletions() {
    let side = |start: i32| {
        (start..start + 20)
            .map(|price| BookLevel::new(price.to_string(), "1".into()))
            .collect()
    };
    let mut page = vec![depth(1, side(980), side(1001))];
    for seq in 2..=128 {
        let mut updates = Vec::with_capacity(8);
        for offset in 1_i32..=4 {
            for (side, price) in [
                (BookSide::Bid, 1000 - offset),
                (BookSide::Ask, 1000 + offset),
            ] {
                let quantity = if seq % 23 == 0 {
                    "0.0000".into()
                } else {
                    format!("{seq}.{offset:04}")
                };
                updates.push(BookUpdate::new(price.to_string(), quantity, side));
            }
        }
        page.push(record(
            seq,
            "SYNTH.XNYS",
            Message::MarketMessageOneOf3(Box::new(MarketMessageOneOf3::new(
                market_message_one_of_3::Kind::Delta,
                BookDelta::new(updates),
            ))),
        ));
    }
    let observed = FoldedBook::read(&query(), &page).ok().unwrap();
    assert_eq!(observed.observation.unwrap().seq, "128");
    let (bids, asks) = observed.levels.unwrap().into_book();
    assert_eq!((bids.len(), asks.len()), (20, 20));
    for side in [bids, asks] {
        assert_eq!(side[0].quantity, "128.0001");
        assert_eq!(side[3].quantity, "128.0004");
        assert_eq!(side[4].quantity, "1");
    }
}
