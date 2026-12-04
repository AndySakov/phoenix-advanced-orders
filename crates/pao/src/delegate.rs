//! The local delegate key: a fresh keypair under `keys/` (git-ignored) that holds nothing.
//! Shadow mode never signs with it; only its public key goes into transactions.

use std::path::Path;

use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer as _;

/// The delegate's public key, generating the keypair on first use.
pub fn delegate_pubkey(dir: &Path) -> anyhow::Result<Pubkey> {
    let path = dir.join("delegate.json");
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let kp = Keypair::new();
        std::fs::write(&path, serde_json::to_vec(&kp.to_bytes().to_vec())?)?;
    }
    let bytes: Vec<u8> = serde_json::from_slice(&std::fs::read(&path)?)?;
    Ok(Keypair::try_from(bytes.as_slice())?.pubkey())
}
