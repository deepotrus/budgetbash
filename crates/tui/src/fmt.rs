//! Number and date formatting for the interface.

use budgetbash_core::Amount;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};

/// `-1234.5` -> `-1 234.50` (two decimals, space as thousands separator).
pub fn eur(value: Decimal) -> String {
    let rounded = value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    let text = format!("{:.2}", rounded.abs());
    let (int, frac) = text.split_once('.').unwrap_or((&text, "00"));
    let sign = if rounded.is_sign_negative() && !rounded.is_zero() { "-" } else { "" };
    format!("{sign}{}.{frac}", group(int))
}

/// Whole euros: `-1234.5` -> `-1 235`.
pub fn eur0(value: Decimal) -> String {
    let rounded = value.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    let sign = if rounded.is_sign_negative() && !rounded.is_zero() { "-" } else { "" };
    format!("{sign}{}", group(&rounded.abs().to_string()))
}

pub fn amount(a: Amount) -> String {
    if a.unit == 100 {
        eur(a.to_decimal())
    } else {
        a.to_string()
    }
}

/// Signed: `+1 234`, `-56`.
pub fn signed0(value: Decimal) -> String {
    let text = eur0(value);
    if value.round_dp(0) > Decimal::ZERO {
        format!("+{text}")
    } else {
        text
    }
}

/// Signed with cents: `+173.25`, `-5.00`.
pub fn signed2(value: Decimal) -> String {
    let text = eur(value);
    if value.round_dp(2) > Decimal::ZERO {
        format!("+{text}")
    } else {
        text
    }
}

/// `0.0623` -> `+6.2%`.
pub fn pct(ratio: Decimal) -> String {
    let p = (ratio * Decimal::from(100)).round_dp_with_strategy(1, RoundingStrategy::MidpointAwayFromZero);
    if p > Decimal::ZERO {
        format!("+{p:.1}%")
    } else {
        format!("{p:.1}%")
    }
}

/// `0.4` -> `40%` (no sign).
pub fn pct0(ratio: Decimal) -> String {
    let p = (ratio * Decimal::from(100)).round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    format!("{p}%")
}

/// Compact axis label: 35658 -> `35.7k`, 950 -> `950`.
pub fn compact(value: f64) -> String {
    let a = value.abs();
    if a >= 1_000_000.0 {
        format!("{:.1}M", value / 1_000_000.0)
    } else if a >= 10_000.0 {
        format!("{:.0}k", value / 1_000.0)
    } else if a >= 1_000.0 {
        format!("{:.1}k", value / 1_000.0)
    } else {
        format!("{value:.0}")
    }
}

pub fn f64_of(value: Decimal) -> f64 {
    value.to_f64().unwrap_or(0.0)
}

pub fn month_name(m: u32) -> &'static str {
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m.clamp(1, 12) - 1) as usize]
}

/// Cut to `max` characters with an ellipsis.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else if max == 0 {
        String::new()
    } else {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    }
}

fn group(int: &str) -> String {
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn formats() {
        assert_eq!(eur(d("35658.81")), "35 658.81");
        assert_eq!(eur(d("-1234.5")), "-1 234.50");
        assert_eq!(eur(d("-0.004")), "0.00");
        assert_eq!(eur(d("999")), "999.00");
        assert_eq!(eur0(d("1234567.5")), "1 234 568");
        assert_eq!(signed0(d("4459.2")), "+4 459");
        assert_eq!(signed0(d("-12")), "-12");
        assert_eq!(pct(d("0.0623")), "+6.2%");
        assert_eq!(pct(d("-0.1")), "-10.0%");
        assert_eq!(pct0(d("0.384")), "38%");
        assert_eq!(compact(35658.0), "36k");
        assert_eq!(compact(1500.0), "1.5k");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(amount(Amount::new(-1234, 100)), "-12.34");
    }
}
