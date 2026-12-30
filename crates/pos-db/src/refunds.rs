//! Voids and refunds (core/db_checkout.py), written to the tables the Python app uses, so either
//! app reads what the other did.
//!
//! A void cancels a whole sale. A refund gives back some or all of what is left on its lines. Who
//! may pay, and whether the sale's shift is still open, are checked by the caller: sessions live
//! in another database.

use pos_core::{receipt_format::RefundedItem, clean_qty, fmt_qty, StorageError};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::{storage, SalesDb};

/// `paid_session_id` of a refund paid from the office / safe: no shift's drawer.
pub const OFFICE_PAID: i64 = 0;

/// A receipt line and how much of it can still be given back.
#[derive(Debug, Clone, PartialEq)]
pub struct RefundableLine {
    pub item_id: i64,
    /// 0 for a misc item: no stock.
    pub product_id: i64,
    pub name: String,
    pub unit: Option<String>,
    pub sold: f64,
    pub left: f64,
    pub line_total: f64,
    /// Money already given back on this line.
    pub refunded: f64,
}

impl RefundableLine {
    /// The share of the line's total for `qty` of it, to cents.
    pub fn amount(&self, qty: f64) -> f64 {
        if self.sold <= 0.0 {
            return 0.0;
        }
        let cents = |v: f64| format!("{v:.2}").parse().unwrap_or(0.0);
        let unpaid: f64 = cents((self.line_total - self.refunded).max(0.0));
        // the last of a line pays whatever is left, so rounded parts add up to what was paid
        if clean_qty(qty) >= self.left {
            unpaid
        } else {
            f64::min(cents(self.line_total / self.sold * qty), unpaid)
        }
    }
}

/// What a void or refund did: for the slip and the stock.
#[derive(Debug, Clone, PartialEq)]
pub struct Reversal {
    pub amount: f64,
    /// "void", "full" or "partial".
    pub kind: &'static str,
    /// (product id, quantity) to put back.
    pub stock: Vec<(i64, f64)>,
    /// What was given back, for the slip (empty for a void: its slip lists the sale).
    pub items: Vec<RefundedItem>,
}

fn lines(conn: &Connection, receipt_id: i64) -> Result<Vec<RefundableLine>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT ri.id, COALESCE(ri.product_id, 0), ri.product_name, ri.unit, ri.quantity, ri.line_total,
                    COALESCE((SELECT SUM(quantity) FROM refund_items rfi WHERE rfi.receipt_item_id = ri.id), 0),
                    COALESCE((SELECT SUM(line_amount) FROM refund_items rfi WHERE rfi.receipt_item_id = ri.id), 0)
             FROM receipt_items ri WHERE ri.receipt_id = ?1 ORDER BY ri.id",
        )
        .map_err(storage)?;
    let rows = stmt
        .query_map([receipt_id], |r| {
            let sold: f64 = r.get(4)?;
            let back: f64 = r.get(6)?;
            Ok(RefundableLine {
                item_id: r.get(0)?,
                product_id: r.get(1)?,
                name: r.get(2)?,
                unit: r.get(3)?,
                sold: clean_qty(sold),
                left: clean_qty((sold - back).max(0.0)),
                line_total: r.get(5)?,
                refunded: r.get(7)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<_, _>>()
        .map_err(storage)?;
    Ok(rows)
}

fn refunded_before(conn: &Connection, receipt_id: i64) -> Result<bool, StorageError> {
    conn.query_row("SELECT 1 FROM refunds WHERE receipt_id = ?1 LIMIT 1", [receipt_id], |_| Ok(()))
        .optional()
        .map(|found| found.is_some())
        .map_err(storage)
}

fn status_of(conn: &Connection, receipt_id: i64) -> Result<String, String> {
    conn.query_row("SELECT status FROM receipts WHERE id = ?1", [receipt_id], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "That receipt is no longer there.".to_string())
}

fn record(conn: &Connection, receipt_id: i64, by: i64, kind: &str, reason: &str, paid: Option<i64>, items: &[(i64, f64, f64)], stock: &[(i64, f64)]) -> rusqlite::Result<f64> {
    let total: f64 = format!("{:.2}", items.iter().map(|i| i.2).sum::<f64>()).parse().unwrap_or(0.0);
    conn.execute(
        "INSERT INTO refunds (receipt_id, user_id, refund_type, reason, amount, paid_session_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![receipt_id, by, kind, reason, total, paid],
    )?;
    let refund = conn.last_insert_rowid();
    let uid: String = conn.query_row("SELECT uid FROM refunds WHERE id = ?1", [refund], |r| r.get(0))?;
    crate::owed::owe(conn, &uid, "Void/Refund", stock)?;
    for (item, qty, amount) in items {
        conn.execute("INSERT INTO refund_items (refund_id, receipt_item_id, quantity, line_amount) VALUES (?1, ?2, ?3, ?4)", params![refund, item, qty, amount])?;
    }
    Ok(total)
}

impl SalesDb {
    pub fn refundable(&self, receipt_id: i64) -> Result<Vec<RefundableLine>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        lines(&conn, receipt_id)
    }

    /// Anything voided, refunded or exchanged on it already.
    pub fn was_refunded(&self, receipt_id: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        refunded_before(&conn, receipt_id)
    }

    /// The shift the sale was made in.
    pub fn receipt_session(&self, receipt_id: i64) -> Result<i64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT session_id FROM receipts WHERE id = ?1", [receipt_id], |r| r.get(0)).map_err(storage)
    }

    /// Cancels a completed sale that nothing has been refunded on.
    pub fn void_receipt(&self, receipt_id: i64, by: i64, reason: &str) -> Result<Reversal, String> {
        let text = |e: rusqlite::Error| e.to_string();
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        // holds the database from the checks to the write, so two people can't both do it
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(text)?;
        if status_of(&tx, receipt_id)? != "completed" {
            return Err("Only a completed receipt can be voided.".into());
        }
        if refunded_before(&tx, receipt_id).map_err(|e| e.to_string())? {
            return Err("Part of this receipt was already refunded or exchanged. Refund the rest instead.".into());
        }
        let all = lines(&tx, receipt_id).map_err(|e| e.to_string())?;
        tx.execute("UPDATE receipts SET status = 'voided' WHERE id = ?1", [receipt_id]).map_err(text)?;
        let items: Vec<(i64, f64, f64)> = all.iter().filter(|l| l.sold > 0.0).map(|l| (l.item_id, l.sold, l.amount(l.sold))).collect();
        let stock: Vec<(i64, f64)> = all.iter().filter(|l| l.product_id > 0).map(|l| (l.product_id, l.sold)).collect();
        let amount = record(&tx, receipt_id, by, "void", reason, None, &items, &stock).map_err(text)?;
        tx.commit().map_err(text)?;
        Ok(Reversal { amount, kind: "void", stock, items: Vec::new() })
    }

    /// Gives back `wanted` (receipt item id, quantity). `paid` is the open shift whose drawer the
    /// money comes from, or [`OFFICE_PAID`].
    pub fn refund_receipt(&self, receipt_id: i64, by: i64, reason: &str, wanted: &[(i64, f64)], paid: i64) -> Result<Reversal, String> {
        let text = |e: rusqlite::Error| e.to_string();
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(text)?;
        if !matches!(status_of(&tx, receipt_id)?.as_str(), "completed" | "refunded") {
            return Err("This receipt can't be refunded.".into());
        }
        let all = lines(&tx, receipt_id).map_err(|e| e.to_string())?;
        let mut items = Vec::new();
        let mut stock = Vec::new();
        let mut given = Vec::new();
        for (item, qty) in wanted {
            let line = all.iter().find(|l| l.item_id == *item).ok_or("That line is not on this receipt.")?;
            let qty = clean_qty(*qty);
            if qty <= 0.0 {
                return Err(format!("The refund quantity for {} must be more than 0.", line.name));
            }
            if qty > line.left || items.iter().any(|(i, _, _)| i == item) {
                return Err(format!("Cannot refund {} of \"{}\": only {} of {} remain.", fmt_qty(qty), line.name, fmt_qty(line.left), fmt_qty(line.sold)));
            }
            items.push((*item, qty, line.amount(qty)));
            given.push(RefundedItem { product_name: line.name.clone(), quantity: qty, unit: line.unit.clone(), amount: line.amount(qty) });
            if line.product_id > 0 {
                stock.push((line.product_id, qty));
            }
        }
        if items.is_empty() {
            return Err("Enter a quantity on at least one line.".into());
        }
        // "full" when this takes everything that was left
        let full = all.iter().filter(|l| l.left > 0.0).all(|l| items.iter().any(|(i, q, _)| *i == l.item_id && *q >= l.left));
        let kind = if full { "full" } else { "partial" };
        let amount = record(&tx, receipt_id, by, kind, reason, Some(paid), &items, &stock).map_err(text)?;
        if lines(&tx, receipt_id).map_err(|e| e.to_string())?.iter().all(|l| l.left <= 0.0) {
            tx.execute("UPDATE receipts SET status = 'refunded' WHERE id = ?1", [receipt_id]).map_err(text)?;
        }
        tx.commit().map_err(text)?;
        Ok(Reversal { amount, kind, stock, items: given })
    }
}

#[cfg(test)]
mod tests {
    use pos_core::{NewSale, PayMethod, SaleLine, SalesRepository, Tender};

    use super::*;

    fn line(product_id: i64, name: &str, qty: f64, total: i64) -> SaleLine {
        SaleLine { product_id, barcode: "1".into(), name: name.into(), qty, unit: None, unit_price: 0, discount: 0, gct: 0, total }
    }

    fn sale(db: &SalesDb) -> i64 {
        let s = NewSale {
            user_id: 1,
            session_id: 7,
            lines: vec![line(1, "COLA", 3.0, 10_000), line(0, "MISC", 1.0, 500)],
            subtotal: 10_500,
            gct: 0,
            discount: 0,
            total: 10_500,
            method: PayMethod::Cash,
            tender: Tender { cash: Some(10_500), card: None, change: 0 },
            gct_rate: 0.165,
        };
        db.save_sale(&s, "01").unwrap();
        db.conn.lock().unwrap().query_row("SELECT MAX(id) FROM receipts", [], |r| r.get(0)).unwrap()
    }

    fn status(db: &SalesDb, id: i64) -> String {
        status_of(&db.conn.lock().unwrap(), id).unwrap()
    }

    #[test]
    fn refunds_never_exceed_what_is_left_and_a_refunded_sale_cannot_be_voided() {
        let db = SalesDb::open_in_memory().unwrap();
        let id = sale(&db);
        let cola = db.refundable(id).unwrap()[0].clone();
        assert!(db.refund_receipt(id, 2, "x", &[(cola.item_id, 4.0)], 7).unwrap_err().contains("only 3 of 3"));
        assert!(db.refund_receipt(id, 2, "x", &[(cola.item_id, 2.0), (cola.item_id, 2.0)], 7).is_err());
        assert!(db.refund_receipt(id, 2, "x", &[], 7).is_err());
        assert!(!db.was_refunded(id).unwrap(), "a refused refund records nothing");

        let done = db.refund_receipt(id, 2, "damaged", &[(cola.item_id, 1.0)], 7).unwrap();
        assert_eq!((done.amount, done.kind, done.stock.clone()), (33.33, "partial", vec![(1, 1.0)]));
        assert_eq!((done.items[0].product_name.as_str(), done.items[0].amount), ("COLA", 33.33));
        assert_eq!(status(&db, id), "completed");
        assert!(db.void_receipt(id, 2, "x").unwrap_err().contains("already refunded"));

        let misc = db.refundable(id).unwrap()[1].clone();
        let done = db.refund_receipt(id, 2, "rest", &[(cola.item_id, 2.0), (misc.item_id, 1.0)], OFFICE_PAID).unwrap();
        assert_eq!((done.amount, done.kind, done.stock.len()), (71.67, "full", 1));
        assert_eq!(status(&db, id), "refunded");
    }

    #[test]
    fn refunding_one_at_a_time_returns_exactly_what_was_paid() {
        let db = SalesDb::open_in_memory().unwrap();
        let id = sale(&db);
        let cola = db.refundable(id).unwrap()[0].item_id;
        let amounts: Vec<f64> = (0..3).map(|_| db.refund_receipt(id, 2, "x", &[(cola, 1.0)], 7).unwrap().amount).collect();
        assert_eq!(amounts, [33.33, 33.33, 33.34]);
    }

    #[test]
    fn a_void_takes_the_whole_sale_once() {
        let db = SalesDb::open_in_memory().unwrap();
        let id = sale(&db);
        let done = db.void_receipt(id, 2, "wrong items").unwrap();
        assert_eq!((done.amount, done.stock.clone()), (105.0, vec![(1, 3.0)]));
        assert_eq!(status(&db, id), "voided");
        assert!(db.void_receipt(id, 2, "again").is_err());
        assert!(db.refund_receipt(id, 2, "x", &[(1, 1.0)], 7).is_err());
    }
}

/// One void or refund already made on a receipt.
#[derive(Debug, Clone, PartialEq)]
pub struct PastRefund {
    /// "void", "partial", "full" or "exchange".
    pub kind: String,
    pub amount: f64,
    pub reason: String,
    pub by: i64,
    pub at: String,
}

impl SalesDb {
    /// Oldest first.
    pub fn refund_history(&self, receipt_id: i64) -> Result<Vec<PastRefund>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn.prepare("SELECT refund_type, amount, reason, user_id, created_at FROM refunds WHERE receipt_id = ?1 ORDER BY id").map_err(storage)?;
        let rows = stmt
            .query_map([receipt_id], |r| Ok(PastRefund { kind: r.get(0)?, amount: r.get(1)?, reason: r.get(2)?, by: r.get(3)?, at: r.get(4)? }))
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        Ok(rows)
    }
}
