//! Setup > Business, Tax & Currency, Checkout & Appearance, Cash Drawer and Permissions: the
//! settings forms of the manager's Setup area. Same keys, defaults, limits and wording as the
//! Python `ui/manager/manager_window.py` and `core/db_config.py`. Pure rules; the pages and the
//! database are elsewhere.

use crate::{
    repo::{ConfigRepository, StorageError},
    shift::CountBy,
    setup::{clean_lines, rate_to_setting, validate_terminal_id},
};

// ───────────────────────────── Business ─────────────────────────────

/// Longest name / address / second line, in characters.
pub const BUSINESS_TEXT_MAX: usize = 300;

/// Multi-line text on one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the Business page shows and saves. The name and address may have several lines (one typed
/// line = one printed line); the second line is a single line.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BusinessDetails {
    pub name: String,
    pub subtitle: String,
    pub address: String,
    pub phone: String,
    pub email: String,
    pub tax_id: String,
    pub receipt_footer: String,
}

impl BusinessDetails {
    /// "Business name is too long (the limit is 300 characters)." and so on.
    pub fn check(&self) -> Result<(), String> {
        for (label, text) in [("Business name", &self.name), ("Second line", &self.subtitle), ("Address", &self.address)] {
            if clean_lines(text).chars().count() > BUSINESS_TEXT_MAX {
                return Err(format!("{label} is too long (the limit is {BUSINESS_TEXT_MAX} characters)."));
            }
        }
        Ok(())
    }

    /// As stored and printed: upper case, except the email. A blank field is stored blank.
    pub fn normalized(&self) -> Self {
        Self {
            name: clean_lines(&self.name).to_uppercase(),
            subtitle: one_line(&self.subtitle).to_uppercase(),
            address: clean_lines(&self.address).to_uppercase(),
            phone: self.phone.trim().to_uppercase(),
            email: self.email.trim().to_string(),
            tax_id: self.tax_id.trim().to_uppercase(),
            receipt_footer: self.receipt_footer.trim().to_uppercase(),
        }
    }
}

// ───────────────────────────── Tax & Currency ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct TaxCurrency {
    /// The GCT rate in percent: 0 to 100, two decimals.
    pub gct_pct: f64,
    pub currency: String,
    pub terminal_id: String,
}

impl TaxCurrency {
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        let rate = config.get_float("gct_rate", 0.165)?;
        Ok(Self {
            gct_pct: (rate * 10_000.0).round() / 100.0,
            currency: config.get("currency_symbol")?.unwrap_or_else(|| "$".into()),
            terminal_id: config.get("terminal_id")?.unwrap_or_else(|| "01".into()),
        })
    }

    /// What was typed in the three boxes. The currency symbol falls back to `$`; the terminal ID is
    /// upper-cased and must be letters and numbers.
    pub fn parse(gct_text: &str, currency_text: &str, terminal_text: &str) -> Result<Self, String> {
        let t = gct_text.trim().trim_end_matches('%').trim().replace(',', ".");
        let pct: f64 = t.parse().ok().filter(|v: &f64| v.is_finite()).ok_or_else(|| "Enter the GCT rate as a number from 0 to 100.".to_string())?;
        if !(0.0..=100.0).contains(&pct) {
            return Err("Enter the GCT rate as a number from 0 to 100.".to_string());
        }
        let currency = currency_text.trim();
        if currency.chars().count() > 5 {
            return Err("The currency symbol can be at most 5 characters.".to_string());
        }
        let terminal_id = terminal_text.trim().to_uppercase();
        validate_terminal_id(&terminal_id).map_err(|e| e.to_string())?;
        Ok(Self { gct_pct: (pct * 100.0).round() / 100.0, currency: if currency.is_empty() { "$".into() } else { currency.to_string() }, terminal_id })
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        vec![
            ("gct_rate".into(), rate_to_setting(self.gct_pct)),
            ("currency_symbol".into(), self.currency.clone()),
            ("terminal_id".into(), self.terminal_id.clone()),
        ]
    }

    /// Changing the terminal ID renumbers receipts from the next sale on, so the page asks first.
    pub fn terminal_change_question(&self) -> String {
        let id = &self.terminal_id;
        format!(
            "Receipts from the next sale on will be numbered {id}-0001, {id}-0002 …\nReceipts already saved keep their old numbers.\n\nEvery terminal must have its own ID. Change it?"
        )
    }

    pub fn terminal_changed(&self, stored: &str) -> bool {
        self.terminal_id != stored.trim().to_uppercase()
    }
}

// ───────────────────────────── Checkout & Appearance ─────────────────────────────

pub const THEMES: [(&str, &str); 4] = [("amber", "Amber (default)"), ("blue", "Blue"), ("green", "Green"), ("high_contrast", "High contrast")];
pub const DEFAULT_QUICK_AMOUNTS: [f64; 6] = [2.0, 5.0, 10.0, 20.0, 50.0, 100.0];

#[derive(Debug, Clone, PartialEq)]
pub struct CheckoutAppearance {
    /// One of the keys in `THEMES`.
    pub theme: String,
    pub quick_amounts: Vec<f64>,
}

/// `5` / `2.5`, the way Python's `{:g}` writes them.
pub fn fmt_amount(a: f64) -> String {
    format!("{a}")
}

/// "5, 10, 20, 50" -> amounts. Commas or semicolons separate them.
pub fn parse_quick_amounts(text: &str) -> Result<Vec<f64>, String> {
    let parts: Vec<&str> = text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err("Enter at least one quick-cash amount, e.g. 5, 10, 20, 50.".to_string());
    }
    let mut out = Vec::new();
    for p in parts {
        let v: f64 = p.parse().ok().filter(|v: &f64| v.is_finite()).ok_or_else(|| "Quick-cash amounts must be numbers separated by commas.".to_string())?;
        out.push(v);
    }
    if out.iter().any(|a| *a <= 0.0) {
        return Err("Quick-cash amounts must be greater than zero.".to_string());
    }
    Ok(out)
}

impl CheckoutAppearance {
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        let theme = config.get("theme")?.filter(|t| THEMES.iter().any(|(k, _)| k == t)).unwrap_or_else(|| "amber".into());
        let raw = config.get("checkout_quick_amounts")?.unwrap_or_else(|| "2,5,10,20,50,100".into());
        // a stored list that is not numbers falls back to the defaults, like Python
        let quick_amounts = raw.split(',').map(str::trim).filter(|p| !p.is_empty()).map(|p| p.parse::<f64>().ok().filter(|v| v.is_finite())).collect::<Option<Vec<_>>>().unwrap_or_else(|| DEFAULT_QUICK_AMOUNTS.to_vec());
        Ok(Self { theme, quick_amounts })
    }

    pub fn amounts_text(&self) -> String {
        self.quick_amounts.iter().map(|a| fmt_amount(*a)).collect::<Vec<_>>().join(", ")
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        vec![("theme".into(), self.theme.clone()), ("checkout_quick_amounts".into(), self.quick_amounts.iter().map(|a| fmt_amount(*a)).collect::<Vec<_>>().join(","))]
    }
}

// ───────────────────────────── Cash Drawer ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CashDrawer {
    /// Who counts the drawer when a shift ends.
    pub count_by: CountBy,
    /// The cash every session starts with, 0 to 1,000,000, two decimals. 0 = no float.
    pub float: f64,
}

impl CashDrawer {
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        // before "counted by" existed, a float only applied with tracking on
        let off = config.get("cash_drawer_count_by")?.is_none() && config.get("cash_drawer_enabled")?.as_deref() == Some("0");
        let float = if off { 0.0 } else { config.get_float("cash_drawer_float", 0.0)? };
        Ok(Self { count_by: CountBy::load(config)?, float: (float.clamp(0.0, 1_000_000.0) * 100.0).round() / 100.0 })
    }

    pub fn parse_float(text: &str) -> Result<f64, String> {
        let t = text.trim().replace(',', "");
        if t.is_empty() {
            return Ok(0.0);
        }
        let v: f64 = t.parse().ok().filter(|v: &f64| v.is_finite()).ok_or_else(|| "Enter the standard float as an amount, like 50.00.".to_string())?;
        if !(0.0..=1_000_000.0).contains(&v) {
            return Err("The standard float must be between 0 and 1,000,000.".to_string());
        }
        Ok((v * 100.0).round() / 100.0)
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        vec![("cash_drawer_count_by".into(), self.count_by.key().into()), ("cash_drawer_float".into(), format!("{:.2}", self.float))]
    }
}

// ───────────────────────────── Permissions ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CashierPermissions {
    pub require_remove_auth: bool,
    pub session_gate: bool,
    pub allow_cart_qty_edit: bool,
    /// Supervisors may refund from the office / safe; managers always may.
    pub supervisor_office_refunds: bool,
    pub print_receipt_default: bool,
    pub cashier_can_skip_receipt: bool,
}

impl CashierPermissions {
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        Ok(Self {
            require_remove_auth: config.get_bool("require_remove_auth", false)?,
            session_gate: config.get_bool("session_gate", false)?,
            allow_cart_qty_edit: config.get_bool("allow_cart_qty_edit", false)?,
            supervisor_office_refunds: config.get_bool("supervisor_office_refunds", false)?,
            print_receipt_default: config.get_bool("checkout_print_receipt_default", true)?,
            cashier_can_skip_receipt: config.get_bool("cashier_can_skip_receipt", true)?,
        })
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        let flag = |b: bool| if b { "1" } else { "0" }.to_string();
        vec![
            ("require_remove_auth".into(), flag(self.require_remove_auth)),
            ("session_gate".into(), flag(self.session_gate)),
            ("allow_cart_qty_edit".into(), flag(self.allow_cart_qty_edit)),
            ("supervisor_office_refunds".into(), flag(self.supervisor_office_refunds)),
            ("checkout_print_receipt_default".into(), flag(self.print_receipt_default)),
            ("cashier_can_skip_receipt".into(), flag(self.cashier_can_skip_receipt)),
        ]
    }
}

/// Writes one page's settings in one transaction.
pub fn save_pairs(config: &(impl ConfigRepository + ?Sized), pairs: &[(String, String)]) -> Result<(), StorageError> {
    config.set_many(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn business_text_is_cleaned_upper_cased_and_may_be_blank() {
        let b = BusinessDetails {
            name: "  john's \n\n supermarket  ".into(),
            subtitle: "portmore   branch\nmain".into(),
            address: "12 main street\r\nportmore\n".into(),
            phone: " 876-555-0100 ".into(),
            email: " Me@Shop.com ".into(),
            tax_id: " abc123 ".into(),
            receipt_footer: " thanks! ".into(),
        };
        let n = b.normalized();
        assert_eq!(n.name, "JOHN'S\nSUPERMARKET");
        assert_eq!(n.subtitle, "PORTMORE BRANCH MAIN");
        assert_eq!(n.address, "12 MAIN STREET\nPORTMORE");
        assert_eq!((n.phone.as_str(), n.email.as_str(), n.tax_id.as_str(), n.receipt_footer.as_str()), ("876-555-0100", "Me@Shop.com", "ABC123", "THANKS!"));
        // a field cleared on the page is saved cleared
        assert_eq!(BusinessDetails::default().normalized(), BusinessDetails::default());
    }

    #[test]
    fn long_business_text_is_refused_with_the_field_named() {
        let long = "A".repeat(301);
        for (b, label) in [
            (BusinessDetails { name: long.clone(), ..Default::default() }, "Business name"),
            (BusinessDetails { subtitle: long.clone(), ..Default::default() }, "Second line"),
            (BusinessDetails { address: long.clone(), ..Default::default() }, "Address"),
        ] {
            assert_eq!(b.check().unwrap_err(), format!("{label} is too long (the limit is 300 characters)."));
        }
        assert!(BusinessDetails { name: "A".repeat(300), ..Default::default() }.check().is_ok());
        // blank lines and padding do not count
        assert!(BusinessDetails { address: format!("{}\n\n   \n", "A".repeat(300)), ..Default::default() }.check().is_ok());
    }

    #[test]
    fn tax_and_currency_are_checked_and_written_like_python() {
        let t = TaxCurrency::parse("16.5", " J$ ", " t01 ").unwrap();
        assert_eq!(t, TaxCurrency { gct_pct: 16.5, currency: "J$".into(), terminal_id: "T01".into() });
        assert_eq!(t.pairs(), [("gct_rate".to_string(), "0.165".to_string()), ("currency_symbol".into(), "J$".into()), ("terminal_id".into(), "T01".into())]);
        assert_eq!(TaxCurrency::parse("7 %", "", "MAIN-1").unwrap().pairs()[..2], [("gct_rate".to_string(), "0.07".to_string()), ("currency_symbol".into(), "$".into())]);
        assert_eq!(TaxCurrency::parse("0", "$", "01").unwrap().pairs()[0].1, "0");
        assert_eq!(TaxCurrency::parse("12,5", "$", "01").unwrap().gct_pct, 12.5);
        for bad in ["", "abc", "-1", "100.5", "inf"] {
            assert_eq!(TaxCurrency::parse(bad, "$", "01").unwrap_err(), "Enter the GCT rate as a number from 0 to 100.", "{bad:?}");
        }
        assert_eq!(TaxCurrency::parse("5", "ABCDEF", "01").unwrap_err(), "The currency symbol can be at most 5 characters.");
        assert_eq!(TaxCurrency::parse("5", "$", "").unwrap_err(), "Terminal ID is required.");
        assert_eq!(TaxCurrency::parse("5", "$", "T 1").unwrap_err(), "Terminal ID must contain only letters and numbers.");
        assert!(TaxCurrency::parse("5", "$", "ABCDEFGHIJK").is_err());
        assert!(t.terminal_changed("01") && !t.terminal_changed(" t01 "));
        assert!(t.terminal_change_question().starts_with("Receipts from the next sale on will be numbered T01-0001, T01-0002"));
    }

    #[test]
    fn quick_cash_amounts_parse_and_print_the_way_people_write_them() {
        assert_eq!(parse_quick_amounts("5, 10; 20 ,50").unwrap(), [5.0, 10.0, 20.0, 50.0]);
        assert_eq!(parse_quick_amounts("2.5").unwrap(), [2.5]);
        assert_eq!(parse_quick_amounts("").unwrap_err(), "Enter at least one quick-cash amount, e.g. 5, 10, 20, 50.");
        assert_eq!(parse_quick_amounts(" , ;").unwrap_err(), "Enter at least one quick-cash amount, e.g. 5, 10, 20, 50.");
        assert_eq!(parse_quick_amounts("5, x").unwrap_err(), "Quick-cash amounts must be numbers separated by commas.");
        assert_eq!(parse_quick_amounts("5, 0").unwrap_err(), "Quick-cash amounts must be greater than zero.");
        assert_eq!(parse_quick_amounts("-5").unwrap_err(), "Quick-cash amounts must be greater than zero.");
        let c = CheckoutAppearance { theme: "blue".into(), quick_amounts: vec![5.0, 2.5, 100.0] };
        assert_eq!(c.amounts_text(), "5, 2.5, 100");
        assert_eq!(c.pairs(), [("theme".to_string(), "blue".to_string()), ("checkout_quick_amounts".into(), "5,2.5,100".into())]);
    }

    #[test]
    fn the_cash_drawer_float_is_an_amount_up_to_a_million() {
        assert_eq!(CashDrawer::parse_float("50"), Ok(50.0));
        assert_eq!(CashDrawer::parse_float(" 1,250.505 "), Ok(1250.51));
        assert_eq!(CashDrawer::parse_float(""), Ok(0.0));
        assert!(CashDrawer::parse_float("abc").is_err());
        assert!(CashDrawer::parse_float("-1").is_err());
        assert!(CashDrawer::parse_float("1000000.01").is_err());
        let d = CashDrawer { count_by: CountBy::Cashier, float: 75.5 };
        assert_eq!(d.pairs(), [("cash_drawer_count_by".to_string(), "cashier".to_string()), ("cash_drawer_float".into(), "75.50".into())]);
    }

    #[test]
    fn permissions_are_flags_written_as_one_and_zero() {
        let p = CashierPermissions { require_remove_auth: true, print_receipt_default: true, ..Default::default() };
        let written: Vec<(String, String)> = p.pairs();
        let value = |key: &str| written.iter().find(|p| p.0 == key).map(|p| p.1.as_str());
        assert_eq!(written.len(), 6);
        assert_eq!(value("require_remove_auth"), Some("1"));
        assert_eq!(value("checkout_print_receipt_default"), Some("1"));
        assert_eq!(value("cashier_can_skip_receipt"), Some("0"));
    }
}
