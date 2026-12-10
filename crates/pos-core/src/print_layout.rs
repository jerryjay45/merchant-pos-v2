//! Receipt layout: the settings that shape a printed receipt, and the "finish" pass applied to every
//! receipt just before it is printed. A port of the Python `utils/receipt_layout.py`, checked
//! value for value against it (`tests/print_golden.rs`).
//!
//! Two kinds of setting, kept apart on purpose:
//!  * hardware settings belong to ONE printer on ONE PC (paper width, feed lines, cutter, margin,
//!    queue name...) and are never shared between terminals;
//!  * shared settings are the receipt's LOOK (which header lines show, footer text, divider style),
//!    the same on every terminal of a business.
//!
//! Every default reproduces what the app printed before these settings existed.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use unicode_normalization::{char::canonical_combining_class, UnicodeNormalization};

use crate::{
    escpos::{Line, LineKind},
    printer_check::{columns_for_width_mm_str, FALLBACK_COLUMNS},
};

pub const HEADING_SIZES: [&str; 3] = ["normal", "tall", "double"];
pub const TOTAL_SIZES: [&str; 2] = ["normal", "tall"];
pub const DIVIDER_CHOICES: [&str; 6] = ["-", "=", "*", "_", ".", "~"];
/// Font B fits about 4/3 as many characters as Font A on the same paper.
pub const FONT_B_RATIO: (u32, u32) = (4, 3);

/// Settings that belong to one printer on one PC (key, default).
pub const HARDWARE_DEFAULTS: [(&str, &str); 14] = [
    ("receipt_printer_name", ""),
    ("receipt_printer_mode", "raw"),
    ("receipt_paper_width_mm", "76"),
    ("receipt_columns", "38"), // "" = work it out from the paper width
    ("receipt_left_margin", "0"),
    ("receipt_feed_lines", "7"), // "" = legacy: leave the formatter's 2 blank lines
    ("receipt_form_feed", "0"),
    ("receipt_printer_escpos", "1"),
    ("receipt_font", "b"), // ESC/POS font: a standard, b compact (more columns)
    ("receipt_raster_font_pt", ""),
    ("receipt_printer_has_cutter", "0"),
    ("cash_drawer_kick_on_cash_sale", "0"),
    ("cash_drawer_kick_when", "before"),
    ("receipt_copies", "1"),
];

/// Settings that are the receipt's look, the same on every terminal (key, default).
pub const SHARED_DEFAULTS: [(&str, &str); 9] = [
    ("receipt_show_address", "1"),
    ("receipt_show_phone", "1"),
    ("receipt_show_trn", "1"),
    ("receipt_show_cashier", "1"),
    ("receipt_header_extra", ""),
    ("receipt_footer_extra", ""),
    ("receipt_divider", "-"),
    ("receipt_heading_size", "normal"),
    ("receipt_total_size", "normal"),
];

/// How one setting is checked.
#[derive(Debug, Clone, Copy)]
enum Rule {
    Int(i64, i64),
    OptInt(i64, i64),
    Bool,
    Choice(&'static [&'static str]),
    Text(usize),
    Lines(usize, usize),
}

/// Every setting that has a rule, in the Python `SPEC` order.
pub const SPEC_KEYS: [&str; 23] = [
    "receipt_printer_name",
    "receipt_printer_mode",
    "receipt_paper_width_mm",
    "receipt_columns",
    "receipt_left_margin",
    "receipt_feed_lines",
    "receipt_form_feed",
    "receipt_printer_escpos",
    "receipt_font",
    "receipt_raster_font_pt",
    "receipt_heading_size",
    "receipt_total_size",
    "receipt_printer_has_cutter",
    "cash_drawer_kick_on_cash_sale",
    "cash_drawer_kick_when",
    "receipt_copies",
    "receipt_show_address",
    "receipt_show_phone",
    "receipt_show_trn",
    "receipt_show_cashier",
    "receipt_header_extra",
    "receipt_footer_extra",
    "receipt_divider",
];

fn rule(key: &str) -> Option<Rule> {
    Some(match key {
        "receipt_printer_name" => Rule::Text(200),
        "receipt_printer_mode" => Rule::Choice(&["raw", "raster"]),
        "receipt_paper_width_mm" => Rule::Int(30, 120),
        "receipt_columns" => Rule::OptInt(16, 80),
        "receipt_left_margin" => Rule::Int(0, 10),
        "receipt_feed_lines" => Rule::OptInt(0, 20),
        "receipt_form_feed" | "receipt_printer_escpos" | "receipt_printer_has_cutter" | "cash_drawer_kick_on_cash_sale" => Rule::Bool,
        "receipt_show_address" | "receipt_show_phone" | "receipt_show_trn" | "receipt_show_cashier" => Rule::Bool,
        "receipt_font" => Rule::Choice(&["a", "b"]),
        "receipt_raster_font_pt" => Rule::OptInt(5, 14),
        "receipt_heading_size" => Rule::Choice(&HEADING_SIZES),
        "receipt_total_size" => Rule::Choice(&TOTAL_SIZES),
        "cash_drawer_kick_when" => Rule::Choice(&["before", "after"]),
        "receipt_copies" => Rule::Int(1, 5),
        "receipt_header_extra" | "receipt_footer_extra" => Rule::Lines(4, 60),
        "receipt_divider" => Rule::Choice(&DIVIDER_CHOICES),
        _ => return None,
    })
}

/// The built-in default of a setting ("" when it has none).
pub fn default_for(key: &str) -> &'static str {
    HARDWARE_DEFAULTS.iter().chain(SHARED_DEFAULTS.iter()).find(|(k, _)| *k == key).map_or("", |(_, v)| *v)
}

/// Checks one setting. `Ok(normalised value)`, or `Err(message)`: the same words as Python.
pub fn validate_value(key: &str, value: &str) -> Result<String, String> {
    let Some(rule) = rule(key) else { return Err("unknown setting".to_string()) };
    let v = value;
    match rule {
        Rule::Int(lo, hi) | Rule::OptInt(lo, hi) => {
            if matches!(rule, Rule::OptInt(..)) && v.trim().is_empty() {
                return Ok(String::new());
            }
            let n = v
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
                .ok_or_else(|| format!("'{v}' is not a number"))?;
            if !(lo..=hi).contains(&n) {
                return Err(format!("{n} is outside the allowed range {lo}–{hi}"));
            }
            Ok(n.to_string())
        }
        Rule::Bool => match v.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok("1".into()),
            "0" | "false" | "no" | "off" | "" => Ok("0".into()),
            _ => Err(format!("'{v}' is not on/off")),
        },
        Rule::Choice(choices) => {
            if choices.contains(&v) {
                Ok(v.to_string())
            } else {
                Err(format!("'{v}' is not one of {}", choices.join(", ")))
            }
        }
        Rule::Text(max) => {
            let t = v.trim();
            if t.chars().count() > max {
                return Err(format!("longer than {max} characters"));
            }
            Ok(t.to_string())
        }
        Rule::Lines(max_lines, max_chars) => {
            let mut rows: Vec<String> = v.replace('\r', "").split('\n').map(|r| r.trim_end().to_string()).collect();
            while rows.last().is_some_and(String::is_empty) {
                rows.pop();
            }
            if rows.len() > max_lines {
                return Err(format!("more than {max_lines} lines"));
            }
            if rows.iter().any(|r| r.chars().count() > max_chars) {
                return Err(format!("a line is longer than {max_chars} characters"));
            }
            Ok(rows.join("\n"))
        }
    }
}

/// The settings as a dict: a missing key means its default.
pub type Values = BTreeMap<String, String>;

fn get<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map_or_else(|| default_for(key), String::as_str)
}

// ───────────────────────────── the loaded layout ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Physical columns on the paper.
    pub columns: u32,
    /// Blank columns on the left.
    pub margin: u32,
    /// None = legacy (keep the formatter's 2 blank lines).
    pub feed_lines: Option<u32>,
    pub form_feed: bool,
    pub divider: String,
    /// Raw mode with ESC/POS formatting (the only mode where sizes apply).
    pub escpos: bool,
    /// Effective ESC/POS font ("b" only when `escpos` is on).
    pub font: String,
    pub heading_size: String,
    pub total_size: String,
    /// Raster mode: a fixed point size, None = fit the columns.
    pub raster_pt: Option<u32>,
    pub show_address: bool,
    pub show_phone: bool,
    pub show_trn: bool,
    pub show_cashier: bool,
    pub header_extra: Vec<String>,
    pub footer_extra: Vec<String>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            columns: 40,
            margin: 0,
            feed_lines: None,
            form_feed: true,
            divider: "-".into(),
            escpos: false,
            font: "a".into(),
            heading_size: "normal".into(),
            total_size: "normal".into(),
            raster_pt: None,
            show_address: true,
            show_phone: true,
            show_trn: true,
            show_cashier: true,
            header_extra: Vec::new(),
            footer_extra: Vec::new(),
        }
    }
}

impl Layout {
    /// Columns available to the receipt text (paper columns minus margin).
    pub fn width(&self) -> u32 {
        self.columns.saturating_sub(self.margin).max(16)
    }
}

/// Physical columns: the measured override if there is one, otherwise worked out from the paper
/// width (Font B fits about 4/3 as many characters as Font A).
pub fn columns_from_settings(width_mm: &str, override_cols: &str, font: &str) -> u32 {
    if let Ok(v) = validate_value("receipt_columns", override_cols) {
        if !v.is_empty() {
            return v.parse().unwrap_or(FALLBACK_COLUMNS);
        }
    }
    let base = if width_mm.trim().is_empty() { FALLBACK_COLUMNS } else { columns_for_width_mm_str(width_mm) };
    if font == "b" { base * FONT_B_RATIO.0 / FONT_B_RATIO.1 } else { base }
}

/// A Layout from a settings dict (saved settings, or unsaved ones from the designer's controls).
pub fn layout_from_values(values: &Values) -> Layout {
    let g = |k: &str| get(values, k);
    // sizes only exist in raw mode with ESC/POS formatting; elsewhere the printer uses its own font,
    // so Font B must not change the column count
    let escpos = g("receipt_printer_mode").trim() == "raw" && g("receipt_printer_escpos").trim() == "1";
    let font = if escpos && g("receipt_font").trim() == "b" { "b" } else { "a" };
    let columns = columns_from_settings(g("receipt_paper_width_mm"), g("receipt_columns"), font);
    let margin_set = validate_value("receipt_left_margin", g("receipt_left_margin")).ok().filter(|m| !m.is_empty()).and_then(|m| m.parse::<u32>().ok()).unwrap_or(0);
    let margin = margin_set.min(columns.saturating_sub(16));
    let feed = validate_value("receipt_feed_lines", g("receipt_feed_lines")).ok().filter(|f| !f.is_empty()).and_then(|f| f.parse::<u32>().ok());
    let pt = validate_value("receipt_raster_font_pt", g("receipt_raster_font_pt")).ok().filter(|p| !p.is_empty()).and_then(|p| p.parse::<u32>().ok());
    let (heading, total, div) = (g("receipt_heading_size"), g("receipt_total_size"), g("receipt_divider"));
    let extra = |text: &str| if text.trim().is_empty() { Vec::new() } else { text.split('\n').map(str::to_string).collect() };
    Layout {
        columns,
        escpos,
        font: font.into(),
        heading_size: if HEADING_SIZES.contains(&heading) { heading } else { "normal" }.into(),
        total_size: if TOTAL_SIZES.contains(&total) { total } else { "normal" }.into(),
        raster_pt: pt,
        margin,
        feed_lines: feed,
        form_feed: g("receipt_form_feed").trim() != "0",
        divider: if DIVIDER_CHOICES.contains(&div) { div } else { "-" }.into(),
        show_address: g("receipt_show_address") != "0",
        show_phone: g("receipt_show_phone") != "0",
        show_trn: g("receipt_show_trn") != "0",
        show_cashier: g("receipt_show_cashier") != "0",
        // empty text = NO extra lines (not one blank line)
        header_extra: extra(g("receipt_header_extra")),
        footer_extra: extra(g("receipt_footer_extra")),
    }
}

// ───────────────────────────── text folding ─────────────────────────────

/// Which character set the print mode can actually print.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldTarget {
    /// Plain-text raw.
    Ascii,
    /// ESC/POS raw (code page 437).
    Cp437,
}

/// None for raster (the OS draws any character the font has).
pub fn fold_target_from_values(values: &Values) -> Option<FoldTarget> {
    if get(values, "receipt_printer_mode").trim() == "raster" {
        return None;
    }
    // Python reads this with a "0" default here (not the setting's own default of "1")
    let escpos = values.get("receipt_printer_escpos").map_or("0", String::as_str);
    Some(if escpos.trim() == "1" { FoldTarget::Cp437 } else { FoldTarget::Ascii })
}

const FOLD: [(char, &str); 25] = [
    ('\u{2014}', "-"),
    ('\u{2013}', "-"),
    ('\u{2212}', "-"),
    ('\u{2010}', "-"),
    ('\u{2011}', "-"),
    ('\u{00d7}', "x"),
    ('\u{2715}', "x"),
    ('\u{2018}', "'"),
    ('\u{2019}', "'"),
    ('\u{201c}', "\""),
    ('\u{201d}', "\""),
    ('\u{2026}', "..."),
    ('\u{2264}', "<="),
    ('\u{2265}', ">="),
    ('\u{2022}', "*"),
    ('\u{00b7}', "."),
    ('\u{20ac}', "EUR"),
    ('\u{00a3}', "GBP"),
    ('\u{00a0}', " "),
    ('\u{2192}', "->"),
    ('\u{2713}', "v"),
    ('\u{2714}', "v"),
    ('\u{26a0}', "!"),
    ('\u{00ae}', "(R)"),
    ('\u{2122}', "(TM)"),
];

fn fold_char(ch: char, target: FoldTarget, out: &mut String) {
    if (ch as u32) < 128 {
        out.push(ch);
        return;
    }
    if target == FoldTarget::Cp437 && crate::escpos::cp437_byte(ch).is_some() {
        out.push(ch); // the printer can print this one natively
        return;
    }
    if let Some((_, to)) = FOLD.iter().find(|(c, _)| *c == ch) {
        out.push_str(to);
        return;
    }
    let base: String = ch.to_string().nfkd().filter(|c| canonical_combining_class(*c) == 0).collect();
    if !base.is_empty() && base.chars().all(|c| (c as u32) < 128) {
        out.push_str(&base);
    } else {
        out.push('?');
    }
}

/// `target`: Ascii (plain-text raw), Cp437 (ESC/POS raw), None (leave alone).
pub fn fold_text(text: &str, target: Option<FoldTarget>) -> String {
    let Some(target) = target else { return text.to_string() };
    if text.is_ascii() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        fold_char(ch, target, &mut out);
    }
    out
}

// ───────────────────────────── the finish pass ─────────────────────────────

/// Lets one print ignore the saved feed / margin / folding (the calibration sheets, the preview).
#[derive(Debug, Clone, Copy, Default)]
pub struct FinishOverrides {
    /// `Some(None)` = "no feed setting" (leave the lines as they are).
    pub feed: Option<Option<i64>>,
    pub margin: Option<Option<i64>>,
}

/// Applies the layout to a finished receipt: character folding, divider style, left margin and the
/// number of blank lines fed after it. `fold` is what the CURRENT print mode can print.
pub fn finalize_lines(lines: &[Line], layout: &Layout, over: FinishOverrides, fold: Option<FoldTarget>) -> Vec<Line> {
    let feed: Option<i64> = match over.feed {
        Some(v) => v,
        None => layout.feed_lines.map(i64::from),
    };
    let margin: i64 = match over.margin {
        Some(v) => v.unwrap_or(0),
        None => i64::from(layout.margin),
    };
    let pad = " ".repeat(margin.max(0) as usize);
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    for l in lines {
        let mut text = fold_text(&l.text, fold);
        if l.kind == LineKind::Div && !text.is_empty() && text.chars().all(|c| c == '-') && layout.divider != "-" {
            text = layout.divider.repeat(text.chars().count());
        }
        if !pad.is_empty() && !text.trim().is_empty() {
            text = format!("{pad}{text}");
        }
        out.push(Line { text, kind: l.kind.clone() });
    }
    if let Some(feed) = feed {
        // an explicit feed setting: drop the trailing blank lines, then add exactly this many
        while out.last().is_some_and(|l| l.text.trim().is_empty()) {
            out.pop();
        }
        for _ in 0..feed.max(0) {
            out.push(Line { text: String::new(), kind: LineKind::Normal });
        }
    }
    out
}

// ───────────────────────────── setup code ─────────────────────────────

/// Python's `json.dumps` of a string with `ensure_ascii` (everything outside space..~ is escaped).
fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(ch),
            _ => {
                let mut units = [0u16; 2];
                for u in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// A short fingerprint of the layout and printer settings (not the queue name), so two PCs can be
/// compared at a glance: `185F-E11E`.
pub fn setup_code(values: &Values) -> String {
    let mut keys: Vec<&str> = SPEC_KEYS.iter().copied().filter(|k| *k != "receipt_printer_name").collect();
    keys.sort_unstable();
    let body: Vec<String> = keys.iter().map(|k| format!("{}: {}", json_string(k), json_string(&validate_value(k, get(values, k)).unwrap_or_default()))).collect();
    let canon = format!("{{{}}}", body.join(", "));
    let digest: String = Sha256::digest(canon.as_bytes()).iter().map(|b| format!("{b:02X}")).collect();
    format!("{}-{}", &digest[..4], &digest[4..8])
}
