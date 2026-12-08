//! Auto-protect: keep a trailing stop on every position a trader holds, including positions
//! opened after it was armed.
//!
//! Pure. It is fed the trader's positions (signed base lots by symbol) each time the account
//! is read and says which symbols need a trailing stop armed and which trails to drop. A
//! position that goes flat drops its trail; one that flips side drops the old trail and arms a
//! new one on the new side. The trail itself is [`crate::trailing::TrailingStop`]: this only
//! decides where one should run. With `symbols` set, positions on other markets are left alone.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::trailing::PositionSide;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ConfigError {
    TrailOutOfRange,
    /// `symbols` was given but empty: nothing would ever be protected.
    NoSymbols,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TrailOutOfRange => write!(f, "trail_bps must be 1..=9999"),
            Self::NoSymbols => write!(f, "symbols, if given, must name at least one market"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Arm a trailing stop of the configured trail on this position.
    Arm { symbol: String, side: Side },
    /// The position this trail guarded is flat or has flipped side: stop running it.
    Drop { symbol: String, side: Side },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Long,
    Short,
}

impl From<Side> for PositionSide {
    fn from(s: Side) -> Self {
        match s {
            Side::Long => PositionSide::Long,
            Side::Short => PositionSide::Short,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoProtect {
    trail_bps: u32,
    symbols: Option<Vec<String>>,
    guarded: BTreeMap<String, Side>,
}

impl AutoProtect {
    pub fn new(trail_bps: u32, symbols: Option<Vec<String>>) -> Result<Self, ConfigError> {
        if trail_bps == 0 || trail_bps >= 10_000 {
            return Err(ConfigError::TrailOutOfRange);
        }
        if symbols.as_ref().is_some_and(Vec::is_empty) {
            return Err(ConfigError::NoSymbols);
        }
        Ok(Self {
            trail_bps,
            symbols,
            guarded: BTreeMap::new(),
        })
    }

    pub fn trail_bps(&self) -> u32 {
        self.trail_bps
    }

    /// The positions a trail is running on now.
    pub fn guarded(&self) -> &BTreeMap<String, Side> {
        &self.guarded
    }

    fn covers(&self, symbol: &str) -> bool {
        self.symbols
            .as_ref()
            .is_none_or(|s| s.iter().any(|x| x == symbol))
    }

    /// Takes a full read of the trader's positions. Drops come before arms, each in symbol
    /// order. Feeding the same read twice returns nothing the second time.
    pub fn on_positions(&mut self, positions: &BTreeMap<String, i64>) -> Vec<Step> {
        let wanted: BTreeMap<String, Side> = positions
            .iter()
            .filter(|(symbol, _)| self.covers(symbol))
            .filter_map(|(symbol, &lots)| {
                let side = match lots.signum() {
                    1 => Side::Long,
                    -1 => Side::Short,
                    _ => return None,
                };
                Some((symbol.clone(), side))
            })
            .collect();
        let mut steps = Vec::new();
        self.guarded.retain(|symbol, side| {
            if wanted.get(symbol) == Some(side) {
                return true;
            }
            steps.push(Step::Drop {
                symbol: symbol.clone(),
                side: *side,
            });
            false
        });
        for (symbol, side) in wanted {
            if self.guarded.contains_key(&symbol) {
                continue;
            }
            steps.push(Step::Arm {
                symbol: symbol.clone(),
                side,
            });
            self.guarded.insert(symbol, side);
        }
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(p: &[(&str, i64)]) -> BTreeMap<String, i64> {
        p.iter().map(|(s, l)| (s.to_string(), *l)).collect()
    }

    fn arm(symbol: &str, side: Side) -> Step {
        Step::Arm {
            symbol: symbol.into(),
            side,
        }
    }

    fn drop(symbol: &str, side: Side) -> Step {
        Step::Drop {
            symbol: symbol.into(),
            side,
        }
    }

    #[test]
    fn arms_every_open_position_once() {
        let mut a = AutoProtect::new(150, None).unwrap();
        let first = read(&[("SOL", 120), ("BTC", -3), ("ETH", 0)]);
        assert_eq!(
            a.on_positions(&first),
            vec![arm("BTC", Side::Short), arm("SOL", Side::Long)]
        );
        assert_eq!(a.on_positions(&first), vec![]);
    }

    #[test]
    fn arms_a_position_opened_later() {
        let mut a = AutoProtect::new(150, None).unwrap();
        a.on_positions(&read(&[("SOL", 120)]));
        assert_eq!(
            a.on_positions(&read(&[("SOL", 120), ("ETH", 40)])),
            vec![arm("ETH", Side::Long)]
        );
    }

    #[test]
    fn a_size_change_on_the_same_side_keeps_the_trail() {
        let mut a = AutoProtect::new(150, None).unwrap();
        a.on_positions(&read(&[("SOL", 120)]));
        assert_eq!(a.on_positions(&read(&[("SOL", 60)])), vec![]);
    }

    #[test]
    fn flat_drops_and_a_flip_drops_then_rearms() {
        let mut a = AutoProtect::new(150, None).unwrap();
        a.on_positions(&read(&[("SOL", 120), ("BTC", 2)]));
        assert_eq!(
            a.on_positions(&read(&[("SOL", -50)])),
            vec![
                drop("BTC", Side::Long),
                drop("SOL", Side::Long),
                arm("SOL", Side::Short)
            ]
        );
        assert_eq!(
            a.guarded(),
            &[("SOL".to_string(), Side::Short)].into_iter().collect()
        );
    }

    #[test]
    fn symbols_limit_what_is_protected() {
        let mut a = AutoProtect::new(150, Some(vec!["SOL".into()])).unwrap();
        assert_eq!(
            a.on_positions(&read(&[("SOL", 120), ("BTC", -3)])),
            vec![arm("SOL", Side::Long)]
        );
    }

    #[test]
    fn bad_configs_are_refused() {
        assert_eq!(AutoProtect::new(0, None), Err(ConfigError::TrailOutOfRange));
        assert_eq!(
            AutoProtect::new(10_000, None),
            Err(ConfigError::TrailOutOfRange)
        );
        assert_eq!(
            AutoProtect::new(100, Some(vec![])),
            Err(ConfigError::NoSymbols)
        );
    }
}
