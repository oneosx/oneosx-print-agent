//! Per-client token buckets.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Sustained requests per second and burst size.
#[derive(Debug, Clone, Copy)]
pub struct Rate {
    pub per_second: f64,
    pub burst: f64,
}

/// Full buckets are forgotten at most this often, so the map only holds
/// recently active clients.
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);

/// A token bucket per client address. IPv6 clients are grouped by /64,
/// which one subscriber usually gets whole.
pub struct RateLimiter {
    rate: Rate,
    state: Mutex<Buckets>,
}

struct Buckets {
    map: HashMap<IpAddr, Bucket>,
    pruned: Instant,
}

#[derive(Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl RateLimiter {
    pub fn new(rate: Rate) -> Self {
        Self {
            rate,
            state: Mutex::new(Buckets {
                map: HashMap::new(),
                pruned: Instant::now(),
            }),
        }
    }

    /// Takes a token for `ip`; false when its bucket is empty.
    pub fn allow(&self, ip: IpAddr) -> bool {
        self.allow_at(ip, Instant::now())
    }

    fn allow_at(&self, ip: IpAddr, now: Instant) -> bool {
        let rate = self.rate;
        let refill = |bucket: Bucket| {
            let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
            (bucket.tokens + elapsed * rate.per_second).min(rate.burst)
        };
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if now.saturating_duration_since(state.pruned) >= PRUNE_INTERVAL {
            state.map.retain(|_, bucket| refill(*bucket) < rate.burst);
            state.pruned = now;
        }
        let bucket = state.map.entry(key(ip)).or_insert(Bucket {
            tokens: rate.burst,
            updated: now,
        });
        bucket.tokens = refill(*bucket);
        bucket.updated = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.state.lock().map_or(0, |state| state.map.len())
    }
}

fn key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let mut segments = v6.segments();
                segments[4..].fill(0);
                IpAddr::V6(segments.into())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_refill_and_are_per_client() {
        let limiter = RateLimiter::new(Rate {
            per_second: 2.0,
            burst: 3.0,
        });
        let start = Instant::now();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        for _ in 0..3 {
            assert!(limiter.allow_at(a, start));
        }
        assert!(!limiter.allow_at(a, start));
        assert!(limiter.allow_at(b, start));
        // Half a second refills one token at 2/s.
        let later = start + Duration::from_millis(500);
        assert!(limiter.allow_at(a, later));
        assert!(!limiter.allow_at(a, later));
    }

    #[test]
    fn ipv6_groups_by_64_and_mapped_ipv4_is_ipv4() {
        let limiter = RateLimiter::new(Rate {
            per_second: 0.0,
            burst: 1.0,
        });
        let now = Instant::now();
        assert!(limiter.allow_at("2001:db8:1:2::1".parse().unwrap(), now));
        assert!(!limiter.allow_at("2001:db8:1:2:ffff::9".parse().unwrap(), now));
        assert!(limiter.allow_at("2001:db8:1:3::1".parse().unwrap(), now));
        assert!(limiter.allow_at("192.0.2.7".parse().unwrap(), now));
        assert!(!limiter.allow_at("::ffff:192.0.2.7".parse().unwrap(), now));
    }

    #[test]
    fn full_buckets_are_pruned() {
        let limiter = RateLimiter::new(Rate {
            per_second: 10.0,
            burst: 5.0,
        });
        let start = Instant::now();
        assert!(limiter.allow_at("192.0.2.1".parse().unwrap(), start));
        assert_eq!(limiter.len(), 1);
        let later = start + PRUNE_INTERVAL + Duration::from_secs(1);
        assert!(limiter.allow_at("192.0.2.2".parse().unwrap(), later));
        assert_eq!(limiter.len(), 1);
    }
}
