//! Case / pack pricing: what a case of N singles costs and sells for. Pure functions, no UI and
//! no database, so the dialog preview, the save and the price cascades all give the same answer.
//!
//! A case item is "N units of a single product" (or of a variant group). Its **cost** is always
//! the single's cost x N. Its **selling price** follows one of three modes:
//!
//!  * `Markup`: cost + the shop's case profit % (default 10 %). This is what the Python app does
//!    for every case, so existing data is in this mode.
//!  * `PackDiscount`: N x the single's selling price, less a pack discount % ("buy the case, get
//!    5 % off the singles' total"). It follows the single's price.
//!  * `Manual`: a price typed for this case. Cost still follows the single, the price never moves
//!    by itself.
//!
//! Whenever the single's cost or price changes, linked cases in `Markup` and `PackDiscount` mode
//! are repriced; `Manual` cases only get their cost.

/// Highest units-per-case the form accepts (like the Python spin box).
use crate::quantity::case_size_ok;

pub const MAX_UNITS: u32 = 9999;
pub const MIN_PACK_DISCOUNT: f64 = 0.1;
pub const MAX_PACK_DISCOUNT: f64 = 99.9;
/// Highest premium a single cut from a case may carry over the case's per-unit price.
pub const MAX_PREMIUM: f64 = 500.0;

/// What a case is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseLink {
    /// A single product: its cost and price are the unit values.
    Product(i64),
    /// A variant group (a case that can be any flavour): the group's cost and price are the unit values.
    VariantGroup(i64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PriceMode {
    Markup,
    /// Percent off the singles' total, 0.1 to 99.9.
    PackDiscount { percent: f64 },
    Manual,
}

/// Which product of a case/single pair sets the price (`products.case_master`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Master {
    /// The single is entered by the shop and the case is priced from it (how the app always worked).
    #[default]
    Single,
    /// The case is entered by the shop and the single is cut from it: the single's cost is the
    /// case's cost / units and its price follows the case.
    Case,
}

/// How a single that follows its case is priced (`products.single_price_mode`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SingleMode {
    /// Case price / units, plus a premium % (singles sell dearer than bulk), 0 to 500.
    Follow { premium_pct: f64 },
    /// A price typed for the single; it never moves by itself (the cost still follows the case).
    Manual,
}

impl Default for SingleMode {
    fn default() -> Self {
        SingleMode::Follow { premium_pct: 0.0 }
    }
}

impl SingleMode {
    pub fn validate(&self) -> Result<(), String> {
        if let SingleMode::Follow { premium_pct } = *self {
            if !premium_pct.is_finite() || !(0.0..=MAX_PREMIUM).contains(&premium_pct) {
                return Err(format!("The single's premium must be between 0 and {MAX_PREMIUM:.0} %."));
            }
        }
        Ok(())
    }
}

/// What a case item stores about being a case.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseSetting {
    /// `None`: not linked to anything, the cost is typed and the price comes from the markup group.
    pub link: Option<CaseLink>,
    pub units: f64,
    /// How the case is priced when the single is the master.
    pub mode: PriceMode,
    pub master: Master,
    /// How the single is priced when the case is the master (`link` is then the single).
    pub single_mode: SingleMode,
    /// A case of a variant group with no discount of its own takes the group's discount.
    pub follow_group_discount: bool,
}

impl CaseSetting {
    /// A case priced from its single (or variant group): what every case was before the single
    /// could follow the case.
    pub fn new(link: Option<CaseLink>, units: f64, mode: PriceMode) -> Self {
        Self { link, units, mode, master: Master::Single, single_mode: SingleMode::default(), follow_group_discount: false }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.master == Master::Case {
            if !case_size_ok(self.units, MAX_UNITS) {
                return Err(format!("Units per case must be between 1 and {MAX_UNITS}."));
            }
            if !matches!(self.link, Some(CaseLink::Product(_))) {
                return Err("A case the single follows needs that single product.".to_string());
            }
            return self.single_mode.validate();
        }
        if !case_size_ok(self.units, MAX_UNITS) {
            return Err(format!("Units per case must be between 1 and {MAX_UNITS}."));
        }
        if let PriceMode::PackDiscount { percent } = self.mode {
            if !percent.is_finite() || !(MIN_PACK_DISCOUNT..=MAX_PACK_DISCOUNT).contains(&percent) {
                return Err(format!("The pack discount must be between {MIN_PACK_DISCOUNT} and {MAX_PACK_DISCOUNT} %."));
            }
            if self.link.is_none() {
                return Err("A pack discount needs a single product (or variant group) to take the price from.".to_string());
            }
        }
        Ok(())
    }
}

/// The cost and selling price of the single (or variant group) a case is made of, in cents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit {
    pub cost_cents: i64,
    pub price_cents: i64,
}

/// A missing or nonsense case size counts as one; 0.5 (a half-pound pack) stays 0.5.
fn one_if_unset(units: f64) -> f64 {
    if units.is_finite() && units > 0.0 { units } else { 1.0 }
}

/// Rounds half up on the decimal value, like Python's `Decimal(repr(x)).quantize(.., ROUND_HALF_UP)`.
/// Going through the shortest decimal text of the number (not `x * 10^n`) is what makes `2.675`
/// round to `2.68` here as well, so both apps give the same cent.
fn round_half_up(x: f64, places: u32) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let text = format!("{x}"); // shortest text that reads back as x; never in exponent form
    let (neg, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => (false, text),
    };
    let (whole, frac) = text.split_once('.').unwrap_or((text.as_str(), ""));
    let places = places as usize;
    let mut digits: String = whole.to_string();
    let mut kept: String = frac.chars().take(places).collect();
    while kept.len() < places {
        kept.push('0');
    }
    digits.push_str(&kept);
    let mut n: i128 = digits.parse().unwrap_or(0);
    if frac.chars().nth(places).is_some_and(|c| c >= '5') {
        n += 1;
    }
    let v = n as f64 / 10f64.powi(places as i32);
    if neg { -v } else { v }
}

/// A price: whole cents (dollars as a float), rounded half up.
pub fn round_money(x: f64) -> f64 {
    round_half_up(x, 2)
}

/// A cost: four decimals (a case of 24 at $25.00 gives a $1.0417 single).
pub fn round_cost(x: f64) -> f64 {
    round_half_up(x, 4)
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

fn cents(dollars: f64) -> i64 {
    (dollars * 100.0).round() as i64
}

/// `price_case` in dollars, as the database stores them (`REAL`), with the single's cost kept to
/// four decimals. Same numbers as Python's `case_pricing.price_case`.
pub fn price_case_f(typed_cost: f64, typed_price: f64, unit_cost: f64, unit_price: f64, units: f64, mode: PriceMode, profit_pct: f64) -> (f64, f64) {
    let units = one_if_unset(units);
    let cost = if unit_cost > 0.0 { round_cost(unit_cost * units) } else { typed_cost };
    let price = match mode {
        PriceMode::Manual => typed_price,
        PriceMode::PackDiscount { percent } => {
            if unit_price > 0.0 && percent != 0.0 {
                round_money(unit_price * units * (1.0 - percent / 100.0))
            } else {
                typed_price
            }
        }
        PriceMode::Markup => round_money(cost * (1.0 + profit_pct)),
    };
    (cost, price)
}

/// Does a change to the single reach the case at all? (`Manual` still takes the cost.) In dollars.
pub fn follows_unit_f(unit_cost: f64, unit_price: f64, mode: PriceMode) -> bool {
    unit_cost > 0.0 || (matches!(mode, PriceMode::PackDiscount { .. }) && unit_price > 0.0)
}

/// The cost and price of one single cut from a case (the case is the master), in dollars. The cost
/// always follows the case; the price follows it too unless the single's price is typed.
pub fn price_single_f(case_cost: f64, case_price: f64, units: f64, mode: SingleMode, typed_price: f64) -> (f64, f64) {
    let units = one_if_unset(units);
    let cost = if case_cost > 0.0 { round_cost(case_cost / units) } else { 0.0 };
    match mode {
        SingleMode::Manual => (cost, typed_price),
        SingleMode::Follow { premium_pct } => {
            if case_price <= 0.0 {
                (cost, typed_price)
            } else {
                (cost, round_money(case_price / units * (1.0 + premium_pct / 100.0)))
            }
        }
    }
}

/// The cost and price a case gets. `typed_*` are what the form (or the stored case) holds now and
/// are kept wherever the single gives nothing to derive from. `profit_pct` is the shop's case
/// profit as a fraction (0.10 = 10 %).
pub fn price_case(typed_cost: i64, typed_price: i64, unit: Unit, units: f64, mode: PriceMode, profit_pct: f64) -> (i64, i64) {
    let (cost, price) = price_case_f(dollars(typed_cost), dollars(typed_price), dollars(unit.cost_cents), dollars(unit.price_cents), units, mode, profit_pct);
    (cents(cost), cents(price))
}

/// Does a change to the single reach this case at all? (`Manual` still takes the cost.)
pub fn follows_unit(unit: Unit, mode: PriceMode) -> bool {
    follows_unit_f(dollars(unit.cost_cents), dollars(unit.price_cents), mode)
}

/// What buying the case saves against N singles, in cents (negative = the case costs more).
pub fn savings_cents(unit_price_cents: i64, units: f64, case_price_cents: i64) -> i64 {
    (unit_price_cents as f64 * units).round() as i64 - case_price_cents
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT: Unit = Unit { cost_cents: 100, price_cents: 180 };

    #[test]
    fn markup_mode_is_the_python_formula() {
        // 12 x $1.00 = $12.00 cost, +10 % = $13.20
        assert_eq!(price_case(0, 0, UNIT, 12.0, PriceMode::Markup, 0.10), (1200, 1320));
        assert_eq!(price_case(0, 0, UNIT, 24.0, PriceMode::Markup, 0.10), (2400, 2640));
        assert_eq!(price_case(0, 0, UNIT, 1.0, PriceMode::Markup, 0.0), (100, 100));
    }

    #[test]
    fn pack_discount_comes_off_the_singles_total() {
        // 12 x $1.80 = $21.60, 10 % off = $19.44; cost is still 12 x $1.00
        assert_eq!(price_case(0, 0, UNIT, 12.0, PriceMode::PackDiscount { percent: 10.0 }, 0.10), (1200, 1944));
        assert_eq!(savings_cents(180, 12.0, 1944), 216);
        // rounds to the cent: 6 x $0.99 = 594, 12.5 % off = 519.75 -> 520
        let u = Unit { cost_cents: 50, price_cents: 99 };
        assert_eq!(price_case(0, 0, u, 6.0, PriceMode::PackDiscount { percent: 12.5 }, 0.10).1, 520);
    }

    #[test]
    fn manual_keeps_the_typed_price_but_cost_follows_the_single() {
        assert_eq!(price_case(0, 1500, UNIT, 12.0, PriceMode::Manual, 0.10), (1200, 1500));
    }

    #[test]
    fn without_a_priced_single_the_typed_numbers_stay() {
        let none = Unit { cost_cents: 0, price_cents: 0 };
        // markup works off the typed cost, like the Python form
        assert_eq!(price_case(2000, 0, none, 12.0, PriceMode::Markup, 0.10), (2000, 2200));
        assert_eq!(price_case(2000, 2500, none, 12.0, PriceMode::Manual, 0.10), (2000, 2500));
        assert_eq!(price_case(2000, 2500, none, 12.0, PriceMode::PackDiscount { percent: 5.0 }, 0.10), (2000, 2500));
        // a single with a price but no cost still drives a pack-discount case
        let price_only = Unit { cost_cents: 0, price_cents: 200 };
        assert_eq!(price_case(2000, 0, price_only, 10.0, PriceMode::PackDiscount { percent: 10.0 }, 0.10), (2000, 1800));
    }

    #[test]
    fn what_follows_the_single() {
        let none = Unit { cost_cents: 0, price_cents: 0 };
        let price_only = Unit { cost_cents: 0, price_cents: 200 };
        assert!(follows_unit(UNIT, PriceMode::Markup));
        assert!(!follows_unit(none, PriceMode::Markup));
        assert!(!follows_unit(price_only, PriceMode::Markup));
        assert!(follows_unit(price_only, PriceMode::PackDiscount { percent: 5.0 }));
    }

    #[test]
    fn a_pack_discount_can_make_the_case_cheaper_than_its_cost_so_the_caller_can_warn() {
        // 12 x $1.80 less 50 % = $10.80 against a $12.00 cost
        let (cost, price) = price_case(0, 0, UNIT, 12.0, PriceMode::PackDiscount { percent: 50.0 }, 0.10);
        assert!(price < cost);
    }

    #[test]
    fn validation() {
        let ok = CaseSetting::new(Some(CaseLink::Product(1)), 12.0, PriceMode::PackDiscount { percent: 10.0 });
        assert_eq!(ok.validate(), Ok(()));
        let with = |units, mode, link| CaseSetting::new(link, units, mode);
        let p = Some(CaseLink::Product(1));
        assert!(with(0.0, PriceMode::Markup, p).validate().unwrap_err().contains("Units per case"));
        assert!(with(10_000.0, PriceMode::Markup, p).validate().is_err());
        assert!(with(6.0, PriceMode::PackDiscount { percent: 0.0 }, p).validate().unwrap_err().contains("pack discount"));
        assert!(with(6.0, PriceMode::PackDiscount { percent: 100.0 }, p).validate().is_err());
        assert!(with(6.0, PriceMode::PackDiscount { percent: f64::NAN }, p).validate().is_err());
        assert!(with(6.0, PriceMode::PackDiscount { percent: 5.0 }, None).validate().unwrap_err().contains("needs a single product"));
        assert_eq!(with(6.0, PriceMode::Markup, None).validate(), Ok(()));
        assert_eq!(with(6.0, PriceMode::Manual, Some(CaseLink::VariantGroup(2))).validate(), Ok(()));
    }

    // ── the shared examples of docs/packaging.md (the Python tests give the same answers) ──

    fn dollars_close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn shared_examples_case_from_single() {
        let same = |got: (f64, f64), want: (f64, f64)| assert!(dollars_close(got.0, want.0) && dollars_close(got.1, want.1), "{got:?} vs {want:?}");
        same(price_case_f(0.0, 0.0, 1.00, 1.80, 24.0, PriceMode::Markup, 0.10), (24.00, 26.40));
        same(price_case_f(0.0, 0.0, 1.00, 1.80, 24.0, PriceMode::PackDiscount { percent: 5.0 }, 0.10), (24.00, 41.04));
        same(price_case_f(0.0, 39.99, 1.00, 1.80, 24.0, PriceMode::Manual, 0.10), (24.00, 39.99));
        assert_eq!(savings_cents(180, 24.0, 4104), 216);
    }

    #[test]
    fn shared_examples_single_from_case() {
        let same = |got: (f64, f64), want: (f64, f64)| assert!(dollars_close(got.0, want.0) && dollars_close(got.1, want.1), "{got:?} vs {want:?}");
        same(price_single_f(24.00, 30.00, 24.0, SingleMode::Follow { premium_pct: 20.0 }, 0.0), (1.00, 1.50));
        same(price_single_f(25.00, 30.00, 24.0, SingleMode::Follow { premium_pct: 0.0 }, 0.0), (1.0417, 1.25));
        same(price_single_f(24.00, 30.00, 24.0, SingleMode::Manual, 1.75), (1.00, 1.75));
        same(price_single_f(0.0, 0.0, 24.0, SingleMode::Follow { premium_pct: 20.0 }, 1.75), (0.0, 1.75)); // nothing to derive from
    }

    #[test]
    fn rounding_is_half_up_on_the_decimal_value() {
        assert_eq!(round_money(2.675), 2.68, "a float cast would give 2.67");
        assert_eq!(round_money(1.005), 1.01);
        assert_eq!(round_money(26.400000000000002), 26.40);
        assert_eq!(round_money(-2.675), -2.68);
        assert_eq!(round_cost(25.0 / 24.0), 1.0417);
        assert_eq!(round_money(0.0), 0.0);
        assert_eq!(round_money(123456.0), 123456.0);
    }

    #[test]
    fn single_mode_checks() {
        assert!(SingleMode::Follow { premium_pct: 0.0 }.validate().is_ok());
        assert!(SingleMode::Follow { premium_pct: 500.0 }.validate().is_ok());
        assert!(SingleMode::Follow { premium_pct: -1.0 }.validate().is_err());
        assert!(SingleMode::Follow { premium_pct: 500.1 }.validate().is_err());
        assert!(SingleMode::Follow { premium_pct: f64::NAN }.validate().is_err());
        assert!(SingleMode::Manual.validate().is_ok());
        let mut c = CaseSetting::new(Some(CaseLink::Product(1)), 24.0, PriceMode::Markup);
        c.master = Master::Case;
        assert_eq!(c.validate(), Ok(()));
        c.link = Some(CaseLink::VariantGroup(1));
        assert!(c.validate().unwrap_err().contains("single product"));
    }
}
