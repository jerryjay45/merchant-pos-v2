//! One print job: the bytes (or text) to send, how many copies, and whether the cash drawer opens
//! before or after. Python's `ThermalPrinter` + `_send_to_printer`.

use pos_core::{escpos::drawer_kick_bytes, print_settings::DrawerWhen};

use crate::transport::{PrinterError, Transport};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// A finished ESC/POS byte stream.
    Bytes(Vec<u8>),
    /// Plain text for a printer without ESC/POS (a dot-matrix on a text-only driver).
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintJob {
    /// The print queue; blank = the system default printer.
    pub queue: String,
    pub copies: u32,
    pub payload: Payload,
    /// Sent in front of every copy: the receipt logo, when this receipt carries one.
    pub logo: Vec<u8>,
    /// Plain text only: end the job with a form feed (a roll printer has no pages: see the setting).
    pub form_feed: bool,
    pub drawer: Option<DrawerWhen>,
    /// Which drawer connector pin to pulse (the standard wiring is pin 2).
    pub drawer_pin: u8,
    /// Put in front of a failure message ("Pickup printer: "), so the cashier knows which printer.
    pub label: String,
}

impl PrintJob {
    pub fn new(queue: impl Into<String>, payload: Payload) -> Self {
        Self { queue: queue.into(), copies: 1, payload, logo: Vec::new(), form_feed: true, drawer: None, drawer_pin: 2, label: String::new() }
    }
}

/// Plain text as the printer gets it: `\n` line ends, a final newline and (optionally) a form feed,
/// and every character outside ASCII sent as `?`.
pub fn text_to_raw(text: &str, form_feed: bool) -> Vec<u8> {
    let normal = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<u8> = normal.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect();
    out.extend_from_slice(if form_feed { b"\n\x0c" } else { b"\n" });
    out
}

/// Sends the job. The drawer pulse is its own tiny job, sent once however many copies there are, and
/// a failed pulse never fails the receipt: it comes back as `Ok(Some(message))` so it can be noted.
pub fn run_job(transport: &dyn Transport, job: &PrintJob) -> Result<Option<String>, PrinterError> {
    let mut kick_error = None;
    let mut kick = |transport: &dyn Transport| {
        if let Err(e) = transport.send(&job.queue, &drawer_kick_bytes(job.drawer_pin)) {
            kick_error = Some(e.to_string());
        }
    };
    if job.drawer == Some(DrawerWhen::Before) {
        kick(transport); // first, so the drawer is open while the receipt prints
    }
    let mut data = job.logo.clone();
    match &job.payload {
        Payload::Bytes(b) => data.extend_from_slice(b),
        Payload::Text(t) => data.extend(text_to_raw(t, job.form_feed)),
    }
    for _ in 0..job.copies.max(1) {
        transport.send(&job.queue, &data)?;
    }
    if job.drawer == Some(DrawerWhen::After) {
        kick(transport);
    }
    Ok(kick_error)
}
