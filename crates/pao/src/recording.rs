//! Mark recordings: a det input log of one run's config and marks, as a zstd file.

use det::{ChannelEventSource, InMemorySink, Recorder, RecordingEventSource, Replay, SystemClock};
use serde::{Deserialize, Serialize};

use crate::core::{render_summary, summarise_marks};
use crate::feed;
use crate::mark::MarkTick;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarkConfig {
    pub symbols: Vec<String>,
    pub seconds: u64,
}

/// Records `config.symbols`' live marks for `config.seconds`. Returns the log file's bytes
/// and the run's summary. Runs the core on the current thread.
pub fn record_live(config: &MarkConfig) -> anyhow::Result<(Vec<u8>, String)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let sink = InMemorySink::default();
        let recorder = Recorder::new(Box::new(sink.clone()), Box::new(SystemClock));
        recorder.record_config(serde_json::to_vec(config)?);
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(config.seconds);
        let (_feed, rx) = feed::subscribe(&config.symbols, until)?;
        let mut events = RecordingEventSource::new(Box::new(ChannelEventSource::new(rx)), recorder);
        let summary = summarise_marks(&mut events, None).await;
        Ok((
            det::file::encode_log_file(&sink.records()),
            render_summary(&summary),
        ))
    })
}

/// Replays a mark recording through the same core. Panics if the core diverges.
pub fn replay(file: &[u8]) -> anyhow::Result<(MarkConfig, String)> {
    let records = det::file::decode_log_file(file)?;
    let replay = Replay::new(records);
    let config: MarkConfig = serde_json::from_slice(
        &replay
            .config()
            .ok_or_else(|| anyhow::anyhow!("the recording has no config record"))?,
    )?;
    let mut events = replay.events::<MarkTick>();
    let summary = replay
        .clone()
        .run(async { summarise_marks(&mut events, None).await });
    Ok((config, render_summary(&summary)))
}
