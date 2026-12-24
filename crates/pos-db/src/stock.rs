//! Stock storage: lists, adjustments and history, on `products.db`.

use pos_core::{
    catalog::{ListPage, ListQuery},
    product_edit::ProductError,
    quantity::clean_qty,
    repo::StorageError,
    stock::{CaseOf, History, HistoryRow, Inside, PoolRow, StockChange, StockFilter, StockRepository, StockRow, StockSummary},
};
use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension};

use crate::{
    products::{like_literal, search_clause, ProductsDb},
    storage,
};

const PRODUCT_JOINS: &str = "
    FROM products p
    LEFT JOIN groups         g  ON g.id  = p.group_id
    LEFT JOIN alias_groups   ag ON ag.id = p.alias_group_id
    LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id";

fn stock_row(r: &rusqlite::Row) -> rusqlite::Result<StockRow> {
    let is_case: bool = r.get(6)?;
    let case = if is_case {
        let inside = match (r.get::<_, Option<i64>>(8)?, r.get::<_, Option<i64>>(9)?) {
            (Some(group), _) => Some(Inside::Pool(group)),
            (None, Some(single)) => Some(Inside::Product(single)),
            (None, None) => None,
        };
        Some(CaseOf { size: clean_qty(r.get::<_, Option<f64>>(7)?.unwrap_or(0.0)), inside })
    } else {
        None
    };
    Ok(StockRow {
        id: r.get(0)?,
        name: r.get(1)?,
        group: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
        stock: r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
        shared_with: r.get(4)?,
        unit: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        sizes: Vec::new(),
        case,
    })
}

// A case has no stock of its own: it shows that of the group or single inside it.
const SELECT_ROW: &str = "SELECT p.id, p.name, g.name,
    CASE WHEN p.is_case = 1 THEN COALESCE(
        (SELECT stock FROM variant_groups WHERE id = p.case_variant_group_id),
        (SELECT COALESCE(v.stock, s.stock) FROM products s LEFT JOIN variant_groups v ON v.id = s.variant_group_id WHERE s.id = p.case_product_id))
    ELSE COALESCE(vg.stock, p.stock) END,
    vg.name, p.sold_by, p.is_case, p.case_qty, p.case_variant_group_id, p.case_product_id";

/// The sizes of the cases that draw on one stock: a single's, or a variant group's (cases of the
/// group itself and cases of any of its members). Smallest first.
fn case_sizes(conn: &Connection, product_id: Option<i64>, group_id: Option<i64>) -> Result<Vec<f64>, StorageError> {
    let group_id = match (group_id, product_id) {
        (Some(g), _) => Some(g),
        (None, Some(p)) => conn.query_row("SELECT variant_group_id FROM products WHERE id = ?1", [p], |r| r.get(0)).optional().map_err(storage)?.flatten(),
        (None, None) => None,
    };
    let (cond, id) = match group_id {
        Some(g) => ("(case_variant_group_id = ?1 OR case_product_id IN (SELECT id FROM products WHERE variant_group_id = ?1))", g),
        None => ("case_product_id = ?1", product_id.unwrap_or(0)),
    };
    let mut stmt = conn
        .prepare(&format!("SELECT DISTINCT case_qty FROM products WHERE is_case = 1 AND case_qty > 0 AND {cond} ORDER BY case_qty"))
        .map_err(storage)?;
    let sizes = stmt.query_map([id], |r| r.get::<_, f64>(0)).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
    Ok(sizes.into_iter().map(clean_qty).collect())
}

fn with_sizes(conn: &Connection, mut row: StockRow) -> Result<StockRow, StorageError> {
    if row.case.is_none() {
        row.sizes = case_sizes(conn, Some(row.id), None)?;
    }
    Ok(row)
}

/// Reason text kept with the history: trimmed, never empty, short.
fn clean_reason(reason: &str) -> String {
    let r: String = reason.trim().chars().take(60).collect();
    if r.is_empty() { "Other".to_string() } else { r }
}

/// Changes a variant group's pool by `delta` (it may go below 0: oversold) and logs the change.
/// Stock is kept to three decimals (`ROUND(x, 3)`), so 0.1 taken three times leaves 0.7, not 0.7000000000000001.
fn adjust_pool_tx(conn: &Connection, group_id: i64, delta: f64, reason: &str, user_id: Option<i64>) -> Result<StockChange, ProductError> {
    let delta = clean_qty(delta);
    let (name, before): (String, f64) = conn
        .query_row("SELECT name, stock FROM variant_groups WHERE id = ?1", [group_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(storage)?
        .ok_or(ProductError::NotFound)?;
    let before = clean_qty(before);
    let after = clean_qty(before + delta);
    let applied = delta;
    if applied != 0.0 {
        // in one statement, so two tills changing the same pool never overwrite each other
        conn.execute("UPDATE variant_groups SET stock = ROUND(stock + ?1, 3) WHERE id = ?2", params![applied, group_id]).map_err(storage)?;
        conn.execute(
            "INSERT INTO stock_adjustments (variant_group_id, qty_change, reason, adjusted_by) VALUES (?1, ?2, ?3, ?4)",
            params![group_id, applied, clean_reason(reason), user_id],
        )
        .map_err(storage)?;
    }
    Ok(StockChange { before, after, applied, shared_with: Some(name) })
}

fn history_of(conn: &Connection, column: &str, id: i64, title: String, limit: u32) -> Result<History, StorageError> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT qty_change, reason, adjusted_by, adjusted_at FROM stock_adjustments
             WHERE {column} = ?1 ORDER BY adjusted_at DESC, id DESC LIMIT ?2"
        ))
        .map_err(storage)?;
    let rows = stmt
        .query_map(params![id, limit], |r| Ok(HistoryRow { change: r.get::<_, f64>(0)?, reason: r.get(1)?, by: r.get(2)?, at: r.get(3)? }))
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(History { title, rows })
}

impl StockRepository for ProductsDb {
    fn stock_summary(&self, threshold: i64) -> Result<StockSummary, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        // products that carry their own stock; variant-group members are covered by their group's pool
        let (out, low): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(stock <= 0), 0), COALESCE(SUM(stock > 0 AND stock <= ?1), 0)
                 FROM products WHERE is_case = 0 AND variant_group_id IS NULL",
                [threshold],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(storage)?;
        let names = |sql: &str| -> Result<Vec<String>, StorageError> {
            let mut stmt = conn.prepare(sql).map_err(storage)?;
            let rows = stmt.query_map([threshold], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
            Ok(rows)
        };
        let examples = names(
            "SELECT name FROM products WHERE is_case = 0 AND variant_group_id IS NULL AND stock <= ?1
             ORDER BY stock, name COLLATE NOCASE LIMIT 4",
        )?;
        let pools_low: i64 = conn
            .query_row("SELECT COUNT(*) FROM variant_groups WHERE stock <= ?1", [threshold], |r| r.get(0))
            .map_err(storage)?;
        let pool_examples = names("SELECT name FROM variant_groups WHERE stock <= ?1 ORDER BY stock, name COLLATE NOCASE LIMIT 2")?;
        Ok(StockSummary { out: out as u64, low: low as u64, examples, pools_low: pools_low as u64, pool_examples })
    }

    fn stock_list(&self, filter: StockFilter, threshold: i64, q: &ListQuery) -> Result<ListPage<StockRow>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        // All: every product that isn't a case (a variant member shows its group's stock).
        // Low / Out: products with their own stock; their groups' pools have their own list.
        let (cond, order, mut params): (&str, &str, Vec<Value>) = match filter {
            // a search also finds cases, so one can be picked (or scanned) to adjust what is inside
            StockFilter::All => (if q.search.trim().is_empty() { "p.is_case = 0" } else { "1" }, "p.name COLLATE NOCASE, p.id", Vec::new()),
            StockFilter::Low => (
                "p.is_case = 0 AND p.variant_group_id IS NULL AND p.stock > 0 AND p.stock <= ?",
                "p.stock, p.name COLLATE NOCASE, p.id",
                vec![Value::Integer(threshold)],
            ),
            StockFilter::Out => ("p.is_case = 0 AND p.variant_group_id IS NULL AND p.stock <= 0", "p.name COLLATE NOCASE, p.id", Vec::new()),
        };
        let mut where_sql = format!(" WHERE {cond}");
        if !q.search.trim().is_empty() {
            let (frag, p) = search_clause(&conn, q.search.trim());
            where_sql.push_str(&frag);
            params.extend(p);
        }
        let total: i64 = conn
            .query_row(&format!("SELECT COUNT(*){PRODUCT_JOINS}{where_sql}"), params_from_iter(params.iter()), |r| r.get(0))
            .map_err(storage)?;
        let mut page_params = params;
        page_params.push(Value::Integer(q.limit as i64));
        page_params.push(Value::Integer(q.offset as i64));
        let mut stmt = conn
            .prepare(&format!("{SELECT_ROW}{PRODUCT_JOINS}{where_sql} ORDER BY {order} LIMIT ? OFFSET ?"))
            .map_err(storage)?;
        let rows = stmt
            .query_map(params_from_iter(page_params.iter()), stock_row)
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let rows = rows.into_iter().map(|r| with_sizes(&conn, r)).collect::<Result<Vec<_>, _>>()?;
        Ok(ListPage { rows, total: total.max(0) as u64 })
    }

    fn pool_list(&self, q: &ListQuery) -> Result<ListPage<PoolRow>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let like = like_literal(q.search.trim());
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM variant_groups WHERE name LIKE ?1 ESCAPE '\\'", [&like], |r| r.get(0))
            .map_err(storage)?;
        let mut stmt = conn
            .prepare("SELECT id, name, stock, (SELECT sold_by FROM products WHERE variant_group_id = variant_groups.id LIMIT 1) FROM variant_groups WHERE name LIKE ?1 ESCAPE '\\' ORDER BY name COLLATE NOCASE LIMIT ?2 OFFSET ?3")
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![like, q.limit, q.offset], |r| Ok(PoolRow { id: r.get(0)?, name: r.get(1)?, stock: r.get::<_, f64>(2)?, unit: r.get::<_, Option<String>>(3)?.unwrap_or_default(), sizes: Vec::new() }))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let rows = rows
            .into_iter()
            .map(|p| case_sizes(&conn, None, Some(p.id)).map(|sizes| PoolRow { sizes, ..p }))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ListPage { rows, total: total.max(0) as u64 })
    }

    fn stock_of(&self, product_id: i64) -> Result<Option<StockRow>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let row = conn.query_row(&format!("{SELECT_ROW}{PRODUCT_JOINS} WHERE p.id = ?1"), [product_id], stock_row).optional().map_err(storage)?;
        row.map(|r| with_sizes(&conn, r)).transpose()
    }

    fn pool_of(&self, group_id: i64) -> Result<Option<PoolRow>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let row = conn
            .query_row("SELECT id, name, stock, (SELECT sold_by FROM products WHERE variant_group_id = variant_groups.id LIMIT 1) FROM variant_groups WHERE id = ?1", [group_id], |r| {
                Ok(PoolRow { id: r.get(0)?, name: r.get(1)?, stock: r.get::<_, f64>(2)?, unit: r.get::<_, Option<String>>(3)?.unwrap_or_default(), sizes: Vec::new() })
            })
            .optional()
            .map_err(storage)?;
        row.map(|p| case_sizes(&conn, None, Some(p.id)).map(|sizes| PoolRow { sizes, ..p })).transpose()
    }

    fn stock_changes_by(&self, user_id: i64) -> Result<u64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT COUNT(*) FROM stock_adjustments WHERE adjusted_by = ?1", [user_id], |r| r.get::<_, i64>(0)).map(|n| n as u64).map_err(storage)
    }

    fn adjust_product(&self, product_id: i64, delta: f64, reason: &str, user_id: Option<i64>) -> Result<StockChange, ProductError> {
        let delta = clean_qty(delta);
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        let (group, before): (Option<i64>, f64) = tx
            .query_row("SELECT variant_group_id, stock FROM products WHERE id = ?1", [product_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(storage)?
            .ok_or(ProductError::NotFound)?;
        let change = match group {
            // flavours and scents share one pool: it is the group's stock that moves
            Some(g) => adjust_pool_tx(&tx, g, delta, reason, user_id)?,
            None => {
                let before = clean_qty(before);
                let after = clean_qty(before + delta);
                let applied = delta;
                if applied != 0.0 {
                    tx.execute(
                        "UPDATE products SET stock = ROUND(stock + ?1, 3), updated_at = datetime('now', 'localtime') WHERE id = ?2",
                        params![applied, product_id],
                    )
                    .map_err(storage)?;
                    tx.execute(
                        "INSERT INTO stock_adjustments (product_id, qty_change, reason, adjusted_by) VALUES (?1, ?2, ?3, ?4)",
                        params![product_id, applied, clean_reason(reason), user_id],
                    )
                    .map_err(storage)?;
                }
                StockChange { before, after, applied, shared_with: None }
            }
        };
        tx.commit().map_err(storage)?;
        Ok(change)
    }

    fn adjust_pool(&self, group_id: i64, delta: f64, reason: &str, user_id: Option<i64>) -> Result<StockChange, ProductError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        let change = adjust_pool_tx(&tx, group_id, delta, reason, user_id)?;
        tx.commit().map_err(storage)?;
        Ok(change)
    }

    fn product_history(&self, product_id: i64, limit: u32) -> Result<History, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let row: Option<(String, Option<i64>, Option<String>)> = conn
            .query_row(
                "SELECT p.name, p.variant_group_id, vg.name FROM products p LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id WHERE p.id = ?1",
                [product_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(storage)?;
        match row {
            None => Ok(History { title: String::new(), rows: Vec::new() }),
            // a member's stock is the group's, so the group's history is the one that explains it
            Some((name, Some(g), Some(group))) => history_of(&conn, "variant_group_id", g, format!("{name} · shared with {group}"), limit),
            Some((name, _, _)) => history_of(&conn, "product_id", product_id, name, limit),
        }
    }

    fn pool_history(&self, group_id: i64, limit: u32) -> Result<History, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let name: Option<String> = conn.query_row("SELECT name FROM variant_groups WHERE id = ?1", [group_id], |r| r.get(0)).optional().map_err(storage)?;
        history_of(&conn, "variant_group_id", group_id, name.unwrap_or_default(), limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pos_core::{product::ProductRepository, product_edit::{GroupKind, ProductWrite}};

    fn write(barcode: &str, name: &str) -> ProductWrite {
        ProductWrite {
            sold_by: Default::default(),
            barcode: barcode.into(), name: name.into(), cost_cents: 100, price_cents: 150, group_id: None,
            alias_group_id: None, variant_group_id: None, gct: true, discounts: Default::default(), case: None,
        }
    }

    fn page(search: &str, limit: u32, offset: u32) -> ListQuery {
        ListQuery { search: search.into(), limit, offset }
    }

    fn names(p: &ListPage<StockRow>) -> Vec<&str> {
        p.rows.iter().map(|r| r.name.as_str()).collect()
    }

    /// COLA 3, WATER 0, MILK 12, BREAD 40, and CHIPS BBQ / CHIPS SALT sharing a pool of 4.
    fn shop() -> (ProductsDb, i64, i64) {
        let db = ProductsDb::open_in_memory().unwrap();
        for (b, n, s) in [("1", "COLA", 3), ("2", "WATER", 0), ("3", "MILK", 12), ("4", "BREAD", 40)] {
            let id = db.add(&write(b, n), 0.10).unwrap();
            db.with_conn(|c| c.execute("UPDATE products SET stock = ?1 WHERE id = ?2", [s, id])).unwrap();
        }
        let g = db.create_price_group(GroupKind::Variant, "CHIPS").unwrap().id;
        let mut a = write("5", "CHIPS BBQ");
        a.variant_group_id = Some(g);
        let bbq = db.add(&a, 0.10).unwrap();
        let mut b = write("6", "CHIPS SALT");
        b.variant_group_id = Some(g);
        db.add(&b, 0.10).unwrap();
        db.with_conn(|c| c.execute("UPDATE variant_groups SET stock = 4 WHERE id = ?1", [g])).unwrap();
        (db, bbq, g)
    }

    #[test]
    fn the_three_lists_and_the_summary_follow_the_threshold() {
        let (db, _, _) = shop();
        let all = db.stock_list(StockFilter::All, 5, &page("", 50, 0)).unwrap();
        assert_eq!(names(&all), ["BREAD", "CHIPS BBQ", "CHIPS SALT", "COLA", "MILK", "WATER"]);
        assert_eq!(all.rows[1].stock, 4.0, "a variant member shows the shared pool");
        assert_eq!(all.rows[1].shared_with.as_deref(), Some("CHIPS"));
        let low = db.stock_list(StockFilter::Low, 5, &page("", 50, 0)).unwrap();
        assert_eq!(names(&low), ["COLA"], "1 to 5; WATER is out, the chips are covered by their pool");
        assert_eq!(names(&db.stock_list(StockFilter::Out, 5, &page("", 50, 0)).unwrap()), ["WATER"]);
        assert_eq!(names(&db.stock_list(StockFilter::Low, 12, &page("", 50, 0)).unwrap()), ["COLA", "MILK"], "emptiest first");
        let s = db.stock_summary(5).unwrap();
        assert_eq!((s.out, s.low, s.pools_low), (1, 1, 1));
        assert_eq!(s.examples, ["WATER", "COLA"]);
        assert_eq!(s.pool_examples, ["CHIPS"]);
        assert!(s.alert_text(5).unwrap().contains("Variant groups low: CHIPS"));
    }

    #[test]
    fn lists_page_and_search() {
        let (db, _, _) = shop();
        let p = db.stock_list(StockFilter::All, 5, &page("", 2, 2)).unwrap();
        assert_eq!((names(&p), p.total), (vec!["CHIPS SALT", "COLA"], 6));
        assert_eq!(names(&db.stock_list(StockFilter::All, 5, &page("chips", 50, 0)).unwrap()), ["CHIPS BBQ", "CHIPS SALT"]);
        assert_eq!(names(&db.stock_list(StockFilter::All, 5, &page("4", 50, 0)).unwrap()), ["BREAD"], "search matches barcodes too");
        assert_eq!(db.stock_list(StockFilter::Out, 5, &page("cola", 50, 0)).unwrap().total, 0);
        let pools = db.pool_list(&page("chi", 20, 0)).unwrap();
        assert_eq!((pools.total, pools.rows[0].stock), (1, 4.0));
        assert_eq!(db.pool_of(pools.rows[0].id).unwrap().unwrap().name, "CHIPS");
        assert_eq!(db.pool_of(9999).unwrap(), None);
    }

    #[test]
    fn adding_and_removing_stock_is_logged_and_may_go_below_zero() {
        let (db, _, _) = shop();
        let cola = db.stock_list(StockFilter::All, 5, &page("cola", 5, 0)).unwrap().rows[0].id;
        let c = db.adjust_product(cola, 12.0, "Restock", Some(7)).unwrap();
        assert_eq!((c.before, c.after, c.applied), (3.0, 15.0, 12.0));
        // removing more than is there oversells: stock goes negative and the log says what was asked
        let c = db.adjust_product(cola, -40.0, "Damaged / Lost", Some(7)).unwrap();
        assert_eq!((c.before, c.after, c.applied), (15.0, -25.0, -40.0));
        assert_eq!(c.message(), "Removed 40. Stock is now -25 (oversold by 25).");
        // a delivery balances it again
        let c = db.adjust_product(cola, 30.0, "Restock", Some(7)).unwrap();
        assert_eq!((c.before, c.after), (-25.0, 5.0));
        let h = db.product_history(cola, 200).unwrap();
        assert_eq!(h.title, "COLA");
        assert_eq!(
            h.rows.iter().map(|r| (r.change, r.reason.as_str(), r.by)).collect::<Vec<_>>(),
            [(30.0, "Restock", Some(7)), (-40.0, "Damaged / Lost", Some(7)), (12.0, "Restock", Some(7))]
        );
        assert_eq!(db.stock_of(cola).unwrap().unwrap().stock, 5.0);
        assert_eq!(db.adjust_product(9999, 1.0, "Restock", None), Err(ProductError::NotFound));
    }

    #[test]
    fn oversold_products_count_as_out_and_come_first() {
        let (db, _, g) = shop();
        let water = db.stock_list(StockFilter::Out, 5, &page("water", 5, 0)).unwrap().rows[0].id;
        db.adjust_product(water, -2.0, "Correction", None).unwrap();
        db.adjust_pool(g, -9.0, "Correction", None).unwrap(); // pool 4 -> -5
        assert_eq!(names(&db.stock_list(StockFilter::Out, 5, &page("", 50, 0)).unwrap()), ["WATER"]);
        assert_eq!(db.stock_list(StockFilter::Low, 5, &page("", 50, 0)).unwrap().total, 1, "-2 is out, not low");
        let s = db.stock_summary(5).unwrap();
        assert_eq!((s.out, s.low, s.pools_low), (1, 1, 1));
        assert_eq!(s.examples, ["WATER", "COLA"], "the most oversold is listed first");
        assert_eq!(db.pool_of(g).unwrap().unwrap().stock, -5.0);
    }

    #[test]
    fn variant_members_move_the_shared_pool_and_share_its_history() {
        let (db, bbq, g) = shop();
        let salt = db.stock_list(StockFilter::All, 5, &page("salt", 5, 0)).unwrap().rows[0].id;
        let c = db.adjust_product(bbq, 20.0, "Restock", Some(1)).unwrap();
        assert_eq!((c.before, c.after, c.shared_with.as_deref()), (4.0, 24.0, Some("CHIPS")));
        assert_eq!(db.stock_of(salt).unwrap().unwrap().stock, 24.0, "the other flavour sees the same pool");
        db.adjust_product(salt, -4.0, "Correction", Some(2)).unwrap();
        assert_eq!(db.pool_list(&page("", 10, 0)).unwrap().rows[0].stock, 20.0);
        // either flavour's history is the pool's history
        let hb = db.product_history(bbq, 10).unwrap();
        let hs = db.product_history(salt, 10).unwrap();
        assert_eq!(hb.rows, hs.rows);
        assert_eq!(hb.title, "CHIPS BBQ · shared with CHIPS");
        assert_eq!(hb.rows.len(), 2);
        assert_eq!(db.pool_history(g, 10).unwrap().rows, hb.rows);
        // the pool itself can be adjusted directly
        let c = db.adjust_pool(g, -100.0, "Damaged / Lost", None).unwrap();
        assert_eq!((c.after, c.applied), (-80.0, -100.0));
        assert_eq!(db.adjust_pool(9999, 1.0, "Restock", None), Err(ProductError::NotFound));
    }

    #[test]
    fn empty_reasons_become_other_and_history_is_limited_newest_first() {
        let (db, _, _) = shop();
        let id = db.stock_list(StockFilter::All, 5, &page("milk", 5, 0)).unwrap().rows[0].id;
        for i in 1..=5 {
            db.adjust_product(id, f64::from(i), if i == 3 { "  " } else { "Restock" }, None).unwrap();
        }
        let h = db.product_history(id, 3).unwrap();
        assert_eq!(h.rows.iter().map(|r| r.change).collect::<Vec<_>>(), [5.0, 4.0, 3.0], "newest first, limited");
        assert_eq!(h.rows[2].reason, "Other");
    }

    #[test]
    fn user_names_for_the_history() {
        use pos_core::{repo::UserRepository, Role};
        let users = crate::UsersDb::open_in_memory().unwrap();
        let a = users.insert_user("JANE DOE", "JANE", "x", Role::Manager).unwrap();
        let b = users.insert_user("SAM", "SAM", "x", Role::Supervisor).unwrap();
        let mut names = users.full_names(&[a, b, 999]).unwrap();
        names.sort();
        assert_eq!(names, [(a, "JANE DOE".to_string()), (b, "SAM".to_string())]);
        assert!(users.full_names(&[]).unwrap().is_empty());
    }

    #[test]
    fn the_stock_lists_stay_fast_with_many_products() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.with_conn(|c| {
            c.execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60000)
                 INSERT INTO products (barcode, name, cost, selling_price, stock)
                 SELECT 'B' || i, 'ITEM ' || printf('%05d', i), 1.0, 1.25, i % 50 FROM n;",
            )
        })
        .unwrap();
        let started = std::time::Instant::now();
        let summary = db.stock_summary(5).unwrap();
        let low = db.stock_list(StockFilter::Low, 5, &page("", 50, 0)).unwrap();
        let all = db.stock_list(StockFilter::All, 5, &page("", 50, 100)).unwrap();
        let found = db.stock_list(StockFilter::All, 5, &page("item 0299", 50, 0)).unwrap();
        let elapsed = started.elapsed();
        assert_eq!((summary.out, low.total, all.total), (1200, 5 * 1200, 60_000));
        assert_eq!(found.rows.len(), 10);
        eprintln!("summary + three list pages over 60,000 products: {elapsed:?}");
        assert!(elapsed.as_millis() < 1000, "took {elapsed:?}");
    }

    #[test]
    fn stock_keeps_three_decimals_so_tenths_add_up_and_whole_numbers_stay_whole() {
        let (db, _, _) = shop();
        let id = db.stock_list(StockFilter::All, 5, &page("milk", 5, 0)).unwrap().rows[0].id; // MILK 12
        // 0.1 taken three times leaves 11.7, not 11.700000000000001
        for _ in 0..3 {
            db.adjust_product(id, -0.1, "Correction", None).unwrap();
        }
        assert_eq!(db.stock_of(id).unwrap().unwrap().stock, 11.7);
        let c = db.adjust_product(id, 0.3, "Correction", None).unwrap();
        assert_eq!((c.before, c.after, c.applied), (11.7, 12.0, 0.3));
        assert_eq!(c.message(), "Added 0.3. Stock is now 12.");
        // a half is a half, and the history keeps it
        let c = db.adjust_product(id, -12.5, "Damaged / Lost", None).unwrap();
        assert_eq!(c.after, -0.5);
        assert_eq!(c.message(), "Removed 12.5. Stock is now -0.5 (oversold by 0.5).");
        let h = db.product_history(id, 10).unwrap();
        assert_eq!(h.rows[0].change, -12.5);
        // more than three decimals are rounded to three, never stored
        db.adjust_product(id, 0.12345, "Correction", None).unwrap();
        assert_eq!(db.stock_of(id).unwrap().unwrap().stock, -0.377);
    }

    #[test]
    fn a_fractional_stock_a_python_till_left_behind_can_be_read_listed_and_adjusted() {
        // Python's ROUND(stock - 0.5, 3) leaves a REAL in the column: reading it must not fail
        let (db, _, g) = shop();
        let id = db.stock_list(StockFilter::All, 5, &page("bread", 5, 0)).unwrap().rows[0].id; // BREAD 40
        db.with_conn(|c| {
            c.execute("UPDATE products SET stock = 3.5 WHERE id = ?1", [id]).unwrap();
            c.execute("UPDATE variant_groups SET stock = 0.75 WHERE id = ?1", [g]).unwrap();
        });
        assert_eq!(db.stock_of(id).unwrap().unwrap().stock, 3.5);
        assert_eq!(db.pool_of(g).unwrap().unwrap().stock, 0.75);
        assert!(db.stock_list(StockFilter::All, 5, &page("", 50, 0)).unwrap().rows.iter().any(|r| r.stock == 3.5));
        // 3.5 is low (5 or fewer), 0.75 is a low pool: neither is "out"
        let low = db.stock_list(StockFilter::Low, 5, &page("", 50, 0)).unwrap();
        assert!(low.rows.iter().any(|r| r.id == id));
        let s = db.stock_summary(5).unwrap();
        assert_eq!(s.pools_low, 1);
        // whole-number adjustments on top of it keep the fraction
        let c = db.adjust_product(id, 2.0, "Restock", None).unwrap();
        assert_eq!((c.before, c.after), (3.5, 5.5));
        assert_eq!(db.adjust_pool(g, -1.0, "Correction", None).unwrap().after, -0.25);
        // and the number a whole stock is stored as is an integer again (no 12.0 in the column)
        let raw: String = db.with_conn(|c| c.query_row("SELECT typeof(stock) FROM products WHERE id = ?1", [id], |r| r.get(0)).unwrap());
        assert_eq!(raw, "real");
        db.adjust_product(id, 0.5, "Restock", None).unwrap(); // 6.0
        let raw: String = db.with_conn(|c| c.query_row("SELECT typeof(stock) FROM products WHERE id = ?1", [id], |r| r.get(0)).unwrap());
        assert_eq!(raw, "integer");
    }
}
