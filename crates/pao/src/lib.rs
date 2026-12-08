//! Phoenix advanced orders: trailing stops and cross-market conditionals for Phoenix perps,
//! placed through Flight. Shadow mode only: transactions are built and simulated, never sent.

pub mod account;
pub mod app;
pub mod chain;
pub mod core;
pub mod cross;
pub mod delegate;
pub mod delegation;
pub mod events;
pub mod executor;
pub mod feed;
pub mod fees;
pub mod hawkeye;
pub mod landing;
pub mod live;
pub mod mark;
pub mod orders;
pub mod persist;
pub mod privy;
pub mod recording;
pub mod register;
pub mod report;
pub mod rpc;
pub mod runs;
pub mod runtime;
pub mod session;
pub mod templates;
pub mod trailing;

/// Picks rustls' crypto provider. det's archive pulls in aws-lc-rs and Phoenix's HTTP client
/// pulls in ring, so rustls can't choose one itself. Call once at startup.
pub fn init_tls() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
