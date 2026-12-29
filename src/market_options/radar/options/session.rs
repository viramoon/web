//! Coverage denominators are part of the contract. Zero denominators are
//! unavailable, and cannot be reported as a successful match.
use super::*;
use finance_client::models::{OptionSession, PairComparison};

const PAIRS: [&str; 6] = [
    "live_ordered",
    "live_strict",
    "live_inclusive",
    "ordered_strict",
    "ordered_inclusive",
    "strict_inclusive",
];
fn rate(value: &Option<Option<String>>, n: Decimal, d: Decimal) -> bool {
    let actual = opt(value);
    if d.is_zero() {
        return actual.is_none();
    }
    let Some(expected) = n.checked_div(d) else {
        return false;
    };
    actual.and_then(|v| decimal(v)).is_some_and(|r| {
        (Decimal::ZERO..=Decimal::ONE).contains(&r) && (r - expected).abs() <= Decimal::new(5, 9)
    })
}
fn comparison(c: &PairComparison) -> bool {
    if c.matched
        .checked_add(c.conflicts)
        .is_none_or(|n| n > c.base.min(c.other))
        || c.quoted > c.matched
        || c.same_quote > c.quoted
        || c.signed > c.quoted
        || c.agreed > c.signed
        || !rate(&c.coverage, c.matched.into(), c.other.into())
        || !rate(&c.quote_rate, c.same_quote.into(), c.quoted.into())
        || !rate(&c.signed_rate, c.signed.into(), c.matched.into())
        || !rate(&c.agreement, c.agreed.into(), c.signed.into())
    {
        return false;
    }
    let missing = c.unpriced.unwrap_or_default();
    if missing > 0 {
        return missing <= c.signed
            && [
                &c.premium,
                &c.agreed_premium,
                &c.weighted,
                &c.max_weight,
                &c.effective,
            ]
            .into_iter()
            .all(|n| opt(n).is_none());
    }
    let Some((sum, agreed)) = opt(&c.premium)
        .and_then(|v| decimal(v))
        .zip(opt(&c.agreed_premium).and_then(|v| decimal(v)))
    else {
        return false;
    };
    if agreed < Decimal::ZERO
        || agreed > sum
        || (c.signed == 0 && !sum.is_zero())
        || (c.agreed == 0 && !agreed.is_zero())
    {
        return false;
    }
    let bounded = match (opt(&c.max_weight), opt(&c.effective)) {
        (None, None) => sum.is_zero(),
        (Some(max), Some(n)) => {
            sum > Decimal::ZERO
                && decimal(max).is_some_and(|x| (Decimal::ZERO..=Decimal::ONE).contains(&x))
                && decimal(n).is_some_and(|x| x >= Decimal::ONE && x <= Decimal::from(c.signed))
        }
        _ => false,
    };
    bounded && rate(&c.weighted, agreed, sum)
}

pub(super) fn valid(s: &OptionSession, summary: bool) -> bool {
    let mut jobs = HashSet::new();
    if day_of(&s.session_date).is_none()
        || !is_date(&s.prior_date)
        || s.business_date != s.prior_date
        || s.prior_date >= s.session_date
        || !nanos(&s.generated_ns)
        || match (opt(&s.priced_contracts), opt(&s.unpriced_contracts)) {
            (None, None) => false,
            (Some(a), Some(b)) => a.checked_add(*b).is_none_or(|v| v > (1u64 << 53) - 1),
            _ => true,
        }
        || s.live.checked_add(s.recovered) != Some(s.trades)
        || [s.missing, s.same_ms, s.unstable, s.signed, s.unusual]
            .into_iter()
            .any(|v| v > s.trades)
        || s.eligible > s.contracts
        || s.positive_oi > s.contracts
        || s.modelled > s.eligible.min(s.positive_oi)
        || opt(&s.multiplier).is_some_and(|m| !(1..=1_000_000).contains(m))
        || opt(&s.spot).is_some() != opt(&s.valuation_ms).is_some()
        || opt(&s.spot).is_some_and(|v| !positive(v))
        || opt(&s.valuation_ms).is_some_and(|v| !clock(*v))
        || s.comparisons.len() != 6
        || !s
            .comparisons
            .iter()
            .zip(PAIRS)
            .all(|(c, pair)| c.pair == pair && comparison(c))
        || !s.sources.iter().all(|v| {
            matches!(
                v.kind.as_str(),
                "oi" | "eod" | "minute" | "ordered" | "strict" | "inclusive"
            ) && jobs.insert(&v.kind)
                && v.total > 0
                && u64::from(v.ready)
                    + u64::from(v.empty)
                    + u64::from(v.failed)
                    + u64::from(v.paused)
                    <= u64::from(v.total)
                && opt(&v.latest).is_none_or(|v| nanos(v))
        })
    {
        return false;
    }
    if summary {
        return s.curve.is_empty() && s.crossings.is_empty();
    }
    if s.curve.is_empty() {
        return s.modelled == 0 && s.crossings.is_empty();
    }
    if s.modelled == 0
        || !(2..=201).contains(&s.curve.len())
        || opt(&s.spot).is_none()
        || !s
            .curve
            .iter()
            .all(|m| positive(&m.spot) && decimal(&m.net).is_some())
        || !s
            .curve
            .windows(2)
            .all(|w| decimal(&w[0].spot) < decimal(&w[1].spot))
    {
        return false;
    }
    let mut brackets = s.crossings.iter();
    let mut prev: Option<(usize, bool)> = None;
    for (i, m) in s.curve.iter().enumerate() {
        let Some(v) = decimal(&m.net) else {
            return false;
        };
        if v.is_zero() {
            continue;
        }
        if let Some((index, neg)) = prev
            && neg != v.is_sign_negative()
        {
            let (lo, hi) = if index + 1 == i {
                (index, i)
            } else {
                (index + 1, i - 1)
            };
            let Some(b) = brackets.next() else {
                return false;
            };
            if b.lower_spot != s.curve[lo].spot || b.upper_spot != s.curve[hi].spot {
                return false;
            }
        }
        prev = Some((i, v.is_sign_negative()));
    }
    brackets.next().is_none()
}
