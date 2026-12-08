//! Named presets for `GET /api/templates`: one click arms an order kind with these params.
//! Each maps to a kind `POST /api/orders` takes, with its params as that endpoint reads them.

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Template {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub kind: &'static str,
    /// Whether the order runs on one position (the UI asks for a symbol) or on the whole
    /// trader account.
    pub scope: Scope,
    pub params: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Position,
    Account,
}

pub fn templates() -> Vec<Template> {
    vec![
        Template {
            id: "protect-my-gains",
            name: "Protect my gains",
            description: "A 1.5% trailing stop on every position, and on any position you open \
                          later. Each stop only ever moves in your favour.",
            kind: "auto_protect",
            scope: Scope::Account,
            params: json!({ "trail_bps": 150 }),
        },
        Template {
            id: "weekend-mode",
            name: "Weekend mode",
            description: "A tighter 0.75% trailing stop on every position while you're away, \
                          including positions opened later.",
            kind: "auto_protect",
            scope: Scope::Account,
            params: json!({ "trail_bps": 75 }),
        },
        Template {
            id: "breakeven-after-2pct",
            name: "Breakeven after +2%",
            description: "Once the price has moved 2% in your favour from your entry, move the \
                          position's stop to the entry price. Never loosens a tighter stop.",
            kind: "breakeven",
            scope: Scope::Position,
            params: json!({ "trigger_profit_pct": 2.0 }),
        },
        Template {
            id: "trail-1pct",
            name: "Trailing stop 1%",
            description: "A native Phoenix stop 1% behind the best price since arming, \
                          ratcheted as the price moves your way.",
            kind: "trailing",
            scope: Scope::Position,
            params: json!({ "trail_bps": 100 }),
        },
        Template {
            id: "cap-loss-100",
            name: "Cap my loss at $100",
            description: "Close every position on the account, reduce-only, once their \
                          unrealized loss together reaches $100.",
            kind: "drawdown_guard",
            scope: Scope::Account,
            params: json!({ "max_loss_usdc": 100.0 }),
        },
        Template {
            id: "liquidation-buffer",
            name: "Stay clear of liquidation",
            description: "While the account's margin ratio (collateral over maintenance margin) \
                          is under 1.5, trim the position 25% at a time, reduce-only. Phoenix \
                          can liquidate under 1.0.",
            kind: "liquidation_buffer",
            scope: Scope::Position,
            params: json!({ "min_margin_ratio": 1.5, "trim_pct": 25.0 }),
        },
        Template {
            id: "funding-guard",
            name: "Cut expensive funding",
            description: "If the position pays more than 1 bp (0.01%) an hour in funding for an \
                          hour straight, close half of it, reduce-only.",
            kind: "funding_guard",
            scope: Scope::Position,
            params: json!({ "max_funding_bps_per_hour": 1.0, "sustain_minutes": 60.0, "close_pct": 50.0 }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The params each kind requires, from the API contract.
    fn required(kind: &str) -> &'static [&'static str] {
        match kind {
            "auto_protect" => &["trail_bps"],
            "breakeven" => &["trigger_profit_pct"],
            "trailing" => &["trail_bps"],
            "drawdown_guard" => &["max_loss_usdc"],
            "liquidation_buffer" => &["min_margin_ratio", "trim_pct"],
            "funding_guard" => &["max_funding_bps_per_hour", "sustain_minutes", "close_pct"],
            other => panic!("template uses a kind with no contract here: {other}"),
        }
    }

    #[test]
    fn every_template_carries_its_kinds_required_params() {
        for t in templates() {
            let params = t.params.as_object().expect("params is an object");
            for key in required(t.kind) {
                assert!(params.contains_key(*key), "{} lacks {key}", t.id);
            }
        }
    }

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<_> = templates().iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), templates().len());
    }

    #[test]
    fn serialises_as_the_api_shape() {
        let v = serde_json::to_value(&templates()[0]).unwrap();
        assert_eq!(
            v,
            json!({
                "id": "protect-my-gains",
                "name": "Protect my gains",
                "description": "A 1.5% trailing stop on every position, and on any position you \
                                open later. Each stop only ever moves in your favour.",
                "kind": "auto_protect",
                "scope": "account",
                "params": { "trail_bps": 150 }
            })
        );
    }
}
