//! Paper-width lookup and the plain-language "printer check" for the chosen print queue. The pure
//! part of the Python `utils/printer_capabilities.py`: the OS side (listing queues, asking a driver
//! for its paper width) lives with the printer transport.

/// 76 mm / 40 columns: the printer most setups actually have (a dot-matrix TM-U220), and 40 columns
/// fits safely within every other paper size, so a receipt formatted for it never gets cut off.
pub const FALLBACK_COLUMNS: u32 = 40;
pub const STANDARD_WIDTHS_MM: [u32; 5] = [57, 70, 76, 80, 102];

/// Real printable-area column counts per paper size at 12 CPI: not a naive width/25.4*12, which
/// overstates the printable width (the paper includes margins the printer can't print into).
const KNOWN_COLUMNS: [(f64, u32); 5] = [(57.0, 32), (70.0, 38), (76.0, 40), (80.0, 42), (102.0, 56)];

/// Column count for a paper width: an exact standard size when possible, otherwise the closest one
/// (the first of two equally close ones).
pub fn columns_for_width_mm(width_mm: f64) -> u32 {
    if let Some((_, c)) = KNOWN_COLUMNS.iter().find(|(k, _)| *k == width_mm) {
        return *c;
    }
    let mut best = KNOWN_COLUMNS[0];
    for k in KNOWN_COLUMNS {
        if (k.0 - width_mm).abs() < (best.0 - width_mm).abs() {
            best = k;
        }
    }
    best.1
}

/// The same for a width typed as text; text that is not a number gives the fallback.
pub fn columns_for_width_mm_str(width_mm: &str) -> u32 {
    width_mm.trim().parse::<f64>().map_or(FALLBACK_COLUMNS, columns_for_width_mm)
}

/// A receipt roll is never narrower than ~40 mm or wider than ~120 mm. A Generic / Text Only queue
/// left on Letter or A4 reports 216 mm or more, which is "the driver doesn't know", not a paper size.
pub const PLAUSIBLE_RECEIPT_MM: (u32, u32) = (40, 120);

/// An installed print queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintQueue {
    pub name: String,
    pub driver: String,
    pub port: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Ok,
    Info,
    Warn,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Ok => "ok",
            Severity::Info => "info",
            Severity::Warn => "warn",
        }
    }
}

/// Plain-language findings about the chosen print queue.
pub fn check_queue(name: &str, mode: &str, queues: &[PrintQueue]) -> Vec<(Severity, String)> {
    let mut notes: Vec<(Severity, String)> = Vec::new();
    if name.trim().is_empty() {
        notes.push((Severity::Info, "No printer chosen: receipts go to the Windows default printer.".into()));
        return notes;
    }
    let Some(q) = queues.iter().find(|x| x.name.trim().to_lowercase() == name.trim().to_lowercase()) else {
        if queues.is_empty() {
            notes.push((Severity::Info, "Could not list the installed printers on this PC.".into()));
        } else {
            notes.push((Severity::Warn, format!("'{name}' is not one of the installed printers. Pick it from the list so receipts don't go nowhere.")));
        }
        return notes;
    };
    let drv = q.driver.to_lowercase();
    let text_only = drv.contains("text only") || drv.starts_with("generic");
    let driver_or = |fallback: &str| if q.driver.is_empty() { fallback.to_string() } else { q.driver.clone() };
    if mode == "raster" && text_only {
        notes.push((Severity::Warn, format!("'{}' uses a Generic / Text Only driver, which cannot print graphics. Switch the print mode to Raw (plain text).", q.name)));
    } else if mode == "raw" && text_only {
        notes.push((Severity::Ok, "Generic / Text Only driver with raw printing: the receipt is sent straight to the printer. The queue's page size is ignored.".into()));
    } else if mode == "raw" {
        notes.push((
            Severity::Ok,
            format!("Raw printing: bytes go straight to the printer, so the driver's page size and margins don't apply ({}).", driver_or("driver unknown")),
        ));
    } else {
        notes.push((Severity::Ok, format!("Raster printing through '{}'. The page size is set from the paper-width setting.", driver_or("the driver"))));
    }
    if !q.port.is_empty() {
        notes.push((Severity::Info, format!("Connected on {}.", q.port)));
    }
    notes
}
