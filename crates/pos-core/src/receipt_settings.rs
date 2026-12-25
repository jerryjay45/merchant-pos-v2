//! Printing > Receipt (advanced): which settings the page owns, their checks and messages (Python's
//! wording), and "Reset layout". The printer's name, copies and drawer live on Printer Setup.

use crate::print_layout::{default_for, layout_from_values, validate_value, Values, SHARED_DEFAULTS};

/// The settings the page shows and saves, with the label used in messages.
pub const PAGE_KEYS: [(&str, &str); 18] = [
    ("receipt_paper_width_mm", "Paper width (mm)"),
    ("receipt_columns", "Columns"),
    ("receipt_left_margin", "Left margin"),
    ("receipt_feed_lines", "Paper feed after receipt"),
    ("receipt_form_feed", "Form feed"),
    ("receipt_printer_escpos", "ESC/POS formatting"),
    ("receipt_printer_has_cutter", "Automatic cutter"),
    ("receipt_font", "Text size (font)"),
    ("receipt_heading_size", "Business name size"),
    ("receipt_total_size", "TOTAL line size"),
    ("receipt_show_address", "Show address"),
    ("receipt_show_phone", "Show phone"),
    ("receipt_show_trn", "Show TRN"),
    ("receipt_show_cashier", "Show cashier"),
    ("receipt_header_extra", "Extra header lines"),
    ("receipt_footer_extra", "Extra footer lines"),
    ("receipt_divider", "Divider character"),
    // always raw: saving replaces a mode left on "raster" by the Python app
    ("receipt_printer_mode", "Print mode"),
];

/// The pairs to save, cleaned as Python cleans them, or every problem in one "Not saved" message.
pub fn checked_pairs(values: &Values) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    let mut errors = Vec::new();
    for (key, label) in PAGE_KEYS {
        let value = values.get(key).map_or_else(|| default_for(key), String::as_str);
        match validate_value(key, value) {
            Ok(clean) => pairs.push((key.to_string(), clean)),
            Err(e) => errors.push(format!("{label}: {e}")),
        }
    }
    let margin: i64 = values.get("receipt_left_margin").and_then(|m| m.trim().parse().ok()).unwrap_or(0);
    if margin > i64::from(layout_from_values(values).columns) - 16 {
        errors.push("Left margin: leaves fewer than 16 columns for text".to_string());
    }
    if errors.is_empty() {
        Ok(pairs)
    } else {
        Err(format!("Not saved — {}", errors.join("; ")))
    }
}

/// Columns, margin, feed, form feed, text size and the receipt content back to the standard
/// receipt. The paper width and printer commands stay.
pub fn reset_layout(values: &mut Values) {
    for key in ["receipt_columns", "receipt_left_margin", "receipt_feed_lines", "receipt_form_feed", "receipt_font"] {
        values.insert(key.to_string(), default_for(key).to_string());
    }
    for (key, value) in SHARED_DEFAULTS {
        values.insert(key.to_string(), value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Values {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn defaults_save_and_problems_are_all_named() {
        assert_eq!(checked_pairs(&Values::new()).unwrap().len(), PAGE_KEYS.len());
        let e = checked_pairs(&with(&[("receipt_columns", "500"), ("receipt_left_margin", "99")])).unwrap_err();
        assert!(e.starts_with("Not saved — ") && e.contains("Columns:") && e.contains("Left margin:"), "{e}");
        let e = checked_pairs(&with(&[("receipt_columns", "24"), ("receipt_left_margin", "10")])).unwrap_err();
        assert!(e.contains("fewer than 16 columns"), "{e}");
    }

    #[test]
    fn reset_keeps_the_paper_and_printer_commands() {
        let mut v = with(&[("receipt_paper_width_mm", "58"), ("receipt_printer_escpos", "1"), ("receipt_columns", "30"), ("receipt_show_trn", "0")]);
        reset_layout(&mut v);
        assert_eq!((v["receipt_paper_width_mm"].as_str(), v["receipt_printer_escpos"].as_str()), ("58", "1"));
        assert_eq!((v["receipt_columns"].as_str(), v["receipt_show_trn"].as_str()), ("38", "1"));
    }
}
