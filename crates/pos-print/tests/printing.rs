//! The print path end to end, without a printer: jobs go through the worker to a mock (or a fake
//! `lpr` program) and the bytes are checked.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use pos_core::{
    escpos::{drawer_kick_bytes, Line, LineKind},
    pickup_ticket::{PickupItem, PickupReceipt},
    print_settings::{DrawerWhen, PrintSettings},
    repo::ConfigRepository,
};
use pos_db::ConfigDb;
use pos_print::{
    job::{run_job, text_to_raw, Payload, PrintJob},
    manager::{copy_filename, drawer_only_job, finish, finish_unadjusted, load_pickup_settings, pickup_job, receipt_job},
    MockTransport, PrintEvent, PrintService, SystemTransport, Transport,
};

fn bytes_job(queue: &str, data: &[u8]) -> PrintJob {
    PrintJob::new(queue, Payload::Bytes(data.to_vec()))
}

#[test]
fn copies_are_one_job_each_and_the_drawer_pulses_once_before_or_after() {
    let kick = drawer_kick_bytes(2);
    for (when, order) in [(None, vec!["R", "R", "R"]), (Some(DrawerWhen::Before), vec!["K", "R", "R", "R"]), (Some(DrawerWhen::After), vec!["R", "R", "R", "K"])] {
        let t = MockTransport::default();
        let job = PrintJob { copies: 3, drawer: when, ..bytes_job("EPSON", b"receipt") };
        assert_eq!(run_job(&t, &job).unwrap(), None);
        let got: Vec<&str> = t.jobs().iter().map(|(_, d)| if *d == kick { "K" } else { "R" }).collect::<Vec<_>>().into_iter().map(|s| s).collect();
        assert_eq!(got, order, "{when:?}");
        assert!(t.jobs().iter().all(|(q, _)| q == "EPSON"));
    }
}

#[test]
fn a_drawer_that_will_not_open_never_fails_the_receipt() {
    let t = MockTransport::default();
    // the drawer's job is the 1st send (before), the receipt the 2nd
    *t.fail_nth.lock().unwrap() = Some((1, "drawer cable unplugged".into()));
    let job = PrintJob { drawer: Some(DrawerWhen::Before), ..bytes_job("Q", b"receipt") };
    let outcome = run_job(&t, &job).unwrap();
    assert_eq!(outcome.as_deref(), Some("drawer cable unplugged"));
    assert_eq!(t.jobs().iter().filter(|(_, d)| d == b"receipt").count(), 1, "the receipt still printed");
    // a receipt that fails IS an error
    let t = MockTransport::default();
    *t.fail_with.lock().unwrap() = Some("printer offline".into());
    assert_eq!(run_job(&t, &bytes_job("Q", b"x")).unwrap_err().to_string(), "printer offline");
}

#[test]
fn plain_text_goes_out_ascii_with_unix_line_ends_and_an_optional_form_feed() {
    assert_eq!(text_to_raw("a\r\nb\rc", false), b"a\nb\nc\n");
    assert_eq!(text_to_raw("a", true), b"a\n\x0c");
    assert_eq!(text_to_raw("caf\u{e9} \u{2014} \u{4e2d}", false), b"caf? ? ?\n", "each character outside ASCII becomes one ?");
}

#[test]
fn the_worker_prints_in_order_never_blocks_the_caller_and_reports_failures_without_stopping() {
    let t = MockTransport::default();
    *t.delay_ms.lock().unwrap() = 30;
    *t.fail_nth.lock().unwrap() = Some((2, "paper out".into()));
    let events: Arc<Mutex<Vec<PrintEvent>>> = Arc::default();
    let sink = events.clone();
    let service = PrintService::start(Arc::new(t.clone()), Arc::new(move |e| sink.lock().unwrap().push(e)));
    let started = std::time::Instant::now();
    for n in 1..=4u8 {
        service.submit(PrintJob { label: if n == 2 { "Pickup printer: ".into() } else { String::new() }, ..bytes_job("Q", &[n]) });
    }
    assert!(started.elapsed() < Duration::from_millis(50), "submitting does not wait for the printer");
    assert!(service.wait_idle(Duration::from_secs(5)));
    let order: Vec<u8> = t.jobs().iter().filter(|(q, _)| !q.starts_with("FAILED")).map(|(_, d)| d[0]).collect();
    assert_eq!(order, [1, 3, 4], "in the order queued; job 2 failed and 3 and 4 still printed");
    assert_eq!(*events.lock().unwrap(), [PrintEvent::Failed { message: "Pickup printer: paper out".into() }]);
    // an offline printer for a while, then back: nothing is lost after the failure
    drop(service);
}

#[test]
fn closing_the_program_waits_for_receipts_still_in_the_queue() {
    let t = MockTransport::default();
    *t.delay_ms.lock().unwrap() = 40;
    let service = PrintService::start(Arc::new(t.clone()), Arc::new(|_| {}));
    for n in 0..3u8 {
        service.submit(bytes_job("Q", &[n]));
    }
    assert!(!service.wait_idle(Duration::from_millis(10)), "still busy");
    drop(service); // waits for the worker
    assert_eq!(t.jobs().len(), 3);
}

#[cfg(unix)]
#[test]
fn the_unix_path_pipes_the_bytes_to_lpr_with_the_queue_name() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("pos-print-lpr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("fake-lpr");
    let out = dir.join("received.bin");
    let args = dir.join("args.txt");
    std::fs::write(&script, format!("#!/bin/sh\necho \"$@\" > {}\ncat > {}\n", args.display(), out.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let t = SystemTransport { lpr: script.display().to_string(), timeout_secs: 5 };
    t.send("EPSON TM-T20", b"\x1b@hello\x0a").unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), b"\x1b@hello\x0a");
    assert_eq!(std::fs::read_to_string(&args).unwrap().trim(), "-l -P EPSON TM-T20");
    // no queue named: the default printer (no -P)
    t.send("  ", b"x").unwrap();
    assert_eq!(std::fs::read_to_string(&args).unwrap().trim(), "-l");
    // a failing lpr is an error carrying its message; a missing command too; a hang is cut off
    std::fs::write(&script, "#!/bin/sh\necho 'printer is offline' >&2\nexit 1\n").unwrap();
    assert_eq!(t.send("Q", b"x").unwrap_err().to_string(), "lpr error: printer is offline");
    assert!(SystemTransport { lpr: "/no/such/lpr".into(), timeout_secs: 1 }.send("Q", b"x").is_err());
    std::fs::write(&script, "#!/bin/sh\nsleep 5\n").unwrap();
    let slow = SystemTransport { lpr: script.display().to_string(), timeout_secs: 1 };
    let err = slow.send("Q", b"x").unwrap_err().to_string();
    assert!(err.contains("timed out"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn lines() -> Vec<Line> {
    vec![
        Line::new("MY STORE", LineKind::BizName),
        Line::normal("caf\u{e9} \u{2014} total"),
        Line::new("TOTAL 5.00", LineKind::Total),
        Line::normal(""),
    ]
}

#[test]
fn settings_default_like_python_and_a_job_is_built_from_them() {
    let db = ConfigDb::open_in_memory().unwrap();
    // nothing saved: the print path's own defaults (plain text; a cutter)
    let s = PrintSettings::load(&db).unwrap();
    assert!(!s.escpos && s.has_cutter && s.copies == 1 && !s.raster_saved);
    let p = finish(&lines(), &s);
    let job = receipt_job(&p, &s, None, None);
    assert!(matches!(&job.payload, Payload::Text(t) if t.contains("MY STORE")));
    assert_eq!(job.queue, "");

    // a Python-style install: ESC/POS on, no cutter, two copies, a named queue, drawer after the receipt
    for (k, v) in [("receipt_printer_name", " EPSON TM-T20 "), ("receipt_printer_escpos", "1"), ("receipt_printer_has_cutter", "0"), ("receipt_copies", "2"),
                   ("receipt_font", "a"), ("receipt_feed_lines", "3"), ("cash_drawer_kick_on_cash_sale", "1"), ("cash_drawer_kick_when", "after"), ("receipt_printer_mode", "raster")] {
        db.set(k, v).unwrap();
    }
    let s = PrintSettings::load(&db).unwrap();
    assert!(s.raster_saved, "a saved raster mode is reported so the page can warn");
    assert_eq!((s.printer_name.as_str(), s.copies, s.escpos, s.has_cutter), ("EPSON TM-T20", 2, true, false));
    let p = finish(&lines(), &s);
    // folded for ESC/POS (cp437 keeps é, turns the dash into a plain one), then 3 blank feed lines
    assert_eq!(p.lines[1].text, "caf\u{e9} - total");
    assert_eq!(p.lines.iter().rev().take_while(|l| l.text.is_empty()).count(), 3);
    let job = receipt_job(&p, &s, s.drawer_for_sale("cash"), None);
    assert_eq!((job.copies, job.drawer), (2, Some(DrawerWhen::After)));
    let Payload::Bytes(b) = &job.payload else { panic!("ESC/POS bytes") };
    assert!(b.starts_with(&[0x1b, 0x40]) && !b.ends_with(&[0x1d, 0x56, 0x00]), "starts with the reset, and no cut for a printer without a cutter");
    assert_eq!(s.drawer_for_sale("card"), None);
    assert_eq!(s.drawer_for_sale("split"), Some(DrawerWhen::After));
    // reprints, voids and reports never fire the drawer: they simply pass None; copies can be overridden
    assert_eq!(receipt_job(&p, &s, None, Some(1)).copies, 1);
    // the manual "Open Drawer" is just the pulse
    assert_eq!(drawer_only_job(&s).payload, Payload::Bytes(drawer_kick_bytes(2)));
    // the calibration sheets ignore the saved feed and margin
    assert_eq!(finish_unadjusted(&lines(), &s, None, None).lines.last().unwrap().text, "TOTAL 5.00");
    assert_eq!(copy_filename("receipt", "#T01/0042", "20261208_170509"), "receipt_T01-0042_20261208_170509.txt");
}

#[test]
fn the_pickup_ticket_goes_to_its_own_printer_only_when_it_is_on_and_named() {
    let db = ConfigDb::open_in_memory().unwrap();
    let s = PrintSettings::load(&db).unwrap();
    let receipt = PickupReceipt {
        receipt_number: "T01-0042".into(),
        created_at: "2026-11-16 12:30:00".into(),
        cashier_name: Some("Test".into()),
        items: vec![PickupItem { product_name: "Chicken Combo".into(), quantity: 2.0, note: None, unit: None }],
    };
    let off = load_pickup_settings(&db).unwrap();
    assert!(pickup_job(&receipt, &off, &s, false).is_none(), "off by default");
    db.set("pickup_enabled", "1").unwrap();
    assert!(pickup_job(&receipt, &load_pickup_settings(&db).unwrap(), &s, false).is_none(), "on but no printer named: nothing (not the default printer)");
    db.set("pickup_printer_name", " KITCHEN ").unwrap();
    db.set("pickup_copies", "9").unwrap();
    db.set("pickup_has_cutter", "1").unwrap();
    let (p, job) = pickup_job(&receipt, &load_pickup_settings(&db).unwrap(), &s, false).unwrap();
    assert_eq!((job.queue.as_str(), job.copies, job.label.as_str()), ("KITCHEN", 3, "Pickup printer: "));
    assert!(p.text.contains("0042") && p.text.contains("2 x Chicken Combo"));
    let Payload::Bytes(b) = &job.payload else { panic!("ESC/POS by default") };
    assert!(b.ends_with(&[0x1d, 0x56, 0x00]), "this printer has a cutter");
    // the Test button prints even while the feature is off, as long as a printer is named
    db.set("pickup_enabled", "0").unwrap();
    assert!(pickup_job(&receipt, &load_pickup_settings(&db).unwrap(), &s, false).is_none());
    assert!(pickup_job(&receipt, &load_pickup_settings(&db).unwrap(), &s, true).is_some());
}
