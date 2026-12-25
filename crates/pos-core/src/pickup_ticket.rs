//! The "pickup ticket" for a serving station: when it is switched on, every completed sale also
//! prints a short ticket on a second printer: a big order number, the items and quantities, no
//! prices. A port of the Python `utils/pickup_ticket.py` (checked in `tests/pickup_golden.rs`).

use crate::printer_setup::PickupPrinterForm;
use crate::{
    escpos::{Line, LineKind},
    print_layout::Values,
    textwrap,
};

/// The pickup settings and their defaults (per PC, like the receipt printer).
pub const DEFAULTS: [(&str, &str); 11] = [
    ("pickup_enabled", "0"),
    ("pickup_printer_name", ""),
    ("pickup_copies", "1"),
    ("pickup_escpos", "1"),
    ("pickup_has_cutter", "0"),
    ("pickup_columns", ""), // "" = same width as the receipt printer
    ("pickup_feed_lines", "5"),
    ("pickup_title", "PICKUP"),
    ("pickup_show_cashier", "0"),
    ("pickup_show_time", "1"),
    ("pickup_bold_items", "1"),
];

fn setting<'a>(s: &'a Values, key: &str) -> &'a str {
    s.get(key).map_or_else(|| DEFAULTS.iter().find(|(k, _)| *k == key).map_or("", |(_, v)| *v), String::as_str)
}

/// On, and a printer is named. A blank name would fall back to the Windows default printer (usually
/// the cashier's), so a blank name means "do nothing".
pub fn is_active(s: &Values) -> bool {
    setting(s, "pickup_enabled").trim() == "1" && !setting(s, "pickup_printer_name").trim().is_empty()
}

/// The longest ticket title (the Python box stops there).
pub const TITLE_MAX: usize = 30;

/// What Save and the test button refuse on the Pickup page. `receipt_printer` is the saved one.
pub fn check_settings(s: &Values, receipt_printer: &str) -> Result<(), String> {
    PickupPrinterForm::load(s).validate(receipt_printer)?;
    let columns = setting(s, "pickup_columns").trim();
    if !columns.is_empty() && !columns.parse::<i64>().is_ok_and(|n| (16..=80).contains(&n)) {
        return Err("Paper columns must be a number from 16 to 80 (or blank).".to_string());
    }
    if setting(s, "pickup_title").trim().chars().count() > TITLE_MAX {
        return Err(format!("The ticket title can be at most {TITLE_MAX} characters."));
    }
    Ok(())
}

/// A whole number from `lo` to `hi`, or `fallback` when the text is not a number.
pub fn int_in(value: &str, lo: i64, hi: i64, fallback: i64) -> i64 {
    value.trim().parse::<i64>().map_or(fallback, |n| n.clamp(lo, hi))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PickupItem {
    pub product_name: String,
    pub quantity: f64,
    /// "lb" or "kg" for weighed goods.
    pub unit: Option<String>,
    /// A modifier note ("no onions").
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PickupReceipt {
    pub receipt_number: String,
    pub created_at: String,
    pub cashier_name: Option<String>,
    pub items: Vec<PickupItem>,
}

/// `T01-0041` -> `0041`: the part the kitchen shouts out.
pub fn order_number(receipt_number: &str) -> String {
    receipt_number.replace('#', "").rsplit('-').next().unwrap_or("").trim().to_string()
}

/// Python's `{:g}`: six significant digits, trailing zeros dropped, and an exponent form
/// (`1e+06`, `1.5e-05`) for very large or very small numbers.
fn fmt_g(f: f64) -> String {
    if f == 0.0 || !f.is_finite() {
        return if f == 0.0 { "0".into() } else { format!("{f}") };
    }
    // the exponent AFTER rounding to six significant digits (999999.7 rounds up to 1e+06)
    let sci = format!("{f:.5e}"); // like "1.00000e6"
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let trim = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.to_string() };
    if !(-4..6).contains(&exp) {
        return format!("{}e{}{:02}", trim(mantissa), if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    trim(&format!("{f:.decimals$}"))
}

fn qty(q: f64) -> String {
    if q == q.trunc() && q.abs() < 1e15 { format!("{}", q as i64) } else { fmt_g(q) }
}

/// `2026-11-16 14:03:22` -> `14:03` (the raw text when it is not that shape).
fn stamp(created_at: &str) -> String {
    let chars: Vec<char> = created_at.chars().collect();
    if chars.len() >= 16 && (chars[10] == ' ' || chars[10] == 'T') { chars[11..16].iter().collect() } else { created_at.to_string() }
}

fn center_rstrip(text: &str, w: usize) -> String {
    crate::receipt_format::center(text, w).trim_end().to_string()
}

pub fn format_pickup_lines(receipt: &PickupReceipt, settings: &Values, width: usize) -> Vec<Line> {
    let w = width.max(16);
    let div = || Line::new("-".repeat(w), LineKind::Div);
    let item_kind = if setting(settings, "pickup_bold_items").trim() == "1" { LineKind::Title } else { LineKind::Normal };
    let mut lines: Vec<Line> = Vec::new();
    let title = setting(settings, "pickup_title").trim();
    if !title.is_empty() {
        lines.push(Line::new(center_rstrip(title, w), LineKind::Title));
    }
    lines.push(Line::new(center_rstrip(&order_number(&receipt.receipt_number), w), LineKind::BizName));
    lines.push(div());
    if setting(settings, "pickup_show_time").trim() == "1" {
        lines.push(Line::normal(format!("Time: {}", stamp(&receipt.created_at))));
    }
    if setting(settings, "pickup_show_cashier").trim() == "1" {
        if let Some(c) = receipt.cashier_name.as_deref().filter(|c| !c.is_empty()) {
            lines.push(Line::normal(format!("Cashier: {c}")));
        }
    }
    if lines.len() > 3 {
        lines.push(div());
    }
    let mut total = 0.0;
    for item in &receipt.items {
        // a weighed line is one item
        total += if item.unit.is_some() { 1.0 } else { item.quantity };
        let prefix = match &item.unit {
            Some(u) => format!("{} {u}  ", qty(item.quantity)),
            None => format!("{} x ", qty(item.quantity)),
        };
        let wrapped = {
            let parts = textwrap::wrap(&item.product_name, 8.max(w.saturating_sub(prefix.chars().count())));
            if parts.is_empty() { vec![String::new()] } else { parts }
        };
        lines.push(Line::new(format!("{prefix}{}", wrapped[0]), item_kind.clone()));
        for part in &wrapped[1..] {
            lines.push(Line::new(format!("{}{part}", " ".repeat(prefix.chars().count())), item_kind.clone()));
        }
        if let Some(note) = item.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            lines.push(Line::normal(format!("   * {note}")));
        }
    }
    lines.push(div());
    lines.push(Line::normal(format!("Items: {}", qty(total))));
    lines
}

/// The ticket the Test print button prints.
pub fn sample_receipt() -> PickupReceipt {
    PickupReceipt {
        receipt_number: "T01-0042".into(),
        created_at: "2026-11-16 12:30:00".into(),
        cashier_name: Some("Test".into()),
        items: vec![
            PickupItem { product_name: "Chicken Combo".into(), quantity: 2.0, note: None, unit: None },
            PickupItem { product_name: "Fries (large)".into(), quantity: 1.0, note: None, unit: None },
            PickupItem { product_name: "Bottle of water with a deliberately long name to test wrapping".into(), quantity: 3.0, note: None, unit: None },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_refuses_a_bad_width_a_long_title_and_the_receipt_printer() {
        let with = |k: &str, v: &str| -> Values { [("pickup_printer_name".to_string(), "KITCHEN".to_string()), (k.to_string(), v.to_string())].into() };
        assert!(check_settings(&with("pickup_columns", ""), "EPSON").is_ok());
        assert!(check_settings(&with("pickup_columns", "32"), "EPSON").is_ok());
        for bad in ["15", "81", "wide"] {
            assert!(check_settings(&with("pickup_columns", bad), "EPSON").is_err(), "{bad}");
        }
        assert!(check_settings(&with("pickup_title", &"X".repeat(31)), "EPSON").is_err());
        assert!(check_settings(&with("pickup_enabled", "1"), "kitchen").unwrap_err().contains("same as the receipt printer"));
    }
}
