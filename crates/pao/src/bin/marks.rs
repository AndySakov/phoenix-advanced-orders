//! `marks record <seconds> <out.det> [SYMBOL...]`: record Phoenix's live mark prices.
//! `marks replay <file.det>`: replay a recording through the same core.

use pao::recording::{MarkConfig, record_live, replay};

fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("record") => {
            let seconds = args.get(1).ok_or_else(usage)?.parse()?;
            let out = args.get(2).ok_or_else(usage)?;
            let mut symbols: Vec<String> = args[3..].to_vec();
            if symbols.is_empty() {
                symbols = vec!["SOL".into(), "BTC".into()];
            }
            let (file, summary) = record_live(&MarkConfig { symbols, seconds })?;
            std::fs::write(out, &file)?;
            std::fs::write(format!("{out}.summary.txt"), &summary)?;
            print!("{summary}");
            eprintln!("wrote {} bytes to {out}", file.len());
        }
        Some("replay") => {
            let path = args.get(1).ok_or_else(usage)?;
            let (config, summary) = replay(&std::fs::read(path)?)?;
            eprintln!("config: {config:?}");
            print!("{summary}");
            if let Ok(live) = std::fs::read_to_string(format!("{path}.summary.txt")) {
                anyhow::ensure!(live == summary, "replay differs from the live run");
                eprintln!("replay matches the live run's summary");
            }
        }
        Some("dump") => {
            let path = args.get(1).ok_or_else(usage)?;
            for r in det::file::decode_log_file(&std::fs::read(path)?)? {
                let tick = (r.source == det::Source::Event)
                    .then(|| r.payload.split_first())
                    .flatten()
                    .and_then(|(_, b)| <pao::mark::MarkTick as det::Recordable>::decode(b));
                match tick {
                    Some(t) => println!(
                        "{} {} {} {} {}",
                        r.arrived.unix_nanos / 1_000_000,
                        t.symbol,
                        t.slot,
                        t.slot_index,
                        t.mark_price
                    ),
                    None => println!("{} {:?} {} bytes", r.seq, r.source, r.payload.len()),
                }
            }
        }
        _ => return Err(usage()),
    }
    Ok(())
}

fn usage() -> anyhow::Error {
    anyhow::anyhow!("usage: marks record <seconds> <out.det> [SYMBOL...] | marks replay <file.det>")
}
