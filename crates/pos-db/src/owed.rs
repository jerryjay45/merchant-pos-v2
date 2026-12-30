//! A sale and its stock change as one operation. Receipts and stock are in two database files, and
//! SQLite cannot commit to both at once safely (not in WAL mode), so:
//!
//! 1. the sale, void or refund writes what stock it owes in its own transaction (`stock_owed`);
//! 2. the stock moves in one transaction that also notes the record's ID (`stock_applied`), so it
//!    can never move twice;
//! 3. the note is crossed off.
//!
//! If the program or computer stops in between, [`settle_stock`] finishes the job at the next start.

use pos_core::{clean_qty, StorageError};
use rusqlite::{params, Connection};

use crate::{storage, ProductsStore, SalesStore};

pub(crate) const OWED_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS stock_owed (
    uid     TEXT PRIMARY KEY,
    reason  TEXT NOT NULL,
    lines   TEXT NOT NULL
);";

pub(crate) const APPLIED_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS stock_applied (
    uid TEXT PRIMARY KEY,
    at  TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
);";

/// Stock still to be moved for one sale, void or refund.
#[derive(Debug, Clone, PartialEq)]
pub struct Owed {
    /// The receipt's or refund's ID.
    pub uid: String,
    /// "Sale" or "Void/Refund", as the stock history records it.
    pub reason: String,
    /// (product id, quantity).
    pub lines: Vec<(i64, f64)>,
}

impl Owed {
    /// True when the stock goes back on the shelf.
    pub fn returns_stock(&self) -> bool {
        self.reason != "Sale"
    }
}

/// Call inside the transaction that records the sale or reversal. Misc items (product 0) owe none.
pub(crate) fn owe(conn: &Connection, uid: &str, reason: &str, lines: &[(i64, f64)]) -> rusqlite::Result<()> {
    let real: Vec<(i64, f64)> = lines.iter().filter(|l| l.0 > 0).map(|l| (l.0, clean_qty(l.1))).collect();
    if !real.is_empty() {
        let text = serde_json::to_string(&real).unwrap_or_default();
        conn.execute("INSERT INTO stock_owed (uid, reason, lines) VALUES (?1, ?2, ?3)", params![uid, reason, text])?;
    }
    Ok(())
}

pub(crate) fn owed(conn: &Connection) -> Result<Vec<Owed>, StorageError> {
    let mut stmt = conn.prepare("SELECT uid, reason, lines FROM stock_owed ORDER BY rowid").map_err(storage)?;
    let rows = stmt
        .query_map([], |r| {
            let lines: String = r.get(2)?;
            Ok(Owed { uid: r.get(0)?, reason: r.get(1)?, lines: serde_json::from_str(&lines).unwrap_or_default() })
        })
        .map_err(storage)?
        .collect::<Result<_, _>>()
        .map_err(storage)?;
    Ok(rows)
}

/// Moves whatever stock is still owed. With stock tracking off the notes are just crossed off.
/// What can't be moved stays owed for next time.
pub fn settle_stock(sales: &dyn SalesStore, products: &dyn ProductsStore, tracking: bool) -> Result<(), StorageError> {
    for note in sales.owed_stock()? {
        if tracking {
            products.move_stock_once(&note)?;
        }
        sales.stock_settled(&note.uid)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pos_core::{NewSale, PayMethod, SaleLine, SalesRepository, Tender};

    use super::*;
    use crate::{ProductsDb, SalesDb};

    #[test]
    fn a_sale_owes_its_stock_until_it_has_moved_and_it_moves_once() {
        let sales = SalesDb::open_in_memory().unwrap();
        let products = ProductsDb::open_in_memory().unwrap();
        products.conn.lock().unwrap().execute_batch("INSERT INTO products (id, barcode, name, stock) VALUES (1, '1', 'COLA', 10)").unwrap();
        let stock = || -> f64 { products.conn.lock().unwrap().query_row("SELECT stock FROM products WHERE id = 1", [], |r| r.get(0)).unwrap() };
        let line = |product_id| SaleLine { product_id, barcode: "1".into(), name: "COLA".into(), qty: 3.0, unit: None, unit_price: 100, discount: 0, gct: 0, total: 300 };
        let sale = NewSale {
            user_id: 1,
            session_id: 1,
            lines: vec![line(1), line(0)],
            subtotal: 600,
            gct: 0,
            discount: 0,
            total: 600,
            method: PayMethod::Cash,
            tender: Tender { cash: Some(600), card: None, change: 0 },
            gct_rate: 0.165,
        };

        // "the power goes off" after the sale is saved: the note is there
        sales.save_sale(&sale, "01").unwrap();
        let notes = sales.owed_stock().unwrap();
        assert_eq!((notes.len(), notes[0].lines.clone(), notes[0].returns_stock(), stock()), (1, vec![(1, 3.0)], false, 10.0));

        // "and again" after the stock moved but before the note was crossed off
        products.move_stock_once(&notes[0]).unwrap();
        settle_stock(&sales, &products, true).unwrap();
        assert_eq!((stock(), sales.owed_stock().unwrap().len()), (7.0, 0));

        // a void owes it back
        let id = sales.receipt_page("", &[], "", ("", ""), 0, 1).unwrap().1[0].id;
        sales.void_receipt(id, 1, "x").unwrap();
        settle_stock(&sales, &products, true).unwrap();
        settle_stock(&sales, &products, true).unwrap();
        assert_eq!(stock(), 10.0);

        // tracking off: nothing moves and nothing piles up
        sales.save_sale(&sale, "01").unwrap();
        settle_stock(&sales, &products, false).unwrap();
        assert_eq!((stock(), sales.owed_stock().unwrap().len()), (10.0, 0));
    }
}
