//! Printing: sending bytes to a receipt printer, and everything around a print that must never
//! stop a sale: one ordered worker so receipts come out in sale order and a slow printer can't
//! freeze the till, a saved text copy of every receipt, and a warning (never a rolled-back sale)
//! when a print fails. Receipt text and ESC/POS bytes come from `pos-core`; this crate only moves
//! them. Python's `utils/thermal_printer.py` and `utils/print_manager.py`, raw mode only.

pub mod files;
pub mod job;
pub mod labels;
pub mod logo;
pub mod manager;
pub mod pages;
pub mod queues;
pub mod service;
pub mod transport;

pub use files::{safe_folder_name, safe_num, save_text_copy};
pub use job::{run_job, text_to_raw, Payload, PrintJob};
pub use service::{PrintEvent, PrintService};
pub use queues::{Commands, FakePrinterSystem, PrinterSystem, RealPrinterSystem};
pub use transport::{FileTransport, MockTransport, PrinterError, SystemTransport, Transport};
