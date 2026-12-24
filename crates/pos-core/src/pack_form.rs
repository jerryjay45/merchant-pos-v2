//! What the packaging panels of the Add / Edit Product dialog need that is not storage: the
//! in-store barcode, the live preview lines and the wording of the "group takes over" question.
//! Pure functions with tests, so the Slint glue stays thin and says the same things as the Python
//! dialog (`ui/supervisor/packaging_panels.py`).

use crate::{
    case_pricing::{price_case_f, price_single_f, round_money, PriceMode, SingleMode},
    discount::fmt_percent,
    money::{format_money, to_cents},
    packaging::JoinPreview,
    product_edit::GroupKind,
    quantity::fmt_qty,
};

/// The check digit of an EAN-13 whose first twelve digits are `body`.
pub fn ean13_check_digit(body: &str) -> Option<u32> {
    let digits: Vec<u32> = body.chars().map(|c| c.to_digit(10)).collect::<Option<_>>()?;
    if digits.len() != 12 {
        return None;
    }
    let sum: u32 = digits.iter().enumerate().map(|(i, d)| d * if i % 2 == 1 { 3 } else { 1 }).sum();
    Some((10 - sum % 10) % 10)
}

/// An in-store barcode: `2` + 11 digits + the EAN-13 check digit. The 2xxxxxxxxxxxx range is
/// reserved for in-store use, so it can't clash with a manufacturer's code. `seed` picks the
/// digits (the caller passes something that changes: the clock, or the last seed + 1).
pub fn in_store_barcode(seed: u64) -> String {
    // splitmix64: a few multiplications turn any counter into well spread digits
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let body = format!("2{:011}", z % 100_000_000_000);
    let check = ean13_check_digit(&body).expect("twelve digits");
    format!("{body}{check}")
}

/// The first in-store barcode, from `seed` on, that `taken` says is free. Gives up after a
/// thousand tries (the database would have to hold a thousand collisions in a row).
pub fn free_in_store_barcode(seed: u64, taken: impl Fn(&str) -> bool) -> Option<String> {
    (0..1000u64).map(|i| in_store_barcode(seed.wrapping_add(i))).find(|c| !taken(c))
}

/// A cost for display: whole cents when that is exact, otherwise four decimals (a single cut from
/// a $25.00 case of 24 costs $1.0417).
pub fn format_cost(dollars: f64, symbol: &str) -> String {
    let cents = to_cents(dollars);
    if (dollars * 100.0 - cents as f64).abs() < 1e-6 {
        format_money(cents, symbol)
    } else {
        let sign = if dollars < 0.0 { "-" } else { "" };
        format!("{sign}{symbol}{:.4}", dollars.abs())
    }
}

/// `Each single: cost $1.00 · price $1.50 ($30.00 ÷ 24 + 20%)`: the preview under "Single's price".
pub fn single_preview(case_cost: f64, case_price: f64, units: f64, mode: SingleMode, typed_price: f64, symbol: &str) -> String {
    if case_cost <= 0.0 {
        return "Enter the case's cost above to see the single's cost and price.".to_string();
    }
    let (cost, price) = price_single_f(case_cost, case_price, units, mode, typed_price);
    let how = match mode {
        SingleMode::Manual => "your own price".to_string(),
        SingleMode::Follow { premium_pct } => {
            let base = format!("{} ÷ {units}", format_money(to_cents(case_price), symbol));
            if premium_pct > 0.0 { format!("{base} + {}%", fmt_percent(premium_pct)) } else { base }
        }
    };
    format!("Each single: cost {} · price {} ({how})", format_cost(cost, symbol), format_money(to_cents(price), symbol))
}

/// `The case: cost $24.00 · price $28.50 · saves $1.50 against 24 singles`: the preview under
/// "Case price" when this product is the single.
pub fn case_preview(unit_cost: f64, unit_price: f64, units: f64, mode: PriceMode, typed_price: f64, case_profit_pct: f64, symbol: &str) -> String {
    if unit_cost <= 0.0 && !matches!(mode, PriceMode::PackDiscount { .. } | PriceMode::Manual) {
        return "Enter this item's cost above to see the case's cost and price.".to_string();
    }
    let (cost, price) = price_case_f(0.0, typed_price, unit_cost, unit_price, units, mode, case_profit_pct);
    let mut s = format!("The case: cost {} · price {}", format_cost(cost, symbol), format_money(to_cents(price), symbol));
    if unit_price > 0.0 {
        let saves = round_money(unit_price * units - price);
        if saves > 0.0 {
            s.push_str(&format!(" · saves {} against {units} singles", format_money(to_cents(saves), symbol)));
        } else if saves < 0.0 {
            s.push_str(&format!(" · {} more than {units} singles", format_money(to_cents(-saves), symbol)));
        }
    }
    if price > 0.0 && cost > 0.0 && price < cost {
        s.push_str("  Warning: this case would sell below its cost.");
    }
    s
}

/// The confirmation shown before a single cut from a case joins a group (the group takes over).
pub fn join_question(p: &JoinPreview, symbol: &str) -> String {
    let m = |c: i64| format_money(c, symbol);
    let kind = match p.group_kind {
        GroupKind::Alias => "alias group",
        GroupKind::Variant => "variant group",
    };
    let mut s = format!(
        "{} will join the {kind} {}. The group takes over: it sets the price, and the case {} (×{}) is priced from the group instead of from its own cost.\n\n\
         The case now: cost {} · price {}\nThe case after: cost {} · price {}",
        p.single, p.group, p.case_name, p.units, m(p.old_cost_cents), m(p.old_price_cents), m(p.new_cost_cents), m(p.new_price_cents),
    );
    if p.group_kind == GroupKind::Variant {
        s.push_str(&format!(
            "\n\nIts stock moves into the group's shared stock: {} → {} ({} units).",
            fmt_qty(p.group_stock_before),
            fmt_qty(p.group_stock_after),
            fmt_qty(p.moved_stock),
        ));
    } else {
        s.push_str("\n\nStock stays on the single.");
    }
    s.push_str("\n\nTo undo this later, take the single out of the group and use Add Single from the case again.");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ean13_check_digits() {
        // 4006381333931 is a real EAN-13 (the check digit is the final 1)
        assert_eq!(ean13_check_digit("400638133393"), Some(1));
        assert_eq!(ean13_check_digit("590123412345"), Some(7));
        assert_eq!(ean13_check_digit("12345"), None);
        assert_eq!(ean13_check_digit("40063813339x"), None);
    }

    #[test]
    fn in_store_barcodes_are_valid_and_in_the_reserved_range() {
        for seed in [0u64, 1, 2, 99, u64::MAX] {
            let code = in_store_barcode(seed);
            assert_eq!(code.len(), 13, "{code}");
            assert!(code.starts_with('2'));
            assert!(code.chars().all(|c| c.is_ascii_digit()));
            assert_eq!(ean13_check_digit(&code[..12]).map(|d| d.to_string()), Some(code[12..].to_string()), "{code}");
        }
        assert_ne!(in_store_barcode(1), in_store_barcode(2));
    }

    #[test]
    fn a_taken_barcode_is_skipped() {
        let first = in_store_barcode(7);
        let got = free_in_store_barcode(7, |c| c == first).unwrap();
        assert_ne!(got, first);
        assert_eq!(got, in_store_barcode(8));
        assert_eq!(free_in_store_barcode(7, |_| true), None);
    }

    #[test]
    fn costs_show_four_decimals_only_when_they_need_them() {
        assert_eq!(format_cost(1.0, "$"), "$1.00");
        assert_eq!(format_cost(1.25, "$"), "$1.25");
        assert_eq!(format_cost(1.0417, "$"), "$1.0417");
        assert_eq!(format_cost(1258.0, "$"), "$1,258.00");
    }

    #[test]
    fn the_single_preview_matches_the_python_wording_and_numbers() {
        let follow = |p| SingleMode::Follow { premium_pct: p };
        // case $24.00 / $30.00, 24 units, follow +20 % -> single $1.00 / $1.50
        assert_eq!(single_preview(24.0, 30.0, 24.0, follow(20.0), 0.0, "$"), "Each single: cost $1.00 · price $1.50 ($30.00 ÷ 24 + 20%)");
        // case $25.00 / $30.00, +0 % -> $1.0417 / $1.25
        assert_eq!(single_preview(25.0, 30.0, 24.0, follow(0.0), 0.0, "$"), "Each single: cost $1.0417 · price $1.25 ($30.00 ÷ 24)");
        // typed price
        assert_eq!(single_preview(24.0, 30.0, 24.0, SingleMode::Manual, 1.75, "$"), "Each single: cost $1.00 · price $1.75 (your own price)");
        assert!(single_preview(0.0, 30.0, 24.0, follow(0.0), 0.0, "$").starts_with("Enter the case's cost"));
    }

    #[test]
    fn the_case_preview_shows_cost_price_and_what_the_buyer_saves() {
        // single $1.00 / $1.80, 24 units
        assert_eq!(case_preview(1.0, 1.8, 24.0, PriceMode::Markup, 0.0, 0.10, "$"), "The case: cost $24.00 · price $26.40 · saves $16.80 against 24 singles");
        assert_eq!(
            case_preview(1.0, 1.8, 24.0, PriceMode::PackDiscount { percent: 5.0 }, 0.0, 0.10, "$"),
            "The case: cost $24.00 · price $41.04 · saves $2.16 against 24 singles"
        );
        assert_eq!(
            case_preview(1.0, 1.8, 24.0, PriceMode::Manual, 39.99, 0.10, "$"),
            "The case: cost $24.00 · price $39.99 · saves $3.21 against 24 singles"
        );
        // dearer than the singles
        assert!(case_preview(1.0, 1.0, 24.0, PriceMode::Manual, 30.0, 0.10, "$").contains("more than 24 singles"));
        // below cost warns
        assert!(case_preview(1.0, 1.8, 24.0, PriceMode::Manual, 20.0, 0.10, "$").contains("below its cost"));
        assert!(case_preview(0.0, 0.0, 24.0, PriceMode::Markup, 0.0, 0.10, "$").starts_with("Enter this item's cost"));
    }

    #[test]
    fn the_join_question_lists_old_and_new_numbers_and_the_stock_that_moves() {
        let p = JoinPreview {
            single: "COLA 330ML".into(),
            group: "COLA".into(),
            group_kind: GroupKind::Variant,
            case_name: "COLA 330ML CASE".into(),
            units: 24.0,
            old_cost_cents: 2400,
            old_price_cents: 3000,
            new_cost_cents: 3000,
            new_price_cents: 3300,
            moved_stock: 10.0,
            group_stock_before: 24.0,
            group_stock_after: 34.0,
        };
        let q = join_question(&p, "$");
        assert!(q.contains("will join the variant group COLA"));
        assert!(q.contains("The case now: cost $24.00 · price $30.00"));
        assert!(q.contains("The case after: cost $30.00 · price $33.00"));
        assert!(q.contains("24 → 34 (10 units)"));
        let alias = join_question(&JoinPreview { group_kind: GroupKind::Alias, ..p }, "$");
        assert!(alias.contains("alias group") && alias.contains("Stock stays on the single."));
    }
}
