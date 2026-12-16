//! Human-readable event clocks. Stored timestamps remain UTC nanoseconds.

use time::{OffsetDateTime, UtcOffset};

/// Render an event timestamp in its local zone, falling back to UTC when the
/// platform cannot resolve zone data. Linux keeps its historical UTC display.
pub fn timestamp(unix_ns: u64) -> String {
    if unix_ns == 0 {
        return "Time unavailable".into();
    }
    let Ok(instant) = OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ns)) else {
        return "Time unavailable".into();
    };
    #[cfg(target_os = "linux")]
    {
        format!(
            "{} {:02}:{:02}:{:02}Z",
            instant.date(),
            instant.hour(),
            instant.minute(),
            instant.second()
        )
    }
    #[cfg(not(target_os = "linux"))]
    format_timestamp(instant, offset_at(instant))
}

/// The compact clock used by work-log rows.
pub fn clock(unix_ns: u64) -> String {
    if unix_ns == 0 {
        return "—".into();
    }
    let Ok(instant) = OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ns)) else {
        return "—".into();
    };
    let instant = instant.to_offset(offset_at(instant));
    format!(
        "{:02}:{:02}:{:02}",
        instant.hour(),
        instant.minute(),
        instant.second()
    )
}

/// Format with an injected event offset so date-boundary behavior is testable
/// without changing the host's timezone.
pub fn timestamp_with_offset(unix_ns: u64, offset: Option<UtcOffset>) -> String {
    if unix_ns == 0 {
        return "Time unavailable".into();
    }
    let Ok(instant) = OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ns)) else {
        return "Time unavailable".into();
    };
    format_timestamp(instant, offset.unwrap_or(UtcOffset::UTC))
}

/// Format a compact clock with an injected offset.
pub fn clock_with_offset(unix_ns: u64, offset: Option<UtcOffset>) -> String {
    if unix_ns == 0 {
        return "—".into();
    }
    let Ok(instant) = OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ns)) else {
        return "—".into();
    };
    let instant = instant.to_offset(offset.unwrap_or(UtcOffset::UTC));
    format!(
        "{:02}:{:02}:{:02}",
        instant.hour(),
        instant.minute(),
        instant.second()
    )
}

fn offset_at(instant: OffsetDateTime) -> UtcOffset {
    #[cfg(target_os = "linux")]
    {
        let _ = instant;
        UtcOffset::UTC
    }
    #[cfg(not(target_os = "linux"))]
    {
        UtcOffset::local_offset_at(instant).unwrap_or(UtcOffset::UTC)
    }
}

fn format_timestamp(instant: OffsetDateTime, offset: UtcOffset) -> String {
    let local = instant.to_offset(offset);
    let fraction = format!(".{:09}", local.nanosecond());
    format!(
        "{} {:02}:{:02}:{:02}{} {}",
        local.date(),
        local.hour(),
        local.minute(),
        local.second(),
        fraction.trim_end_matches('0').trim_end_matches('.'),
        offset_label(offset),
    )
}

fn offset_label(offset: UtcOffset) -> String {
    let seconds = offset.whole_seconds();
    if seconds == 0 {
        return "UTC".into();
    }
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.unsigned_abs();
    let hours = seconds / 3_600;
    let minutes = seconds % 3_600 / 60;
    let remainder = seconds % 60;
    if remainder == 0 {
        format!("UTC{sign}{hours:02}:{minutes:02}")
    } else {
        format!("UTC{sign}{hours:02}:{minutes:02}:{remainder:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Date;

    fn instant() -> OffsetDateTime {
        Date::from_calendar_date(2025, time::Month::March, 30)
            .unwrap()
            .with_time(time::Time::from_hms_nano(6, 15, 0, 123_000_000).unwrap())
            .assume_utc()
    }

    #[test]
    fn fixed_event_formats_consistently_across_midnight_and_fractional_offsets() {
        let event = instant();
        let nanos = event.unix_timestamp_nanos() as u64;
        let offset = UtcOffset::from_hms(-7, 0, 0).unwrap();
        assert_eq!(
            timestamp_with_offset(nanos, Some(offset)),
            "2025-03-29 23:15:00.123 UTC-07:00"
        );
        assert_eq!(clock_with_offset(nanos, Some(offset)), "23:15:00");

        let fractional = UtcOffset::from_hms(5, 45, 0).unwrap();
        assert_eq!(
            timestamp_with_offset(nanos, Some(fractional)),
            "2025-03-30 12:00:00.123 UTC+05:45"
        );
        assert_eq!(clock_with_offset(nanos, Some(fractional)), "12:00:00");
    }

    #[test]
    fn missing_offset_uses_utc_and_absent_time_stays_unavailable() {
        let nanos = instant().unix_timestamp_nanos() as u64;
        assert_eq!(
            timestamp_with_offset(nanos, None),
            "2025-03-30 06:15:00.123 UTC"
        );
        assert_eq!(clock_with_offset(nanos, None), "06:15:00");
        assert_eq!(timestamp_with_offset(0, None), "Time unavailable");
        assert_eq!(clock_with_offset(0, None), "—");
    }

    #[test]
    fn timestamps_keep_the_event_offset_across_a_daylight_transition() {
        let event = instant();
        let before = UtcOffset::from_hms(-8, 0, 0).unwrap();
        let after = UtcOffset::from_hms(-7, 0, 0).unwrap();
        assert_eq!(
            timestamp_with_offset(event.unix_timestamp_nanos() as u64, Some(before)),
            "2025-03-29 22:15:00.123 UTC-08:00"
        );
        assert_eq!(
            timestamp_with_offset(event.unix_timestamp_nanos() as u64, Some(after)),
            "2025-03-29 23:15:00.123 UTC-07:00"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_display_remains_utc_for_the_same_fixed_event() {
        let nanos = instant().unix_timestamp_nanos() as u64;
        assert_eq!(timestamp(nanos), "2025-03-30 06:15:00Z");
        assert_eq!(clock(nanos), "06:15:00");
    }
}
