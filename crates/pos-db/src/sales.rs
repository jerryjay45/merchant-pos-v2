//! checkout.db, the sales record shared with the Python app (core/db_checkout.py), plus the
//! sale's side of the cashier's shift and of stock.

use crate::owed::Owed;
use std::{path::Path, sync::Mutex};

use pos_core::{ShiftTakings, TakingsRepository, clean_qty, NewSale, SalesRepository, SavedSale, ShiftRepository, StorageError};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::{configure, storage, ProductsDb, UsersDb};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS receipts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_number  TEXT    NOT NULL UNIQUE,
    user_id         INTEGER NOT NULL,
    session_id      INTEGER NOT NULL,
    subtotal        REAL    NOT NULL DEFAULT 0.0,
    gct_amount      REAL    NOT NULL DEFAULT 0.0,
    discount_amount REAL    NOT NULL DEFAULT 0.0,
    total           REAL    NOT NULL DEFAULT 0.0,
    payment_method  TEXT    NOT NULL DEFAULT 'cash' CHECK(payment_method IN ('cash','card','split')),
    cash_tendered   REAL    DEFAULT NULL,
    card_amount     REAL    DEFAULT NULL,
    change_given    REAL    DEFAULT NULL,
    gct_rate        REAL    DEFAULT NULL,
    status          TEXT    NOT NULL DEFAULT 'completed' CHECK(status IN ('completed','voided','refunded')),
    created_at      TEXT    NOT NULL DEFAULT (datetime('now', 'localtime'))
);
CREATE TABLE IF NOT EXISTS receipt_items (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_id      INTEGER NOT NULL REFERENCES receipts(id) ON DELETE CASCADE,
    product_id      INTEGER,
    barcode         TEXT    NOT NULL,
    product_name    TEXT    NOT NULL,
    quantity        INTEGER NOT NULL DEFAULT 1,
    unit_price      REAL    NOT NULL,
    discount_amount REAL    NOT NULL DEFAULT 0.0,
    gct_amount      REAL    NOT NULL DEFAULT 0.0,
    line_total      REAL    NOT NULL,
    unit            TEXT    DEFAULT NULL
);
CREATE TABLE IF NOT EXISTS refunds (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_id      INTEGER NOT NULL REFERENCES receipts(id) ON DELETE CASCADE,
    user_id         INTEGER NOT NULL,
    refund_type     TEXT    NOT NULL CHECK(refund_type IN ('void','partial','full','exchange')),
    reason          TEXT    NOT NULL DEFAULT '',
    amount          REAL    NOT NULL DEFAULT 0.0,
    paid_session_id INTEGER DEFAULT NULL,
    created_at      TEXT    NOT NULL DEFAULT (datetime('now', 'localtime'))
);
CREATE TABLE IF NOT EXISTS refund_items (
    id                       INTEGER PRIMARY KEY AUTOINCREMENT,
    refund_id                INTEGER NOT NULL REFERENCES refunds(id)       ON DELETE CASCADE,
    receipt_item_id          INTEGER NOT NULL REFERENCES receipt_items(id) ON DELETE CASCADE,
    quantity                 INTEGER NOT NULL CHECK(quantity > 0),
    line_amount              REAL    NOT NULL DEFAULT 0.0,
    exchange_for_name        TEXT    DEFAULT NULL,
    exchange_for_product_id  INTEGER DEFAULT NULL
);
CREATE INDEX IF NOT EXISTS idx_refunds_receipt     ON refunds(receipt_id);
CREATE INDEX IF NOT EXISTS idx_refund_items_refund ON refund_items(refund_id);
CREATE INDEX IF NOT EXISTS idx_refund_items_ritem  ON refund_items(receipt_item_id);
CREATE INDEX IF NOT EXISTS idx_receipts_number  ON receipts(receipt_number);
CREATE INDEX IF NOT EXISTS idx_receipts_session ON receipts(session_id);
CREATE INDEX IF NOT EXISTS idx_receipts_date    ON receipts(created_at);
CREATE INDEX IF NOT EXISTS idx_items_receipt    ON receipt_items(receipt_id);
";

pub struct SalesDb {
    pub(crate) conn: Mutex<Connection>,
    /// The first Python tables want a product on every line: a misc item is stored as 0 there.
    product_required: bool,
}

impl SalesDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::init(Connection::open(path).map_err(storage)?)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::init(Connection::open_in_memory().map_err(storage)?)
    }

    fn init(conn: Connection) -> Result<Self, StorageError> {
        configure(&conn)?;
        // the sales record: a committed sale must survive a power cut
        conn.execute_batch("PRAGMA synchronous=FULL;").map_err(storage)?;
        conn.execute_batch(SCHEMA).map_err(storage)?;
        conn.execute_batch(crate::owed::OWED_SCHEMA).map_err(storage)?;
        // columns added since the first version: the same upgrades as Python's init_db
        for (table, column, ddl) in [("receipts", "gct_rate", "REAL DEFAULT NULL"), ("receipt_items", "unit", "TEXT DEFAULT NULL"), ("refunds", "paid_session_id", "INTEGER DEFAULT NULL")] {
            if conn.prepare(&format!("SELECT {column} FROM {table} LIMIT 0")).is_err() {
                conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"), []).map_err(storage)?;
            }
        }
        for table in ["receipts", "refunds"] {
            crate::uid::unique_ids(&conn, table).map_err(storage)?;
        }
        let product_required = conn
            .query_row("SELECT \"notnull\" FROM pragma_table_info('receipt_items') WHERE name = 'product_id'", [], |r| r.get::<_, bool>(0))
            .map_err(storage)?;
        Ok(Self { conn: Mutex::new(conn), product_required })
    }
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

impl SalesRepository for SalesDb {
    fn save_sale(&self, s: &NewSale, terminal_id: &str) -> Result<SavedSale, StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        // immediate: two tills can't be handed the same number
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
        let tid = Some(terminal_id.trim().to_uppercase()).filter(|t| !t.is_empty()).unwrap_or_else(|| "T01".into());
        let prefix = format!("{tid}-");
        let last: Option<String> = tx
            .query_row("SELECT receipt_number FROM receipts WHERE receipt_number LIKE ?1 ORDER BY id DESC LIMIT 1", [format!("{prefix}%")], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        let next = last.and_then(|n| n.rsplit('-').next()?.parse::<u64>().ok()).map_or(1, |n| n + 1);
        let number = format!("{prefix}{next:04}");
        tx.execute(
            "INSERT INTO receipts (receipt_number, user_id, session_id, subtotal, gct_amount, discount_amount, total,
                                   payment_method, cash_tendered, card_amount, change_given, gct_rate, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12, datetime('now', 'localtime'))",
            params![number, s.user_id, s.session_id, dollars(s.subtotal), dollars(s.gct), dollars(s.discount), dollars(s.total),
                    s.method.key(), s.tender.cash.map(dollars), s.tender.card.map(dollars), dollars(s.tender.change), s.gct_rate],
        )
        .map_err(storage)?;
        let id = tx.last_insert_rowid();
        for l in &s.lines {
            tx.execute(
                "INSERT INTO receipt_items (receipt_id, product_id, barcode, product_name, quantity, unit_price,
                                            discount_amount, gct_amount, line_total, unit)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![id, Some(l.product_id).filter(|p| *p > 0 || self.product_required), l.barcode, l.name, l.qty, dollars(l.unit_price), dollars(l.discount), dollars(l.gct), dollars(l.total), l.unit],
            )
            .map_err(storage)?;
        }
        let (created_at, uid): (String, String) = tx.query_row("SELECT created_at, uid FROM receipts WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(storage)?;
        let sold: Vec<(i64, f64)> = s.lines.iter().map(|l| (l.product_id, l.qty)).collect();
        crate::owed::owe(&tx, &uid, "Sale", &sold).map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(SavedSale { number, created_at })
    }
}

impl TakingsRepository for SalesDb {
    fn takings(&self, session_id: i64) -> Result<ShiftTakings, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let cents = |d: f64| (d * 100.0).round() as i64;
        // a split sale puts its card part on card and the rest on cash
        let (total_sales, cash_sales) = conn
            .query_row(
                "SELECT COALESCE(SUM(total), 0),
                        COALESCE(SUM(CASE payment_method WHEN 'cash' THEN total WHEN 'split' THEN total - COALESCE(card_amount, 0) ELSE 0 END), 0)
                 FROM receipts WHERE session_id = ?1 AND status <> 'voided'",
                [session_id],
                |r| Ok((cents(r.get(0)?), cents(r.get(1)?))),
            )
            .map_err(storage)?;
        // refunds are written by the Python app: the cash part of those this shift paid
        let has_refunds = conn.prepare("SELECT paid_session_id FROM refunds LIMIT 0").is_ok();
        let cash_refunds = if has_refunds {
            conn.query_row(
                "SELECT COALESCE(SUM(CASE r.payment_method WHEN 'cash' THEN rf.amount
                            WHEN 'split' THEN CASE WHEN r.total > 0 THEN rf.amount * (r.total - COALESCE(r.card_amount, 0)) / r.total ELSE 0 END
                            ELSE 0 END), 0)
                 FROM refunds rf JOIN receipts r ON r.id = rf.receipt_id
                 WHERE r.status <> 'voided' AND rf.refund_type IN ('partial', 'full')
                   AND (rf.paid_session_id = ?1 OR (rf.paid_session_id IS NULL AND r.session_id = ?1))",
                [session_id],
                |r| Ok(cents(r.get(0)?)),
            )
            .map_err(storage)?
        } else {
            0
        };
        Ok(ShiftTakings { total_sales, cash_sales, cash_refunds })
    }
}

impl ShiftRepository for UsersDb {
    fn open_shift(&self, user_id: i64) -> Result<Option<i64>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT id FROM sessions WHERE user_id = ?1 AND status = 'open' ORDER BY opened_at DESC LIMIT 1", [user_id], |r| r.get(0))
            .optional()
            .map_err(storage)
    }

    fn start_shift(&self, user_id: i64, float_cents: i64) -> Result<i64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        // the float is left unconfirmed, as when Python opens a session by itself
        conn.execute(
            "INSERT INTO sessions (user_id, float_amount, cashier_seq)
             VALUES (?1, ?2, (SELECT COALESCE(MAX(cashier_seq), 0) + 1 FROM sessions WHERE user_id = ?1))",
            params![user_id, dollars(float_cents.max(0))],
        )
        .map_err(storage)?;
        Ok(conn.last_insert_rowid())
    }

    fn add_shift_sales(&self, session_id: i64, cents: i64) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute("UPDATE sessions SET total_sales = total_sales + ?1 WHERE id = ?2", params![dollars(cents), session_id]).map_err(storage)?;
        Ok(())
    }
}

/// `_decrement_stock_on`: a case takes its units from what it is made of; a variant-group member
/// takes from the group.
/// A negative `qty` puts stock back (`_increment_stock_on`).
fn take(conn: &Connection, id: i64, qty: f64, reason: &str) -> rusqlite::Result<()> {
    let row = conn
        .query_row(
            "SELECT is_case, case_qty, case_product_id, case_variant_group_id, variant_group_id FROM products WHERE id = ?1",
            [id],
            |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, Option<f64>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, Option<i64>>(4)?)),
        )
        .optional()?;
    let Some((is_case, case_qty, single, mixed, variant)) = row else { return Ok(()) };
    let units = clean_qty(case_qty.filter(|q| *q != 0.0).unwrap_or(1.0) * qty);
    let (product, group, amount) = match (is_case, mixed, single) {
        (true, Some(g), _) => (None, Some(g), units),
        (true, None, Some(s)) => {
            let g: Option<i64> = conn.query_row("SELECT variant_group_id FROM products WHERE id = ?1", [s], |r| r.get(0)).optional()?.flatten();
            (Some(s).filter(|_| g.is_none()), g, units)
        }
        _ => (Some(id).filter(|_| variant.is_none()), variant, qty),
    };
    let (table, target) = match group {
        Some(g) => ("variant_groups", g),
        None => ("products", product.unwrap_or(id)),
    };
    conn.execute(&format!("UPDATE {table} SET stock = ROUND(stock - ?1, 3) WHERE id = ?2"), params![amount, target])?;
    conn.execute(
        "INSERT INTO stock_adjustments (product_id, variant_group_id, qty_change, reason) VALUES (?1, ?2, ?3, ?4)",
        params![product, group, -amount, reason],
    )?;
    Ok(())
}

impl ProductsDb {
    /// Moves the stock a sale or reversal owes, unless it already has: all of it, or none.
    pub fn move_stock_once(&self, note: &Owed) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        if tx.execute("INSERT OR IGNORE INTO stock_applied (uid) VALUES (?1)", [&note.uid]).map_err(storage)? > 0 {
            let sign = if note.returns_stock() { -1.0 } else { 1.0 };
            for (id, qty) in &note.lines {
                take(&tx, *id, sign * clean_qty(*qty), &note.reason).map_err(storage)?;
            }
        }
        tx.commit().map_err(storage)
    }
}

impl SalesDb {
    pub fn owed_stock(&self) -> Result<Vec<Owed>, StorageError> {
        crate::owed::owed(&*self.conn.lock().map_err(storage)?)
    }

    pub fn stock_settled(&self, uid: &str) -> Result<(), StorageError> {
        self.conn.lock().map_err(storage)?.execute("DELETE FROM stock_owed WHERE uid = ?1", [uid]).map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pos_core::{PayMethod, Tender};

    use super::*;

    #[test]
    fn a_sale_saves_into_a_database_made_by_the_first_python_version() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("old_checkout_schema.sql")).unwrap();
        let db = SalesDb::init(conn).unwrap();
        let line = pos_core::SaleLine {
            product_id: 1,
            barcode: "1".into(),
            name: "FLOUR".into(),
            qty: 4.65,
            unit: Some("lb".into()),
            unit_price: 8000,
            discount: 0,
            gct: 0,
            total: 37200,
        };
        let sale = NewSale {
            user_id: 1,
            session_id: 1,
            lines: vec![line.clone(), pos_core::SaleLine { product_id: 0, barcode: "MISC".into(), ..line }],
            subtotal: 37200,
            gct: 0,
            discount: 0,
            total: 37200,
            method: PayMethod::Cash,
            tender: Tender { cash: Some(40000), card: None, change: 2800 },
            gct_rate: 0.165,
        };
        let saved = db.save_sale(&sale, "T01").unwrap();
        let local: bool = db
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT ABS(strftime('%s', ?1) - strftime('%s', 'now', 'localtime')) < 60", [&saved.created_at], |r| r.get(0))
            .unwrap();
        assert!(local && saved.number == "T01-0001");
    }
}
