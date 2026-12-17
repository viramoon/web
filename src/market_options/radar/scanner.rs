//! Only display discovery data consistent with the requested filters, broker
//! grant and session. The broker's ranking conveys no underlying quote.
use super::*;
use finance_client::models::{BoardState, RadarGroup, RadarHit, RadarScanner};
use std::collections::HashMap;

fn valid_hit(h: &RadarHit, max: u32) -> bool {
    let prev = opt(&h.previous_rank);
    (1..=max).contains(&h.rank)
        && (1..=65535).contains(&h.streak)
        && (h.streak == 1) == prev.is_none()
        && prev.is_none_or(|n| (1..=max).contains(n))
}

// The three disjoint groups are waiting, selected without a live quote,
// and live. A count in one group cannot cover a deficit in another.
#[derive(Default, Clone, Copy)]
struct Coverage {
    matched: u32,
    selected: u32,
    live: u32,
}
impl Coverage {
    fn record(&mut self, selected: bool, live: bool) {
        self.matched += 1;
        self.selected += u32::from(selected);
        self.live += u32::from(live);
    }
    fn fits(self, matched: u32, selected: u32, live: u32) -> bool {
        self.live <= self.selected
            && self.selected <= self.matched
            && self.live <= live
            && self.selected - self.live <= selected - live
            && self.matched - self.selected <= matched - selected
    }
    fn scoped(self, scope: RadarScope) -> Option<u64> {
        Some(u64::from(match scope {
            RadarScope::All => self.matched,
            RadarScope::Selected => self.selected,
            RadarScope::Waiting => self.matched - self.selected,
            RadarScope::Live => self.live,
            _ => return None,
        }))
    }
}

fn valid_totals(s: &RadarScanner, p: &RadarResponse, now: u32, fresh: bool) -> bool {
    let mut codes = HashSet::new();
    if !(1..=10).contains(&s.boards.len())
        || !(1..=50).contains(&s.rows_per_board)
        || s.live > s.selected
        || s.selected > s.matched
        || s.multiple > s.matched
        || s.seen > p.totals.universe
        || u64::from(s.matched) > s.seen.min(p.totals.candidates)
        || u64::from(s.live) > p.totals.live
        || u64::from(s.selected) > p.totals.selected
    {
        return false;
    }
    let (mut total, mut selected, mut live) = (0, 0, 0);
    for b in &s.boards {
        let at = opt(&b.updated_ms);
        if !codes.insert(b.code)
            || b.live > b.selected
            || b.selected > b.matched
            || b.matched > s.rows_per_board.min(s.matched)
            || !(Coverage {
                matched: b.matched,
                selected: b.selected,
                live: b.live,
            })
            .fits(s.matched, s.selected, s.live)
            || at.is_some_and(|ms| *ms < 570 * 60000 || *ms > now || *ms >= p.close_minute * 60000)
            || (b.state == BoardState::Paused) == p.regular
        {
            return false;
        }
        if b.state == BoardState::Active {
            if !fresh || p.ib != FeedState::Connected || at.is_none_or(|ms| now - *ms >= 180000) {
                return false;
            }
        } else if b.matched != 0 {
            return false;
        }
        total += b.matched;
        selected += b.selected;
        live += b.live;
    }
    // Every additional board membership belongs to a multi-board symbol.
    let extra = total.saturating_sub(s.matched);
    total >= s.matched
        && selected >= s.selected
        && live >= s.live
        && extra >= s.multiple
        && extra <= s.multiple * (s.boards.len() as u32 - 1)
        && live - s.live <= selected - s.selected
        && selected - s.selected <= extra
}

fn movement(r: &RadarRow, p: &RadarResponse, now: u32) -> Option<Decimal> {
    let f = opt(&r.latest)?;
    if !p.regular
        || r.state != LineState::Live
        || r.consecutive < 4
        || !(574..=960).contains(&f.end_minute)
        || !(2000..=90000).contains(&now.checked_sub(f.end_minute * 60000)?)
    {
        return None;
    }
    let raw = opt(&r.move_3m_pct)?;
    let pct = decimal(raw)?;
    (pct >= -Decimal::ONE_HUNDRED && pct.scale() <= 6 && pct.normalize().to_string() == *raw)
        .then_some(pct)
}

pub(super) fn valid(q: &RadarQuery, p: &RadarResponse, ib: bool, now: u32, fresh: bool) -> bool {
    let scanner = opt(&p.scanner);
    let motion = opt(&p.motion);
    let quota = opt(&p.budget.scanner);
    if (scanner.is_some() != quota.is_some())
        || (scanner.is_some() || motion.is_some()) && (!ib || p.ib == FeedState::Disabled)
        || quota.is_some_and(|n| {
            *n > p
                .budget
                .lines
                .unwrap_or(0)
                .saturating_sub(p.budget.reserve.unwrap_or(0))
        })
        || scanner.is_some_and(|s| !valid_totals(s, p, now, fresh))
        || motion.is_some_and(|m| {
            m.measured > p.totals.live
                || m.measured > 0 && (!p.regular || now < 574 * 60000 + 2000)
                || m.up.checked_add(m.down).is_none_or(|v| v > m.measured)
        })
        || p.changes.iter().any(|m| {
            (m.group == RadarGroup::Scanner && !ib)
                || opt(&m.scan_hit).is_some_and(|h| !ib || !m.joined || !valid_hit(h, 50))
        })
    {
        return false;
    }
    let mut all = Coverage::default();
    let mut multi = 0;
    let (mut measured, mut up, mut down) = (0, 0, 0);
    let mut coverage = HashMap::<ScannerCode, Coverage>::new();
    let mut ranks = HashSet::new();
    let mut previous_ranks = HashSet::new();
    let mut previous = p.offset;
    for r in &p.rows {
        let hits = opt(&r.scan_hits);
        if hits.is_some_and(|v| v.is_empty() || v.len() > 10)
            || (r.group == RadarGroup::Scanner && scanner.is_none())
        {
            return false;
        }
        let hits = hits.map_or(&[][..], Vec::as_slice);
        let mut boards = HashSet::new();
        let chosen = opt(&r.selected_since).is_some();
        let realtime = r.state == LineState::Live;
        if !hits.is_empty() {
            all.record(chosen, realtime);
            multi += u32::from(hits.len() > 1);
        }
        for h in hits {
            let Some(s) = scanner else { return false };
            let Some(b) = s.boards.iter().find(|b| b.code == h.code) else {
                return false;
            };
            if !valid_hit(h, s.rows_per_board)
                || !boards.insert(h.code)
                || !ranks.insert((h.code, h.rank))
                || opt(&h.previous_rank).is_some_and(|v| !previous_ranks.insert((h.code, *v)))
                || b.state != BoardState::Active
            {
                return false;
            }
            let stats = coverage.entry(h.code).or_default();
            stats.record(chosen, realtime);
            if !stats.fits(b.matched, b.selected, b.live) {
                return false;
            }
        }
        if let Some(code) = q.board {
            let Some(h) = hits.iter().find(|h| h.code == code) else {
                return false;
            };
            if u64::from(h.rank) <= previous {
                return false;
            }
            previous = u64::from(h.rank);
        }
        let value = movement(r, p, now);
        if opt(&r.move_3m_pct).is_some() != value.is_some() {
            return false;
        }
        let positive = value.is_some_and(|v| v >= Decimal::ONE);
        let negative = value.is_some_and(|v| v <= -Decimal::ONE);
        measured += u64::from(value.is_some());
        up += u64::from(positive);
        down += u64::from(negative);
        if !match q.focus {
            None => true,
            Some(RadarFocus::Scanned) => !hits.is_empty(),
            Some(RadarFocus::Multiple) => hits.len() >= 2,
            Some(RadarFocus::RapidUp) => positive,
            Some(RadarFocus::RapidDown) => negative,
        } {
            return false;
        }
    }
    if scanner.map_or(all.matched != 0, |s| {
        !all.fits(s.matched, s.selected, s.live)
            || multi > s.multiple
            || all.matched - multi > s.matched - s.multiple
            || s.boards.iter().any(|b| {
                let in_page = coverage.get(&b.code).copied().unwrap_or_default().matched;
                all.matched - in_page > s.matched - b.matched
            })
    }) || motion.map_or(measured != 0, |m| {
        measured > m.measured
            || up > m.up
            || down > m.down
            || measured - up - down > m.measured - m.up - m.down
    }) {
        return false;
    }
    if q.board.is_some() && !p.rows.is_empty() {
        let remaining = p
            .matched
            .saturating_sub(p.offset)
            .saturating_sub(p.rows.len() as u64);
        if previous.saturating_add(remaining) > scanner.map_or(0, |s| u64::from(s.rows_per_board)) {
            return false;
        }
    }
    matches_query(q, p)
}

fn matches_query(q: &RadarQuery, p: &RadarResponse) -> bool {
    if q.board.is_none() && q.focus.is_none() {
        return true;
    }
    if p.rows.len() as u64
        != p.matched
            .saturating_sub(p.offset)
            .min(q.limit.unwrap_or(50))
        || q.symbol.is_some() && p.matched > 1
    {
        return false;
    }
    let scope = q.scope.unwrap_or_default();
    let scanner = opt(&p.scanner);
    let motion = opt(&p.motion);
    let scanned = match q.board {
        Some(code) => scanner
            .and_then(|s| s.boards.iter().find(|b| b.code == code))
            .map(|b| Coverage {
                matched: b.matched,
                selected: b.selected,
                live: b.live,
            }),
        None => scanner.map(|s| Coverage {
            matched: s.matched,
            selected: s.selected,
            live: s.live,
        }),
    }
    .unwrap_or_default();
    let scoped = scanned.scoped(scope);
    let rapid = matches!(q.focus, Some(RadarFocus::RapidUp | RadarFocus::RapidDown));
    if (q.board.is_some() || !rapid)
        && (p.matched > scoped.unwrap_or(u64::from(scanned.matched))
            || rapid && p.matched > u64::from(scanned.live))
    {
        return false;
    }
    // An intersection with an independent filter can only bound the count.
    let (limit, exact) = match q.focus {
        Some(RadarFocus::RapidUp | RadarFocus::RapidDown) => {
            let n = motion.map_or(0, |m| {
                if q.focus == Some(RadarFocus::RapidUp) {
                    m.up
                } else {
                    m.down
                }
            });
            (
                if scope == RadarScope::Waiting { 0 } else { n },
                q.board.is_none()
                    && matches!(
                        scope,
                        RadarScope::All | RadarScope::Selected | RadarScope::Live
                    ),
            )
        }
        Some(RadarFocus::Multiple) => (
            scanner.map_or(0, |s| u64::from(s.multiple)),
            q.board.is_none() && scope == RadarScope::All,
        ),
        _ => (
            scoped.unwrap_or(u64::from(scanned.matched)),
            scoped.is_some(),
        ),
    };
    p.matched <= limit && (!exact || q.symbol.is_some() || p.matched == limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use finance_client::models::{Factors, RadarBoard, RadarMotion};

    const NOW: u32 = 36_005_000;
    fn valid_scan() -> (RadarQuery, RadarResponse) {
        let a = ScannerCode::TopPercGain;
        let b = ScannerCode::TopOptImpVolatGain;
        let q = RadarQuery {
            focus: Some(RadarFocus::Multiple),
            scope: None,
            symbol: None,
            board: Some(a),
            offset: None,
            limit: None,
        };
        let mut p = RadarResponse {
            ib: FeedState::Connected,
            regular: true,
            close_minute: 960,
            matched: 1,
            ..Default::default()
        };
        p.budget.lines = Some(100);
        p.budget.reserve = Some(5);
        p.budget.scanner = Some(Some(20));
        p.totals.universe = 12;
        p.totals.candidates = 3;
        p.totals.selected = 2;
        p.totals.live = 1;
        p.scanner = Some(Some(Box::new(RadarScanner {
            matched: 1,
            selected: 1,
            live: 1,
            multiple: 1,
            seen: 2,
            rows_per_board: 50,
            boards: [a, b]
                .map(|code| RadarBoard {
                    code,
                    state: BoardState::Active,
                    matched: 1,
                    selected: 1,
                    live: 1,
                    updated_ms: Some(Some(NOW - 1000)),
                })
                .to_vec(),
        })));
        p.motion = Some(Some(Box::new(RadarMotion {
            measured: 1,
            up: 0,
            down: 1,
        })));
        p.rows.push(RadarRow {
            symbol: "SYNTH".into(),
            state: LineState::Live,
            group: RadarGroup::Scanner,
            selected_since: Some(Some(NOW - 5000)),
            latest: Some(Some(Box::new(Factors {
                end_minute: 600,
                ..Default::default()
            }))),
            move_3m_pct: Some(Some("-1.000001".into())),
            consecutive: 4,
            scan_hits: Some(Some(
                [a, b]
                    .map(|code| RadarHit {
                        code,
                        rank: 2,
                        previous_rank: Some(Some(6)),
                        streak: 4,
                    })
                    .to_vec(),
            )),
            ..Default::default()
        });
        (q, p)
    }
    #[test]
    fn validates_only_current_authorized_rankings_and_contiguous_motion() {
        let (mut q, mut p) = valid_scan();
        assert!(valid(&q, &p, true, NOW, true));
        assert!(!valid(&q, &p, false, NOW, true));
        assert!(!valid(&q, &p, true, NOW, false));
        assert!(!valid(&q, &p, true, NOW + 180000, true));
        q.focus = Some(RadarFocus::RapidDown);
        assert!(valid(&q, &p, true, NOW, true));
        q.focus = Some(RadarFocus::RapidUp);
        assert!(!valid(&q, &p, true, NOW, true));
        q.focus = None;
        q.board = Some(ScannerCode::HotByVolume);
        assert!(!valid(&q, &p, true, NOW, true));
        q.board = None;
        p.rows[0].consecutive = 3;
        assert!(!valid(&q, &p, true, NOW, true));
        p.rows[0].consecutive = 4;
        p.rows[0].state = LineState::Delayed;
        assert!(!valid(&q, &p, true, NOW, true));
    }
    #[test]
    fn verifies_scoped_counts_and_motion_even_on_empty_pages() {
        let (mut q, mut p) = valid_scan();
        for board in [q.board, None] {
            q.board = board;
            q.focus = Some(RadarFocus::Scanned);
            q.scope = Some(RadarScope::Live);
            let mut empty = p.clone();
            empty.matched = 0;
            empty.rows.clear();
            assert!(!valid(&q, &empty, true, NOW, true));
            q.scope = Some(RadarScope::Selected);
            assert!(!valid(&q, &empty, true, NOW, true));
            q.scope = Some(RadarScope::Waiting);
            assert!(valid(&q, &empty, true, NOW, true));
            assert!(!valid(&q, &p, true, NOW, true));
            q.scope = Some(RadarScope::Live);
            q.symbol = Some("OTHER".into());
            assert!(valid(&q, &empty, true, NOW, true));
            let early = 574 * 60000 + 1999;
            for b in &mut empty.scanner.as_mut().unwrap().as_mut().unwrap().boards {
                b.updated_ms = Some(Some(early - 1000));
            }
            assert!(!valid(&q, &empty, true, early, true));
            assert!(valid(&q, &empty, true, early + 1, true));
            q.symbol = None;
        }
        q.focus = None;
        q.scope = None;
        let row = &mut p.rows[0];
        row.state = LineState::Waiting;
        row.selected_since = None;
        row.move_3m_pct = None;
        assert!(!valid(&q, &p, true, NOW, true));
    }

    #[test]
    fn board_page_preserves_rank_space_before_and_after_rows() {
        let (mut q, mut p) = valid_scan();
        let s = p.scanner.as_mut().unwrap().as_mut().unwrap();
        s.matched = 2;
        s.multiple = 2;
        for b in &mut s.boards {
            b.matched = 2;
        }
        q.limit = Some(1);
        q.offset = Some(1);
        p.offset = 1;
        p.matched = 2;
        assert!(valid(&q, &p, true, NOW, true));
        p.rows[0].scan_hits.as_mut().unwrap().as_mut().unwrap()[0].rank = 1;
        assert!(!valid(&q, &p, true, NOW, true));
        q.offset = None;
        p.offset = 0;
        p.rows[0].scan_hits.as_mut().unwrap().as_mut().unwrap()[0].rank = 50;
        assert!(!valid(&q, &p, true, NOW, true));
        p.rows[0].scan_hits.as_mut().unwrap().as_mut().unwrap()[0].rank = 49;
        assert!(valid(&q, &p, true, NOW, true));
    }

    #[test]
    fn rejects_duplicate_ranks_codes_out_of_range_and_invalid_streak() {
        let (q, original) = valid_scan();
        for (key, value) in [
            ("/rows/0/scan_hits/0/rank", serde_json::json!(0)),
            ("/rows/0/scan_hits/0/rank", serde_json::json!(51)),
            ("/rows/0/scan_hits/0/previous_rank", serde_json::json!(null)),
            ("/rows/0/scan_hits/0/streak", serde_json::json!(1)),
            (
                "/rows/0/scan_hits/1/code",
                serde_json::json!("TOP_PERC_GAIN"),
            ),
            ("/scanner/boards/1/code", serde_json::json!("TOP_PERC_GAIN")),
            ("/scanner/boards/1/state", serde_json::json!("refused")),
            ("/scanner/multiple", serde_json::json!(0)),
            ("/scanner/boards/0/live", serde_json::json!(0)),
            ("/motion/measured", serde_json::json!(0)),
        ] {
            let mut j = serde_json::to_value(&original).unwrap();
            *j.pointer_mut(key).unwrap() = value;
            let bad: RadarResponse = serde_json::from_value(j).unwrap();
            assert!(!valid(&q, &bad, true, NOW, true), "{key}");
        }
        let mut p = original;
        p.rows.push(p.rows[0].clone());
        assert!(!valid(&q, &p, true, NOW, true));
    }
}
