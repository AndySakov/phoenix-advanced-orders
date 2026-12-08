//! What a restart must not forget, kept under `keys/state/` (on Fly, the volume at
//! `/app/keys`): armed orders and live sends that may still land (`runtime.json`), alert
//! registrations (`alerts.json`) and each trader's last events (`events/<trader>.json`).
//!
//! Every write replaces a whole file: written to a temporary file, synced, then renamed over
//! the old one, so a crash leaves the old file or the new one. A file that doesn't parse is
//! moved aside (`<name>.corrupt-<unix ms>`), reported, and the server starts without it.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::runtime::{Event, OrderView};

/// A live send that was signed and handed to the RPC and has no final status yet: it may
/// still land, so nothing else is sent for its trader until it settles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSend {
    pub signature: String,
    pub last_valid_block_height: u64,
}

/// `runtime.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeState {
    /// The live world's orders by id, finished ones too.
    pub orders: BTreeMap<String, OrderView>,
    /// Sends that may still land, by trader.
    pub pending: BTreeMap<String, PendingSend>,
}

/// One trader's alert registration, as `alerts.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAlert {
    pub trader: String,
    pub token: String,
    pub webhook_url: Option<String>,
    pub telegram_chat_id: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    runtime: Mutex<RuntimeState>,
    problems: Mutex<Vec<String>>,
}

const RUNTIME: &str = "runtime.json";
const ALERTS: &str = "alerts.json";
const EVENTS: &str = "events";

impl Store {
    /// Opens `dir` (created if missing) and reads `runtime.json`.
    pub fn open(dir: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(dir.join(EVENTS))?;
        restrict(&dir);
        let store = Self {
            dir,
            runtime: Mutex::default(),
            problems: Mutex::default(),
        };
        let runtime = store.read(&store.dir.join(RUNTIME)).unwrap_or_default();
        *store.runtime.lock().expect("lock") = runtime;
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Files that didn't parse, and writes that failed, since the server started.
    pub fn problems(&self) -> Vec<String> {
        self.problems.lock().expect("lock").clone()
    }

    fn report(&self, problem: String) {
        eprintln!("pao persist: {problem}");
        self.problems.lock().expect("lock").push(problem);
    }

    /// The orders and pending sends as read at startup, with every change since.
    pub fn runtime(&self) -> RuntimeState {
        self.runtime.lock().expect("lock").clone()
    }

    pub fn put_order(&self, order: &OrderView) {
        self.change(|s| {
            s.orders.insert(order.order_id.clone(), order.clone());
        });
    }

    pub fn remove_order(&self, order_id: &str) {
        self.change(|s| {
            s.orders.remove(order_id);
        });
    }

    /// Records a send about to go out. `Err`: it isn't on disk, so it must not be sent.
    pub fn put_pending(&self, trader: &str, pending: PendingSend) -> anyhow::Result<()> {
        let mut s = self.runtime.lock().expect("lock");
        let before = s.pending.insert(trader.to_string(), pending);
        if let Err(e) = write_json(&self.dir.join(RUNTIME), &*s) {
            match before {
                Some(b) => s.pending.insert(trader.to_string(), b),
                None => s.pending.remove(trader),
            };
            return Err(e);
        }
        Ok(())
    }

    pub fn remove_pending(&self, trader: &str) {
        self.change(|s| {
            s.pending.remove(trader);
        });
    }

    /// Removes `trader`'s pending send only if it is still `signature`: a newer send keeps its
    /// entry.
    pub fn remove_pending_if(&self, trader: &str, signature: &str) {
        self.change(|s| {
            if s.pending
                .get(trader)
                .is_some_and(|p| p.signature == signature)
            {
                s.pending.remove(trader);
            }
        });
    }

    fn change(&self, f: impl FnOnce(&mut RuntimeState)) {
        let mut s = self.runtime.lock().expect("lock");
        f(&mut s);
        if let Err(e) = write_json(&self.dir.join(RUNTIME), &*s) {
            drop(s);
            self.report(format!("couldn't save {RUNTIME}: {e:#}"));
        }
    }

    pub fn alerts(&self) -> Vec<SavedAlert> {
        self.read(&self.dir.join(ALERTS)).unwrap_or_default()
    }

    pub fn save_alerts(&self, alerts: &[SavedAlert]) {
        if let Err(e) = write_json(&self.dir.join(ALERTS), &alerts) {
            self.report(format!("couldn't save {ALERTS}: {e:#}"));
        }
    }

    /// Every trader's saved events, oldest first, each with when it happened (Unix ms).
    pub fn events(&self) -> BTreeMap<String, Vec<(u64, Event)>> {
        let mut out = BTreeMap::new();
        let Ok(entries) = std::fs::read_dir(self.dir.join(EVENTS)) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(trader) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
                .filter(|t| safe_name(t))
            else {
                continue;
            };
            if let Some(events) = self.read(&path) {
                out.insert(trader.to_string(), events);
            }
        }
        out
    }

    pub fn save_events(&self, trader: &str, events: &VecDeque<(u64, Event)>) {
        if !safe_name(trader) {
            return;
        }
        let path = self.dir.join(EVENTS).join(format!("{trader}.json"));
        if let Err(e) = write_json(&path, events) {
            self.report(format!("couldn't save the events of {trader}: {e:#}"));
        }
    }

    pub fn remove_events(&self, trader: &str) {
        if safe_name(trader) {
            let _ = std::fs::remove_file(self.dir.join(EVENTS).join(format!("{trader}.json")));
        }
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

/// A file name made of a base58 address's characters only.
fn safe_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Writes `value` to `path` atomically: a temporary file next to it, synced, then renamed.
pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = open_private(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    sync_dir(path);
    Ok(())
}

/// Syncs the directory holding `path`, so the rename itself survives a host crash.
#[cfg(unix)]
fn sync_dir(path: &Path) {
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_: &Path) {}

#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
}

#[cfg(unix)]
fn restrict(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict(_: &Path) {}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A fresh, empty directory for a test.
#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pao-persist-{name}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{OrderSpec, OrderState};

    fn order(id: &str) -> OrderView {
        OrderView {
            order_id: id.into(),
            trader: "T".into(),
            symbol: "SOL".into(),
            spec: OrderSpec::TimeExit {
                at_unix_ms: 5,
                close_pct: 100.0,
            },
            state: OrderState::Armed,
            detail: "armed".into(),
            created_ms: 1,
            simulate: true,
        }
    }

    #[test]
    fn orders_and_pending_sends_survive_reopening() {
        let dir = test_dir("reopen");
        let s = Store::open(&dir).unwrap();
        s.put_order(&order("ord-1"));
        s.put_order(&order("ord-2"));
        s.remove_order("ord-1");
        s.put_pending(
            "T",
            PendingSend {
                signature: "5ig".into(),
                last_valid_block_height: 9,
            },
        )
        .unwrap();
        drop(s);
        let s = Store::open(&dir).unwrap();
        let r = s.runtime();
        assert_eq!(r.orders.keys().collect::<Vec<_>>(), vec!["ord-2"]);
        assert_eq!(r.orders["ord-2"], order("ord-2"));
        assert_eq!(
            r.pending["T"],
            PendingSend {
                signature: "5ig".into(),
                last_valid_block_height: 9
            }
        );
        assert_eq!(s.problems(), Vec::<String>::new());
        assert!(!dir.join("runtime.json.tmp").exists());
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_and_reported_and_the_store_starts_empty() {
        let dir = test_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("runtime.json"), b"{\"orders\": {\"ord-1\": tru").unwrap();
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.runtime(), RuntimeState::default());
        let problems = s.problems();
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("runtime.json is corrupt") && problems[0].contains("moved to"),
            "{problems:?}"
        );
        assert!(!dir.join("runtime.json").exists());
        let aside: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("runtime.json.corrupt-")
            })
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            std::fs::read(aside[0].path()).unwrap(),
            b"{\"orders\": {\"ord-1\": tru"
        );
    }

    #[test]
    fn a_settled_send_never_removes_a_newer_one() {
        let s = Store::open(test_dir("newer")).unwrap();
        let pending = |sig: &str| PendingSend {
            signature: sig.into(),
            last_valid_block_height: 9,
        };
        s.put_pending("T", pending("new")).unwrap();
        s.remove_pending_if("T", "old");
        assert_eq!(s.runtime().pending["T"], pending("new"));
        s.remove_pending_if("T", "new");
        assert_eq!(s.runtime().pending, BTreeMap::new());
    }

    #[test]
    fn a_pending_send_that_cant_be_saved_is_an_error_and_not_kept() {
        let dir = test_dir("unwritable");
        let s = Store::open(&dir).unwrap();
        std::fs::create_dir_all(dir.join("runtime.json.tmp")).unwrap();
        let r = s.put_pending(
            "T",
            PendingSend {
                signature: "5ig".into(),
                last_valid_block_height: 9,
            },
        );
        assert!(r.is_err());
        assert_eq!(s.runtime().pending, BTreeMap::new());
    }
}
