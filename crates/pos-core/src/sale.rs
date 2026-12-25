//! Taking payment (ui/cashier/checkout_dialog.py) and what a sale stores. Amounts are cents.

use crate::{format_money, StorageError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PayMethod {
    #[default]
    Cash,
    Card,
    Split,
}

impl PayMethod {
    /// As stored in `receipts.payment_method`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::Card => "card",
            Self::Split => "split",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tender {
    /// The cash handed over (`None` for card).
    pub cash: Option<i64>,
    pub card: Option<i64>,
    pub change: i64,
}

fn amount(text: &str) -> Result<i64, String> {
    let t = text.trim().replace([',', '$'], "");
    if t.is_empty() {
        return Ok(0);
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() && (0.0..=1e9).contains(&v) => Ok(crate::to_cents(v)),
        _ => Err("Please enter a valid amount.".into()),
    }
}

/// Checks what was typed against the total.
pub fn settle(method: PayMethod, total: i64, cash: &str, card: &str, symbol: &str) -> Result<Tender, String> {
    let money = |c| format_money(c, symbol);
    match method {
        PayMethod::Card => Ok(Tender { cash: None, card: Some(total), change: 0 }),
        PayMethod::Cash => {
            let paid = amount(cash)?;
            if paid < total {
                return Err(format!("Cash ({}) is short by {}.", money(paid), money(total - paid)));
            }
            Ok(Tender { cash: Some(paid), card: None, change: paid - total })
        }
        PayMethod::Split => {
            let (cash, card) = (amount(cash)?, amount(card)?);
            // change never comes off a card
            if card > total {
                return Err(format!("The card part can't be more than the total ({}).", money(total)));
            }
            if cash + card < total {
                return Err(format!("Cash and card together are short by {}.", money(total - cash - card)));
            }
            Ok(Tender { cash: Some(cash), card: Some(card), change: cash + card - total })
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SaleLine {
    pub product_id: i64,
    pub barcode: String,
    pub name: String,
    pub qty: f64,
    pub unit: Option<String>,
    pub unit_price: i64,
    pub discount: i64,
    pub gct: i64,
    pub total: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewSale {
    pub user_id: i64,
    pub session_id: i64,
    pub lines: Vec<SaleLine>,
    pub subtotal: i64,
    pub gct: i64,
    pub discount: i64,
    pub total: i64,
    pub method: PayMethod,
    pub tender: Tender,
    pub gct_rate: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSale {
    /// "T01-0042".
    pub number: String,
    /// "2026-12-25 10:30:00".
    pub created_at: String,
}

pub trait SalesRepository: Send + Sync {
    /// The sale and its lines, all or nothing.
    fn save_sale(&self, sale: &NewSale, terminal_id: &str) -> Result<SavedSale, StorageError>;
}

/// The cashier's shift.
pub trait ShiftRepository: Send + Sync {
    fn open_shift(&self, user_id: i64) -> Result<Option<i64>, StorageError>;
    fn start_shift(&self, user_id: i64, float_cents: i64) -> Result<i64, StorageError>;
    fn add_shift_sales(&self, session_id: i64, cents: i64) -> Result<(), StorageError>;
}

/// Takes a whole sale's quantities off stock, all or nothing.
pub trait SaleStock: Send + Sync {
    fn take_sold(&self, lines: &[(i64, f64)]) -> Result<(), StorageError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_must_cover_the_total_and_change_comes_from_cash() {
        let s = |m, cash, card| settle(m, 1047, cash, card, "$");
        assert_eq!(s(PayMethod::Cash, "20", "").unwrap(), Tender { cash: Some(2000), card: None, change: 953 });
        assert!(s(PayMethod::Cash, "10", "").is_err() && s(PayMethod::Cash, "ten", "").is_err());
        assert_eq!(s(PayMethod::Card, "", "").unwrap(), Tender { cash: None, card: Some(1047), change: 0 });
        assert_eq!(s(PayMethod::Split, "5", "6").unwrap().change, 53);
        assert!(s(PayMethod::Split, "5", "5").is_err() && s(PayMethod::Split, "0", "20").is_err());
    }
}
