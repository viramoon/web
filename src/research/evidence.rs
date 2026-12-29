//! Shared checks for display-only evidence. The original text is always sent
//! back unchanged, including digits past the precision of a fixed-point i128.
use regex::Regex;
use std::{cmp::Reverse, sync::LazyLock};

type Magnitude<'a> = (usize, &'a str, &'a str);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub(crate) enum Exact<'a> {
    Negative(Reverse<Magnitude<'a>>),
    NonNegative(Magnitude<'a>),
}

impl<'a> Exact<'a> {
    pub(crate) const ZERO: Self = Self::NonNegative((1, "0", ""));
    pub(crate) const ONE: Self = Self::NonNegative((1, "1", ""));
    pub(crate) const HUNDRED: Self = Self::NonNegative((3, "100", ""));
    pub(crate) const MINUS_ONE: Self = Self::Negative(Reverse((1, "1", "")));

    pub(crate) fn parse(s: &'a str, whole_limit: usize, fraction_limit: usize) -> Option<Self> {
        Self::digits(s, whole_limit, fraction_limit, false)
    }

    // Historical ResearchDecimalText permits signed zero. Other contracts,
    // including TrialDecimalText, require the canonical unsigned zero.
    pub(crate) fn research(s: &'a str) -> Option<Self> {
        Self::digits(s, 48, 32, true)
    }

    // F8 FactorDecimal has its own untruncated fixed-point grammar.
    pub(crate) fn factor(s: &'a str) -> Option<Self> {
        Self::digits(s, s.len(), s.len(), true)
    }

    fn digits(
        s: &'a str,
        whole_limit: usize,
        fraction_limit: usize,
        signed_zero: bool,
    ) -> Option<Self> {
        let raw = s.strip_prefix('-').unwrap_or(s);
        let (whole, fraction) = match raw.split_once('.') {
            Some((_, "")) => return None,
            Some(parts) => parts,
            None => (raw, ""),
        };
        if whole.is_empty()
            || whole.len() > whole_limit
            || fraction.len() > fraction_limit
            || (whole != "0" && whole.starts_with('0'))
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        // Normalized digit counts and lexical order compare arbitrary
        // magnitudes exactly. Reverse the entire key for negative values.
        let key = (whole.len(), whole, fraction.trim_end_matches('0'));
        if s.starts_with('-') {
            if Self::NonNegative(key) == Self::ZERO {
                signed_zero.then_some(Self::ZERO)
            } else {
                Some(Self::Negative(Reverse(key)))
            }
        } else {
            Some(Self::NonNegative(key))
        }
    }
}

pub(crate) fn display_text(s: &str) -> bool {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)://|javascript:|<\s*[/!]?[a-z][^>]*>",
            r"|(?:^|[^a-z0-9])d?u[0-9]{6,}(?:$|[^a-z0-9])",
            r"|\b(?:bearer\s+|password\s*[:=]|token\s*[:=]|api[_-]?key\s*[:=])",
            r"|/(?:home|workspace|run|etc|tmp|private|root|var|users|mnt|opt|srv|usr|data)/",
            r"|(?:^|[\s=：])/[a-z0-9_.-]+/|[a-z]:\\|\\\\|\.\.[/\\]|~/",
            r"|\b(?:eval|exec|__import__)\s*\(|\.(?:pkl|pickle)\b"
        ))
        .expect("valid private evidence patterns")
    });
    !s.chars().any(|c| {
        (c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    }) && !PRIVATE.is_match(s)
}

// Published titles and summaries use a single bounded line. Reject
// account-shaped fragments, filesystem syntax and executable references.
pub(crate) fn research_label(value: &str, max_chars: usize) -> bool {
    static UNSAFE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:^|[^a-z])d?u[0-9]+|[/\\]|\.\.|\.pkl|\.pickle|\beval\s*\(|\bexec\s*\(|__import__|torch\.load|\.joblib|[\p{C}]",
        ).expect("valid research label patterns")
    });
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= max_chars
        && !UNSAFE.is_match(value)
        && display_text(value)
}

/// Non-overlapping contiguous bins. Only the last bin includes its upper
/// edge. An older constant distribution can have a single equal-bound bin.
pub(crate) struct Histogram<'a> {
    bins: Vec<(Exact<'a>, Exact<'a>, u32)>,
    pub total: u64,
}

impl<'a> Histogram<'a> {
    pub fn new(
        rows: impl ExactSizeIterator<Item = (&'a str, &'a str, u32)>,
        parse: impl Fn(&'a str) -> Option<Exact<'a>>,
    ) -> Option<Self> {
        let n = rows.len();
        if !(1..=64).contains(&n) {
            return None;
        }
        let mut bins = Vec::with_capacity(n);
        let mut total = 0u64;
        let mut last = None;
        for (lo, hi, count) in rows {
            let (lo, hi) = (parse(lo)?, parse(hi)?);
            if lo > hi || (lo == hi && n > 1) || last.is_some_and(|end| end != lo) {
                return None;
            }
            last = Some(hi);
            bins.push((lo, hi, count));
            total += u64::from(count);
        }
        (total > 0).then_some(Self { bins, total })
    }

    /// Ranking slices can omit observations, but cannot add any observation
    /// beyond the count published for its exact bin.
    pub fn consume(&mut self, value: Exact<'_>, best: Option<bool>) -> bool {
        let last = self.bins.len() - 1;
        let Some(index) =
            self.bins.iter().enumerate().position(|(i, &(lo, hi, _))| {
                lo <= value && (value < hi || i == last && value == hi)
            })
        else {
            return false;
        };
        if let Some(maximize) = best {
            let better = if maximize {
                &self.bins[index + 1..]
            } else {
                &self.bins[..index]
            };
            if better.iter().any(|(_, _, count)| *count > 0) {
                return false;
            }
        }
        let count = &mut self.bins[index].2;
        if *count == 0 {
            return false;
        }
        *count -= 1;
        true
    }
}

/// Half-open, UTC, non-overlapping intervals only. A coverage page further
/// restricts them to its exact requested session range and observation time.
pub(crate) fn gaps(
    spans: Option<&[finance_client::models::GapSpan]>,
    limit: usize,
    visible: impl Fn(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) -> bool,
) -> bool {
    let spans = spans.unwrap_or_default();
    let mut last = None;
    let stamp = |text: &str| {
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .filter(|t| {
                t.offset().local_minus_utc() == 0
                    && t.timestamp() >= 0
                    && t.timestamp_nanos_opt().is_some()
            })
            .map(|t| t.to_utc())
    };
    spans.len() <= limit
        && spans.iter().all(|span| {
            let Some((start, end)) = stamp(&span.start).zip(stamp(&span.end)) else {
                return false;
            };
            start < end
                && last.replace(end).is_none_or(|prior| prior <= start)
                && visible(start, end)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_are_bounded_half_open_utc_evidence() {
        use finance_client::models::{GapReason, GapSpan};
        let span = |start: &str, end: &str| {
            GapSpan::new(end.into(), GapReason::SettledSparse, start.into())
        };
        let a = "2026-01-02T13:00:00Z";
        let b = "2026-01-02T13:01:00Z";
        let c = "2026-01-02T13:02:00Z";
        let visible = |s: chrono::DateTime<chrono::Utc>, e: chrono::DateTime<chrono::Utc>| {
            s >= a.parse::<chrono::DateTime<chrono::Utc>>().unwrap()
                && e <= c.parse::<chrono::DateTime<chrono::Utc>>().unwrap()
        };
        assert!(gaps(Some(&[span(a, b), span(b, c)]), 2, visible));
        assert!(!gaps(Some(&[span(a, b), span(b, c)]), 1, visible));
        for invalid in [
            span(b, b),
            span(a, c),
            span(c, b),
            span(b, "2026-01-02T13:02:00.000000001Z"),
            span("2026-01-02T14:01:00+01:00", c),
        ] {
            assert!(!gaps(Some(&[span(a, b), invalid]), 2, visible));
        }
    }

    #[test]
    fn signs_and_distinct_long_values_are_exact() {
        let parse = |s| Exact::parse(s, 48, 80).unwrap();
        assert!(parse("-11") < parse("-1.1"));
        assert!(parse("-1.00000000000000000000000000000000001") < Exact::MINUS_ONE);
        assert_eq!(parse("0.02000"), parse("0.02"));
        assert!(
            parse("0.09403575672401354599094938705282178")
                > parse("0.09403575672401354599094938705282177")
        );
        for bad in ["00", "+1", ".", "1.", "1e1", "-0", "-0.0000", "--1", " 1"] {
            assert!(Exact::parse(bad, 48, 80).is_none());
        }
        assert!(Exact::parse(&"9".repeat(49), 48, 80).is_none());
        assert!(Exact::parse(&format!("0.{}", "9".repeat(81)), 48, 80).is_none());
    }
}
