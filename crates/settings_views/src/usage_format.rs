use std::time::Duration;

use protocol::{ProviderUsage, Timestamp, UsageUnavailableReason};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// A non-finite `used` counts as nothing used.
pub fn remaining_percent(used: f64) -> u8 {
    let used = if used.is_finite() { used } else { 0.0 };
    (100.0 - used).clamp(0.0, 100.0).round() as u8
}

/// Minutes round up, so a window never reads as resetting sooner than it does.
pub fn format_duration(d: Duration) -> String {
    // round the whole span first, so a rounded-up minute carries into the hour and day
    let total_minutes = d.as_millis().div_ceil(u128::from(MINUTE) * 1000) as u64;
    let days = total_minutes / (DAY / MINUTE);
    let hours = total_minutes % (DAY / MINUTE) / (HOUR / MINUTE);
    let minutes = total_minutes % (HOUR / MINUTE);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

pub fn format_resets_in(resets_at: Option<Timestamp>, now: Timestamp) -> Option<String> {
    let left = resets_at?.as_millisecond() - now.as_millisecond();
    Some(if left <= 0 {
        "resets now".to_string()
    } else {
        format!(
            "resets in {}",
            format_duration(Duration::from_millis(left as u64))
        )
    })
}

/// Zero windows with no reason is still a report, not a failure.
pub fn usage_notice(usage: &ProviderUsage) -> Option<String> {
    match &usage.unavailable {
        Some(unavailable) => Some(unavailable.message.clone().unwrap_or_else(|| {
            match unavailable.reason {
                UsageUnavailableReason::Unsupported => "This account has no subscription limits.",
                UsageUnavailableReason::ProbeFailed => "Could not read limits.",
            }
            .to_string()
        })),
        None if usage.windows.is_empty() => Some("No limits reported.".to_string()),
        None => None,
    }
}

/// dayjs `fromNow` with its default thresholds, the wording EkkoOS shows after "Updated".
/// Like dayjs, each threshold compares the rounded count, and a count of one reads singular.
pub(crate) fn from_now(then: Timestamp, now: Timestamp) -> String {
    let delta = now.as_second() - then.as_second();
    let seconds = delta.unsigned_abs() as f64;
    let minutes = (seconds / 60.0).round();
    let hours = (seconds / 3600.0).round();
    let days = (seconds / 86400.0).round();
    let start = jiff::tz::TimeZone::UTC.to_datetime(then.min(now));
    let end = jiff::tz::TimeZone::UTC.to_datetime(then.max(now));
    let span = start
        .until(jiff::civil::DateTimeDifference::new(end).largest(jiff::Unit::Month))
        .unwrap_or_default();
    let full = span.get_months();
    let anchor = start
        .checked_add(jiff::Span::new().months(full))
        .unwrap_or(start);
    let days_in_month = anchor.date().days_in_month();
    let fractional = f64::from(full)
        + (f64::from(span.get_days()) + f64::from(span.get_hours()) / 24.)
            / f64::from(days_in_month);
    let months = fractional.round();
    let years = (fractional / 12.).round();
    let counted = |count: f64, one: &str, many: &str| {
        if count <= 1.0 {
            one.to_string()
        } else {
            format!("{} {many}", count as u64)
        }
    };
    let amount = if seconds <= 44.0 {
        "a few seconds".to_string()
    } else if seconds <= 89.0 {
        "a minute".to_string()
    } else if minutes <= 44.0 {
        counted(minutes, "a minute", "minutes")
    } else if minutes <= 89.0 {
        "an hour".to_string()
    } else if hours <= 21.0 {
        counted(hours, "an hour", "hours")
    } else if hours <= 35.0 {
        "a day".to_string()
    } else if days <= 25.0 {
        counted(days, "a day", "days")
    } else if days <= 45.0 {
        "a month".to_string()
    } else if months <= 10.0 {
        counted(months, "a month", "months")
    } else if months <= 17.0 {
        "a year".to_string()
    } else {
        counted(years, "a year", "years")
    };
    if delta < 0 {
        format!("in {amount}")
    } else {
        format!("{amount} ago")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runner_client::test_support::sample_value;
    use std::time::Duration;

    fn ts(s: i64) -> protocol::Timestamp {
        jiff::Timestamp::from_second(s).unwrap()
    }

    #[test]
    fn ports_ekkoos_usage_text() {
        assert_eq!(remaining_percent(19.4), 81);
        assert_eq!(remaining_percent(130.0), 0);
        assert_eq!(remaining_percent(f64::NAN), 100);
        assert_eq!(
            format_duration(Duration::from_secs(26 * 3600 + 120)),
            "1d 2h"
        );
        assert_eq!(
            format_duration(Duration::from_secs(3600 + 61)),
            "1h 2m",
            "minutes round up"
        );
        assert_eq!(format_duration(Duration::from_secs(59)), "1m");
        // a minute rounded up carries into the hour and the day
        assert_eq!(format_duration(Duration::from_secs(59 * 60 + 30)), "1h 0m");
        assert_eq!(
            format_duration(Duration::from_secs(3600 + 59 * 60 + 30)),
            "2h 0m"
        );
        assert_eq!(
            format_duration(Duration::from_secs(23 * 3600 + 59 * 60 + 30)),
            "1d 0h"
        );
        assert_eq!(format_resets_in(None, ts(0)), None);
        assert_eq!(
            format_resets_in(Some(ts(0)), ts(5)).as_deref(),
            Some("resets now")
        );
        assert_eq!(
            format_resets_in(Some(ts(7200)), ts(0)).as_deref(),
            Some("resets in 2h 0m")
        );
    }

    /// The Claude provider's `usage` from `snapshot.json`, edited and decoded.
    fn usage(edit: impl FnOnce(&mut serde_json::Value)) -> ProviderUsage {
        let mut value = sample_value("snapshot.json")["providers"][0]["usage"].clone();
        edit(&mut value);
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn notices_follow_the_reason_and_prefer_the_row_message() {
        assert_eq!(usage(|_| {}).windows.len(), 1);
        assert_eq!(usage_notice(&usage(|_| {})), None);
        assert_eq!(
            usage_notice(&usage(|u| {
                u["unavailable"] = serde_json::json!({"reason": "unsupported", "message": null})
            }))
            .as_deref(),
            Some("This account has no subscription limits.")
        );
        assert_eq!(
            usage_notice(&usage(|u| {
                u["unavailable"] = serde_json::json!({"reason": "probe_failed", "message": null})
            }))
            .as_deref(),
            Some("Could not read limits.")
        );
        assert_eq!(
            usage_notice(&usage(|u| {
                u["unavailable"] =
                    serde_json::json!({"reason": "probe_failed", "message": "Codex timed out."})
            }))
            .as_deref(),
            Some("Codex timed out.")
        );
        assert_eq!(
            usage_notice(&usage(|u| u["windows"] = serde_json::json!([]))).as_deref(),
            Some("No limits reported.")
        );
    }

    #[test]
    fn calendar_months_use_the_length_of_the_current_month() {
        assert_eq!(
            from_now(
                "2025-07-01T00:00:00Z".parse().unwrap(),
                "2025-09-15T12:00:00Z".parse().unwrap()
            ),
            "2 months ago"
        );
    }

    #[test]
    fn from_now_uses_dayjs_thresholds() {
        const M: i64 = 60;
        const H: i64 = 60 * M;
        const D: i64 = 24 * H;
        let cases = [
            (0, "a few seconds ago"),
            (44, "a few seconds ago"),
            (45, "a minute ago"),
            (89, "a minute ago"),
            (90, "2 minutes ago"),
            (5 * M, "5 minutes ago"),
            (44 * M + 29, "44 minutes ago"),
            (44 * M + 30, "an hour ago"),
            (89 * M + 29, "an hour ago"),
            (89 * M + 30, "an hour ago"),
            (90 * M, "2 hours ago"),
            (21 * H + 29 * M, "21 hours ago"),
            (21 * H + 30 * M, "a day ago"),
            (35 * H + 30 * M, "a day ago"),
            (36 * H, "2 days ago"),
            (25 * D + 11 * H, "25 days ago"),
            (25 * D + 12 * H, "a month ago"),
            (45 * D, "a month ago"),
            (45 * D + 12 * H, "2 months ago"),
            (46 * D, "2 months ago"),
            (318 * D, "10 months ago"),
            (319 * D, "a year ago"),
            (320 * D, "a year ago"),
            (532 * D, "a year ago"),
            (548 * D, "2 years ago"),
        ];
        for (elapsed, expected) in cases {
            assert_eq!(from_now(ts(0), ts(elapsed)), expected, "{elapsed}s");
        }
        assert_eq!(from_now(ts(100), ts(0)), "in 2 minutes");
        assert_eq!(from_now(ts(45 * D), ts(0)), "in a month");
    }
}
