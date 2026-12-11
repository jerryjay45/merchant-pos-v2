//! Everything the print path reads from the settings, in one place: which printer, how many copies,
//! whether to send ESC/POS commands or plain text, the cutter, and when the cash drawer fires.
//! Reads the same keys as the Python `utils/print_manager.py` / `utils/thermal_printer.py`.
//!
//! Python reads a few keys with a different default here than in the layout code (ESC/POS is OFF
//! and the cutter is ON when the key was never saved). That is kept as it is, so a printer set up
//! with the Python app behaves exactly as before; the Printer Setup page always saves every key.
//!
//! Receipts are always raw: a saved "raster" mode is reported (`raster_saved`) so the page can warn,
//! and is printed as raw.

use crate::{
    print_layout::{fold_target_from_values, layout_from_values, default_for, FoldTarget, Layout, Values, SPEC_KEYS},
    repo::{ConfigRepository, StorageError},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerWhen {
    /// While the receipt prints (the default): the cashier takes the money out without waiting.
    Before,
    /// After the receipt has gone to the printer.
    After,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrintSettings {
    /// The Windows print queue; blank = the system default printer.
    pub printer_name: String,
    /// Copies per sale receipt.
    pub copies: u32,
    /// Send ESC/POS commands (bold, sizes, cut) instead of plain text.
    pub escpos: bool,
    pub has_cutter: bool,
    pub drawer_on_cash_sale: bool,
    pub drawer_when: DrawerWhen,
    pub layout: Layout,
    pub fold: Option<FoldTarget>,
    /// The saved print mode is "raster", which this app does not do: shown as a warning.
    pub raster_saved: bool,
    /// Every layout/printer setting as saved (defaults filled in), for the setup code and the pages.
    pub values: Values,
}

/// Every layout and printer setting: the saved value, or its default.
pub fn load_values(config: &(impl ConfigRepository + ?Sized)) -> Result<Values, StorageError> {
    let mut values = Values::new();
    for key in SPEC_KEYS {
        let v = config.get(key)?.unwrap_or_else(|| default_for(key).to_string());
        values.insert(key.to_string(), v);
    }
    Ok(values)
}

impl PrintSettings {
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        let mut values = load_values(config)?;
        let raster_saved = values.get("receipt_printer_mode").is_some_and(|m| m.trim() == "raster");
        values.insert("receipt_printer_mode".into(), "raw".into());
        let flag = |key: &str, default: &str| -> Result<bool, StorageError> { Ok(config.get(key)?.unwrap_or_else(|| default.to_string()).trim() == "1") };
        let copies = config.get("receipt_copies")?.and_then(|c| c.trim().parse::<i64>().ok()).unwrap_or(1).max(1) as u32;
        let when = config.get("cash_drawer_kick_when")?.unwrap_or_else(|| "before".into());
        // the print path reads these two with its own defaults (see the module note)
        let escpos = flag("receipt_printer_escpos", "0")?;
        let mut fold_values = values.clone();
        if config.get("receipt_printer_escpos")?.is_none() {
            fold_values.remove("receipt_printer_escpos");
        }
        Ok(Self {
            printer_name: config.get("receipt_printer_name")?.unwrap_or_default().trim().to_string(),
            copies,
            escpos,
            has_cutter: flag("receipt_printer_has_cutter", "1")?,
            drawer_on_cash_sale: flag("cash_drawer_kick_on_cash_sale", "0")?,
            drawer_when: if when.trim() == "after" { DrawerWhen::After } else { DrawerWhen::Before },
            layout: layout_from_values(&values),
            fold: fold_target_from_values(&fold_values),
            raster_saved,
            values,
        })
    }

    /// Does this payment open the drawer? Only a cash or split sale, only when the option is on.
    pub fn drawer_for_sale(&self, payment_method: &str) -> Option<DrawerWhen> {
        (self.drawer_on_cash_sale && matches!(payment_method, "cash" | "split")).then_some(self.drawer_when)
    }

    /// For the Test print button and manual opens: the option alone decides.
    pub fn drawer_if_enabled(&self, enabled: bool) -> Option<DrawerWhen> {
        enabled.then_some(self.drawer_when)
    }
}
