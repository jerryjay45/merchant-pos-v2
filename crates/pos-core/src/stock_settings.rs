//! Inventory > Stock Settings: whether stock is tracked, whether cashiers get a low-stock warning,
//! and what "low" means. Same three settings, keys and limits as the Python tab
//! (`stock_tracking`, `low_stock_warning`, `low_stock_threshold`; 1 to 999, default 5).

use crate::repo::{ConfigRepository, StorageError};

pub const MIN_THRESHOLD: i64 = 1;
pub const MAX_THRESHOLD: i64 = 999;
pub const DEFAULT_THRESHOLD: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockSettings {
    /// Stock goes down on every sale and up on voids and refunds.
    pub tracking: bool,
    /// Cashiers see a warning when a product's stock is at or below the threshold.
    pub low_warning: bool,
    /// "Low" means this many units or fewer.
    pub threshold: i64,
}

impl Default for StockSettings {
    fn default() -> Self {
        Self { tracking: false, low_warning: false, threshold: DEFAULT_THRESHOLD }
    }
}

impl StockSettings {
    /// What is stored now. A threshold outside 1 to 999 (or not a number) is shown as the nearest
    /// value the page accepts, the way the Python spin box does.
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Result<Self, StorageError> {
        let d = Self::default();
        Ok(Self {
            tracking: config.get_bool("stock_tracking", d.tracking)?,
            low_warning: config.get_bool("low_stock_warning", d.low_warning)?,
            threshold: config.get_int("low_stock_threshold", d.threshold)?.clamp(MIN_THRESHOLD, MAX_THRESHOLD),
        })
    }

    /// The settings rows to write, all in one go.
    pub fn pairs(&self) -> Vec<(String, String)> {
        let flag = |b: bool| if b { "1" } else { "0" }.to_string();
        vec![
            ("stock_tracking".into(), flag(self.tracking)),
            ("low_stock_warning".into(), flag(self.low_warning)),
            ("low_stock_threshold".into(), self.threshold.to_string()),
        ]
    }

    pub fn save(&self, config: &(impl ConfigRepository + ?Sized)) -> Result<(), StorageError> {
        config.set_many(&self.pairs())
    }
}

/// The threshold box: a whole number from 1 to 999.
pub fn parse_threshold(text: &str) -> Result<i64, String> {
    let msg = || format!("Enter the low-stock limit as a whole number from {MIN_THRESHOLD} to {MAX_THRESHOLD}.");
    let n: i64 = text.trim().parse().map_err(|_| msg())?;
    if (MIN_THRESHOLD..=MAX_THRESHOLD).contains(&n) { Ok(n) } else { Err(msg()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_threshold_is_a_whole_number_from_1_to_999() {
        assert_eq!(parse_threshold(" 5 "), Ok(5));
        assert_eq!(parse_threshold("999"), Ok(999));
        for bad in ["", "0", "1000", "-3", "2.5", "five"] {
            assert_eq!(parse_threshold(bad).unwrap_err(), "Enter the low-stock limit as a whole number from 1 to 999.", "{bad:?}");
        }
    }

    #[test]
    fn settings_are_written_the_way_python_reads_them() {
        let s = StockSettings { tracking: true, low_warning: false, threshold: 12 };
        assert_eq!(
            s.pairs(),
            [("stock_tracking".to_string(), "1".to_string()), ("low_stock_warning".into(), "0".into()), ("low_stock_threshold".into(), "12".into())]
        );
        assert_eq!(StockSettings::default(), StockSettings { tracking: false, low_warning: false, threshold: 5 });
    }
}
