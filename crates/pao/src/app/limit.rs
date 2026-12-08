//! Per-client rate limits and caps for public traffic.
//!
//! Behind the Cloudflare Tunnel every request reaches the socket from cloudflared on this
//! machine and carries `CF-Connecting-IP` (Cloudflare sets it; a client can't), so that is
//! the client. A peer that isn't loopback (the LAN, with `--bind`) is keyed by its own
//! address, whatever it claims. A loopback request without the header is "direct".

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Who a request is from, for limits and caps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client(pub String);

impl Client {
    /// `peer` is `None` only when a test drives the router without a socket.
    pub fn of(peer: Option<SocketAddr>, cf_connecting_ip: Option<&str>) -> Self {
        Self(match peer.map(|p| p.ip().to_canonical()) {
            Some(ip) if !ip.is_loopback() => key(ip),
            _ => match cf_connecting_ip {
                Some(h) => h.trim().parse().map_or_else(|_| "unparsed".into(), key),
                None => "direct".into(),
            },
        })
    }
}

/// An IPv4 address, or an IPv6 address's /64: one subscriber usually holds a whole /64.
fn key(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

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
/// New clients share this bucket while the table is full of active ones.
const OVERFLOW: &str = "overflow";

#[derive(Default)]
pub struct Limiter {
    buckets: Mutex<Buckets>,
}

#[derive(Default)]
struct Buckets {
    map: HashMap<(String, Class), (f64, Instant)>,
    pruned: Option<Instant>,
}

impl Limiter {
    /// Takes one token from the client's bucket for `class`, or says how many seconds until
    /// one is back.
    pub fn take(&self, client: &str, class: Class, now: Instant) -> Result<(), u64> {
        let (burst, per_min) = class.rate();
        let per_sec = per_min / 60.0;
        let mut b = self.buckets.lock().expect("unpoisoned");
        let key = (client.to_string(), class);
        let mut key = if b.map.contains_key(&key) || b.map.len() < MAX_CLIENTS {
            key
        } else {
            (OVERFLOW.to_string(), class)
        };
        if key.0 == OVERFLOW
            && b.pruned
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            // Drop clients whose buckets have refilled: they lose nothing. At most once a
            // second, so a full table doesn't cost a scan per request.
            b.pruned = Some(now);
            b.map.retain(|(c, class), (tokens, at)| {
                let (burst, m) = class.rate();
                c == OVERFLOW || *tokens + now.duration_since(*at).as_secs_f64() * m / 60.0 < burst
            });
            if b.map.len() < MAX_CLIENTS {
                key.0 = client.to_string();
            }
        }
        let (tokens, at) = b.map.entry(key).or_insert((burst, now));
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

/// A capped resource (streams, demos): at most `per_client` held by one client and `total`
/// by everyone. A [`Slot`] gives its place back when dropped.
pub struct Slots {
    per_client: usize,
    total: usize,
    held: Mutex<(usize, HashMap<String, usize>)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Client,
    Everyone,
}

impl Slots {
    pub fn new(per_client: usize, total: usize) -> Arc<Self> {
        Arc::new(Self {
            per_client,
            total,
            held: Mutex::default(),
        })
    }

    pub fn take(self: &Arc<Self>, client: &Client) -> Result<Slot, Refused> {
        let mut held = self.held.lock().expect("unpoisoned");
        let (all, by) = &mut *held;
        let mine = by.get(&client.0).copied().unwrap_or(0);
        if mine >= self.per_client {
            return Err(Refused::Client);
        }
        if *all >= self.total {
            return Err(Refused::Everyone);
        }
        *all += 1;
        by.insert(client.0.clone(), mine + 1);
        Ok(Slot {
            slots: self.clone(),
            client: client.0.clone(),
        })
    }
}

pub struct Slot {
    slots: Arc<Slots>,
    client: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = self.slots.held.lock().expect("unpoisoned");
        let (all, by) = &mut *held;
        *all -= 1;
        if let Some(n) = by.get_mut(&self.client) {
            *n -= 1;
            if *n == 0 {
                by.remove(&self.client);
            }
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
    fn a_full_table_sends_new_clients_to_one_shared_bucket() {
        let l = Limiter::default();
        let t0 = Instant::now();
        for i in 0..MAX_CLIENTS {
            l.take(&format!("c{i}"), Class::Heavy, t0).unwrap();
        }
        // Every bucket is partly spent, so nothing can be pruned: newcomers share.
        for _ in 0..20 {
            assert_eq!(l.take("new-a", Class::Heavy, t0), Ok(()));
        }
        assert_eq!(l.take("new-b", Class::Heavy, t0), Err(1));
        assert_eq!(l.buckets.lock().unwrap().map.len(), MAX_CLIENTS + 1);
        // A minute on, the old buckets have refilled and are pruned.
        let later = t0 + Duration::from_secs(60);
        assert_eq!(l.take("new-b", Class::Heavy, later), Ok(()));
        assert!(l.buckets.lock().unwrap().map.len() <= 3);
    }

    #[test]
    fn slots_cap_each_client_and_everyone_and_come_back_when_dropped() {
        let s = Slots::new(1, 2);
        let a = s.take(&Client("a".into())).unwrap();
        assert_eq!(s.take(&Client("a".into())).err(), Some(Refused::Client));
        let _b = s.take(&Client("b".into())).unwrap();
        assert_eq!(s.take(&Client("c".into())).err(), Some(Refused::Everyone));
        drop(a);
        assert!(s.take(&Client("c".into())).is_ok());
    }

    #[test]
    fn only_a_loopback_peer_is_believed_about_who_it_is_for() {
        let local: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.9:50000".parse().unwrap();
        assert_eq!(
            Client::of(Some(local), Some("203.0.113.9")).0,
            "203.0.113.9"
        );
        assert_eq!(Client::of(Some(local), None).0, "direct");
        assert_eq!(Client::of(Some(lan), Some("203.0.113.9")).0, "192.168.1.9");
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:50000".parse().unwrap();
        assert_eq!(
            Client::of(Some(mapped), Some("203.0.113.9")).0,
            "203.0.113.9"
        );
        assert_eq!(
            Client::of(Some(local), Some("2001:db8:1:2:aaaa::1")).0,
            "2001:db8:1:2::/64"
        );
        assert_eq!(
            Client::of(Some(local), Some("2001:db8:1:2:bbbb::9")).0,
            "2001:db8:1:2::/64"
        );
        assert_eq!(Client::of(Some(local), Some("junk")).0, "unparsed");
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
