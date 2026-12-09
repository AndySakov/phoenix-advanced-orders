use super::*;
use crate::runtime::{OrderSpec, OrderState};

const TRADER: &str = "46SPub4N7UCb1LjE7E3C4m77WHqJcMREzEfBGoFT6Z3q";

fn order(id: &str) -> OrderView {
    OrderView {
        order_id: id.into(),
        trader: TRADER.into(),
        symbol: "SOL".into(),
        spec: OrderSpec::TimeExit {
            at_unix_ms: 5,
            close_pct: 100.0,
        },
        state: OrderState::Armed,
        detail: "armed".into(),
        created_ms: 1,
        simulate: false,
    }
}

fn pending(sig: &str) -> PendingSend {
    PendingSend {
        signature: sig.into(),
        last_valid_block_height: 9,
    }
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

/// A store an earlier run created, so its pending sends are known.
fn known(name: &str) -> PathBuf {
    let dir = test_dir(name);
    Store::open(&dir).unwrap();
    dir
}

#[test]
fn orders_their_machine_state_and_pending_sends_survive_reopening() {
    let dir = known("reopen");
    let s = Store::open(&dir).unwrap();
    s.put_order(&order("ord-1"));
    s.put_saved(&SavedOrder {
        view: order("ord-2"),
        memory: Some(serde_json::json!({ "high": 1500, "stop": 1485 })),
    });
    s.put_order(&OrderView {
        detail: "ratcheted".into(),
        ..order("ord-2")
    });
    s.remove_order("ord-1");
    s.put_pending(TRADER, pending("5ig")).unwrap();
    drop(s);
    let s = Store::open(&dir).unwrap();
    let r = s.runtime();
    assert_eq!(r.orders.keys().collect::<Vec<_>>(), vec!["ord-2"]);
    assert_eq!(r.orders["ord-2"].detail, "ratcheted");
    assert_eq!(
        r.memory["ord-2"],
        serde_json::json!({ "high": 1500, "stop": 1485 })
    );
    assert_eq!(r.pending[TRADER], pending("5ig"));
    assert_eq!(s.problems(), Vec::<String>::new());
    assert!(!s.pending_unreadable());
}

#[test]
fn the_database_is_wal_with_full_sync_foreign_keys_and_versioned_migrations() {
    let s = Store::open(test_dir("pragmas")).unwrap();
    let db = s.db();
    let q = |sql: &str| -> String {
        db.query_row(sql, [], |r| r.get::<_, rusqlite::types::Value>(0))
            .map(|v| format!("{v:?}"))
            .unwrap()
    };
    assert_eq!(q("PRAGMA journal_mode"), r#"Text("wal")"#);
    assert_eq!(q("PRAGMA synchronous"), "Integer(2)");
    assert_eq!(q("PRAGMA foreign_keys"), "Integer(1)");
    assert_eq!(
        q("SELECT group_concat(version) FROM migrations"),
        r#"Text("1,2")"#
    );
}

/// An order's held sends come back as saved, a 128-bit client order id included, and are
/// gone once cleared.
#[test]
fn held_sends_are_kept_until_cleared() {
    let dir = test_dir("held");
    let s = Store::open(&dir).unwrap();
    let o = order("ord-1");
    s.put_order(&o);
    let held = HeldSends {
        since_ms: 10_000,
        failures: 2,
        due_slot: 1_110,
        why: "503 from the RPC".into(),
        closes: vec![HeldClose {
            symbol: "SOL".into(),
            long: true,
            base_lots: 482,
            client_order_id: u128::MAX - 7,
            mark: 6_000,
            open_then: 482,
        }],
    };
    s.put_held("ord-1", Some(&held));
    s.put_order(&o);
    drop(s);
    let s = Store::open(&dir).unwrap();
    assert_eq!(s.runtime().held, BTreeMap::from([("ord-1".into(), held)]));
    s.put_held("ord-1", None);
    assert!(s.runtime().held.is_empty());
    assert_eq!(s.problems(), Vec::<String>::new());
    s.db()
        .execute("UPDATE orders SET held = '{}' WHERE order_id = 'ord-1'", [])
        .unwrap();
    assert!(s.runtime().held.is_empty());
    assert_eq!(
        s.problems(),
        [
            "order ord-1's held sends don't parse (missing field `since_ms` at line 1 column 2); \
          a close it held isn't sent"
        ]
    );
}

#[test]
fn a_new_volume_and_a_restored_database_leave_pending_sends_unknown_once() {
    let dir = test_dir("fresh");
    assert!(Store::open(&dir).unwrap().pending_unreadable());
    assert!(!Store::open(&dir).unwrap().pending_unreadable());

    std::fs::write(dir.join(RESTORED), b"").unwrap();
    let s = Store::open(&dir).unwrap();
    assert!(s.pending_unreadable());
    assert_eq!(
        s.problems(),
        ["ratchet.db was restored from the replica: sends it didn't record may still land"]
    );
    assert!(!dir.join(RESTORED).exists());
    assert!(!Store::open(&dir).unwrap().pending_unreadable());
}

#[test]
fn a_database_that_wont_open_is_moved_aside_and_the_store_starts_empty_and_unknown() {
    let dir = test_dir("corrupt-db");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(DB),
        b"this is not a database, it is junk of some length",
    )
    .unwrap();
    let s = Store::open(&dir).unwrap();
    assert_eq!(s.runtime(), RuntimeState::default());
    assert!(s.pending_unreadable());
    assert_eq!(s.problems().len(), 1);
    assert!(
        s.problems()[0].starts_with("ratchet.db couldn't be opened"),
        "{:?}",
        s.problems()
    );
    let aside = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("ratchet.db.corrupt-")
        })
        .count();
    assert_eq!(aside, 1);
}

#[test]
fn only_the_last_200_events_per_trader_are_kept() {
    let s = Store::open(test_dir("events")).unwrap();
    for n in 0..250u64 {
        s.append_event("T", n + 1, &step(n));
    }
    s.append_event("U", 7, &step(7));
    let rows: i64 = s
        .db()
        .query_row("SELECT count(*) FROM events WHERE trader = 'T'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows, 200);
    let events = s.events();
    assert_eq!(events["T"].len(), EVENTS_KEPT);
    assert_eq!(events["T"][0], (51, step(50)));
    assert_eq!(events["T"][199], (250, step(249)));
    assert_eq!(events["U"], vec![(7, step(7))]);
    s.remove_events("T");
    assert_eq!(s.events().keys().collect::<Vec<_>>(), vec!["U"]);
}

#[test]
fn a_settled_send_never_removes_a_newer_one() {
    let s = Store::open(test_dir("newer")).unwrap();
    s.put_pending("T", pending("new")).unwrap();
    s.remove_pending_if("T", "old");
    assert_eq!(s.pending()["T"], pending("new"));
    s.remove_pending_if("T", "new");
    assert_eq!(s.pending(), BTreeMap::new());
}

/// The order's change and its pending send commit together or not at all.
#[test]
fn a_send_that_cant_be_recorded_commits_neither_it_nor_its_order() {
    let s = Store::open(test_dir("atomic")).unwrap();
    s.db()
        .execute_batch(
            "CREATE TRIGGER no_sends BEFORE INSERT ON pending_sends
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    let saved = SavedOrder {
        view: OrderView {
            state: OrderState::Fired,
            ..order("ord-1")
        },
        memory: Some(serde_json::json!({ "tries": 1 })),
    };
    assert!(
        s.record_send(TRADER, &pending("5ig"), Some(&saved))
            .is_err()
    );
    assert_eq!(s.runtime(), RuntimeState::default());

    s.db().execute_batch("DROP TRIGGER no_sends").unwrap();
    s.record_send(TRADER, &pending("5ig"), Some(&saved))
        .unwrap();
    let r = s.runtime();
    assert_eq!(r.orders["ord-1"].state, OrderState::Fired);
    assert_eq!(r.memory["ord-1"], serde_json::json!({ "tries": 1 }));
    assert_eq!(r.pending[TRADER], pending("5ig"));
    let linked: String = s
        .db()
        .query_row("SELECT order_id FROM pending_sends", [], |r| r.get(0))
        .unwrap();
    assert_eq!(linked, "ord-1");
}

const CRASH_DIR: &str = "PAO_PERSIST_CRASH_DIR";

/// Run by [`a_process_killed_mid_write_leaves_each_send_with_its_order`] in a child process:
/// records sends with their order as fast as it can until it is killed.
#[test]
#[ignore = "run as a child process by the crash test"]
fn crash_child() {
    let Ok(dir) = std::env::var(CRASH_DIR) else {
        return;
    };
    let s = Store::open(&dir).unwrap();
    for i in 0..u64::MAX {
        let sig = format!("sig-{i}");
        s.record_send(
            TRADER,
            &pending(&sig),
            Some(&SavedOrder {
                view: OrderView {
                    detail: sig.clone(),
                    ..order("ord-1")
                },
                memory: Some(serde_json::json!({ "i": i })),
            }),
        )
        .unwrap();
        s.append_event(TRADER, i, &step(i));
    }
}

#[cfg(unix)]
#[test]
fn a_process_killed_mid_write_leaves_each_send_with_its_order() {
    let dir = known("crash");
    for round in 0..3u64 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "persist::tests::crash_child",
                "--exact",
                "--ignored",
                "--test-threads=1",
            ])
            .env(CRASH_DIR, &dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300 + 37 * round));
        child.kill().unwrap();
        child.wait().unwrap();
        let s = Store::open(&dir).unwrap();
        let r = s.runtime();
        let sig = &r.pending[TRADER].signature;
        assert_eq!(&r.orders["ord-1"].detail, sig, "round {round}");
        let i: u64 = sig.trim_start_matches("sig-").parse().unwrap();
        assert_eq!(r.memory["ord-1"], serde_json::json!({ "i": i }));
        assert!(s.events()[TRADER].len() <= EVENTS_KEPT);
        assert_eq!(s.problems(), Vec::<String>::new());
    }
}

/// Today's files as the JSON store wrote them: `runtime.json`, `pending.json`, `alerts.json`
/// (one hashed token, one from before tokens were hashed) and an event file with a line a
/// crash cut short.
fn write_json_state(dir: &Path) {
    std::fs::create_dir_all(dir.join("events")).unwrap();
    let mut orders = BTreeMap::new();
    orders.insert("ord-1".to_string(), order("ord-1"));
    orders.insert(
        "ord-2".to_string(),
        OrderView {
            spec: serde_json::from_value(
                serde_json::json!({ "kind": "trailing", "params": { "trail_bps": 100 } }),
            )
            .unwrap(),
            state: OrderState::Cancelled,
            ..order("ord-2")
        },
    );
    std::fs::write(
        dir.join("runtime.json"),
        serde_json::to_vec(&serde_json::json!({ "orders": orders })).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("pending.json"),
        format!(r#"{{"{TRADER}":{{"signature":"5ig","last_valid_block_height":9}}}}"#),
    )
    .unwrap();
    std::fs::write(
        dir.join("alerts.json"),
        format!(
            r#"[{{"trader":"{TRADER}","token_sha256":"{}","webhook_url":"https://example.com/h","telegram_chat_id":null,"owner":"8yRmfWJwdK9PgrqRh1T7TTHKHGpJdFsV9GUASokHxcBW"}},
               {{"trader":"4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF","token":"plain","webhook_url":null,"telegram_chat_id":"42","owner":"8yRmfWJwdK9PgrqRh1T7TTHKHGpJdFsV9GUASokHxcBW"}}]"#,
            sha256_hex("t")
        ),
    )
    .unwrap();
    let mut lines = String::new();
    for n in 0..250u64 {
        lines.push_str(&format!(
            r#"{{"at_ms":{},"event":{}}}"#,
            n + 1,
            serde_json::to_string(&step(n)).unwrap()
        ));
        lines.push('\n');
    }
    lines.push_str(r#"{"at_ms":999,"event":{"type":"st"#);
    std::fs::write(dir.join("events").join(format!("{TRADER}.jsonl")), lines).unwrap();
}

#[test]
fn the_json_state_files_are_imported_once_and_renamed() {
    let dir = test_dir("migrate");
    write_json_state(&dir);
    let s = Store::open(&dir).unwrap();
    assert!(!s.pending_unreadable());
    let r = s.runtime();
    assert_eq!(r.orders.keys().collect::<Vec<_>>(), vec!["ord-1", "ord-2"]);
    assert_eq!(r.orders["ord-1"], order("ord-1"));
    assert_eq!(r.orders["ord-2"].state, OrderState::Cancelled);
    assert_eq!(r.pending[TRADER], pending("5ig"));
    let alerts = s.alerts();
    assert_eq!(alerts.len(), 2);
    assert_eq!(alerts[0].token_sha256, sha256_hex("t"));
    assert_eq!(alerts[1].token_sha256, sha256_hex("plain"));
    assert_eq!(alerts[1].telegram_chat_id.as_deref(), Some("42"));
    let plain: i64 = s
        .db()
        .query_row(
            "SELECT count(*) FROM alerts WHERE token_sha256 = 'plain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(plain, 0);
    let events = &s.events()[TRADER];
    assert_eq!(events.len(), EVENTS_KEPT);
    assert_eq!(events[0], (51, step(50)));
    assert_eq!(s.problems().len(), 1, "{:?}", s.problems());
    assert!(s.problems()[0].ends_with("skipped 1 unreadable line(s)"));
    for f in ["runtime.json", "pending.json", "alerts.json", "events"] {
        assert!(!dir.join(f).exists(), "{f}");
        assert!(dir.join(format!("{f}.migrated")).exists(), "{f}.migrated");
    }
    drop(s);

    // A file put back by hand is not imported again over newer state.
    std::fs::copy(dir.join("runtime.json.migrated"), dir.join("runtime.json")).unwrap();
    let s = Store::open(&dir).unwrap();
    s.remove_order("ord-1");
    drop(s);
    let s = Store::open(&dir).unwrap();
    assert_eq!(s.runtime().orders.keys().collect::<Vec<_>>(), vec!["ord-2"]);
    assert!(!s.pending_unreadable());
}

#[test]
fn no_alert_token_stays_in_plain_text_on_the_volume() {
    let dir = test_dir("scrub-import");
    write_json_state(&dir);
    drop(Store::open(&dir).unwrap());
    let migrated = std::fs::read_to_string(dir.join("alerts.json.migrated")).unwrap();
    assert!(!migrated.contains("plain"), "{migrated}");
    assert!(migrated.contains(&sha256_hex("plain")), "{migrated}");

    // A volume that imported its JSON files before this, keeping the token in the renamed file.
    let dir = test_dir("scrub-migrated");
    write_json_state(&dir);
    drop(Store::open(&dir).unwrap());
    let plain = format!(
        r#"[{{"trader":"{TRADER}","token":"plain","webhook_url":null,"telegram_chat_id":"42","owner":"8yRmfWJwdK9PgrqRh1T7TTHKHGpJdFsV9GUASokHxcBW"}}]"#
    );
    std::fs::write(dir.join("alerts.json.migrated"), &plain).unwrap();
    let s = Store::open(&dir).unwrap();
    let migrated = std::fs::read_to_string(dir.join("alerts.json.migrated")).unwrap();
    let saved: Vec<SavedAlert> = serde_json::from_str(&migrated).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].token_sha256, sha256_hex("plain"));
    assert!(!migrated.contains("\"plain\""), "{migrated}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.join("alerts.json.migrated"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(s.problems(), Vec::<String>::new());
    drop(s);
    drop(Store::open(&dir).unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.join("alerts.json.migrated")).unwrap(),
        migrated
    );
}

#[test]
fn a_corrupt_pending_file_leaves_pending_sends_unknown_after_import() {
    let dir = test_dir("migrate-corrupt");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pending.json"), b"{\"T\": {\"signature\": ").unwrap();
    std::fs::write(dir.join("runtime.json"), br#"{"orders":{}}"#).unwrap();
    let s = Store::open(&dir).unwrap();
    assert!(s.pending_unreadable());
    assert_eq!(s.pending(), BTreeMap::new());

    let dir = test_dir("migrate-legacy");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("runtime.json"),
        br#"{"orders":{},"pending":{"T":{"signature":"5ig","last_valid_block_height":9}}}"#,
    )
    .unwrap();
    let s = Store::open(&dir).unwrap();
    assert!(!s.pending_unreadable());
    assert_eq!(s.pending()["T"], pending("5ig"));

    let dir = test_dir("migrate-legacy-corrupt");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("runtime.json"), b"{\"pending\": {").unwrap();
    assert!(Store::open(&dir).unwrap().pending_unreadable());
}

#[test]
fn order_clients_fills_and_session_key_are_kept() {
    let dir = known("kept");
    let s = Store::open(&dir).unwrap();
    s.save_order_clients(&BTreeMap::from([(
        "ord-1".to_string(),
        "1.2.3.4".to_string(),
    )]));
    let fill = crate::fees::LedgerEntry {
        order_id: "ord-1".into(),
        trader: "T".into(),
        session: None,
        symbol: "SOL".into(),
        ts_ms: 3,
        fill: crate::fees::Fill {
            lots: 1,
            avg_price: 150.0,
            quote_usdc: 15.0,
            phoenix_fee_usdc: 0.01,
            builder_fee_usdc: 0.002,
        },
    };
    s.add_fill(&fill);
    s.add_fill(&crate::fees::LedgerEntry {
        session: Some("demo".into()),
        ..fill.clone()
    });
    std::fs::write(dir.join("session.key"), "ab".repeat(32)).unwrap();
    assert_eq!(s.session_key(|| [7; 32]).unwrap(), [0xab; 32]);
    drop(s);
    std::fs::remove_file(dir.join("session.key")).unwrap();
    let s = Store::open(&dir).unwrap();
    assert_eq!(s.order_clients()["ord-1"], "1.2.3.4");
    assert_eq!(s.fills(), vec![fill]);
    assert_eq!(s.session_key(|| [7; 32]).unwrap(), [0xab; 32]);
    assert_eq!(
        Store::open(test_dir("key"))
            .unwrap()
            .session_key(|| [7; 32])
            .unwrap(),
        [7; 32]
    );
}
