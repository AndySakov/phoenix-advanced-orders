//! Session-aware exit for equity perps: flatten a position a set lead before the market
//! leaves regular trading. Phoenix's public calendar endpoint
//! (`/v1/market/{symbol}/next-market-calendar-transition`) gives the current state, `open` or
//! `afterHours`, and the next transition. Times are unix milliseconds.

use phoenix_rise::types::next_market_calendar_transition::{
    MarketCalendarStateView, NextMarketCalendarTransition,
};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketState {
    Open,
    AfterHours,
}

/// The calendar endpoint's answer: the state now, and the next transition if one is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Calendar {
    pub current: MarketState,
    pub next: Option<(MarketState, i64)>,
}

impl From<MarketCalendarStateView> for MarketState {
    fn from(view: MarketCalendarStateView) -> Self {
        match view {
            MarketCalendarStateView::Open => Self::Open,
            MarketCalendarStateView::AfterHours => Self::AfterHours,
        }
    }
}

impl From<&NextMarketCalendarTransition> for Calendar {
    fn from(t: &NextMarketCalendarTransition) -> Self {
        Self {
            current: t.current_state.into(),
            next: t
                .next_market_state
                .zip(t.utc_next_transition)
                .map(|(state, at)| (state.into(), at.timestamp_millis())),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    ZeroLead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Close the whole position now with a reduce-only IOC: the market leaves regular
    /// trading at `closes_at_ms`.
    Flatten {
        now_ms: i64,
        closes_at_ms: i64,
        client_order_id: u128,
    },
}

/// Fires once per `Open` → `AfterHours` transition, from `lead` before it. A clock read
/// past the transition while the calendar still says `Open` (a stale answer) fires late
/// rather than never.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionExit {
    id: String,
    lead_ms: i64,
    fired_for: Option<i64>,
}

impl SessionExit {
    pub fn new(id: impl Into<String>, lead_minutes: u32) -> Result<Self, ConfigError> {
        if lead_minutes == 0 {
            return Err(ConfigError::ZeroLead);
        }
        Ok(Self {
            id: id.into(),
            lead_ms: i64::from(lead_minutes) * 60_000,
            fired_for: None,
        })
    }

    /// When it fires under `calendar`, if the market is open and heading after hours.
    pub fn fires_at(&self, calendar: Calendar) -> Option<i64> {
        match calendar {
            Calendar {
                current: MarketState::Open,
                next: Some((MarketState::AfterHours, at)),
            } => Some(at.saturating_sub(self.lead_ms)),
            _ => None,
        }
    }

    pub fn on_clock(&mut self, now_ms: i64, calendar: Calendar) -> Option<Step> {
        let fires_at = self.fires_at(calendar)?;
        let (_, closes_at_ms) = calendar.next?;
        if now_ms < fires_at || self.fired_for == Some(closes_at_ms) {
            return None;
        }
        self.fired_for = Some(closes_at_ms);
        Some(Step::Flatten {
            now_ms,
            closes_at_ms,
            client_order_id: client_order_id(&self.id, closes_at_ms),
        })
    }
}

/// The first 16 bytes (LE) of sha256(id ‖ transition time LE): the same transition always
/// gives the same id.
fn client_order_id(id: &str, closes_at_ms: i64) -> u128 {
    let digest = Sha256::new()
        .chain_update(id.as_bytes())
        .chain_update(closes_at_ms.to_le_bytes())
        .finalize();
    u128::from_le_bytes(digest[..16].try_into().expect("16 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Friday 2026-12-11 20:00 ET, when US equities on Phoenix go after hours.
    const FRI_CLOSE: i64 = 1_797_037_200_000;
    const MIN: i64 = 60_000;

    fn open_until(at: i64) -> Calendar {
        Calendar {
            current: MarketState::Open,
            next: Some((MarketState::AfterHours, at)),
        }
    }

    #[test]
    fn it_fires_once_from_the_lead_before_the_close() {
        let mut exit = SessionExit::new("nvda-long", 15).unwrap();
        let cal = open_until(FRI_CLOSE);
        assert_eq!(exit.fires_at(cal), Some(FRI_CLOSE - 15 * MIN));
        assert_eq!(exit.on_clock(FRI_CLOSE - 15 * MIN - 1, cal), None);
        let Some(Step::Flatten {
            now_ms,
            closes_at_ms,
            ..
        }) = exit.on_clock(FRI_CLOSE - 15 * MIN, cal)
        else {
            panic!("didn't fire");
        };
        assert_eq!((now_ms, closes_at_ms), (FRI_CLOSE - 15 * MIN, FRI_CLOSE));
        assert_eq!(exit.on_clock(FRI_CLOSE - 10 * MIN, cal), None);
    }

    #[test]
    fn it_fires_again_for_the_next_close() {
        let mut exit = SessionExit::new("nvda-long", 15).unwrap();
        assert!(
            exit.on_clock(FRI_CLOSE - MIN, open_until(FRI_CLOSE))
                .is_some()
        );
        let next_week = FRI_CLOSE + 7 * 24 * 60 * MIN;
        assert!(
            exit.on_clock(next_week - MIN, open_until(next_week))
                .is_some()
        );
    }

    #[test]
    fn a_stale_open_answer_past_the_close_still_fires() {
        let mut exit = SessionExit::new("nvda-long", 15).unwrap();
        assert!(
            exit.on_clock(FRI_CLOSE + MIN, open_until(FRI_CLOSE))
                .is_some()
        );
    }

    #[test]
    fn after_hours_or_an_unknown_transition_does_nothing() {
        let mut exit = SessionExit::new("nvda-long", 15).unwrap();
        let after_hours = Calendar {
            current: MarketState::AfterHours,
            next: Some((MarketState::Open, FRI_CLOSE)),
        };
        let unknown = Calendar {
            current: MarketState::Open,
            next: None,
        };
        assert_eq!(exit.fires_at(after_hours), None);
        assert_eq!(exit.on_clock(FRI_CLOSE, after_hours), None);
        assert_eq!(exit.on_clock(FRI_CLOSE, unknown), None);
    }

    #[test]
    fn the_same_close_gives_the_same_client_order_id() {
        let fire = |id: &str| match SessionExit::new(id, 15)
            .unwrap()
            .on_clock(FRI_CLOSE, open_until(FRI_CLOSE))
        {
            Some(Step::Flatten {
                client_order_id, ..
            }) => client_order_id,
            None => panic!("didn't fire"),
        };
        assert_eq!(fire("nvda-long"), fire("nvda-long"));
        assert_ne!(fire("nvda-long"), fire("tsla-long"));
    }

    #[test]
    fn the_endpoint_answer_parses() {
        let json = include_str!("../../../data/calendar/NVDA-next-transition.json");
        let t: NextMarketCalendarTransition = serde_json::from_str(json).unwrap();
        assert_eq!(
            Calendar::from(&t),
            Calendar {
                current: MarketState::AfterHours,
                // Sunday 2026-12-06 20:00 ET, the overnight session's open.
                next: Some((MarketState::Open, 1_796_605_200_000)),
            }
        );
    }

    #[test]
    fn a_zero_lead_is_refused() {
        assert_eq!(SessionExit::new("x", 0), Err(ConfigError::ZeroLead));
    }
}
