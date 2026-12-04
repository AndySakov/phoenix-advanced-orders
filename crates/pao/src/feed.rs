//! The live mark feed: Phoenix's public WebSocket mark-price channel, one subscription per
//! market, merged onto one channel the core reads through det.

use phoenix_rise::api::{PhoenixWSClient, SubscriptionHandle};
use tokio::sync::mpsc;

use crate::mark::MarkTick;

/// Keeps the WebSocket client and its subscriptions alive; dropping it stops the feed.
pub struct LiveFeed {
    _client: PhoenixWSClient,
    _handles: Vec<SubscriptionHandle>,
}

/// Subscribes to `symbols`' mark prices until `until`, when the channel closes. Call inside a
/// tokio runtime.
pub fn subscribe(
    symbols: &[String],
    until: tokio::time::Instant,
) -> anyhow::Result<(LiveFeed, mpsc::Receiver<MarkTick>)> {
    let client = PhoenixWSClient::new_from_env()?;
    let (tx, rx) = mpsc::channel(4096);
    let mut handles = Vec::new();
    for symbol in symbols {
        let (mut updates, handle) = client.subscribe_to_mark_price(symbol.clone())?;
        handles.push(handle);
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Ok(Some(u)) = tokio::time::timeout_at(until, updates.recv()).await {
                let tick = MarkTick {
                    symbol: u.symbol,
                    slot: u.slot,
                    slot_index: u.slot_index,
                    mark_price: u.mark_price,
                };
                if tx.send(tick).await.is_err() {
                    break;
                }
            }
        });
    }
    Ok((
        LiveFeed {
            _client: client,
            _handles: handles,
        },
        rx,
    ))
}
