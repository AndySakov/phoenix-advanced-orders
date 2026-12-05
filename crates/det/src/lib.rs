//! Vendored from OmniMarket's `det` (commit bab8805) without the Kafka, object-store and
//! chain-type modules, which pao doesn't use. The input-log file format is unchanged.
//!
//! The det runtime: the only way core code reads time, draws randomness, receives events or
//! calls out. Each trait has a real implementation, a simulated one for tests, a recording
//! wrapper and a replay source.

mod clock;
mod events;
pub mod file;
mod proto;
mod record;
mod replay;
mod rng;
mod rpc;

use std::future::Future;

pub use clock::{Clock, SimClock, SystemClock};
pub use events::{ChannelEventSource, EventSource, SimEventSource};
pub use record::{
    InMemorySink, InputRecord, InvalidInputRecord, Recordable, Recorder, RecordingClock,
    RecordingEventSource, RecordingRng, RecordingRpc, RecordingSink, Source,
};
pub use replay::{Replay, ReplayClock, ReplayEvents, ReplayRng, ReplayRpc};
pub use rng::{Rng, SeededRng, random_lineage_id};
pub use rpc::{ChannelRpc, Rpc, SimRpc};

/// Runs `future` to completion as one task on a current-thread runtime with tokio's clock
/// paused: time moves only when every task is waiting, straight to the next timer.
pub fn run_simulated<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("a current-thread runtime builds")
        .block_on(future)
}
