//! Turns finished receipt lines into print jobs, the way Python's `print_manager` does: the layout's
//! finish pass, the plain-text form (also saved as the text copy), ESC/POS bytes when the printer
//! speaks them, the copies, and the drawer. No printing happens here; the jobs go to a `PrintService`.

use pos_core::{
    escpos::{build_escpos_bytes, drawer_kick_bytes, Line},
    pickup_ticket::{self, format_pickup_lines, int_in, PickupReceipt},
    print_layout::{finalize_lines, FinishOverrides, Values},
    print_settings::{DrawerWhen, PrintSettings},
    receipt_format::lines_to_text,
    repo::{ConfigRepository, StorageError},
};

use crate::job::{Payload, PrintJob};

/// A receipt ready to print: the finished lines and their plain-text form (the text copy that is
/// always saved, and what a printer without ESC/POS gets).
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub lines: Vec<Line>,
    pub text: String,
}

/// The layout's finish pass (character folding, divider, margin, feed lines).
pub fn finish(lines: &[Line], s: &PrintSettings) -> Prepared {
    finish_with(lines, s, FinishOverrides::default())
}

pub fn finish_with(lines: &[Line], s: &PrintSettings, over: FinishOverrides) -> Prepared {
    let lines = finalize_lines(lines, &s.layout, over, s.fold);
    let text = lines_to_text(&lines);
    Prepared { lines, text }
}

/// The calibration sheets and the test receipt: the saved margin and feed must not distort what is
/// being measured, so both are zero unless given.
pub fn finish_unadjusted(lines: &[Line], s: &PrintSettings, feed: Option<i64>, margin: Option<i64>) -> Prepared {
    finish_with(lines, s, FinishOverrides { feed: Some(Some(feed.unwrap_or(0))), margin: Some(Some(margin.unwrap_or(0))) })
}

/// The job for a receipt printed on the receipt printer. `copies`: None = the saved copies per sale.
pub fn receipt_job(p: &Prepared, s: &PrintSettings, drawer: Option<DrawerWhen>, copies: Option<u32>) -> PrintJob {
    let payload = if s.escpos {
        Payload::Bytes(build_escpos_bytes(&p.lines, s.has_cutter, &s.layout.font, &s.layout.heading_size, &s.layout.total_size))
    } else {
        Payload::Text(p.text.clone())
    };
    PrintJob {
        queue: s.printer_name.clone(),
        copies: copies.unwrap_or(s.copies).max(1),
        payload,
        logo: Vec::new(),
        form_feed: s.layout.form_feed,
        drawer,
        drawer_pin: 2,
        label: String::new(),
    }
}

/// The cash-drawer pulse on its own (the "Open Drawer" button): one tiny job, no receipt.
pub fn drawer_only_job(s: &PrintSettings) -> PrintJob {
    PrintJob { queue: s.printer_name.clone(), copies: 1, payload: Payload::Bytes(drawer_kick_bytes(2)), logo: Vec::new(), form_feed: false, drawer: None, drawer_pin: 2, label: String::new() }
}

/// The pickup settings as saved (a missing key reads as its default).
pub fn load_pickup_settings(config: &(impl ConfigRepository + ?Sized)) -> Result<Values, StorageError> {
    let mut v = Values::new();
    for (key, default) in pickup_ticket::DEFAULTS {
        v.insert(key.to_string(), config.get(key)?.unwrap_or_else(|| default.to_string()));
    }
    Ok(v)
}

/// The pickup ticket for a sale: its prepared lines and job, or None when the feature is off (or no
/// printer is named). `test`: the Test button prints even while the feature is off, as long as a
/// printer is named. It uses the receipt's character folding and margin but its own width and feed.
pub fn pickup_job(receipt: &PickupReceipt, pickup: &Values, s: &PrintSettings, test: bool) -> Option<(Prepared, PrintJob)> {
    let get = |k: &str| pickup.get(k).map(String::as_str).unwrap_or_else(|| pickup_ticket::DEFAULTS.iter().find(|(d, _)| *d == k).map_or("", |(_, v)| *v));
    let named = !get("pickup_printer_name").trim().is_empty();
    if !(test && named) && !pickup_ticket::is_active(pickup) {
        return None;
    }
    let cols = int_in(get("pickup_columns"), 16, 80, i64::from(s.layout.columns));
    let feed = int_in(get("pickup_feed_lines"), 0, 20, 5);
    let copies = int_in(get("pickup_copies"), 1, 3, 1) as u32;
    let cutter = get("pickup_has_cutter").trim() == "1";
    let width = (cols - i64::from(s.layout.margin)).max(16) as usize;
    let lines = finalize_lines(&format_pickup_lines(receipt, pickup, width), &s.layout, FinishOverrides { feed: Some(Some(feed)), margin: None }, s.fold);
    let text = lines_to_text(&lines);
    let payload = if get("pickup_escpos").trim() == "1" {
        Payload::Bytes(build_escpos_bytes(&lines, cutter, &s.layout.font, "double", "normal"))
    } else {
        Payload::Text(text.clone())
    };
    let job = PrintJob {
        queue: get("pickup_printer_name").trim().to_string(),
        copies,
        payload,
        logo: Vec::new(),
        form_feed: s.layout.form_feed,
        drawer: None,
        drawer_pin: 2,
        label: "Pickup printer: ".to_string(),
    };
    Some((Prepared { lines, text }, job))
}

/// `receipt_T01-0042_20261208_170509.txt`: the file name of a saved text copy.
pub fn copy_filename(prefix: &str, receipt_number: &str, stamp: &str) -> String {
    format!("{prefix}_{}_{stamp}.txt", crate::files::safe_num(receipt_number))
}
