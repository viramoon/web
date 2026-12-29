//! Validate native series and amount coverage at the private display boundary.
use super::{Decimal, decimal, opt, unsigned, watermarks::hex64};
use finance_client::models::{MinuteFlow, OptionCell, OptionPrint, RadarRow};

pub(super) fn native_id(root: &str, expiry: &str, strike: &str, right: &str) -> Option<String> {
    let value = decimal(strike)?;
    if value <= Decimal::ZERO
        || value > Decimal::from(100_000_000u32)
        || !matches!(right, "C" | "P")
        || value.normalize().scale() > 3
    {
        return None;
    }
    let mills = value.checked_mul(Decimal::from(1000))?.normalize();
    Some(format!("{root}:{expiry}:{mills}:{right}"))
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b))
        && !value.contains("..")
        && value.split(['.', ':', '-', '_']).all(|part| {
            !part
                .strip_prefix("DU")
                .or_else(|| part.strip_prefix('U'))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
}

struct Binding<'a> {
    native: Option<&'a String>,
    id: Option<&'a String>,
    underlying: Option<&'a String>,
    version: Option<&'a String>,
    multiplier: Option<&'a u32>,
}
impl Binding<'_> {
    fn valid(&self, root: &str, expiry: &str, strike: &str, right: &str) -> bool {
        let bound = self.id.is_some()
            || self.underlying.is_some()
            || self.version.is_some()
            || self.multiplier.is_some();
        if let Some(name) = self.native {
            if native_id(root, expiry, strike, right).as_ref() != Some(name) {
                return false;
            }
        } else if bound {
            return false;
        }
        !bound
            || (self.id.is_some_and(|x| identifier(x))
                && self.underlying.is_some_and(|x| identifier(x))
                && self.version.is_some_and(|x| hex64(x))
                && self.multiplier.is_some_and(|x| (1..=1_000_000).contains(x)))
    }
}

pub(super) fn print(root: &str, r: &OptionPrint) -> bool {
    let binding = Binding {
        native: opt(&r.native_id),
        id: opt(&r.contract_id),
        underlying: opt(&r.underlying_id),
        version: opt(&r.spec_version),
        multiplier: opt(&r.multiplier),
    };
    binding.valid(root, &r.expiry, &r.strike, &r.right)
        && match (
            binding.native,
            binding.multiplier,
            opt(&r.amount_reason).map(String::as_str),
        ) {
            (None, None, None) | (Some(_), Some(_), None) => true,
            (Some(_), None, Some("unknown_multiplier")) => !r.unusual && opt(&r.cluster).is_none(),
            _ => false,
        }
}

pub(super) fn count(value: &str) -> Option<u128> {
    unsigned(value).then(|| value.parse().ok()).flatten()
}

pub(super) fn subtotal(priced: u128, known: Option<&String>) -> bool {
    match known {
        Some(n) => {
            priced > 0 && crate::market_types::scaled_amount(n).is_some_and(|x| x >= 0.into())
        }
        None => priced == 0,
    }
}

pub(super) fn cell(root: &str, c: &OptionCell) -> bool {
    let binding = Binding {
        native: opt(&c.native_id),
        id: opt(&c.contract_id),
        underlying: opt(&c.underlying_id),
        version: opt(&c.spec_version),
        multiplier: opt(&c.multiplier),
    };
    if !binding.valid(root, &c.expiry, &c.strike, &c.right)
        || opt(&c.verified_last_trade)
            .is_some_and(|d| d != &c.last_trade || binding.version.is_none())
        || (binding.native.is_some()
            && binding.version.is_none()
            && (opt(&c.gex).is_some() || opt(&c.flow_gex).is_some()))
    {
        return false;
    }
    let reason = opt(&c.amount_reason).map(String::as_str);
    let known = opt(&c.known_premium);
    let Some(missing) = opt(&c.unpriced) else {
        return known.is_none()
            && reason.is_none()
            && (binding.native.is_none() || opt(&c.tape_volume).is_none());
    };
    let Some((u, total)) = count(missing).zip(opt(&c.tape_volume).and_then(|s| count(s))) else {
        return false;
    };
    total
        .checked_sub(u)
        .is_some_and(|priced| subtotal(priced, known))
        && if u > 0 {
            reason == Some("unknown_multiplier") && opt(&c.premium).is_none()
        } else {
            reason.is_none() && opt(&c.premium) == known
        }
}

pub(super) fn minute(v: &MinuteFlow) -> bool {
    let known = opt(&v.known_premium);
    let premium = opt(&v.premium);
    match (opt(&v.priced), opt(&v.unpriced)) {
        (None, None) => known.is_none(),
        (Some(p), Some(u)) => {
            let Some((p, u)) = count(p).zip(count(u)) else {
                return false;
            };
            p.checked_add(u)
                .is_some_and(|total| count(&v.volume) == Some(total))
                && (if p == 0 {
                    known.is_none_or(|n| decimal(n) == Some(Decimal::ZERO))
                } else {
                    subtotal(p, known)
                })
                && if u > 0 {
                    premium.is_none()
                } else {
                    premium == known
                }
        }
        _ => false,
    }
}

pub(super) fn radar(r: &RadarRow) -> bool {
    let known = opt(&r.known_premium);
    let reason = opt(&r.amount_reason).map(String::as_str);
    let gross = r.gross_premium.as_ref();
    if gross.is_some_and(|text| !decimal(text).is_some_and(|n| n >= Decimal::ZERO)) {
        return false;
    }
    match (
        r.priced_contracts.as_deref(),
        r.unpriced_contracts.as_deref(),
    ) {
        (None, None) => gross.is_some() && known.is_none() && reason.is_none(),
        (Some(p), Some(u)) => {
            let Some((p, u)) = count(p).zip(count(u)) else {
                return false;
            };
            subtotal(p, known)
                && if u > 0 {
                    gross.is_none() && reason == Some("unknown_multiplier")
                } else {
                    reason.is_none()
                        && gross.is_some_and(|n| {
                            if p == 0 {
                                decimal(n) == Some(Decimal::ZERO)
                            } else {
                                Some(n) == known
                            }
                        })
                }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strike_identity_is_exact_and_never_strips_adjustment_suffixes() {
        assert_eq!(
            native_id("QQQ1", "2027-03-19", "12.125", "P").as_deref(),
            Some("QQQ1:2027-03-19:12125:P")
        );
        assert_ne!(
            native_id("SPXW", "2027-03-19", "6000", "C"),
            native_id("SPX", "2027-03-19", "6000.000", "C")
        );
        assert!(native_id("SYN", "2027-03-19", "1.0001", "C").is_none());
        assert!(!identifier("US.EQ.DU1234"));
        assert!(identifier("US.EQ.TEST-37"));
    }
}
