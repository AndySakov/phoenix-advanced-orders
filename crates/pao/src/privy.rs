//! Privy server wallets as per-trader delegate keys (README, "Signing: production design").
//!
//! One Privy Solana wallet per trader account, created on the trader's first delegate review,
//! holding no SOL, with one deny-by-default policy attached that allows only Compute Budget,
//! Flight's `proxy_instruction` and Phoenix cancels. The trader delegates its position
//! authority to that wallet's address.
//!
//! Credentials come only from the environment (`PRIVY_APP_ID`, `PRIVY_APP_SECRET`). The client
//! calls Privy's `signTransaction` RPC only; there is no sign-and-send method here, and signed
//! bytes go to `simulateTransaction` at most.

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use solana_pubkey::Pubkey;

use crate::register::{COMPUTE_BUDGET, FLIGHT, PHOENIX, decode};

pub const PRIVY_API: &str = "https://api.privy.io";

/// sha256("global:<name>")[..8], written out by hand; `tests::discriminators_match_the_sdk`
/// checks them against phoenix-rise.
pub const PROXY_INSTRUCTION: [u8; 8] = [24, 154, 56, 104, 106, 8, 35, 7];
pub const PROXY_INSTRUCTION_WITH_FEE_OVERRIDE: [u8; 8] = [225, 237, 101, 127, 134, 17, 167, 68];
/// `Some(0u64)` in borsh: the only fee override Ratchet sends, for a trader that is the
/// builder's own trader account (Phoenix refuses a fee transfer from an account to itself).
pub const ZERO_FEE_OVERRIDE: [u8; 9] = [1, 0, 0, 0, 0, 0, 0, 0, 0];
/// The Phoenix placements the engine sends through Flight.
pub const PLACE_MARKET_ORDER: [u8; 8] = [90, 118, 192, 252, 192, 99, 39, 145];
pub const PLACE_POSITION_CONDITIONAL_ORDER: [u8; 8] = [65, 108, 83, 129, 76, 193, 92, 143];
pub const CANCEL_CONDITIONAL_ORDER: [u8; 8] = [82, 104, 25, 51, 248, 54, 66, 184];
pub const CREATE_CONDITIONAL_ORDERS_ACCOUNT: [u8; 8] = [201, 6, 112, 61, 231, 15, 57, 248];

/// One allowed instruction: its Anchor name, discriminator and borsh args.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Ix {
    pub name: &'static str,
    #[serde(skip)]
    pub discriminator: [u8; 8],
    /// `(name, anchor type)` in order: the whole of the data after the discriminator.
    #[serde(skip)]
    pub args: &'static [(&'static str, &'static str)],
    /// For a proxy: the inner Phoenix instructions it may carry, by discriminator. The data
    /// after the proxy's discriminator is the inner instruction's.
    #[serde(skip)]
    pub inner: &'static [[u8; 8]],
    /// For a proxy: the exact bytes between its discriminator and the inner instruction.
    #[serde(skip)]
    pub prefix: &'static [u8],
}

/// Who checks a rule's instructions, not just its program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforced {
    /// Privy matches program id only: every instruction of the program.
    PrivyProgram,
    /// Privy matches program id and the instruction (discriminator and exact args).
    PrivyInstruction,
    /// Privy matches program id; the instruction is pinned by Ratchet's own check before
    /// Privy is asked. Privy decodes instruction data only against an Anchor IDL, and Flight's
    /// `proxy_instruction` carries the raw Phoenix instruction after its discriminator, which
    /// no IDL describes (tried on Privy, 2026-12-08: refused).
    PrivyProgramRatchetInstruction,
}

/// What the delegate key may sign, instruction by instruction. Everything else is refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Rule {
    pub name: &'static str,
    #[serde(serialize_with = "base58")]
    pub program: Pubkey,
    /// Empty: any instruction of `program`.
    pub instructions: &'static [Ix],
    pub enforced: Enforced,
}

fn base58<S: serde::Serializer>(p: &Pubkey, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&p.to_string())
}

pub fn rules() -> Vec<Rule> {
    vec![
        Rule {
            name: "Compute Budget",
            program: COMPUTE_BUDGET,
            instructions: &[],
            enforced: Enforced::PrivyProgram,
        },
        Rule {
            name: "Flight order placement",
            program: FLIGHT,
            instructions: &[
                Ix {
                    name: "proxy_instruction",
                    discriminator: PROXY_INSTRUCTION,
                    args: &[],
                    inner: &[PLACE_MARKET_ORDER, PLACE_POSITION_CONDITIONAL_ORDER],
                    prefix: &[],
                },
                Ix {
                    name: "proxy_instruction_with_fee_override",
                    discriminator: PROXY_INSTRUCTION_WITH_FEE_OVERRIDE,
                    args: &[],
                    inner: &[PLACE_MARKET_ORDER, PLACE_POSITION_CONDITIONAL_ORDER],
                    prefix: &ZERO_FEE_OVERRIDE,
                },
            ],
            enforced: Enforced::PrivyProgramRatchetInstruction,
        },
        Rule {
            name: "Phoenix stop cancels",
            program: PHOENIX,
            instructions: &[
                Ix {
                    name: "cancel_conditional_order",
                    discriminator: CANCEL_CONDITIONAL_ORDER,
                    args: &[
                        ("conditional_order_index", "u8"),
                        ("disable_first", "bool"),
                        ("disable_second", "bool"),
                    ],
                    inner: &[],
                    prefix: &[],
                },
                Ix {
                    name: "create_conditional_orders_account",
                    discriminator: CREATE_CONDITIONAL_ORDERS_ACCOUNT,
                    args: &[("capacity", "u8")],
                    inner: &[],
                    prefix: &[],
                },
            ],
            enforced: Enforced::PrivyInstruction,
        },
    ]
}

/// The policy as Privy takes it on `POST /v1/policies`: one ALLOW rule per program, matched
/// by program id and, for [`Enforced::PrivyInstruction`], by discriminator through an Anchor
/// IDL declaring each instruction's exact args. Privy evaluates every instruction and denies
/// whatever no rule allows.
pub fn policy_body() -> Value {
    json!({
        "version": "1.0",
        "name": "Ratchet delegate: Flight placements and Phoenix stop cancels only",
        "chain_type": "solana",
        "rules": rules().iter().map(|r| {
            let mut conditions = vec![json!({
                "field_source": "solana_program_instruction",
                "field": "programId",
                "operator": "eq",
                "value": r.program.to_string(),
            })];
            if r.enforced == Enforced::PrivyInstruction {
                conditions.push(json!({
                    "field_source": "solana_instruction_data",
                    "idl": idl(r),
                    "field": "discriminator",
                    "operator": "in",
                    "value": r.instructions.iter().map(|i| hex(&i.discriminator)).collect::<Vec<_>>(),
                }));
            }
            json!({
                "name": r.name,
                "method": "signTransaction",
                "conditions": conditions,
                "action": "ALLOW",
            })
        }).collect::<Vec<_>>(),
    })
}

/// An Anchor (0.30+) IDL with `rule`'s instructions and their args.
fn idl(rule: &Rule) -> Value {
    json!({
        "address": rule.program.to_string(),
        "metadata": {"name": "ratchet_allowlist", "version": "0.1.0", "spec": "0.1.0"},
        "instructions": rule.instructions.iter().map(|i| json!({
            "name": i.name,
            "discriminator": i.discriminator,
            "accounts": [],
            "args": i.args.iter().map(|(n, t)| json!({"name": n, "type": t})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

fn hex(d: &[u8; 8]) -> String {
    d.iter()
        .fold(String::from("0x"), |s, b| s + &format!("{b:02x}"))
}

/// The same rules applied here, before anything goes to Privy, down to the discriminator.
/// Refuses with the first instruction no rule allows.
pub fn check(tx: &[u8]) -> Result<(), String> {
    let d = decode(tx).map_err(|e| format!("not a legacy transaction: {e}"))?;
    let rules = rules();
    for (i, (program, data)) in d.instructions.iter().enumerate() {
        let Some(rule) = rules.iter().find(|r| r.program == *program) else {
            return Err(format!(
                "instruction {i} calls {program}, which no rule allows"
            ));
        };
        let allowed = rule.instructions.is_empty()
            || data.get(..8).is_some_and(|disc| {
                rule.instructions
                    .iter()
                    .any(|ix| ix.discriminator == disc && args_fit(ix, &data[8..]))
            });
        if !allowed {
            return Err(format!(
                "instruction {i} is not one of {} ({})",
                rule.name,
                rule.instructions
                    .iter()
                    .map(|ix| ix.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    Ok(())
}

/// `rest` (the data after the discriminator) is exactly `ix`'s args, or for a proxy, its
/// prefix and one of the inner instructions it may carry.
fn args_fit(ix: &Ix, rest: &[u8]) -> bool {
    if !ix.inner.is_empty() {
        return rest
            .strip_prefix(ix.prefix)
            .and_then(|inner| inner.get(..8))
            .is_some_and(|d| ix.inner.iter().any(|a| a == d));
    }
    rest.len() == ix.args.len()
        && ix.args.iter().zip(rest).all(|((_, t), b)| match *t {
            "u8" => true,
            "bool" => *b <= 1,
            _ => false,
        })
}

/// The Phoenix instruction inside a Flight proxy's `data`, for either proxy the rules allow.
pub fn proxied(data: &[u8]) -> Option<&[u8]> {
    let (disc, rest) = (data.get(..8)?, &data[8..]);
    rules()
        .iter()
        .filter(|r| r.program == FLIGHT)
        .flat_map(|r| r.instructions)
        .find(|ix| !ix.inner.is_empty() && ix.discriminator == disc)
        .and_then(|ix| rest.strip_prefix(ix.prefix))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wallet {
    pub id: String,
    pub address: String,
    #[serde(default)]
    pub policy_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
}

impl Wallet {
    pub fn pubkey(&self) -> anyhow::Result<Pubkey> {
        Ok(self.address.parse()?)
    }
}

/// What the delegate review shows about the trader's Privy wallet.
#[derive(Clone, Debug, Serialize)]
pub struct WalletView {
    pub wallet_id: String,
    pub address: String,
    pub policy_id: String,
    pub rules: Vec<Rule>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Signed {
    /// The transaction with the wallet's signature filled in.
    Signed(Vec<u8>),
    /// Privy declined to sign: its status and message.
    Refused { status: u16, message: String },
}

#[derive(Clone)]
pub struct Config {
    pub app_id: String,
    app_secret: String,
    pub base_url: String,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("app_id", &self.app_id)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn new(app_id: String, app_secret: String, base_url: String) -> Self {
        Self {
            app_id,
            app_secret,
            base_url,
        }
    }

    /// `PRIVY_APP_ID` and `PRIVY_APP_SECRET`, both set and non-empty; `PRIVY_API_URL`
    /// overrides the host (for a fake).
    pub fn from_env() -> Option<Self> {
        let get = |k| {
            std::env::var(k)
                .ok()
                .filter(|v: &String| !v.trim().is_empty())
        };
        Some(Self::new(
            get("PRIVY_APP_ID")?,
            get("PRIVY_APP_SECRET")?,
            get("PRIVY_API_URL").unwrap_or_else(|| PRIVY_API.into()),
        ))
    }
}

/// Privy's wallet REST API, the four calls this app needs.
pub struct Client {
    http: reqwest::Client,
    config: Config,
}

impl Client {
    pub fn new(config: Config) -> Self {
        Self::with_timeout(config, crate::rpc::REQUEST_TIMEOUT)
    }

    pub fn with_timeout(config: Config, timeout: std::time::Duration) -> Self {
        Self {
            http: crate::rpc::http(timeout),
            config,
        }
    }

    pub fn app_id(&self) -> &str {
        &self.config.app_id
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.config.base_url))
            .basic_auth(&self.config.app_id, Some(&self.config.app_secret))
            .header("privy-app-id", &self.config.app_id)
    }

    async fn send(rb: reqwest::RequestBuilder, what: &str) -> anyhow::Result<(u16, Value)> {
        // Errors leave the URL and headers out: they carry the app id and secret. Privy not
        // answering in time, or its answer cut off, is the network's failure.
        let unreachable = |e: reqwest::Error| {
            crate::rpc::Unreachable(format!("Privy {what}: {}", e.without_url()))
        };
        let r = rb.send().await.map_err(unreachable)?;
        let status = r.status().as_u16();
        let text = r.text().await.map_err(unreachable)?;
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if status == 401 {
            anyhow::bail!("Privy {what}: 401, the app id or secret was refused");
        }
        Ok((status, body))
    }

    fn ok(what: &str, (status, body): (u16, Value)) -> anyhow::Result<Value> {
        anyhow::ensure!(
            (200..300).contains(&status),
            "Privy {what}: {status} {}",
            message(&body)
        );
        Ok(body)
    }

    pub async fn create_policy(&self, body: &Value) -> anyhow::Result<String> {
        let r = Self::send(
            self.request(reqwest::Method::POST, "/v1/policies")
                .header("privy-idempotency-key", idempotency_key("policy", body))
                .json(body),
            "create policy",
        )
        .await?;
        let v = Self::ok("create policy", r)?;
        v["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("Privy create policy: no id in {v}"))
    }

    /// A new Solana wallet with `policy_id` attached, labelled `external_id`. Retrying the
    /// same request returns the same wallet.
    pub async fn create_wallet(
        &self,
        policy_id: &str,
        external_id: &str,
    ) -> anyhow::Result<Wallet> {
        let body =
            json!({"chain_type": "solana", "policy_ids": [policy_id], "external_id": external_id});
        let r = Self::send(
            self.request(reqwest::Method::POST, "/v1/wallets")
                .header("privy-idempotency-key", idempotency_key("wallet", &body))
                .json(&body),
            "create wallet",
        )
        .await?;
        let wallet: Wallet = serde_json::from_value(Self::ok("create wallet", r)?)?;
        wallet.pubkey()?;
        anyhow::ensure!(
            wallet.policy_ids.iter().any(|p| p == policy_id),
            "Privy created wallet {} without the policy",
            wallet.id
        );
        Ok(wallet)
    }

    /// The wallet labelled `external_id`, if there is one.
    pub async fn find_wallet(&self, external_id: &str) -> anyhow::Result<Option<Wallet>> {
        let (status, body) = Self::send(
            self.request(
                reqwest::Method::GET,
                &format!("/v1/wallets/ext_wal_{external_id}"),
            ),
            "find wallet",
        )
        .await?;
        if status == 404 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(Self::ok(
            "find wallet",
            (status, body),
        )?)?))
    }

    /// Labels an existing wallet with `external_id` (write-once on Privy).
    pub async fn set_external_id(
        &self,
        wallet_id: &str,
        external_id: &str,
    ) -> anyhow::Result<Wallet> {
        let r = Self::send(
            self.request(reqwest::Method::PATCH, &format!("/v1/wallets/{wallet_id}"))
                .json(&json!({"external_id": external_id})),
            "update wallet",
        )
        .await?;
        Ok(serde_json::from_value(Self::ok("update wallet", r)?)?)
    }

    pub async fn get_wallet(&self, id: &str) -> anyhow::Result<Wallet> {
        let r = Self::send(
            self.request(reqwest::Method::GET, &format!("/v1/wallets/{id}")),
            "get wallet",
        )
        .await?;
        Ok(serde_json::from_value(Self::ok("get wallet", r)?)?)
    }

    /// Replaces `wallet_id`'s policy with `policy_id` (ownerless wallets: the app secret is
    /// enough).
    pub async fn set_policy(&self, wallet_id: &str, policy_id: &str) -> anyhow::Result<Wallet> {
        let r = Self::send(
            self.request(reqwest::Method::PATCH, &format!("/v1/wallets/{wallet_id}"))
                .json(&json!({"policy_ids": [policy_id]})),
            "update wallet",
        )
        .await?;
        let wallet: Wallet = serde_json::from_value(Self::ok("update wallet", r)?)?;
        anyhow::ensure!(
            wallet.policy_ids == [policy_id],
            "Privy kept policies {:?} on {wallet_id}",
            wallet.policy_ids
        );
        Ok(wallet)
    }

    /// Asks Privy to sign `tx` (legacy, unsigned slots zeroed) as `wallet_id`. Sign only:
    /// Privy returns the bytes and broadcasts nothing.
    pub async fn sign_transaction(&self, wallet_id: &str, tx: &[u8]) -> anyhow::Result<Signed> {
        let (status, body) = Self::send(
            self.request(
                reqwest::Method::POST,
                &format!("/v1/wallets/{wallet_id}/rpc"),
            )
            .json(&json!({
                "method": "signTransaction",
                "params": {"transaction": B64.encode(tx), "encoding": "base64"},
            })),
            "sign",
        )
        .await?;
        if status == 429 || (500..600).contains(&status) {
            return Err(crate::rpc::Unreachable(format!(
                "Privy sign: {status} {}",
                message(&body)
            ))
            .into());
        }
        if (400..500).contains(&status) {
            return Ok(Signed::Refused {
                status,
                message: message(&body),
            });
        }
        let body = Self::ok("sign", (status, body))?;
        let signed = body["data"]["signed_transaction"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Privy sign: no signed_transaction"))?;
        Ok(Signed::Signed(B64.decode(signed)?))
    }
}

/// An idempotency key that changes whenever `body` does: Privy refuses a reused key with a
/// different body, and keeps keys for 24 hours.
fn idempotency_key(what: &str, body: &Value) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(body.to_string().as_bytes());
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("ratchet-{what}-{hex}")
}

/// The external id a trader's wallet carries, so any server with this app's credentials
/// finds it (`GET /v1/wallets/ext_wal_<id>`) instead of creating another.
pub fn external_id(trader: Pubkey) -> String {
    format!("ratchet-delegate-{trader}")
}

fn message(body: &Value) -> String {
    body.get("error")
        .or_else(|| body.get("message"))
        .map_or_else(
            || body.to_string(),
            |m| m.as_str().map_or_else(|| m.to_string(), str::to_string),
        )
}

/// Which Privy wallet each trader delegates to, and the policy they carry: ids and addresses
/// only, kept in `keys/` (git-ignored), one file per Privy app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Store {
    policy_id: Option<String>,
    /// The policy body `policy_id` was created from, so a changed policy gets a new id.
    policy: Option<Value>,
    wallets: BTreeMap<String, Wallet>,
}

/// The app's Privy side: the client, the per-trader wallets, and the policy.
pub struct Privy {
    client: Client,
    path: PathBuf,
    store: tokio::sync::Mutex<Store>,
    /// Wallets this process may still create: the delegate route is public.
    new_wallets_left: std::sync::atomic::AtomicUsize,
}

/// Default for [`Privy::new_wallets_left`].
pub const MAX_NEW_WALLETS: usize = 200;

impl Privy {
    pub fn new(config: Config, keys_dir: &std::path::Path) -> anyhow::Result<Self> {
        let path = keys_dir.join(format!("privy-{}.json", file_safe(&config.app_id)));
        let store = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            client: Client::new(config),
            path,
            store: tokio::sync::Mutex::new(store),
            new_wallets_left: MAX_NEW_WALLETS.into(),
        })
    }

    pub fn from_env(keys_dir: &std::path::Path) -> anyhow::Result<Option<Self>> {
        Config::from_env()
            .map(|c| Self::new(c, keys_dir))
            .transpose()
    }

    /// Lets this process create at most `n` more wallets.
    pub fn with_new_wallet_cap(self, n: usize) -> Self {
        self.new_wallets_left
            .store(n, std::sync::atomic::Ordering::SeqCst);
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    fn save(&self, store: &Store) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(store)?)?;
        std::fs::rename(tmp, &self.path)?;
        Ok(())
    }

    async fn policy_id(&self, store: &mut Store) -> anyhow::Result<String> {
        let body = policy_body();
        if let (Some(id), Some(p)) = (&store.policy_id, &store.policy)
            && *p == body
        {
            return Ok(id.clone());
        }
        let id = self.client.create_policy(&body).await?;
        store.policy_id = Some(id.clone());
        store.policy = Some(body);
        self.save(store)?;
        Ok(id)
    }

    /// `trader`'s wallet, created with the policy on first use. Idempotent.
    pub async fn wallet_for(&self, trader: Pubkey) -> anyhow::Result<WalletView> {
        let mut store = self.store.lock().await;
        let policy_id = self.policy_id(&mut store).await?;
        let key = trader.to_string();
        let found = match store.wallets.get(&key) {
            Some(w) => Some(w.clone()),
            // Another server (or an earlier store) may have created it.
            None => self.client.find_wallet(&external_id(trader)).await?,
        };
        let wallet = match found {
            Some(w) if w.policy_ids == [policy_id.clone()] => w,
            Some(w) => self.client.set_policy(&w.id, &policy_id).await?,
            None => {
                let left = self
                    .new_wallets_left
                    .load(std::sync::atomic::Ordering::SeqCst);
                anyhow::ensure!(
                    left > 0,
                    "this server has created its quota of Privy wallets"
                );
                self.new_wallets_left
                    .store(left - 1, std::sync::atomic::Ordering::SeqCst);
                self.client
                    .create_wallet(&policy_id, &external_id(trader))
                    .await?
            }
        };
        if store.wallets.get(&key) != Some(&wallet) {
            store.wallets.insert(key, wallet.clone());
            self.save(&store)?;
        }
        Ok(view(wallet, &policy_id))
    }

    /// Labels `wallet_id`, a wallet created before wallets carried an external id, as
    /// `trader`'s, so every server reuses it. Changes nothing else; refuses a wallet already
    /// labelled for someone else.
    pub async fn adopt(&self, trader: Pubkey, wallet_id: &str) -> anyhow::Result<Wallet> {
        let mut store = self.store.lock().await;
        let ext = external_id(trader);
        let w = self.client.get_wallet(wallet_id).await?;
        let w = match w.external_id.as_deref() {
            Some(e) if e == ext => w,
            Some(e) => anyhow::bail!("wallet {wallet_id} is already labelled {e}"),
            None => self.client.set_external_id(wallet_id, &ext).await?,
        };
        store.wallets.insert(trader.to_string(), w.clone());
        self.save(&store)?;
        Ok(w)
    }

    /// `trader`'s wallet if one was created; never calls Privy.
    pub async fn known(&self, trader: Pubkey) -> Option<Wallet> {
        self.store
            .lock()
            .await
            .wallets
            .get(&trader.to_string())
            .cloned()
    }

    /// Checks `tx` against [`rules`] here, then asks Privy to sign it as `trader`'s wallet.
    /// A transaction the local check refuses never reaches Privy.
    pub async fn sign(&self, trader: Pubkey, tx: &[u8]) -> anyhow::Result<Signed> {
        let wallet = self
            .known(trader)
            .await
            .ok_or_else(|| anyhow::anyhow!("no Privy wallet for {trader}"))?;
        if let Err(e) = check(tx) {
            return Ok(Signed::Refused {
                status: 0,
                message: format!("refused before Privy: {e}"),
            });
        }
        self.client.sign_transaction(&wallet.id, tx).await
    }
}

fn view(wallet: Wallet, policy_id: &str) -> WalletView {
    WalletView {
        wallet_id: wallet.id,
        address: wallet.address,
        policy_id: policy_id.to_string(),
        rules: rules(),
    }
}

fn file_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub mod fake;
pub mod proof;

/// `pao privy proof [trader]`.
pub async fn cli(args: Vec<String>) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("proof") => proof::run(args[1..].to_vec()).await,
        Some("adopt") if args.len() == 3 => {
            let privy = Privy::from_env(std::path::Path::new("keys"))?
                .ok_or_else(|| anyhow::anyhow!("PRIVY_APP_ID and PRIVY_APP_SECRET must be set"))?;
            let w = privy.adopt(args[1].parse()?, &args[2]).await?;
            println!("{} ({}) is now {:?}", w.address, w.id, w.external_id);
            Ok(())
        }
        _ => anyhow::bail!(
            "usage: pao privy proof [trader_account] | pao privy adopt <trader_account> <wallet_id>"
        ),
    }
}

#[cfg(test)]
mod tests;
