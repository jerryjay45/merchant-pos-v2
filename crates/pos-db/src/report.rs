//! What a session report needs, gathered from the three databases (Python's `print_session` and the
//! `session_*` queries of core/db_checkout.py).

use pos_core::{
    receipt_format::{CashRemoved, Receipt, RefundPaid, SaleItem, SessionInfo, SessionMoney, SessionTotals, VoidedReceipt},
    StorageError,
};
use rusqlite::{params, OptionalExtension};

use crate::{storage, ProductsDb, SalesDb, UsersDb};

/// The sales side of a report. `by` holds user ids, named by the caller.
#[derive(Debug, Default)]
pub struct SalesFigures {
    pub totals: SessionTotals,
    pub money: SessionMoney,
    /// (product id, quantity, line total) of every line not voided.
    pub lines: Vec<(i64, f64, f64)>,
    pub voided: Vec<(VoidedReceipt, Option<i64>)>,
    pub refunds: Vec<(RefundPaid, Option<i64>)>,
}

/// The session row and who did what to it.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SessionRecord {
    pub info: SessionInfo,
    pub cashier: String,
    pub opened_by: String,
    pub closed_by: String,
    pub counted: Option<f64>,
    pub counted_by: Option<String>,
    pub cashier_count: Option<f64>,
    pub drawer_opens: i64,
    pub removed: Vec<CashRemoved>,
}

const PAID_BY_SESSION: &str = "(rf.paid_session_id = ?1 OR (rf.paid_session_id IS NULL AND r.session_id = ?1))";

impl SalesDb {
    pub fn session_figures(&self, session_id: i64) -> Result<SalesFigures, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut out = SalesFigures::default();
        conn.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN status <> 'voided' THEN total END), 0),
                    COALESCE(SUM(CASE WHEN status <> 'voided' THEN gct_amount END), 0),
                    COALESCE(SUM(CASE WHEN status <> 'voided' THEN discount_amount END), 0),
                    COUNT(CASE WHEN status = 'voided' THEN 1 END),
                    COUNT(CASE WHEN status = 'refunded' THEN 1 END),
                    COALESCE(SUM(CASE WHEN status <> 'voided' THEN
                        CASE payment_method WHEN 'cash' THEN total WHEN 'split' THEN total - COALESCE(card_amount, 0) ELSE 0 END END), 0),
                    COALESCE(SUM(CASE WHEN status <> 'voided' THEN
                        CASE payment_method WHEN 'card' THEN total WHEN 'split' THEN COALESCE(card_amount, 0) ELSE 0 END END), 0)
             FROM receipts WHERE session_id = ?1",
            [session_id],
            |r| {
                out.totals = SessionTotals {
                    transaction_count: r.get(0)?,
                    total_sales: r.get(1)?,
                    total_gct: r.get(2)?,
                    total_discount: r.get(3)?,
                    voided_count: r.get(4)?,
                    refunded_count: r.get(5)?,
                };
                out.money = SessionMoney { gross: r.get(1)?, gct_net: r.get(2)?, cash: r.get(6)?, card: r.get(7)?, ..Default::default() };
                Ok(())
            },
        )
        .map_err(storage)?;
        let number = |order: &str| {
            conn.query_row(&format!("SELECT receipt_number FROM receipts WHERE session_id = ?1 ORDER BY id {order} LIMIT 1"), [session_id], |r| r.get::<_, String>(0))
                .optional()
                .map_err(storage)
        };
        (out.money.first_receipt, out.money.last_receipt) = (number("ASC")?, number("DESC")?);
        let mut stmt = conn.prepare("SELECT DISTINCT gct_rate FROM receipts WHERE session_id = ?1 AND status <> 'voided'").map_err(storage)?;
        let rates: Vec<Option<f64>> = stmt.query_map([session_id], |r| r.get(0)).map_err(storage)?.collect::<Result<_, _>>().map_err(storage)?;
        out.money.gct_rate = match rates[..] {
            [rate] => rate,
            _ => None,
        };
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(ri.product_id, 0), ri.quantity, ri.line_total FROM receipt_items ri
                 JOIN receipts r ON r.id = ri.receipt_id WHERE r.session_id = ?1 AND r.status <> 'voided'",
            )
            .map_err(storage)?;
        out.lines = stmt.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(storage)?.collect::<Result<_, _>>().map_err(storage)?;

        // voids and refunds are written by the Python app; a till without them has no table
        let has_refunds = conn.prepare("SELECT paid_session_id FROM refunds LIMIT 0").is_ok();
        let void_join = if has_refunds { "LEFT JOIN refunds rf ON rf.receipt_id = r.id AND rf.refund_type = 'void'" } else { "" };
        let void_cols = if has_refunds { "rf.reason, rf.created_at, rf.user_id" } else { "NULL, NULL, NULL" };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT r.receipt_number, r.total, r.created_at, {void_cols} FROM receipts r {void_join}
                 WHERE r.session_id = ?1 AND r.status = 'voided' ORDER BY r.created_at"
            ))
            .map_err(storage)?;
        out.voided = stmt
            .query_map([session_id], |r| {
                let v = VoidedReceipt { receipt_number: r.get(0)?, total: r.get(1)?, created_at: r.get(2)?, reason: r.get(3)?, voided_at: r.get(4)?, voided_by_name: None };
                Ok((v, r.get(5)?))
            })
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        if !has_refunds {
            return Ok(out);
        }
        let mut stmt = conn
            .prepare(&format!(
                "SELECT r.receipt_number, rf.amount, rf.reason, rf.user_id,
                        COALESCE((SELECT SUM(ri.gct_amount * rfi.quantity / ri.quantity) FROM refund_items rfi
                                  JOIN receipt_items ri ON ri.id = rfi.receipt_item_id WHERE rfi.refund_id = rf.id), 0)
                 FROM refunds rf JOIN receipts r ON r.id = rf.receipt_id
                 WHERE r.status <> 'voided' AND rf.refund_type IN ('partial', 'full') AND {PAID_BY_SESSION} ORDER BY rf.id"
            ))
            .map_err(storage)?;
        let paid: Vec<(RefundPaid, Option<i64>, f64)> = stmt
            .query_map([session_id], |r| {
                Ok((RefundPaid { receipt_number: r.get(0)?, amount: r.get(1)?, reason: r.get(2)?, by_name: None }, r.get(3)?, r.get(4)?))
            })
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        for (refund, by, gct) in paid {
            out.money.refunds += refund.amount;
            out.money.gct_net -= gct;
            out.refunds.push((refund, by));
        }
        out.money.exchanges = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM refunds rf JOIN receipts r ON r.id = rf.receipt_id WHERE rf.refund_type = 'exchange' AND {PAID_BY_SESSION}"),
                [session_id],
                |r| r.get(0),
            )
            .map_err(storage)?;
        Ok(out)
    }
}

impl UsersDb {
    pub fn full_name(&self, user_id: Option<i64>) -> String {
        let Ok(conn) = self.conn.lock() else { return String::new() };
        conn.query_row("SELECT full_name FROM users WHERE id = ?1", [user_id], |r| r.get(0)).unwrap_or_default()
    }

    pub fn session_record(&self, session_id: i64) -> Result<SessionRecord, StorageError> {
        let mut out = {
            let conn = self.conn.lock().map_err(storage)?;
            conn.query_row(
                "SELECT s.id, s.user_id, s.cashier_seq, s.status, s.opened_at, s.closed_at, s.counted_cash, s.cashier_count,
                        u.full_name, o.full_name, c.full_name, n.full_name,
                        (SELECT COUNT(*) FROM drawer_opens d WHERE d.session_id = s.id)
                 FROM sessions s LEFT JOIN users u ON u.id = s.user_id LEFT JOIN users o ON o.id = s.opened_by
                 LEFT JOIN users c ON c.id = s.closed_by LEFT JOIN users n ON n.id = s.counted_by WHERE s.id = ?1",
                [session_id],
                |r| {
                    let text = |i: usize| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
                    Ok(SessionRecord {
                        info: SessionInfo { id: r.get(0)?, user_id: r.get(1)?, cashier_seq: r.get(2)?, status: r.get(3)?, opened_at: r.get(4)?, closed_at: r.get(5)? },
                        counted: r.get(6)?,
                        cashier_count: r.get(7)?,
                        cashier: text(8)?,
                        opened_by: text(9)?,
                        closed_by: text(10)?,
                        counted_by: r.get(11)?,
                        drawer_opens: r.get(12)?,
                        removed: Vec::new(),
                    })
                },
            )
            .optional()
            .map_err(storage)?
            .ok_or_else(|| StorageError("That session no longer exists.".into()))?
        };
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT p.kind, p.amount, p.reason, u.full_name FROM session_paid_outs p LEFT JOIN users u ON u.id = p.recorded_by
                 WHERE p.session_id = ?1 AND p.voided_at IS NULL ORDER BY p.id",
            )
            .map_err(storage)?;
        out.removed = stmt
            .query_map([session_id], |r| {
                Ok(CashRemoved { safe_drop: r.get::<_, String>(0)? == "safe_drop", amount: r.get(1)?, reason: r.get(2)?, recorded_by_name: r.get(3)? })
            })
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        Ok(out)
    }

    /// A paid-out needs a reason; a safe drop's is optional. Both lower the expected cash.
    pub fn add_paid_out(&self, session_id: i64, cents: i64, reason: &str, safe_drop: bool, by: i64) -> Result<(), String> {
        if cents <= 0 {
            return Err("Enter an amount greater than 0.".into());
        }
        let reason: String = reason.trim().chars().take(120).collect();
        let reason = match (reason.is_empty(), safe_drop) {
            (true, false) => return Err("Enter a reason for the paid-out.".into()),
            (true, true) => "Safe drop".to_string(),
            _ => reason,
        };
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let added = conn
            .execute(
                "INSERT INTO session_paid_outs (session_id, amount, reason, kind, recorded_by)
                 SELECT id, ?2, ?3, ?4, ?5 FROM sessions WHERE id = ?1 AND status = 'open' AND float_amount IS NOT NULL",
                params![session_id, cents as f64 / 100.0, reason, if safe_drop { "safe_drop" } else { "paid_out" }, by],
            )
            .map_err(|e| e.to_string())?;
        if added == 0 {
            return Err("This session is closed or has no float recorded, so it can't be saved.".into());
        }
        Ok(())
    }

    /// A drawer opened without a sale: whose till, and who allowed it.
    pub fn log_drawer_open(&self, authorised_by: i64, user_id: i64, session_id: Option<i64>) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute("INSERT INTO drawer_opens (session_id, user_id, authorised_by) VALUES (?1, ?2, ?3)", params![session_id, user_id, authorised_by]).map_err(storage)?;
        Ok(())
    }
}

impl ProductsDb {
    /// The product's group, as the report's breakdown names it.
    pub fn group_name_of(&self, product_id: i64) -> String {
        let name = self.conn.lock().ok().and_then(|conn| {
            conn.query_row("SELECT g.name FROM products p JOIN groups g ON g.id = p.group_id WHERE p.id = ?1", [product_id], |r| r.get::<_, String>(0)).ok()
        });
        name.unwrap_or_else(|| "Ungrouped".into())
    }
}

// ── the Reports page ──

/// Receipts of a session with their lines, voids left out, oldest first.
impl SalesDb {
    pub fn session_receipts(&self, session_id: i64) -> Result<Vec<Receipt>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, receipt_number, created_at, payment_method, gct_rate, subtotal, gct_amount, discount_amount, total,
                        COALESCE(cash_tendered, 0), COALESCE(change_given, 0), COALESCE(card_amount, 0), status
                 FROM receipts WHERE session_id = ?1 AND status <> 'voided' ORDER BY id",
            )
            .map_err(storage)?;
        let mut found = stmt
            .query_map([session_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    Receipt {
                        receipt_number: r.get(1)?,
                        created_at: r.get(2)?,
                        payment_method: r.get(3)?,
                        gct_rate: r.get(4)?,
                        subtotal: r.get(5)?,
                        gct_amount: r.get(6)?,
                        discount_amount: r.get(7)?,
                        total: r.get(8)?,
                        cash_tendered: r.get(9)?,
                        change_given: r.get(10)?,
                        card_amount: r.get(11)?,
                        status: r.get(12)?,
                        cashier_name: None,
                        items: Vec::new(),
                    },
                ))
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let mut items = conn
            .prepare("SELECT product_name, quantity, unit_price, gct_amount, line_total, discount_amount, unit FROM receipt_items WHERE receipt_id = ?1 ORDER BY id")
            .map_err(storage)?;
        for (id, receipt) in &mut found {
            receipt.items = items
                .query_map([*id], |r| {
                    Ok(SaleItem {
                        product_name: r.get(0)?,
                        quantity: r.get(1)?,
                        unit_price: r.get(2)?,
                        gct_amount: r.get(3)?,
                        line_total: r.get(4)?,
                        discount_amount: r.get(5)?,
                        unit: r.get(6)?,
                    })
                })
                .map_err(storage)?
                .collect::<Result<_, _>>()
                .map_err(storage)?;
        }
        Ok(found.into_iter().map(|f| f.1).collect())
    }
}

impl UsersDb {
    /// A cashier's sessions, newest first.
    pub fn session_ids(&self, user_id: i64) -> Result<Vec<i64>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE user_id = ?1 ORDER BY opened_at DESC, id DESC LIMIT 500").map_err(storage)?;
        let ids = stmt.query_map([user_id], |r| r.get(0)).map_err(storage)?.collect::<Result<_, _>>().map_err(storage)?;
        Ok(ids)
    }

    /// A supervisor opens a cashier's session. Nothing happens if one is already open.
    pub fn open_session_for(&self, user_id: i64, float_cents: Option<i64>, by: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let n = conn
            .execute(
                "INSERT INTO sessions (user_id, opened_by, float_amount, cashier_seq)
                 SELECT ?1, ?2, ?3, (SELECT COALESCE(MAX(cashier_seq), 0) + 1 FROM sessions WHERE user_id = ?1)
                 WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE user_id = ?1 AND status = 'open')",
                params![user_id, by, float_cents.map(|c| c as f64 / 100.0)],
            )
            .map_err(storage)?;
        Ok(n > 0)
    }
}

// ── the Transactions page ──

/// One line of the receipt list.
pub struct ReceiptSummary {
    pub id: i64,
    pub number: String,
    pub user_id: Option<i64>,
    pub created_at: String,
    pub total: f64,
    pub status: String,
}

impl SalesDb {
    /// Newest first: (how many match, the page from `offset`). `search` is part of a receipt
    /// number; `cashiers` are the users whose name matched it. `status` "" = any. `from` and `to`
    /// are whole days (`YYYY-MM-DD`), both included, or "" for every date.
    pub fn receipt_page(&self, search: &str, cashiers: &[i64], status: &str, (from, to): (&str, &str), offset: i64, limit: i64) -> Result<(i64, Vec<ReceiptSummary>), StorageError> {
        let search = search.trim();
        // a part-refunded sale is still "completed" in the table: here it counts as refunded
        const GIVEN_BACK: &str = "EXISTS (SELECT 1 FROM refunds rf WHERE rf.receipt_id = receipts.id AND rf.refund_type IN ('partial', 'full'))";
        let by_status = match status {
            "refunded" => format!("(?1 = 'refunded' AND (status = 'refunded' OR (status = 'completed' AND {GIVEN_BACK})))"),
            "completed" => format!("(status = ?1 AND NOT {GIVEN_BACK})"),
            _ => "(?1 = '' OR status = ?1)".to_string(),
        };
        let ids: Vec<String> = cashiers.iter().map(i64::to_string).collect(); // numbers only
        let by_cashier = if ids.is_empty() { String::new() } else { format!(" OR user_id IN ({})", ids.join(",")) };
        // plain comparisons on created_at, so the date index is used
        let filter = format!(
            "{by_status} AND (?2 = '' OR receipt_number LIKE ?2 ESCAPE '\\'{by_cashier})
             AND (?3 = '' OR created_at >= ?3) AND (?4 = '' OR created_at < date(?4, '+1 day'))"
        );
        let term = if search.is_empty() {
            String::new()
        } else {
            format!("%{}%", search.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
        };
        let conn = self.conn.lock().map_err(storage)?;
        let count = conn
            .query_row(&format!("SELECT COUNT(*) FROM receipts WHERE {filter}"), params![status, term, from, to], |r| r.get(0))
            .map_err(storage)?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, receipt_number, user_id, created_at, total, status FROM receipts WHERE {filter}
                 ORDER BY created_at DESC, id DESC LIMIT ?5 OFFSET ?6"
            ))
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![status, term, from, to, limit, offset], |r| {
                Ok(ReceiptSummary { id: r.get(0)?, number: r.get(1)?, user_id: r.get(2)?, created_at: r.get(3)?, total: r.get(4)?, status: r.get(5)? })
            })
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        Ok((count, rows))
    }

    /// The days of `month` (`YYYY-MM`) that have a receipt, for the calendar's dots.
    pub fn days_with_sales(&self, month: &str) -> Result<Vec<u32>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT CAST(substr(created_at, 9, 2) AS INTEGER) FROM receipts
                 WHERE created_at >= ?1 AND created_at < date(?1, '+1 month') ORDER BY 1",
            )
            .map_err(storage)?;
        let days = stmt.query_map([format!("{month}-01")], |r| r.get(0)).map_err(storage)?;
        days.collect::<Result<_, _>>().map_err(storage)
    }

    /// The receipt with its lines, and who rang it.
    pub fn receipt(&self, id: i64) -> Result<Option<(Receipt, Option<i64>)>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let found = conn
            .query_row(
                "SELECT receipt_number, created_at, payment_method, gct_rate, subtotal, gct_amount, discount_amount, total,
                        COALESCE(cash_tendered, 0), COALESCE(change_given, 0), COALESCE(card_amount, 0), status, user_id
                 FROM receipts WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        Receipt {
                            receipt_number: r.get(0)?,
                            created_at: r.get(1)?,
                            payment_method: r.get(2)?,
                            gct_rate: r.get(3)?,
                            subtotal: r.get(4)?,
                            gct_amount: r.get(5)?,
                            discount_amount: r.get(6)?,
                            total: r.get(7)?,
                            cash_tendered: r.get(8)?,
                            change_given: r.get(9)?,
                            card_amount: r.get(10)?,
                            status: r.get(11)?,
                            cashier_name: None,
                            items: Vec::new(),
                        },
                        r.get::<_, Option<i64>>(12)?,
                    ))
                },
            )
            .optional()
            .map_err(storage)?;
        let Some((mut receipt, user)) = found else { return Ok(None) };
        let mut stmt = conn
            .prepare("SELECT product_name, quantity, unit_price, gct_amount, line_total, discount_amount, unit FROM receipt_items WHERE receipt_id = ?1 ORDER BY id")
            .map_err(storage)?;
        receipt.items = stmt
            .query_map([id], |r| {
                Ok(SaleItem {
                    product_name: r.get(0)?,
                    quantity: r.get(1)?,
                    unit_price: r.get(2)?,
                    gct_amount: r.get(3)?,
                    line_total: r.get(4)?,
                    discount_amount: r.get(5)?,
                    unit: r.get(6)?,
                })
            })
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        Ok(Some((receipt, user)))
    }
}

impl UsersDb {
    /// None when there is no such session any more.
    pub fn session_is_open(&self, session_id: i64) -> Result<Option<bool>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT status = 'open' FROM sessions WHERE id = ?1", [session_id], |r| r.get(0)).optional().map_err(storage)
    }

    /// Open shifts that can pay a refund: (session id, cashier, their user id, their sequence).
    pub fn open_shifts(&self) -> Result<Vec<(i64, String, i64, i64)>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT s.id, COALESCE(u.full_name, ''), s.user_id, COALESCE(s.cashier_seq, s.id) FROM sessions s
                 LEFT JOIN users u ON u.id = s.user_id WHERE s.status = 'open' ORDER BY s.id",
            )
            .map_err(storage)?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(storage)?.collect::<Result<_, _>>().map_err(storage)?;
        Ok(rows)
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    /// Four sales: untouched, part refunded, fully refunded and voided, on three days.
    fn shop() -> SalesDb {
        let db = SalesDb::open_in_memory().unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO receipts (id, receipt_number, user_id, session_id, status, created_at) VALUES
                   (1, 'T01-0001', 1, 1, 'completed', '2026-11-30 23:59:59'),
                   (2, 'T01-0002', 2, 1, 'completed', '2026-12-01 00:00:00'),
                   (3, 'T01-0003', 1, 1, 'refunded',  '2026-12-01 12:00:00'),
                   (4, 'T01-0004', 2, 1, 'voided',    '2026-12-22 09:00:00');
                 INSERT INTO refunds (receipt_id, user_id, refund_type) VALUES (2, 1, 'partial'), (3, 1, 'full'), (4, 1, 'void');",
            )
            .unwrap();
        db
    }

    fn ids(db: &SalesDb, search: &str, cashiers: &[i64], status: &str, range: (&str, &str)) -> Vec<i64> {
        let (count, rows) = db.receipt_page(search, cashiers, status, range, 0, 50).unwrap();
        assert_eq!(count, rows.len() as i64);
        rows.iter().map(|r| r.id).collect()
    }

    const ALL: (&str, &str) = ("", "");

    #[test]
    fn refunded_takes_in_part_refunded_sales_and_completed_leaves_them_out() {
        let db = shop();
        assert_eq!(ids(&db, "", &[], "refunded", ALL), [3, 2]);
        assert_eq!(ids(&db, "", &[], "completed", ALL), [1]);
        assert_eq!(ids(&db, "", &[], "voided", ALL), [4]);
        assert_eq!(ids(&db, "", &[], "", ALL), [4, 3, 2, 1]);
    }

    #[test]
    fn a_date_range_takes_in_both_end_days_and_works_with_the_other_filters() {
        let db = shop();
        assert_eq!(ids(&db, "", &[], "", ("2026-12-01", "2026-12-01")), [3, 2]);
        assert_eq!(ids(&db, "", &[], "", ("2026-11-30", "2026-12-01")), [3, 2, 1]);
        assert_eq!(ids(&db, "0002", &[], "refunded", ("2026-12-01", "2026-12-22")), [2]);
        assert_eq!(ids(&db, "sam", &[2], "", ("2026-12-01", "2026-12-31")), [4, 2]);
        assert_eq!(ids(&db, "0001", &[], "", ("2026-12-01", "2026-12-31")), Vec::<i64>::new());
    }

    #[test]
    fn the_calendar_learns_which_days_had_sales() {
        let db = shop();
        assert_eq!(db.days_with_sales("2026-12").unwrap(), [1, 22]);
        assert_eq!(db.days_with_sales("2026-11").unwrap(), [30]);
        assert_eq!(db.days_with_sales("2026-10").unwrap(), Vec::<u32>::new());
    }
}
