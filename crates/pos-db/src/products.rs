//! `products.db`: the product list. Same file, tables and search behaviour as the Python app
//! (`core/db_products.py`), so either app can open the other's data folder.

use std::{path::Path, sync::Mutex};

use pos_core::{
    quantity::{clean_qty, SoldBy},
    case_pricing::{follows_unit, price_case, CaseLink, CaseSetting, Master, PriceMode, SingleMode, Unit},
    discount::{DiscountLevel, DiscountSetting, SlotSetting, SlotSource},
    money::to_cents,
    packaging::{JoinGroup, JoinPreview, PackInfo, Packaging, PackagingOutcome},
    product::{Membership, ProductPage, ProductQuery, ProductRepository, ProductRow},
    product_edit::{Group, GroupKind, GroupSync, PriceGroup, ProductDetail, ProductError, ProductWrite, UpdateOutcome},
    repo::StorageError,
};
use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension, Transaction};

use crate::{configure, storage};

const SCHEMA: &str = include_str!("products_schema.sql");
const FTS: &str = include_str!("products_fts.sql");

/// What the list shows: group values win over the product's own columns
/// (variant group, then alias group, then the product), exactly like `_PRODUCT_SELECT` in Python.
const LIST_SELECT: &str = "
    SELECT p.id, p.barcode, p.name, g.name,
           COALESCE(vg.cost, ag.cost, p.cost),
           COALESCE(vg.selling_price, ag.selling_price, p.selling_price),
           COALESCE(vg.stock, p.stock),
           p.gct_applicable, p.is_case, ag.name, vg.name
    FROM   products p
    LEFT   JOIN groups         g  ON g.id  = p.group_id
    LEFT   JOIN alias_groups   ag ON ag.id = p.alias_group_id
    LEFT   JOIN variant_groups vg ON vg.id = p.variant_group_id
    WHERE  1=1";

const COUNT_SELECT: &str = "
    SELECT COUNT(*) FROM products p
    LEFT JOIN alias_groups   ag ON ag.id = p.alias_group_id
    LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id
    WHERE 1=1";

/// One row of `LIST_SELECT` as a `ProductRow`.
fn product_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProductRow> {
    let alias: Option<String> = r.get(9)?;
    let variant: Option<String> = r.get(10)?;
    let membership = match (variant, alias, r.get::<_, i64>(8)? != 0) {
        (Some(v), _, _) => Membership::Variant(v),
        (None, Some(a), _) => Membership::Alias(a),
        (None, None, true) => Membership::Case,
        _ => Membership::Standalone,
    };
    Ok(ProductRow {
        id: r.get(0)?,
        barcode: r.get(1)?,
        name: r.get(2)?,
        group_name: r.get(3)?,
        cost_cents: to_cents(r.get::<_, f64>(4)?),
        price_cents: to_cents(r.get::<_, f64>(5)?),
        stock: r.get(6)?,
        gct: r.get::<_, i64>(7)? != 0,
        membership,
    })
}

pub struct ProductsDb {
    pub(crate) conn: Mutex<Connection>,
}

impl ProductsDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::init(Connection::open(path).map_err(storage)?)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::init(Connection::open_in_memory().map_err(storage)?)
    }

    fn init(conn: Connection) -> Result<Self, StorageError> {
        configure(&conn)?;
        conn.execute_batch(SCHEMA).map_err(storage)?;
        conn.execute_batch(crate::owed::APPLIED_SCHEMA).map_err(storage)?;
        migrate(&conn)?;
        setup_fts(&conn);
        Ok(Self { conn: Mutex::new(conn) })
    }

    #[cfg(test)]
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        f(&self.conn.lock().unwrap())
    }
}

/// Creates the search index when this SQLite can (needs FTS5 with the trigram tokenizer);
/// otherwise search silently uses LIKE, which gives the same results more slowly.
fn setup_fts(conn: &Connection) {
    let existed = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE name = 'products_fts'", [], |_| Ok(()))
        .is_ok();
    if conn.execute_batch(FTS).is_err() {
        return;
    }
    if !existed {
        // First time on a database that already has rows: index them.
        let _ = conn.execute("INSERT INTO products_fts(products_fts) VALUES ('rebuild')", []);
    }
}

/// Columns the Rust app adds to `products` (all optional, so the Python app keeps working on the
/// same file: it names the columns it uses and ignores the rest).
const EXTRA_PRODUCT_COLUMNS: &[(&str, &str)] = &[
    ("discount1_starts", "TEXT DEFAULT NULL"),
    ("discount1_ends", "TEXT DEFAULT NULL"),
    ("discount2_starts", "TEXT DEFAULT NULL"),
    ("discount2_ends", "TEXT DEFAULT NULL"),
    ("discount_stack", "INTEGER NOT NULL DEFAULT 0"),
    // case pricing: NULL mode = markup (what the Python app does for every case)
    ("case_price_mode", "TEXT DEFAULT NULL"),
    ("pack_discount_pct", "REAL DEFAULT NULL"),
    // which side of a case/single pair sets the price (docs/packaging.md): NULL = the single does,
    // 'case' = the case does and the single follows it (cost / units, then a premium or a typed price)
    ("case_master", "TEXT DEFAULT NULL"),
    ("single_price_mode", "TEXT DEFAULT NULL"),
    ("single_premium_pct", "REAL DEFAULT NULL"),
    // "Sold by": NULL = each, "lb" or "kg" (the Python app adds the same column)
    ("sold_by", "TEXT DEFAULT NULL"),
];

/// A single, its cases and everyone in its alias or variant group are measured in the same unit;
/// these triggers keep that true whichever screen makes the change. Same names and text as Python's.
const UNIT_TRIGGERS: &str = "
CREATE TRIGGER IF NOT EXISTS unit_on_insert AFTER INSERT ON products
BEGIN
    UPDATE products SET sold_by = CASE
        WHEN NEW.case_product_id IS NOT NULL THEN (SELECT sold_by FROM products WHERE id = NEW.case_product_id)
        WHEN NEW.case_variant_group_id IS NOT NULL THEN
            (SELECT sold_by FROM products WHERE variant_group_id = NEW.case_variant_group_id LIMIT 1)
        WHEN EXISTS (SELECT 1 FROM products WHERE id != NEW.id AND variant_group_id = NEW.variant_group_id) THEN
            (SELECT sold_by FROM products WHERE id != NEW.id AND variant_group_id = NEW.variant_group_id LIMIT 1)
        WHEN EXISTS (SELECT 1 FROM products WHERE id != NEW.id AND alias_group_id = NEW.alias_group_id) THEN
            (SELECT sold_by FROM products WHERE id != NEW.id AND alias_group_id = NEW.alias_group_id LIMIT 1)
        ELSE NEW.sold_by END
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS unit_on_link AFTER UPDATE OF alias_group_id, variant_group_id, case_product_id, case_variant_group_id ON products
WHEN OLD.alias_group_id IS NOT NEW.alias_group_id OR OLD.variant_group_id IS NOT NEW.variant_group_id
  OR OLD.case_product_id IS NOT NEW.case_product_id OR OLD.case_variant_group_id IS NOT NEW.case_variant_group_id
BEGIN
    UPDATE products SET sold_by = CASE
        WHEN NEW.case_product_id IS NOT NULL THEN (SELECT sold_by FROM products WHERE id = NEW.case_product_id)
        WHEN NEW.case_variant_group_id IS NOT NULL THEN
            (SELECT sold_by FROM products WHERE variant_group_id = NEW.case_variant_group_id LIMIT 1)
        WHEN EXISTS (SELECT 1 FROM products WHERE id != NEW.id AND variant_group_id = NEW.variant_group_id) THEN
            (SELECT sold_by FROM products WHERE id != NEW.id AND variant_group_id = NEW.variant_group_id LIMIT 1)
        WHEN EXISTS (SELECT 1 FROM products WHERE id != NEW.id AND alias_group_id = NEW.alias_group_id) THEN
            (SELECT sold_by FROM products WHERE id != NEW.id AND alias_group_id = NEW.alias_group_id LIMIT 1)
        ELSE NEW.sold_by END
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS unit_on_change AFTER UPDATE OF sold_by ON products
WHEN OLD.sold_by IS NOT NEW.sold_by
BEGIN
    UPDATE products SET sold_by = NEW.sold_by
     WHERE variant_group_id = NEW.variant_group_id OR alias_group_id = NEW.alias_group_id
        OR case_variant_group_id = NEW.variant_group_id
        OR (NEW.is_case = 1 AND NEW.case_master = 'case'
            AND (id = NEW.case_product_id OR case_product_id = NEW.case_product_id));
    UPDATE products SET sold_by = NEW.sold_by
     WHERE case_product_id IN (SELECT id FROM products WHERE id = NEW.id
              OR variant_group_id = NEW.variant_group_id OR alias_group_id = NEW.alias_group_id);
END;
";

/// Adds the extra columns that are missing. Safe to run on every start.
fn migrate(conn: &Connection) -> Result<(), StorageError> {
    let have: Vec<String> = {
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('products')").map_err(storage)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        rows
    };
    for (name, ddl) in EXTRA_PRODUCT_COLUMNS {
        if !have.iter().any(|h| h == name) {
            conn.execute(&format!("ALTER TABLE products ADD COLUMN {name} {ddl}"), []).map_err(storage)?;
        }
    }
    // The Groups & Discounts page counts the products of each group and level it shows. Without
    // these indexes every count scans the whole products table.
    conn.execute_batch(UNIT_TRIGGERS).map_err(storage)?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_products_markup_group ON products(group_id);
         CREATE INDEX IF NOT EXISTS idx_products_discount1    ON products(discount_level1_id);
         CREATE INDEX IF NOT EXISTS idx_products_discount2    ON products(discount_level2_id);
         CREATE INDEX IF NOT EXISTS idx_products_stock        ON products(stock);",
    )
    .map_err(storage)?;
    Ok(())
}

fn fts_available(conn: &Connection) -> bool {
    conn.query_row("SELECT 1 FROM sqlite_master WHERE name = 'products_fts'", [], |_| Ok(())).is_ok()
}

/// `%text%` with LIKE wildcards in the text escaped, so a typed `%` or `_` matches itself
/// (the FTS path is literal too, and the two paths must agree).
pub(crate) fn like_literal(text: &str) -> String {
    format!("%{}%", text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

/// SQL starting with ` AND ` plus its parameters: a case-insensitive substring match on barcode,
/// name, alias-group name and variant-group name.
pub(crate) fn search_clause(conn: &Connection, search: &str) -> (String, Vec<Value>) {
    let text = search.to_lowercase();
    let like = like_literal(&text);
    if text.chars().count() >= 3 && fts_available(conn) {
        let phrase = format!("\"{}\"", text.replace('"', "\"\""));
        return (
            "
            AND p.id IN (
                SELECT rowid FROM products_fts WHERE products_fts MATCH ?
                UNION
                SELECT id FROM products WHERE alias_group_id IN
                    (SELECT id FROM alias_groups WHERE LOWER(name) LIKE ? ESCAPE '\\')
                UNION
                SELECT id FROM products WHERE variant_group_id IN
                    (SELECT id FROM variant_groups WHERE LOWER(name) LIKE ? ESCAPE '\\')
            )"
            .to_string(),
            vec![Value::Text(phrase), Value::Text(like.clone()), Value::Text(like)],
        );
    }
    // Short queries (trigram needs 3+ characters) or no FTS: scan with LIKE.
    (
        "
            AND (LOWER(p.barcode) LIKE ? ESCAPE '\\' OR LOWER(p.name) LIKE ? ESCAPE '\\'
                 OR LOWER(ag.name) LIKE ? ESCAPE '\\' OR LOWER(vg.name) LIKE ? ESCAPE '\\')"
            .to_string(),
        (0..4).map(|_| Value::Text(like.clone())).collect(),
    )
}

impl ProductRepository for ProductsDb {
    fn list(&self, q: &ProductQuery) -> Result<ProductPage, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let search = q.search.trim();
        let (frag, mut params) =
            if search.is_empty() { (String::new(), Vec::new()) } else { search_clause(&conn, search) };

        let total: i64 = conn
            .query_row(&format!("{COUNT_SELECT}{frag}"), params_from_iter(params.iter()), |r| r.get(0))
            .map_err(storage)?;

        // Same order as Python (name, ignoring case); the id keeps equal names in a stable order
        // so a product can't appear on two pages or be skipped between them.
        params.push(Value::Integer(q.limit as i64));
        params.push(Value::Integer(q.offset as i64));
        let sql = format!("{LIST_SELECT}{frag} ORDER BY p.name COLLATE NOCASE, p.id LIMIT ? OFFSET ?");
        let mut stmt = conn.prepare(&sql).map_err(storage)?;
        let rows = stmt
            .query_map(params_from_iter(params.iter()), product_row)
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;

        Ok(ProductPage { rows, total: total.max(0) as u64 })
    }

    fn get(&self, id: i64) -> Result<Option<ProductDetail>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        get_detail(&conn, id).map_err(storage)
    }

    fn groups(&self) -> Result<Vec<Group>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn.prepare("SELECT id, name, profit_margin FROM groups ORDER BY name").map_err(storage)?;
        let rows = stmt
            .query_map([], |r| Ok(Group { id: r.get(0)?, name: r.get(1)?, markup: r.get(2)? }))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(rows)
    }

    fn discount_levels(&self) -> Result<Vec<DiscountLevel>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare("SELECT id, name, min_qty, percent FROM discount_levels ORDER BY min_qty, id")
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |r| {
                // stored as a fraction (0.05 = 5 %); 4 decimals hides the float noise of x100
                let pct: f64 = r.get(3)?;
                Ok(DiscountLevel {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    min_qty: r.get::<_, i64>(2)?.max(1) as u32,
                    percent: (pct * 100.0 * 1e4).round() / 1e4,
                })
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(rows)
    }

    fn price_groups(&self, kind: GroupKind) -> Result<Vec<PriceGroup>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare(&format!("SELECT id, name, cost, selling_price FROM {} ORDER BY name", group_table(kind)))
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(PriceGroup { id: r.get(0)?, name: r.get(1)?, cost_cents: to_cents(r.get::<_, f64>(2)?), price_cents: to_cents(r.get::<_, f64>(3)?) })
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(rows)
    }

    fn create_price_group(&self, kind: GroupKind, name: &str) -> Result<PriceGroup, ProductError> {
        let name = name.trim().to_uppercase();
        if name.is_empty() {
            return Err(ProductError::Invalid("Enter a group name.".into()));
        }
        let conn = self.conn.lock().map_err(storage)?;
        let table = group_table(kind);
        let exists = conn
            .query_row(&format!("SELECT 1 FROM {table} WHERE name = ?1"), [&name], |_| Ok(()))
            .optional()
            .map_err(storage)?
            .is_some();
        if exists {
            return Err(ProductError::Invalid(format!("An {} group named \"{name}\" already exists.", kind.label())));
        }
        conn.execute(&format!("INSERT INTO {table} (name) VALUES (?1)"), [&name]).map_err(storage)?;
        Ok(PriceGroup { id: conn.last_insert_rowid(), name, cost_cents: 0, price_cents: 0 })
    }

    fn add(&self, p: &ProductWrite, case_profit_pct: f64) -> Result<i64, ProductError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        let id = add_tx(&tx, p, case_profit_pct)?;
        tx.commit().map_err(storage)?;
        Ok(id)
    }

    fn update(&self, id: i64, p: &ProductWrite, case_profit_pct: f64) -> Result<UpdateOutcome, ProductError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        let out = update_tx(&tx, id, p, case_profit_pct, false)?;
        tx.commit().map_err(storage)?;
        Ok(out)
    }

    fn save(&self, id: Option<i64>, p: &ProductWrite, packaging: Option<&Packaging>, case_profit_pct: f64) -> Result<PackagingOutcome, ProductError> {
        crate::packaging::save(self, id, p, packaging, case_profit_pct)
    }

    fn preview_join_group(&self, single_id: i64, group: (GroupKind, i64), join: &JoinGroup, case_profit_pct: f64) -> Result<JoinPreview, ProductError> {
        let conn = self.conn.lock().map_err(storage)?;
        crate::packaging::preview_join_group(&conn, single_id, group, join, case_profit_pct)
    }

    fn case_parent_candidates(&self, search: &str, exclude_id: Option<i64>, limit: u32) -> Result<Vec<ProductRow>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let search = search.trim();
        let (frag, mut params) = if search.is_empty() { (String::new(), Vec::new()) } else { search_clause(&conn, search) };
        params.push(Value::Integer(exclude_id.unwrap_or(-1)));
        params.push(Value::Integer(i64::from(limit)));
        let sql = format!("{LIST_SELECT}{frag} AND p.is_case = 0 AND p.id != ? ORDER BY p.name COLLATE NOCASE, p.id LIMIT ?");
        let mut stmt = conn.prepare(&sql).map_err(storage)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), product_row).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        Ok(rows)
    }

    fn barcode_exists(&self, barcode: &str) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT 1 FROM products WHERE barcode = ?1", [pos_core::clean_code(barcode)], |_| Ok(()))
            .optional()
            .map(|r| r.is_some())
            .map_err(storage)
    }

    fn barcode_owner(&self, barcode: &str) -> Result<Option<(i64, String)>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT id, name FROM products WHERE barcode = ?1", [pos_core::clean_code(barcode)], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(storage)
    }

    fn group_sold_by(&self, kind: GroupKind, id: i64) -> Result<Option<SoldBy>, StorageError> {
        let column = match kind {
            GroupKind::Alias => "alias_group_id",
            GroupKind::Variant => "variant_group_id",
        };
        let conn = self.conn.lock().map_err(storage)?;
        let unit: Option<Option<String>> = conn
            .query_row(&format!("SELECT sold_by FROM products WHERE {column} = ?1 LIMIT 1"), [id], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        Ok(unit.map(|u| SoldBy::from_column(u.as_deref())))
    }

    fn pack_info(&self, id: i64) -> Result<PackInfo, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        crate::packaging::pack_info(&conn, id)
    }

    fn delete(&self, id: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute("DELETE FROM products WHERE id = ?1", [id]).map(|n| n > 0).map_err(storage)
    }
}

/// Adds a product inside an open transaction (see `ProductRepository::add`).
pub(crate) fn add_tx(tx: &Transaction, p: &ProductWrite, case_profit_pct: f64) -> Result<i64, ProductError> {
    check_same_unit(tx, None, None, p)?;
    let mut p = p.clone();
    derive_case(tx, &mut p, case_profit_pct, None)?;
    tx.execute(
        "INSERT INTO products (barcode, name, cost, selling_price, group_id, alias_group_id, variant_group_id, gct_applicable,
                               discount_level1_id, inline_discount1_qty, inline_discount1_pct, discount1_starts, discount1_ends,
                               discount_level2_id, inline_discount2_qty, inline_discount2_pct, discount2_starts, discount2_ends,
                               discount_stack,
                               is_case, case_qty, case_product_id, case_variant_group_id, case_price_mode, pack_discount_pct,
                               case_master, single_price_mode, single_premium_pct, sold_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
        params_from_iter(product_values(&p)),
    )
    .map_err(|e| write_error(e, &p.barcode))?;
    let id = tx.last_insert_rowid();
    check_case_size(tx, id)?;
    // Joining a group that has no price yet: this product sets it.
    if let Some((kind, gid)) = target_group(&p) {
        if group_row(&tx, kind, gid).map_err(storage)?.is_some_and(|(_, cost)| cost == 0) {
            push_to_group(&tx, kind, gid, p.cost_cents, p.price_cents).map_err(storage)?;
        }
    }
    Ok(id)
}

/// Saves an edit inside an open transaction (see `ProductRepository::update`).
/// `allow_follower_group`: a single cut from a case may be put in a group (only by `JoinGroup`,
/// which hands the case over to the group in the same transaction).
pub(crate) fn update_tx(tx: &Transaction, id: i64, p: &ProductWrite, case_profit_pct: f64, allow_follower_group: bool) -> Result<UpdateOutcome, ProductError> {
    let before = get_detail(tx, id).map_err(storage)?.ok_or(ProductError::NotFound)?;
    // A single cut from a case takes its cost and price from the case, not from the form.
    let follows = crate::packaging::case_this_follows(tx, id)?;
    if let (Some((case_name, _)), Some(_)) = (&follows, target_group(p)) {
        let in_that_group = target_group(p).is_some_and(|(k, g)| match k {
            GroupKind::Alias => before.alias_group_id == Some(g),
            GroupKind::Variant => before.variant_group_id == Some(g),
        });
        if !allow_follower_group && !in_that_group {
            return Err(ProductError::Invalid(format!(
                "{} follows the case {case_name}, so it can't be put in an alias or variant group.",
                before.name
            )));
        }
    }
    let kept: Option<(f64, f64)> = match follows {
        Some(_) => tx
            .query_row("SELECT cost, selling_price FROM products WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(storage)?,
        None => None,
    };
    check_same_unit(tx, Some(id), Some(&before), p)?;
    let mut p = p.clone();
    derive_case(tx, &mut p, case_profit_pct, Some(id))?;
    let p = &p;
    tx.execute(
        "UPDATE products SET barcode = ?1, name = ?2, cost = ?3, selling_price = ?4, group_id = ?5,
                alias_group_id = ?6, variant_group_id = ?7, gct_applicable = ?8,
                discount_level1_id = ?9, inline_discount1_qty = ?10, inline_discount1_pct = ?11,
                discount1_starts = ?12, discount1_ends = ?13,
                discount_level2_id = ?14, inline_discount2_qty = ?15, inline_discount2_pct = ?16,
                discount2_starts = ?17, discount2_ends = ?18, discount_stack = ?19,
                is_case = ?20, case_qty = ?21, case_product_id = ?22, case_variant_group_id = ?23,
                case_price_mode = ?24, pack_discount_pct = ?25,
                case_master = ?26, single_price_mode = ?27, single_premium_pct = ?28, sold_by = ?29,
                updated_at = datetime('now', 'localtime')
         WHERE id = ?30",
        params_from_iter(product_values(p).into_iter().chain([Value::Integer(id)])),
    )
    .map_err(|e| write_error(e, &p.barcode))?;
    if let Some((cost, price)) = kept {
        // put back the exact numbers (the single's cost has four decimals; the form shows cents)
        tx.execute("UPDATE products SET cost = ?1, selling_price = ?2 WHERE id = ?3", params![cost, price, id]).map_err(storage)?;
    }

    check_case_size(tx, id)?;

    let mut out = UpdateOutcome::default();
    let cost_changed = before.cost_cents != p.cost_cents;

    // The group is authoritative: a member's changed cost (or markup group) is pushed up to it.
    // Joining a group instead leaves a priced group alone (the product follows it).
    if let Some((kind, gid)) = target_group(p) {
        if let Some((name, group_cost)) = group_row(tx, kind, gid).map_err(storage)? {
            let was_member = match kind {
                GroupKind::Alias => before.alias_group_id == Some(gid),
                GroupKind::Variant => before.variant_group_id == Some(gid),
            };
            let push = if was_member { cost_changed || before.group_id != p.group_id } else { group_cost == 0 };
            if push {
                push_to_group(tx, kind, gid, p.cost_cents, p.price_cents).map_err(storage)?;
                out.group_sync = Some(GroupSync { group_name: name, cost_cents: p.cost_cents, price_cents: p.price_cents });
                out.repriced_cases.extend(match kind {
                    GroupKind::Alias => cascade_alias_group(tx, gid, case_profit_pct),
                    GroupKind::Variant => cascade_variant_group(tx, gid, case_profit_pct),
                }?);
            }
        }
    }
    // A case: keep what is linked to it in step.
    if let Some(case) = &p.case {
        if let Some(CaseLink::Product(single)) = case.link {
            crate::packaging::check_pair(tx, Some(id), single, case.master)?;
            if case.master == Master::Case {
                out.repriced_single = crate::packaging::cascade_case_to_single(tx, id)?;
            }
        }
    }
    // A changed cost or price of a single product flows to the cases made of it. What counts is
    // the product's effective numbers after the save (a group member follows its group).
    if p.case.is_none() && follows_is_none(&kept) {
        let after = get_detail(tx, id).map_err(storage)?.ok_or(ProductError::NotFound)?;
        if before.cost_cents != after.cost_cents || before.price_cents != after.price_cents {
            let unit = Unit { cost_cents: after.cost_cents, price_cents: after.price_cents };
            for name in cascade_single(tx, id, unit, case_profit_pct)? {
                if !out.repriced_cases.contains(&name) {
                    out.repriced_cases.push(name);
                }
            }
        }
    }
    Ok(out)
}

fn follows_is_none(kept: &Option<(f64, f64)>) -> bool {
    kept.is_none()
}

fn opt_int(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::Integer)
}

fn opt_text(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| Value::Text(s.clone()))
}

/// The five columns of one discount tier, in the order the statements list them:
/// level id, inline min qty, inline percent, first day, last day. A named level and a custom
/// rule exclude each other (a "None" tier clears all five).
fn slot_values(slot: &Option<SlotSetting>) -> [Value; 5] {
    match slot {
        None => [Value::Null, Value::Null, Value::Null, Value::Null, Value::Null],
        Some(s) => {
            let (level, qty, pct) = match &s.source {
                SlotSource::Level(id) => (Value::Integer(*id), Value::Null, Value::Null),
                SlotSource::Custom { min_qty, percent } => (Value::Null, Value::Integer(*min_qty as i64), Value::Real(*percent)),
            };
            [level, qty, pct, opt_text(&s.starts), opt_text(&s.ends)]
        }
    }
}

fn read_slot(level: Option<i64>, qty: Option<i64>, pct: Option<f64>, starts: Option<String>, ends: Option<String>) -> Option<SlotSetting> {
    let source = match (level, qty, pct) {
        (Some(id), _, _) => SlotSource::Level(id),
        (None, Some(q), Some(p)) if q > 0 && p > 0.0 => SlotSource::Custom { min_qty: q as u32, percent: p },
        _ => return None,
    };
    Some(SlotSetting { source, starts, ends })
}

pub(crate) fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

pub(crate) fn group_table(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "alias_groups",
        GroupKind::Variant => "variant_groups",
    }
}

/// The alias or variant group a write puts the product in (never both; core refuses that).
pub(crate) fn target_group(p: &ProductWrite) -> Option<(GroupKind, i64)> {
    match (p.alias_group_id, p.variant_group_id) {
        (Some(g), _) => Some((GroupKind::Alias, g)),
        (None, Some(g)) => Some((GroupKind::Variant, g)),
        _ => None,
    }
}

/// (name, cost in cents) of a group.
pub(crate) fn group_row(conn: &Connection, kind: GroupKind, id: i64) -> rusqlite::Result<Option<(String, i64)>> {
    conn.query_row(&format!("SELECT name, cost FROM {} WHERE id = ?1", group_table(kind)), [id], |r| {
        Ok((r.get::<_, String>(0)?, to_cents(r.get::<_, f64>(1)?)))
    })
    .optional()
}

fn push_to_group(conn: &Connection, kind: GroupKind, id: i64, cost_cents: i64, price_cents: i64) -> rusqlite::Result<usize> {
    conn.execute(
        &format!("UPDATE {} SET cost = ?1, selling_price = ?2 WHERE id = ?3", group_table(kind)),
        params![dollars(cost_cents), dollars(price_cents), id],
    )
}

/// A product joining a group has to be measured the way the group already is.
fn check_same_unit(conn: &Connection, id: Option<i64>, before: Option<&ProductDetail>, p: &ProductWrite) -> Result<(), ProductError> {
    let joins = [
        ("alias_group_id", p.alias_group_id, before.and_then(|b| b.alias_group_id)),
        ("variant_group_id", p.variant_group_id, before.and_then(|b| b.variant_group_id)),
    ];
    for (column, new, old) in joins {
        let Some(gid) = new.filter(|g| Some(*g) != old) else { continue };
        let other: Option<Option<String>> = conn
            .query_row(&format!("SELECT sold_by FROM products WHERE {column} = ?1 AND id IS NOT ?2 LIMIT 1"), params![gid, id], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        if let Some(unit) = other.filter(|u| SoldBy::from_column(u.as_deref()) != p.sold_by) {
            return Err(ProductError::Invalid(format!(
                "That group is sold by {}. Set \"Sold by\" to match before adding this product.",
                unit.as_deref().unwrap_or("each")
            )));
        }
    }
    Ok(())
}

/// Pieces come in whole cases; only weighed goods can have 18.5 to a case.
pub(crate) fn check_case_size(conn: &Connection, id: i64) -> Result<(), ProductError> {
    let part: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM products WHERE id = ?1 AND is_case = 1 AND sold_by IS NULL AND case_qty != CAST(case_qty AS INTEGER))",
            [id],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if part {
        return Err(ProductError::Invalid("Units per case must be a whole number unless the item is sold by lb or kg.".into()));
    }
    Ok(())
}

/// `case_qty` is written as a whole number when it is one, as the Python app does.
pub(crate) fn units_value(units: f64) -> Value {
    let units = clean_qty(units);
    if units == units.trunc() { Value::Integer(units as i64) } else { Value::Real(units) }
}

pub(crate) fn units_from_column(units: Option<f64>) -> f64 {
    units.filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1.0)
}

/// A case item as stored, for repricing.
pub(crate) struct CaseRow {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) units: f64,
    pub(crate) mode: PriceMode,
    pub(crate) cost_cents: i64,
    pub(crate) price_cents: i64,
}

pub(crate) fn mode_from_columns(mode: Option<String>, pct: Option<f64>) -> PriceMode {
    match (mode.as_deref(), pct) {
        (Some("pack_discount"), Some(p)) => PriceMode::PackDiscount { percent: p },
        (Some("manual"), _) => PriceMode::Manual,
        _ => PriceMode::Markup,
    }
}

/// Recalculates one case from its single (see `price_case`). Returns whether anything changed.
pub(crate) fn reprice_case(conn: &Connection, row: &CaseRow, unit: Unit, profit_pct: f64) -> Result<bool, StorageError> {
    if !follows_unit(unit, row.mode) {
        return Ok(false);
    }
    let (cost, price) = price_case(row.cost_cents, row.price_cents, unit, row.units, row.mode, profit_pct);
    if (cost, price) == (row.cost_cents, row.price_cents) {
        return Ok(false);
    }
    conn.execute(
        "UPDATE products SET cost = ?1, selling_price = ?2, updated_at = datetime('now', 'localtime') WHERE id = ?3",
        params![dollars(cost), dollars(price), row.id],
    )
    .map_err(storage)?;
    Ok(true)
}

pub(crate) fn cases_where(conn: &Connection, filter: &str, arg: i64) -> Result<Vec<CaseRow>, StorageError> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT id, name, case_qty, case_price_mode, pack_discount_pct, cost, selling_price
             FROM products WHERE is_case = 1 AND COALESCE(case_master, 'single') <> 'case' AND {filter}"
        ))
        .map_err(storage)?;
    let rows = stmt
        .query_map([arg], |r| {
            Ok(CaseRow {
                id: r.get(0)?,
                name: r.get(1)?,
                units: units_from_column(r.get(2)?),
                mode: mode_from_columns(r.get(3)?, r.get(4)?),
                cost_cents: to_cents(r.get::<_, f64>(5)?),
                price_cents: to_cents(r.get::<_, f64>(6)?),
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

/// Every case product with what it is made of: (case, single product id, variant group id).
pub(crate) fn cases_where_all(conn: &Connection) -> Result<Vec<(CaseRow, Option<i64>, Option<i64>)>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, case_qty, case_price_mode, pack_discount_pct, cost, selling_price,
                    case_product_id, case_variant_group_id
             FROM products WHERE is_case = 1 AND COALESCE(case_master, 'single') <> 'case'",
        )
        .map_err(storage)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                CaseRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    units: units_from_column(r.get(2)?),
                    mode: mode_from_columns(r.get(3)?, r.get(4)?),
                    cost_cents: to_cents(r.get::<_, f64>(5)?),
                    price_cents: to_cents(r.get::<_, f64>(6)?),
                },
                r.get(7)?,
                r.get(8)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

pub(crate) fn group_unit(conn: &Connection, kind: GroupKind, gid: i64) -> Result<Unit, StorageError> {
    let unit = conn
        .query_row(&format!("SELECT cost, selling_price FROM {} WHERE id = ?1", group_table(kind)), [gid], |r| {
            Ok(Unit { cost_cents: to_cents(r.get::<_, f64>(0)?), price_cents: to_cents(r.get::<_, f64>(1)?) })
        })
        .optional()
        .map_err(storage)?;
    Ok(unit.unwrap_or(Unit { cost_cents: 0, price_cents: 0 }))
}

pub(crate) fn reprice_all(conn: &Connection, cases: Vec<CaseRow>, unit: Unit, pct: f64, names: &mut Vec<String>) -> Result<(), StorageError> {
    for c in cases {
        if reprice_case(conn, &c, unit, pct)? && !names.contains(&c.name) {
            names.push(c.name);
        }
    }
    Ok(())
}

/// Cases of the group's members follow the group's numbers (cascade_alias_group_to_cases).
pub(crate) fn cascade_alias_group(conn: &Connection, gid: i64, pct: f64) -> Result<Vec<String>, StorageError> {
    let unit = group_unit(conn, GroupKind::Alias, gid)?;
    let members: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM products WHERE alias_group_id = ?1").map_err(storage)?;
        let rows = stmt.query_map([gid], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        rows
    };
    let mut names = Vec::new();
    for m in members {
        reprice_all(conn, cases_where(conn, "case_product_id = ?1", m)?, unit, pct, &mut names)?;
    }
    Ok(names)
}

/// Cases linked to the variant group itself follow its numbers (cascade_variant_group_to_cases).
pub(crate) fn cascade_variant_group(conn: &Connection, gid: i64, pct: f64) -> Result<Vec<String>, StorageError> {
    let unit = group_unit(conn, GroupKind::Variant, gid)?;
    let mut names = Vec::new();
    reprice_all(conn, cases_where(conn, "case_variant_group_id = ?1", gid)?, unit, pct, &mut names)?;
    Ok(names)
}

/// Cases made of this single product follow its numbers (cascade_single_cost_to_cases).
pub(crate) fn cascade_single(conn: &Connection, product_id: i64, unit: Unit, pct: f64) -> Result<Vec<String>, StorageError> {
    let mut names = Vec::new();
    reprice_all(conn, cases_where(conn, "case_product_id = ?1", product_id)?, unit, pct, &mut names)?;
    Ok(names)
}

/// For a case linked to a single product or variant group, replaces the cost and price in `w`
/// with the ones worked out from that single right now (`price_cents` of a `Manual` case stays as
/// typed). A case linked to a product also takes that product's markup group. Unlinked cases keep
/// the typed numbers.
fn derive_case(conn: &Connection, w: &mut ProductWrite, pct: f64, own_id: Option<i64>) -> Result<(), ProductError> {
    let Some(case) = w.case.clone() else { return Ok(()) };
    if case.master == Master::Case {
        return Ok(()); // the shop types this case's cost and price; the single follows it
    }
    let Some(link) = case.link else { return Ok(()) };
    let unit = match link {
        CaseLink::Product(pid) => {
            if Some(pid) == own_id {
                return Err(ProductError::Invalid("A case can't be made of itself.".into()));
            }
            let parent = conn
                .query_row(
                    "SELECT COALESCE(vg.cost, ag.cost, p.cost), COALESCE(vg.selling_price, ag.selling_price, p.selling_price),
                            p.group_id, p.is_case
                     FROM products p
                     LEFT JOIN alias_groups   ag ON ag.id = p.alias_group_id
                     LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id
                     WHERE p.id = ?1",
                    [pid],
                    |r| Ok((to_cents(r.get::<_, f64>(0)?), to_cents(r.get::<_, f64>(1)?), r.get::<_, Option<i64>>(2)?, r.get::<_, i64>(3)? != 0)),
                )
                .optional()
                .map_err(storage)?;
            let Some((cost, price, group_id, is_case)) = parent else {
                return Err(ProductError::Invalid("The product this case is made of no longer exists.".into()));
            };
            if is_case {
                return Err(ProductError::Invalid("A case can't be made of another case.".into()));
            }
            crate::packaging::check_pair(conn, own_id, pid, Master::Single)?;
            w.group_id = group_id;
            Unit { cost_cents: cost, price_cents: price }
        }
        CaseLink::VariantGroup(gid) => {
            if group_row(conn, GroupKind::Variant, gid).map_err(storage)?.is_none() {
                return Err(ProductError::Invalid("The variant group this case is made of no longer exists.".into()));
            }
            group_unit(conn, GroupKind::Variant, gid)?
        }
    };
    let (cost, price) = price_case(w.cost_cents, w.price_cents, unit, case.units, case.mode, pct);
    w.cost_cents = cost;
    w.price_cents = price;
    Ok(())
}

/// The two discount tiers as written. A case of a variant group with no discount of its own
/// FOLLOWS the group's discount when all six discount columns are NULL; "custom, and none" is
/// stored as a zero rule (min qty 0, 0 %), exactly like the Python app, so the two can be told apart.
fn discount_slots(p: &ProductWrite) -> ([Value; 5], [Value; 5]) {
    let nulls = || [Value::Null, Value::Null, Value::Null, Value::Null, Value::Null];
    if let Some(c) = &p.case {
        if matches!(c.link, Some(CaseLink::VariantGroup(_))) {
            if p.discounts.slot1.is_none() && p.discounts.slot2.is_none() {
                // no discount of its own: either it follows the group's, or it is "custom, and none"
                return if c.follow_group_discount {
                    (nulls(), nulls())
                } else {
                    ([Value::Null, Value::Integer(0), Value::Real(0.0), Value::Null, Value::Null], nulls())
                };
            }
        }
    }
    (slot_values(&p.discounts.slot1), slot_values(&p.discounts.slot2))
}

/// The 29 values of `products` that the Rust app writes, in the order INSERT and UPDATE list them.
fn product_values(p: &ProductWrite) -> Vec<Value> {
    let mut v = vec![
        Value::Text(p.barcode.clone()),
        Value::Text(p.name.clone()),
        Value::Real(dollars(p.cost_cents)),
        Value::Real(dollars(p.price_cents)),
        opt_int(p.group_id),
        opt_int(p.alias_group_id),
        opt_int(p.variant_group_id),
        Value::Integer(p.gct as i64),
    ];
    let (slot1, slot2) = discount_slots(p);
    v.extend(slot1);
    v.extend(slot2);
    v.push(Value::Integer(p.discounts.stack as i64));
    v.extend(case_values(&p.case));
    v.push(p.sold_by.unit().map_or(Value::Null, |u| Value::Text(u.into())));
    v
}

/// is_case, case_qty, case_product_id, case_variant_group_id, case_price_mode, pack_discount_pct,
/// case_master, single_price_mode, single_premium_pct.
/// A markup case stores no mode (NULL), exactly like the cases the Python app writes.
fn case_values(case: &Option<CaseSetting>) -> [Value; 9] {
    let Some(c) = case else {
        return [Value::Integer(0), Value::Null, Value::Null, Value::Null, Value::Null, Value::Null, Value::Null, Value::Null, Value::Null];
    };
    let (product, group) = match c.link {
        Some(CaseLink::Product(id)) => (Value::Integer(id), Value::Null),
        Some(CaseLink::VariantGroup(id)) => (Value::Null, Value::Integer(id)),
        None => (Value::Null, Value::Null),
    };
    let (mode, pct) = match (c.master, c.mode) {
        (Master::Case, _) | (_, PriceMode::Markup) => (Value::Null, Value::Null),
        (_, PriceMode::PackDiscount { percent }) => (Value::Text("pack_discount".into()), Value::Real(percent)),
        (_, PriceMode::Manual) => (Value::Text("manual".into()), Value::Null),
    };
    let (master, single_mode, premium) = match (c.master, c.single_mode) {
        (Master::Single, _) => (Value::Null, Value::Null, Value::Null),
        (Master::Case, SingleMode::Follow { premium_pct }) => (Value::Text("case".into()), Value::Text("follow".into()), Value::Real(premium_pct)),
        (Master::Case, SingleMode::Manual) => (Value::Text("case".into()), Value::Text("manual".into()), Value::Null),
    };
    [Value::Integer(1), units_value(c.units), product, group, mode, pct, master, single_mode, premium]
}

pub(crate) fn single_mode_from_columns(mode: Option<String>, pct: Option<f64>) -> SingleMode {
    match mode.as_deref() {
        Some("manual") => SingleMode::Manual,
        _ => SingleMode::Follow { premium_pct: pct.unwrap_or(0.0) },
    }
}

/// A UNIQUE failure on the barcode becomes its own error so the form can say so.
pub(crate) fn write_error(e: rusqlite::Error, barcode: &str) -> ProductError {
    if let rusqlite::Error::SqliteFailure(f, msg) = &e {
        let unique_barcode = f.code == rusqlite::ErrorCode::ConstraintViolation
            && msg.as_deref().is_some_and(|m| m.contains("UNIQUE") && m.contains("barcode"));
        if unique_barcode {
            return ProductError::DuplicateBarcode(barcode.to_string());
        }
    }
    ProductError::Storage(storage(e))
}

pub(crate) fn get_detail(conn: &Connection, id: i64) -> rusqlite::Result<Option<ProductDetail>> {
    conn.query_row(
        "SELECT p.id, p.barcode, p.name, p.group_id,
                COALESCE(vg.cost, ag.cost, p.cost), COALESCE(vg.selling_price, ag.selling_price, p.selling_price),
                p.gct_applicable, p.is_case, ag.name, vg.name, p.alias_group_id, p.variant_group_id,
                p.discount_level1_id, p.inline_discount1_qty, p.inline_discount1_pct, p.discount1_starts, p.discount1_ends,
                p.discount_level2_id, p.inline_discount2_qty, p.inline_discount2_pct, p.discount2_starts, p.discount2_ends,
                p.discount_stack,
                p.case_qty, p.case_product_id, p.case_variant_group_id, p.case_price_mode, p.pack_discount_pct,
                p.case_master, p.single_price_mode, p.single_premium_pct, p.sold_by
         FROM products p
         LEFT JOIN alias_groups   ag ON ag.id = p.alias_group_id
         LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id
         WHERE p.id = ?1",
        [id],
        |r| {
            let (alias, variant): (Option<String>, Option<String>) = (r.get(8)?, r.get(9)?);
            let is_case = r.get::<_, i64>(7)? != 0;
            let membership = match (variant, alias, is_case) {
                (Some(v), _, _) => Membership::Variant(v),
                (None, Some(a), _) => Membership::Alias(a),
                (None, None, true) => Membership::Case,
                _ => Membership::Standalone,
            };
            Ok(ProductDetail {
                id: r.get(0)?,
                barcode: r.get(1)?,
                name: r.get(2)?,
                group_id: r.get(3)?,
                alias_group_id: r.get(10)?,
                variant_group_id: r.get(11)?,
                cost_cents: to_cents(r.get::<_, f64>(4)?),
                price_cents: to_cents(r.get::<_, f64>(5)?),
                gct: r.get::<_, i64>(6)? != 0,
                discounts: DiscountSetting {
                    slot1: read_slot(r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?),
                    slot2: read_slot(r.get(17)?, r.get(18)?, r.get(19)?, r.get(20)?, r.get(21)?),
                    stack: r.get::<_, i64>(22)? != 0,
                },
                case: if is_case {
                    let link = match (r.get::<_, Option<i64>>(24)?, r.get::<_, Option<i64>>(25)?) {
                        (Some(p), _) => Some(CaseLink::Product(p)),
                        (None, Some(g)) => Some(CaseLink::VariantGroup(g)),
                        _ => None,
                    };
                    let mut mode = mode_from_columns(r.get(26)?, r.get(27)?);
                    if link.is_none() && matches!(mode, PriceMode::PackDiscount { .. }) {
                        mode = PriceMode::Manual; // its single product was deleted
                    }
                    let master = if r.get::<_, Option<String>>(28)?.as_deref() == Some("case") { Master::Case } else { Master::Single };
                    // all six discount columns empty: a case of a variant group takes the group's discount
                    let no_discount_columns = [12usize, 13, 14, 17, 18, 19].iter().all(|&i| r.get_ref(i).map(|v| v == rusqlite::types::ValueRef::Null).unwrap_or(false));
                    Some(CaseSetting {
                        link,
                        units: units_from_column(r.get(23)?),
                        mode: if master == Master::Case { PriceMode::Markup } else { mode },
                        master,
                        single_mode: single_mode_from_columns(r.get(29)?, r.get(30)?),
                        follow_group_discount: matches!(link, Some(CaseLink::VariantGroup(_))) && no_discount_columns,
                    })
                } else {
                    None
                },
                sold_by: SoldBy::from_column(r.get::<_, Option<String>>(31)?.as_deref()),
                membership,
            })
        },
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small catalogue exercising every kind of product.
    fn db() -> ProductsDb {
        let db = ProductsDb::open_in_memory().unwrap();
        db.with_conn(|c| {
            c.execute_batch(
                "
                INSERT INTO groups (id, name) VALUES (1, 'DRINKS'), (2, 'MEAT');
                INSERT INTO alias_groups   (id, name, cost, selling_price) VALUES (1, 'SODA 500ML', 30.0, 45.0);
                INSERT INTO variant_groups (id, name, cost, selling_price, stock) VALUES (1, 'DOVE SOAP', 120.0, 250.0, 40);

                INSERT INTO products (id, barcode, name, group_id, cost, selling_price, stock, alias_group_id, gct_applicable)
                  VALUES (1, '1001', '7UP 500ML',      1, 99, 99, 5, 1, 1),
                         (2, '1002', 'PEPSI 500ML',    1, 98, 98, 6, 1, 1),
                         (3, '1003', 'MTN DEW 500ML',  1, 97, 97, 7, 1, 1);
                INSERT INTO products (id, barcode, name, group_id, cost, selling_price, stock, variant_group_id, gct_applicable)
                  VALUES (4, '2001', 'DOVE LAVENDER',  NULL, 1, 1, 1, 1, 1),
                         (5, '2002', 'DOVE ROSE',      NULL, 1, 1, 1, 1, 0);
                INSERT INTO products (id, barcode, name, group_id, cost, selling_price, stock, gct_applicable)
                  VALUES (6, '3001', 'CHICKEN BREAST', 2, 450.5, 612.25, 12, 0),
                         (7, '3002', '100% JUICE',     1, 100, 150, 3, 1),
                         (8, '3003', '1000 ISLAND',    1, 10, 20, 3, 1),
                         (9, '3004', 'a lower case name', NULL, 5, 8, 2, 1);
                INSERT INTO products (id, barcode, name, group_id, cost, selling_price, stock, is_case, case_qty, case_product_id, gct_applicable)
                  VALUES (10, '4001', 'CHICKEN CASE', 2, 5000, 6500, 1, 1, 12, 6, 1);
                ",
            )
            .unwrap()
        });
        db
    }

    fn list(db: &ProductsDb, search: &str, limit: u32, offset: u32) -> ProductPage {
        db.list(&ProductQuery { search: search.into(), limit, offset }).unwrap()
    }

    fn names(p: &ProductPage) -> Vec<&str> {
        p.rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn fts_index_exists_and_is_used_for_three_or_more_characters() {
        let d = db();
        assert!(d.with_conn(fts_available), "bundled SQLite should have FTS5 + trigram");
        assert_eq!(names(&list(&d, "chick", 50, 0)), ["CHICKEN BREAST", "CHICKEN CASE"]);
    }

    #[test]
    fn everything_in_name_order_ignoring_case() {
        let all = list(&db(), "", 50, 0);
        assert_eq!(all.total, 10);
        assert_eq!(
            names(&all),
            ["100% JUICE", "1000 ISLAND", "7UP 500ML", "a lower case name", "CHICKEN BREAST", "CHICKEN CASE",
             "DOVE LAVENDER", "DOVE ROSE", "MTN DEW 500ML", "PEPSI 500ML"]
        );
    }

    #[test]
    fn variant_group_beats_alias_group_beats_own_values() {
        let all = list(&db(), "", 50, 0);
        let by = |n: &str| all.rows.iter().find(|r| r.name == n).unwrap();
        // alias members show the group's price, not their own 99 / 98 / 97
        assert_eq!((by("7UP 500ML").cost_cents, by("7UP 500ML").price_cents), (3000, 4500));
        assert_eq!(by("PEPSI 500ML").price_cents, 4500);
        // variant members show the group's price AND shared stock
        assert_eq!((by("DOVE ROSE").price_cents, by("DOVE ROSE").stock), (25_000, 40.0));
        // standalone shows its own, with cents kept exact
        assert_eq!((by("CHICKEN BREAST").cost_cents, by("CHICKEN BREAST").price_cents), (45_050, 61_225));
    }

    #[test]
    fn membership_and_tags() {
        let all = list(&db(), "", 50, 0);
        let by = |n: &str| all.rows.iter().find(|r| r.name == n).unwrap();
        assert_eq!(by("7UP 500ML").membership, Membership::Alias("SODA 500ML".into()));
        assert_eq!(by("DOVE ROSE").membership, Membership::Variant("DOVE SOAP".into()));
        assert_eq!(by("CHICKEN CASE").membership, Membership::Case);
        assert_eq!(by("CHICKEN BREAST").membership, Membership::Standalone);
        assert_eq!(by("CHICKEN CASE").tags(), ["GCT", "CASE"]);
        assert_eq!(by("DOVE ROSE").tags(), Vec::<&str>::new()); // gct off
        assert_eq!(by("CHICKEN BREAST").group_name.as_deref(), Some("MEAT"));
    }

    #[test]
    fn search_matches_barcode_name_alias_and_variant_group_names() {
        let d = db();
        assert_eq!(names(&list(&d, "pepsi", 50, 0)), ["PEPSI 500ML"]);            // name
        assert_eq!(list(&d, "3001", 50, 0).total, 1);                              // barcode
        assert_eq!(names(&list(&d, "soda", 50, 0)), ["7UP 500ML", "MTN DEW 500ML", "PEPSI 500ML"]); // alias group name
        assert_eq!(names(&list(&d, "dove soap", 50, 0)), ["DOVE LAVENDER", "DOVE ROSE"]);           // variant group name
        assert_eq!(names(&list(&d, "LOWER CASE", 50, 0)), ["a lower case name"]);  // case-insensitive
        assert_eq!(list(&d, "nothing-like-this", 50, 0).total, 0);
    }

    #[test]
    fn short_queries_use_like_and_agree_with_the_index() {
        let d = db();
        // two characters: trigram can't help, so LIKE runs
        assert_eq!(names(&list(&d, "do", 50, 0)), ["DOVE LAVENDER", "DOVE ROSE"]);
        // one character
        assert_eq!(list(&d, "z", 50, 0).total, 0);
        // the same substring found both ways
        assert_eq!(list(&d, "ove", 50, 0).total, list(&d, "ov", 50, 0).total);
    }

    #[test]
    fn percent_and_underscore_match_themselves() {
        let d = db();
        assert_eq!(names(&list(&d, "100%", 50, 0)), ["100% JUICE"]); // '%' is not "anything"
        assert_eq!(list(&d, "%", 50, 0).total, 1);
        assert_eq!(list(&d, "_", 50, 0).total, 0);
        assert_eq!(list(&d, "10_", 50, 0).total, 0);                 // would match "100" if '_' were a wildcard
        assert_eq!(list(&d, "\"", 50, 0).total, 0);                  // quotes are safe
    }

    #[test]
    fn paging_covers_every_product_once() {
        let d = db();
        let all = names(&list(&d, "", 50, 0)).into_iter().map(String::from).collect::<Vec<_>>();
        let mut seen = Vec::new();
        for page in 0..4 {
            let p = list(&d, "", 3, page * 3);
            assert_eq!(p.total, 10, "total is the same on every page");
            seen.extend(p.rows.into_iter().map(|r| r.name));
        }
        assert_eq!(seen, all);
        assert!(list(&d, "", 3, 30).rows.is_empty()); // past the end: empty, not an error
    }

    #[test]
    fn search_with_whitespace_only_is_everything() {
        assert_eq!(list(&db(), "   ", 50, 0).total, 10);
    }

    /// Cross-check against a products.db written by the Python app. Not run by default:
    ///   PRODUCTS_DB_FIXTURE=<products.db> PRODUCTS_QUERIES=<one search per line> PRODUCTS_OUT=<file> \
    ///     cargo test -p pos-db python_fixture -- --ignored
    /// Writes `search<TAB>total<TAB>id,id,...` for pages 1 and 3 so a script can diff it with Python's
    /// `get_products` / `count_products`.
    #[test]
    #[ignore]
    fn python_fixture_dump() {
        let (Ok(db_path), Ok(queries), Ok(out)) = (
            std::env::var("PRODUCTS_DB_FIXTURE"),
            std::env::var("PRODUCTS_QUERIES"),
            std::env::var("PRODUCTS_OUT"),
        ) else {
            return;
        };
        let db = ProductsDb::open(db_path).unwrap();
        let mut text = String::new();
        for q in std::fs::read_to_string(queries).unwrap().lines() {
            for offset in [0u32, 100] {
                let page = list(&db, q, 50, offset);
                let ids: Vec<String> = page.rows.iter().map(|r| format!("{}:{}:{}", r.id, r.cost_cents, r.price_cents)).collect();
                text.push_str(&format!("{q}\t{offset}\t{}\t{}\n", page.total, ids.join(",")));
            }
        }
        std::fs::write(out, text).unwrap();
    }

    // ── add / edit / delete ──

    fn write(barcode: &str, name: &str, cost: i64, price: i64, group: Option<i64>) -> ProductWrite {
        ProductWrite { barcode: barcode.into(), name: name.into(), cost_cents: cost, price_cents: price, group_id: group, alias_group_id: None, variant_group_id: None, gct: true, discounts: Default::default(), case: None, sold_by: Default::default() }
    }

    #[test]
    fn add_then_get_roundtrip_and_appears_in_the_list() {
        let db = ProductsDb::open_in_memory().unwrap();
        let id = db.add(&write("111", "MILK 1L", 12_050, 15_000, None), 0.10).unwrap();
        let p = db.get(id).unwrap().unwrap();
        assert_eq!((p.barcode.as_str(), p.name.as_str(), p.cost_cents, p.price_cents, p.gct), ("111", "MILK 1L", 12_050, 15_000, true));
        assert_eq!(p.membership, Membership::Standalone);
        assert_eq!(db.list(&ProductQuery { search: "milk".into(), limit: 10, offset: 0 }).unwrap().total, 1, "search index follows the insert");
        assert_eq!(db.get(9999).unwrap(), None);
    }

    #[test]
    fn duplicate_barcode_is_its_own_error() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.add(&write("111", "A", 100, 100, None), 0.10).unwrap();
        assert_eq!(db.add(&write("111", "B", 100, 100, None), 0.10), Err(ProductError::DuplicateBarcode("111".into())));
        let other = db.add(&write("222", "B", 100, 100, None), 0.10).unwrap();
        assert_eq!(db.update(other, &write("111", "B", 100, 100, None), 0.10), Err(ProductError::DuplicateBarcode("111".into())));
    }

    #[test]
    fn groups_are_listed_by_name_with_their_markup() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.with_conn(|c| c.execute_batch("INSERT INTO groups (name, profit_margin) VALUES ('MEATS', 0.35), ('GENERAL', 0.25);")).unwrap();
        let g = db.groups().unwrap();
        assert_eq!(g.iter().map(|g| (g.name.as_str(), g.markup)).collect::<Vec<_>>(), [("GENERAL", 0.25), ("MEATS", 0.35)]);
    }

    #[test]
    fn edit_changes_the_product_and_the_search_index() {
        let db = ProductsDb::open_in_memory().unwrap();
        let id = db.add(&write("111", "MILK 1L", 12_000, 15_000, None), 0.10).unwrap();
        let out = db.update(id, &write("999", "OAT MILK", 13_000, 16_900, None), 0.10).unwrap();
        assert!(out.repriced_cases.is_empty() && out.group_sync.is_none());
        let p = db.get(id).unwrap().unwrap();
        assert_eq!((p.barcode.as_str(), p.name.as_str(), p.cost_cents, p.price_cents), ("999", "OAT MILK", 13_000, 16_900));
        let q = |s: &str| db.list(&ProductQuery { search: s.into(), limit: 10, offset: 0 }).unwrap().total;
        assert_eq!((q("oat"), q("milk 1l"), q("999"), q("111")), (1, 0, 1, 0));
        assert_eq!(db.update(4242, &write("1", "X", 1, 1, None), 0.10), Err(ProductError::NotFound));
    }

    #[test]
    fn a_cost_change_flows_to_linked_cases_only_when_the_cost_changes() {
        let db = ProductsDb::open_in_memory().unwrap();
        let single = db.add(&write("111", "COLA", 100, 150, None), 0.10).unwrap();
        db.with_conn(|c| {
            c.execute(
                "INSERT INTO products (barcode, name, cost, selling_price, is_case, case_qty, case_product_id)
                 VALUES ('111C', 'COLA CASE', 24.0, 26.4, 1, 24, ?1)",
                [single],
            )
        })
        .unwrap();
        // name-only edit: the case is left alone
        assert!(db.update(single, &write("111", "COLA 330", 100, 150, None), 0.10).unwrap().repriced_cases.is_empty());
        // cost 1.00 -> 1.50: case = 24 x 1.50 = 36.00, price = 36.00 x 1.10 = 39.60
        assert_eq!(db.update(single, &write("111", "COLA 330", 150, 225, None), 0.10).unwrap().repriced_cases, ["COLA CASE"]);
        let (cost, price): (f64, f64) =
            db.with_conn(|c| c.query_row("SELECT cost, selling_price FROM products WHERE barcode='111C'", [], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
        assert_eq!((cost, price), (36.0, 39.6));
    }

    // ── case pricing ──

    fn case_write(barcode: &str, name: &str, link: Option<CaseLink>, units: f64, mode: PriceMode) -> ProductWrite {
        let mut w = write(barcode, name, 0, 0, None);
        w.case = Some(CaseSetting::new(link, units, mode));
        w
    }

    fn stored(db: &ProductsDb, barcode: &str) -> (f64, f64) {
        db.with_conn(|c| c.query_row("SELECT cost, selling_price FROM products WHERE barcode=?1", [barcode], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap()
    }

    /// A $1.00 / $1.80 single, in markup group 1 (25 %).
    fn single(db: &ProductsDb) -> i64 {
        db.with_conn(|c| c.execute_batch("INSERT INTO groups (name, profit_margin) VALUES ('GENERAL', 0.25);")).unwrap();
        db.add(&write("111", "COLA", 100, 180, Some(1)), 0.10).unwrap()
    }

    #[test]
    fn a_markup_case_takes_the_singles_cost_and_the_shop_profit_and_its_markup_group() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = single(&db);
        let id = db.add(&case_write("111C", "COLA CASE", Some(CaseLink::Product(s)), 12.0, PriceMode::Markup), 0.10).unwrap();
        assert_eq!(stored(&db, "111C"), (12.0, 13.2)); // 12 x $1.00, +10 %
        let c = db.get(id).unwrap().unwrap();
        assert_eq!(c.case, Some(CaseSetting::new(Some(CaseLink::Product(s)), 12.0, PriceMode::Markup)));
        assert_eq!((c.membership.clone(), c.group_id), (Membership::Case, Some(1)), "takes the single's markup group");
        // a markup case stores no mode, like the Python app's cases
        let mode: Option<String> = db.with_conn(|c| c.query_row("SELECT case_price_mode FROM products WHERE id=?1", [id], |r| r.get(0))).unwrap();
        assert_eq!(mode, None);
        // a different shop profit changes the price
        db.update(id, &case_write("111C", "COLA CASE", Some(CaseLink::Product(s)), 12.0, PriceMode::Markup), 0.20).unwrap();
        assert_eq!(stored(&db, "111C"), (12.0, 14.4));
    }

    #[test]
    fn a_pack_discount_case_follows_the_singles_price() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = single(&db);
        let mode = PriceMode::PackDiscount { percent: 10.0 };
        let id = db.add(&case_write("111C", "COLA CASE", Some(CaseLink::Product(s)), 12.0, mode), 0.10).unwrap();
        assert_eq!(stored(&db, "111C"), (12.0, 19.44)); // 12 x $1.80 less 10 %
        assert_eq!(db.get(id).unwrap().unwrap().case.unwrap().mode, mode);
        // the single's PRICE changes while its cost stays: the pack follows
        let mut w = write("111", "COLA", 100, 200, Some(1));
        let out = db.update(s, &w, 0.10).unwrap();
        assert_eq!(out.repriced_cases, ["COLA CASE"]);
        assert_eq!(stored(&db, "111C"), (12.0, 21.6)); // 12 x $2.00 less 10 %
        // nothing changed: nothing reported
        w.name = "COLA 330".into();
        assert!(db.update(s, &w, 0.10).unwrap().repriced_cases.is_empty());
    }

    #[test]
    fn a_manual_case_keeps_its_price_but_its_cost_follows_the_single() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = single(&db);
        let mut w = case_write("111C", "COLA CASE", Some(CaseLink::Product(s)), 12.0, PriceMode::Manual);
        w.price_cents = 1500;
        db.add(&w, 0.10).unwrap();
        assert_eq!(stored(&db, "111C"), (12.0, 15.0));
        // price-only change of the single: the manual case isn't touched
        assert!(db.update(s, &write("111", "COLA", 100, 250, Some(1)), 0.10).unwrap().repriced_cases.is_empty());
        assert_eq!(stored(&db, "111C"), (12.0, 15.0));
        // cost change: the cost follows, the price stays
        assert_eq!(db.update(s, &write("111", "COLA", 150, 250, Some(1)), 0.10).unwrap().repriced_cases, ["COLA CASE"]);
        assert_eq!(stored(&db, "111C"), (18.0, 15.0));
    }

    #[test]
    fn a_price_only_change_does_not_touch_markup_cases() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = single(&db);
        db.add(&case_write("M", "MARKUP CASE", Some(CaseLink::Product(s)), 12.0, PriceMode::Markup), 0.10).unwrap();
        db.add(&case_write("P", "PACK CASE", Some(CaseLink::Product(s)), 6.0, PriceMode::PackDiscount { percent: 5.0 }), 0.10).unwrap();
        let out = db.update(s, &write("111", "COLA", 100, 300, Some(1)), 0.10).unwrap();
        assert_eq!(out.repriced_cases, ["PACK CASE"], "only the case that depends on the price");
    }

    #[test]
    fn a_case_of_a_variant_group_takes_the_groups_numbers() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Variant, "CHIPS").unwrap().id;
        let member = db.add(&in_group(GroupKind::Variant, g, "1", "CHIPS BBQ", 100, 160), 0.10).unwrap();
        db.add(&case_write("CC", "CHIPS BOX", Some(CaseLink::VariantGroup(g)), 12.0, PriceMode::PackDiscount { percent: 10.0 }), 0.10).unwrap();
        assert_eq!(stored(&db, "CC"), (12.0, 17.28)); // 12 x $1.60 less 10 %
        let out = db.update(member, &in_group(GroupKind::Variant, g, "1", "CHIPS BBQ", 120, 200), 0.10).unwrap();
        assert_eq!(out.repriced_cases, ["CHIPS BOX"]);
        assert_eq!(stored(&db, "CC"), (14.4, 21.6)); // 12 x $1.20 cost, 12 x $2.00 less 10 %
    }

    #[test]
    fn an_unlinked_case_keeps_the_typed_numbers_and_can_become_a_normal_product_again() {
        let db = ProductsDb::open_in_memory().unwrap();
        let mut w = case_write("U", "LOOSE CASE", None, 6.0, PriceMode::Markup);
        w.cost_cents = 2000;
        w.price_cents = 2600;
        let id = db.add(&w, 0.10).unwrap();
        assert_eq!(stored(&db, "U"), (20.0, 26.0));
        w.case = None;
        db.update(id, &w, 0.10).unwrap();
        let p = db.get(id).unwrap().unwrap();
        assert_eq!((p.case, p.membership), (None, Membership::Standalone));
        let (is_case, qty): (i64, Option<i64>) = db.with_conn(|c| c.query_row("SELECT is_case, case_qty FROM products WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
        assert_eq!((is_case, qty), (0, None));
    }

    #[test]
    fn bad_case_links_are_refused() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = single(&db);
        let case = db.add(&case_write("111C", "CASE", Some(CaseLink::Product(s)), 12.0, PriceMode::Markup), 0.10).unwrap();
        let invalid = |r: Result<i64, ProductError>| matches!(r, Err(ProductError::Invalid(_)));
        assert!(invalid(db.add(&case_write("X1", "X", Some(CaseLink::Product(case)), 6.0, PriceMode::Markup), 0.10)), "a case of a case");
        assert!(invalid(db.add(&case_write("X2", "X", Some(CaseLink::Product(9999)), 6.0, PriceMode::Markup), 0.10)), "missing product");
        assert!(invalid(db.add(&case_write("X3", "X", Some(CaseLink::VariantGroup(9999)), 6.0, PriceMode::Markup), 0.10)), "missing group");
        let me = db.update(case, &case_write("111C", "CASE", Some(CaseLink::Product(case)), 12.0, PriceMode::Markup), 0.10);
        assert_eq!(me, Err(ProductError::Invalid("A case can't be made of itself.".into())));
        assert_eq!(stored(&db, "111C"), (12.0, 13.2), "a refused save changes nothing");
    }

    #[test]
    fn an_old_python_case_reads_as_a_markup_case_and_a_deleted_single_leaves_it_unlinked() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = single(&db);
        db.with_conn(|c| {
            c.execute(
                "INSERT INTO products (barcode, name, cost, selling_price, is_case, case_qty, case_product_id) VALUES ('OLD', 'OLD CASE', 12.0, 13.2, 1, 12, ?1)",
                [s],
            )
        })
        .unwrap();
        let id: i64 = db.with_conn(|c| c.query_row("SELECT id FROM products WHERE barcode='OLD'", [], |r| r.get(0))).unwrap();
        let case = db.get(id).unwrap().unwrap().case.unwrap();
        assert_eq!((case.link, case.units, case.mode), (Some(CaseLink::Product(s)), 12.0, PriceMode::Markup));
        // a pack-discount case whose single is deleted falls back to a manual price
        let p = db.add(&case_write("PK", "PACK", Some(CaseLink::Product(s)), 6.0, PriceMode::PackDiscount { percent: 5.0 }), 0.10).unwrap();
        assert!(db.delete(s).unwrap());
        let c = db.get(p).unwrap().unwrap().case.unwrap();
        assert_eq!((c.link, c.mode), (None, PriceMode::Manual));
    }

    // ── alias / variant groups ──

    fn in_group(kind: GroupKind, gid: i64, barcode: &str, name: &str, cost: i64, price: i64) -> ProductWrite {
        let mut w = write(barcode, name, cost, price, None);
        match kind {
            GroupKind::Alias => w.alias_group_id = Some(gid),
            GroupKind::Variant => w.variant_group_id = Some(gid),
        }
        w
    }

    fn group_values(db: &ProductsDb, table: &str, gid: i64) -> (f64, f64) {
        db.with_conn(|c| c.query_row(&format!("SELECT cost, selling_price FROM {table} WHERE id=?1"), [gid], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap()
    }

    #[test]
    fn price_groups_are_listed_and_created_upper_case_without_duplicates() {
        let db = ProductsDb::open_in_memory().unwrap();
        let soda = db.create_price_group(GroupKind::Alias, " soda 45 ").unwrap();
        assert_eq!((soda.name.as_str(), soda.cost_cents, soda.price_cents), ("SODA 45", 0, 0));
        db.create_price_group(GroupKind::Alias, "JUICE").unwrap();
        db.create_price_group(GroupKind::Variant, "SODA 45").unwrap(); // the other kind is a separate list
        assert_eq!(db.price_groups(GroupKind::Alias).unwrap().iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["JUICE", "SODA 45"]);
        assert_eq!(db.price_groups(GroupKind::Variant).unwrap().len(), 1);
        assert_eq!(
            db.create_price_group(GroupKind::Alias, "soda 45"),
            Err(ProductError::Invalid("An alias group named \"SODA 45\" already exists.".into()))
        );
        assert!(db.create_price_group(GroupKind::Variant, "  ").is_err());
    }

    #[test]
    fn first_product_in_a_new_group_sets_the_groups_price_later_ones_follow_it() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Alias, "SODA 45").unwrap().id;
        let first = db.add(&in_group(GroupKind::Alias, g, "1", "7UP", 3000, 4500), 0.10).unwrap();
        assert_eq!(group_values(&db, "alias_groups", g), (30.0, 45.0));
        let listed = db.price_groups(GroupKind::Alias).unwrap();
        assert_eq!((listed[0].cost_cents, listed[0].price_cents), (3000, 4500));
        // a second product joins with different numbers: the group keeps its own
        let second = db.add(&in_group(GroupKind::Alias, g, "2", "PEPSI", 100, 150), 0.10).unwrap();
        assert_eq!(group_values(&db, "alias_groups", g), (30.0, 45.0));
        for id in [first, second] {
            let p = db.get(id).unwrap().unwrap();
            assert_eq!((p.cost_cents, p.price_cents), (3000, 4500), "effective values come from the group");
            assert_eq!(p.membership, Membership::Alias("SODA 45".into()));
        }
    }

    #[test]
    fn changing_a_members_cost_changes_the_group_and_every_member_and_their_cases() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Alias, "SODA 45").unwrap().id;
        let a = db.add(&in_group(GroupKind::Alias, g, "1", "7UP", 3000, 4500), 0.10).unwrap();
        let b = db.add(&in_group(GroupKind::Alias, g, "2", "PEPSI", 3000, 4500), 0.10).unwrap();
        db.with_conn(|c| {
            c.execute("INSERT INTO products (barcode, name, cost, selling_price, is_case, case_qty, case_product_id) VALUES ('2C', 'PEPSI CASE', 720, 792, 1, 24, ?1)", [b])
        })
        .unwrap();
        // name-only edit: nothing is pushed to the group
        let out = db.update(a, &in_group(GroupKind::Alias, g, "1", "7UP 500ML", 3000, 4500), 0.10).unwrap();
        assert_eq!(out, UpdateOutcome::default());
        // cost 30.00 -> 33.00, price 45.00 -> 49.50
        let out = db.update(a, &in_group(GroupKind::Alias, g, "1", "7UP 500ML", 3300, 4950), 0.10).unwrap();
        assert_eq!(out.group_sync, Some(GroupSync { group_name: "SODA 45".into(), cost_cents: 3300, price_cents: 4950 }));
        assert_eq!(out.repriced_cases, ["PEPSI CASE"], "the case of the OTHER member is repriced too");
        assert_eq!(group_values(&db, "alias_groups", g), (33.0, 49.5));
        let other = db.get(b).unwrap().unwrap();
        assert_eq!((other.cost_cents, other.price_cents), (3300, 4950));
        let case_cost: f64 = db.with_conn(|c| c.query_row("SELECT cost FROM products WHERE barcode='2C'", [], |r| r.get(0))).unwrap();
        assert_eq!(case_cost, 792.0); // 24 x 33.00
    }

    #[test]
    fn moving_a_product_into_a_priced_group_does_not_overwrite_it_but_an_empty_group_takes_the_price() {
        let db = ProductsDb::open_in_memory().unwrap();
        let priced = db.create_price_group(GroupKind::Variant, "CHIPS").unwrap().id;
        db.add(&in_group(GroupKind::Variant, priced, "1", "CHIPS BBQ", 10_000, 16_000), 0.10).unwrap();
        let empty = db.create_price_group(GroupKind::Variant, "NEW").unwrap().id;
        let id = db.add(&write("9", "LONER", 500, 800, None), 0.10).unwrap();
        db.update(id, &in_group(GroupKind::Variant, priced, "9", "LONER", 500, 800), 0.10).unwrap();
        assert_eq!(group_values(&db, "variant_groups", priced), (100.0, 160.0));
        db.update(id, &in_group(GroupKind::Variant, empty, "9", "LONER", 500, 800), 0.10).unwrap();
        assert_eq!(group_values(&db, "variant_groups", empty), (5.0, 8.0));
        // leaving the group: the product keeps the numbers the form held
        db.update(id, &write("9", "LONER", 500, 800, None), 0.10).unwrap();
        assert_eq!(db.get(id).unwrap().unwrap().membership, Membership::Standalone);
    }

    #[test]
    fn a_variant_groups_cost_reprices_cases_linked_to_the_group() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Variant, "CHIPS").unwrap().id;
        let id = db.add(&in_group(GroupKind::Variant, g, "1", "CHIPS BBQ", 100, 160), 0.10).unwrap();
        db.with_conn(|c| {
            c.execute("INSERT INTO products (barcode, name, cost, selling_price, is_case, case_qty, case_variant_group_id) VALUES ('CC', 'CHIPS BOX', 1, 1, 1, 12, ?1)", [g])
        })
        .unwrap();
        let out = db.update(id, &in_group(GroupKind::Variant, g, "1", "CHIPS BBQ", 120, 190), 0.10).unwrap();
        assert_eq!(out.repriced_cases, ["CHIPS BOX"]);
        let (cost, price): (f64, f64) = db.with_conn(|c| c.query_row("SELECT cost, selling_price FROM products WHERE barcode='CC'", [], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
        assert_eq!((cost, price), (14.4, 15.84)); // 12 x 1.20, then +10 %
    }

    #[test]
    fn changing_the_markup_group_of_a_member_also_updates_the_group_price() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.with_conn(|c| c.execute_batch("INSERT INTO groups (name, profit_margin) VALUES ('GENERAL', 0.25), ('MEATS', 0.35);")).unwrap();
        let g = db.create_price_group(GroupKind::Alias, "SODA").unwrap().id;
        let mut w = in_group(GroupKind::Alias, g, "1", "7UP", 10_000, 12_500);
        w.group_id = Some(1);
        let id = db.add(&w, 0.10).unwrap();
        w.group_id = Some(2);
        w.price_cents = 13_500;
        let out = db.update(id, &w, 0.10).unwrap();
        assert!(out.group_sync.is_some());
        assert_eq!(group_values(&db, "alias_groups", g), (100.0, 135.0));
    }

    #[test]
    fn delete_removes_the_product_and_its_search_entry() {
        let db = ProductsDb::open_in_memory().unwrap();
        let id = db.add(&write("111", "MILK", 1, 1, None), 0.10).unwrap();
        assert!(db.delete(id).unwrap());
        assert!(!db.delete(id).unwrap());
        assert_eq!(db.list(&ProductQuery { search: "milk".into(), limit: 10, offset: 0 }).unwrap().total, 0);
    }

    // ── discounts ──

    fn custom(min_qty: u32, percent: f64, starts: Option<&str>, ends: Option<&str>) -> Option<SlotSetting> {
        Some(SlotSetting { source: SlotSource::Custom { min_qty, percent }, starts: starts.map(Into::into), ends: ends.map(Into::into) })
    }

    #[test]
    fn discount_levels_are_read_as_percent_smallest_quantity_first() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.with_conn(|c| c.execute_batch("INSERT INTO discount_levels (name, min_qty, percent) VALUES ('LEVEL 2', 6, 0.1), ('LEVEL 1', 3, 0.05), ('ODD', 12, 0.07);")).unwrap();
        let levels = db.discount_levels().unwrap();
        assert_eq!(
            levels.iter().map(|l| (l.name.as_str(), l.min_qty, l.percent)).collect::<Vec<_>>(),
            [("LEVEL 1", 3, 5.0), ("LEVEL 2", 6, 10.0), ("ODD", 12, 7.0)],
            "0.07 x 100 must read as 7, not 7.000000000000001"
        );
    }

    #[test]
    fn discounts_round_trip_with_dates_and_stacking() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.with_conn(|c| c.execute_batch("INSERT INTO discount_levels (name, min_qty, percent) VALUES ('LEVEL 1', 3, 0.05);")).unwrap();
        let level = db.discount_levels().unwrap()[0].id;
        let mut w = write("111", "MILK", 1000, 1500, None);
        w.discounts = DiscountSetting {
            slot1: Some(SlotSetting { source: SlotSource::Level(level), starts: None, ends: None }),
            slot2: custom(3, 35.0, Some("2026-12-01"), Some("2026-12-24")),
            stack: true,
        };
        let id = db.add(&w, 0.10).unwrap();
        assert_eq!(db.get(id).unwrap().unwrap().discounts, w.discounts);

        // a custom first tier and no second tier; the level and the dates are cleared
        w.discounts = DiscountSetting { slot1: custom(5, 12.5, None, None), slot2: None, stack: false };
        db.update(id, &w, 0.10).unwrap();
        assert_eq!(db.get(id).unwrap().unwrap().discounts, w.discounts);
        let (lvl, d2): (Option<i64>, Option<String>) = db
            .with_conn(|c| c.query_row("SELECT discount_level1_id, discount2_starts FROM products WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))))
            .unwrap();
        assert_eq!((lvl, d2), (None, None));

        // choosing "None" really removes the discount (the Python dialog left an old custom one behind)
        w.discounts = DiscountSetting::default();
        db.update(id, &w, 0.10).unwrap();
        assert_eq!(db.get(id).unwrap().unwrap().discounts, DiscountSetting::default());
    }

    #[test]
    fn an_old_python_database_is_upgraded_in_place_and_keeps_its_data() {
        let path = std::env::temp_dir().join(format!("merchantpos-migrate-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            // what the Python app created: no Rust-only columns, a product with an inline discount
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(
                "INSERT INTO products (barcode, name, cost, selling_price, inline_discount1_qty, inline_discount1_pct)
                 VALUES ('111', 'OLD ITEM', 1.5, 2.25, 3, 5.0);",
            )
            .unwrap();
        }
        for _ in 0..2 {
            // opening twice: the upgrade must be repeatable
            let db = ProductsDb::open(&path).unwrap();
            let id = db.list(&ProductQuery { search: "old".into(), limit: 5, offset: 0 }).unwrap().rows[0].id;
            let p = db.get(id).unwrap().unwrap();
            assert_eq!((p.cost_cents, p.price_cents), (150, 225));
            assert_eq!(p.discounts.slot1, custom(3, 5.0, None, None));
            assert!(!p.discounts.stack);
            let cols: i64 = db
                .with_conn(|c| c.query_row("SELECT COUNT(*) FROM pragma_table_info('products') WHERE name IN ('discount1_starts','discount1_ends','discount2_starts','discount2_ends','discount_stack')", [], |r| r.get(0)))
                .unwrap();
            assert_eq!(cols, 5);
        }
        let _ = std::fs::remove_file(&path);
    }
}
