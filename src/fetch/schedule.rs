//! When to fetch a feed next (docs/design.md §5.2). Pure functions.

use reqwest::header::{CACHE_CONTROL, EXPIRES, HeaderMap, RETRY_AFTER};

pub const MIN_ADAPTIVE: i64 = 60;
pub const MAX_WAIT: i64 = 86_400;
const MIN_FIXED: i64 = 60;
const BACKOFF_START: i64 = 300;
const BACKOFF_MAX: i64 = 6 * 3600;

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub interval_override: Option<i64>,
    pub default_interval: i64,
    /// Median gap between recent entries.
    pub observed_gap: Option<i64>,
    /// Do not fetch earlier than this many seconds (RSS ttl, Cache-Control, Expires).
    pub floor: i64,
}

/// Next fetch after a successful (200/304) response. `jitter` in [-1, 1]
/// spreads fetches by ±10 %.
pub fn after_success(now: i64, plan: &Plan, jitter: f64) -> i64 {
    let target = match plan.interval_override {
        Some(i) => i.max(MIN_FIXED),
        None => plan.observed_gap.map_or(plan.default_interval, |g| (g / 2).clamp(MIN_ADAPTIVE, MAX_WAIT)),
    };
    let wait = target.max(plan.floor);
    let spread = (wait as f64 * 0.1 * jitter.clamp(-1.0, 1.0)) as i64;
    // An explicit override may exceed a day; adaptive scheduling may not.
    let cap = MAX_WAIT.max(plan.interval_override.unwrap_or(0));
    // Jitter must not push adaptive polling below its 1-minute floor, nor any fetch below the server's floor.
    let lo = if plan.interval_override.is_none() && plan.observed_gap.is_some() { MIN_ADAPTIVE } else { MIN_FIXED };
    let lo = lo.max(plan.floor.min(cap));
    now.saturating_add(wait.saturating_add(spread).clamp(lo, cap))
}

/// Next attempt after a failure. `error_count` already includes this failure.
pub fn after_failure(now: i64, error_count: i64, retry_after: Option<i64>) -> i64 {
    if let Some(at) = retry_after {
        return at.clamp(now + 60, now + MAX_WAIT);
    }
    let exp = (error_count - 1).clamp(0, 16) as u32;
    now + BACKOFF_START.saturating_mul(1 << exp).min(BACKOFF_MAX)
}

/// `Retry-After` as an absolute Unix time (delta-seconds or HTTP-date).
pub fn retry_after(headers: &HeaderMap, now: i64) -> Option<i64> {
    let v = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    match v.parse::<i64>() {
        Ok(secs) => Some(now.saturating_add(secs.max(0))),
        Err(_) => http_date(v),
    }
}

/// Seconds the server asks us to wait via `Cache-Control: max-age` or `Expires`. Directive names are
/// case-insensitive; `no-cache` or `no-store` mean there is nothing to wait for, whatever `Expires` says.
pub fn cache_floor(headers: &HeaderMap, now: i64) -> Option<i64> {
    let mut max_age = None;
    for value in headers.get_all(CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok()) {
        for directive in value.split(',') {
            let (name, arg) = match directive.split_once('=') {
                Some((n, a)) => (n.trim(), Some(a.trim().trim_matches('"'))),
                None => (directive.trim(), None),
            };
            if name.eq_ignore_ascii_case("no-cache") || name.eq_ignore_ascii_case("no-store") {
                return Some(0);
            }
            if name.eq_ignore_ascii_case("max-age") && max_age.is_none() {
                max_age = arg.and_then(|a| a.parse::<i64>().ok());
            }
        }
    }
    let expires =
        || headers.get(EXPIRES).and_then(|v| v.to_str().ok()).and_then(http_date).map(|t| t.saturating_sub(now));
    max_age.or_else(expires).map(|s| s.clamp(0, MAX_WAIT))
}

fn http_date(v: &str) -> Option<i64> {
    let t = httpdate::parse_http_date(v).ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_796_025_600; // Mon 2026-11-30 08:00:00 UTC

    fn plan() -> Plan {
        Plan { default_interval: 3600, ..Default::default() }
    }

    #[test]
    fn success_intervals() {
        assert_eq!(after_success(NOW, &plan(), 0.0), NOW + 3600);
        assert_eq!(after_success(NOW, &plan(), 1.0), NOW + 3960);
        assert_eq!(after_success(NOW, &plan(), -1.0), NOW + 3240);
        // Adaptive: half the observed gap, clamped.
        assert_eq!(after_success(NOW, &Plan { observed_gap: Some(1200), ..plan() }, 0.0), NOW + 600);
        assert_eq!(after_success(NOW, &Plan { observed_gap: Some(60), ..plan() }, 0.0), NOW + 60);
        assert_eq!(after_success(NOW, &Plan { observed_gap: Some(60), ..plan() }, -1.0), NOW + 60);
        assert_eq!(after_success(NOW, &Plan { observed_gap: Some(10 * 86_400), ..plan() }, 0.0), NOW + 86_400);
        assert_eq!(after_success(NOW, &Plan { interval_override: Some(1), ..plan() }, 0.0), NOW + 60);
        assert_eq!(after_success(NOW, &Plan { interval_override: Some(1), ..plan() }, -1.0), NOW + 60);
        // Override beats adaptive; floor beats both; overrides may exceed a day.
        assert_eq!(
            after_success(NOW, &Plan { interval_override: Some(900), observed_gap: Some(100_000), ..plan() }, 0.0),
            NOW + 900
        );
        assert_eq!(after_success(NOW, &Plan { floor: 7200, ..plan() }, 0.0), NOW + 7200);
        assert_eq!(after_success(NOW, &Plan { floor: 999_999, ..plan() }, 0.0), NOW + 86_400);
        assert_eq!(after_success(NOW, &Plan { interval_override: Some(3 * 86_400), ..plan() }, 0.0), NOW + 3 * 86_400);
    }

    /// An absurd observed gap (or one that would overflow when spread) still gives an adaptive wait in
    /// [1 min, 24 h].
    #[test]
    fn huge_gaps_do_not_overflow() {
        for gap in [i64::MAX / 4, i64::MAX / 2, i64::MAX] {
            for j in [-1.0, 0.0, 1.0] {
                let wait = after_success(NOW, &Plan { observed_gap: Some(gap), ..plan() }, j) - NOW;
                assert!((MIN_ADAPTIVE..=MAX_WAIT).contains(&wait), "gap={gap} jitter={j}: {wait}");
            }
        }
        assert_eq!(after_success(i64::MAX - 10, &plan(), 0.0), i64::MAX);
    }

    /// Negative jitter used to take the wait below the floor the server asked for (Cache-Control, ttl).
    #[test]
    fn jitter_never_goes_below_the_floor() {
        let p = Plan { floor: 7200, ..plan() };
        assert_eq!(after_success(NOW, &p, -1.0), NOW + 7200);
        assert_eq!(after_success(NOW, &p, 1.0), NOW + 7920);
    }

    proptest::proptest! {
        /// After a success the next fetch is at least a minute away and at
        /// most a day (or the explicit override); adaptive waits stay at or
        /// above 1 minute whatever the jitter.
        #[test]
        fn success_waits_stay_in_bounds(
            gap in proptest::option::of(0i64..10_000_000),
            interval_override in proptest::option::of(0i64..1_000_000),
            default_interval in 60i64..200_000,
            floor in 0i64..200_000,
            jitter in -2.0f64..2.0,
        ) {
            let plan = Plan { interval_override, default_interval, observed_gap: gap, floor };
            let wait = after_success(NOW, &plan, jitter) - NOW;
            let cap = MAX_WAIT.max(interval_override.unwrap_or(0));
            proptest::prop_assert!((60..=cap).contains(&wait), "{}", wait);
            if interval_override.is_none() && gap.is_some() {
                proptest::prop_assert!(wait >= MIN_ADAPTIVE, "{}", wait);
            }
            // The server's floor holds whatever the jitter, up to the cap.
            proptest::prop_assert!(wait >= floor.min(cap), "{} < {}", wait, floor);
        }

        /// Any Retry-After delay, however large or negative, gives a time at or after now without overflowing.
        #[test]
        fn retry_after_never_overflows(secs in proptest::num::i64::ANY, now in 0i64..i64::MAX) {
            let mut h = HeaderMap::new();
            h.insert(RETRY_AFTER, secs.to_string().parse().unwrap());
            let at = retry_after(&h, now).unwrap();
            proptest::prop_assert!(at >= now);
        }

        #[test]
        fn failure_waits_stay_in_bounds(errors in 1i64..10_000, retry in proptest::option::of(-1_000_000i64..10_000_000)) {
            let wait = after_failure(NOW, errors, retry.map(|r| NOW + r)) - NOW;
            proptest::prop_assert!((60..=MAX_WAIT).contains(&wait), "{}", wait);
        }
    }

    #[test]
    fn failure_backoff() {
        assert_eq!(after_failure(NOW, 1, None), NOW + 300);
        assert_eq!(after_failure(NOW, 2, None), NOW + 600);
        assert_eq!(after_failure(NOW, 5, None), NOW + 4800);
        assert_eq!(after_failure(NOW, 50, None), NOW + 6 * 3600);
        assert_eq!(after_failure(NOW, 1, Some(NOW + 7200)), NOW + 7200);
        assert_eq!(after_failure(NOW, 1, Some(NOW + 1)), NOW + 60);
        assert_eq!(after_failure(NOW, 1, Some(NOW + 9_999_999)), NOW + 86_400);
    }

    #[test]
    fn header_parsing() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, "120".parse().unwrap());
        assert_eq!(retry_after(&h, NOW), Some(NOW + 120));
        h.insert(RETRY_AFTER, "Mon, 30 Nov 2026 09:00:00 GMT".parse().unwrap());
        assert_eq!(retry_after(&h, NOW), Some(NOW + 3600));
        h.insert(RETRY_AFTER, "soon".parse().unwrap());
        assert_eq!(retry_after(&h, NOW), None);

        let mut h = HeaderMap::new();
        h.insert(CACHE_CONTROL, "public, max-age=1800".parse().unwrap());
        h.insert(EXPIRES, "Mon, 30 Nov 2026 12:00:00 GMT".parse().unwrap());
        assert_eq!(cache_floor(&h, NOW), Some(1800), "max-age wins over Expires");
        h.remove(CACHE_CONTROL);
        assert_eq!(cache_floor(&h, NOW), Some(4 * 3600));
        assert_eq!(cache_floor(&HeaderMap::new(), NOW), None);

        // Directive names are case-insensitive, and no-cache / no-store beat Expires.
        let mut h = HeaderMap::new();
        h.insert(EXPIRES, "Mon, 30 Nov 2026 12:00:00 GMT".parse().unwrap());
        h.insert(CACHE_CONTROL, "public, Max-Age = 900".parse().unwrap());
        assert_eq!(cache_floor(&h, NOW), Some(900));
        for cc in ["no-cache", "private, No-Store", "no-cache, max-age=600"] {
            h.insert(CACHE_CONTROL, cc.parse().unwrap());
            assert_eq!(cache_floor(&h, NOW), Some(0), "{cc}");
        }
    }
}
