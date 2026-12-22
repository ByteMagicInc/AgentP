//! Reads the request quota a host announces in its response headers.
//!
//! Three forms are in use, and [`Quota::from_headers`] takes any of them:
//!
//! - `RateLimit: default;a=50;w=30`, IETF draft 12; `"default";r=50;t=30`, the drafts
//!   just before it; and `limit=100, remaining=50, reset=30`, draft 07
//! - `RateLimit-Remaining` with `RateLimit-Reset`, the earlier drafts
//! - `X-RateLimit-Remaining` or `X-Rate-Limit-Remaining` with the matching `Reset`,
//!   never standardised, whose reset may be seconds from now or a Unix timestamp
//!
//! A quota counts requests in a time window. It says nothing about how many may run
//! at once.

use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, Utc};
use reqwest::header::HeaderMap;

/// Numbers from here up are Unix timestamps rather than seconds from now, and from
/// [`FIRST_MILLIS_TIMESTAMP`] up they are in milliseconds.
const FIRST_TIMESTAMP: i64 = 1_000_000_000;
const FIRST_MILLIS_TIMESTAMP: i64 = 1_000_000_000_000;

/// How many requests a host still allows, and when it allows more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    pub remaining: u64,
    pub resets_in: Duration,
}

impl Quota {
    /// The quota in `headers`, or `None` when they carry none that is complete. A
    /// host with several quotas is held to the one with the least left.
    pub fn from_headers(headers: &HeaderMap, now: DateTime<Utc>) -> Option<Self> {
        let combined = headers
            .get_all("ratelimit")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| Self::parse_combined(value, now))
            .min_by_key(|quota| (quota.remaining, std::cmp::Reverse(quota.resets_in)));
        combined.or_else(|| {
            ["ratelimit", "x-ratelimit", "x-rate-limit"]
                .iter()
                .find_map(|prefix| {
                    let value = |suffix: &str| {
                        headers
                            .get(format!("{prefix}-{suffix}"))
                            .and_then(|value| value.to_str().ok())
                    };
                    Self::parse(value("remaining")?, value("reset")?, now)
                })
        })
    }

    fn parse(remaining: &str, reset: &str, now: DateTime<Utc>) -> Option<Self> {
        Some(Self {
            remaining: remaining.trim().parse().ok()?,
            resets_in: parse_wait(reset, now)?,
        })
    }

    /// Every quota in one `RateLimit` value. Draft 07 separates one quota's
    /// parameters with the comma that later drafts put between quotas.
    fn parse_combined(value: &str, now: DateTime<Utc>) -> Vec<Self> {
        let parameter = |text: &'_ str, separator: char, name: &str| {
            text.split(separator)
                .filter_map(|part| part.split_once('='))
                .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
                .map(|(_, value)| value.trim().to_string())
        };
        if let Some(remaining) = parameter(value, ',', "remaining") {
            return parameter(value, ',', "reset")
                .and_then(|reset| Self::parse(&remaining, &reset, now))
                .into_iter()
                .collect();
        }
        value
            .split(',')
            .filter_map(|item| {
                [("a", "w"), ("r", "t")]
                    .iter()
                    .find_map(|(remaining, reset)| {
                        Self::parse(
                            &parameter(item, ';', remaining)?,
                            &parameter(item, ';', reset)?,
                            now,
                        )
                    })
            })
            .collect()
    }
}

/// Parse a wait given as seconds, a Unix timestamp or an HTTP date. A moment already
/// past is no wait at all.
pub fn parse_wait(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    let value = value.trim();
    let until = match value.parse::<i64>() {
        Ok(number) if number >= FIRST_MILLIS_TIMESTAMP => DateTime::from_timestamp_millis(number)?,
        Ok(number) if number >= FIRST_TIMESTAMP => DateTime::from_timestamp(number, 0)?,
        Ok(seconds) => return u64::try_from(seconds).ok().map(Duration::from_secs),
        Err(_) => parse_http_date(value)?,
    };
    Some((until - now).to_std().unwrap_or_default())
}

/// Parse an HTTP date in the current form or either obsolete one (RFC 850 and
/// `asctime`), which RFC 9110 requires recipients to accept.
fn parse_http_date(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(value)
        .map(|date| date.to_utc())
        .ok()
        .or_else(|| {
            ["%A, %d-%b-%y %H:%M:%S GMT", "%a %b %e %H:%M:%S %Y"]
                .iter()
                .find_map(|form| NaiveDateTime::parse_from_str(value, form).ok())
                .map(|date| date.and_utc())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-21T10:00:00Z")
            .unwrap()
            .to_utc()
    }

    /// The quota read from `pairs` as `(remaining, seconds to reset)`.
    fn read(pairs: &[(&'static str, &str)]) -> Option<(u64, u64)> {
        let headers: HeaderMap = pairs
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect();
        Quota::from_headers(&headers, now())
            .map(|quota| (quota.remaining, quota.resets_in.as_secs()))
    }

    #[test]
    fn reads_every_published_form() {
        let timestamp = (now().timestamp() + 90).to_string();
        let millis = (now().timestamp_millis() + 90_000).to_string();

        assert_eq!(read(&[("ratelimit", "default;a=50;w=30")]), Some((50, 30)));
        assert_eq!(
            read(&[("ratelimit", r#""default";r=50;t=30"#)]),
            Some((50, 30))
        );
        assert_eq!(
            read(&[("ratelimit", "limit=100, remaining=5, reset=12")]),
            Some((5, 12))
        );
        assert_eq!(
            read(&[("ratelimit-remaining", "1"), ("ratelimit-reset", "7")]),
            Some((1, 7))
        );
        for reset in ["90", &timestamp, &millis] {
            assert_eq!(
                read(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", reset)]),
                Some((0, 90)),
                "{reset}"
            );
        }
        assert_eq!(
            read(&[("x-rate-limit-remaining", "4"), ("x-rate-limit-reset", "3")]),
            Some((4, 3))
        );
    }

    #[test]
    fn the_quota_with_the_least_left_wins() {
        assert_eq!(
            read(&[("ratelimit", r#""day";r=900;t=5000, "burst";r=2;t=1"#)]),
            Some((2, 1))
        );
        assert_eq!(
            read(&[
                ("ratelimit", r#""burst";r=0;t=1"#),
                ("ratelimit", r#""hour";r=0;t=200"#)
            ]),
            Some((0, 200))
        );
    }

    #[test]
    fn an_incomplete_or_unreadable_quota_is_no_quota() {
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[("x-ratelimit-limit", "100")]), None);
        assert_eq!(read(&[("x-ratelimit-remaining", "0")]), None);
        assert_eq!(read(&[("ratelimit", r#""default";r=0"#)]), None);
        assert_eq!(
            read(&[
                ("x-ratelimit-remaining", "lots"),
                ("x-ratelimit-reset", "5")
            ]),
            None
        );
    }

    #[test]
    fn waits_read_seconds_and_http_dates() {
        let wait = |value| parse_wait(value, now()).map(|wait| wait.as_secs());

        assert_eq!(wait(" 45 "), Some(45));
        assert_eq!(wait("Mon, 21 Dec 2026 10:01:30 GMT"), Some(90));
        assert_eq!(wait("Monday, 21-Dec-26 10:01:30 GMT"), Some(90));
        assert_eq!(wait("Mon Dec 21 10:01:30 2026"), Some(90));
        assert_eq!(wait("Mon, 21 Dec 2026 09:00:00 GMT"), Some(0));
        assert_eq!(wait("-5"), None);
        assert_eq!(wait("soon"), None);
    }
}
