//! Starting points for common receipt printers. A profile only sets the HARDWARE settings that
//! differ between printer types (never the print queue's name, which is different on every PC).
//! Pick one to get sensible values, then fine-tune the two numbers a profile can only estimate: how
//! many columns really fit, and how many blank lines it takes to push a receipt past the tear bar.
//! Same list and wording as the Python `utils/printer_profiles.py`.

use crate::print_layout::{default_for, validate_value, Values};

pub struct PrinterProfile {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// The settings it sets, in the order Python lists them.
    pub values: [(&'static str, &'static str); 8],
}

pub const PROFILES: [PrinterProfile; 5] = [
    PrinterProfile {
        id: "epson_tm_u220",
        name: "Epson TM-U220 (dot matrix, 76 mm, tear-off)",
        description: "Impact printer on roll paper, no cutter. Plain-text raw mode, no form feed. Feed lines are an estimate — run the calibration wizard.",
        values: [
            ("receipt_printer_mode", "raw"),
            ("receipt_paper_width_mm", "76"),
            ("receipt_columns", ""),
            ("receipt_left_margin", "0"),
            ("receipt_feed_lines", "5"),
            ("receipt_form_feed", "0"),
            ("receipt_printer_escpos", "0"),
            ("receipt_printer_has_cutter", "0"),
        ],
    },
    PrinterProfile {
        id: "thermal_58",
        name: "Thermal 58 mm (ESC/POS, tear-off)",
        description: "Small thermal printer without a cutter.",
        values: [
            ("receipt_printer_mode", "raw"),
            ("receipt_paper_width_mm", "57"),
            ("receipt_columns", ""),
            ("receipt_left_margin", "0"),
            ("receipt_feed_lines", "4"),
            ("receipt_form_feed", "1"),
            ("receipt_printer_escpos", "1"),
            ("receipt_printer_has_cutter", "0"),
        ],
    },
    PrinterProfile {
        id: "thermal_80_cutter",
        name: "Thermal 80 mm with auto-cutter (ESC/POS)",
        description: "The most common POS thermal printer. The printer feeds and cuts by itself.",
        values: [
            ("receipt_printer_mode", "raw"),
            ("receipt_paper_width_mm", "80"),
            ("receipt_columns", ""),
            ("receipt_left_margin", "0"),
            ("receipt_feed_lines", "2"),
            ("receipt_form_feed", "1"),
            ("receipt_printer_escpos", "1"),
            ("receipt_printer_has_cutter", "1"),
        ],
    },
    PrinterProfile {
        id: "thermal_80_teaoff",
        name: "Thermal 80 mm, tear-off (no cutter)",
        description: "80 mm thermal printer you tear by hand.",
        values: [
            ("receipt_printer_mode", "raw"),
            ("receipt_paper_width_mm", "80"),
            ("receipt_columns", ""),
            ("receipt_left_margin", "0"),
            ("receipt_feed_lines", "5"),
            ("receipt_form_feed", "1"),
            ("receipt_printer_escpos", "1"),
            ("receipt_printer_has_cutter", "0"),
        ],
    },
    PrinterProfile {
        id: "windows_driver_80",
        name: "Windows driver, 80 mm (graphics / raster mode)",
        description: "For a printer with its own Windows driver that can print graphics. Not for a Generic / Text Only queue.",
        values: [
            ("receipt_printer_mode", "raster"),
            ("receipt_paper_width_mm", "80"),
            ("receipt_columns", ""),
            ("receipt_left_margin", "0"),
            ("receipt_feed_lines", "2"),
            ("receipt_form_feed", "1"),
            ("receipt_printer_escpos", "0"),
            ("receipt_printer_has_cutter", "0"),
        ],
    },
];

pub fn get_profile(id: &str) -> Option<&'static PrinterProfile> {
    PROFILES.iter().find(|p| p.id == id)
}

/// The id of the profile whose values equal the current ones, if any.
pub fn matching_profile(values: &Values) -> Option<&'static str> {
    PROFILES
        .iter()
        .find(|p| {
            p.values.iter().all(|(k, v)| {
                let current = values.get(*k).map_or_else(|| default_for(k), String::as_str);
                validate_value(k, current).unwrap_or_default() == *v
            })
        })
        .map(|p| p.id)
}
