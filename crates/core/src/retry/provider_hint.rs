//! Parse provider reset messages against an explicit instant and UTC offset.
//! Only the caller consults the host clock, timezone or environment.

pub(super) const DEFAULT_MAX_DELAY_SECS: u64 = 6 * 60 * 60;
const DAY_MS: i64 = 86_400_000;
const WALL_CLOCK_BUFFER_MS: i64 = 15_000;

pub fn provider_retry_at_ms(
    error: &str,
    now_epoch_ms: i64,
    local_utc_offset_secs: i32,
) -> Option<i64> {
    parse_with_cap(
        error,
        now_epoch_ms,
        local_utc_offset_secs,
        DEFAULT_MAX_DELAY_SECS,
    )
}

pub(super) fn parse_with_cap(error: &str, now: i64, offset: i32, max_secs: u64) -> Option<i64> {
    let lower = error.to_ascii_lowercase();
    let mut latest = None;
    let mut consider = |deadline: i64| {
        if deadline >= now {
            latest = Some(latest.map_or(deadline, |old: i64| old.max(deadline)));
        }
    };
    for (i, ch) in lower.char_indices() {
        if i > 0 && lower.as_bytes()[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let tail = &lower[i..];
        if ch.is_ascii_digit() {
            if let Some(deadline) = iso_timestamp(tail) {
                consider(deadline);
            }
        } else if let Some(tail) = tail.strip_prefix("retry-after:") {
            let value = tail.trim_start();
            if let Some((secs, rest)) = integer(value)
                && token_boundary(rest)
                && !rest
                    .strip_prefix('.')
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            {
                consider(now.saturating_add(secs.saturating_mul(1000)));
            }
        } else if let Some(tail) = tail.strip_prefix("in ") {
            if let Some(delay) = relative_delay_ms(tail.trim_start()) {
                consider(now.saturating_add(delay));
            }
        } else if let Some(time) = ["try again at ", "retry at ", "resets at ", "resets "]
            .iter()
            .find_map(|prefix| tail.strip_prefix(prefix))
        {
            if let Some(clock_ms) = wall_time_ms(time.trim_start()) {
                let local_now = now.saturating_add(i64::from(offset) * 1000);
                let mut delay = clock_ms - local_now.rem_euclid(DAY_MS);
                if delay <= 0 {
                    delay += DAY_MS;
                }
                consider(now.saturating_add(delay + WALL_CLOCK_BUFFER_MS));
            }
        }
    }
    let cap_ms = i64::try_from(max_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
    latest.map(|at| at.min(now.saturating_add(cap_ms)))
}

fn token_boundary(rest: &str) -> bool {
    !rest
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
}

fn integer(text: &str) -> Option<(i64, &str)> {
    let n = text.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0).then(|| (text[..n].parse().unwrap_or(i64::MAX), &text[n..]))
}

fn relative_delay_ms(mut text: &str) -> Option<i64> {
    let mut total = None;
    while let Some((number, tail)) = integer(text) {
        let units = tail.trim_start();
        let unit_len = units.bytes().take_while(u8::is_ascii_alphabetic).count();
        let scale = match &units[..unit_len] {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000,
            "s" | "sec" | "secs" | "second" | "seconds" => 1000,
            "ms" | "millisecond" | "milliseconds" => 1,
            _ => break,
        };
        total = Some(
            total
                .unwrap_or(0_i64)
                .saturating_add(number.saturating_mul(scale)),
        );
        text = units[unit_len..].trim_start();
    }
    total
}

fn wall_time_ms(text: &str) -> Option<i64> {
    let (hour, rest) = integer(text)?;
    let (minute, suffix, has_minute) = if let Some(tail) = rest.strip_prefix(':') {
        let (mins, rest) = digits(tail, 2)?;
        (mins, rest, true)
    } else {
        (0, rest, false)
    };
    if minute >= 60 {
        return None;
    }
    let trimmed = suffix.trim_start();
    let meridiem = ["am", "pm"]
        .into_iter()
        .find(|&tag| trimmed.strip_prefix(tag).is_some_and(token_boundary));
    let hour = match meridiem {
        Some(tag) if (1..=12).contains(&hour) => hour % 12 + if tag == "pm" { 12 } else { 0 },
        None if has_minute && hour < 24 && token_boundary(suffix) => hour,
        _ => return None,
    };
    Some((hour * 60 + minute) * 60_000)
}

// Fixed-width date/time fields and an explicit zone distinguish an ISO timestamp
// from ordinary numeric diagnostics. Return UTC epoch milliseconds.
fn digits(text: &str, n: usize) -> Option<(i64, &str)> {
    let prefix = text.get(..n)?;
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((prefix.parse().ok()?, &text[n..]))
}

fn iso_timestamp(text: &str) -> Option<i64> {
    let (year, rest) = digits(text, 4)?;
    let (month, rest) = digits(rest.strip_prefix('-')?, 2)?;
    let (day, rest) = digits(rest.strip_prefix('-')?, 2)?;
    let (hour, rest) = digits(rest.strip_prefix('t')?, 2)?;
    let (minute, rest) = digits(rest.strip_prefix(':')?, 2)?;
    let (second, mut rest) = digits(rest.strip_prefix(':')?, 2)?;
    if hour >= 24 || minute >= 60 || second >= 60 || !(1..=12).contains(&month) || year == 0 {
        return None;
    }
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let n = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        let digits = n.min(3);
        millis = fraction[..digits].parse::<i64>().ok()? * 10_i64.pow(3 - digits as u32);
        rest = &fraction[n..];
    }
    let (zone, rest) = if let Some(rest) = rest.strip_prefix('z') {
        (0, rest)
    } else {
        let sign = match rest.as_bytes().first()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let (h, tail) = digits(&rest[1..], 2)?;
        let (m, rest) = digits(tail.strip_prefix(':').unwrap_or(tail), 2)?;
        if h >= 24 || m >= 60 {
            return None;
        }
        (sign * (h * 60 + m), rest)
    };
    if !token_boundary(rest) {
        return None;
    }
    let leap_days_before = |y: i64| (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
    let leap = leap_days_before(year + 1) - leap_days_before(year);
    let months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let m = month as usize - 1;
    if !(1..=months[m]).contains(&day) {
        return None;
    }
    let days = (year - 1970) * 365 + leap_days_before(year) - leap_days_before(1970)
        + months[..m].iter().sum::<i64>()
        + day
        - 1;
    Some(days * DAY_MS + ((hour * 60 + minute - zone) * 60 + second) * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_clock_reset_uses_local_time_and_rolls_equal_or_past_times_forward() {
        let local_2030 = 12 * 3_600_000 + 30 * 60_000;
        for (message, minutes) in [
            ("Try again at 8:44 PM.", 14),
            ("try again at 21:07", 37),
            ("resets at 9:07 PM", 37),
            ("resets 9pm", 30),
            ("try again at 12:00 AM", 210),
        ] {
            assert_eq!(
                provider_retry_at_ms(message, local_2030, 8 * 3600),
                Some(local_2030 + minutes * 60_000 + 15_000),
                "{message}"
            );
        }
        let local_2355 = 23 * 3_600_000 + 55 * 60_000;
        assert_eq!(
            provider_retry_at_ms("resets 12am", local_2355, 0),
            Some(DAY_MS + 15_000)
        );
        // Uncap the clock test so we can verify the entire next-day interval.
        for (message, deadline) in [
            ("resets 23:55", DAY_MS + local_2355),
            ("resets 11pm", DAY_MS + 23 * 3_600_000),
        ] {
            assert_eq!(
                parse_with_cap(message, local_2355, 0, 86_500),
                Some(deadline + 15_000)
            );
        }
        assert_eq!(
            provider_retry_at_ms("resets 12pm", 17 * 3_600_000, -6 * 3600),
            Some(18 * 3_600_000 + 15_000)
        );
    }

    #[test]
    fn relative_headers_and_iso_offsets_keep_the_specified_deadline() {
        for (message, delay) in [
            ("try again in 10 minutes", 600_000),
            ("try again in 1h 15m", 4_500_000),
            ("retry in 45s", 45_000),
            ("in 2 hours", 7_200_000),
            ("Retry-After: 120", 120_000),
            ("retry-after: 30", 30_000),
            ("HTTP 429. Retry-After: 30.", 30_000),
        ] {
            assert_eq!(
                provider_retry_at_ms(message, 100, 0),
                Some(100 + delay),
                "{message}"
            );
        }
        let utc = 1_796_303_220_000; // 2026-12-03T13:07:00Z
        for message in [
            "2026-12-03T13:07:00Z",
            "reset: 2026-12-03T21:07:00+08:00",
            "reset: 2026-12-03T07:37:00-0530",
        ] {
            assert_eq!(
                provider_retry_at_ms(message, utc - 60_000, 3600),
                Some(utc),
                "{message}"
            );
        }
        assert_eq!(
            provider_retry_at_ms("2026-12-03T13:07:00.1234Z", utc, 0),
            Some(utc + 123)
        );
        assert_eq!(provider_retry_at_ms("1999-12-31T23:59:59Z", utc, 0), None);
    }

    #[test]
    fn caps_huge_hints_and_ignores_invalid_times() {
        assert_eq!(
            provider_retry_at_ms("in 100000000000000000000 hours", 37, 0),
            Some(37 + 6 * 3_600_000)
        );
        assert_eq!(parse_with_cap("Retry-After: 8000", 123, 0, 2), Some(2123));
        for msg in [
            "try again later",
            "retry in -1s",
            "wait in 2 attempts",
            "resets 13pm",
            "try again at 22:67",
            "try again at 2",
            "2026-02-30T12:34:56Z",
            "Retry-After: 30garbage",
            "resets 25:10",
        ] {
            assert_eq!(provider_retry_at_ms(msg, 0, 0), None, "{msg}");
        }
    }
}
