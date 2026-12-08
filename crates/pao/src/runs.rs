//! Summaries of the shadow runs saved in `data/shadow`: how many transactions each simulated,
//! how many failed and why, what filled and what the fills paid the builder.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;

use crate::executor::{our_builder, stand_in_builder};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RunSummary {
    pub run: String,
    /// The Flight builder on the run's `builder` line: "ours", "stand-in", "placeholder",
    /// "other" or "none".
    pub builder: &'static str,
    pub sims_ok: u32,
    pub sims_failed: u32,
    pub fills: u32,
    /// Builder fees in the run's simulations, in quote lots (1 USDC is 10^6), from every
    /// simulation in the file: a run that simulates alternatives (a keeper race, a guard
    /// turned off) counts each one.
    pub builder_fee_quote_lots: u64,
    pub failures: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Sim {
    Ok,
    Failed(String),
}

/// A line's simulation result, in any of the formats the shadow binaries print.
fn sim_result(line: &str) -> Option<Sim> {
    let l = line.trim();
    if let Some(i) = l.find("sim at slot ") {
        let rest = l[i..].split_once(": ")?.1;
        return Some(if rest.starts_with("ok") {
            Sim::Ok
        } else {
            Sim::Failed(error_name(rest))
        });
    }
    if l.starts_with("sim ok") {
        return Some(Sim::Ok);
    }
    if let Some(rest) = l.strip_prefix("sim ") {
        return Some(Sim::Failed(error_name(rest)));
    }
    if let Some(rest) = l.strip_prefix("simulation: ") {
        return Some(match rest.split_once("failed: ") {
            Some((_, e)) => Sim::Failed(error_name(e)),
            None => Sim::Ok,
        });
    }
    if l.starts_with("==") || l.starts_with("slot ") {
        let err = l.rsplit_once(" err ")?.1;
        return Some(if err == "none" {
            Sim::Ok
        } else {
            Sim::Failed(error_name(err))
        });
    }
    None
}

/// The error's name: Phoenix's decoded name, the RPC's error string, or `Custom N`.
fn error_name(s: &str) -> String {
    let after = s
        .split_once("at instruction ")
        .map_or(s, |(_, r)| {
            r.trim_start_matches(|c: char| c.is_ascii_digit())
        })
        .trim_start();
    let word: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        return word;
    }
    if let Some((_, c)) = s.split_once("\"Custom\":") {
        let n: String = c.chars().take_while(char::is_ascii_digit).collect();
        return format!("Custom {n}");
    }
    s.split('"')
        .find(|t| {
            t.len() > 1
                && t.chars().all(|c| c.is_ascii_alphanumeric())
                && t.starts_with(|c: char| c.is_ascii_uppercase())
                && *t != "InstructionError"
        })
        .map_or_else(|| "unknown".into(), str::to_string)
}

fn number_after<'a>(s: &'a str, prefix: &str) -> Vec<&'a str> {
    s.match_indices(prefix)
        .filter_map(|(i, _)| {
            let rest = &s[i + prefix.len()..];
            let end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            (end > 0).then(|| &rest[..end])
        })
        .collect()
}

fn builder_fee_quote_lots(line: &str) -> u64 {
    line.match_indices("builder fee ")
        .filter_map(|(i, p)| {
            let (n, unit) = line[i + p.len()..].split_once(' ')?;
            if unit.starts_with("quote lots") {
                n.parse().ok()
            } else if unit.starts_with("USDC") {
                // The demo prints USDC to 4 decimals.
                n.parse::<f64>().ok().map(|u| (u * 1e6).round() as u64)
            } else {
                None
            }
        })
        .sum()
}

fn fills(line: &str) -> u32 {
    let n = number_after(line, "filled ").len()
        + number_after(line, "· sold ").len()
        + number_after(line, "· bought back ").len()
        + usize::from(line.trim_start().starts_with("trade by "));
    u32::try_from(n).expect("few")
}

/// The builder on the run's `builder` header line.
fn builder_named(text: &str) -> &'static str {
    let Some(line) = text.lines().map(str::trim).find(|l| {
        l.strip_prefix("builder")
            .is_some_and(|r| r.starts_with(':') || r.starts_with(' ') && !r.starts_with(" fee"))
    }) else {
        return "none";
    };
    if line.contains(&our_builder().to_string()) {
        "ours"
    } else if line.contains(&stand_in_builder().to_string()) {
        "stand-in"
    } else if line.contains("placeholder") {
        "placeholder"
    } else {
        "other"
    }
}

/// `… retried N more times … with the same result`: the demo folds identical retries.
fn folded_retries(line: &str) -> u32 {
    if !line.contains("with the same result") {
        return 0;
    }
    number_after(line, "retried ")
        .first()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

pub fn summarise(run: &str, text: &str) -> RunSummary {
    let builder = builder_named(text);
    let mut s = RunSummary {
        run: run.to_string(),
        builder,
        ..RunSummary::default()
    };
    let mut last = None;
    for line in text.lines() {
        if let Some(sim) = sim_result(line) {
            last = Some(sim);
            s.count(last.as_ref(), 1);
        }
        s.count(last.as_ref(), folded_retries(line));
        // A failed simulation reverts its fills: count only what an ok one shows.
        if last == Some(Sim::Ok) {
            s.fills += fills(line);
            s.builder_fee_quote_lots += builder_fee_quote_lots(line);
        }
    }
    s.failures = s
        .failures
        .into_iter()
        .map(|f| phoenix_name(text, &f).unwrap_or(f))
        .collect();
    s
}

/// `Custom N` named from Phoenix's error catalog, when the run's logs show Phoenix's program
/// failing first with that code.
fn phoenix_name(text: &str, failure: &str) -> Option<String> {
    let code: u32 = failure.strip_prefix("Custom ")?.parse().ok()?;
    let first = text
        .lines()
        .find(|l| l.contains(&format!("failed: custom program error: {code:#x}")))?;
    if !first.contains(&crate::register::PHOENIX.to_string()) {
        return None;
    }
    phoenix_rise::ix::diagnostics::decode_program_error(&crate::register::PHOENIX, code)
        .map(|e| e.name.to_string())
}

impl RunSummary {
    fn count(&mut self, sim: Option<&Sim>, n: u32) {
        match sim {
            Some(_) if n == 0 => {}
            Some(Sim::Ok) => self.sims_ok += n,
            Some(Sim::Failed(e)) => {
                self.sims_failed += n;
                self.failures.insert(e.clone());
            }
            None => {}
        }
    }
}

/// Every `.txt` run in `dir`, by name.
pub fn read_dir(dir: &Path) -> anyhow::Result<Vec<RunSummary>> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "txt"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|p| {
            let name = p.file_stem().unwrap_or_default().to_string_lossy();
            Ok(summarise(&name, &std::fs::read_to_string(p)?))
        })
        .collect()
}

/// A Markdown table of `runs`, with totals of runs and simulations.
pub fn table(runs: &[RunSummary]) -> String {
    let mut out = String::from(
        "| Run | Builder | Simulated | Failed | Fills | Builder fees in the run (USDC) | Failures |\n\
         |---|---|--:|--:|--:|--:|---|\n",
    );
    for r in runs {
        let fee = if r.builder_fee_quote_lots == 0 {
            "".to_string()
        } else {
            format!("{:.4}", r.builder_fee_quote_lots as f64 / 1e6)
        };
        let failures: Vec<&str> = r.failures.iter().map(String::as_str).collect();
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {fee} | {} |\n",
            r.run,
            r.builder,
            r.sims_ok + r.sims_failed,
            r.sims_failed,
            r.fills,
            failures.join(", ")
        ));
    }
    let sims: u32 = runs.iter().map(|r| r.sims_ok + r.sims_failed).sum();
    let failed: u32 = runs.iter().map(|r| r.sims_failed).sum();
    out.push_str(&format!(
        "\n{} runs, {sims} transactions simulated against mainnet, {failed} failed (many on purpose: \
         the denied withdraws, the wrong signer, our builder before onboarding). Nothing was sent.\n",
        runs.len()
    ));
    out
}

/// `pao report [dir]`: the table for `dir` (default `data/shadow`).
pub fn run(argv: Vec<String>) -> anyhow::Result<()> {
    anyhow::ensure!(argv.len() <= 1, "usage: pao report [dir]");
    let dir = argv.first().map_or("data/shadow", String::as_str);
    print!("{}", table(&read_dir(Path::new(dir))?));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_simulation_format() {
        let cases = [
            (
                "    sim at slot 477568940: ok, Some(47298) CU, stops after [(1, 5586)]",
                Sim::Ok,
            ),
            (
                "   sim at slot 477602996: FAILED at instruction 2: {\"InstructionError\":[2,\"IncorrectAuthority\"]}",
                Sim::Failed("IncorrectAuthority".into()),
            ),
            (
                "    sim at slot 1: FAILED at instruction 2 OrderReduceOnlyIncreaseExposure (Program log: x)",
                Sim::Failed("OrderReduceOnlyIncreaseExposure".into()),
            ),
            (
                "   sim at slot 1: FAILED at instruction 3 MarginInsufficientCollateral: {\"InstructionError\":[3,{\"Custom\":5}]}",
                Sim::Failed("MarginInsufficientCollateral".into()),
            ),
            ("        sim ok · 223204 CU · sold 241 lots", Sim::Ok),
            (
                "        sim FAILED at instruction 2 TraderCapabilityDenied",
                Sim::Failed("TraderCapabilityDenied".into()),
            ),
            (
                "== real position authority, flight: 876 bytes, slot 478301505, units Some(184280), err none",
                Sim::Ok,
            ),
            (
                "== our local delegate, flight: 876 bytes, slot 1, units Some(1), err {\"InstructionError\":[1,\"IncorrectAuthority\"]}",
                Sim::Failed("IncorrectAuthority".into()),
            ),
            (
                "== owner wallet, flight without the position-authority tail: err {\"InstructionError\":[1,{\"Custom\":4106}]}",
                Sim::Failed("Custom 4106".into()),
            ),
            (
                "   slot 1, units Some(2), err \"AccountNotFound\"",
                Sim::Failed("AccountNotFound".into()),
            ),
            ("simulation: slot 1, 2 CU, ok", Sim::Ok),
            (
                "simulation: slot 1, 2 CU, failed: \"InvalidAccountForFee\"",
                Sim::Failed("InvalidAccountForFee".into()),
            ),
        ];
        for (line, want) in cases {
            assert_eq!(sim_result(line), Some(want), "{line}");
        }
        for line in [
            "slot 477548665  rate limited (wanted 55.92)",
            "every transaction is built for real, signed by nobody, and simulated against Solana mainnet; nothing is sent",
            "withdraw 0.01 USDC (10000 base units), simulated, never sent",
            "summary 3 transactions simulated, 0 failed · builder fees 0.1487 USDC · position 482 → 0",
        ] {
            assert_eq!(sim_result(line), None, "{line}");
        }
    }

    #[test]
    fn counts_fills_and_builder_fees_in_both_units() {
        let text = format!(
            "builder: stand-in {} (x)\n\
             slot 1  backstop\n\
             \x20   sim at slot 2: ok, Some(1) CU, 2 fill(s): [filled 905 lots for 513135000 quote lots; filled 906 lots for 513702000 quote lots], position after 0, builder fee 256770 quote lots from A to B\n\
             \x20 trade by X: Ask 1529 base lots for 945992300 quote lots, fee 331098 quote lots, position after 0\n\
             \x20 builder fee 472830 quote lots from X to Y\n\
             \x20       sim ok · 223204 CU · sold 241 lots (2.41 SOL) at avg 61.7400 for 148.79 USDC · Phoenix fee 0.0521 · builder fee 0.0744 USDC (5 bps, Flight) · position after 241\n\
             summary 3 transactions simulated, 0 failed · builder fees 0.1487 USDC\n",
            stand_in_builder()
        );
        let s = summarise("r", &text);
        assert_eq!(s.builder, "stand-in");
        assert_eq!(s.sims_ok, 2);
        assert_eq!(s.sims_failed, 0);
        assert_eq!(s.fills, 4);
        assert_eq!(s.builder_fee_quote_lots, 256_770 + 472_830 + 74_400);
    }

    #[test]
    fn a_failed_simulation_s_fills_are_not_counted() {
        let text = "\
== real position authority, unwrapped: 636 bytes, slot 1, units Some(1), err none
  trade by X: Ask 1529 base lots for 945992300 quote lots, fee 331098 quote lots, position after 0
== real position authority, flight: 876 bytes, slot 2, units Some(2), err {\"InstructionError\":[1,{\"Custom\":16385}]}
  Program EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih failed: custom program error: 0x4001
  trade by X: Ask 1529 base lots for 945992300 quote lots, fee 331098 quote lots, position after 0
  builder fee 472830 quote lots from X to Y
";
        let s = summarise("r", text);
        assert_eq!((s.sims_ok, s.sims_failed), (1, 1));
        assert_eq!(s.fills, 1);
        assert_eq!(s.builder_fee_quote_lots, 0);
        assert_eq!(
            s.failures.iter().collect::<Vec<_>>(),
            ["TraderCapabilityDenied"]
        );
    }

    #[test]
    fn a_custom_code_another_program_raised_stays_a_number() {
        let text = "\
   slot 1, units Some(1), err {\"InstructionError\":[2,{\"Custom\":1}]}
   Program 11111111111111111111111111111111 failed: custom program error: 0x1
";
        let s = summarise("r", text);
        assert_eq!(s.failures.iter().collect::<Vec<_>>(), ["Custom 1"]);
    }

    #[test]
    fn the_saved_demo_runs_match_their_own_summary_lines() {
        let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/shadow"));
        let runs = read_dir(dir).unwrap();
        let get = |name: &str| runs.iter().find(|r| r.run == name).unwrap();

        let stand_in = get("demo-replay-4jFc9m-stand-in");
        assert_eq!(stand_in.builder, "stand-in");
        assert_eq!((stand_in.sims_ok, stand_in.sims_failed), (3, 0));
        assert_eq!(stand_in.builder_fee_quote_lots, 148_800);

        let ours = get("demo-replay-4jFc9m-ours");
        assert_eq!(ours.builder, "ours");
        assert_eq!(
            (ours.sims_ok + ours.sims_failed, ours.sims_failed),
            (78, 77)
        );
        assert!(ours.failures.contains("TraderCapabilityDenied"));
        assert_eq!(ours.builder_fee_quote_lots, 0);

        assert_eq!(get("register-page-check-already-builder").builder, "none");
        assert_eq!(get("close-long-M5dSGm").builder, "placeholder");

        let ours_close = get("close-long-78uctj-ours");
        assert_eq!(ours_close.fills, 1, "only the unwrapped close filled");
        assert!(ours_close.failures.contains("TraderCapabilityDenied"));

        let denied = get("withdraw-denied-78uctj");
        assert_eq!((denied.sims_ok, denied.sims_failed), (1, 2));
        assert_eq!(
            denied.failures.iter().collect::<Vec<_>>(),
            ["IncorrectAuthority"]
        );
    }
}
