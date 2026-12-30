//! What the screens need from storage, one trait per database. They hold these, never the SQLite
//! types, so a server database can be put behind the same screens: it has to implement exactly
//! what is listed here (and in the `pos_core` traits each one includes).

use pos_core::{
    dbf::DbfRow, receipt_format::Receipt, CatalogRepository, ConfigRepository, DrawerRepository, ProductRepository, QuickKeyRepository,
    SalesRepository, SellItem, SessionRepository, ShiftRepository, StockRepository, StorageError, TakingsRepository,
    TillRepository, UserAdminRepository, UserRepository,
};

use crate::{
    owed::Owed,
    refunds::{PastRefund, RefundableLine, Reversal},
    report::{ReceiptSummary, SalesFigures, SessionRecord},
    ConfigDb, ImportOptions, ImportSummary, ProductsDb, SalesDb, UsersDb,
};

/// Writes the trait and passes each call on to the SQLite type's own method.
macro_rules! store {
    ($(#[$about:meta])* $name:ident: ($($supers:ident)+) for $db:ty {
        $($(#[$doc:meta])* fn $method:ident(&self $(, $arg:ident: $ty:ty)*) -> $out:ty;)*
    }) => {
        $(#[$about])*
        pub trait $name: $($supers +)+ Send + Sync {
            $($(#[$doc])* fn $method(&self $(, $arg: $ty)*) -> $out;)*
        }

        impl $name for $db {
            $(fn $method(&self $(, $arg: $ty)*) -> $out {
                <$db>::$method(self $(, $arg)*)
            })*
        }
    };
}

store! {
    /// Users, sessions and the cash drawer.
    UsersStore: (UserRepository UserAdminRepository SessionRepository ShiftRepository DrawerRepository) for UsersDb {
        fn open_session(&self, user_id: i64) -> Result<(), StorageError>;
        fn full_name(&self, user_id: Option<i64>) -> String;
        fn session_record(&self, session_id: i64) -> Result<SessionRecord, StorageError>;
        fn add_paid_out(&self, session_id: i64, cents: i64, reason: &str, safe_drop: bool, by: i64) -> Result<(), String>;
        fn log_drawer_open(&self, authorised_by: i64, user_id: i64, session_id: Option<i64>) -> Result<(), StorageError>;
        fn session_ids(&self, user_id: i64) -> Result<Vec<i64>, StorageError>;
        fn open_session_for(&self, user_id: i64, float_cents: Option<i64>, by: i64) -> Result<bool, StorageError>;
        fn session_is_open(&self, session_id: i64) -> Result<Option<bool>, StorageError>;
        /// (session, cashier's name, cashier's id, their session number)
        fn open_shifts(&self) -> Result<Vec<(i64, String, i64, i64)>, StorageError>;
    }
}

store! {
    /// Receipts, voids and refunds, and the figures reports are made from.
    SalesStore: (SalesRepository TakingsRepository) for SalesDb {
        /// Stock changes recorded but not yet made.
        fn owed_stock(&self) -> Result<Vec<Owed>, StorageError>;
        fn stock_settled(&self, uid: &str) -> Result<(), StorageError>;
        fn refundable(&self, receipt_id: i64) -> Result<Vec<RefundableLine>, StorageError>;
        fn was_refunded(&self, receipt_id: i64) -> Result<bool, StorageError>;
        fn receipt_session(&self, receipt_id: i64) -> Result<i64, StorageError>;
        fn void_receipt(&self, receipt_id: i64, by: i64, reason: &str) -> Result<Reversal, String>;
        fn refund_receipt(&self, receipt_id: i64, by: i64, reason: &str, wanted: &[(i64, f64)], paid: i64) -> Result<Reversal, String>;
        fn refund_history(&self, receipt_id: i64) -> Result<Vec<PastRefund>, StorageError>;
        fn session_figures(&self, session_id: i64) -> Result<SalesFigures, StorageError>;
        fn session_receipts(&self, session_id: i64) -> Result<Vec<Receipt>, StorageError>;
        fn receipt_page(&self, search: &str, cashiers: &[i64], status: &str, dates: (&str, &str), offset: i64, limit: i64) -> Result<(i64, Vec<ReceiptSummary>), StorageError>;
        fn days_with_sales(&self, month: &str) -> Result<Vec<u32>, StorageError>;
        fn receipt(&self, id: i64) -> Result<Option<(Receipt, Option<i64>)>, StorageError>;
    }
}

store! {
    /// Products, groups and stock.
    ProductsStore: (ProductRepository CatalogRepository StockRepository TillRepository) for ProductsDb {
        fn import_dbf(&self, rows: &[DbfRow], o: ImportOptions, commit: bool) -> Result<ImportSummary, StorageError>;
        fn group_name_of(&self, product_id: i64) -> String;
        fn move_stock_once(&self, note: &Owed) -> Result<(), StorageError>;
        fn tag_page(&self, search: &str, offset: i64, limit: i64) -> Result<(i64, Vec<SellItem>), StorageError>;
    }
}

store! {
    /// The shop's settings.
    ConfigStore: (ConfigRepository QuickKeyRepository) for ConfigDb {}
}
