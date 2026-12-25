//! Stock: how much is left, adjusting it, and what to warn about. Pure rules and the storage
//! interface; no UI and no database driver.
//!
//! Stock lives on the product, except for products in a variant group (flavours, scents): they
//! share one pool of stock kept on the group, so selling or adjusting any member moves the pool.

use crate::{
    catalog::{ListPage, ListQuery},
    product_edit::ProductError,
    quantity::{clean_qty, fmt_qty, parse_decimal_qty},
    repo::StorageError,
};

/// Largest quantity one adjustment may move (like the Python spin box).
pub const MAX_ADJUST: u32 = 99_999;
/// "Low" means this many or fewer, unless the shop sets `low_stock_threshold`.
pub const DEFAULT_LOW_STOCK: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockLevel {
    Ok,
    Low,
    Out,
}

impl StockLevel {
    pub fn of(stock: f64, threshold: i64) -> Self {
        if stock <= 0.0 {
            StockLevel::Out
        } else if stock <= threshold as f64 {
            StockLevel::Low
        } else {
            StockLevel::Ok
        }
    }

    /// 0 = fine, 1 = low, 2 = out; what the window colours by.
    pub fn code(self) -> i32 {
        match self {
            StockLevel::Ok => 0,
            StockLevel::Low => 1,
            StockLevel::Out => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockFilter {
    All,
    /// 1 up to the low-stock threshold.
    Low,
    /// Nothing left.
    Out,
}

/// Why stock was changed; kept with each adjustment.
pub const REASONS: [&str; 5] = ["Restock", "Damaged / Lost", "Correction", "Return", "Other"];

/// Text typed in the quantity box -> more than 0 up to 99,999, to three decimals, so a weighed
/// product can be restocked by 2.5 (like the Python quantity box).
pub fn parse_qty(text: &str) -> Result<f64, String> {
    let n = clean_qty(parse_decimal_qty(text).ok_or_else(|| "Enter the quantity as a number, like 12 or 2.5.".to_string())?);
    if n <= 0.0 || n > f64::from(MAX_ADJUST) {
        return Err(format!("The quantity must be more than 0 and at most {MAX_ADJUST}."));
    }
    Ok(n)
}

/// Stock as the lists show it (as the Python Stock tab does, plus the unit of a weighed product):
/// `Out` at 0, `-3 Over` when it has been oversold, `4 \u{26a0}` when low, a plain number
/// otherwise. `unit` is "lb", "kg", or "" for items sold by the piece.
pub fn stock_text(stock: f64, threshold: i64, unit: &str) -> String {
    let stock = clean_qty(stock);
    let amount = with_unit(stock, unit);
    match StockLevel::of(stock, threshold) {
        StockLevel::Out if stock < 0.0 => format!("{amount} Over"),
        StockLevel::Out => "Out".to_string(),
        StockLevel::Low => format!("{amount} \u{26a0}"),
        StockLevel::Ok => amount,
    }
}

/// Stock in a sentence or a field: `12`, `2.5 lb`, or `-3 (oversold)`.
pub fn stock_words(stock: f64, unit: &str) -> String {
    let amount = with_unit(stock, unit);
    if stock < 0.0 { format!("{amount} (oversold)") } else { amount }
}

fn with_unit(stock: f64, unit: &str) -> String {
    if unit.is_empty() { fmt_qty(stock) } else { format!("{} {unit}", fmt_qty(stock)) }
}

/// A product in the stock list. `stock` is the effective stock: a variant-group member shows the
/// group's shared stock.
#[derive(Debug, Clone, PartialEq)]
pub struct StockRow {
    pub id: i64,
    pub name: String,
    /// Markup group name ("" = none).
    pub group: String,
    pub stock: f64,
    /// "lb" or "kg" for a weighed product, "" otherwise.
    pub unit: String,
    /// The variant group whose stock this product shares.
    pub shared_with: Option<String>,
    /// Sizes of the cases drawing on this stock, smallest first.
    pub sizes: Vec<f64>,
    /// Set when this product is itself a case; `stock` is then the stock of what is inside.
    pub case: Option<CaseOf>,
}

/// What a case holds: units per case, and whose stock it draws on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaseOf {
    pub size: f64,
    pub inside: Option<Inside>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inside {
    Product(i64),
    Pool(i64),
}

/// `3 cases + 10` for 82 in cases of 24 (`3 cases of 24 + 10` with `show_size`); "" when there is
/// nothing to break down.
pub fn case_breakdown(stock: f64, size: f64, unit: &str, show_size: bool) -> String {
    if stock <= 0.0 || size <= 0.0 {
        return String::new();
    }
    let cases = whole_cases(stock, size);
    if cases == 0.0 {
        return String::new();
    }
    let rest = clean_qty(stock - cases * size);
    let mut text = cases_word(cases);
    if show_size {
        text += &format!(" of {}", fmt_qty(size));
    }
    if rest != 0.0 {
        text += &format!(" + {}", with_unit(rest, unit));
    }
    text
}

/// Full cases that can be made from this much stock (below 0 when oversold).
pub fn whole_cases(stock: f64, size: f64) -> f64 {
    if size <= 0.0 { 0.0 } else { (stock / size * 1e6).round().div_euclid(1e6) }
}

/// `1 case`, `3 cases`.
pub fn cases_word(cases: f64) -> String {
    format!("{} case{}", fmt_qty(cases), if cases == 1.0 { "" } else { "s" })
}

/// `1 unit`, `72 units`, `37 lb`.
pub fn amount_text(qty: f64, unit: &str) -> String {
    if unit.is_empty() {
        format!("{} unit{}", fmt_qty(qty), if qty == 1.0 { "" } else { "s" })
    } else {
        with_unit(qty, unit)
    }
}

/// `3 cases × 24`, as the history records it.
pub fn cases_text(cases: f64, size: f64, unit: &str) -> String {
    format!("{} \u{d7} {}", cases_word(cases), with_unit(size, unit))
}

/// The number of cases typed: whole, at least 1.
pub fn parse_cases(text: &str) -> Result<f64, String> {
    parse_qty(text).ok().filter(|n| n.fract() == 0.0).ok_or_else(|| "Enter the number of cases as a whole number, like 3.".to_string())
}

/// A variant group and its shared stock.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolRow {
    pub id: i64,
    pub name: String,
    pub stock: f64,
    /// "lb" or "kg" for a weighed group, "" otherwise.
    pub unit: String,
    pub sizes: Vec<f64>,
}

/// What the alert bar above the lists is built from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StockSummary {
    pub out: u64,
    pub low: u64,
    /// A few of the products that are out or low, emptiest first.
    pub examples: Vec<String>,
    pub pools_low: u64,
    pub pool_examples: Vec<String>,
}

impl StockSummary {
    /// "3 products out of stock, 12 low (5 or fewer). Variant groups low: A, B."; `None` when all is well.
    pub fn alert_text(&self, threshold: i64) -> Option<String> {
        if self.out == 0 && self.low == 0 && self.pools_low == 0 {
            return None;
        }
        let mut parts = Vec::new();
        let n = |c: u64, one: &str, many: &str| format!("{c} {}", if c == 1 { one } else { many });
        if self.out > 0 {
            parts.push(format!("{} out of stock", n(self.out, "product", "products")));
        }
        if self.low > 0 {
            parts.push(format!("{} low ({threshold} or fewer)", self.low));
        }
        let mut text = parts.join(", ");
        if !self.examples.is_empty() {
            let more = (self.out + self.low).saturating_sub(self.examples.len() as u64);
            text.push_str(&format!(": {}", self.examples.join(", ")));
            if more > 0 {
                text.push_str(&format!(" and {more} more"));
            }
        }
        if self.pools_low > 0 {
            let sep = if text.is_empty() { "" } else { ". " };
            text.push_str(&format!("{sep}Variant groups low: {}", self.pool_examples.join(", ")));
            let more = self.pools_low.saturating_sub(self.pool_examples.len() as u64);
            if more > 0 {
                text.push_str(&format!(" and {more} more"));
            }
        }
        Some(text)
    }
}

/// What an adjustment did. Stock may go below zero (oversold), like the Python app, so sales,
/// refunds and deliveries balance: `applied` is always what was asked, and it is what the
/// history records.
#[derive(Debug, Clone, PartialEq)]
pub struct StockChange {
    pub before: f64,
    pub after: f64,
    pub applied: f64,
    /// The variant group, when the product shares its stock.
    pub shared_with: Option<String>,
}

impl StockChange {
    /// One line for the dialog, e.g. "Added 12. Stock is now 40." or
    /// "Removed 10. Stock is now -7 (oversold by 7)."
    pub fn message(&self) -> String {
        if self.applied == 0.0 {
            return "Nothing changed.".into();
        }
        let shared = self.shared_with.as_ref().map(|g| format!(" (shared with {g})")).unwrap_or_default();
        let verb = if self.applied > 0.0 { "Added" } else { "Removed" };
        let over = if self.after < 0.0 { format!(" (oversold by {})", fmt_qty(-self.after)) } else { String::new() };
        format!("{verb} {}. Stock is now {}{over}{shared}.", fmt_qty(self.applied.abs()), fmt_qty(self.after))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    pub change: f64,
    pub reason: String,
    /// The user id that made the change, if known.
    pub by: Option<i64>,
    /// `YYYY-MM-DD HH:MM:SS`, local time.
    pub at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct History {
    pub title: String,
    pub rows: Vec<HistoryRow>,
}

pub trait StockRepository: Send + Sync {
    fn stock_summary(&self, threshold: i64) -> Result<StockSummary, StorageError>;
    /// Products (not cases) for the filter, one page at a time; `search` matches name and barcode,
    /// and the names of a product's alias and variant groups.
    fn stock_list(&self, filter: StockFilter, threshold: i64, q: &ListQuery) -> Result<ListPage<StockRow>, StorageError>;
    /// Variant groups with their shared stock, by name.
    fn pool_list(&self, q: &ListQuery) -> Result<ListPage<PoolRow>, StorageError>;
    fn stock_of(&self, product_id: i64) -> Result<Option<StockRow>, StorageError>;
    fn pool_of(&self, group_id: i64) -> Result<Option<PoolRow>, StorageError>;
    /// Adds (`delta` > 0) or removes (`delta` < 0) stock of a product, or of its variant group's pool
    /// when it is a member. Stock may go below 0 (oversold); the history records the change.
    /// How many stock changes this user made (so a user with stock history is never deleted).
    fn stock_changes_by(&self, user_id: i64) -> Result<u64, StorageError>;
    fn adjust_product(&self, product_id: i64, delta: f64, reason: &str, user_id: Option<i64>) -> Result<StockChange, ProductError>;
    fn adjust_pool(&self, group_id: i64, delta: f64, reason: &str, user_id: Option<i64>) -> Result<StockChange, ProductError>;
    /// Newest first. For a variant-group member this is the group's history.
    fn product_history(&self, product_id: i64, limit: u32) -> Result<History, StorageError>;
    fn pool_history(&self, group_id: i64, limit: u32) -> Result<History, StorageError>;
}

impl<T: StockRepository + ?Sized> StockRepository for std::sync::Arc<T> {
    fn stock_summary(&self, t: i64) -> Result<StockSummary, StorageError> {
        (**self).stock_summary(t)
    }
    fn stock_list(&self, f: StockFilter, t: i64, q: &ListQuery) -> Result<ListPage<StockRow>, StorageError> {
        (**self).stock_list(f, t, q)
    }
    fn pool_list(&self, q: &ListQuery) -> Result<ListPage<PoolRow>, StorageError> {
        (**self).pool_list(q)
    }
    fn stock_of(&self, id: i64) -> Result<Option<StockRow>, StorageError> {
        (**self).stock_of(id)
    }
    fn pool_of(&self, id: i64) -> Result<Option<PoolRow>, StorageError> {
        (**self).pool_of(id)
    }
    fn stock_changes_by(&self, user_id: i64) -> Result<u64, StorageError> {
        (**self).stock_changes_by(user_id)
    }
    fn adjust_product(&self, id: i64, d: f64, r: &str, u: Option<i64>) -> Result<StockChange, ProductError> {
        (**self).adjust_product(id, d, r, u)
    }
    fn adjust_pool(&self, id: i64, d: f64, r: &str, u: Option<i64>) -> Result<StockChange, ProductError> {
        (**self).adjust_pool(id, d, r, u)
    }
    fn product_history(&self, id: i64, l: u32) -> Result<History, StorageError> {
        (**self).product_history(id, l)
    }
    fn pool_history(&self, id: i64, l: u32) -> Result<History, StorageError> {
        (**self).pool_history(id, l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(StockLevel::of(0.0, 5), StockLevel::Out);
        assert_eq!(StockLevel::of(-3.0, 5), StockLevel::Out);
        assert_eq!(StockLevel::of(1.0, 5), StockLevel::Low);
        assert_eq!(StockLevel::of(5.0, 5), StockLevel::Low);
        assert_eq!(StockLevel::of(6.0, 5), StockLevel::Ok);
        assert_eq!([StockLevel::Ok.code(), StockLevel::Low.code(), StockLevel::Out.code()], [0, 1, 2]);
    }

    #[test]
    fn quantity_text() {
        assert_eq!(parse_qty(" 12 "), Ok(12.0));
        assert_eq!(parse_qty("99999"), Ok(99_999.0));
        assert_eq!((parse_qty("2.5"), parse_qty(" .5 "), parse_qty("1,5")), (Ok(2.5), Ok(0.5), Ok(1.5)));
        for bad in ["", "0", "0.0001", "-4", "1.2.3", "abc", "100000"] {
            assert!(parse_qty(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn change_messages() {
        let c = |before, after, applied| StockChange { before, after, applied, shared_with: None };
        assert_eq!(c(28.0, 40.0, 12.0).message(), "Added 12. Stock is now 40.");
        assert_eq!(c(40.0, 30.0, -10.0).message(), "Removed 10. Stock is now 30.");
        assert_eq!(c(3.0, 0.0, -3.0).message(), "Removed 3. Stock is now 0.");
        assert_eq!(c(3.0, -7.0, -10.0).message(), "Removed 10. Stock is now -7 (oversold by 7).");
        assert_eq!(c(0.0, 0.0, 0.0).message(), "Nothing changed.");
        assert_eq!(c(1.0, 3.5, 2.5).message(), "Added 2.5. Stock is now 3.5.");
        assert_eq!(c(0.7, 0.0, -0.7).message(), "Removed 0.7. Stock is now 0.");
        assert_eq!(c(1.0, -0.5, -1.5).message(), "Removed 1.5. Stock is now -0.5 (oversold by 0.5).");
        let shared = StockChange { before: 10.0, after: 22.0, applied: 12.0, shared_with: Some("CHIPS".into()) };
        assert_eq!(shared.message(), "Added 12. Stock is now 22 (shared with CHIPS).");
    }

    #[test]
    fn stock_as_the_lists_show_it() {
        assert_eq!(stock_text(40.0, 5, ""), "40");
        assert_eq!(stock_text(6.0, 5, ""), "6");
        assert_eq!(stock_text(5.0, 5, ""), "5 \u{26a0}");
        assert_eq!(stock_text(1.0, 5, ""), "1 \u{26a0}");
        assert_eq!(stock_text(0.0, 5, ""), "Out");
        assert_eq!(stock_text(-3.0, 5, ""), "-3 Over");
        // decimals read the way people write them, and a fraction is still "low" (never "Out")
        assert_eq!(stock_text(3.5, 5, ""), "3.5 \u{26a0}");
        assert_eq!(stock_text(0.5, 5, ""), "0.5 \u{26a0}");
        assert_eq!(stock_text(7.25, 5, ""), "7.25");
        assert_eq!(stock_text(-0.5, 5, ""), "-0.5 Over");
        assert_eq!(stock_text(2.5, 5, "lb"), "2.5 lb \u{26a0}");
        assert_eq!(stock_text(18.5, 5, "kg"), "18.5 kg");
        assert_eq!(stock_text(-1.0, 5, "lb"), "-1 lb Over");
        assert_eq!(stock_text(0.0, 5, "lb"), "Out");
        assert_eq!(stock_text(0.1 + 0.2 + 5.7, 5, ""), "6", "float noise never shows");
        assert_eq!(stock_words(-0.5, ""), "-0.5 (oversold)");
        assert_eq!((stock_words(12.0, "").as_str(), stock_words(0.0, "").as_str(), stock_words(-3.0, "").as_str()), ("12", "0", "-3 (oversold)"));
    }

    #[test]
    fn alert_text() {
        assert_eq!(StockSummary::default().alert_text(5), None);
        let s = StockSummary { out: 3, low: 12, examples: vec!["A".into(), "B".into(), "C".into(), "D".into()], pools_low: 0, pool_examples: vec![] };
        assert_eq!(s.alert_text(5).unwrap(), "3 products out of stock, 12 low (5 or fewer): A, B, C, D and 11 more");
        let one = StockSummary { out: 1, low: 0, examples: vec!["MILK".into()], pools_low: 2, pool_examples: vec!["CHIPS".into(), "SODA".into()] };
        assert_eq!(one.alert_text(5).unwrap(), "1 product out of stock: MILK. Variant groups low: CHIPS, SODA");
        let pools_only = StockSummary { pools_low: 3, pool_examples: vec!["X".into(), "Y".into()], ..Default::default() };
        assert_eq!(pools_only.alert_text(5).unwrap(), "Variant groups low: X, Y and 1 more");
    }

    #[test]
    fn stock_breaks_down_into_cases() {
        assert_eq!(case_breakdown(82.0, 24.0, "", false), "3 cases + 10");
        assert_eq!(case_breakdown(24.0, 24.0, "", true), "1 case of 24");
        assert_eq!(case_breakdown(37.5, 12.0, "lb", false), "3 cases + 1.5 lb");
        assert_eq!((case_breakdown(5.0, 24.0, "", false), case_breakdown(-30.0, 24.0, "", false)), (String::new(), String::new()));
        assert_eq!((whole_cases(0.3, 0.1), whole_cases(-1.0, 24.0)), (3.0, -1.0));
        assert_eq!(cases_text(3.0, 24.0, ""), "3 cases \u{d7} 24");
        assert!(parse_cases("2.5").is_err() && parse_cases("0").is_err() && parse_cases("2") == Ok(2.0));
    }

}
