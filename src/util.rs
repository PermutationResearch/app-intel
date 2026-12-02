use chrono::{DateTime, SecondsFormat, Utc};

use crate::error::{Error, Result};

const INSTALL_BUCKETS: &[i64] = &[
    0,
    1,
    5,
    10,
    50,
    100,
    500,
    1_000,
    5_000,
    10_000,
    50_000,
    100_000,
    500_000,
    1_000_000,
    5_000_000,
    10_000_000,
    50_000_000,
    100_000_000,
    500_000_000,
    1_000_000_000,
    5_000_000_000,
    10_000_000_000,
];

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The UTC day `days_ago` days back, as YYYY-MM-DD.
pub fn utc_day(days_ago: i64) -> String {
    (Utc::now() - chrono::TimeDelta::days(days_ago))
        .format("%Y-%m-%d")
        .to_string()
}

pub fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Elapsed days from `earlier` to `later`. `None` when the timestamps do not
/// parse or the interval is not positive.
pub fn days_between(earlier: &str, later: &str) -> Option<f64> {
    let a = parse_time(earlier)?;
    let b = parse_time(later)?;
    let ms = (b - a).num_milliseconds();
    if ms <= 0 {
        return None;
    }
    Some(ms as f64 / 86_400_000.0)
}

pub fn round3(v: f64) -> f64 {
    (v * 1_000.0).round() / 1_000.0
}

pub fn cap_limit(n: u32, max: u32) -> Result<u32> {
    if n == 0 {
        return Err(Error::Invalid("limit must be at least 1".into()));
    }
    Ok(n.min(max))
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn percent_decode(s: &str) -> String {
    decode(&s.replace('+', " "))
}

pub fn path_decode(s: &str) -> String {
    decode(s)
}

pub fn query_pairs(q: &str) -> Vec<(String, String)> {
    if q.is_empty() {
        return Vec::new();
    }
    q.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn html_unescape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(end) = input[i + 1..].find(';') {
                let ent = &input[i + 1..i + 1 + end];
                let replacement = match ent {
                    "amp" => Some("&"),
                    "lt" => Some("<"),
                    "gt" => Some(">"),
                    "quot" => Some("\""),
                    "apos" | "#39" | "#x27" | "#X27" => Some("'"),
                    "nbsp" => Some(" "),
                    _ => None,
                };
                if let Some(text) = replacement {
                    out.push_str(text);
                    i += end + 2;
                    continue;
                }
                if let Some(num) = ent.strip_prefix('#') {
                    let code = if let Some(hex) =
                        num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    if let Some(ch) = code.and_then(char::from_u32) {
                        out.push(ch);
                        i += end + 2;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let end = s
        .char_indices()
        .nth(max.saturating_sub(1))
        .map_or(0, |(i, _)| i);
    format!("{}…", &s[..end])
}

pub fn scrub_secrets(s: &str) -> String {
    let mut out = s.to_string();
    for key in ["access_token=", "META_AD_LIBRARY_TOKEN="] {
        let mut search = 0;
        while let Some(rel) = out[search..].find(key) {
            let start = search + rel + key.len();
            let rest = &out[start..];
            let end_rel = rest
                .find(|c: char| c == '&' || c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            out.replace_range(start..start + end_rel, "REDACTED");
            search = start + "REDACTED".len();
        }
    }
    out
}

pub fn brief(s: &str) -> String {
    truncate_chars(&scrub_secrets(&s.replace('\n', " ")), 180)
}

pub fn log_url(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

pub fn json_f64(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|n| n as f64))
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

pub fn json_i64(v: &serde_json::Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().map(|n| n.round() as i64))
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Normalize a Play install label (`10,000,000+`, `1B+`, `5K+`) onto the
/// public bucket ladder. The high end is the next bucket, when one exists.
pub fn parse_install_bucket(raw: &str) -> Option<(i64, Option<i64>)> {
    let trimmed = raw.trim().trim_end_matches('+').replace([',', ' '], "");
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    let (digits, mult) = if let Some(n) = upper.strip_suffix('K') {
        (n, 1_000_i64)
    } else if let Some(n) = upper.strip_suffix('M') {
        (n, 1_000_000)
    } else if let Some(n) = upper.strip_suffix('B') {
        (n, 1_000_000_000)
    } else {
        (upper.as_str(), 1)
    };
    let n: f64 = digits.parse().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    let value = (n * mult as f64).round() as i64;
    let mut idx = None;
    for (i, bucket) in INSTALL_BUCKETS.iter().enumerate() {
        if *bucket <= value {
            idx = Some(i);
        } else {
            break;
        }
    }
    let i = idx?;
    if INSTALL_BUCKETS[i] == 0 && value > 0 {
        return None;
    }
    let high = INSTALL_BUCKETS.get(i + 1).copied();
    Some((INSTALL_BUCKETS[i], high))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_buckets_snap_to_the_public_ladder() {
        assert_eq!(
            parse_install_bucket("1B+"),
            Some((1_000_000_000, Some(5_000_000_000)))
        );
        assert_eq!(parse_install_bucket("10B+"), Some((10_000_000_000, None)));
        assert_eq!(
            parse_install_bucket("10,000,000+"),
            Some((10_000_000, Some(50_000_000)))
        );
        assert_eq!(parse_install_bucket("5K+"), Some((5_000, Some(10_000))));
        assert_eq!(parse_install_bucket("500+"), Some((500, Some(1_000))));
        assert_eq!(parse_install_bucket("1,000+"), Some((1_000, Some(5_000))));
        assert_eq!(
            parse_install_bucket("1M+"),
            Some((1_000_000, Some(5_000_000)))
        );
        assert!(parse_install_bucket("many").is_none());
    }

    #[test]
    fn unescape_and_encode_round_trip_basics() {
        assert_eq!(html_unescape("I&#39;ve &amp; you"), "I've & you");
        assert_eq!(percent_encode("a b"), "a%20b");
        assert_eq!(percent_decode("a%20b+c"), "a b c");
    }

    #[test]
    fn scrub_removes_token_values() {
        let s = scrub_secrets("https://graph.facebook.com/x?access_token=SECRET&x=1");
        assert!(!s.contains("SECRET"));
        assert!(s.contains("REDACTED"));
    }

    #[test]
    fn days_between_two_rfc3339_stamps() {
        let days = days_between("2024-01-01T00:00:00.000Z", "2024-01-03T00:00:00.000Z").unwrap();
        assert!((days - 2.0).abs() < 0.0001);
    }
}
