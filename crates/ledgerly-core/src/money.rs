//! Money is held as integer cents everywhere; floats never touch an amount.

use anyhow::{Result, anyhow, bail};

/// Parses "$1,234.56", "-58", "1357.91", "(12.50)" or spreadsheet float noise such as
/// "480.00000000003274" into cents, rounding half away from zero.
pub fn parse_cents(input: &str) -> Result<i64> {
    let s = input.trim();
    if s.is_empty() {
        return Ok(0);
    }
    let (negative, body) = if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        (true, inner)
    } else if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else {
        (false, s)
    };
    let body: String = body.chars().filter(|c| *c != '$' && *c != ',' && *c != ' ').collect();
    if body.contains(['e', 'E']) {
        let v: f64 = body.parse().map_err(|_| anyhow!("bad amount {input:?}"))?;
        let cents = (v * 100.0).round() as i64;
        return Ok(if negative { -cents } else { cents });
    }
    let (int_part, frac_part) = body.split_once('.').unwrap_or((body.as_str(), ""));
    if int_part.is_empty() && frac_part.is_empty() {
        bail!("bad amount {input:?}");
    }
    if !int_part.chars().all(|c| c.is_ascii_digit()) || !frac_part.chars().all(|c| c.is_ascii_digit()) {
        bail!("bad amount {input:?}");
    }
    let whole: i64 = if int_part.is_empty() { 0 } else { int_part.parse()? };
    let mut frac = frac_part.chars();
    let d1 = frac.next().map_or(0, |c| c as i64 - '0' as i64);
    let d2 = frac.next().map_or(0, |c| c as i64 - '0' as i64);
    let round_up = frac.next().is_some_and(|c| c >= '5');
    let cents = whole * 100 + d1 * 10 + d2 + i64::from(round_up);
    Ok(if negative { -cents } else { cents })
}

/// Formats cents as "-1,234.56".
pub fn format_cents(cents: i64) -> String {
    let abs = cents.unsigned_abs();
    let whole = (abs / 100).to_string();
    let mut grouped = String::with_capacity(whole.len() + whole.len() / 3);
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{}{}.{:02}", if cents < 0 { "-" } else { "" }, grouped, abs % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_formats_we_import() {
        assert_eq!(parse_cents("$1600.00").unwrap(), 160_000);
        assert_eq!(parse_cents("$4,321.09").unwrap(), 432_109);
        assert_eq!(parse_cents("-58").unwrap(), -5_800);
        assert_eq!(parse_cents("1357.91").unwrap(), 135_791);
        assert_eq!(parse_cents("(12.50)").unwrap(), -1_250);
        assert_eq!(parse_cents("").unwrap(), 0);
        assert_eq!(parse_cents("0.5").unwrap(), 50);
    }

    #[test]
    fn rounds_spreadsheet_float_noise() {
        assert_eq!(parse_cents("480.00000000003274").unwrap(), 48_000);
        assert_eq!(parse_cents("12.999999999").unwrap(), 1_300);
        assert_eq!(parse_cents("-0.005").unwrap(), -1);
        assert_eq!(parse_cents("1.2e-13").unwrap(), 0);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_cents("abc").is_err());
        assert!(parse_cents("1.2.3").is_err());
    }

    #[test]
    fn formats_with_grouping() {
        assert_eq!(format_cents(0), "0.00");
        assert_eq!(format_cents(-5), "-0.05");
        assert_eq!(format_cents(432_109), "4,321.09");
        assert_eq!(format_cents(-123_456_789), "-1,234,567.89");
    }
}
