//! A cashier's shift and its cash drawer, the rules of Python's `core/cash_drawer.py`:
//!
//!   expected = opening float + cash sales - cash refunds - paid-outs - safe drops
//!   variance = counted - expected            (negative = the drawer is short)

use crate::repo::{ConfigRepository, StorageError};

/// Setup > Cash Drawer: who counts the drawer when a shift ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CountBy {
    #[default]
    Nobody,
    Cashier,
    Supervisor,
}

impl CountBy {
    pub const ALL: [CountBy; 3] = [CountBy::Nobody, CountBy::Cashier, CountBy::Supervisor];

    pub fn key(self) -> &'static str {
        match self {
            CountBy::Nobody => "nobody",
            CountBy::Cashier => "cashier",
            CountBy::Supervisor => "supervisor",
        }
    }

    pub fn from_key(key: &str) -> Option<CountBy> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }

    /// The saved choice. A database from before it existed had two switches, read as Python's
    /// upgrade reads them.
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<CountBy, StorageError> {
        if let Some(saved) = config.get("cash_drawer_count_by")? {
            return Ok(Self::from_key(&saved).unwrap_or_default());
        }
        let tracking = config.get("cash_drawer_enabled")?.as_deref() == Some("1");
        let counting = config.get("cash_drawer_count_enabled")?.as_deref().unwrap_or("1") == "1";
        Ok(if tracking && counting { CountBy::Supervisor } else { CountBy::Nobody })
    }
}

/// An amount of cash as typed, 0 or more, in cents.
pub fn parse_cash(text: &str) -> Result<i64, String> {
    let t = text.trim().replace([',', '$'], "");
    t.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && (0.0..=10_000_000.0).contains(v))
        .map(|v| (v * 100.0).round() as i64)
        .ok_or_else(|| "Enter an amount of 0 or more, like 1500 or 1500.50.".to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Shift {
    pub open: bool,
    /// Cents; None only for sessions an old version opened with tracking off.
    pub float: Option<i64>,
    pub float_confirmed: bool,
}

impl Shift {
    /// The float to agree before selling, when nobody has yet.
    pub fn unconfirmed_float(&self) -> Option<i64> {
        self.float.filter(|f| self.open && *f > 0 && !self.float_confirmed)
    }
}

/// What should be in the drawer, in cents.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShiftCash {
    pub float: i64,
    pub cash_sales: i64,
    pub cash_refunds: i64,
    pub paid_outs: i64,
    pub safe_drops: i64,
}

impl ShiftCash {
    pub fn expected(&self) -> i64 {
        self.float + self.cash_sales - self.cash_refunds - self.paid_outs - self.safe_drops
    }
}

/// What the sales record knows about a shift, in cents.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShiftTakings {
    /// Everything not voided.
    pub total_sales: i64,
    pub cash_sales: i64,
    pub cash_refunds: i64,
}

pub trait DrawerRepository: Send + Sync {
    fn shift_state(&self, session_id: i64) -> Result<Shift, StorageError>;
    fn confirm_float(&self, session_id: i64) -> Result<(), StorageError>;
    /// A supervisor or manager changes an open shift's float; logged, and counts as agreed.
    fn set_float(&self, session_id: i64, cents: i64, by: i64) -> Result<(), StorageError>;
    /// False when it was already closed.
    fn close_shift(&self, session_id: i64, total_sales: i64, by: i64) -> Result<bool, StorageError>;
    /// The cashier's blind count of their closed shift, saved once.
    fn set_cashier_count(&self, session_id: i64, cents: i64, cashier: i64) -> Result<(), StorageError>;
    /// The count of record, by a supervisor or manager; logged.
    fn set_count(&self, session_id: i64, cents: i64, by: i64) -> Result<(), StorageError>;
    /// (paid-outs, safe drops) not voided, in cents.
    fn cash_removed(&self, session_id: i64) -> Result<(i64, i64), StorageError>;
}

pub trait TakingsRepository: Send + Sync {
    fn takings(&self, session_id: i64) -> Result<ShiftTakings, StorageError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_cash_and_typed_amounts() {
        let cash = ShiftCash { float: 500_000, cash_sales: 123_450, cash_refunds: 5_000, paid_outs: 2_000, safe_drops: 100_000 };
        assert_eq!(cash.expected(), 516_450);
        assert_eq!(parse_cash(" $5,164.50 "), Ok(516_450));
        assert_eq!(parse_cash("0"), Ok(0));
        assert!(parse_cash("").is_err() && parse_cash("-1").is_err() && parse_cash("nan").is_err());
    }
}
