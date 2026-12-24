//! Export / import of the receipt and printer setup, so a layout tuned on one PC can be reproduced
//! on another. A port of Python's `utils/receipt_setup_io.py`: the same JSON file, readable both ways.
//!
//! Only the settings in `SPEC_KEYS` ever go in or out (never passwords or database settings). The
//! printer name and business details are off by default. Import checks everything first and shows
//! what would change; it applies all of it or nothing.

use serde_json::{json, Map, Value};

use crate::{
    print_layout::{default_for, layout_from_values, setup_code, validate_value, Values, SHARED_DEFAULTS, SPEC_KEYS},
    receipt_settings::PAGE_KEYS,
    setup_settings::BusinessDetails,
};

const FORMAT: &str = "pos-receipt-setup";
const VERSION: i64 = 1;

const BUSINESS_KEYS: [(&str, &str); 6] = [
    ("name", "Business name"),
    ("address", "Address"),
    ("phone", "Phone"),
    ("tax_id", "TRN"),
    ("receipt_footer", "Footer message"),
    ("subtitle", "Second line"),
];

fn field<'a>(b: &'a mut BusinessDetails, key: &str) -> &'a mut String {
    match key {
        "name" => &mut b.name,
        "address" => &mut b.address,
        "phone" => &mut b.phone,
        "tax_id" => &mut b.tax_id,
        "receipt_footer" => &mut b.receipt_footer,
        _ => &mut b.subtitle,
    }
}

fn label(key: &str) -> &str {
    let other = [
        ("receipt_printer_name", "Printer name"),
        ("receipt_raster_font_pt", "Graphics font size"),
        ("cash_drawer_kick_on_cash_sale", "Open drawer on cash sale"),
        ("cash_drawer_kick_when", "Open drawer"),
        ("receipt_copies", "Copies"),
    ];
    PAGE_KEYS.iter().chain(other.iter()).find(|(k, _)| *k == key).map_or(key, |(_, l)| l)
}

fn clean(values: &Values, key: &str) -> String {
    let value = values.get(key).map_or_else(|| default_for(key), String::as_str);
    validate_value(key, value).unwrap_or_else(|_| default_for(key).to_string())
}

/// The file's text. The receipt content settings are always included.
pub fn export_setup(values: &Values, include_hardware: bool, include_printer_name: bool, business: Option<&BusinessDetails>) -> String {
    let mut settings = Map::new();
    for key in SPEC_KEYS {
        let shared = SHARED_DEFAULTS.iter().any(|(k, _)| *k == key);
        if shared || (include_hardware && (key != "receipt_printer_name" || include_printer_name)) {
            settings.insert(key.to_string(), Value::String(clean(values, key)));
        }
    }
    let mut doc = json!({ "format": FORMAT, "version": VERSION, "setup_code": setup_code(values), "settings": settings });
    if let Some(business) = business {
        let mut b = business.clone();
        doc["business"] = Value::Object(BUSINESS_KEYS.iter().map(|(k, _)| (k.to_string(), Value::String(field(&mut b, k).clone()))).collect());
    }
    format!("{doc:#}")
}

/// What a file would change.
#[derive(Debug, Default, PartialEq)]
pub struct ImportPlan {
    /// Settings to write.
    pub settings: Vec<(String, String)>,
    /// The business record after the import; None when nothing about it changes.
    pub business: Option<BusinessDetails>,
    /// One line per change, "Columns:  38  →  42".
    pub changes: Vec<String>,
    /// Settings in the file that this version does not use.
    pub skipped: Vec<String>,
}

fn change(label: &str, old: &str, new: &str) -> String {
    let show = |v: &str| if v.is_empty() { "(none)".to_string() } else { v.replace('\n', " / ") };
    format!("{label}:  {}  →  {}", show(old), show(new))
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "1" } else { "0" }.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

/// Reads and checks a file against what is set now. Err lists every problem; nothing is applied then.
pub fn plan_import(text: &str, current: &Values, business: &BusinessDetails) -> Result<ImportPlan, Vec<String>> {
    let one = |m: &str| vec![m.to_string()];
    let doc: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| vec![format!("This is not a valid setup file ({e}).")])?;
    if doc.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(one("This file is not a receipt setup export."));
    }
    let version = doc.get("version").cloned().unwrap_or(Value::Null);
    if !version.as_i64().is_some_and(|v| (1..=VERSION).contains(&v)) {
        return Err(vec![format!("Unsupported setup version {version} (this program reads version {VERSION}).")]);
    }
    let Some(settings) = doc.get("settings").and_then(Value::as_object) else { return Err(one("The file has no settings section.")) };

    let mut plan = ImportPlan::default();
    let mut errors = Vec::new();
    for (key, raw) in settings {
        if !SPEC_KEYS.contains(&key.as_str()) {
            plan.skipped.push(key.clone());
            continue;
        }
        let checked = text_of(raw).ok_or_else(|| "not a value".to_string()).and_then(|v| validate_value(key, &v));
        match checked {
            // a saved "raster" would only be read as text here
            Ok(new) if key == "receipt_printer_mode" && new == "raster" => plan.skipped.push("graphics print mode".into()),
            Ok(new) => {
                let old = clean(current, key);
                if new != old {
                    plan.changes.push(change(label(key), &old, &new));
                    plan.settings.push((key.clone(), new));
                }
            }
            Err(e) => errors.push(format!("{}: {e}", label(key))),
        }
    }

    // the margin must leave room for text
    let mut merged = current.clone();
    merged.extend(plan.settings.iter().cloned());
    if clean(&merged, "receipt_left_margin").parse::<i64>().unwrap_or(0) > i64::from(layout_from_values(&merged).columns) - 16 {
        errors.push("Left margin: leaves fewer than 16 columns for text".to_string());
    }

    if let Some(biz) = doc.get("business").filter(|b| !b.is_null()) {
        match biz.as_object() {
            None => errors.push("business: must be a set of fields".to_string()),
            Some(biz) => {
                let mut old = business.clone();
                let mut new = business.clone();
                for (key, name) in BUSINESS_KEYS {
                    let Some(value) = biz.get(key) else { continue };
                    let Some(value) = value.as_str().filter(|v| v.chars().count() <= 300) else {
                        errors.push(format!("{name}: must be text up to 300 characters"));
                        continue;
                    };
                    // a blank in the file never wipes this store's own details
                    if value.trim().is_empty() || value.trim().to_uppercase() == field(&mut old, key).trim().to_uppercase() {
                        continue;
                    }
                    *field(&mut new, key) = value.to_string();
                    let new_text = field(&mut new.normalized(), key).clone();
                    plan.changes.push(change(name, field(&mut old, key), &new_text));
                }
                if new != old {
                    plan.business = Some(new.normalized());
                }
            }
        }
    }

    if errors.is_empty() {
        Ok(plan)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by the Python app's `export_setup`.
    const PYTHON: &str = include_str!("../tests/python_receipt_setup.json");

    #[test]
    fn a_python_export_imports() {
        let plan = plan_import(PYTHON, &Values::new(), &BusinessDetails::default()).unwrap();
        assert!(plan.settings.contains(&("receipt_columns".into(), "42".into())), "{plan:?}");
        assert!(plan.settings.contains(&("receipt_printer_name".into(), "TM-U220".into())));
        assert!(plan.settings.contains(&("receipt_footer_extra".into(), "Come again\nsoon".into())));
        assert_eq!(plan.business.as_ref().unwrap().name, "MY STORE");
        assert!(plan.skipped.is_empty() && plan.changes.iter().any(|c| c == "Columns:  38  →  42"), "{:?}", plan.changes);

        // applied, the setup code matches the one in the file
        let mut now = Values::new();
        now.extend(plan.settings);
        assert!(PYTHON.contains(&format!("\"setup_code\": \"{}\"", setup_code(&now))));
        assert!(plan_import(PYTHON, &now, plan.business.as_ref().unwrap()).unwrap().changes.is_empty());
    }

    #[test]
    fn printer_settings_name_and_business_are_optional() {
        let v: Values = [("receipt_printer_name".to_string(), "EPSON".to_string())].into();
        let text = export_setup(&v, true, false, None);
        assert!(!text.contains("EPSON") && !text.contains("business") && text.contains("receipt_columns"));
        let text = export_setup(&v, false, true, None);
        assert!(!text.contains("receipt_columns") && text.contains("receipt_show_trn"));
    }

    #[test]
    fn a_bad_file_changes_nothing_and_says_why() {
        let no = |t: &str| plan_import(t, &Values::new(), &BusinessDetails::default()).unwrap_err();
        assert!(no("hello")[0].starts_with("This is not a valid setup file"));
        assert!(no("{}")[0].contains("not a receipt setup export"));
        assert!(no(r#"{"format":"pos-receipt-setup","version":2,"settings":{}}"#)[0].contains("Unsupported"));
        let e = no(r#"{"format":"pos-receipt-setup","version":1,"settings":{"receipt_columns":"500","receipt_copies":9}}"#);
        assert_eq!(e.len(), 2, "{e:?}");
        let plan = plan_import(r#"{"format":"pos-receipt-setup","version":1,"settings":{"db_password":"x","receipt_printer_mode":"raster"}}"#, &Values::new(), &BusinessDetails::default()).unwrap();
        assert!(plan.settings.is_empty());
        assert_eq!(plan.skipped.len(), 2);
    }
}
