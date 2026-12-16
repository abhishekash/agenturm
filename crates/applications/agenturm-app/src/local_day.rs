//! Resolve Today's half-open calendar interval once per read, not per roster row.
use std::ops::Range;
use time::{Date, OffsetDateTime, UtcOffset};

pub(super) fn current() -> Range<u64> {
    bounds(OffsetDateTime::now_utc(), |t| {
        UtcOffset::local_offset_at(t).ok()
    })
}

fn bounds(
    now: OffsetDateTime,
    offset_at: impl Fn(OffsetDateTime) -> Option<UtcOffset>,
) -> Range<u64> {
    let nanos = |seconds: i64| (seconds.max(0) as u64).saturating_mul(1_000_000_000);
    let local = || {
        let offset = offset_at(now)?;
        let day = now.to_offset(offset).date();
        let boundary = |date: Date| {
            let utc = date.midnight().assume_utc().unix_timestamp();
            let on_or_after = |seconds| {
                let t = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
                Some(t.to_offset(offset_at(t)?).date() >= date)
            };
            let guess = utc - i64::from(offset.whole_seconds());
            if !on_or_after(guess - 1)? && on_or_after(guess)? {
                return Some(guess);
            }
            // The offset changed, or midnight was skipped/repeated. Find the
            // first instant of this date rather than adding 24 hours to its start.
            let (mut lo, mut hi) = (utc - 86_400, utc + 86_400);
            while hi - lo > 1 {
                let mid = lo + (hi - lo) / 2;
                if on_or_after(mid)? {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            Some(hi)
        };
        Some(nanos(boundary(day)?)..nanos(boundary(day.next_day()?)?))
    };
    local().unwrap_or_else(|| {
        // If the platform has no zone data, keep both endpoints in UTC.
        let start = now
            .to_offset(UtcOffset::UTC)
            .date()
            .midnight()
            .assume_utc()
            .unix_timestamp();
        nanos(start)..nanos(start + 86_400)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::session_scope::SessionTimeScope;
    use time::Duration;

    #[test]
    fn boundaries_follow_local_dates_including_short_long_and_skipped_midnights() {
        let utc = Date::from_ordinal_date(2025, 89)
            .unwrap()
            .midnight()
            .assume_utc();
        let h = Duration::hours;
        let ns = |t: OffsetDateTime| t.unix_timestamp_nanos() as u64;
        let zone = |hours| UtcOffset::from_hms(hours, 0, 0).unwrap();
        for (before, after, transition, start, end) in [
            (1, 2, 1, -1, 22), // 23 hours
            (2, 1, 1, -2, 23), // 25 hours
            (0, 1, 0, 0, 23),  // 00:00 jumps to 01:00
            (1, 0, 0, -1, 24), // 00:00 repeats
            (-5, -5, 1, 5, 29),
        ] {
            let result = bounds(utc + h(12), |t| {
                Some(zone(if t < utc + h(transition) {
                    before
                } else {
                    after
                }))
            });
            assert_eq!(result, ns(utc + h(start))..ns(utc + h(end)));
        }
        assert_eq!(
            bounds(utc - h(1), |_| Some(zone(2))),
            ns(utc - h(2))..ns(utc + h(22))
        );
        assert_eq!(bounds(utc + h(12), |_| None), ns(utc)..ns(utc + h(24)));
    }

    #[test]
    fn fractional_offsets_and_half_open_end_match_local_midnight() {
        let day = Date::from_calendar_date(2025, time::Month::March, 30)
            .unwrap()
            .midnight()
            .assume_utc();
        let h = Duration::hours;
        let m = Duration::minutes;
        let ns = |t: OffsetDateTime| t.unix_timestamp_nanos() as u64;
        for (offset, start_minutes, end_minutes) in [
            (UtcOffset::from_hms(5, 45, 0).unwrap(), -345, 1_095),
            (UtcOffset::from_hms(-3, -30, 0).unwrap(), 210, 1_650),
        ] {
            let result = bounds(day + h(12), |_| Some(offset));
            let expected = ns(day + m(start_minutes))..ns(day + m(end_minutes));
            assert_eq!(result, expected);
            assert!(result.contains(&result.start));
            assert!(result.contains(&(result.end - 1)));
            assert!(!result.contains(&result.end));
        }
    }

    #[test]
    fn today_filter_and_display_use_the_same_event_across_utc_midnight() {
        let event = Date::from_calendar_date(2025, time::Month::March, 30)
            .unwrap()
            .with_time(time::Time::from_hms_nano(6, 15, 0, 123_000_000).unwrap())
            .assume_utc();
        let event_ns = event.unix_timestamp_nanos() as u64;
        let offset = UtcOffset::from_hms(-7, 0, 0).unwrap();
        let today = bounds(event, |_| Some(offset));

        assert!(SessionTimeScope::Today.accepts(event_ns, &today));
        assert!(!SessionTimeScope::Today.accepts(today.end, &today));
        assert_eq!(
            agenturm_ui::time_format::timestamp_with_offset(event_ns, Some(offset)),
            "2025-03-29 23:15:00.123 UTC-07:00"
        );
        assert_eq!(
            agenturm_ui::time_format::clock_with_offset(event_ns, Some(offset)),
            "23:15:00"
        );
    }

    #[test]
    fn unavailable_or_malformed_zone_data_falls_back_to_one_utc_day() {
        let now = Date::from_calendar_date(2025, time::Month::March, 30)
            .unwrap()
            .with_time(time::Time::from_hms(12, 0, 0).unwrap())
            .assume_utc();
        let invalid = UtcOffset::from_whole_seconds(100_000);
        assert!(invalid.is_err());
        let utc = now.date().midnight().assume_utc();
        let expected = (utc.unix_timestamp() as u64 * 1_000_000_000)
            ..((utc.unix_timestamp() + 86_400) as u64 * 1_000_000_000);
        assert_eq!(bounds(now, |_| invalid.ok()), expected);
        assert_eq!(
            bounds(now, |at| {
                if at == now {
                    Some(UtcOffset::UTC)
                } else {
                    None
                }
            }),
            expected
        );
    }

    #[test]
    fn fixed_local_day_tracks_the_process_timezone_without_changing_event_times() {
        let now = Date::from_calendar_date(2025, time::Month::March, 30)
            .unwrap()
            .with_time(time::Time::from_hms(12, 0, 0).unwrap())
            .assume_utc();
        let tz = std::env::var("TZ").ok();
        let expected = match tz.as_deref() {
            Some("UTC") | Some("Etc/UTC") => Some((0, 0)),
            Some("America/Los_Angeles") => Some((-7, 0)),
            _ => None,
        };
        let offset_at = |at| UtcOffset::local_offset_at(at).ok();
        let Some((hours, minutes)) = expected else {
            return;
        };
        let offset = UtcOffset::from_hms(hours, minutes, 0).unwrap();
        let event_ns = now.unix_timestamp_nanos() as u64;
        let result = bounds(now, offset_at);
        let local_date = now.to_offset(offset).date();
        let local_midnight_utc = local_date
            .midnight()
            .assume_offset(offset)
            .to_offset(UtcOffset::UTC)
            .unix_timestamp_nanos() as u64;
        let next_midnight_utc = local_date
            .next_day()
            .unwrap()
            .midnight()
            .assume_offset(offset)
            .to_offset(UtcOffset::UTC)
            .unix_timestamp_nanos() as u64;
        assert_eq!(result, local_midnight_utc..next_midnight_utc);
        assert!(result.contains(&event_ns));
        assert_eq!(result.end - result.start, 86_400_000_000_000);
    }
}
