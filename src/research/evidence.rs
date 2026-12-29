//! Shared checks for display-only evidence. The original text is always sent
//! back unchanged, including digits past the precision of a fixed-point i128.
use regex::Regex;
use std::{cmp::Reverse, sync::LazyLock};

type Magnitude<'a> = (usize, &'a str, &'a str);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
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

#[cfg(test)]
mod tests {
    use super::*;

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
