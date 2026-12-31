//! Typed overlay only. An equity reference must not inherit an IB archive's grant.
use super::super::{display_grant, terms, valid_token};
use super::*;
use crate::market_types::scaled_amount;
use crate::market_types::{cash_index, listing_underlying};
use finance_client::models::{OptionOverlayActivitySummary, OptionOverlayContractRow};
use std::collections::HashMap;

pub(super) type ChainIvs<'a> = HashMap<(&'a str, Exact<'a>, &'a str), Option<Exact<'a>>>;

fn reason(unpriced: u128, value: Option<&String>) -> bool {
    match value.map(String::as_str) {
        Some("unknown_multiplier" | "missing_prints") => unpriced > 0,
        None => unpriced == 0,
        _ => false,
    }
}

impl OptionOverlayQuery {
    pub(super) fn valid_identity(&self) -> bool {
        match (
            &self.listing_root,
            &self.underlying_id,
            self.asset_class.as_deref(),
        ) {
            (None, None, None) => true, // isolated v1 archive
            (Some(root), Some(id), Some(asset)) => {
                *root == self.symbol
                    && listing_underlying(root) == id
                    && valid_gap_symbol(id, false)
                    && if cash_index(id) {
                        asset == "index"
                    } else if root.bytes().any(|b| b.is_ascii_digit()) {
                        asset == "unknown"
                    } else {
                        matches!(asset, "stock" | "etf" | "equity")
                    }
            }
            _ => false,
        }
    }

    pub(super) fn check_reference(&self, r: &OptionOverlayResponse) -> Result<(), OptionReadError> {
        let p = &r.underlying_access;
        let source = match self.asset_class.as_deref() {
            Some("index") | None if p.source == "ibkr" && p.product == "underlying" => {
                grant(p)?;
                "ibkr.index"
            }
            Some("stock" | "etf" | "equity" | "unknown")
                if p.source == "databento"
                    && p.product == "equs.mini"
                    && valid_token(&p.license) =>
            {
                display_grant(p)?;
                "databento.equs.mini"
            }
            _ => return Err(invalid()),
        };
        let asset = opt(&r.asset_class).map(String::as_str);
        let Some(requested) = self.asset_class.as_deref() else {
            return if asset.is_none()
                && opt(&r.underlying_id).is_none()
                && opt(&r.listing_root).is_none_or(|root| root == &self.symbol)
                && opt(&r.reference_source).is_none_or(|s| {
                    matches!(s.as_str(), "legacy_v1" | "legacy_v1.indicative_greek")
                })
                && opt(&r.reference_available_ns).is_none()
                && opt(&r.missing_reason).is_none_or(|s| s == "no_visible_bar")
            {
                Ok(())
            } else {
                Err(invalid())
            };
        };
        let open = DateTime::<Utc>::from_timestamp_nanos(r.bar_open_ns).with_timezone(&New_York);
        if opt(&r.listing_root) != self.listing_root.as_ref()
            || opt(&r.underlying_id) != self.underlying_id.as_ref()
            || !(asset == Some(requested)
                || requested == "equity" && matches!(asset, Some("stock" | "etf")))
            || opt(&r.reference_source).map(String::as_str) != Some(source)
            || open.date_naive() != self.session_date
            || open.hour() * 60 + open.minute() != r.bar_minute
            || open.second() != 0
            || open.nanosecond() != 0
            || self.bar_close_ns.is_none()
                && r.bar_open_ns.checked_add(60_000_000_000) != Some(r.bar_close_ns)
        {
            return Err(invalid());
        }
        let skew = &r.skew_summary;
        let missing = opt(&r.missing_reason).map(String::as_str);
        match opt(&r.underlying_bar) {
            Some(bar)
                if matches!(asset, Some("stock" | "etf" | "index"))
                    && missing.is_none()
                    && opt(&r.reference_available_ns) == Some(&r.bar_close_ns)
                    && opt(&skew.reference_spot)
                        .is_some_and(|s| exact_decimal(s) == exact_decimal(&bar.close)) =>
            {
                Ok(())
            }
            None if opt(&r.reference_available_ns).is_none()
                && (if requested == "unknown" {
                    missing == Some("unknown_underlying")
                } else {
                    matches!(
                        missing,
                        Some("reference_unverified" | "not_visible_at_cutoff")
                    )
                })
                && [
                    &skew.reference_spot,
                    &skew.atm_iv,
                    &skew.put_25d_proxy_iv,
                    &skew.call_25d_proxy_iv,
                    &skew.put_call_iv_skew,
                ]
                .into_iter()
                .all(|n| opt(n).is_none())
                && r.term_structure.as_ref().is_none_or(Vec::is_empty) =>
            {
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    pub(super) fn valid_amounts(&self, a: &OptionOverlayActivitySummary) -> bool {
        let call = opt(&a.call_premium);
        let put = opt(&a.put_premium);
        let known = opt(&a.known_premium);
        if [call, put, known]
            .into_iter()
            .flatten()
            .any(|s| !exact_nonnegative(s))
        {
            return false;
        }
        let (Some(p), Some(u)) = (opt(&a.priced_contracts), opt(&a.unpriced_contracts)) else {
            return self.listing_root.is_none()
                && opt(&a.priced_contracts).is_none()
                && opt(&a.unpriced_contracts).is_none()
                && call.is_some()
                && put.is_some()
                && known.is_none()
                && opt(&a.amount_reason).is_none();
        };
        let [Some(p), Some(u), Some(c), Some(v), Some(total)] =
            [p, u, &a.call_volume, &a.put_volume, &a.total_volume].map(|n| terms::count(n))
        else {
            return false;
        };
        if c.checked_add(v) != Some(total)
            || p.checked_add(u) != Some(total)
            || !terms::subtotal(p, known)
            || !reason(u, opt(&a.amount_reason))
        {
            return false;
        }
        let subtotal = known.and_then(|s| scaled_amount(s)).unwrap_or_default();
        match (call, put) {
            (Some(x), Some(y)) => {
                u == 0
                    && scaled_amount(x).and_then(|x| Some(x + scaled_amount(y)?)) == Some(subtotal)
            }
            (Some(x), None) => {
                (1..=v).contains(&u) && scaled_amount(x).is_some_and(|n| n <= subtotal)
            }
            (None, Some(y)) => {
                (1..=c).contains(&u) && scaled_amount(y).is_some_and(|n| n <= subtotal)
            }
            (None, None) => c > 0 && v > 0 && u >= 2,
        }
    }

    pub(super) fn valid_contract(&self, row: &OptionOverlayContractRow) -> bool {
        if self.listing_root.is_some() {
            if opt(&row.listing_root) != Some(&self.symbol)
                || opt(&row.contract_id)
                    != terms::native_id(&self.symbol, &row.expiry, &row.strike, &row.right).as_ref()
                || opt(&row.contract_id).is_none()
            {
                return false;
            }
        } else if opt(&row.listing_root).is_some() || opt(&row.contract_id).is_some() {
            return false;
        }
        let known = opt(&row.known_premium);
        let Some(u) = opt(&row.unpriced_contracts) else {
            return self.listing_root.is_none()
                && known.is_none()
                && opt(&row.amount_reason).is_none()
                && opt(&row.spec_version).is_none();
        };
        let Some((total, u)) = terms::count(&row.cumulative_volume).zip(terms::count(u)) else {
            return false;
        };
        opt(&row.spec_version).is_none_or(|s| hex64(s))
            && known.is_none_or(|n| exact_nonnegative(n))
            && total
                .checked_sub(u)
                .is_some_and(|p| terms::subtotal(p, known))
            && reason(u, opt(&row.amount_reason))
    }

    // The surface is selected before the chain page is truncated. Join the
    // ordered smile and term slices by expiry, indexing only the paged chain.
    pub(super) fn check_surface(
        &self,
        r: &OptionOverlayResponse,
        chain: &ChainIvs<'_>,
    ) -> Result<(), OptionReadError> {
        let terms = r.term_structure.as_deref().unwrap_or_default();
        let smiles = r.smile_points.as_deref().unwrap_or_default();
        let visible = r.activity_summary.visible_contracts as usize;
        if terms.len() > 128
            || smiles.len() > (128 * 64).min(visible)
            || !terms.windows(2).all(|p| p[0].expiry < p[1].expiry)
        {
            return Err(invalid());
        }
        let expiry_ok = |s: &str| {
            parse_strict_date(s)
                .is_some_and(|e| e >= self.session_date && self.expiry.is_none_or(|d| d == e))
        };
        let root = self.listing_root.as_ref();
        // Legacy archives can contain a term curve without a smile.
        if root.is_none() && smiles.is_empty() {
            return terms
                .iter()
                .all(|t| {
                    expiry_ok(&t.expiry)
                        && exact_positive(&t.atm_strike)
                        && exact_positive(&t.atm_iv)
                        && opt(&t.listing_root).is_none()
                        && opt(&t.contract_id).is_none()
                })
                .then_some(())
                .ok_or_else(invalid);
        }
        let mut terms = terms.iter().peekable();
        let mut distinct = chain.len();
        let mut prior_expiry = None;
        for (index, group) in smiles.chunk_by(|a, b| a.expiry == b.expiry).enumerate() {
            let expiry = group[0].expiry.as_str();
            if index >= 128
                || group.len() > 64
                || !expiry_ok(expiry)
                || prior_expiry.replace(expiry).is_some_and(|d| d >= expiry)
            {
                return Err(invalid());
            }
            let mut atm = None;
            if let Some(t) = terms.next_if(|t| t.expiry == expiry) {
                if opt(&t.listing_root) != root {
                    return Err(invalid());
                }
                atm = Some((
                    exact_decimal(&t.atm_strike).ok_or_else(invalid)?,
                    exact_decimal(&t.atm_iv).ok_or_else(invalid)?,
                    opt(&t.contract_id),
                ));
            }
            let mut prior = None;
            for point in group {
                let strike = exact_decimal(&point.strike).ok_or_else(invalid)?;
                let iv = exact_decimal(&point.iv).ok_or_else(invalid)?;
                let right = point.right.as_str();
                let id = opt(&point.contract_id);
                if strike <= Exact::ZERO
                    || iv <= Exact::ZERO
                    || !matches!(right, "C" | "P")
                    || prior
                        .replace((strike, right))
                        .is_some_and(|v| v >= (strike, right))
                    || opt(&point.listing_root) != root
                    || match root {
                        Some(root) => {
                            id.is_none()
                                || id
                                    != terms::native_id(root, expiry, &point.strike, right).as_ref()
                        }
                        None => id.is_some(),
                    }
                {
                    return Err(invalid());
                }
                if let Some(value) = chain.get(&(expiry, strike, right)) {
                    if *value != Some(iv) {
                        return Err(invalid());
                    }
                } else {
                    distinct += 1;
                }
                if atm == Some((strike, iv, id)) {
                    atm = None;
                }
            }
            if atm.is_some() {
                return Err(invalid());
            }
        }
        if terms.next().is_some() || distinct > visible {
            return Err(invalid());
        }
        Ok(())
    }
}
