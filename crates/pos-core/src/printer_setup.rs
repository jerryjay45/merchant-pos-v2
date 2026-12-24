//! Printing > Printer Setup: the cashier-level printer settings (which printer, paper width, copies,
//! drawer, pickup printer) with Python's validation and wording
//! (`ui/shared/printer_setup_tab.py`). The advanced pages (layout, calibration, pickup details) are
//! a manager's.

use crate::{
    print_layout::validate_value,
    print_settings::DrawerWhen,
    printer_check::{PLAUSIBLE_RECEIPT_MM, STANDARD_WIDTHS_MM},
    repo::{ConfigRepository, StorageError},
};

/// The paper width, among the standard sizes, closest to `mm` (the first of two equally close).
pub fn closest_standard_width(mm: i64) -> i64 {
    let mut best = i64::from(STANDARD_WIDTHS_MM[0]);
    for w in STANDARD_WIDTHS_MM {
        if (i64::from(w) - mm).abs() < (best - mm).abs() {
            best = i64::from(w);
        }
    }
    best
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptPrinterForm {
    pub printer_name: String,
    pub width_mm: i64,
    pub copies: i64,
    pub drawer_on_cash_sale: bool,
    pub drawer_when: DrawerWhen,
    /// The Print receipt box at checkout starts ticked.
    pub print_by_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickupPrinterForm {
    pub enabled: bool,
    pub printer_name: String,
    pub copies: i64,
}

fn int_in(value: Option<String>, lo: i64, hi: i64, default: i64) -> i64 {
    value.and_then(|v| v.trim().parse::<f64>().ok()).map_or(default, |f| (f.trunc() as i64).clamp(lo, hi))
}

impl ReceiptPrinterForm {
    /// What is saved now. The paper width shows as the closest standard size.
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        let mm = config.get("receipt_paper_width_mm")?.and_then(|v| v.trim().parse::<f64>().ok()).filter(|f| f.is_finite()).map_or(76, |f| f.trunc() as i64);
        Ok(Self {
            printer_name: config.get("receipt_printer_name")?.unwrap_or_default().trim().to_string(),
            width_mm: closest_standard_width(mm),
            copies: int_in(config.get("receipt_copies")?, 1, 5, 1),
            drawer_on_cash_sale: config.get("cash_drawer_kick_on_cash_sale")?.unwrap_or_else(|| "0".into()).trim() == "1",
            drawer_when: if config.get("cash_drawer_kick_when")?.unwrap_or_else(|| "before".into()).trim() == "after" { DrawerWhen::After } else { DrawerWhen::Before },
            print_by_default: config.get("checkout_print_receipt_default")?.unwrap_or_else(|| "1".into()).trim() == "1",
        })
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        let flag = |b: bool| if b { "1" } else { "0" }.to_string();
        vec![
            ("receipt_printer_name".into(), self.printer_name.trim().to_string()),
            ("receipt_paper_width_mm".into(), self.width_mm.to_string()),
            ("receipt_copies".into(), self.copies.to_string()),
            ("cash_drawer_kick_on_cash_sale".into(), flag(self.drawer_on_cash_sale)),
            ("cash_drawer_kick_when".into(), if self.drawer_when == DrawerWhen::After { "after" } else { "before" }.into()),
            ("checkout_print_receipt_default".into(), flag(self.print_by_default)),
        ]
    }

    /// "Printer name: longer than 200 characters", checked on the name, the width and the copies.
    pub fn validate(&self) -> Result<(), String> {
        let pairs = self.pairs();
        for key in ["receipt_printer_name", "receipt_paper_width_mm", "receipt_copies"] {
            let value = &pairs.iter().find(|(k, _)| k == key).unwrap().1;
            if let Err(err) = validate_value(key, value) {
                let label = key.replace("receipt_", "").replace('_', " ");
                let mut c = label.chars();
                let label = c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default();
                return Err(format!("{label}: {err}"));
            }
        }
        Ok(())
    }
}

impl PickupPrinterForm {
    pub fn load(pickup: &crate::print_layout::Values) -> Self {
        let get = |k: &str, d: &str| pickup.get(k).map_or(d, String::as_str).to_string();
        Self {
            enabled: get("pickup_enabled", "0").trim() == "1",
            printer_name: get("pickup_printer_name", "").trim().to_string(),
            copies: int_in(Some(get("pickup_copies", "1")), 1, 3, 1),
        }
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        vec![
            ("pickup_enabled".into(), if self.enabled { "1" } else { "0" }.into()),
            ("pickup_printer_name".into(), self.printer_name.trim().to_string()),
            ("pickup_copies".into(), self.copies.to_string()),
        ]
    }

    /// `receipt_printer` is what is typed in the receipt printer box right now.
    pub fn validate(&self, receipt_printer: &str) -> Result<(), String> {
        let name = self.printer_name.trim();
        if self.enabled && name.is_empty() {
            return Err("Choose the serving-station printer, or untick the pickup ticket.".into());
        }
        let rec = receipt_printer.trim();
        if !name.is_empty() && !rec.is_empty() && name.to_lowercase() == rec.to_lowercase() {
            return Err("The pickup printer is the same as the receipt printer. Choose a different one.".into());
        }
        Ok(())
    }

    /// Saving only the receipt printer (before its test print) must not leave it equal to an
    /// enabled pickup printer.
    pub fn conflict_with(&self, receipt_printer: &str) -> Result<(), String> {
        let (p, r) = (self.printer_name.trim(), receipt_printer.trim());
        if self.enabled && !p.is_empty() && !r.is_empty() && p.to_lowercase() == r.to_lowercase() {
            return Err("The receipt printer is the same as the pickup printer. Choose a different one.".into());
        }
        Ok(())
    }
}

/// "Prints about 38 characters per line." and, when calibration set the line length by hand, why
/// changing the width here won't change it.
pub fn width_note(columns: u32, manual_columns: bool) -> String {
    let mut text = format!("Prints about {columns} characters per line.");
    if manual_columns {
        text.push_str(
            " The line length was set by printer calibration, so changing the width here will not change it; a manager can re-run the calibration.",
        );
    }
    text
}

/// What the Detect button says and, when the driver's width is a receipt width, which standard size
/// to set.
pub fn detect_result(reported_mm: Option<i64>) -> (String, Option<i64>) {
    let (lo, hi) = PLAUSIBLE_RECEIPT_MM;
    match reported_mm {
        None => ("Couldn't read a paper width from the driver — choose it manually.".to_string(), None),
        Some(mm) if !(i64::from(lo)..=i64::from(hi)).contains(&mm) => {
            (format!("The driver reports {mm} mm, which isn't a receipt width. Choose the width manually."), None)
        }
        Some(mm) => {
            let closest = closest_standard_width(mm);
            (format!("Driver reports {mm} mm — set to {closest} mm."), Some(closest))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> ReceiptPrinterForm {
        ReceiptPrinterForm { printer_name: " EPSON TM ".into(), width_mm: 80, copies: 2, drawer_on_cash_sale: true, drawer_when: DrawerWhen::After, print_by_default: false }
    }

    #[test]
    fn the_nearest_standard_paper_width_is_chosen() {
        for (mm, want) in [(76, 76), (79, 80), (58, 57), (60, 57), (61, 57), (63, 57), (64, 70), (74, 76), (90, 80), (91, 80), (100, 102), (30, 57), (500, 102)] {
            assert_eq!(closest_standard_width(mm), want, "{mm}");
        }
        assert_eq!(closest_standard_width(73), 70, "73 is as close to 70 as to 76: the first wins");
    }

    #[test]
    fn the_receipt_form_validates_with_pythons_words_and_writes_the_six_keys() {
        assert!(form().validate().is_ok());
        assert_eq!(
            form().pairs(),
            [
                ("receipt_printer_name", "EPSON TM"),
                ("receipt_paper_width_mm", "80"),
                ("receipt_copies", "2"),
                ("cash_drawer_kick_on_cash_sale", "1"),
                ("cash_drawer_kick_when", "after"),
                ("checkout_print_receipt_default", "0")
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );
        let long = ReceiptPrinterForm { printer_name: "x".repeat(201), ..form() };
        assert_eq!(long.validate().unwrap_err(), "Printer name: longer than 200 characters");
        assert_eq!(ReceiptPrinterForm { width_mm: 10, ..form() }.validate().unwrap_err(), "Paper width mm: 10 is outside the allowed range 30–120");
        assert_eq!(ReceiptPrinterForm { copies: 9, ..form() }.validate().unwrap_err(), "Copies: 9 is outside the allowed range 1–5");
    }

    #[test]
    fn the_pickup_printer_must_be_named_and_different_from_the_receipt_printer() {
        let p = |enabled, name: &str| PickupPrinterForm { enabled, printer_name: name.into(), copies: 1 };
        assert!(p(false, "").validate("EPSON").is_ok(), "off and blank is fine");
        assert!(p(true, "KITCHEN").validate("EPSON").is_ok());
        assert_eq!(p(true, " ").validate("EPSON").unwrap_err(), "Choose the serving-station printer, or untick the pickup ticket.");
        assert_eq!(p(true, "epson").validate(" EPSON ").unwrap_err(), "The pickup printer is the same as the receipt printer. Choose a different one.");
        assert_eq!(p(false, "epson").validate("EPSON").unwrap_err(), "The pickup printer is the same as the receipt printer. Choose a different one.", "even while switched off, a named printer may not equal the receipt printer");
        assert!(p(true, "KITCHEN").validate("").is_ok(), "a blank receipt printer is the default printer: no clash");
        assert_eq!(p(true, "Epson").conflict_with("EPSON").unwrap_err(), "The receipt printer is the same as the pickup printer. Choose a different one.");
        assert!(p(false, "Epson").conflict_with("EPSON").is_ok(), "the early check only cares when the pickup is on");
        assert_eq!(p(true, "K").pairs(), [("pickup_enabled".to_string(), "1".to_string()), ("pickup_printer_name".into(), "K".into()), ("pickup_copies".into(), "1".into())]);
    }

    #[test]
    fn the_width_note_and_the_detect_button_say_what_python_says() {
        assert_eq!(width_note(38, false), "Prints about 38 characters per line.");
        assert!(width_note(40, true).ends_with("a manager can re-run the calibration."));
        assert_eq!(detect_result(None).0, "Couldn't read a paper width from the driver — choose it manually.");
        assert_eq!(detect_result(Some(216)), ("The driver reports 216 mm, which isn't a receipt width. Choose the width manually.".to_string(), None));
        assert_eq!(detect_result(Some(39)).1, None);
        assert_eq!(detect_result(Some(79)), ("Driver reports 79 mm — set to 80 mm.".to_string(), Some(80)));
        assert_eq!(detect_result(Some(120)).1, Some(102));
    }
}
