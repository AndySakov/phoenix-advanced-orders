//! What a restart must not forget, in one SQLite database, `keys/state/ratchet.db` (on Fly,
//! the volume at `/app/keys`, replicated by Litestream when configured): orders with their
//! machines' runtime state, live sends that may still land, each trader's last events, alert
//! registrations, the live rate-limit window, which client placed each order, the fees ledger
//! and the session signing key.
//!
//! The database runs in WAL mode with `synchronous=FULL`, so a committed transaction survives
//! a crash or power cut, and an uncommitted one leaves nothing. A pending send and the order
//! that sent it are committed together, before the send. JSON state files from earlier
//! versions are imported once, in one transaction, then renamed `*.migrated`.
//!
//! [`Store::pending_unreadable`] says when sends that may still land are unknown: a new or
//! replaced volume, a database that was restored from the replica or couldn't be opened, or an
//! older `pending.json` that didn't parse. Live mode then sends nothing until any such send has
//! expired.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension as _, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::runtime::{Event, OrderView};

/// Events kept per trader.
pub const EVENTS_KEPT: usize = 200;
/// The database file in the state directory.
pub const DB: &str = "ratchet.db";
/// Left beside the database by `deploy/fly/start.sh` when it restored the database from the
/// replica; the next open treats pending sends as unknown and removes it.
pub const RESTORED: &str = "ratchet.db.restored";

const RUNTIME: &str = "runtime.json";
const PENDING: &str = "pending.json";
const ALERTS: &str = "alerts.json";
const EVENTS: &str = "events";
const SESSION_KEY: &str = "session.key";

/// Versioned schema changes, applied in order, each in its own transaction and recorded in
/// `migrations`.
const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE orders (
    order_id TEXT PRIMARY KEY,
    trader TEXT NOT NULL,
    state TEXT NOT NULL,
    view TEXT NOT NULL,
    memory TEXT,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE pending_sends (
    trader TEXT PRIMARY KEY,
    signature TEXT NOT NULL,
    last_valid_block_height INTEGER NOT NULL,
    order_id TEXT REFERENCES orders (order_id) ON DELETE SET NULL,
    recorded_ms INTEGER NOT NULL
);
CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    trader TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    event TEXT NOT NULL
);
CREATE INDEX events_by_trader ON events (trader, id);
CREATE INDEX events_by_time ON events (trader, at_ms);
CREATE TABLE alerts (
    trader TEXT PRIMARY KEY,
    token_sha256 TEXT NOT NULL,
    owner TEXT,
    webhook_url TEXT,
    telegram_chat_id TEXT
);
CREATE TABLE live_sends (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    trader TEXT NOT NULL,
    at_ms INTEGER NOT NULL
);
CREATE INDEX live_sends_by_trader ON live_sends (trader, at_ms);
CREATE TABLE order_clients (order_id TEXT PRIMARY KEY, client TEXT NOT NULL);
CREATE TABLE fills (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    order_id TEXT NOT NULL,
    trader TEXT NOT NULL,
    symbol TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    fill TEXT NOT NULL
);
CREATE TABLE session_key (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    key BLOB NOT NULL CHECK (length(key) = 32)
);
"#,
    "ALTER TABLE orders ADD COLUMN held TEXT;",
];

/// A live send that was signed and handed to the RPC and has no final status yet: it may
/// still land, so nothing else is sent for its trader until it settles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSend {
    pub signature: String,
    pub last_valid_block_height: u64,
}

/// An order's sends the network kept from going out, in a row: kept so that after a restart
/// the order's backoff and its 30-minute limit go on, and a fired order sends its held close.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldSends {
    /// When the first of them failed (tick milliseconds).
    pub since_ms: u64,
    pub failures: u32,
    /// The slot from which the held sends go again.
    pub due_slot: u64,
    pub why: String,
    pub closes: Vec<HeldClose>,
}

/// A reduce-only close held to send again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldClose {
    pub symbol: String,
    pub long: bool,
    pub base_lots: u64,
    pub client_order_id: u128,
    /// The mark it was limited off, in ticks: it goes again at the mark then.
    pub mark: u64,
    /// The lots open on its side when it was held.
    pub open_then: u64,
}

/// An order as the runtime keeps it: its view (kind, params, state) and its machine's runtime
/// state ([`crate::runtime::Machine`]'s memory), if it has any worth keeping.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedOrder {
    pub view: OrderView,
    pub memory: Option<serde_json::Value>,
}

/// What the runtime takes back on startup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeState {
    /// The live world's orders by id, finished ones too.
    pub orders: BTreeMap<String, OrderView>,
    /// Each order's machine state, by id, for the orders that saved one.
    pub memory: BTreeMap<String, serde_json::Value>,
    /// Sends that may still land, by trader.
    pub pending: BTreeMap<String, PendingSend>,
    /// Each order's sends the network kept from going out, by id.
    pub held: BTreeMap<String, HeldSends>,
}

/// One trader's alert registration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAlert {
    pub trader: String,
    /// The registration token's SHA-256, hex. The token itself is never stored.
    #[serde(default)]
    pub token_sha256: String,
    /// The token itself, as `alerts.json` files written before tokens were hashed carry it.
    #[serde(default, skip_serializing)]
    pub token: Option<String>,
    pub webhook_url: Option<String>,
    pub telegram_chat_id: Option<String>,
    /// The wallet that proved it owns `trader` when it registered. `None`: saved before
    /// owner auth, by anyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    db: Mutex<Connection>,
    pending_unreadable: bool,
    problems: Mutex<Vec<String>>,
}

impl Store {
    /// Opens (creating, migrating) `dir/ratchet.db`, importing older JSON state files once.
    pub fn open(dir: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        restrict(&dir);
        let path = dir.join(DB);
        let existed = path.exists();
        let mut problems = Vec::new();
        let (db, opened) = match open_db(&path) {
            Ok(c) => (c, existed),
            Err(e) if existed => {
                let aside = format!("{DB}.corrupt-{}", now_ms());
                for ext in ["", "-wal", "-shm"] {
                    let _ = std::fs::rename(
                        dir.join(format!("{DB}{ext}")),
                        dir.join(format!("{aside}{ext}")),
                    );
                }
                problems.push(format!(
                    "{DB} couldn't be opened ({e:#}); moved to {aside}; starting without it"
                ));
                (open_db(&path)?, false)
            }
            Err(e) => return Err(e),
        };
        let mut store = Self {
            dir,
            db: Mutex::new(db),
            pending_unreadable: false,
            problems: Mutex::default(),
        };
        for p in problems {
            store.report(p);
        }
        let imported = store.meta("json_imported")?.is_some();
        let json = [RUNTIME, PENDING, ALERTS, EVENTS]
            .iter()
            .any(|f| store.dir.join(f).exists());
        if !imported {
            store.pending_unreadable = if json {
                store.import_json()?
            } else {
                store.set_meta("json_imported", "none")?;
                // Neither a database nor older files: a new or replaced volume, or a
                // database that couldn't be opened. An earlier machine's sends are unknown.
                !opened
            };
        } else if !opened {
            store.pending_unreadable = true;
        }
        if json {
            store.rename_json();
        }
        store.scrub_alert_tokens();
        let restored = store.dir.join(RESTORED);
        if restored.exists() {
            store.report(format!(
                "{DB} was restored from the replica: sends it didn't record may still land"
            ));
            store.pending_unreadable = true;
            let _ = std::fs::remove_file(&restored);
        }
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether sends that may still land are unknown: see the module docs.
    pub fn pending_unreadable(&self) -> bool {
        self.pending_unreadable
    }

    /// Files and a database that didn't open, and writes that failed, since the server started.
    pub fn problems(&self) -> Vec<String> {
        self.problems.lock().expect("lock").clone()
    }

    /// Reports `problem` in [`Store::problems`] and the log.
    pub fn note(&self, problem: String) {
        self.report(problem);
    }

    fn report(&self, problem: String) {
        eprintln!("pao persist: {problem}");
        self.problems.lock().expect("lock").push(problem);
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().expect("lock")
    }

    /// Runs `f`, reporting a failure as `what`.
    fn write(&self, what: &str, f: impl FnOnce(&mut Connection) -> rusqlite::Result<()>) {
        let r = f(&mut self.db());
        if let Err(e) = r {
            self.report(format!("couldn't save {what}: {e}"));
        }
    }

    fn meta(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .db()
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    fn set_meta(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// The orders, their machine state and the pending sends, as committed.
    pub fn runtime(&self) -> RuntimeState {
        let mut out = RuntimeState {
            pending: self.pending(),
            ..RuntimeState::default()
        };
        let db = self.db();
        let rows = db
            .prepare("SELECT order_id, view, memory, held FROM orders ORDER BY order_id")
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            });
        drop(db);
        match rows {
            Ok(rows) => {
                for (id, view, memory, held) in rows {
                    match serde_json::from_str::<OrderView>(&view) {
                        Ok(v) => {
                            out.orders.insert(id.clone(), v);
                        }
                        Err(e) => self.report(format!("order {id} doesn't parse ({e}); skipped")),
                    }
                    match held.map(|h| serde_json::from_str(&h)) {
                        Some(Ok(h)) => {
                            out.held.insert(id.clone(), h);
                        }
                        Some(Err(e)) => self.report(format!(
                            "order {id}'s held sends don't parse ({e}); a close it held isn't sent"
                        )),
                        None => {}
                    }
                    if let Some(m) = memory.and_then(|m| serde_json::from_str(&m).ok()) {
                        out.memory.insert(id, m);
                    }
                }
            }
            Err(e) => self.report(format!("couldn't read the orders: {e}")),
        }
        out
    }

    pub fn pending(&self) -> BTreeMap<String, PendingSend> {
        let db = self.db();
        let rows = db
            .prepare("SELECT trader, signature, last_valid_block_height FROM pending_sends")
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        PendingSend {
                            signature: r.get(1)?,
                            last_valid_block_height: r.get::<_, i64>(2)? as u64,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            });
        drop(db);
        rows.unwrap_or_else(|e| {
            self.report(format!("couldn't read the pending sends: {e}"));
            BTreeMap::new()
        })
    }

    pub fn put_order(&self, order: &OrderView) {
        self.write("an order", |db| put_order(db, order, None));
    }

    /// Saves `order` with its machine state.
    pub fn put_saved(&self, order: &SavedOrder) {
        self.write("an order", |db| {
            put_order(db, &order.view, Some(order.memory.as_ref()))
        });
    }

    /// Saves an order's machine state.
    pub fn put_memory(&self, order_id: &str, memory: &serde_json::Value) {
        self.write("an order's state", |db| {
            db.execute(
                "UPDATE orders SET memory = ?2, updated_ms = ?3 WHERE order_id = ?1",
                params![order_id, memory.to_string(), now_ms() as i64],
            )
            .map(|_| ())
        });
    }

    /// Saves an order's sends the network kept from going out; `None` clears them.
    pub fn put_held(&self, order_id: &str, held: Option<&HeldSends>) {
        self.write("an order's held sends", |db| {
            let held = held
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
            db.execute(
                "UPDATE orders SET held = ?2, updated_ms = ?3 WHERE order_id = ?1",
                params![order_id, held, now_ms() as i64],
            )
            .map(|_| ())
        });
    }

    pub fn remove_order(&self, order_id: &str) {
        self.write("an order", |db| {
            db.execute("DELETE FROM orders WHERE order_id = ?1", [order_id])
                .map(|_| ())
        });
    }

    /// Records a send about to go out. `Err`: it isn't committed, so it must not be sent.
    pub fn put_pending(&self, trader: &str, pending: PendingSend) -> anyhow::Result<()> {
        self.record_send(trader, &pending, None)
    }

    /// Records a send about to go out and the state of the order sending it, in one
    /// transaction. `Err`: neither is committed, so it must not be sent.
    pub fn record_send(
        &self,
        trader: &str,
        pending: &PendingSend,
        order: Option<&SavedOrder>,
    ) -> anyhow::Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        if let Some(o) = order {
            put_order(&tx, &o.view, Some(o.memory.as_ref()))?;
        }
        tx.execute(
            "INSERT INTO pending_sends (trader, signature, last_valid_block_height, order_id, recorded_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (trader) DO UPDATE SET signature = excluded.signature,
                 last_valid_block_height = excluded.last_valid_block_height,
                 order_id = excluded.order_id, recorded_ms = excluded.recorded_ms",
            params![
                trader,
                pending.signature,
                pending.last_valid_block_height as i64,
                order.map(|o| o.view.order_id.as_str()),
                now_ms() as i64
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Removes `trader`'s pending send, whatever it is: its send settled.
    pub fn remove_pending(&self, trader: &str) {
        self.write("a settled send", |db| {
            db.execute("DELETE FROM pending_sends WHERE trader = ?1", [trader])
                .map(|_| ())
        });
    }

    /// Removes `trader`'s pending send only if it is still `signature`: a newer send keeps its
    /// entry.
    pub fn remove_pending_if(&self, trader: &str, signature: &str) {
        self.write("a settled send", |db| {
            db.execute(
                "DELETE FROM pending_sends WHERE trader = ?1 AND signature = ?2",
                [trader, signature],
            )
            .map(|_| ())
        });
    }

    pub fn alerts(&self) -> Vec<SavedAlert> {
        let db = self.db();
        let rows = db
            .prepare(
                "SELECT trader, token_sha256, owner, webhook_url, telegram_chat_id FROM alerts
                 ORDER BY trader",
            )
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok(SavedAlert {
                        trader: r.get(0)?,
                        token_sha256: r.get(1)?,
                        token: None,
                        owner: r.get(2)?,
                        webhook_url: r.get(3)?,
                        telegram_chat_id: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            });
        drop(db);
        rows.unwrap_or_else(|e| {
            self.report(format!("couldn't read the alerts: {e}"));
            Vec::new()
        })
    }

    /// Replaces every saved alert registration with `alerts`.
    pub fn save_alerts(&self, alerts: &[SavedAlert]) {
        self.write("the alerts", |db| {
            let tx = db.transaction()?;
            tx.execute("DELETE FROM alerts", [])?;
            for a in alerts {
                put_alert(&tx, a)?;
            }
            tx.commit()
        });
    }

    /// Every trader's saved events, oldest first, the last [`EVENTS_KEPT`] each, with when they
    /// happened (Unix ms). Rows that don't parse are skipped and reported.
    pub fn events(&self) -> BTreeMap<String, Vec<(u64, Event)>> {
        let db = self.db();
        let rows = db
            .prepare("SELECT trader, at_ms, event FROM events ORDER BY trader, id")
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)? as u64,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            });
        drop(db);
        let mut out: BTreeMap<String, Vec<(u64, Event)>> = BTreeMap::new();
        let mut bad = 0;
        for (trader, at_ms, event) in rows.unwrap_or_else(|e| {
            self.report(format!("couldn't read the events: {e}"));
            Vec::new()
        }) {
            match serde_json::from_str(&event) {
                Ok(e) => out.entry(trader).or_default().push((at_ms, e)),
                Err(_) => bad += 1,
            }
        }
        if bad > 0 {
            self.report(format!("events: skipped {bad} unreadable row(s)"));
        }
        out
    }

    /// Adds one event for `trader` and drops all but its last [`EVENTS_KEPT`].
    pub fn append_event(&self, trader: &str, at_ms: u64, event: &Event) {
        let Ok(json) = serde_json::to_string(event) else {
            return self.report(format!("couldn't encode an event of {trader}"));
        };
        self.write("an event", |db| {
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO events (trader, at_ms, event) VALUES (?1, ?2, ?3)",
                params![trader, at_ms as i64, json],
            )?;
            trim_events(&tx, trader)?;
            tx.commit()
        });
    }

    pub fn remove_events(&self, trader: &str) {
        self.write("events", |db| {
            db.execute("DELETE FROM events WHERE trader = ?1", [trader])
                .map(|_| ())
        });
    }

    /// Which client placed each order.
    pub fn order_clients(&self) -> BTreeMap<String, String> {
        let db = self.db();
        db.prepare("SELECT order_id, client FROM order_clients")
            .and_then(|mut s| {
                s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            })
            .unwrap_or_default()
    }

    /// Replaces who placed which order with `clients`.
    pub fn save_order_clients(&self, clients: &BTreeMap<String, String>) {
        self.write("who placed each order", |db| {
            let tx = db.transaction()?;
            tx.execute("DELETE FROM order_clients", [])?;
            for (id, c) in clients {
                tx.execute(
                    "INSERT INTO order_clients (order_id, client) VALUES (?1, ?2)",
                    [id, c],
                )?;
            }
            tx.commit()
        });
    }

    /// The live world's fills, oldest first.
    pub fn fills(&self) -> Vec<crate::fees::LedgerEntry> {
        let db = self.db();
        let rows = db
            .prepare("SELECT order_id, trader, symbol, ts_ms, fill FROM fills ORDER BY id")
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? as u64,
                        r.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            });
        drop(db);
        rows.unwrap_or_default()
            .into_iter()
            .filter_map(|(order_id, trader, symbol, ts_ms, fill)| {
                Some(crate::fees::LedgerEntry {
                    order_id,
                    trader,
                    session: None,
                    symbol,
                    ts_ms,
                    fill: serde_json::from_str(&fill).ok()?,
                })
            })
            .collect()
    }

    /// Adds a live-world fill to the ledger. A demo session's isn't kept.
    pub fn add_fill(&self, entry: &crate::fees::LedgerEntry) {
        if entry.session.is_some() {
            return;
        }
        let Ok(fill) = serde_json::to_string(&entry.fill) else {
            return;
        };
        self.write("a fill", |db| {
            db.execute(
                "INSERT INTO fills (order_id, trader, symbol, ts_ms, fill) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![entry.order_id, entry.trader, entry.symbol, entry.ts_ms as i64, fill],
            )
            .map(|_| ())
        });
    }

    /// The key session tokens and sign-in challenges are signed with: the database's, else
    /// the one an earlier version kept in `session.key` (hex), else `fresh()`; saved in the
    /// database either way.
    pub fn session_key(&self, fresh: impl FnOnce() -> [u8; 32]) -> anyhow::Result<[u8; 32]> {
        let saved: Option<Vec<u8>> = self
            .db()
            .query_row("SELECT key FROM session_key WHERE id = 1", [], |r| r.get(0))
            .optional()?;
        if let Some(k) = saved {
            return k
                .try_into()
                .map_err(|_| anyhow::anyhow!("the saved session key isn't 32 bytes"));
        }
        let key = match std::fs::read_to_string(self.dir.join(SESSION_KEY)) {
            Ok(hex) => parse_hex_key(hex.trim())
                .ok_or_else(|| anyhow::anyhow!("{SESSION_KEY} isn't a 32-byte hex key"))?,
            Err(_) => fresh(),
        };
        self.db().execute(
            "INSERT INTO session_key (id, key) VALUES (1, ?1)",
            [key.as_slice()],
        )?;
        Ok(key)
    }

    /// Imports the JSON state files of earlier versions in one transaction. Returns whether
    /// pending sends are unknown (their file, or the orders file that held them before it,
    /// didn't parse).
    fn import_json(&mut self) -> anyhow::Result<bool> {
        let pending_path = self.dir.join(PENDING);
        let had_pending = pending_path.exists();
        let pending: Option<BTreeMap<String, PendingSend>> = self.read(&pending_path);
        let runtime_path = self.dir.join(RUNTIME);
        let had_runtime = runtime_path.exists();
        let runtime: Option<OrdersFile> = self.read(&runtime_path);
        let unknown = (had_pending && pending.is_none())
            || (had_runtime && runtime.is_none() && !had_pending);
        let runtime = runtime.unwrap_or_default();
        let mut pending = pending.unwrap_or_default();
        for (t, p) in runtime.pending {
            pending.entry(t).or_insert(p);
        }
        let alerts: Vec<SavedAlert> = self.read(&self.dir.join(ALERTS)).unwrap_or_default();
        let events = self.read_json_events();
        let (orders, alert_count, event_count) = (
            runtime.orders.len(),
            alerts.len(),
            events.values().map(Vec::len).sum::<usize>(),
        );
        {
            let mut db = self.db();
            let tx = db.transaction()?;
            for o in runtime.orders.values() {
                put_order(&tx, o, None)?;
            }
            for (t, p) in &pending {
                tx.execute(
                    "INSERT INTO pending_sends (trader, signature, last_valid_block_height, recorded_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![t, p.signature, p.last_valid_block_height as i64, now_ms() as i64],
                )?;
            }
            for a in &alerts {
                put_alert(&tx, a)?;
            }
            for (t, evs) in &events {
                let skip = evs.len().saturating_sub(EVENTS_KEPT);
                for (at, e) in evs.iter().skip(skip) {
                    tx.execute(
                        "INSERT INTO events (trader, at_ms, event) VALUES (?1, ?2, ?3)",
                        params![t, *at as i64, serde_json::to_string(e)?],
                    )?;
                }
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('json_imported', ?1)",
                [now_ms().to_string()],
            )?;
            tx.commit()?;
        }
        eprintln!(
            "pao persist: imported {orders} order(s), {} pending send(s), {alert_count} alert \
             registration(s) and {event_count} event(s) from the JSON state files",
            pending.len()
        );
        Ok(unknown)
    }

    /// Renames the imported JSON state files `*.migrated`.
    fn rename_json(&self) {
        for f in [RUNTIME, PENDING, ALERTS, EVENTS] {
            let path = self.dir.join(f);
            if path.exists()
                && let Err(e) = std::fs::rename(&path, self.dir.join(format!("{f}.migrated")))
            {
                self.report(format!("couldn't rename {f} after importing it: {e}"));
            }
        }
    }

    /// Rewrites `alerts.json` and `alerts.json.migrated` with hashes in place of any token
    /// kept in plain text: their registrations are in the database, so those tokens still
    /// work.
    fn scrub_alert_tokens(&self) {
        for f in [ALERTS.to_string(), format!("{ALERTS}.migrated")] {
            let path = self.dir.join(&f);
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(mut alerts) = serde_json::from_slice::<Vec<SavedAlert>>(&bytes) else {
                continue;
            };
            if alerts.iter().all(|a| a.token.is_none()) {
                continue;
            }
            for a in &mut alerts {
                if let Some(t) = a.token.take()
                    && a.token_sha256.is_empty()
                {
                    a.token_sha256 = sha256_hex(&t);
                }
            }
            let text = serde_json::to_string(&alerts).expect("serializes");
            if let Err(e) = crate::app::auth::write_private(&path, &text) {
                self.report(format!("couldn't remove the plain-text tokens in {f}: {e}"));
            }
        }
    }

    /// Each trader's events in `events/` (`<trader>.jsonl`, or `<trader>.json` from before
    /// event files were append-only), oldest first. Lines that don't parse are skipped and
    /// reported.
    fn read_json_events(&self) -> BTreeMap<String, Vec<(u64, Event)>> {
        let mut out = BTreeMap::new();
        let Ok(entries) = std::fs::read_dir(self.dir.join(EVENTS)) else {
            return out;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(trader) = name.strip_suffix(".json").filter(|t| safe_name(t)) {
                let events: Vec<(u64, Event)> = self.read(&path).unwrap_or_default();
                out.insert(trader.to_string(), events);
                continue;
            }
            let Some(trader) = name.strip_suffix(".jsonl").filter(|t| safe_name(t)) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                self.report(format!("couldn't read {}", path.display()));
                continue;
            };
            let (mut events, mut bad) = (Vec::new(), 0);
            for line in text.lines() {
                match serde_json::from_str::<SavedEventLine>(line) {
                    Ok(l) => events.push((l.at_ms, l.event)),
                    Err(_) => bad += 1,
                }
            }
            if bad > 0 {
                self.report(format!(
                    "{}: skipped {bad} unreadable line(s)",
                    path.display()
                ));
            }
            out.entry(trader.to_string())
                .or_insert_with(Vec::new)
                .extend(events);
        }
        out
    }

    /// `path` parsed; `None` if it is missing, or corrupt (moved aside and reported).
    fn read<T: DeserializeOwned>(&self, path: &Path) -> Option<T> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                self.report(format!("couldn't read {}: {e}", path.display()));
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(v) => Some(v),
            Err(e) => {
                let aside = path.with_extension(format!("json.corrupt-{}", now_ms()));
                let moved = std::fs::rename(path, &aside)
                    .map(|()| format!("moved to {}", aside.display()))
                    .unwrap_or_else(|m| format!("couldn't move it aside: {m}"));
                self.report(format!(
                    "{} is corrupt ({e}); {moved}; starting without it",
                    path.display()
                ));
                None
            }
        }
    }
}

/// `runtime.json` of earlier versions; the oldest carried the pending sends too.
#[derive(Default, Deserialize)]
struct OrdersFile {
    #[serde(default)]
    orders: BTreeMap<String, OrderView>,
    #[serde(default)]
    pending: BTreeMap<String, PendingSend>,
}

#[derive(Deserialize)]
struct SavedEventLine {
    at_ms: u64,
    event: Event,
}

/// Opens `path` with the settings every connection uses, checks it, and migrates it.
fn open_db(path: &Path) -> anyhow::Result<Connection> {
    let mut c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    let ok: String = c.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    anyhow::ensure!(ok == "ok", "integrity check failed: {ok}");
    let mode: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    anyhow::ensure!(mode == "wal", "journal mode is {mode}, not wal");
    c.pragma_update(None, "synchronous", "FULL")?;
    c.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&mut c)?;
    private(path);
    Ok(c)
}

fn migrate(c: &mut Connection) -> anyhow::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS migrations (version INTEGER PRIMARY KEY, applied_ms INTEGER NOT NULL)",
    )?;
    let done: i64 = c.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM migrations",
        [],
        |r| r.get(0),
    )?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= done {
            continue;
        }
        let tx = c.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO migrations (version, applied_ms) VALUES (?1, ?2)",
            params![version, now_ms() as i64],
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// Writes `order`; `memory` `None` keeps the saved machine state, `Some(m)` replaces it.
fn put_order(
    db: &Connection,
    order: &OrderView,
    memory: Option<Option<&serde_json::Value>>,
) -> rusqlite::Result<()> {
    let view = serde_json::to_string(order)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
    let state = serde_json::to_value(order.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    match memory {
        None => db.execute(
            "INSERT INTO orders (order_id, trader, state, view, updated_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (order_id) DO UPDATE SET trader = excluded.trader, state = excluded.state,
                 view = excluded.view, updated_ms = excluded.updated_ms",
            params![order.order_id, order.trader, state, view, now_ms() as i64],
        )?,
        Some(m) => db.execute(
            "INSERT INTO orders (order_id, trader, state, view, memory, updated_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (order_id) DO UPDATE SET trader = excluded.trader, state = excluded.state,
                 view = excluded.view, memory = excluded.memory, updated_ms = excluded.updated_ms",
            params![
                order.order_id,
                order.trader,
                state,
                view,
                m.map(|m| m.to_string()),
                now_ms() as i64
            ],
        )?,
    };
    Ok(())
}

fn put_alert(db: &Connection, a: &SavedAlert) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO alerts (trader, token_sha256, owner, webhook_url, telegram_chat_id)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (trader) DO UPDATE SET token_sha256 = excluded.token_sha256,
             owner = excluded.owner, webhook_url = excluded.webhook_url,
             telegram_chat_id = excluded.telegram_chat_id",
        params![
            a.trader,
            // A token from before tokens were hashed: hashed here, so it is never stored.
            match (&a.token, a.token_sha256.is_empty()) {
                (Some(t), true) => sha256_hex(t),
                _ => a.token_sha256.clone(),
            },
            a.owner,
            a.webhook_url,
            a.telegram_chat_id
        ],
    )?;
    Ok(())
}

fn trim_events(db: &Connection, trader: &str) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM events WHERE trader = ?1 AND id NOT IN
             (SELECT id FROM events WHERE trader = ?1 ORDER BY id DESC LIMIT ?2)",
        params![trader, EVENTS_KEPT as i64],
    )?;
    Ok(())
}

/// A token's SHA-256, hex.
pub fn sha256_hex(token: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(token.as_bytes())
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn parse_hex_key(hex: &str) -> Option<[u8; 32]> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

/// A file name made of a base58 address's characters only.
fn safe_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(unix)]
fn restrict(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict(_: &Path) {}

#[cfg(unix)]
fn private(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn private(_: &Path) {}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A fresh directory for one test's store.
#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pao-persist-{name}-{}-{}-{}",
        std::process::id(),
        now_ms(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[cfg(test)]
#[path = "persist_tests.rs"]
mod tests;
