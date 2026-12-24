//! Cases and singles saved as a pair, in one go: the operations the product dialog can ask for
//! besides a plain add or edit, and what comes back. The rules are the ones in docs/packaging.md
//! of the Python app (`save_product`'s `packaging` argument); both apps share one products.db.

use crate::{
    quantity::case_size_ok,
    case_pricing::{CaseSetting, PriceMode, SingleMode, MAX_PACK_DISCOUNT, MAX_UNITS, MIN_PACK_DISCOUNT},
    product_edit::{GroupKind, ProductError, UpdateOutcome},
};

/// A barcode or name as stored: trimmed and upper-cased.
pub fn clean_code(s: &str) -> String {
    s.trim().to_uppercase()
}

/// This product is, or becomes, a case the shop enters itself, and a new single is cut from it.
/// An existing product's stock moves into the single (cases x units).
#[derive(Debug, Clone, PartialEq)]
pub struct NewSingle {
    pub units: f64,
    pub barcode: String,
    pub name: String,
    pub mode: SingleMode,
    /// The typed price, used when `mode` is `Manual`.
    pub price_cents: i64,
}

/// This product is a single; a new case of it is created.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCase {
    pub units: f64,
    pub barcode: String,
    pub name: String,
    pub mode: PriceMode,
    /// The typed price, used when `mode` is `Manual`.
    pub price_cents: i64,
}

/// A case of a whole variant group (a mixed case): its cost and price come from the group and
/// selling it takes units off the group's shared stock. The product being saved stays as it is.
#[derive(Debug, Clone, PartialEq)]
pub struct NewGroupCase {
    pub variant_group_id: i64,
    pub case: NewCase,
}

/// A single cut from a case joins an alias or variant group (chosen in the product itself): the
/// GROUP takes over as master and the case is priced from it by `mode`.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinGroup {
    pub mode: PriceMode,
    pub price_cents: i64,
}

impl JoinGroup {
    /// The part of `Packaging::validate` that applies to a join.
    pub fn mode_ok(&self) -> Result<(), ProductError> {
        case_mode_ok(self.mode, self.price_cents)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packaging {
    AddSingle(NewSingle),
    AddCase(NewCase),
    AddGroupCase(NewGroupCase),
    JoinGroup(JoinGroup),
    /// This product, a case, stops being linked; both products stay as ordinary products.
    Unlink,
    /// Editing a case that already has its single. When the single's price is typed
    /// (`Manual`), `single_price_cents` is its new price; the cost follows the case.
    PairEdit { single_price_cents: Option<i64> },
}

fn units_ok(units: f64) -> Result<(), ProductError> {
    if case_size_ok(units, MAX_UNITS) {
        Ok(())
    } else {
        Err(ProductError::Invalid(format!("Units per case must be between 1 and {MAX_UNITS}.")))
    }
}

fn case_mode_ok(mode: PriceMode, typed_cents: i64) -> Result<(), ProductError> {
    match mode {
        PriceMode::PackDiscount { percent } if !percent.is_finite() || !(MIN_PACK_DISCOUNT..=MAX_PACK_DISCOUNT).contains(&percent) => Err(
            ProductError::Invalid(format!("The pack discount must be between {MIN_PACK_DISCOUNT} and {MAX_PACK_DISCOUNT} %.")),
        ),
        PriceMode::Manual if typed_cents <= 0 => Err(ProductError::Invalid("Enter the case's price.".into())),
        _ => Ok(()),
    }
}

impl NewCase {
    fn validate(&self) -> Result<(), ProductError> {
        units_ok(self.units)?;
        case_mode_ok(self.mode, self.price_cents)?;
        if clean_code(&self.barcode).is_empty() || clean_code(&self.name).is_empty() {
            return Err(ProductError::Invalid("Enter the case's barcode and name.".into()));
        }
        Ok(())
    }
}

impl Packaging {
    /// Everything that can be checked without the database. Refused before anything is saved.
    pub fn validate(&self) -> Result<(), ProductError> {
        match self {
            Packaging::AddSingle(s) => {
                units_ok(s.units)?;
                s.mode.validate().map_err(ProductError::Invalid)?;
                if clean_code(&s.barcode).is_empty() || clean_code(&s.name).is_empty() {
                    return Err(ProductError::Invalid("Enter the single's barcode and name.".into()));
                }
                if s.mode == SingleMode::Manual && s.price_cents <= 0 {
                    return Err(ProductError::Invalid("Enter the single's price.".into()));
                }
                Ok(())
            }
            Packaging::AddCase(c) => c.validate(),
            Packaging::AddGroupCase(g) => g.case.validate(),
            Packaging::JoinGroup(j) => case_mode_ok(j.mode, j.price_cents),
            Packaging::PairEdit { single_price_cents: Some(c) } if *c <= 0 => Err(ProductError::Invalid("Enter the single's price.".into())),
            Packaging::PairEdit { .. } | Packaging::Unlink => Ok(()),
        }
    }
}

/// What a save did, for the confirmation message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackagingOutcome {
    pub id: i64,
    /// The new single or case a packaging operation created.
    pub created_id: Option<i64>,
    pub update: UpdateOutcome,
    /// Units of stock that moved (into a new single, or into a variant group).
    pub moved_stock: f64,
}

/// What "the group takes over" would change, shown before it is done.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinPreview {
    pub single: String,
    pub group: String,
    pub group_kind: GroupKind,
    pub case_name: String,
    pub units: f64,
    pub old_cost_cents: i64,
    pub old_price_cents: i64,
    pub new_cost_cents: i64,
    pub new_price_cents: i64,
    pub moved_stock: f64,
    pub group_stock_before: f64,
    pub group_stock_after: f64,
}

/// How a product sits in a case/single pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackRole {
    /// Not part of a pair.
    None,
    /// A case priced from its single.
    CaseOfSingle,
    /// A case its single follows.
    CaseMaster,
    CaseOfVariantGroup,
    /// A single whose cases are priced from it.
    SingleMaster,
    /// A single cut from a case.
    SingleFollower,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackProduct {
    pub id: i64,
    pub name: String,
    pub barcode: String,
    pub cost_cents: i64,
    pub price_cents: i64,
    pub stock: f64,
    /// Set for a case.
    pub case: Option<CaseSetting>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackInfo {
    pub role: PackRole,
    /// For a case: the single it is made of.
    pub single: Option<PackProduct>,
    /// For a single that follows a case: that case.
    pub case: Option<PackProduct>,
    /// For a single that is the master: the cases priced from it.
    pub cases: Vec<PackProduct>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single(units: f64, barcode: &str, name: &str, mode: SingleMode, price: i64) -> Packaging {
        Packaging::AddSingle(NewSingle { units, barcode: barcode.into(), name: name.into(), mode, price_cents: price })
    }
    fn msg(p: Packaging) -> String {
        match p.validate() {
            Err(ProductError::Invalid(m)) => m,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn bad_input_is_refused_with_the_python_messages() {
        let follow = SingleMode::Follow { premium_pct: 20.0 };
        assert!(single(24.0, "S1", "COLA", follow, 0).validate().is_ok());
        assert_eq!(msg(single(24.0, "S1", " ", follow, 0)), "Enter the single's barcode and name.");
        assert_eq!(msg(single(0.0, "S1", "COLA", follow, 0)), "Units per case must be between 1 and 9999.");
        assert_eq!(msg(single(10_000.0, "S1", "COLA", follow, 0)), "Units per case must be between 1 and 9999.");
        assert_eq!(msg(single(24.0, "S1", "COLA", SingleMode::Manual, 0)), "Enter the single's price.");
        assert!(single(24.0, "S1", "COLA", SingleMode::Manual, 175).validate().is_ok());
        assert!(msg(single(24.0, "S1", "COLA", SingleMode::Follow { premium_pct: -1.0 }, 0)).contains("premium"));
    }

    #[test]
    fn a_new_case_needs_its_barcode_name_and_a_sane_mode() {
        let case = |mode, price| NewCase { units: 24.0, barcode: "C1".into(), name: "CASE".into(), mode, price_cents: price };
        assert!(Packaging::AddCase(case(PriceMode::Markup, 0)).validate().is_ok());
        assert_eq!(msg(Packaging::AddCase(case(PriceMode::Manual, 0))), "Enter the case's price.");
        assert!(msg(Packaging::AddCase(case(PriceMode::PackDiscount { percent: 0.0 }, 0))).contains("pack discount"));
        assert!(msg(Packaging::AddCase(case(PriceMode::PackDiscount { percent: 100.0 }, 0))).contains("pack discount"));
        assert!(Packaging::AddCase(case(PriceMode::PackDiscount { percent: 5.0 }, 0)).validate().is_ok());
        let mut nameless = case(PriceMode::Markup, 0);
        nameless.name = "".into();
        assert_eq!(msg(Packaging::AddCase(nameless)), "Enter the case's barcode and name.");
        assert_eq!(msg(Packaging::PairEdit { single_price_cents: Some(0) }), "Enter the single's price.");
        assert!(Packaging::PairEdit { single_price_cents: None }.validate().is_ok());
        assert!(Packaging::Unlink.validate().is_ok());
    }
}
