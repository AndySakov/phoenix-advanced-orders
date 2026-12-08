//! Per-client rate limits for public traffic. Behind the Cloudflare Tunnel every request
//! carries `CF-Connecting-IP` (Cloudflare sets it; a client can't), so that is the client.
//! A request without it came straight to the socket from this machine (or the LAN with
//! `--bind`) and shares one bucket.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Reads and static files.
    Light,
    /// Anything that changes state, opens a stream, or reads the chain.
    Heavy,
}

impl Class {
    /// (burst, per minute)
    fn rate(self) -> (f64, f64) {
        match self {
            Self::Light => (120.0, 600.0),
            Self::Heavy => (20.0, 60.0),
        }
    }

    pub fn of(method: &axum::http::Method, path: &str) -> Self {
        let chain_or_stream = [
            "/api/trader/",
            "/api/wallet/",
            "/api/sample-traders",
            "/api/stream",
        ]
        .iter()
        .any(|p| path.starts_with(p));
        if method != axum::http::Method::GET || chain_or_stream {
            Self::Heavy
        } else {
            Self::Light
        }
    }
}

const MAX_CLIENTS: usize = 10_000;

#[derive(Default)]
pub struct Limiter {
    buckets: Mutex<HashMap<(String, Class), (f64, Instant)>>,
}

impl Limiter {
    /// Takes one token from the client's bucket for `class`, or says how many seconds until
    /// one is back.
    pub fn take(&self, client: &str, class: Class, now: Instant) -> Result<(), u64> {
        let (burst, per_min) = class.rate();
        let per_sec = per_min / 60.0;
        let mut buckets = self.buckets.lock().expect("unpoisoned");
        if buckets.len() >= MAX_CLIENTS {
            // Drop clients whose buckets have refilled: they lose nothing.
            buckets.retain(|(_, c), (tokens, at)| {
                let (b, m) = c.rate();
                *tokens + now.duration_since(*at).as_secs_f64() * m / 60.0 < b
            });
        }
        let (tokens, at) = buckets
            .entry((client.to_string(), class))
            .or_insert((burst, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * per_sec).min(burst);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - *tokens) / per_sec).ceil() as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_client_gets_its_burst_then_refills_at_the_rate() {
        let l = Limiter::default();
        let t0 = Instant::now();
        for _ in 0..20 {
            assert_eq!(l.take("1.2.3.4", Class::Heavy, t0), Ok(()));
        }
        assert_eq!(l.take("1.2.3.4", Class::Heavy, t0), Err(1));
        assert_eq!(l.take("5.6.7.8", Class::Heavy, t0), Ok(()));
        assert_eq!(l.take("1.2.3.4", Class::Light, t0), Ok(()));
        assert_eq!(
            l.take("1.2.3.4", Class::Heavy, t0 + Duration::from_secs(1)),
            Ok(())
        );
        assert_eq!(
            l.take("1.2.3.4", Class::Heavy, t0 + Duration::from_secs(1)),
            Err(1)
        );
    }

    #[test]
    fn changes_streams_and_chain_reads_are_heavy() {
        use axum::http::Method;
        assert_eq!(Class::of(&Method::POST, "/api/orders"), Class::Heavy);
        assert_eq!(Class::of(&Method::DELETE, "/api/orders/o1"), Class::Heavy);
        assert_eq!(Class::of(&Method::GET, "/api/stream"), Class::Heavy);
        assert_eq!(Class::of(&Method::GET, "/api/trader/x"), Class::Heavy);
        assert_eq!(Class::of(&Method::GET, "/api/orders"), Class::Light);
        assert_eq!(Class::of(&Method::GET, "/app.js"), Class::Light);
    }
}
