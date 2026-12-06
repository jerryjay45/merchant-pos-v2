//! The New / Edit form of Inventory > Item Groups: what a group is, what saving it asks the
//! database to do, and the sentences the form says about it. Mirrors the Python
//! `ui/supervisor/group_form_dialog.py` and `save_item_group` rules. No UI and no database driver.

use crate::{money::format_money, product_edit::GroupKind, quantity::fmt_qty};

/// One of a group's two discount slots as the group stores it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GroupSlot {
    /// Nothing here: each product keeps its own discount.
    Empty,
    /// One of the saved discount levels.
    Level(i64),
    /// A typed "3 for 4 % off".
    Typed { qty: i64, pct: f64 },
}

/// A product that is in the group (or being shown in it).
#[derive(Debug, Clone, PartialEq)]
pub struct GroupMember {
    pub id: i64,
    pub barcode: String,
    pub name: String,
    pub stock: f64,
    pub markup_group_id: Option<i64>,
}

/// A group opened for editing.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupDetail {
    pub id: i64,
    pub kind: GroupKind,
    pub name: String,
    /// In dollars, to four decimals (a single cut from a $25.00 case of 24 costs 1.0417).
    pub cost: f64,
    pub price_cents: i64,
    pub slots: [GroupSlot; 2],
    pub members: Vec<GroupMember>,
}

/// A product that can be ticked into a group, and where it sits now.
#[derive(Debug, Clone, PartialEq)]
pub struct Groupable {
    pub id: i64,
    pub barcode: String,
    pub name: String,
    pub stock: f64,
    pub markup_group_id: Option<i64>,
    pub in_group: bool,
    /// The other group it is in now: (kind, id, name).
    pub other: Option<(GroupKind, i64, String)>,
}

/// Everything one Save of the form asks for. All of it is done, or none of it.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupSave {
    /// None makes a new group.
    pub id: Option<i64>,
    pub name: String,
    pub cost: f64,
    pub price_cents: i64,
    /// A slot that is `None` is left as it is; `Some(GroupSlot::Empty)` clears it.
    pub slots: [Option<GroupSlot>; 2],
    pub add: Vec<i64>,
    /// Added products that may leave the group they are in now.
    pub moves: Vec<i64>,
    pub remove: Vec<i64>,
    /// Every product in the group afterwards goes into this markup group (None leaves them alone).
    pub markup_group_id: Option<i64>,
    pub adjusted_by: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GroupSaved {
    pub id: i64,
    pub created: bool,
    pub added: u32,
    pub moved: u32,
    pub removed: u32,
    pub stock_moved_in: f64,
    /// Cases that were repriced because the group's numbers changed.
    pub cases: Vec<String>,
}

/// What a Save would do to the products, for the confirmation.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChangeNotes {
    /// (product, name of the group it leaves)
    pub moved: Vec<(String, String)>,
    /// Units of the added products' own stock that move into a variant group's shared stock.
    pub stock_in: f64,
    pub removed: u32,
    /// Products leaving a variant group (their own stock starts at 0; the group keeps its stock).
    pub removed_lose_stock: u32,
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// The cost box: a number with up to four decimals, not negative. Empty is 0.
pub fn parse_group_cost(text: &str) -> Result<f64, String> {
    let t = text.trim().replace(',', "");
    if t.is_empty() {
        return Ok(0.0);
    }
    let v: f64 = t.parse().map_err(|_| "Enter the cost as a number, like 12.50.".to_string())?;
    if !v.is_finite() || v < 0.0 {
        return Err("Cost and price can't be negative.".to_string());
    }
    if v > 9_999_999.0 {
        return Err("That cost is too large.".to_string());
    }
    Ok((v * 10_000.0).round() / 10_000.0)
}

/// Cost × (1 + markup), to the cent; with no markup (or no cost) the price is the cost to the cent.
/// Same rule as the product dialog and Python's `markup_price`.
pub fn markup_price(cost: f64, markup: f64) -> f64 {
    let r = |v: f64| (v * 100.0).round() / 100.0;
    if markup != 0.0 && cost != 0.0 { r(cost * (1.0 + markup)) } else { r(cost) }
}

/// The line under the calculated price.
pub fn price_working(cost: f64, markup_pct: Option<f64>) -> String {
    match markup_pct {
        None => "No markup group: the price is the cost. Pick one to add a profit margin.".to_string(),
        Some(pct) => format!("= {cost:.4} × (1 + {pct:.0}%) = {:.2}", markup_price(cost, pct / 100.0)),
    }
}

/// The form's one-line introduction.
pub fn form_hint(kind: GroupKind) -> String {
    let what = match kind {
        GroupKind::Alias => "shares a cost, price and discount",
        GroupKind::Variant => "shares a cost, price, discount and stock",
    };
    let label = kind_word(kind);
    let article = if kind == GroupKind::Alias { "An" } else { "A" };
    format!(
        "{article} {label} group {what} between its products. Products in the group sell at the group's cost and price. \
         A discount left empty here lets each product keep its own."
    )
}

pub fn kind_word(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "alias",
        GroupKind::Variant => "variant",
    }
}

/// Asked when a product that is in another group gets ticked.
pub fn move_question(product: &str, other_kind: GroupKind, other_name: &str) -> String {
    format!(
        "{product} is already in the {} group {other_name}.\n\nMove it here? It leaves that group, and this group's cost, price and discounts apply to it from now on.",
        kind_word(other_kind)
    )
}

/// The confirmation before Save, or empty when the save changes nothing worth saying.
/// `markup`: (name of the chosen markup group, how many products would be put in it).
pub fn save_confirm_text(notes: &ChangeNotes, markup: Option<(&str, usize)>) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !notes.moved.is_empty() {
        let list: Vec<String> = notes.moved.iter().map(|(p, g)| format!("{p} (from {g})")).collect();
        lines.push(format!("Leaving their current group: {}.", list.join(", ")));
    }
    if notes.stock_in != 0.0 {
        lines.push(format!("{} units of the added products' own stock move into the group's shared stock.", fmt_qty(notes.stock_in)));
    }
    if let Some((name, n)) = markup {
        if n > 0 {
            lines.push(format!(
                "{} will be put in the markup group {name}, so the price is worked out the same way if you edit one of them later.",
                plural(n, "product")
            ));
        }
    }
    if notes.removed > 0 {
        lines.push(format!(
            "{} taken out will become ordinary products and keep the group's cost, price and discounts.",
            plural(notes.removed as usize, "product")
        ));
        if notes.removed_lose_stock > 0 {
            lines.push(
                "A product leaving a variant group starts at 0 stock of its own; the group keeps its stock. Count and enter it again afterwards."
                    .to_string(),
            );
        }
    }
    lines.join("\n\n")
}

/// The status line after a save: `Saved the alias group. 2 added. 1 taken out. Repriced: A CASE.`
pub fn saved_summary(kind: GroupKind, r: &GroupSaved) -> String {
    let mut bits = vec![format!("Saved the {} group.", kind_word(kind))];
    if r.added > 0 {
        bits.push(format!("{} added.", r.added));
    }
    if r.removed > 0 {
        bits.push(format!("{} taken out.", r.removed));
    }
    if !r.cases.is_empty() {
        bits.push(format!("Repriced: {}.", r.cases.join(", ")));
    }
    bits.join(" ")
}

/// A group's name and numbers for list rows.
pub fn row_numbers(cost_cents: i64, price_cents: i64, symbol: &str) -> (String, String) {
    (format_money(cost_cents, symbol), format_money(price_cents, symbol))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cost_box_takes_four_decimals() {
        assert_eq!(parse_group_cost("50"), Ok(50.0));
        assert_eq!(parse_group_cost(" 1.04166 "), Ok(1.0417));
        assert_eq!(parse_group_cost("1,250.5"), Ok(1250.5));
        assert_eq!(parse_group_cost(""), Ok(0.0));
        assert!(parse_group_cost("abc").is_err());
        assert_eq!(parse_group_cost("-1").unwrap_err(), "Cost and price can't be negative.");
    }

    #[test]
    fn markup_price_is_cost_times_one_plus_margin_or_the_cost_with_none() {
        assert_eq!(markup_price(10.0, 0.25), 12.5);
        assert_eq!(markup_price(10.0, 0.0), 10.0);
        assert_eq!(markup_price(1.0417, 0.0), 1.04);
        assert_eq!(markup_price(0.0, 0.5), 0.0);
        assert_eq!(price_working(10.0, Some(25.0)), "= 10.0000 × (1 + 25%) = 12.50");
        assert!(price_working(10.0, None).starts_with("No markup group"));
    }

    #[test]
    fn the_confirmation_says_what_will_happen_and_is_empty_when_nothing_needs_saying() {
        assert_eq!(save_confirm_text(&ChangeNotes::default(), None), "");
        assert_eq!(save_confirm_text(&ChangeNotes::default(), Some(("FOODS", 0))), "");
        let notes = ChangeNotes { moved: vec![("COLA".into(), "FANTA".into())], stock_in: 12.0, removed: 2, removed_lose_stock: 2 };
        let text = save_confirm_text(&notes, Some(("FOODS", 3)));
        assert_eq!(
            text,
            "Leaving their current group: COLA (from FANTA).\n\n\
             12 units of the added products' own stock move into the group's shared stock.\n\n\
             3 products will be put in the markup group FOODS, so the price is worked out the same way if you edit one of them later.\n\n\
             2 products taken out will become ordinary products and keep the group's cost, price and discounts.\n\n\
             A product leaving a variant group starts at 0 stock of its own; the group keeps its stock. Count and enter it again afterwards."
        );
    }

    #[test]
    fn the_status_line_after_a_save() {
        let r = GroupSaved { id: 1, created: false, added: 2, moved: 0, removed: 1, stock_moved_in: 0.0, cases: vec!["A CASE".into(), "B CASE".into()] };
        assert_eq!(saved_summary(GroupKind::Alias, &r), "Saved the alias group. 2 added. 1 taken out. Repriced: A CASE, B CASE.");
        assert_eq!(saved_summary(GroupKind::Variant, &GroupSaved::default()), "Saved the variant group.");
    }

    #[test]
    fn hints_and_questions_use_the_python_wording() {
        assert!(form_hint(GroupKind::Variant).starts_with("A variant group shares a cost, price, discount and stock between its products."));
        assert!(form_hint(GroupKind::Alias).starts_with("An alias group shares a cost, price and discount"));
        assert_eq!(
            move_question("COLA", GroupKind::Variant, "SODA"),
            "COLA is already in the variant group SODA.\n\nMove it here? It leaves that group, and this group's cost, price and discounts apply to it from now on."
        );
    }
}
