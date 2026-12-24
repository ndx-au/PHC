//! Bounded, process-local per-client token buckets, shared by both transports.
use crate::config::ServerSection;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RateLimitKey {
    Ip(IpAddr),
    #[cfg(feature = "ndx-ingress")]
    Ndx {
        network: [u8; 32],
        device: [u8; 32],
    },
}

pub(crate) struct RateLimiter {
    rate: f64,
    burst: f64,
    capacity: usize,
    clients: Mutex<HashMap<RateLimitKey, Bucket>>,
}
struct Bucket {
    tokens: f64,
    updated: Instant,
}
impl RateLimiter {
    pub fn new(cfg: &ServerSection) -> Self {
        Self {
            rate: cfg.requests_per_second as f64,
            burst: cfg.request_burst as f64,
            capacity: cfg.rate_limit_clients,
            clients: Mutex::new(HashMap::new()),
        }
    }
    pub fn check(&self, ip: RateLimitKey, now: Instant) -> Result<(), u64> {
        if self.rate == 0.0 {
            return Ok(());
        }
        let ip = match ip {
            RateLimitKey::Ip(IpAddr::V6(v)) => v
                .to_ipv4_mapped()
                .map(|a| RateLimitKey::Ip(IpAddr::V4(a)))
                .unwrap_or(ip),
            _ => ip,
        };
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if !clients.contains_key(&ip) && clients.len() >= self.capacity {
            // Only fully refilled clients can be forgotten without granting extra tokens.
            clients.retain(|_, b| {
                b.tokens + now.saturating_duration_since(b.updated).as_secs_f64() * self.rate
                    < self.burst
            });
            if clients.len() >= self.capacity {
                return Err((self.burst / self.rate).ceil().max(1.0) as u64);
            }
        }
        let b = clients.entry(ip).or_insert(Bucket {
            tokens: self.burst,
            updated: now,
        });
        b.tokens = (b.tokens + now.saturating_duration_since(b.updated).as_secs_f64() * self.rate)
            .min(self.burst);
        b.updated = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - b.tokens) / self.rate).ceil().max(1.0) as u64)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn burst_refill_capacity_and_mapped_addresses() {
        let limiter = RateLimiter::new(&ServerSection {
            requests_per_second: 2,
            request_burst: 2,
            rate_limit_clients: 1,
            ..Default::default()
        });
        let now = Instant::now();
        let ip = RateLimitKey::Ip("127.0.0.1".parse().unwrap());
        assert_eq!(limiter.check(ip, now), Ok(()));
        assert_eq!(
            limiter.check(RateLimitKey::Ip("::ffff:127.0.0.1".parse().unwrap()), now),
            Ok(())
        );
        assert_eq!(limiter.check(ip, now), Err(1));
        assert!(
            limiter
                .check(RateLimitKey::Ip("192.0.2.1".parse().unwrap()), now)
                .is_err()
        );
        assert_eq!(limiter.clients.lock().unwrap().len(), 1);
        assert_eq!(limiter.check(ip, now + Duration::from_millis(500)), Ok(()));
        assert_eq!(
            limiter.check(
                RateLimitKey::Ip("192.0.2.1".parse().unwrap()),
                now + Duration::from_secs(2)
            ),
            Ok(())
        );
        assert_eq!(limiter.clients.lock().unwrap().len(), 1);
    }
}
