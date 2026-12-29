//! Business logic for Merchant POS. No UI, no database driver in here:
//! everything the UI needs goes through the types and traits in this crate.

pub mod cashier_prefs;
pub mod cart;
pub mod dbf;
pub use cart::{clean_scan, convert_weight, Amounts, Cart, CartLine, SearchMode, SellItem, TillRepository};
pub mod sale;
pub use sale::{settle, NewSale, PayMethod, SaleLine, SaleStock, SalesRepository, SavedSale, ShiftRepository, Tender};
pub mod calibration;
pub mod logo;
pub mod shift;
pub mod setup_io;
pub mod receipt_settings;
pub mod auth;
pub mod case_pricing;
pub mod catalog;
pub mod discount;
pub mod money;
pub mod nav;
pub mod product;
pub mod quantity;
pub mod item_group_form;
pub mod labels;
pub mod escpos;
pub mod pack_form;
pub mod pickup_ticket;
pub mod print_layout;
pub mod print_settings;
pub mod receipt_format;
pub mod receipt_samples;
pub mod printer_check;
pub mod printer_profiles;
pub mod printer_setup;
pub mod packaging;
pub mod product_edit;
pub mod quick_keys;
pub mod repo;
pub mod setup;
pub mod textwrap;
pub mod setup_settings;
pub mod stock;
pub mod stock_settings;
pub mod user;
pub mod user_admin;

pub use auth::{check_session_gate, new_password_hash, verify_password, AuthError, AuthService};
pub use repo::{Business, BusinessInfo, ConfigRepository, SessionRepository, StorageError, UserRepository};
pub use setup::{needs_setup, run_setup, SetupData, SetupError};
pub use money::{format_money, to_cents};
pub use nav::{areas_for, Area, Page};
pub use product::{Membership, Pager, ProductPage, ProductQuery, ProductRepository, ProductRow};
pub use user::{Role, User, UserRecord};
pub use product_edit::{
    barcode_warning, form_price, parse_cost, price_from_markup, price_hint, warnings_for_edit, Group, GroupKind, GroupSync, PriceGroup, ProductDetail,
    ProductDraft, ProductError, ProductWarning, ProductWrite, UpdateOutcome,
};
pub use discount::{
    apply_discount, fmt_percent, parse_date, AppliedDiscount, DiscountLevel, DiscountSetting, Rule, SlotSetting, SlotSource,
};
pub use case_pricing::{
    follows_unit, follows_unit_f, price_case, price_case_f, price_single_f, round_cost, round_money, savings_cents, CaseLink, CaseSetting,
    Master, PriceMode, SingleMode, Unit, MAX_PREMIUM,
};
pub use item_group_form::{
    form_hint, kind_word, markup_price, move_question, parse_group_cost, price_working, save_confirm_text, saved_summary, ChangeNotes, GroupDetail,
    GroupMember, GroupSave, GroupSaved, GroupSlot, Groupable,
};
pub use setup_settings::{
    fmt_amount, one_line, parse_quick_amounts, save_pairs, BusinessDetails, CashDrawer, CashierPermissions, CheckoutAppearance, TaxCurrency, BUSINESS_TEXT_MAX,
    DEFAULT_QUICK_AMOUNTS, THEMES,
};
pub use user_admin::{
    delete_question, filter_users, is_only_active_manager, UserAdminRepository, UserEdit, UserForm, ONLY_MANAGER_CANNOT_DELETE,
};
pub use quantity::{cases_and_loose, clean_qty, fmt_qty, parse_decimal_qty, QTY_DECIMALS};
pub use pack_form::{case_preview, ean13_check_digit, format_cost, free_in_store_barcode, in_store_barcode, join_question, single_preview};
pub use packaging::{
    clean_code, JoinGroup, JoinPreview, NewCase, NewGroupCase, NewSingle, PackInfo, PackProduct, PackRole, Packaging, PackagingOutcome,
};
pub use catalog::{
    clean_group_name, markup_text, parse_level, parse_markup_percent, CatalogRepository, GroupDeletePreview, ItemGroupRow, LevelInput, LevelRow, ListPage, ListQuery, MarkupChange,
    MarkupGroupRow, MarkupOutcome,
};
pub use stock_settings::{parse_threshold, StockSettings, DEFAULT_THRESHOLD, MAX_THRESHOLD, MIN_THRESHOLD};
pub use stock::{
    amount_text, case_breakdown, cases_text, cases_word, parse_cases, whole_cases, CaseOf, Inside, parse_qty, stock_text, stock_words, History, HistoryRow, PoolRow, StockChange, StockFilter, StockLevel, StockRepository, StockRow, StockSummary,
    DEFAULT_LOW_STOCK, MAX_ADJUST, REASONS,
};
pub use quick_keys::{build_views, QuickKeyProduct, QuickKeyRepository, QuickKeyView, SLOTS as QUICK_KEY_SLOTS};
pub use shift::{parse_cash, CountBy, DrawerRepository, Shift, ShiftCash, ShiftTakings, TakingsRepository};
