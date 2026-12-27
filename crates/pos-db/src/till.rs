//! What the cashier scans and searches: the product with its group's price and discounts, as the
//! Python `_PRODUCT_SELECT` resolves them.

use pos_core::{
    clean_code, fmt_qty, to_cents, DiscountSetting, SearchMode, SellItem, SlotSetting, SlotSource, StorageError, TillRepository,
};
use rusqlite::{params_from_iter, types::Value, Connection, OptionalExtension, Row};

use crate::{products::search_clause, storage, ProductsDb};

/// A mixed case with no discount of its own follows its group's.
const FOLLOW: &str = "(p.is_case = 1 AND p.case_variant_group_id IS NOT NULL \
    AND p.discount_level1_id IS NULL AND p.discount_level2_id IS NULL \
    AND p.inline_discount1_qty IS NULL AND p.inline_discount1_pct IS NULL \
    AND p.inline_discount2_qty IS NULL AND p.inline_discount2_pct IS NULL)";

fn select() -> String {
    let pick = |c: &str| format!("CASE WHEN {FOLLOW} THEN cvg.{c} ELSE COALESCE(vg.{c}, ag.{c}, p.{c}) END");
    // a product's dates only limit a rule that is its own, not a group's
    let dated = |n: u8, c: &str| {
        format!(
            "CASE WHEN {FOLLOW} OR COALESCE(vg.discount_level{n}_id, ag.discount_level{n}_id, vg.inline_discount{n}_qty, \
             ag.inline_discount{n}_qty) IS NOT NULL THEN NULL ELSE p.{c} END"
        )
    };
    let slot = |n: u8| {
        [
            pick(&format!("discount_level{n}_id")),
            pick(&format!("inline_discount{n}_qty")),
            pick(&format!("inline_discount{n}_pct")),
            dated(n, &format!("discount{n}_starts")),
            dated(n, &format!("discount{n}_ends")),
        ]
        .join(", ")
    };
    format!(
        "SELECT p.id, p.barcode, p.name, COALESCE(vg.selling_price, ag.selling_price, p.selling_price),
                p.gct_applicable, p.sold_by, p.is_case, p.case_qty, p.discount_stack, {}, {},
                CASE WHEN p.is_case = 0 THEN COALESCE(vg.stock, p.stock)
                     WHEN p.case_variant_group_id IS NOT NULL THEN cvg.stock
                     ELSE (SELECT COALESCE(sg.stock, s.stock) FROM products s
                           LEFT JOIN variant_groups sg ON sg.id = s.variant_group_id WHERE s.id = p.case_product_id) END,
                p.is_case = 0 AND EXISTS (SELECT 1 FROM products c WHERE c.is_case = 1
                     AND (c.case_product_id = p.id OR c.case_variant_group_id = p.variant_group_id))
         FROM products p
         LEFT JOIN alias_groups   ag  ON ag.id  = p.alias_group_id
         LEFT JOIN variant_groups vg  ON vg.id  = p.variant_group_id
         LEFT JOIN variant_groups cvg ON cvg.id = p.case_variant_group_id
         WHERE 1=1",
        slot(1),
        slot(2)
    )
}

fn read(r: &Row<'_>) -> rusqlite::Result<SellItem> {
    let slot = |at: usize| -> rusqlite::Result<Option<SlotSetting>> {
        let level: Option<i64> = r.get(at)?;
        let qty: Option<f64> = r.get(at + 1)?;
        let pct: Option<f64> = r.get(at + 2)?;
        let source = match (level, qty, pct) {
            (Some(id), _, _) => SlotSource::Level(id),
            (None, Some(q), Some(percent)) if q > 0.0 && percent > 0.0 => SlotSource::Custom { min_qty: q.ceil() as u32, percent },
            _ => return Ok(None),
        };
        Ok(Some(SlotSetting { source, starts: r.get(at + 3)?, ends: r.get(at + 4)? }))
    };
    let is_case = r.get::<_, i64>(6)? != 0;
    let unit: String = r.get::<_, Option<String>>(5)?.unwrap_or_default();
    let case_qty: Option<f64> = r.get(7)?;
    let stock = r.get::<_, Option<f64>>(19)?.unwrap_or(0.0);
    let pack_label = match (is_case, case_qty.filter(|q| *q > 0.0)) {
        (true, Some(q)) if unit.is_empty() => format!("CASE x{}", fmt_qty(q)),
        (true, Some(q)) => format!("CASE {} {unit}", fmt_qty(q)),
        (true, None) => "CASE".into(),
        _ if r.get::<_, bool>(20)? => "SINGLE".into(),
        _ => String::new(),
    };
    let sell_stock = match case_qty.filter(|q| is_case && *q > 0.0) {
        // rounded first, so float dust can't lose a whole case
        Some(q) => ((stock / q * 1e6).round() / 1e6).floor(),
        None => stock,
    };
    Ok(SellItem {
        id: r.get(0)?,
        barcode: r.get(1)?,
        name: r.get(2)?,
        price_cents: to_cents(r.get(3)?),
        gct: r.get::<_, i64>(4)? != 0,
        unit: if is_case { String::new() } else { unit },
        is_case,
        pack_label,
        discounts: DiscountSetting { stack: r.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0, slot1: slot(9)?, slot2: slot(14)? },
        sell_stock,
    })
}

fn one(conn: &Connection, column: &str, value: Value) -> Result<Option<SellItem>, StorageError> {
    conn.query_row(&format!("{} AND p.{column} = ?1", select()), [value], read).optional().map_err(storage)
}

impl TillRepository for ProductsDb {
    fn sell_item(&self, id: i64) -> Result<Option<SellItem>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        one(&conn, "id", Value::Integer(id))
    }

    fn till_search(&self, text: &str, mode: SearchMode, limit: u32) -> Result<(Option<SellItem>, Vec<SellItem>), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        if mode != SearchMode::Name {
            let exact = one(&conn, "barcode", Value::Text(clean_code(text)))?;
            if exact.is_some() || mode == SearchMode::Code {
                return Ok((exact, Vec::new()));
            }
        }
        let (mut sql, mut params) = (select(), Vec::new());
        let like = |t: &str| format!("%{}%", t.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        // every word, in any order: "cola 2l" finds "COLA CHERRY 2L"
        for word in text.split_whitespace() {
            let (frag, p) = search_clause(&conn, word);
            sql.push_str(&frag);
            params.extend(p);
            if mode == SearchMode::Name {
                sql.push_str(" AND LOWER(p.name || ' ' || IFNULL(ag.name,'') || ' ' || IFNULL(vg.name,'')) LIKE ? ESCAPE '\\'");
                params.push(Value::Text(like(word)));
            }
        }
        sql.push_str(" ORDER BY CASE WHEN LOWER(p.name) LIKE ? ESCAPE '\\' THEN 0 ELSE 1 END, p.name COLLATE NOCASE, p.is_case, p.id LIMIT ?");
        params.push(Value::Text(like(text.trim())[1..].to_string()));
        params.push(Value::Integer(limit.into()));
        let mut stmt = conn.prepare(&sql).map_err(storage)?;
        let found = stmt.query_map(params_from_iter(params.iter()), read).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        Ok((None, found))
    }
}

impl ProductsDb {
    /// Products for price tags (cases left out), by name: how many match, and one page of them.
    pub fn tag_page(&self, search: &str, offset: i64, limit: i64) -> Result<(i64, Vec<SellItem>), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let (mut filter, mut params) = (String::from(" AND p.is_case = 0"), Vec::new());
        for word in search.split_whitespace() {
            let (frag, p) = search_clause(&conn, word);
            filter.push_str(&frag);
            params.extend(p);
        }
        let sql = format!("{}{filter}", select());
        let count = conn
            .query_row(&format!("SELECT COUNT(*) FROM ({sql})"), params_from_iter(params.iter()), |r| r.get(0))
            .map_err(storage)?;
        params.push(Value::Integer(limit));
        params.push(Value::Integer(offset));
        let mut stmt = conn.prepare(&format!("{sql} ORDER BY p.name COLLATE NOCASE, p.id LIMIT ? OFFSET ?")).map_err(storage)?;
        let found = stmt.query_map(params_from_iter(params.iter()), read).map_err(storage)?.collect::<Result<_, _>>().map_err(storage)?;
        Ok((count, found))
    }
}
