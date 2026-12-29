use super::*;

fn at(text: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap()
}

/// A home with four small databases, one receipt, and one backup folder.
fn shop(tag: &str) -> (Scratch, Backups, PathBuf) {
    let root = Scratch::new(tag).unwrap();
    let home = root.0.join("home");
    fs::create_dir_all(home.join("data")).unwrap();
    for name in DBS {
        let c = Connection::open(home.join(format!("data/{name}.db"))).unwrap();
        c.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);").unwrap();
        c.execute("INSERT INTO settings VALUES ('who', ?1)", [name]).unwrap();
    }
    fs::create_dir_all(home.join("receipts/SAM")).unwrap();
    fs::write(home.join("receipts/SAM/1.txt"), "receipt one").unwrap();
    let dest = root.0.join("usb");
    let b = Backups::new(home);
    let destinations = vec![Destination { id: "u".into(), label: "USB".into(), path: dest.to_string_lossy().into_owned(), enabled: true }];
    b.save_settings(&Settings { destinations, ..Default::default() }).unwrap();
    (root, b, dest)
}

fn value(b: &Backups, db: &str) -> String {
    Connection::open(b.database(db)).unwrap().query_row("SELECT value FROM settings WHERE key = 'who'", [], |r| r.get(0)).unwrap()
}

fn set(b: &Backups, db: &str, v: &str) {
    Connection::open(b.database(db)).unwrap().execute("UPDATE settings SET value = ?1 WHERE key = 'who'", [v]).unwrap();
}

/// The tests share the one-at-a-time lock.
static ONE: Mutex<()> = Mutex::new(());

#[test]
fn a_backup_is_checked_copied_and_restored_at_the_next_start() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (_root, b, dest) = shop("round");

    let made = b.create("manual", at("2026-12-01 10:00:00")).unwrap();
    assert!(made.ok && made.copies_made() == 1, "{made:?}");
    let file = dest.join(made.file.unwrap());
    let manifest = verify(&file).unwrap();
    assert_eq!(manifest["files"].as_object().unwrap().len(), 5);
    assert_eq!(manifest["terminal"], "01");
    assert_eq!(inspect(&file).unwrap().receipts, 0);

    set(&b, "products", "changed");
    fs::remove_file(b.home.join("receipts/SAM/1.txt")).unwrap();
    fs::write(b.home.join("receipts/SAM/2.txt"), "newer").unwrap();

    // staging touches nothing
    let safety = b.stage_restore(&file, at("2026-12-02 10:00:00")).unwrap();
    assert!(safety.contains("pre-restore") && b.restore_waiting());
    assert_eq!(value(&b, "products"), "changed");
    let done = b.apply_pending(|_| Ok(())).unwrap().unwrap();
    assert_eq!((value(&b, "products"), done.files_added), ("products".into(), 1));
    assert!(b.home.join("receipts/SAM/2.txt").exists(), "newer files stay");
    assert!(!b.restore_waiting() && b.apply_pending(|_| Ok(())).is_none());

    // restored data that won't open is undone
    set(&b, "products", "current");
    b.stage_restore(&file, at("2026-12-03 10:00:00")).unwrap();
    let failed = b.apply_pending(|_| Err("broken".into())).unwrap().unwrap_err();
    assert!(failed.contains("put back"), "{failed}");
    assert_eq!(value(&b, "products"), "current");
    assert!(!b.restore_waiting());
}

#[test]
fn a_writer_is_held_off_while_the_four_are_copied() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (_root, b, _) = shop("hold");
    let writer = Connection::open(b.database("checkout")).unwrap();
    writer.busy_timeout(Duration::from_millis(1)).unwrap();
    let held = b.hold().unwrap();
    assert!(writer.execute("UPDATE settings SET value = 'x'", []).is_err());
    assert_eq!(value(&b, "checkout"), "checkout", "reading carries on");
    drop(held);
    assert!(writer.execute("UPDATE settings SET value = 'x'", []).is_ok());
}

#[test]
fn the_warning_speaks_up_only_when_something_is_wrong() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (_root, b, _) = shop("warn");
    assert!(b.warning(at("2026-12-01 10:00:00")).unwrap().contains("No backup"));
    b.create("manual", at("2026-12-01 10:00:00")).unwrap();
    assert_eq!(b.warning(at("2026-12-02 10:00:00")), None);
    assert!(b.warning(at("2026-12-04 10:00:00")).unwrap().contains("3 days"));
    // nothing changed, and the daily check says so
    assert!(b.create("daily", at("2026-12-04 21:00:00")).unwrap().skipped);
    assert_eq!(b.warning(at("2026-12-05 10:00:00")), None);
    assert!(b.single_copy());
}

#[test]
fn damaged_or_foreign_files_are_refused_and_change_nothing() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (root, b, dest) = shop("damage");
    let made = b.create("manual", at("2026-12-01 10:00:00")).unwrap();
    let good = fs::read(dest.join(made.file.unwrap())).unwrap();

    let bad = root.0.join("bad.zip");
    let mut bytes = good.clone();
    let middle = bytes.len() / 3;
    bytes[middle..middle + 40].fill(0x55);
    fs::write(&bad, &bytes).unwrap();
    set(&b, "users", "current");
    assert!(b.stage_restore(&bad, at("2026-12-02 10:00:00")).is_err());
    assert!(!b.restore_waiting());
    fs::write(&bad, "hello").unwrap();
    assert!(verify(&bad).unwrap_err().contains("not a valid zip"));
    assert_eq!(value(&b, "users"), "current");
    assert_eq!(b.log().len(), 1, "no safety backup was needed");
}

#[test]
fn automatic_backups_skip_when_nothing_changed_and_a_bad_folder_is_reported() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (root, b, _) = shop("auto");
    assert!(b.daily_due(at("2026-12-01 21:00:00")) && !b.daily_due(at("2026-12-01 20:59:00")));
    assert!(!b.create("daily", at("2026-12-01 21:00:00")).unwrap().skipped);
    assert!(!b.daily_due(at("2026-12-01 22:00:00")));
    assert!(b.create("daily", at("2026-12-02 21:00:00")).unwrap().skipped);
    set(&b, "config", "changed");
    assert!(!b.create("daily", at("2026-12-03 21:00:00")).unwrap().skipped);

    // a folder that can't be made (a file is in the way)
    fs::write(root.0.join("blocker"), "x").unwrap();
    let mut s = b.settings();
    let usb = s.destinations[0].clone();
    s.destinations.push(Destination { path: root.0.join("blocker/sub").to_string_lossy().into_owned(), ..usb });
    b.save_settings(&s).unwrap();
    let e = b.create("manual", at("2026-12-04 10:00:00")).unwrap();
    assert!(e.ok && e.copies_made() == 1 && e.destinations[1].error.is_some(), "{e:?}");
    assert!(test_folder(&s.destinations[1].path).is_err());

    s.destinations.remove(0);
    b.save_settings(&s).unwrap();
    assert!(!b.create("manual", at("2026-12-05 21:00:00")).unwrap().ok);
    assert!(b.warning(at("2026-12-05 22:00:00")).unwrap().contains("failed"));
}

#[test]
fn old_backups_are_thinned_to_days_then_weeks_and_others_are_left_alone() {
    let root = Scratch::new("prune").unwrap();
    let mut day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(); // a Monday
    let mut made = Vec::new();
    for _ in 0..28 {
        let name = format!("MerchantPOS_01_{}-090000_daily.zip", day.format("%Y%m%d"));
        fs::write(root.0.join(&name), "x").unwrap();
        made.push(name);
        day = day.succ_opt().unwrap();
    }
    for other in ["MerchantPOS_02_20260101-090000_daily.zip", "notes.txt", "MerchantPOS_01_20260101-090000_pre-restore.zip"] {
        fs::write(root.0.join(other), "x").unwrap();
    }
    let s = Settings { keep_daily: 3, keep_weekly: 2, keep_special: 1, ..Default::default() };
    let gone = prune(&root.0, "01", &s, at("2026-02-01 12:00:00"), made.last().unwrap());
    let mut left: Vec<String> = fs::read_dir(&root.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(gone.len(), 23, "{left:?}");
    // the last three days, the newest of the two weeks before them, and what isn't ours to count
    let expected = [
        "MerchantPOS_01_20260101-090000_pre-restore.zip", "MerchantPOS_01_20260125-090000_daily.zip",
        "MerchantPOS_01_20260129-090000_daily.zip", "MerchantPOS_01_20260130-090000_daily.zip",
        "MerchantPOS_01_20260131-090000_daily.zip", "MerchantPOS_01_20260201-090000_daily.zip",
        "MerchantPOS_02_20260101-090000_daily.zip", "notes.txt",
    ];
    assert_eq!(left, expected);
}

#[test]
fn big_files_go_into_the_backup_in_chunks_and_come_back_whole() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (_root, b, dest) = shop("big");
    // 5 MB of repeatable noise: several chunks, and it does not compress away
    let mut x: u32 = 12345;
    let big: Vec<u8> = (0..5_000_000)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x >> 24) as u8
        })
        .collect();
    let (big_path, empty_path) = (b.home.join("receipts/SAM/big.bin"), b.home.join("receipts/SAM/empty.txt"));
    fs::write(&big_path, &big).unwrap();
    fs::write(&empty_path, b"").unwrap();
    let original = file_hash(&big_path).unwrap();

    let made = b.create("manual", at("2026-12-01 10:00:00")).unwrap();
    assert!(made.ok, "{made:?}");
    let file = dest.join(made.file.unwrap());
    let manifest = verify(&file).unwrap();
    assert_eq!(manifest["files"]["receipts/SAM/big.bin"]["size"], 5_000_000);
    assert_eq!(manifest["files"]["receipts/SAM/big.bin"]["sha256"].as_str().unwrap(), original);
    assert_eq!(manifest["files"]["receipts/SAM/empty.txt"]["size"], 0);

    // lose them, restore, and they are back byte for byte
    fs::remove_file(&big_path).unwrap();
    fs::remove_file(&empty_path).unwrap();
    b.stage_restore(&file, at("2026-12-02 10:00:00")).unwrap();
    b.apply_pending(|_| Ok(())).unwrap().unwrap();
    assert_eq!(file_hash(&big_path).unwrap(), original);
    assert!(empty_path.exists());
}

#[test]
fn the_databases_are_free_again_as_soon_as_their_copies_exist() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (_root, b, _) = shop("free");
    let scratch = Scratch::new("snapshot").unwrap();
    let copies = b.snapshot(&scratch.0).unwrap();
    assert_eq!(copies.iter().map(|(_, n)| *n).collect::<Vec<_>>(), DBS, "sales first");

    // nothing is still held: a writer gets straight in, on every database
    for name in DBS {
        let writer = Connection::open(b.database(name)).unwrap();
        writer.busy_timeout(Duration::from_millis(1)).unwrap();
        assert!(writer.execute("UPDATE settings SET value = 'later'", []).is_ok(), "{name} is still locked");
    }
    // and the copies hold what was there at the snapshot, not that later write
    for (copy, name) in &copies {
        let got: String = Connection::open(copy).unwrap().query_row("SELECT value FROM settings WHERE key = 'who'", [], |r| r.get(0)).unwrap();
        assert_eq!(got, *name);
    }

    // a missing database stops it before anything is locked
    fs::remove_file(b.database("users")).unwrap();
    assert_eq!(b.snapshot(&scratch.0).unwrap_err(), "users.db was not found.");
    let writer = Connection::open(b.database("checkout")).unwrap();
    writer.busy_timeout(Duration::from_millis(1)).unwrap();
    assert!(writer.execute("UPDATE settings SET value = 'again'", []).is_ok());
}
