//! Adding and editing one product: what the form collects, how a price follows from the cost and
//! the product group's markup, what is checked before saving, and what the user should be warned
//! about first. No UI or database in here.
//!
//! Standalone products, members of an alias or variant group, and case items can all be edited.

use thiserror::Error;

use crate::quantity::SoldBy;
use crate::{case_pricing::CaseSetting, discount::DiscountSetting, product::Membership, repo::StorageError};

/// Highest cost the form accepts, in cents (the Python form allows up to 999,999.00).
pub const MAX_COST_CENTS: i64 = 99_999_900;

/// A product group such as "MEATS" with its markup (`0.35` = 35 %). Stored in the database as
/// `groups.profit_margin`, but it is a markup on cost: price = cost x (1 + markup).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub id: i64,
    pub name: String,
    pub markup: f64,
}

/// Which kind of shared-price group.
/// Alias: different products that always cost the same (7UP, PEPSI, MTN DEW at $45) and share
/// cost, price and discounts. Variant: flavours or scents of one product, which also share stock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    Alias,
    Variant,
}

impl GroupKind {
    /// "alias" / "variant", for messages.
    pub fn label(self) -> &'static str {
        match self {
            GroupKind::Alias => "alias",
            GroupKind::Variant => "variant",
        }
    }
}

/// An alias or variant group, as listed in the picker. Cost and price 0 means a new group that
/// has no price yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceGroup {
    pub id: i64,
    pub name: String,
    pub cost_cents: i64,
    pub price_cents: i64,
}

/// A product as stored. `cost_cents` / `price_cents` are the EFFECTIVE values (a member of an
/// alias or variant group shows the group's numbers), which is what the form displays.
#[derive(Debug, Clone, PartialEq)]
pub struct ProductDetail {
    pub id: i64,
    pub barcode: String,
    pub name: String,
    /// The markup group (MEATS, GENERAL...), not an alias/variant group.
    pub group_id: Option<i64>,
    pub alias_group_id: Option<i64>,
    pub variant_group_id: Option<i64>,
    pub cost_cents: i64,
    pub price_cents: i64,
    pub gct: bool,
    /// The product's own discount settings (a group's own, if it has any, take precedence at sale time).
    pub discounts: DiscountSetting,
    /// `Some` for a case / pack item.
    pub case: Option<CaseSetting>,
    pub sold_by: SoldBy,
    pub membership: Membership,
}

/// What the form collects (before `normalized`).
#[derive(Debug, Clone, PartialEq)]
pub struct ProductDraft {
    pub sold_by: SoldBy,
    pub barcode: String,
    pub name: String,
    pub cost_cents: i64,
    pub group_id: Option<i64>,
    pub alias_group_id: Option<i64>,
    pub variant_group_id: Option<i64>,
    pub gct: bool,
    pub discounts: DiscountSetting,
    pub case: Option<CaseSetting>,
}

/// A draft after validation, with the price worked out. This is what gets stored.
#[derive(Debug, Clone, PartialEq)]
pub struct ProductWrite {
    pub sold_by: SoldBy,
    pub barcode: String,
    pub name: String,
    pub cost_cents: i64,
    pub price_cents: i64,
    pub group_id: Option<i64>,
    pub alias_group_id: Option<i64>,
    pub variant_group_id: Option<i64>,
    pub gct: bool,
    pub discounts: DiscountSetting,
    /// For a case item, `cost_cents` / `price_cents` are what the form showed; the database
    /// derives the real numbers from the single product at save time (`price_case`).
    pub case: Option<CaseSetting>,
}

/// Something the user should confirm before an edit is saved. Typed here so every front end
/// asks the same question; the window only decides how to show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductWarning {
    /// Shelf labels, price tags and scanners still carry the old barcode.
    BarcodeChange { old: String, new: String },
}

impl ProductWarning {
    pub fn message(&self) -> String {
        match self {
            ProductWarning::BarcodeChange { old, new } => format!(
                "Change the barcode from {old} to {new}?\n\nLabels, price tags and scanners that still use \
                 the old barcode will no longer find this product."
            ),
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProductError {
    /// A message to show next to the form as it is.
    #[error("{0}")]
    Invalid(String),
    #[error("Another product already uses barcode {0}.")]
    DuplicateBarcode(String),
    #[error("That product no longer exists.")]
    NotFound,
    #[error("{0}")]
    Storage(#[from] StorageError),
}

fn invalid<T>(msg: &str) -> Result<T, ProductError> {
    Err(ProductError::Invalid(msg.to_string()))
}

/// `price = cost x (1 + markup)`, rounded to the cent. No markup, or no cost, leaves the cost as
/// the price (like the Python form).
pub fn price_from_markup(cost_cents: i64, markup: f64) -> i64 {
    if cost_cents <= 0 || !markup.is_finite() || markup <= 0.0 {
        return cost_cents;
    }
    (cost_cents as f64 * (1.0 + markup)).round() as i64
}

/// The price the product form shows and saves. With no cost there is nothing to work from, so the
/// product keeps the price it had (`kept_cents`, 0 for a new one), as in the Python form.
pub fn form_price(cost_cents: i64, markup: f64, kept_cents: i64) -> i64 {
    if cost_cents <= 0 {
        return kept_cents;
    }
    price_from_markup(cost_cents, markup)
}

/// The warning under a new barcode box, or None when the barcode is free. `owner` is the product
/// that has it now, `own_id` the product being edited, `other_box` a second new barcode on the form.
pub fn barcode_warning(code: &str, own_id: Option<i64>, owner: Option<(i64, String)>, other_box: &str) -> Option<String> {
    let code = crate::packaging::clean_code(code);
    if code.is_empty() {
        return None;
    }
    match owner {
        Some((id, name)) if Some(id) != own_id => Some(format!("\u{26a0} Barcode already used by {name}")),
        _ => (code == crate::packaging::clean_code(other_box)).then(|| "\u{26a0} Same barcode as this product's own".to_string()),
    }
}

/// Text typed in the Cost box -> cents, without going through floating point.
/// Accepts `12`, `12.5`, `12.50`, `.5`, `1,200.00`, `$3.99`; at most two decimals.
pub fn parse_cost(text: &str) -> Result<i64, ProductError> {
    let t: String = text.trim().trim_start_matches('$').chars().filter(|c| *c != ',').collect();
    if t.is_empty() {
        return Ok(0); // an empty cost is 0.00, like the Python form
    }
    let (whole, frac) = match t.split_once('.') {
        Some((w, f)) => (w, f),
        None => (t.as_str(), ""),
    };
    let digits_only = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if !digits_only(whole) || !digits_only(frac) || (whole.is_empty() && frac.is_empty()) {
        return invalid("Enter a valid cost.");
    }
    if frac.len() > 2 {
        return invalid("Cost can have at most 2 decimal places.");
    }
    let whole_cents: i64 = if whole.is_empty() { 0 } else { whole.parse::<i64>().map_err(|_| ProductError::Invalid("Enter a valid cost.".into()))? };
    let frac_cents: i64 = format!("{frac:0<2}").parse().unwrap_or(0);
    let cents = whole_cents.checked_mul(100).and_then(|c| c.checked_add(frac_cents));
    match cents {
        Some(c) if c <= MAX_COST_CENTS => Ok(c),
        _ => invalid("Cost can be at most 999,999.00."),
    }
}

impl ProductDraft {
    /// Trims and upper-cases barcode and name (the database stores them that way).
    pub fn normalized(&self) -> ProductDraft {
        ProductDraft {
            barcode: self.barcode.trim().to_uppercase(),
            name: self.name.trim().to_uppercase(),
            ..self.clone()
        }
    }

    /// Checks the draft and works out the price from the group's markup (`None` = no group).
    pub fn into_write(&self, markup: Option<f64>) -> Result<ProductWrite, ProductError> {
        let d = self.normalized();
        if d.barcode.is_empty() || d.name.is_empty() {
            return invalid("Barcode and Name are required.");
        }
        if d.cost_cents < 0 || d.cost_cents > MAX_COST_CENTS {
            return invalid("Enter a valid cost.");
        }
        if d.alias_group_id.is_some() && d.variant_group_id.is_some() {
            return invalid("A product can be in an alias group or a variant group, not both.");
        }
        d.discounts.validate().map_err(ProductError::Invalid)?;
        if let Some(case) = &d.case {
            case.validate().map_err(ProductError::Invalid)?;
            if d.alias_group_id.is_some() || d.variant_group_id.is_some() {
                return invalid("A case item can't also be in an alias group or a variant group.");
            }
        }
        Ok(ProductWrite {
            sold_by: self.sold_by,
            price_cents: price_from_markup(d.cost_cents, markup.unwrap_or(0.0)),
            barcode: d.barcode,
            name: d.name,
            cost_cents: d.cost_cents,
            group_id: d.group_id,
            alias_group_id: d.alias_group_id,
            variant_group_id: d.variant_group_id,
            gct: d.gct,
            discounts: d.discounts,
            case: d.case,
        })
    }
}

/// What to confirm before saving `draft` over `original`.
pub fn warnings_for_edit(original: &ProductDetail, draft: &ProductDraft) -> Vec<ProductWarning> {
    let new = draft.barcode.trim().to_uppercase();
    if !new.is_empty() && new != original.barcode.trim().to_uppercase() {
        vec![ProductWarning::BarcodeChange { old: original.barcode.clone(), new }]
    } else {
        Vec::new()
    }
}

/// "= $1.00 x (1 + 25%) = $1.25", or "" when there is no markup to explain.
pub fn price_hint(cost_cents: i64, markup: f64, symbol: &str) -> String {
    if cost_cents <= 0 || !markup.is_finite() || markup <= 0.0 {
        return String::new();
    }
    use crate::money::format_money;
    format!(
        "= {} \u{d7} (1 + {:.0}%) = {}",
        format_money(cost_cents, symbol),
        markup * 100.0,
        format_money(price_from_markup(cost_cents, markup), symbol)
    )
}

/// A cost and price that was pushed up to the product's alias or variant group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSync {
    pub group_name: String,
    pub cost_cents: i64,
    pub price_cents: i64,
}

/// How far a saved edit reached beyond the product itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// The group's cost and price were set from this product (so every member follows).
    pub group_sync: Option<GroupSync>,
    /// Names of the case products whose cost and price were recalculated.
    pub repriced_cases: Vec<String>,
    /// The name of the single that was repriced because this case is its master.
    pub repriced_single: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(barcode: &str, name: &str, cost: i64) -> ProductDraft {
        ProductDraft { sold_by: Default::default(), barcode: barcode.into(), name: name.into(), cost_cents: cost, group_id: None, alias_group_id: None, variant_group_id: None, gct: true, discounts: Default::default(), case: None }
    }

    #[test]
    fn markup_price() {
        assert_eq!(price_from_markup(10_000, 0.25), 12_500);
        assert_eq!(price_from_markup(10_000, 0.35), 13_500);
        assert_eq!(price_from_markup(333, 0.25), 416); // 416.25 -> 416
        assert_eq!(price_from_markup(10_000, 0.0), 10_000);
        assert_eq!(price_from_markup(0, 0.25), 0);
        assert_eq!(price_from_markup(10_000, f64::NAN), 10_000);
    }

    #[test]
    fn cost_text() {
        for (text, cents) in [("", 0), ("12", 1200), ("12.5", 1250), ("12.50", 1250), (".5", 50), ("1,200.00", 120_000), ("$3.99", 399), (" 7 ", 700), ("999999.00", 99_999_900)] {
            assert_eq!(parse_cost(text).unwrap(), cents, "{text:?}");
        }
        for bad in ["abc", "1.2.3", "-5", "12.345", "1e3", ".", "1000000", "999999.01"] {
            assert!(parse_cost(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn write_is_normalised_and_priced() {
        let w = ProductDraft { group_id: Some(3), ..draft(" 12ab ", " coke 330ml ", 10_000) }.into_write(Some(0.35)).unwrap();
        assert_eq!((w.barcode.as_str(), w.name.as_str(), w.cost_cents, w.price_cents, w.group_id), ("12AB", "COKE 330ML", 10_000, 13_500, Some(3)));
        assert_eq!(draft("1", "x", 500).into_write(None).unwrap().price_cents, 500);
    }

    #[test]
    fn alias_and_variant_are_exclusive() {
        let both = ProductDraft { alias_group_id: Some(1), variant_group_id: Some(2), ..draft("1", "X", 0) };
        assert_eq!(both.into_write(None).unwrap_err().to_string(), "A product can be in an alias group or a variant group, not both.");
        let alias = ProductDraft { alias_group_id: Some(1), ..draft("1", "X", 0) }.into_write(None).unwrap();
        assert_eq!((alias.alias_group_id, alias.variant_group_id), (Some(1), None));
    }

    #[test]
    fn a_case_is_validated_and_cannot_also_be_in_an_alias_or_variant_group() {
        use crate::case_pricing::{CaseLink, PriceMode};
        let case = |units| Some(CaseSetting::new(Some(CaseLink::Product(1)), units, PriceMode::Markup));
        let ok = ProductDraft { case: case(12.0), ..draft("1", "X", 100) }.into_write(None).unwrap();
        assert_eq!(ok.case.map(|c| c.units), Some(12.0));
        let bad_units = ProductDraft { case: case(0.0), ..draft("1", "X", 100) }.into_write(None).unwrap_err();
        assert!(bad_units.to_string().contains("Units per case"));
        let both = ProductDraft { case: case(12.0), alias_group_id: Some(1), ..draft("1", "X", 100) }.into_write(None).unwrap_err();
        assert_eq!(both.to_string(), "A case item can't also be in an alias group or a variant group.");
    }

    #[test]
    fn required_fields() {
        let e = |d: ProductDraft| d.into_write(None).unwrap_err().to_string();
        assert_eq!(e(draft("", "X", 0)), "Barcode and Name are required.");
        assert_eq!(e(draft("1", "  ", 0)), "Barcode and Name are required.");
        assert_eq!(e(draft("1", "X", -1)), "Enter a valid cost.");
    }

    #[test]
    fn barcode_change_warns_only_when_it_really_changes() {
        let original = ProductDetail {
            sold_by: Default::default(),
            id: 1, barcode: "ABC123".into(), name: "X".into(), group_id: None, alias_group_id: None,
            variant_group_id: None, cost_cents: 0, price_cents: 0, gct: true, discounts: Default::default(), case: None, membership: Membership::Standalone,
        };
        assert!(warnings_for_edit(&original, &draft(" abc123 ", "X", 0)).is_empty(), "case and spaces only");
        let w = warnings_for_edit(&original, &draft("zzz", "X", 0));
        assert_eq!(w, vec![ProductWarning::BarcodeChange { old: "ABC123".into(), new: "ZZZ".into() }]);
        assert!(w[0].message().contains("ABC123") && w[0].message().contains("ZZZ"));
    }

    #[test]
    fn hint() {
        assert_eq!(price_hint(10_000, 0.25, "$"), "= $100.00 \u{d7} (1 + 25%) = $125.00");
        assert_eq!(price_hint(10_000, 0.0, "$"), "");
        assert_eq!(price_hint(0, 0.25, "$"), "");
    }
}
