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
