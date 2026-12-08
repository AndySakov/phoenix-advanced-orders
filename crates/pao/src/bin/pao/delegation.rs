//! `pao delegation`: print the review the app shows before the wallet signs a delegation or a
//! revoke, or read a signed one back. Simulation only; nothing is signed or sent.
//!
//! ```text
//! pao delegation delegate <owner> <trader> [--app-key KEY]   # default: keys/delegate.json
//! pao delegation revoke <owner> <trader>
//! pao delegation verify delegate|revoke <owner> <trader> <signature> [--app-key KEY]
//! ```

use std::path::Path;

use pao::delegation::{self, Action};
use pao::rpc::SolanaRpc;
use solana_pubkey::Pubkey;

const USAGE: &str = "usage: pao delegation (delegate|revoke) <owner> <trader> [--app-key KEY] \
    | pao delegation verify (delegate|revoke) <owner> <trader> <signature> [--app-key KEY]";

pub async fn run(mut args: Vec<String>) -> anyhow::Result<()> {
    let app_key = match args.iter().position(|a| a == "--app-key") {
        Some(i) => {
            anyhow::ensure!(i + 1 < args.len(), "--app-key needs a value");
            let k = args.remove(i + 1).parse()?;
            args.remove(i);
            k
        }
        None => pao::delegate::delegate_pubkey(Path::new("keys"))?,
    };
    let verify = args.first().map(String::as_str) == Some("verify");
    if verify {
        args.remove(0);
    }
    let action = match args.first().map(String::as_str) {
        Some("delegate") => Action::Delegate { app_key },
        Some("revoke") => Action::Revoke,
        _ => anyhow::bail!("{USAGE}"),
    };
    let key = |i: usize| -> anyhow::Result<Pubkey> {
        Ok(args
            .get(i)
            .ok_or_else(|| anyhow::anyhow!("{USAGE}"))?
            .parse()?)
    };
    let (owner, trader) = (key(1)?, key(2)?);
    let rpc = SolanaRpc::from_env();
    let out = if verify {
        let sig = args.get(3).ok_or_else(|| anyhow::anyhow!("{USAGE}"))?;
        serde_json::to_string_pretty(
            &delegation::verify(&rpc, owner, trader, action, sig, None).await?,
        )?
    } else {
        serde_json::to_string_pretty(&delegation::prepare(&rpc, owner, trader, action).await?)?
    };
    println!("{out}");
    Ok(())
}
