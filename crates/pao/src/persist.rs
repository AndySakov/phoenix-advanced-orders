//! What a restart must not forget, kept under `keys/state/` (on Fly, the volume at
//! `/app/keys`): live sends that may still land (`pending.json`), orders (`runtime.json`),
//! alert registrations (`alerts.json`) and each trader's last events
//! (`events/<trader>.jsonl`).
//!
//! JSON files are replaced whole: written to a temporary file, synced, renamed over the old
//! one, and the directory synced, so a crash leaves the old file or the new one. Event files
//! are append-only, one event a line, compacted to the last [`EVENTS_KEPT`] now and then. A file
//! that doesn't parse is moved aside (`<name>.corrupt-<unix ms>`), reported, and the server
//! starts without it. Pending sends have a file of their own, written only around a send, so
//! the frequent order writes can't damage it; if it is unreadable anyway,
//! [`Store::pending_unreadable`] says so and live mode sends nothing until any send it may have
//! held has expired.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::runtime::{Event, OrderView};

/// Events kept per trader.
pub const EVENTS_KEPT: usize = 200;
/// An event file is compacted to [`EVENTS_KEPT`] lines once it holds this many.
const EVENTS_COMPACT_AT: usize = 2 * EVENTS_KEPT;

/// A live send that was signed and handed to the RPC and has no final status yet: it may
/// still land, so nothing else is sent for its trader until it settles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSend {
    pub signature: String,
    pub last_valid_block_height: u64,
}

/// What the runtime takes back on startup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeState {
    /// The live world's orders by id, finished ones too.
    pub orders: BTreeMap<String, OrderView>,
    /// Sends that may still land, by trader.
    pub pending: BTreeMap<String, PendingSend>,
}

/// `runtime.json`. Files written before `pending.json` existed carry the pending sends here
/// too; they move to `pending.json` on open.
#[derive(Default, Serialize, Deserialize)]
struct OrdersFile {
    orders: BTreeMap<String, OrderView>,
    #[serde(default, skip_serializing)]
    pending: BTreeMap<String, PendingSend>,
}

#[derive(Serialize)]
struct EventLine<'a> {
    at_ms: u64,
    event: &'a Event,
}

#[derive(Deserialize)]
struct SavedEventLine {
    at_ms: u64,
    event: Event,
}

/// One trader's alert registration, as `alerts.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAlert {
    pub trader: String,
    /// The registration token's SHA-256, hex. The token itself is never stored.
    #[serde(default)]
    pub token_sha256: String,
    /// The token itself, as files written before tokens were hashed carry it.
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
    orders: Mutex<BTreeMap<String, OrderView>>,
    pending: Mutex<BTreeMap<String, PendingSend>>,
    pending_unreadable: bool,
    /// Lines in each trader's event file, as far as this run knows.
    event_lines: Mutex<HashMap<String, usize>>,
    problems: Mutex<Vec<String>>,
}

const RUNTIME: &str = "runtime.json";
const PENDING: &str = "pending.json";
const ALERTS: &str = "alerts.json";
const EVENTS: &str = "events";

impl Store {
    /// Opens `dir` (created if missing) and reads `pending.json` and `runtime.json`.
    pub fn open(dir: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(dir.join(EVENTS))?;
        restrict(&dir);
        let mut store = Self {
            dir,
            orders: Mutex::default(),
            pending: Mutex::default(),
            pending_unreadable: false,
            event_lines: Mutex::default(),
            problems: Mutex::default(),
        };
        let pending_path = store.dir.join(PENDING);
        let had_pending = pending_path.exists();
        let pending: Option<BTreeMap<String, PendingSend>> = store.read(&pending_path);
        store.pending_unreadable = had_pending && pending.is_none();
        let runtime_path = store.dir.join(RUNTIME);
        let had_runtime = runtime_path.exists();
        let runtime: Option<OrdersFile> = store.read(&runtime_path);
        // Before `pending.json`, pending sends lived in `runtime.json`: if that is unreadable
        // and there is no `pending.json` yet, they are unknown.
        if had_runtime && runtime.is_none() && !had_pending {
            store.pending_unreadable = true;
        }
        // Neither file: a new or replaced volume. An earlier machine's sends are unknown.
        if !had_pending && !had_runtime {
            store.pending_unreadable = true;
        }
        let runtime = runtime.unwrap_or_default();
        let mut pending = pending.unwrap_or_default();
        let legacy = !runtime.pending.is_empty();
        for (t, p) in runtime.pending {
            pending.entry(t).or_insert(p);
        }
        *store.orders.lock().expect("lock") = runtime.orders;
        *store.pending.lock().expect("lock") = pending;
        if legacy {
            store.save_pending_now()?;
            store.change_orders(|_| {});
        } else if !had_pending {
            store.save_pending_now()?;
        }
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether sends that may still land are unknown: `pending.json` couldn't be read at
    /// startup, or there was no state at all (a new or replaced volume).
    pub fn pending_unreadable(&self) -> bool {
        self.pending_unreadable
    }

    /// Files that didn't parse, and writes that failed, since the server started.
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

    /// The orders and pending sends as read at startup, with every change since.
    pub fn runtime(&self) -> RuntimeState {
        RuntimeState {
            orders: self.orders.lock().expect("lock").clone(),
            pending: self.pending(),
        }
    }

    pub fn pending(&self) -> BTreeMap<String, PendingSend> {
        self.pending.lock().expect("lock").clone()
    }

    pub fn put_order(&self, order: &OrderView) {
        self.change_orders(|o| {
            o.insert(order.order_id.clone(), order.clone());
        });
    }

    pub fn remove_order(&self, order_id: &str) {
        self.change_orders(|o| {
            o.remove(order_id);
        });
    }

    fn change_orders(&self, f: impl FnOnce(&mut BTreeMap<String, OrderView>)) {
        let mut o = self.orders.lock().expect("lock");
        f(&mut o);
        let file = OrdersFile {
            orders: std::mem::take(&mut *o),
            pending: BTreeMap::new(),
        };
        let written = write_json(&self.dir.join(RUNTIME), &file);
        *o = file.orders;
        drop(o);
        if let Err(e) = written {
            self.report(format!("couldn't save {RUNTIME}: {e:#}"));
        }
    }

    /// Records a send about to go out. `Err`: it isn't on disk, so it must not be sent.
    pub fn put_pending(&self, trader: &str, pending: PendingSend) -> anyhow::Result<()> {
        let mut s = self.pending.lock().expect("lock");
        let before = s.insert(trader.to_string(), pending);
        if let Err(e) = write_json(&self.dir.join(PENDING), &*s) {
            match before {
                Some(b) => s.insert(trader.to_string(), b),
                None => s.remove(trader),
            };
            return Err(e);
        }
        Ok(())
    }

    /// Removes `trader`'s pending send, whatever it is: its send settled.
    pub fn remove_pending(&self, trader: &str) {
        self.change_pending(|s| s.remove(trader).is_some());
    }

    /// Removes `trader`'s pending send only if it is still `signature`: a newer send keeps its
    /// entry.
    pub fn remove_pending_if(&self, trader: &str, signature: &str) {
        self.change_pending(|s| {
            s.get(trader).is_some_and(|p| p.signature == signature) && s.remove(trader).is_some()
        });
    }

    fn change_pending(&self, f: impl FnOnce(&mut BTreeMap<String, PendingSend>) -> bool) {
        let mut s = self.pending.lock().expect("lock");
        if !f(&mut s) {
            return;
        }
        if let Err(e) = write_json(&self.dir.join(PENDING), &*s) {
            drop(s);
            self.report(format!("couldn't save {PENDING}: {e:#}"));
        }
    }

    fn save_pending_now(&self) -> anyhow::Result<()> {
        let s = self.pending.lock().expect("lock");
        write_json(&self.dir.join(PENDING), &*s)
    }

    pub fn alerts(&self) -> Vec<SavedAlert> {
        self.read(&self.dir.join(ALERTS)).unwrap_or_default()
    }

    pub fn save_alerts(&self, alerts: &[SavedAlert]) {
        if let Err(e) = write_json(&self.dir.join(ALERTS), &alerts) {
            self.report(format!("couldn't save {ALERTS}: {e:#}"));
        }
    }

    fn events_path(&self, trader: &str) -> PathBuf {
        self.dir.join(EVENTS).join(format!("{trader}.jsonl"))
    }

    /// Every trader's saved events, oldest first, the last [`EVENTS_KEPT`] each, with when they
    /// happened (Unix ms). Lines that don't parse (a write cut short by a crash) are skipped
    /// and reported. Event files written whole before they were append-only are converted.
    pub fn events(&self) -> BTreeMap<String, Vec<(u64, Event)>> {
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
                let skip = events.len().saturating_sub(EVENTS_KEPT);
                let events: Vec<(u64, Event)> = events.into_iter().skip(skip).collect();
                if self.rewrite_events(trader, &events).is_ok() {
                    let _ = std::fs::remove_file(&path);
                }
                out.insert(trader.to_string(), events);
                continue;
            }
            let Some(trader) = name.strip_suffix(".jsonl").filter(|t| safe_name(t)) else {
                continue;
            };
            let (events, lines) = self.read_events(&path);
            self.event_lines
                .lock()
                .expect("lock")
                .insert(trader.to_string(), lines);
            let skip = events.len().saturating_sub(EVENTS_KEPT);
            out.insert(trader.to_string(), events.into_iter().skip(skip).collect());
        }
        out
    }

    /// The events in `path` and how many lines it has.
    fn read_events(&self, path: &Path) -> (Vec<(u64, Event)>, usize) {
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) => {
                self.report(format!("couldn't read {}: {e}", path.display()));
                return (Vec::new(), 0);
            }
        };
        let (mut events, mut lines, mut bad) = (Vec::new(), 0, 0);
        for line in std::io::BufReader::new(file).split(b'\n') {
            let Ok(line) = line else {
                bad += 1;
                break;
            };
            lines += 1;
            match serde_json::from_slice::<SavedEventLine>(&line) {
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
        (events, lines)
    }

    /// Appends one event to `trader`'s file; once the file holds [`EVENTS_COMPACT_AT`] lines,
    /// rewrites it with the last [`EVENTS_KEPT`].
    pub fn append_event(&self, trader: &str, at_ms: u64, event: &Event) {
        if !safe_name(trader) {
            return;
        }
        let mut counts = self.event_lines.lock().expect("lock");
        let path = self.events_path(trader);
        let line = match serde_json::to_vec(&EventLine { at_ms, event }) {
            Ok(mut l) => {
                l.push(b'\n');
                l
            }
            Err(e) => {
                drop(counts);
                self.report(format!("couldn't encode an event of {trader}: {e}"));
                return;
            }
        };
        if let Err(e) = append_line(&path, &line) {
            drop(counts);
            self.report(format!("couldn't save an event of {trader}: {e:#}"));
            return;
        }
        let n = counts.entry(trader.to_string()).or_insert(0);
        *n += 1;
        if *n < EVENTS_COMPACT_AT {
            return;
        }
        let (events, _) = self.read_events(&path);
        let skip = events.len().saturating_sub(EVENTS_KEPT);
        let kept: Vec<(u64, Event)> = events.into_iter().skip(skip).collect();
        match self.rewrite_events(trader, &kept) {
            Ok(()) => *n = kept.len(),
            Err(e) => {
                drop(counts);
                self.report(format!("couldn't compact the events of {trader}: {e:#}"));
            }
        }
    }

    fn rewrite_events(&self, trader: &str, events: &[(u64, Event)]) -> anyhow::Result<()> {
        let mut bytes = Vec::new();
        for (at_ms, event) in events {
            serde_json::to_writer(
                &mut bytes,
                &EventLine {
                    at_ms: *at_ms,
                    event,
                },
            )?;
            bytes.push(b'\n');
        }
        write_bytes(&self.events_path(trader), &bytes)
    }

    pub fn remove_events(&self, trader: &str) {
        if safe_name(trader) {
            self.event_lines.lock().expect("lock").remove(trader);
            let _ = std::fs::remove_file(self.events_path(trader));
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

/// Writes `value` to `path` atomically: see [`write_bytes`].
pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> anyhow::Result<()> {
    write_bytes(path, &serde_json::to_vec(value)?)
}

/// Writes `bytes` to `path` atomically: a temporary file next to it, synced, renamed over
/// `path`, then the directory synced so the rename survives a host crash too.
fn write_bytes(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = open_private(&tmp)?;
        f.write_all(bytes)?;
        sync_file(&f)?;
    }
    std::fs::rename(&tmp, path)?;
    sync_dir(path)?;
    Ok(())
}

/// Appends `line` to `path` and syncs it; a file this creates gets its directory synced too.
fn append_line(path: &Path, line: &[u8]) -> anyhow::Result<()> {
    let created = !path.exists();
    let mut f = open_append(path)?;
    f.write_all(line)?;
    sync_file(&f)?;
    if created {
        sync_dir(path)?;
    }
    Ok(())
}

fn sync_file(f: &std::fs::File) -> std::io::Result<()> {
    #[cfg(test)]
    SYNCS.with(|s| s.borrow_mut().push("file"));
    f.sync_all()
}

#[cfg(test)]
thread_local! {
    /// What this thread synced, in order, for tests.
    pub(crate) static SYNCS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Syncs the directory holding `path`.
#[cfg(unix)]
fn sync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    SYNCS.with(|s| s.borrow_mut().push("dir"));
    match path.parent() {
        Some(dir) => std::fs::File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
fn sync_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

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
fn open_append(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_append(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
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
        assert!(!dir.join("runtime.tmp").exists() && !dir.join("pending.tmp").exists());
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

    fn pending(sig: &str) -> PendingSend {
        PendingSend {
            signature: sig.into(),
            last_valid_block_height: 9,
        }
    }

    #[test]
    fn a_corrupt_orders_file_keeps_the_pending_sends() {
        let dir = test_dir("orders-corrupt");
        let s = Store::open(&dir).unwrap();
        s.put_order(&order("ord-1"));
        s.put_pending("T", pending("5ig")).unwrap();
        drop(s);
        std::fs::write(dir.join("runtime.json"), b"{\"orders\": tr").unwrap();
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.runtime().orders, BTreeMap::new());
        assert_eq!(
            s.pending(),
            BTreeMap::from([("T".to_string(), pending("5ig"))])
        );
        assert!(!s.pending_unreadable());
    }

    #[test]
    fn pending_sends_in_an_older_orders_file_move_to_their_own() {
        let dir = test_dir("legacy");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("runtime.json"),
            br#"{"orders":{},"pending":{"T":{"signature":"5ig","last_valid_block_height":9}}}"#,
        )
        .unwrap();
        let s = Store::open(&dir).unwrap();
        assert_eq!(
            s.pending(),
            BTreeMap::from([("T".to_string(), pending("5ig"))])
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("runtime.json")).unwrap(),
            r#"{"orders":{}}"#
        );
        drop(s);
        std::fs::write(dir.join("runtime.json"), b"junk").unwrap();
        assert_eq!(
            Store::open(&dir).unwrap().pending(),
            BTreeMap::from([("T".to_string(), pending("5ig"))])
        );
    }

    #[test]
    fn a_corrupt_older_orders_file_without_a_pending_file_counts_as_unreadable() {
        let dir = test_dir("legacy-corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("runtime.json"), b"{\"pending\": {").unwrap();
        assert!(Store::open(&dir).unwrap().pending_unreadable());
        let fresh = test_dir("fresh");
        assert!(Store::open(&fresh).unwrap().pending_unreadable());
        assert!(!Store::open(&fresh).unwrap().pending_unreadable());
    }

    fn step(n: u64) -> Event {
        Event::Step {
            order_id: "ord-1".into(),
            kind: "trailing".into(),
            step: "ratcheted".into(),
            slot: n,
            detail: format!("step {n}"),
        }
    }

    #[cfg(unix)]
    fn inode(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(path).unwrap().ino()
    }

    #[cfg(unix)]
    #[test]
    fn events_are_appended_in_place_and_compacted_to_the_last_200() {
        let dir = test_dir("events-append");
        let s = Store::open(&dir).unwrap();
        let path = dir.join("events").join("T.jsonl");
        s.append_event("T", 1, &step(0));
        let first = inode(&path);
        for n in 1..(EVENTS_COMPACT_AT as u64 - 1) {
            s.append_event("T", n + 1, &step(n));
        }
        assert_eq!(inode(&path), first, "appends must not rewrite the file");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), EVENTS_COMPACT_AT - 1);
        assert_eq!(
            text.lines().next().unwrap(),
            r#"{"at_ms":1,"event":{"type":"step","order_id":"ord-1","kind":"trailing","step":"ratcheted","slot":0,"detail":"step 0"}}"#
        );
        s.append_event("T", 1_000, &step(999));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().lines().count(),
            EVENTS_KEPT
        );
        drop(s);
        let events = Store::open(&dir).unwrap().events();
        assert_eq!(events["T"].len(), EVENTS_KEPT);
        assert_eq!(events["T"][0], (201, step(200)));
        assert_eq!(events["T"][199], (1_000, step(999)));
    }

    #[test]
    fn a_line_cut_short_by_a_crash_is_skipped_and_reported() {
        let dir = test_dir("events-torn");
        let s = Store::open(&dir).unwrap();
        s.append_event("T", 1, &step(1));
        s.append_event("T", 2, &step(2));
        drop(s);
        let path = dir.join("events").join("T.jsonl");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(br#"{"at_ms":3,"event":{"type":"st"#).unwrap();
        drop(f);
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.events()["T"], vec![(1, step(1)), (2, step(2))]);
        assert_eq!(s.problems().len(), 1, "{:?}", s.problems());
        assert!(s.problems()[0].ends_with("skipped 1 unreadable line(s)"));
    }

    #[test]
    fn events_saved_whole_by_an_older_version_are_converted() {
        let dir = test_dir("events-legacy");
        std::fs::create_dir_all(dir.join("events")).unwrap();
        write_json(&dir.join("events").join("T.json"), &vec![(1u64, step(1))]).unwrap();
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.events()["T"], vec![(1, step(1))]);
        assert!(!dir.join("events").join("T.json").exists());
        s.append_event("T", 2, &step(2));
        assert_eq!(s.events()["T"], vec![(1, step(1)), (2, step(2))]);
    }

    #[test]
    fn every_write_syncs_the_file_then_the_directory_and_appends_sync_the_file() {
        let dir = test_dir("syncs");
        std::fs::create_dir_all(&dir).unwrap();
        let take = || SYNCS.with(|s| std::mem::take(&mut *s.borrow_mut()));
        take();
        write_json(&dir.join("a.json"), &1).unwrap();
        assert_eq!(take(), ["file", "dir"]);
        append_line(&dir.join("e.jsonl"), b"1\n").unwrap();
        assert_eq!(take(), ["file", "dir"]);
        append_line(&dir.join("e.jsonl"), b"2\n").unwrap();
        assert_eq!(take(), ["file"]);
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
        std::fs::create_dir_all(dir.join("pending.tmp")).unwrap();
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
