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
}
