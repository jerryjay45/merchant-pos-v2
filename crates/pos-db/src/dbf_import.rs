//! Puts DBF rows into the products table in one transaction: all of it, or (for a check) none.

use pos_core::{dbf::DbfRow, StorageError};
use rusqlite::{params_from_iter, types::Value, OptionalExtension};

use crate::{products::ProductsDb, storage};

#[derive(Debug, Clone, Copy)]
pub struct ImportOptions {
    pub create: bool,
    pub update: bool,
    pub keep_names: bool,
    pub price: bool,
    /// Work the price back from the old shelf price, so what the customer pays stays the same.
    pub keep_shelf_price: bool,
    pub cost: bool,
    pub gct: bool,
    pub groups: bool,
    pub discounts: bool,
    pub stock: bool,
    pub gct_rate: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub created: u32,
    pub updated: u32,
    pub skipped: u32,
    /// Rows whose barcode appeared earlier in the file; the later row wins.
    pub repeated: u32,
    /// Existing cases, singles and group members: their price and cost were left alone.
    pub linked: u32,
    /// GCT items whose price at today's rate differs from the old shelf price by over 50 cents.
    pub price_differs: u32,
    pub zero_price: u32,
}

impl ProductsDb {
    pub fn import_dbf(&self, rows: &[DbfRow], o: ImportOptions, commit: bool) -> Result<ImportSummary, StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        let mut sum = ImportSummary::default();
        let mut seen = std::collections::HashSet::new();
        for r in rows {
            if r.name.is_empty() || r.barcode.is_empty() {
                sum.skipped += 1;
                continue;
            }
            if !seen.insert(r.barcode.as_str()) {
                sum.repeated += 1;
            }
            let shelf = r.gct && r.shelf_cents > 0;
            if shelf && ((r.price_cents as f64 * (1.0 + o.gct_rate)) - r.shelf_cents as f64).abs() > 50.0 {
                sum.price_differs += 1;
            }
            sum.zero_price += u32::from(r.price_cents == 0);
            let price = if o.keep_shelf_price && shelf { (r.shelf_cents as f64 / (1.0 + o.gct_rate)).round() as i64 } else { r.price_cents };
            let (price, cost) = (price as f64 / 100.0, r.cost_cents as f64 / 100.0);

            let group = if o.groups && !r.group.is_empty() {
                let found: Option<i64> = tx.query_row("SELECT id FROM groups WHERE UPPER(name) = ?1", [&r.group], |x| x.get(0)).optional().map_err(storage)?;
                Some(match found {
                    Some(id) => id,
                    None => {
                        tx.execute("INSERT INTO groups (name, profit_margin) VALUES (?1, 0)", [&r.group]).map_err(storage)?;
                        tx.last_insert_rowid()
                    }
                })
            } else {
                None
            };
            let existing: Option<(i64, bool)> = tx
                .query_row(
                    "SELECT id, alias_group_id IS NOT NULL OR variant_group_id IS NOT NULL OR IFNULL(is_case, 0) = 1
                            OR EXISTS (SELECT 1 FROM products c WHERE c.case_product_id = p.id)
                       FROM products p WHERE barcode = ?1",
                    [&r.barcode],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .optional()
                .map_err(storage)?;

            let mut cols: Vec<(&str, Value)> = Vec::new();
            if o.discounts {
                for (tier, q, p) in [(r.tiers[0], "inline_discount1_qty", "inline_discount1_pct"), (r.tiers[1], "inline_discount2_qty", "inline_discount2_pct")] {
                    if let Some((qty, pct)) = tier {
                        cols.push((q, Value::Integer(qty as i64)));
                        cols.push((p, Value::Real(pct)));
                    }
                }
            }
            if let Some(g) = group {
                cols.push(("group_id", Value::Integer(g)));
            }
            match existing {
                Some(_) if !o.update => sum.skipped += 1,
                None if !o.create => sum.skipped += 1,
                Some((id, linked)) => {
                    if !o.keep_names {
                        cols.push(("name", Value::Text(r.name.clone())));
                    }
                    if linked {
                        sum.linked += 1;
                    } else {
                        if o.price {
                            cols.push(("selling_price", Value::Real(price)));
                        }
                        if o.cost && r.cost_cents > 0 {
                            cols.push(("cost", Value::Real(cost)));
                        }
                    }
                    if o.gct {
                        cols.push(("gct_applicable", Value::Integer(r.gct.into())));
                    }
                    if !cols.is_empty() {
                        let set: Vec<String> = cols.iter().map(|c| format!("{} = ?", c.0)).collect();
                        let values = cols.into_iter().map(|c| c.1).chain([Value::Integer(id)]);
                        tx.execute(&format!("UPDATE products SET {} WHERE id = ?", set.join(", ")), params_from_iter(values)).map_err(storage)?;
                    }
                    sum.updated += 1;
                }
                None => {
                    // stock is only ever set on new products, so importing twice can't double it
                    let stock = if o.stock && r.quantity > 0.0 { r.quantity } else { 0.0 };
                    cols.extend([
                        ("barcode", Value::Text(r.barcode.clone())),
                        ("name", Value::Text(r.name.clone())),
                        ("selling_price", Value::Real(price)),
                        ("cost", Value::Real(cost)),
                        ("gct_applicable", Value::Integer(r.gct.into())),
                        ("stock", Value::Real(stock)),
                    ]);
                    let names: Vec<&str> = cols.iter().map(|c| c.0).collect();
                    let marks = vec!["?"; names.len()].join(", ");
                    let sql = format!("INSERT INTO products ({}) VALUES ({marks})", names.join(", "));
                    tx.execute(&sql, params_from_iter(cols.into_iter().map(|c| c.1))).map_err(storage)?;
                    if stock > 0.0 {
                        tx.execute(
                            "INSERT INTO stock_adjustments (product_id, qty_change, reason) VALUES (?1, ?2, 'DBF import')",
                            (tx.last_insert_rowid(), stock),
                        )
                        .map_err(storage)?;
                    }
                    sum.created += 1;
                }
            }
        }
        if commit {
            tx.commit().map_err(storage)?;
        }
        Ok(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_writes_nothing_and_an_import_can_be_repeated() {
        let db = ProductsDb::open(":memory:").unwrap();
        let row = DbfRow { name: "JUICE".into(), barcode: "1".into(), price_cents: 56200, shelf_cents: 64630, gct: true, group: "F1".into(), quantity: 5.0, tiers: [Some((3.0, 4.0)), None], ..Default::default() };
        let o = ImportOptions { create: true, update: true, keep_names: false, price: true, keep_shelf_price: true, cost: true, gct: true, groups: true, discounts: true, stock: true, gct_rate: 0.165 };
        let rows = [row];
        assert_eq!(db.import_dbf(&rows, o, false).unwrap().created, 1);
        let count = |sql: &str| db.with_conn(|c| c.query_row(sql, [], |r| r.get::<_, f64>(0)).unwrap());
        assert_eq!(count("SELECT COUNT(*) FROM products"), 0.0);
        let done = db.import_dbf(&rows, o, true).unwrap();
        assert_eq!((done.created, done.price_differs), (1, 1));
        assert_eq!(db.import_dbf(&rows, o, true).unwrap().updated, 1);
        assert_eq!(count("SELECT selling_price FROM products"), 554.76);
        assert_eq!(count("SELECT stock FROM products"), 5.0);
    }
}
