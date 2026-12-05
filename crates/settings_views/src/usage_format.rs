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
    let secs = d.as_secs_f64();
    let days = (secs / DAY as f64).floor() as u64;
    let hours = ((secs % DAY as f64) / HOUR as f64).floor() as u64;
    let minutes = ((secs % HOUR as f64) / MINUTE as f64).ceil() as u64;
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
pub(crate) fn from_now(then: Timestamp, now: Timestamp) -> String {
    let delta = (now.as_second() - then.as_second()) as f64;
    let seconds = delta.abs();
    let minutes = seconds / 60.0;
    let hours = minutes / 60.0;
    let days = hours / 24.0;
    let months = days / 30.4;
    let amount = if seconds < 45.0 {
        "a few seconds".to_string()
    } else if seconds < 90.0 {
        "a minute".to_string()
    } else if minutes < 45.0 {
        format!("{} minutes", minutes.round())
    } else if minutes < 90.0 {
        "an hour".to_string()
    } else if hours < 22.0 {
        format!("{} hours", hours.round())
    } else if hours < 36.0 {
        "a day".to_string()
    } else if days < 26.0 {
        format!("{} days", days.round())
    } else if days < 45.0 {
        "a month".to_string()
    } else if months < 11.0 {
        format!("{} months", months.round())
    } else if months < 18.0 {
        "a year".to_string()
    } else {
        format!("{} years", (months / 12.0).round())
    };
    if delta < 0.0 {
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
    fn from_now_uses_dayjs_thresholds() {
        assert_eq!(from_now(ts(0), ts(10)), "a few seconds ago");
        assert_eq!(from_now(ts(0), ts(60)), "a minute ago");
        assert_eq!(from_now(ts(0), ts(5 * 60)), "5 minutes ago");
        assert_eq!(from_now(ts(0), ts(3600)), "an hour ago");
        assert_eq!(from_now(ts(0), ts(3 * 3600)), "3 hours ago");
        assert_eq!(from_now(ts(0), ts(26 * 3600)), "a day ago");
        assert_eq!(from_now(ts(0), ts(3 * 86400)), "3 days ago");
        assert_eq!(from_now(ts(100), ts(0)), "in 2 minutes");
    }
}
