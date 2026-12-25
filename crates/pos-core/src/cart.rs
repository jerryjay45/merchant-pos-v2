//! The till's cart (ui/cashier/cashier_window.py): lines, discounts, GCT and totals. Amounts are
//! cents; each rounding copies the Python `round(x, 2)` so both apps charge the same.

use crate::{discount::DiscountLevel, quantity::clean_qty, DiscountSetting, StorageError};

/// Rounds a value already in dollars to cents the way Python's `round(x, 2)` does.
fn py_cents(dollars: f64) -> i64 {
    format!("{dollars:.2}").replace('.', "").parse().unwrap_or(0)
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

/// A product as the till sells it: group price and group discounts already applied.
#[derive(Debug, Clone, PartialEq)]
pub struct SellItem {
    pub id: i64,
    pub barcode: String,
    pub name: String,
    pub price_cents: i64,
    pub gct: bool,
    /// "lb" or "kg" when the cashier has to weigh it (never for a case).
    pub unit: String,
    pub is_case: bool,
    /// "CASE x24", "SINGLE" or "".
    pub pack_label: String,
    pub discounts: DiscountSetting,
    /// How many of this item the stock makes (full cases for a case).
    pub sell_stock: f64,
}

impl SellItem {
    pub fn line_name(&self) -> String {
        if self.pack_label.is_empty() {
            self.name.clone()
        } else {
            format!("{}  [{}]", self.name, self.pack_label)
        }
    }
}

#[derive(Debug, Clone)]
pub struct CartLine {
    pub item: SellItem,
    pub qty: f64,
}

/// What a line comes to.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Amounts {
    pub subtotal: i64,
    pub discount: i64,
    pub gct: i64,
    pub total: i64,
}

impl CartLine {
    /// Tier 2 replaces tier 1 (or adds to it when stacked), inside its dates.
    fn percent(&self, levels: &[DiscountLevel], today: &str) -> f64 {
        let met: Vec<f64> = self
            .item
            .discounts
            .rules(levels)
            .into_iter()
            .filter(|r| self.qty >= f64::from(r.min_qty) && r.active_on(today))
            .map(|r| r.percent)
            .collect();
        if self.item.discounts.stack {
            met.iter().sum::<f64>().min(100.0)
        } else {
            met.last().copied().unwrap_or(0.0)
        }
    }

    /// (price, discount, GCT) of one unit, in cents.
    fn per_unit(&self, gct_rate: f64, levels: &[DiscountLevel], today: &str) -> (i64, i64, i64) {
        let price = dollars(self.item.price_cents);
        let tax = if self.item.gct { py_cents(price * gct_rate) } else { 0 };
        (self.item.price_cents, py_cents(price * self.percent(levels, today) / 100.0), tax)
    }

    pub fn amounts(&self, gct_rate: f64, levels: &[DiscountLevel], today: &str) -> Amounts {
        let (price, off, tax) = self.per_unit(gct_rate, levels, today);
        let each = |cents: i64| py_cents(dollars(cents) * self.qty);
        Amounts {
            subtotal: each(price),
            discount: each(off),
            gct: each(tax),
            total: py_cents((dollars(price) - dollars(off) + dollars(tax)) * self.qty),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Cart {
    pub lines: Vec<CartLine>,
}

impl Cart {
    /// The same product again adds to its line.
    pub fn add(&mut self, item: SellItem, qty: f64) {
        match self.lines.iter_mut().find(|l| l.item.id == item.id) {
            Some(line) => line.qty = clean_qty(line.qty + qty),
            None => self.lines.push(CartLine { item, qty: clean_qty(qty) }),
        }
    }

    /// The bottom bar. Like Python it adds up unrounded amounts and rounds once, so weighed
    /// lines can't leave the bar a cent away from the Python till's.
    pub fn totals(&self, gct_rate: f64, levels: &[DiscountLevel], today: &str) -> Amounts {
        let (mut subtotal, mut discount, mut gct) = (0.0, 0.0, 0.0);
        for l in &self.lines {
            let (price, off, tax) = l.per_unit(gct_rate, levels, today);
            subtotal += dollars(price) * l.qty;
            discount += dollars(off) * l.qty;
            gct += dollars(tax) * l.qty;
        }
        Amounts {
            subtotal: py_cents(subtotal),
            discount: py_cents(discount),
            gct: py_cents(gct),
            total: py_cents(subtotal + gct - discount),
        }
    }
}

/// A weight typed in "lb" or "kg", expressed in the other, to three decimals (utils/quantity.py).
pub fn convert_weight(q: f64, from: &str, to: &str) -> f64 {
    const LB_PER_KG: f64 = 2.20462262;
    clean_qty(match (from, to) {
        ("kg", "lb") => q * LB_PER_KG,
        ("lb", "kg") => q / LB_PER_KG,
        _ => q,
    })
}

/// The Code / Name / Hybrid switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    #[default]
    Hybrid,
    Code,
    Name,
}

impl SearchMode {
    pub fn next(self) -> Self {
        match self {
            Self::Hybrid => Self::Code,
            Self::Code => Self::Name,
            Self::Name => Self::Hybrid,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hybrid => "Search: Hybrid",
            Self::Code => "Search: Code",
            Self::Name => "Search: Name",
        }
    }
}

/// Drops the characters some scanners put around a barcode.
pub fn clean_scan(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c.is_control() || "*$%+/.".contains(c))
}

pub trait TillRepository: Send + Sync {
    fn sell_item(&self, id: i64) -> Result<Option<SellItem>, StorageError>;
    /// An exact barcode (not in Name mode), else what the words match (not in Code mode).
    fn till_search(&self, text: &str, mode: SearchMode, limit: u32) -> Result<(Option<SellItem>, Vec<SellItem>), StorageError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discount::{SlotSetting, SlotSource};

    fn item(price_cents: i64, gct: bool) -> SellItem {
        SellItem {
            id: 1,
            barcode: "1".into(),
            name: "X".into(),
            price_cents,
            gct,
            unit: String::new(),
            is_case: false,
            pack_label: String::new(),
            discounts: Default::default(),
            sell_stock: 10.0,
        }
    }

    #[test]
    fn rounds_like_python_and_merges_lines() {
        // python: round(1.00*0.165, 2) = 0.17, round(3.00*0.165, 2) = 0.49 (not 0.50)
        for (price, gct) in [(100, 17), (300, 49), (4800, 792)] {
            assert_eq!(CartLine { item: item(price, true), qty: 1.0 }.amounts(0.165, &[], "2026-12-24").gct, gct, "{price}");
        }
        let mut cart = Cart::default();
        cart.add(item(4800, false), 1.0);
        cart.add(item(4800, false), 2.0);
        assert_eq!((cart.lines.len(), cart.lines[0].qty), (1, 3.0));
        cart.lines[0].item.discounts.slot1 =
            Some(SlotSetting { source: SlotSource::Custom { min_qty: 3, percent: 4.0 }, starts: None, ends: None });
        let t = cart.totals(0.165, &[], "2026-12-24");
        assert_eq!((t.subtotal, t.discount, t.gct, t.total), (14400, 576, 0, 13824));
        assert_eq!((convert_weight(1.0, "kg", "lb"), convert_weight(2.0, "lb", "kg"), convert_weight(2.5, "lb", "lb")), (2.205, 0.907, 2.5));
        assert_eq!(clean_scan("*7520461*\r\n"), "7520461");
    }
}
