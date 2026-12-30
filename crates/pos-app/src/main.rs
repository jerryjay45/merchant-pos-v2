// no console window behind the app in Windows release builds
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use pos_core::{
    check_session_gate, needs_setup, new_password_hash, run_setup,
    setup::{parse_gct_rate, validate_business, validate_manager, validate_terminal_id},
    AuthError, AuthService, BusinessInfo, ConfigRepository, Role, SetupData, SetupError, User,
    UserRepository,
};
use pos_db::{ConfigDb, UsersDb};
use slint::ComponentHandle;

mod groups;
mod item_groups;
mod printer_setup;
mod pickup_page;
mod printing;
mod receipt_page;
mod setup_pages;
mod stock_settings;
mod users_page;
mod stock;
mod product_form;
mod product_stock;
mod quick_keys;
mod supervisor;
mod till;
mod refunds;
mod reports;
mod transactions;
mod date_filter;
mod session_report;
mod backup_page;
mod dbf_page;
mod dialogs;
mod price_tags;
mod startup;

slint::include_modules!();

const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// Same layout as the Python app: `<home>/data/{users,config,products,checkout}.db`.
/// `MERCHANTPOS_HOME` wins (that's what the Flatpak sets), so you can also point this at an
/// existing Python data folder to test against real data.
fn data_dir() -> PathBuf {
    let home = if let Some(h) = std::env::var_os("MERCHANTPOS_HOME") {
        PathBuf::from(h)
    } else if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        PathBuf::from(format!("{drive}\\MerchantPOS"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("merchantpos")
    };
    home.join("data")
}

/// Business-name font size: shrink from 20px toward 14px until the longest word fits the card.
/// (Estimate; the Python version measures real glyphs.)
fn fit_title_px(name: &str, max_width: f32) -> i32 {
    let longest = name
        .lines()
        .flat_map(str::split_whitespace)
        .map(|w| w.chars().count())
        .max()
        .unwrap_or(0) as f32;
    let mut px = 20;
    while px > 14 && longest * px as f32 * 0.62 > max_width {
        px -= 1;
    }
    px
}

/// Dev helper for adding extra users from a terminal (the first manager is created by the
/// setup wizard):
///   pos-app add-user <username> <cashier|supervisor|manager> [full name...]
fn add_user(users: &UsersDb, args: &[String]) -> Result<(), String> {
    let usage = "usage: add-user <username> <cashier|supervisor|manager> [full name]";
    let username = args.first().ok_or(usage)?;
    let role: Role = args.get(1).ok_or(usage)?.parse()?;
    let full_name = if args.len() > 2 { args[2..].join(" ") } else { username.clone() };

    print!("Password for {username}: ");
    io::stdout().flush().ok();
    let mut pw = String::new();
    io::stdin().read_line(&mut pw).map_err(|e| e.to_string())?;
    if pw.trim().is_empty() {
        return Err("password can't be empty".into());
    }
    let hash = new_password_hash(&pw).map_err(|e| e.to_string())?;
    users.insert_user(&full_name, username, &hash, role).map_err(|e| e.to_string())?;
    println!("Created {role} '{}'.", username.to_uppercase());
    Ok(())
}

const LAST_PAGE: i32 = 6;

/// Reads the wizard's fields into a `SetupData`.
fn collect_setup(win: &SetupWindow) -> SetupData {
    let gct_enabled = win.get_gct_enabled();
    SetupData {
        business: BusinessInfo {
            name: win.get_biz_name().to_string(),
            address: win.get_biz_address().to_string(),
            phone: win.get_biz_phone().to_string(),
            email: win.get_biz_email().to_string(),
            tax_id: win.get_biz_tax_id().to_string(),
            receipt_footer: win.get_biz_footer().to_string(),
        },
        terminal_id: win.get_terminal_id().to_string(),
        currency_symbol: win.get_currency().to_string(),
        gct_enabled,
        // A disabled GCT keeps the default rate if the box was left blank.
        gct_rate_pct: parse_gct_rate(&win.get_gct_rate()).unwrap_or(16.5),
        manager_full_name: win.get_mgr_name().to_string(),
        manager_username: win.get_mgr_user().to_string(),
        manager_password: win.get_mgr_pass().to_string(),
        receipt_printer_name: win.get_printer_name().to_string(),
        receipt_copies: win.get_copies().clamp(1, 5) as u8,
    }
}

/// Checks the page the user is leaving; the message is shown under the page.
fn validate_setup_page(win: &SetupWindow, page: i32) -> Result<(), SetupError> {
    match page {
        1 => validate_business(&win.get_biz_name()),
        2 => validate_terminal_id(&win.get_terminal_id()),
        3 if win.get_gct_enabled() => parse_gct_rate(&win.get_gct_rate()).map(|_| ()),
        4 => validate_manager(
            &win.get_mgr_name(),
            &win.get_mgr_user(),
            &win.get_mgr_pass(),
            &win.get_mgr_confirm(),
        ),
        _ => Ok(()),
    }
}

fn setup_summary(win: &SetupWindow) -> String {
    let d = collect_setup(win);
    let first_line = |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("-").to_uppercase();
    let mut lines = vec![
        format!("✓  Business: {}", first_line(&d.business.name)),
        format!("✓  Terminal ID: {}", d.terminal_id.trim().to_uppercase()),
        format!("✓  Manager account: {}", d.manager_username.trim().to_uppercase()),
    ];
    if d.receipt_printer_name.trim().is_empty() {
        lines.push("-  Printer: not configured (set in Manager > Settings)".into());
    } else {
        lines.push(format!("✓  Printer: {}", d.receipt_printer_name.trim()));
    }
    lines.push(String::new());
    lines.push("You can change any of these settings at any time from the Manager dashboard.".into());
    lines.join("\n")
}

/// Shows the first-run wizard and returns true once setup has been saved.
/// Nothing is written until the last page, so closing the window early leaves a clean slate
/// and the wizard simply shows again next time.
fn run_wizard(users: Arc<UsersDb>, config: Arc<ConfigDb>) -> Result<bool, slint::PlatformError> {
    let win = SetupWindow::new()?;
    win.set_version_text(VERSION.into());
    let finished = Arc::new(AtomicBool::new(false));

    let weak = win.as_weak();
    win.on_back(move || {
        let Some(win) = weak.upgrade() else { return };
        win.set_error_text("".into());
        win.set_page((win.get_page() - 1).max(0));
    });

    let (weak, finished_flag) = (win.as_weak(), finished.clone());
    win.on_next(move || {
        let Some(win) = weak.upgrade() else { return };
        if win.get_busy() {
            return;
        }
        let page = win.get_page();

        if page < LAST_PAGE {
            if let Err(e) = validate_setup_page(&win, page) {
                win.set_error_text(e.to_string().into());
                return;
            }
            win.set_error_text("".into());
            if page + 1 == LAST_PAGE {
                win.set_summary_text(setup_summary(&win).into());
            }
            win.set_page(page + 1);
            return;
        }

        // Last page: save everything. Argon2 is slow on purpose, so use a background thread.
        win.set_busy(true);
        win.set_error_text("".into());
        let data = collect_setup(&win);
        let (users, config, weak, finished_flag) =
            (users.clone(), config.clone(), win.as_weak(), finished_flag.clone());
        std::thread::spawn(move || {
            let result = run_setup(&*config, &*users, &data);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(win) = weak.upgrade() else { return };
                win.set_busy(false);
                match result {
                    Ok(()) => {
                        finished_flag.store(true, Ordering::SeqCst);
                        let _ = win.hide();
                    }
                    Err(e) => win.set_error_text(e.to_string().into()),
                }
            });
        });
    });

    win.run()?;
    Ok(finished.load(Ordering::SeqCst))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = data_dir();
    // without this a release build on Windows would just vanish
    let failed = run(&dir);
    if let Err(e) = &failed {
        startup::report(&dir, &e.to_string());
    }
    failed
}

fn run(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    // a restore asked for last time is swapped in before anything holds the databases
    let restored = dir.parent().and_then(|home| {
        pos_db::backup::Backups::new(home).apply_pending(|data| startup::open_databases(data).map(drop).map_err(|e| e.to_string()))
    });
    let startup::Databases { users, config, products, sales } = startup::open_databases(dir)?;
    // finish any stock change the program was stopped in the middle of
    if let Err(e) = config.get_bool("stock_tracking", false).and_then(|tracking| pos_db::settle_stock(&*sales, &*products, tracking)) {
        eprintln!("Some stock changes are still waiting: {e}");
    }
    let receipts = dir.parent().map(|d| d.join("receipts"));
    let ctx = Arc::new(supervisor::Ctx { sales, receipts, config: config.clone(), products, users: users.clone(), printers: Arc::new(pos_print::RealPrinterSystem::default()) });

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("add-user") {
        return add_user(&users, &args[1..]).map_err(Into::into);
    }

    // First run: no manager account yet, so walk through the setup wizard first.
    if needs_setup(&*users)? && !run_wizard(users.clone(), config.clone())? {
        return Ok(()); // closed without finishing
    }

    let auth = Arc::new(AuthService::new(users.clone())?);
    let win = LoginWindow::new()?;

    // Business name / subtitle / zoom come from config.db, like the Python login card.
    let biz = config.business()?;
    let name = biz
        .name
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let name = if name.is_empty() { "Merchant POS Systems".to_string() } else { name };
    win.set_title_size(fit_title_px(&name, 296.0));
    win.set_business_name(name.into());
    win.set_business_subtitle(biz.subtitle.split_whitespace().collect::<Vec<_>>().join(" ").into());
    win.set_version_text(VERSION.into());
    win.set_zoom_pct(config.get_int("ui_scale_pct", 100)?.clamp(70, 150) as f32);

    // The Python fields force upper case; the check is case-insensitive anyway.
    let weak = win.as_weak();
    win.on_username_edited(move |t| {
        let up = t.to_uppercase();
        if let (Some(w), true) = (weak.upgrade(), up != t.as_str()) {
            w.set_username(up.into());
        }
    });
    let weak = win.as_weak();
    win.on_password_edited(move |t| {
        let up = t.to_uppercase();
        if let (Some(w), true) = (weak.upgrade(), up != t.as_str()) {
            w.set_password(up.into());
        }
    });

    let (weak, config_z) = (win.as_weak(), config.clone());
    win.on_zoom_changed(move |pct| {
        let pct = pct.round().clamp(70.0, 150.0);
        if let Some(w) = weak.upgrade() {
            w.set_zoom_pct(pct);
        }
        let _ = config_z.set("ui_scale_pct", &(pct as i64).to_string());
    });

    let weak = win.as_weak();
    win.on_submit(move || {
        let Some(win) = weak.upgrade() else { return };
        let (username, password) = (win.get_username().to_string(), win.get_password().to_string());

        if username.trim().is_empty() {
            win.set_error_text("Please enter your username.".into());
            return;
        }
        if password.trim().is_empty() {
            win.set_error_text("Please enter your password.".into());
            return;
        }
        win.set_busy(true);
        win.set_error_text("".into());

        // Argon2 is deliberately slow: keep it off the UI thread.
        let (auth, users, config, weak, ctx) = (auth.clone(), users.clone(), config.clone(), win.as_weak(), ctx.clone());
        std::thread::spawn(move || {
            let result: Result<User, AuthError> = auth
                .login(&username, &password)
                .and_then(|user| check_session_gate(&*config, &*users, &user).map(|_| user));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(win) = weak.upgrade() else { return };
                win.set_busy(false);
                match result {
                    Ok(user) => on_signed_in(&win, user, ctx),
                    Err(e) => {
                        win.set_error_text(e.to_string().into());
                        if matches!(e, AuthError::InvalidCredentials) {
                            win.set_password("".into());
                        }
                    }
                }
            });
        });
    });

    match restored {
        Some(Ok(_)) => win.set_error_text("\u{2713} The backup has been restored.".into()),
        Some(Err(e)) => win.set_error_text(e.into()),
        None => {}
    }
    let _daily = backup_page::schedule(dir.parent().map(pos_db::backup::Backups::new));
    win.run()?;
    Ok(())
}

thread_local! {
    // The signed-in window must stay alive while it is shown. Replaced on the next sign-in.
    static OPEN_TILL: std::cell::RefCell<Option<TillWindow>> = const { std::cell::RefCell::new(None) };
    static OPEN_WINDOW: std::cell::RefCell<Option<SupervisorWindow>> = const { std::cell::RefCell::new(None) };
}

/// Opens the window for `user.role` and hides the login window; Logout brings the login back.
fn on_signed_in(win: &LoginWindow, user: User, ctx: Arc<supervisor::Ctx>) {
    println!("Signed in: {} ({})", user.full_name, user.role);
    win.set_username("".into());
    win.set_password("".into());

    if user.role == Role::Cashier {
        let login = win.as_weak();
        let shown = till::open(&user, ctx, move || {
            if let Some(l) = login.upgrade() {
                let _ = l.show();
                l.invoke_focus_username();
            }
            OPEN_TILL.with(|w| {
                if let Some(w) = w.borrow().as_ref() {
                    let _ = w.hide();
                }
            });
        })
        .and_then(|till| {
            till.window().set_maximized(true);
            till.show()?;
            let _ = win.hide();
            OPEN_TILL.with(|w| *w.borrow_mut() = Some(till));
            Ok(())
        });
        if let Err(e) = shown {
            win.set_error_text(format!("Could not open the till: {e}").into());
        }
        return;
    }
    let login = win.as_weak();
    let present_ctx = ctx.clone();
    let present_backup = backup_page::backups(&ctx);
    match supervisor::open(&user, ctx, move || {
        backup_page::automatic(&present_backup, "logout");
        // Show the login window first so the event loop never sees zero open windows.
        if let Some(l) = login.upgrade() {
            let _ = l.show();
            l.invoke_focus_username();
        }
        OPEN_WINDOW.with(|w| {
            if let Some(w) = w.borrow().as_ref() {
                let _ = w.hide();
            }
        });
    }) {
        Ok(sup) => {
            if let Err(e) = supervisor::present(&sup, &present_ctx) {
                win.set_error_text(format!("Could not show the window: {e}").into());
                return;
            }
            let _ = win.hide();
            OPEN_WINDOW.with(|w| *w.borrow_mut() = Some(sup));
        }
        Err(e) => win.set_error_text(format!("Could not open the window: {e}").into()),
    }
}

#[cfg(test)]
mod ui_tests {
    use crate::ReportsState;
    use crate::TransactionsState;
    use crate::TagState;
    use slint::ComponentHandle as _;
    use std::sync::Arc;

    use slint::Model;
    use pos_core::{PackRole, ProductRepository, Role, User};
    use pos_db::{ConfigDb, ProductsDb, UsersDb};

    use crate::{supervisor, BusinessState, CheckoutState, DrawerState, PermState, PrinterSetupState, SupervisorWindow, TaxState, UsersState};

    fn window() -> (SupervisorWindow, Arc<supervisor::Ctx>) {
        init_backend();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        win.invoke_area_selected("inventory".into()); // the window opens on Sales
        (win, ctx)
    }

    fn id_of(ctx: &supervisor::Ctx, barcode: &str) -> i64 {
        let page = ctx.products.list(&pos_core::ProductQuery { search: barcode.into(), limit: 10, offset: 0 }).unwrap();
        page.rows.into_iter().find(|r| r.barcode == barcode).unwrap_or_else(|| panic!("no product {barcode}")).id
    }

    fn case_with_a_new_single_then_edit_then_unlink() {
        let (win, ctx) = window();
        win.invoke_add_product();
        assert!(win.get_form_open());
        win.set_form_barcode("CASE1".into());
        win.set_form_name("COLA CASE 24".into());
        win.set_form_cost("24.00".into());
        // type bar: Case
        win.set_form_case(true);
        win.invoke_form_case_changed();
        assert_eq!(win.get_form_case_kind(), 0, "a new case starts as 'a new single'");
        win.set_form_case_units("24".into());
        win.set_form_sg_name("COLA 330ML".into());
        win.invoke_form_generate_barcode(1);
        let code = win.get_form_sg_barcode().to_string();
        assert_eq!(code.len(), 13, "generate filled the single's barcode");
        win.invoke_form_pack_changed();
        assert!(win.get_form_sg_hint().contains("Each single: cost $1.00"), "{}", win.get_form_sg_hint());
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        assert!(!win.get_form_open());
        let case = id_of(&ctx, "CASE1");
        let single = id_of(&ctx, &code);
        let info = ctx.products.pack_info(case).unwrap();
        assert_eq!(info.role, PackRole::CaseMaster);
        assert_eq!(info.single.unwrap().id, single);

        // editing the case: type locked, single's fields read-only, Unlink offered
        win.invoke_edit_product(case as i32);
        assert!(win.get_form_open() && win.get_form_type_locked() && win.get_form_can_unlink() && win.get_form_sg_locked());
        assert_eq!(win.get_form_sg_name().to_string(), "COLA 330ML");
        assert!(win.get_form_pack_info().contains("single cut from it"));
        win.set_form_case_units("12".into());
        win.invoke_form_case_changed();
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        let s = ctx.products.get(single).unwrap().unwrap();
        assert_eq!(s.cost_cents, 200, "12 per case now: single cost 24.00 / 12");

        // the single, opened on its own, follows the case
        win.invoke_edit_product(single as i32);
        assert!(win.get_form_cost_locked() && win.get_form_type_locked());
        assert!(win.get_form_pack_info().contains("A single cut from COLA CASE 24"));
        win.invoke_form_cancel();

        // unlink: ask, confirm, both stay
        win.invoke_edit_product(case as i32);
        win.invoke_form_unlink();
        assert_eq!(win.get_confirm_title().to_string(), "Unlink?");
        win.invoke_confirmed();
        assert_eq!(ctx.products.pack_info(case).unwrap().role, PackRole::None);
        assert_eq!(ctx.products.pack_info(single).unwrap().role, PackRole::None);
    }

    fn a_weighed_case_follows_its_singles_unit_and_takes_a_part_weight() {
        use pos_core::quantity::SoldBy;
        let (win, ctx) = window();
        let mut p = pw("CB", "CHICKEN BACK", 200, 300);
        p.sold_by = SoldBy::Lb;
        let single = ctx.products.add(&p, 0.10).unwrap();

        // a regular item: add its case of 18.5 lb
        win.invoke_edit_product(single as i32);
        assert_eq!((win.get_form_sold_by_index(), win.get_form_sold_by_locked()), (1, false));
        win.set_form_pk_on(true);
        win.set_form_pk_units("18.5".into());
        win.set_form_pk_name("CHICKEN BACK BOX".into());
        win.set_form_pk_barcode("BOX1".into());
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");

        // the case is measured like its single, and the box is locked
        let case = id_of(&ctx, "BOX1");
        win.invoke_edit_product(case as i32);
        assert_eq!((win.get_form_sold_by_index(), win.get_form_sold_by_locked()), (1, true));
        assert_eq!(win.get_form_case_units().to_string(), "18.5");
        win.invoke_form_cancel();

        // a new product starts as Each again, and half a piece is refused
        win.invoke_add_product();
        assert_eq!((win.get_form_sold_by_index(), win.get_form_sold_by_locked()), (0, false));
        win.set_form_barcode("E1".into());
        win.set_form_name("EGGS".into());
        win.set_form_cost("1.00".into());
        win.set_form_pk_on(true);
        win.set_form_pk_units("2.5".into());
        win.set_form_pk_name("EGG BOX".into());
        win.set_form_pk_barcode("E2".into());
        win.invoke_form_save();
        assert!(win.get_form_error().contains("whole number"), "{}", win.get_form_error());
    }

    fn edit_product_adds_and_removes_stock_by_units_cases_and_shared_group() {
        use pos_core::{GroupKind, StockRepository};
        let (win, ctx) = window();
        let history = |id: i64| ctx.products.product_history(id, 20).unwrap().rows;
        let stock = |id: i64| ctx.products.stock_of(id).unwrap().unwrap().stock;

        // a new product has no stock box
        win.invoke_add_product();
        assert!(!win.get_form_stock_on());
        win.invoke_form_cancel();

        let single = ctx.products.save(None, &pw("S1", "COLA", 100, 150), None, 0.1).unwrap().id;
        win.invoke_edit_product(single as i32);
        assert!(win.get_form_stock_on() && !win.get_form_stock_saved_case());
        win.set_form_stock_qty("10".into());
        win.invoke_form_stock_changed();
        assert_eq!(win.get_form_stock_preview().to_string(), "Stock 0 \u{2192} 10 when added");
        win.invoke_form_stock_adjust(true);
        assert_eq!(stock(single), 10.0);
        assert_eq!(win.get_form_stock_qty().to_string(), "", "a second click can't apply it twice");
        win.invoke_form_stock_adjust(true);
        assert!(!win.get_form_stock_feedback_ok());
        win.set_form_stock_qty("2.5".into());
        win.set_form_stock_reason_index(1);
        win.invoke_form_stock_adjust(false);
        assert_eq!(stock(single), 7.5);
        assert_eq!(history(single).len(), 2);
        // Cancel keeps the changes, and Save doesn't overwrite them
        win.invoke_form_cancel();
        win.invoke_edit_product(single as i32);
        assert!(win.get_form_stock_current().starts_with("7.5"), "{}", win.get_form_stock_current());
        win.invoke_form_save();
        assert_eq!(stock(single), 7.5);

        // a case changes the single inside, by number of cases
        win.invoke_add_product();
        win.set_form_barcode("C1".into());
        win.set_form_name("COLA CASE".into());
        win.set_form_cost("24.00".into());
        win.set_form_case(true);
        win.invoke_form_case_changed();
        win.set_form_case_units("24".into());
        win.set_form_sg_name("COLA CAN".into());
        win.set_form_sg_barcode("S2".into());
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        let (case, can) = (id_of(&ctx, "C1"), id_of(&ctx, "S2"));
        win.invoke_edit_product(case as i32);
        assert!(win.get_form_stock_on() && win.get_form_stock_saved_case() && win.get_form_stock_linked());
        win.set_form_stock_qty("1.5".into());
        win.invoke_form_stock_adjust(true);
        assert_eq!(stock(can), 0.0, "whole cases only");
        win.set_form_stock_qty("3".into());
        win.invoke_form_stock_adjust(true);
        assert_eq!(stock(can), 72.0);
        assert!(history(can)[0].reason.contains("3 cases \u{d7} 24"), "{}", history(can)[0].reason);
        win.invoke_form_cancel();

        // a variant-group member changes the whole group's stock, and says so
        win.invoke_add_product();
        win.set_form_barcode("V1".into());
        win.set_form_name("DOVE".into());
        win.set_form_cost("4.00".into());
        win.invoke_form_pick_variant();
        win.set_chooser_search("DOVES".into());
        win.invoke_chooser_searched("DOVES".into());
        win.invoke_chooser_create();
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        win.invoke_edit_product(id_of(&ctx, "V1") as i32);
        assert!(win.get_form_stock_note().contains("whole group"), "{}", win.get_form_stock_note());
        win.set_form_stock_qty("5".into());
        win.invoke_form_stock_adjust(true);
        let group = ctx.products.price_groups(GroupKind::Variant).unwrap()[0].id;
        assert_eq!(ctx.products.pool_of(group).unwrap().unwrap().stock, 5.0);
    }

    fn the_till_scans_weighs_searches_keeps_three_carts_and_asks_before_clearing() {
        use pos_core::{StockRepository};
        init_backend();
        let paper = pos_print::FakePrinterSystem::default();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(paper.clone()),
        });
        ctx.products.save(None, &pw("111", "COLA 2L", 100, 300), None, 0.1).unwrap();
        ctx.products.save(None, &pw("222", "COLA CHERRY 2L", 100, 400), None, 0.1).unwrap();
        let mut flour = pw("333", "FLOUR", 100, 8000);
        flour.sold_by = pos_core::quantity::SoldBy::from_index(1);
        flour.gct = false;
        ctx.products.save(None, &flour, None, 0.1).unwrap();
        {
            use pos_core::QuickKeyRepository;
            let mut ids = vec![None; pos_core::QUICK_KEY_SLOTS];
            ids[0] = Some(1);
            ctx.config.save_quick_key_ids(&ids).unwrap();
        }
        let user = User { id: 1, full_name: "C".into(), username: "c".into(), role: Role::Cashier, is_active: true };
        use pos_core::ConfigRepository;
        ctx.config.set("require_remove_auth", "1").unwrap();
        ctx.config.set("allow_cart_qty_edit", "1").unwrap();
        let hash = pos_core::new_password_hash("secret").unwrap();
        {
            use pos_core::user_admin::UserAdminRepository;
            ctx.users.add_user("Boss", "boss", &hash, Role::Manager, true).unwrap();
            ctx.users.add_user("Till", "till", &hash, Role::Cashier, true).unwrap();
        }
        let ctx2 = ctx.clone();
        let win = crate::till::open(&user, ctx, || {}).unwrap();
        let scan = |text: &str| {
            win.set_search(text.into());
            win.invoke_search_enter();
        };
        // the cashier's own settings: saved under Python's keys and applied at once
        win.invoke_open_prefs();
        win.set_prefs_after(1);
        win.set_prefs_mode(1);
        win.set_prefs_receipt(2);
        win.invoke_save_prefs();
        assert_eq!(win.get_mode().to_string(), "Search: Code");
        assert_eq!(ctx2.config.get(&format!("cashier.{}.after_add", user.id)).unwrap().as_deref(), Some("return"));
        win.invoke_next_mode();
        win.invoke_next_mode();
        assert_eq!(win.get_mode().to_string(), "Search: Hybrid");
        scan("111");
        assert_eq!(win.get_mode().to_string(), "Search: Code", "switches back after an add");
        win.invoke_checkout();
        assert!(!win.get_pay_print(), "this cashier starts unticked");
        win.invoke_pay_cancel();
        win.invoke_open_prefs();
        win.set_prefs_after(0);
        win.set_prefs_receipt(0);
        win.invoke_save_prefs();
        // Code → Name → Hybrid
        win.invoke_next_mode();
        win.invoke_next_mode();
        assert_eq!(win.get_mode().to_string(), "Search: Hybrid");
        win.invoke_clear();
        win.set_ask_user("BOSS".into());
        win.set_ask_value("SECRET".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_lines().row_count(), 0);

        scan("111");
        win.set_qty("2".into());
        scan("*111*");
        assert_eq!(win.get_lines().row_count(), 1);
        assert_eq!(win.get_lines().row_data(0).unwrap().qty.to_string(), "3");
        // 3 x 3.00, GCT round(3.00 x .165) = 0.49 each
        assert_eq!(win.get_total().to_string(), "$10.47");

        // real key presses, with the cursor in the search box
        let press = |key: slint::platform::Key| {
            use slint::{platform::WindowEvent, ComponentHandle};
            let text: slint::SharedString = key.into();
            win.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            win.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        slint::ComponentHandle::show(&win).unwrap();
        win.invoke_focus_search();
        scan("COLA");
        press(slint::platform::Key::DownArrow);
        assert_eq!(win.get_result_index(), 1, "arrow keys reach the results");
        press(slint::platform::Key::Escape);
        assert_eq!(win.get_results().row_count(), 0);
        win.set_ask("".into());
        press(slint::platform::Key::F1);
        assert_eq!(win.get_lines().row_data(0).unwrap().qty.to_string(), "4", "F1 adds its quick key");

        // Up goes to the Qty box, where the arrows step it
        assert!(win.get_clock().contains(':'));
        press(slint::platform::Key::UpArrow);
        press(slint::platform::Key::UpArrow);
        press(slint::platform::Key::UpArrow);
        press(slint::platform::Key::DownArrow);
        assert_eq!(win.get_qty().to_string(), "2");
        win.set_qty("1".into());
        win.invoke_focus_search();

        // every word, any order; Enter adds the highlighted one
        scan("2L COLA");
        assert_eq!(win.get_results().row_count(), 2);
        win.invoke_move(1);
        win.invoke_search_enter();
        assert_eq!(win.get_lines().row_count(), 2);
        assert_eq!(win.get_results().row_count(), 0);

        scan("333");
        assert_eq!(win.get_ask().to_string(), "weigh");
        win.set_ask_value("1".into());
        win.set_ask_unit("kg".into());
        win.invoke_ask_value_changed();
        assert!(win.get_ask_total().starts_with("2.205 lb"), "{}", win.get_ask_total());
        win.set_ask_unit("lb".into());
        win.set_ask_value("2.5".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_lines().row_data(2).unwrap().qty.to_string(), "2.5 lb");

        scan("nothing");
        assert!(win.get_notice().contains("not found"));

        win.invoke_cart_step(1);
        assert_eq!((win.get_cart_number(), win.get_lines().row_count()), (2, 0));
        win.invoke_cart_step(-1);
        // the quantity can be changed, and removing needs a supervisor
        win.invoke_edit_qty(0);
        win.set_ask_value("5".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_lines().row_data(0).unwrap().qty.to_string(), "5");
        win.invoke_clear();
        assert_eq!(win.get_ask().to_string(), "auth");
        win.invoke_ask_cancel();
        assert_eq!(win.get_lines().row_count(), 3);
        win.invoke_remove(0);
        win.set_ask_user("TILL".into());
        win.set_ask_value("SECRET".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_lines().row_count(), 3, "a cashier can't approve");
        win.set_ask_user("BOSS".into());
        win.set_ask_value("SECRET".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_lines().row_count(), 2);
        assert_eq!(win.get_ask_value().to_string(), "");

        // misc item: a new line, merged when added again, never a stock item
        let lines = win.get_lines().row_count();
        for _ in 0..2 {
            win.invoke_open_misc();
            win.set_misc_desc("CAKE".into());
            win.set_misc_price("100".into());
            win.invoke_misc_changed();
            assert!(win.get_misc_ready(), "{}", win.get_misc_preview());
            win.invoke_misc_add();
        }
        assert_eq!(win.get_lines().row_count(), lines + 1);
        assert_eq!(win.get_lines().row_data(lines).unwrap().total.to_string(), "$233.00");

        // price check shows without adding; Add puts it in the cart
        win.invoke_open_price();
        win.set_price_search("111".into());
        win.invoke_price_edited();
        assert_eq!(win.get_price_price().to_string(), "$3.00", "{}", win.get_price_message());
        assert!(win.get_price_margin().contains("Cost"));
        assert_eq!(win.get_lines().row_count(), lines + 1);
        win.invoke_close_tool();

        // remove items: untick what stays, and it still needs approval
        win.invoke_open_remove();
        for i in 0..lines {
            win.invoke_remove_toggle(i as i32);
        }
        win.invoke_remove_confirm();
        assert_eq!(win.get_tool().to_string(), "remove", "no approval yet");
        assert_eq!(win.get_lines().row_count(), lines + 1);
        win.set_remove_user("BOSS".into());
        win.set_remove_pass("SECRET".into());
        win.invoke_remove_confirm();
        assert_eq!((win.get_tool().to_string(), win.get_lines().row_count()), (String::new(), lines));
        assert_eq!(win.get_remove_pass().to_string(), "");

        // checkout: short cash is refused, then the sale is stored and takes stock
        ctx2.config.set("stock_tracking", "1").unwrap();
        let total = win.get_total().to_string();
        win.invoke_checkout();
        assert!(win.get_paying(), "{}", win.get_notice());
        win.set_pay_cash("1".into());
        win.invoke_pay_confirm();
        assert!(win.get_pay_error().contains("short"));
        win.set_pay_cash("1000".into());
        win.invoke_pay_changed();
        assert!(win.get_pay_change().starts_with('$') && win.get_pay_ready());
        win.invoke_pay_confirm();
        win.invoke_pay_confirm();
        assert!(!win.get_paying() && win.get_lines().row_count() == 0 && win.get_can_reprint(), "{total}");
        assert_eq!(win.get_notice().to_string(), "");
        for _ in 0..100 {
            if !paper.mock.jobs().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let printed = String::from_utf8_lossy(&paper.mock.jobs()[0].1).into_owned();
        assert!(printed.contains("T01-0001") && printed.contains("FLOUR"), "{printed}");
        // the next number shows only one sale was stored by the two confirms
        let next = ctx2.sales.save_sale(&empty_sale(), "T01").unwrap();
        assert_eq!(next.number, "T01-0002");
        // 2.5 lb of flour came off stock
        assert_eq!(ctx2.products.stock_of(3).unwrap().unwrap().stock, -2.5);
    }

    fn empty_sale() -> pos_core::NewSale {
        pos_core::NewSale {
            user_id: 1,
            session_id: 1,
            lines: Vec::new(),
            subtotal: 0,
            gct: 0,
            discount: 0,
            total: 0,
            method: pos_core::PayMethod::Card,
            tender: pos_core::Tender { cash: None, card: Some(0), change: 0 },
            gct_rate: 0.165,
        }
    }

    fn reports_open_close_count_and_print_a_cashiers_session() {
        use pos_core::{user_admin::UserAdminRepository, ConfigRepository};
        init_backend();
        let paper = pos_print::FakePrinterSystem::default();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(paper.clone()),
        });
        ctx.config.set("cash_drawer_count_by", "supervisor").unwrap();
        ctx.config.set("cash_drawer_float", "50").unwrap();
        let boss = ctx.users.add_user("Boss", "boss", "h", Role::Manager, true).unwrap();
        let sam = ctx.users.add_user("Sam", "sam", "h", Role::Cashier, true).unwrap();
        let me = User { id: boss, full_name: "Boss".into(), username: "boss".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&me, ctx.clone(), || {}).unwrap();
        win.invoke_area_selected("sales".into());
        assert_eq!(win.get_current_page().to_string(), "reports");
        let s = win.global::<ReportsState>();
        s.set_search("sam".into());
        s.invoke_searched();
        s.invoke_pick(0);
        assert!(s.get_header().contains("No sessions"), "{}", s.get_header());

        s.invoke_ask("open".into());
        assert_eq!(s.get_d_amount().to_string(), "50.00");
        s.invoke_confirm();
        s.invoke_confirm();
        assert!(s.get_is_open(), "{}", s.get_d_error());
        let session = ctx.users.open_shift(sam).unwrap().unwrap();
        let mut sale = empty_sale();
        sale.user_id = sam;
        sale.session_id = session;
        sale.total = 1000;
        sale.subtotal = 1000;
        sale.method = pos_core::PayMethod::Cash;
        sale.tender = pos_core::Tender { cash: Some(1000), card: None, change: 0 };
        sale.lines = vec![pos_core::SaleLine { product_id: 0, barcode: "MISC".into(), name: "CAKE".into(), qty: 1.0, unit: None, unit_price: 1000, discount: 0, gct: 0, total: 1000 }];
        ctx.sales.save_sale(&sale, "T01").unwrap();
        s.invoke_refresh();
        assert_eq!((s.get_sales().to_string(), s.get_count().to_string()), ("$10.00".into(), "1".into()));
        assert!(s.get_top().row_data(0).unwrap().label.contains("CAKE"));

        // closing asks for the count, which is compared with float + cash sales
        s.invoke_ask("close".into());
        s.invoke_confirm();
        assert!(!s.get_is_open());
        assert_eq!(s.get_dialog().to_string(), "cash", "{}", s.get_d_error());
        assert!(s.get_d_note().contains("$60.00"), "{}", s.get_d_note());
        s.set_d_amount("59".into());
        s.invoke_confirm();
        let drawer: Vec<String> = s.get_drawer().iter().map(|r| format!("{} {}", r.label, r.value)).collect();
        assert!(drawer.iter().any(|r| r.contains("Variance") && r.contains("short")), "{drawer:?}");

        s.invoke_ask("print".into());
        s.invoke_confirm();
        for _ in 0..100 {
            if !paper.mock.jobs().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let printed = String::from_utf8_lossy(&paper.mock.jobs()[0].1).into_owned();
        assert!(printed.contains("Z-REPORT") && printed.contains("CAKE"), "{printed}");
    }

    fn transactions_filters_live_and_by_date() {
        use chrono::Datelike;
        use pos_core::{user_admin::UserAdminRepository};
        init_backend();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        let boss = ctx.users.add_user("Boss", "boss", "h", Role::Manager, true).unwrap();
        let sam = ctx.users.add_user("Sam", "sam", "h", Role::Cashier, true).unwrap();
        for user in [boss, sam, boss] {
            let mut sale = empty_sale();
            sale.user_id = user;
            ctx.sales.save_sale(&sale, "T01").unwrap();
        }
        let me = User { id: boss, full_name: "Boss".into(), username: "boss".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&me, ctx, || {}).unwrap();
        win.invoke_area_selected("sales".into());
        win.invoke_page_selected("transactions".into());
        let s = win.global::<TransactionsState>();
        let rows = || s.get_rows().row_count();

        // typing: the list waits for a pause, then follows
        s.set_search("sam".into());
        s.invoke_search_typed();
        slint::platform::update_timers_and_animations();
        assert_eq!(rows(), 3);
        std::thread::sleep(std::time::Duration::from_millis(400));
        slint::platform::update_timers_and_animations();
        assert_eq!(rows(), 1);
        s.set_search("".into());
        s.invoke_run_search();

        // the date button: today has a dot, and a click on it shows that day
        assert_eq!(s.get_date_label().to_string(), "All dates");
        s.invoke_open_dates();
        assert!(s.get_dates_open());
        let today = chrono::Local::now().date_naive();
        let days = s.get_days();
        assert_eq!(days.row_count(), 42);
        let at = (0..42).find(|i| days.row_data(*i).is_some_and(|d| d.inside && d.day == today.day() as i32)).unwrap();
        assert!(days.row_data(at).unwrap().sales);
        s.invoke_pick_day(at as i32);
        assert!(s.get_dates_open() && s.get_days().row_data(at).unwrap().end);
        assert_eq!(rows(), 3);
        assert_ne!(s.get_date_label().to_string(), "All dates");

        s.invoke_quick_range("yesterday".into());
        assert!(!s.get_dates_open());
        assert_eq!(rows(), 0);
        // the dates and the search work together
        s.set_search("sam".into());
        s.invoke_run_search();
        s.invoke_quick_range("week".into());
        assert_eq!(rows(), 1);
        s.invoke_quick_range("all".into());
        assert_eq!(s.get_date_label().to_string(), "All dates");

        // another month has no dots and is titled
        s.invoke_open_dates();
        s.invoke_step_month(-2);
        assert!(!s.get_days().iter().any(|d| d.sales && d.inside), "{}", s.get_month_title());
        assert!(s.get_month_title().len() > 4);
    }

    fn transactions_searches_filters_pages_and_reprints() {
        use pos_core::{user_admin::UserAdminRepository};
        init_backend();
        let paper = pos_print::FakePrinterSystem::default();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(paper.clone()),
        });
        let boss = ctx.users.add_user("Boss", "boss", "h", Role::Manager, true).unwrap();
        let sam = ctx.users.add_user("Sam", "sam", "h", Role::Cashier, true).unwrap();
        for i in 0..52 {
            let mut sale = empty_sale();
            sale.user_id = if i == 0 { sam } else { boss };
            sale.total = 1000 + i;
            sale.lines = vec![pos_core::SaleLine { product_id: 0, barcode: "MISC".into(), name: format!("ITEM {i}"), qty: 2.5, unit: Some("lb".into()), unit_price: 400, discount: 0, gct: 0, total: 1000 }];
            ctx.sales.save_sale(&sale, "T01").unwrap();
        }
        let me = User { id: boss, full_name: "Boss".into(), username: "boss".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&me, ctx, || {}).unwrap();
        win.invoke_area_selected("sales".into());
        win.invoke_page_selected("transactions".into());
        let s = win.global::<TransactionsState>();
        assert_eq!(s.get_rows().row_count(), 50);
        assert_eq!(s.get_rows().row_data(0).unwrap().number.to_string(), "T01-0052");
        s.invoke_page(1);
        assert_eq!(s.get_rows().row_count(), 2);
        assert!(s.get_has_prev() && !s.get_has_next());

        let find = |text: &str| {
            s.set_search(text.into());
            s.invoke_run_search();
            s.get_rows().row_count()
        };
        assert_eq!(find("sam"), 1);
        assert_eq!(find("0052"), 1);
        assert_eq!(find("%"), 0);
        assert_eq!(find(""), 50);
        s.invoke_set_status(2);
        assert_eq!(s.get_rows().row_count(), 0);
        s.invoke_set_status(0);

        s.invoke_pick(0);
        assert_eq!(s.get_title().to_string(), "Receipt T01-0052");
        assert_eq!(s.get_lines().row_data(0).unwrap().qty.to_string(), "2.5 lb");
        s.invoke_reprint();
        for _ in 0..100 {
            if !paper.mock.jobs().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let printed = String::from_utf8_lossy(&paper.mock.jobs()[0].1).into_owned();
        assert!(printed.contains("T01-0052") && printed.contains("ITEM 51"), "{printed}");
    }

    fn price_tags_are_picked_previewed_and_saved_as_a_pdf() {
        init_backend();
        let home = std::env::temp_dir().join(format!("mpos-tags-{}", std::process::id()));
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: Some(home.join("receipts")),
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        ctx.products.save(None, &pw("111", "COLA", 100, 300), None, 0.1).unwrap();
        ctx.products.save(None, &pw("222", "JUICE", 100, 500), None, 0.1).unwrap();
        let me = User { id: 1, full_name: "Boss".into(), username: "boss".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&me, ctx, || {}).unwrap();
        win.invoke_area_selected("inventory".into());
        win.invoke_page_selected("pricetags".into());
        let s = win.global::<TagState>();
        assert_eq!(s.get_rows().row_count(), 2);
        assert!(!s.get_has_selection());
        s.set_search("jui".into());
        s.invoke_searched();
        assert_eq!(s.get_rows().row_count(), 1);
        s.invoke_toggle(0);
        s.invoke_look(0);
        assert!(s.get_preview().iter().any(|t| t.text == "JUICE"));
        s.invoke_copies_edited(0, "30".into());
        s.set_search("".into());
        s.invoke_searched();
        s.invoke_toggle(0);
        assert_eq!(s.get_selected().to_string(), "2 selected  (31 labels)", "a tick survives searching");
        s.invoke_save();
        assert!(!s.get_failed(), "{}", s.get_message());
        assert!(s.get_message().starts_with("Saved 2 sheet(s)"), "{}", s.get_message());
        let day = std::fs::read_dir(home.join("labels")).unwrap().next().unwrap().unwrap().path();
        let pdf = std::fs::read_dir(day).unwrap().next().unwrap().unwrap().path();
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    fn a_regular_item_can_add_its_case() {
        let (win, ctx) = window();
        win.invoke_add_product();
        win.set_form_barcode("S1".into());
        win.set_form_name("COLA 330ML".into());
        win.set_form_cost("1.00".into());
        assert!(win.get_form_pk_available());
        win.set_form_pk_on(true);
        win.set_form_pk_units("24".into());
        win.set_form_pk_name("COLA 330ML CASE".into());
        win.invoke_form_generate_barcode(0);
        win.invoke_form_pack_changed();
        assert!(win.get_form_pk_hint().starts_with("The case: cost $24.00"), "{}", win.get_form_pk_hint());
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        let single = id_of(&ctx, "S1");
        let info = ctx.products.pack_info(single).unwrap();
        assert_eq!(info.role, PackRole::SingleMaster);
        assert_eq!(info.cases.len(), 1);
        // editing it: type locked (it has a case), no second case offered
        win.invoke_edit_product(single as i32);
        assert!(win.get_form_type_locked());
        assert!(win.get_form_pack_info().contains("COLA 330ML CASE ×24"));
    }

    fn a_missing_single_barcode_is_refused_and_nothing_is_saved() {
        let (win, ctx) = window();
        win.invoke_add_product();
        win.set_form_barcode("CASE2".into());
        win.set_form_name("X CASE".into());
        win.set_form_cost("10".into());
        win.set_form_case(true);
        win.invoke_form_case_changed();
        win.set_form_case_units("6".into());
        win.invoke_form_save();
        assert!(win.get_form_error().contains("single's barcode and name"), "{}", win.get_form_error());
        assert!(win.get_form_open());
        assert_eq!(ctx.products.list(&pos_core::ProductQuery { search: String::new(), limit: 10, offset: 0 }).unwrap().rows.len(), 0);
    }
    fn the_first_product_added_to_a_new_variant_group_gives_the_group_its_cost() {
        use pos_core::GroupKind;
        let (win, ctx) = window();
        win.invoke_add_product();
        win.set_form_barcode("V1".into());
        win.set_form_name("DOVE SOAP 100G".into());
        win.set_form_cost("4.00".into());
        // Variant Group -> type a new name -> Create
        win.invoke_form_pick_variant();
        win.set_chooser_search("DOVE".into());
        win.invoke_chooser_searched("DOVE".into());
        win.invoke_chooser_create();
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        let g = ctx.products.price_groups(GroupKind::Variant).unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].cost_cents, 400, "the group is no longer at zero");
        assert!(g[0].price_cents > 0);
    }
    /// Slint's platform belongs to the thread that set it, and the test harness gives every test its
    /// own thread, so all the UI scenarios run one after another from `ui_scenarios` below.
    fn a_taken_barcode_is_flagged_as_entered_and_no_cost_keeps_the_price() {
        let (win, ctx) = window();
        ctx.products.add(&pw("TAKEN1", "OLD COLA", 100, 150), 0.10).unwrap();
        ctx.products.add(&pw("NOCOST", "NO COST", 0, 8000), 0.10).unwrap();

        win.invoke_add_product();
        assert_eq!(win.get_form_barcode_warning().to_string(), "");
        win.set_form_barcode("taken1".into());
        win.invoke_form_barcode_changed();
        assert!(win.get_form_barcode_warning().contains("already used by OLD COLA"), "{}", win.get_form_barcode_warning());
        win.set_form_barcode("FREE1".into());
        win.invoke_form_barcode_changed();
        assert_eq!(win.get_form_barcode_warning().to_string(), "");

        // the new single's box: taken by another product, or the same as this one's
        win.set_form_case(true);
        win.invoke_form_case_changed();
        win.set_form_sg_barcode("FREE1".into());
        win.invoke_form_barcode_changed();
        assert!(win.get_form_sg_barcode_warning().contains("Same barcode"), "{}", win.get_form_sg_barcode_warning());
        win.set_form_sg_barcode("TAKEN1".into());
        win.invoke_form_barcode_changed();
        assert!(win.get_form_sg_barcode_warning().contains("OLD COLA"));
        win.invoke_form_cancel();

        // its own barcode is not "taken", and saving with no cost keeps the price
        let id = id_of(&ctx, "NOCOST");
        win.invoke_edit_product(id as i32);
        assert_eq!(win.get_form_barcode_warning().to_string(), "");
        assert!(win.get_form_price_text().contains("80.00"), "{}", win.get_form_price_text());
        win.invoke_form_save();
        assert_eq!(win.get_form_error().to_string(), "");
        assert_eq!(ctx.products.get(id).unwrap().unwrap().price_cents, 8000);
    }

    fn init_backend() {
        use std::cell::Cell;
        thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
        DONE.with(|d| {
            if !d.get() {
                i_slint_backend_testing::init_integration_test_with_system_time();
                d.set(true);
            }
        });
    }

    /// Runs the event loop for a moment, so background list loads can land.
    fn pump() {
        slint::Timer::single_shot(std::time::Duration::from_millis(400), || {
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
    }

    fn the_groups_page_lists_deletes_and_explains_a_refusal() {
        use pos_core::{CaseLink, CaseSetting, GroupKind, PriceMode, ProductWrite};
        use slint::Model;
        init_backend();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        let w = |barcode: &str, name: &str, cost: i64, price: i64| ProductWrite {
            sold_by: Default::default(),
            barcode: barcode.into(),
            name: name.into(),
            cost_cents: cost,
            price_cents: price,
            group_id: None,
            alias_group_id: None,
            variant_group_id: None,
            gct: true,
            discounts: Default::default(),
            case: None,
        };
        let fanta = ctx.products.create_price_group(GroupKind::Alias, "FANTA").unwrap();
        let mut m = w("F1", "FANTA 500", 200, 300);
        m.alias_group_id = Some(fanta.id);
        let member = ctx.products.add(&m, 0.10).unwrap();
        let dove = ctx.products.create_price_group(GroupKind::Variant, "DOVE").unwrap();
        let mut d = w("D1", "DOVE 100G", 400, 600);
        d.variant_group_id = Some(dove.id);
        ctx.products.add(&d, 0.10).unwrap();
        let mut case = w("DC", "DOVE 6 PACK", 0, 0);
        case.case = Some(CaseSetting::new(Some(CaseLink::VariantGroup(dove.id)), 6.0, PriceMode::Markup));
        ctx.products.add(&case, 0.10).unwrap();

        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Supervisor, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        win.invoke_area_selected("inventory".into()); // the window opens on Sales
        win.invoke_page_selected("itemgroups".into());
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 1);
        assert_eq!(win.get_ig_rows().row_data(0).unwrap().name.to_string(), "FANTA");

        // delete the alias group: asked first, then the product stays with the group's numbers
        win.invoke_ig_delete(0);
        assert_eq!(win.get_confirm_title().to_string(), "Delete alias group");
        assert!(win.get_confirm_message().contains("1 product in it will become ordinary product and keep its cost and price."));
        win.invoke_confirmed();
        pump();
        assert_eq!(win.get_ig_status().to_string(), "Deleted the alias group FANTA.");
        assert_eq!(win.get_ig_rows().row_count(), 0);
        let p = ctx.products.get(member).unwrap().unwrap();
        assert_eq!((p.cost_cents, p.price_cents, p.alias_group_id), (200, 300, None));

        // the variant group has a mixed case: refused, with the reason, and nothing asked
        win.set_ig_kind_index(1);
        win.invoke_ig_kind_changed();
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 1);
        assert_eq!(win.get_ig_rows().row_data(0).unwrap().stock.to_string(), "0");
        win.invoke_ig_delete(0);
        assert_eq!(win.get_confirm_title().to_string(), "");
        assert!(win.get_ig_status().contains("DOVE 6 PACK") && win.get_ig_status().contains("different variant group"), "{}", win.get_ig_status());
        assert!(!win.get_ig_status_ok());
    }
    fn stock_settings_load_validate_save_and_guard_logout() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use pos_core::ConfigRepository;
        init_backend();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        ctx.config.set("stock_tracking", "1").unwrap();
        ctx.config.set("low_stock_threshold", "8").unwrap();
        let logged_out = Arc::new(AtomicBool::new(false));
        let flag = logged_out.clone();
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), move || flag.store(true, Ordering::SeqCst)).unwrap();
        win.invoke_area_selected("inventory".into()); // the window opens on Sales

        // the page shows what is stored (Python defaults for what is not)
        win.invoke_page_selected("stocksettings".into());
        assert!(win.get_ss_tracking() && !win.get_ss_warning());
        assert_eq!(win.get_ss_threshold().to_string(), "8");

        // an unsaved edit is caught at logout, and nothing is logged out yet
        win.set_ss_threshold("12".into());
        win.invoke_ss_edited();
        win.invoke_logout();
        assert_eq!(win.get_confirm_title().to_string(), "Unsaved changes");
        assert!(win.get_confirm_message().contains("Stock Settings"));
        assert!(!logged_out.load(Ordering::SeqCst));
        win.invoke_cancelled();

        // a threshold outside 1..999 is refused and nothing is written
        win.set_ss_threshold("0".into());
        win.invoke_ss_save();
        assert!(win.get_ss_status().contains("1 to 999") && !win.get_ss_status_ok(), "{}", win.get_ss_status());
        assert_eq!(ctx.config.get("low_stock_threshold").unwrap().as_deref(), Some("8"));

        // a good save writes all three together, the way Python reads them
        win.set_ss_threshold(" 12 ".into());
        win.set_ss_warning(true);
        win.invoke_ss_save();
        assert_eq!(win.get_ss_status().to_string(), "✓  Stock settings saved.");
        assert_eq!(win.get_ss_threshold().to_string(), "12");
        for (k, v) in [("stock_tracking", "1"), ("low_stock_warning", "1"), ("low_stock_threshold", "12")] {
            assert_eq!(ctx.config.get(k).unwrap().as_deref(), Some(v), "{k}");
        }
        // saved, so logout goes straight through
        win.invoke_logout();
        assert!(logged_out.load(Ordering::SeqCst));

        // turning tracking off and saving again replaces the stored value
        win.set_ss_tracking(false);
        win.invoke_ss_save();
        assert_eq!(ctx.config.get("stock_tracking").unwrap().as_deref(), Some("0"));
    }
    // ── Item Groups: the list controls and the New / Edit form ──

    fn groups_window() -> (SupervisorWindow, Arc<supervisor::Ctx>) {
        init_backend();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Supervisor, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        win.invoke_area_selected("inventory".into()); // the window opens on Sales
        (win, ctx)
    }

    fn open_groups_page(win: &SupervisorWindow) {
        win.invoke_page_selected("itemgroups".into());
        pump();
    }

    fn pw(barcode: &str, name: &str, cost: i64, price: i64) -> pos_core::ProductWrite {
        pos_core::ProductWrite {
            sold_by: Default::default(),
            barcode: barcode.into(),
            name: name.into(),
            cost_cents: cost,
            price_cents: price,
            group_id: None,
            alias_group_id: None,
            variant_group_id: None,
            gct: true,
            discounts: Default::default(),
            case: None,
        }
    }

    fn the_groups_list_pages_searches_clears_and_refreshes() {
        use pos_core::GroupKind;
        use slint::Model;
        let (win, ctx) = groups_window();
        for i in 0..55 {
            ctx.products.create_price_group(GroupKind::Alias, &format!("G{i:02}")).unwrap();
        }
        open_groups_page(&win);
        assert_eq!(win.get_ig_rows().row_count(), 50);
        assert_eq!(win.get_ig_range().to_string(), "Page 1 of 2  (55 groups)");
        assert!(win.get_ig_can_next() && !win.get_ig_can_prev());
        win.invoke_ig_next();
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 5);
        assert_eq!(win.get_ig_range().to_string(), "Page 2 of 2  (55 groups)");

        // refresh reloads the page you are on and shows a group made elsewhere
        ctx.products.create_price_group(GroupKind::Alias, "NEWLY MADE").unwrap();
        win.invoke_ig_refresh();
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 6);
        assert_eq!(win.get_ig_range().to_string(), "Page 2 of 2  (56 groups)");

        // searching goes back to page 1 and counts the matches
        win.set_ig_search("g05".into());
        win.invoke_ig_search_submitted();
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 1);
        assert_eq!(win.get_ig_range().to_string(), "Page 1 of 1  (1 group matches)");
        win.set_ig_search("nothing like this".into());
        win.invoke_ig_search_submitted();
        pump();
        assert!(win.get_ig_empty().contains("No alias groups match"), "{}", win.get_ig_empty());

        // typing searches after a pause, without pressing Enter
        win.set_ig_search("G1".into());
        win.invoke_ig_search_edited();
        pump(); // the pump runs the event loop for 400 ms, longer than the 300 ms pause
        assert_eq!(win.get_ig_rows().row_count(), 10);

        // clear empties the search and reloads from the first page
        win.invoke_ig_search_cleared();
        pump();
        assert_eq!(win.get_ig_search().to_string(), "");
        assert_eq!(win.get_ig_range().to_string(), "Page 1 of 2  (56 groups)");
    }

    fn a_new_group_ticks_products_asks_before_moving_one_and_saves_everything_together() {
        use pos_core::{GroupKind, ProductRepository};
        use slint::Model;
        let (win, ctx) = groups_window();
        let a = ctx.products.add(&pw("A", "COLA RED", 100, 150), 0.10).unwrap();
        let b = ctx.products.add(&pw("B", "COLA BLUE", 100, 150), 0.10).unwrap();
        let fanta = ctx.products.create_price_group(GroupKind::Variant, "FANTA").unwrap();
        let mut c = pw("C", "COLA GREEN", 300, 450);
        c.variant_group_id = Some(fanta.id);
        let green = ctx.products.add(&c, 0.10).unwrap();
        open_groups_page(&win);

        win.invoke_ig_new();
        assert!(win.get_gf_open());
        assert_eq!(win.get_gf_title().to_string(), "New alias group");
        assert!(win.get_gf_hint().starts_with("An alias group shares a cost, price and discount"));
        win.set_gf_name("cola".into());
        win.set_gf_cost("2".into());
        win.invoke_gf_changed();
        assert_eq!(win.get_gf_price().to_string(), "2.00", "no markup group: the price is the cost");
        // search narrows the product list
        win.set_gf_search("cola".into());
        win.invoke_gf_search_changed();
        assert_eq!(win.get_gf_rows().row_count(), 3);
        let find = |name: &str| (0..win.get_gf_rows().row_count()).find(|i| win.get_gf_rows().row_data(*i).unwrap().text.starts_with(name)).unwrap() as i32;
        win.invoke_gf_toggle(find("COLA RED"), true);
        win.invoke_gf_toggle(find("COLA BLUE"), true);
        assert_eq!(win.get_gf_count().to_string(), "2 products in the group  ·  2 to add");
        // the one in the variant group FANTA is shown as such, and asks before it moves
        let g = find("COLA GREEN");
        assert_eq!(win.get_gf_rows().row_data(g as usize).unwrap().now_in.to_string(), "variant group FANTA");
        win.invoke_gf_toggle(g, true);
        assert_eq!(win.get_confirm_title().to_string(), "Move to this group?");
        assert!(win.get_confirm_message().contains("COLA GREEN is already in the variant group FANTA"));
        win.invoke_confirmed();
        assert!(win.get_gf_rows().row_data(g as usize).unwrap().ticked);

        // saving says what will change first
        win.invoke_gf_save();
        assert_eq!(win.get_confirm_title().to_string(), "Save group");
        assert!(win.get_confirm_message().contains("Save the alias group COLA?"));
        assert!(win.get_confirm_message().contains("Leaving their current group: COLA GREEN (from FANTA)."));
        win.invoke_confirmed();
        pump();
        assert!(!win.get_gf_open());
        assert_eq!(win.get_ig_status().to_string(), "Saved the alias group. 3 added.");
        for id in [a, b, green] {
            let p = ctx.products.get(id).unwrap().unwrap();
            assert_eq!((p.cost_cents, p.price_cents), (200, 200), "every member sells at the group's cost and price");
            assert!(p.alias_group_id.is_some() && p.variant_group_id.is_none());
        }
    }

    fn editing_a_group_shows_its_numbers_unticking_takes_a_product_out_and_errors_keep_the_form_open() {
        use pos_core::{CatalogRepository, GroupKind, ProductRepository};
        use slint::Model;
        let (win, ctx) = groups_window();
        let g = ctx.products.create_price_group(GroupKind::Alias, "FANTA").unwrap();
        let mut a = pw("A", "FANTA 500", 300, 450);
        a.alias_group_id = Some(g.id);
        let a = ctx.products.add(&a, 0.10).unwrap();
        let mut b = pw("B", "FANTA 600", 1, 1);
        b.alias_group_id = Some(g.id);
        let b = ctx.products.add(&b, 0.10).unwrap();
        ctx.products.create_price_group(GroupKind::Alias, "SPRITE").unwrap();
        open_groups_page(&win);

        win.invoke_ig_edit(0); // FANTA sorts first
        assert_eq!(win.get_gf_title().to_string(), "Edit alias group");
        assert_eq!(win.get_gf_name().to_string(), "FANTA");
        assert_eq!(win.get_gf_cost().to_string(), "3.0000");
        assert_eq!(win.get_gf_price().to_string(), "4.50", "the stored price is shown as it is");
        assert_eq!(win.get_gf_count().to_string(), "2 products in the group");
        // editing a discount does not recalculate the stored price
        win.set_gf_d1_index(win.get_gf_discount_options().row_count() as i32 - 1); // Custom…
        win.set_gf_d1_qty("3".into());
        win.set_gf_d1_pct("4".into());
        win.invoke_gf_changed();
        assert_eq!(win.get_gf_price().to_string(), "4.50");

        // a name that is taken: the error shows in the form and nothing is saved
        win.set_gf_name("sprite".into());
        win.invoke_gf_save();
        assert!(win.get_gf_open());
        assert_eq!(win.get_gf_error().to_string(), "An alias group named \"SPRITE\" already exists.");
        win.set_gf_name("FANTA".into());

        // untick FANTA 600: it is taken out and keeps the group's numbers
        let row = (0..win.get_gf_rows().row_count()).find(|i| win.get_gf_rows().row_data(*i).unwrap().text.starts_with("FANTA 600")).unwrap() as i32;
        win.invoke_gf_toggle(row, false);
        assert_eq!(win.get_gf_count().to_string(), "1 product in the group  ·  1 to take out");
        win.invoke_gf_save();
        assert!(win.get_confirm_message().contains("1 product taken out will become ordinary products and keep the group's cost, price and discounts."));
        win.invoke_confirmed();
        pump();
        assert!(!win.get_gf_open());
        assert_eq!(win.get_ig_status().to_string(), "Saved the alias group. 1 taken out.");
        let taken = ctx.products.get(b).unwrap().unwrap();
        assert_eq!((taken.alias_group_id, taken.cost_cents, taken.price_cents), (None, 300, 450));
        assert!(ctx.products.get(a).unwrap().unwrap().alias_group_id.is_some());
        // cancel closes without saving
        win.invoke_ig_edit(0);
        win.set_gf_name("CHANGED".into());
        win.invoke_gf_cancel();
        assert!(!win.get_gf_open());
        assert_eq!(ctx.products.item_group_detail(GroupKind::Alias, g.id).unwrap().unwrap().name, "FANTA");
    }
    fn the_stock_tab_shows_and_adjusts_decimal_stock() {
        use pos_core::{ProductRepository, StockRepository};
        use slint::Model;
        let (win, ctx) = groups_window();
        let half = ctx.products.add(&pw("H", "RICE BULK", 100, 150), 0.10).unwrap();
        let tenths = ctx.products.add(&pw("T", "NUTS BULK", 100, 150), 0.10).unwrap();
        // what a till selling by weight leaves behind: 3.5 on one, 0.1 + 0.2 on the other
        ctx.products.adjust_product(half, 3.5, "Restock", None).unwrap();
        ctx.products.adjust_product(tenths, 0.1, "Restock", None).unwrap();
        ctx.products.adjust_product(tenths, 0.2, "Restock", None).unwrap();
        win.invoke_page_selected("stock".into());
        pump();
        let rows = win.get_st_rows();
        let row_of = |name: &str| (0..rows.row_count()).find(|i| rows.row_data(*i).unwrap().name == name).unwrap();
        assert_eq!(rows.row_data(row_of("RICE BULK")).unwrap().stock.to_string(), "3.5 \u{26a0}", "low, and a half is shown as 3.5");
        assert_eq!(rows.row_data(row_of("NUTS BULK")).unwrap().stock.to_string(), "0.3 \u{26a0}", "no float noise");
        assert_eq!(rows.row_data(row_of("RICE BULK")).unwrap().level, 1);

        // the adjust dialog starts from the real number and adds whole units to it
        win.invoke_st_adjust(row_of("RICE BULK") as i32);
        assert!(win.get_adj_open());
        assert_eq!(win.get_adj_current().to_string(), "3.5");
        win.set_adj_qty("2".into());
        win.invoke_adj_add();
        assert_eq!(win.get_adj_feedback().to_string(), "Added 2. Stock is now 5.5.");
        assert_eq!(win.get_adj_current().to_string(), "5.5");
        assert_eq!(ctx.products.stock_of(half).unwrap().unwrap().stock, 5.5);
        win.set_adj_qty("6".into());
        win.invoke_adj_remove();
        assert_eq!(win.get_adj_feedback().to_string(), "Removed 6. Stock is now -0.5 (oversold by 0.5).");
        win.invoke_adj_close();

        // a weighed product shows its unit and takes a part weight
        let mut sugar = pw("W", "SUGAR BULK", 100, 150);
        sugar.sold_by = pos_core::quantity::SoldBy::from_index(1);
        let sugar_id = ctx.products.add(&sugar, 0.10).unwrap();
        win.invoke_page_selected("stock".into());
        pump();
        win.invoke_st_adjust(sugar_id as i32);
        win.set_adj_qty("2.5".into());
        win.invoke_adj_add();
        assert_eq!(win.get_adj_current().to_string(), "2.5 lb");
        pump(); // the list behind the dialog reloads, and may order itself differently
        let rows = win.get_st_rows();
        let listed = (0..rows.row_count()).filter_map(|i| rows.row_data(i)).find(|r| r.name == "SUGAR BULK").unwrap();
        assert_eq!(listed.stock.to_string(), "2.5 lb \u{26a0}");
        win.invoke_adj_close();

        // by case: scanning a case opens what is inside it with that case picked
        let single = ctx.products.add(&pw("ONE", "JUICE", 100, 150), 0.10).unwrap();
        let mut case = pw("BOX", "JUICE BOX", 2000, 3000);
        case.case = Some(pos_core::CaseSetting::new(Some(pos_core::CaseLink::Product(single)), 24.0, pos_core::PriceMode::Markup));
        ctx.products.add(&case, 0.10).unwrap();
        ctx.products.adjust_product(single, 82.0, "Restock", None).unwrap();
        win.set_st_search("BOX".into());
        win.invoke_st_search_submitted();
        assert!(win.get_adj_open());
        assert_eq!((win.get_adj_title().to_string(), win.get_adj_by_index()), ("JUICE".to_string(), 1));
        assert!(win.get_adj_note().contains("3 cases of 24 + 10"), "{}", win.get_adj_note());
        win.set_adj_qty("2.5".into());
        win.invoke_adj_add();
        assert!(!win.get_adj_feedback_ok(), "{}", win.get_adj_feedback());
        win.set_adj_qty("3".into());
        win.invoke_adj_changed();
        assert_eq!(win.get_adj_preview().to_string(), "3 cases \u{d7} 24 = 72 units.  Stock 82 \u{2192} 154 when added");
        win.invoke_adj_add();
        assert_eq!(win.get_adj_current().to_string(), "154");
        assert_eq!(ctx.products.product_history(single, 10).unwrap().rows[0].reason, "Restock: 3 cases \u{d7} 24");
        win.invoke_adj_close();
        pump();
        let listed: Vec<_> = { let r = win.get_st_rows(); (0..r.row_count()).filter_map(|i| r.row_data(i)).collect() };
        let of = |n: &str| listed.iter().find(|r| r.name == n).unwrap_or_else(|| panic!("{n}"));
        assert_eq!(of("JUICE BOX  (case of 24)").stock.to_string(), "6 cases");
    }

    // ── Setup pages ──

    fn manager_window() -> (SupervisorWindow, Arc<supervisor::Ctx>, Arc<std::sync::atomic::AtomicBool>) {
        use std::sync::atomic::AtomicBool;
        init_backend();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        let out = Arc::new(AtomicBool::new(false));
        let flag = out.clone();
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), move || flag.store(true, std::sync::atomic::Ordering::SeqCst)).unwrap();
        win.invoke_area_selected("inventory".into()); // the window opens on Sales
        (win, ctx, out)
    }

    fn setup_business_saves_exactly_what_is_typed_and_can_clear_a_field() {
        use pos_core::ConfigRepository;
        use slint::ComponentHandle;
        let (win, ctx, _) = manager_window();
        win.invoke_area_selected("setup".into());
        win.invoke_page_selected("business".into());
        let s = win.global::<BusinessState>();
        // what is stored is shown when the page opens (the install's business row)
        let stored = ctx.config.business_details().unwrap();
        assert_eq!(s.get_name().to_string(), stored.name);
        s.set_name("  john's \n supermarket ".into());
        s.set_subtitle("portmore   branch".into());
        s.set_address("12 main street\n\nportmore".into());
        s.set_phone(" 876-555-0100 ".into());
        s.set_email(" Me@Shop.com ".into());
        s.set_tax_id("abc123".into());
        s.set_footer("thanks!".into());
        s.invoke_edited();
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "✓  Business info saved.");
        // shown back as stored and printed
        assert_eq!(s.get_name().to_string(), "JOHN'S\nSUPERMARKET");
        assert_eq!(s.get_subtitle().to_string(), "PORTMORE BRANCH");
        assert_eq!(s.get_email().to_string(), "Me@Shop.com");
        let d = ctx.config.business_details().unwrap();
        assert_eq!((d.address.as_str(), d.phone.as_str(), d.tax_id.as_str(), d.receipt_footer.as_str()), ("12 MAIN STREET\nPORTMORE", "876-555-0100", "ABC123", "THANKS!"));
        // a field can be cleared, unlike in the first-run wizard
        s.set_phone("".into());
        s.invoke_save();
        assert_eq!(ctx.config.business_details().unwrap().phone, "");
        // too long: refused, the field is named, nothing is written
        s.set_address("A".repeat(301).into());
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "Address is too long (the limit is 300 characters).");
        assert!(!s.get_status_ok());
        assert_eq!(ctx.config.business_details().unwrap().address, "12 MAIN STREET\nPORTMORE");
    }

    fn setup_tax_asks_before_changing_the_terminal_id_and_stores_the_rate_like_python() {
        use pos_core::ConfigRepository;
        use slint::ComponentHandle;
        let (win, ctx, _) = manager_window();
        win.invoke_area_selected("setup".into());
        win.invoke_page_selected("tax".into());
        let s = win.global::<TaxState>();
        // nothing stored yet: Python's defaults
        assert_eq!((s.get_gct().to_string(), s.get_currency().to_string(), s.get_terminal().to_string()), ("16.50".into(), "$".into(), "01".into()));
        s.set_gct("abc".into());
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "Enter the GCT rate as a number from 0 to 100.");
        s.set_gct("7".into());
        s.set_currency(" J$ ".into());
        s.invoke_save(); // same terminal: no question
        assert_eq!(s.get_status().to_string(), "✓  Tax & currency saved.");
        assert_eq!(ctx.config.get("gct_rate").unwrap().as_deref(), Some("0.07"));
        assert_eq!(ctx.config.get("currency_symbol").unwrap().as_deref(), Some("J$"));
        assert_eq!(s.get_gct().to_string(), "7.00");
        // a new terminal ID is asked about first, and "no" changes nothing
        s.set_terminal("t01".into());
        s.invoke_save();
        assert_eq!(win.get_confirm_title().to_string(), "Change Terminal ID");
        assert!(win.get_confirm_message().contains("numbered T01-0001, T01-0002"));
        win.invoke_cancelled();
        assert_eq!(ctx.config.get("terminal_id").unwrap().as_deref(), Some("01"));
        s.invoke_save();
        win.invoke_confirmed();
        assert_eq!(ctx.config.get("terminal_id").unwrap().as_deref(), Some("T01"));
        s.set_terminal("T 1".into());
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "Terminal ID must contain only letters and numbers.");
    }

    fn setup_checkout_cash_drawer_and_permissions_save_and_guard_logout() {
        use pos_core::ConfigRepository;
        use slint::ComponentHandle;
        let (win, ctx, logged_out) = manager_window();
        win.invoke_area_selected("setup".into());
        // checkout
        win.invoke_page_selected("checkout".into());
        let c = win.global::<CheckoutState>();
        assert_eq!((c.get_theme_index(), c.get_quick().to_string()), (0, "2, 5, 10, 20, 50, 100".into()));
        c.set_quick("5, x".into());
        c.invoke_save();
        assert_eq!(c.get_status().to_string(), "Quick-cash amounts must be numbers separated by commas.");
        c.set_theme_index(1);
        c.set_quick("5; 10 ,2.5".into());
        c.invoke_save();
        assert_eq!(c.get_quick().to_string(), "5, 10, 2.5");
        assert_eq!(ctx.config.get("theme").unwrap().as_deref(), Some("blue"));
        assert_eq!(ctx.config.get("checkout_quick_amounts").unwrap().as_deref(), Some("5,10,2.5"));
        // cash drawer
        win.invoke_page_selected("cashdrawer".into());
        let d = win.global::<DrawerState>();
        assert!(d.get_count_by() == 0 && d.get_float().to_string() == "0.00");
        d.set_float("abc".into());
        d.invoke_save();
        assert_eq!(d.get_status().to_string(), "Enter the standard float as an amount, like 50.00.");
        d.set_count_by(1);
        d.set_float("75.5".into());
        d.invoke_save();
        assert!(d.get_status().starts_with("✓  Cash drawer settings saved."));
        assert_eq!(d.get_float().to_string(), "75.50");
        for (k, v) in [("cash_drawer_count_by", "cashier"), ("cash_drawer_float", "75.50")] {
            assert_eq!(ctx.config.get(k).unwrap().as_deref(), Some(v), "{k}");
        }
        // permissions
        win.invoke_page_selected("permissions".into());
        let p = win.global::<PermState>();
        assert!(!p.get_remove_auth() && !p.get_session_gate() && !p.get_cart_qty_edit());
        p.set_session_gate(true);
        p.invoke_edited();
        // an unsaved edit is caught at logout, and the page is named
        win.invoke_logout();
        assert_eq!(win.get_confirm_title().to_string(), "Unsaved changes");
        assert!(win.get_confirm_message().contains("Permissions"), "{}", win.get_confirm_message());
        assert!(!logged_out.load(std::sync::atomic::Ordering::SeqCst));
        win.invoke_cancelled();
        p.invoke_save();
        assert_eq!(p.get_status().to_string(), "✓  Permissions saved.");
        assert_eq!(ctx.config.get("session_gate").unwrap().as_deref(), Some("1"));
        assert_eq!(ctx.config.get("allow_cart_qty_edit").unwrap().as_deref(), Some("0"));
        // a page visited and left alone is not "unsaved"; all saved: logout goes through
        win.invoke_logout();
        assert!(logged_out.load(std::sync::atomic::Ordering::SeqCst), "still reported as unsaved: {}", win.get_confirm_message());
    }

    fn setup_users_list_add_edit_protect_the_last_manager_and_delete() {
        use pos_core::{verify_password, Role, StockRepository, UserAdminRepository, UserEdit, UserRepository};
        use slint::{ComponentHandle, Model};
        let (win, ctx, _) = manager_window(); // the logged-in manager is user id 1
        let omar = ctx.users.add_user("omar brown", "obrown", "HASH-OMAR", Role::Manager, true).unwrap();
        assert_eq!(omar, 1);
        let jane = ctx.users.add_user("jane smith", "jsmith", "HASH-JANE", Role::Cashier, true).unwrap();
        ctx.users.add_user("ana smith", "ana", "HASH-ANA", Role::Supervisor, false).unwrap();
        win.invoke_area_selected("setup".into());
        win.invoke_page_selected("users".into());
        let u = win.global::<UsersState>();
        let names = |u: &UsersState| (0..u.get_rows().row_count()).map(|i| u.get_rows().row_data(i).unwrap().name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&u), ["JANE SMITH", "OMAR BROWN", "ANA SMITH"], "by role, then name");
        assert_eq!(u.get_rows().row_data(2).unwrap().active, false);

        // search and role filter, live
        u.set_search("SMITH".into());
        u.invoke_filter_changed();
        assert_eq!(names(&u), ["JANE SMITH", "ANA SMITH"]);
        u.set_role_index(1); // cashier
        u.invoke_filter_changed();
        assert_eq!(names(&u), ["JANE SMITH"]);
        u.set_search("zzz".into());
        u.invoke_filter_changed();
        assert_eq!(u.get_empty().to_string(), "No users match.");
        u.set_search("".into());
        u.set_role_index(0);
        u.invoke_filter_changed();

        // add: each missing piece is named, then the account exists and the password works
        u.invoke_add();
        assert!(u.get_dialog_open() && u.get_dialog_title().to_string() == "Add User" && !u.get_d_can_delete());
        u.invoke_save();
        assert_eq!(u.get_d_error().to_string(), "Full name and username are required.");
        u.set_d_name("bob lee".into());
        u.set_d_username("bob".into());
        u.invoke_save();
        assert_eq!(u.get_d_error().to_string(), "Password required for new user.");
        u.set_d_password("secret".into());
        u.set_d_role_index(1);
        u.invoke_save();
        assert!(!u.get_dialog_open());
        let bob = ctx.users.find_by_username("bob").unwrap().unwrap();
        assert_eq!((bob.user.full_name.as_str(), bob.user.role, bob.user.is_active), ("BOB LEE", Role::Supervisor, true));
        assert!(verify_password("secret", &bob.password_hash) && verify_password("  SECRET ", &bob.password_hash), "passwords are not case sensitive, like Python");
        assert!(!verify_password("other", &bob.password_hash));
        // the same username again (any letter case) is refused plainly
        u.invoke_add();
        u.set_d_name("other bob".into());
        u.set_d_username("BOB".into());
        u.set_d_password("x".into());
        u.invoke_save();
        assert_eq!(u.get_d_error().to_string(), "That username is already taken.");
        assert!(u.get_dialog_open());
        u.invoke_cancel();

        // edit: a blank password keeps the old one; a typed one replaces it
        let row = names(&u).iter().position(|n| n == "JANE SMITH").unwrap() as i32;
        u.invoke_edit(row);
        assert_eq!(u.get_dialog_title().to_string(), "Edit: JANE SMITH");
        assert!(u.get_d_can_delete());
        assert_eq!(u.get_d_password_placeholder().to_string(), "Password (leave blank to keep)");
        u.set_d_name("jane q smith".into());
        u.invoke_save();
        let rec = ctx.users.find_by_username("JSMITH").unwrap().unwrap();
        assert_eq!((rec.user.full_name.as_str(), rec.password_hash.as_str()), ("JANE Q SMITH", "HASH-JANE"));
        u.invoke_edit(names(&u).iter().position(|n| n == "JANE Q SMITH").unwrap() as i32);
        u.set_d_password("fresh1".into());
        u.invoke_save();
        assert!(verify_password("fresh1", &ctx.users.find_by_username("JSMITH").unwrap().unwrap().password_hash));

        // your own account: no Delete button, and as the only active manager it can't be demoted
        u.invoke_edit(names(&u).iter().position(|n| n == "OMAR BROWN").unwrap() as i32);
        assert!(!u.get_d_can_delete());
        u.set_d_role_index(0);
        u.invoke_save();
        assert!(u.get_d_error().starts_with("This is the only active manager."), "{}", u.get_d_error());
        u.set_d_role_index(2);
        u.set_d_active(false);
        u.invoke_save();
        assert!(u.get_d_error().starts_with("This is the only active manager."));
        u.invoke_cancel();
        assert_eq!(ctx.users.get_user(omar).unwrap().unwrap().role, Role::Manager);

        // "Delete" archives: the dialog says what stays on record, the account leaves the list and
        // can't log in, its history still reads, and its username can be used again. Bob has
        // changed some stock, so that is named.
        let bob_id = bob.user.id;
        {
            use pos_core::{ProductRepository, StockRepository};
            let product = ctx.products.add(&pw("P1", "TEST ITEM", 100, 150), 0.10).unwrap();
            ctx.products.adjust_product(product, 5.0, "Restock", Some(bob_id)).unwrap();
        }
        u.invoke_edit(names(&u).iter().position(|n| n == "BOB LEE").unwrap() as i32);
        assert!(u.get_d_can_delete());
        u.invoke_delete_user();
        assert_eq!(win.get_confirm_title().to_string(), "Delete User");
        assert!(win.get_confirm_message().contains("Its history stays on record and can still be read: stock changes."), "{}", win.get_confirm_message());
        assert!(win.get_confirm_message().contains("Its username can be used again."));
        win.invoke_confirmed();
        assert!(!u.get_dialog_open());
        assert!(!names(&u).contains(&"BOB LEE".to_string()), "gone from the list");
        assert!(ctx.users.get_user(bob_id).unwrap().is_none());
        assert_eq!(ctx.users.full_names(&[bob_id]).unwrap(), [(bob_id, "BOB LEE".to_string())], "but his name still reads wherever his history shows it");
        assert_eq!(ctx.products.stock_changes_by(bob_id).unwrap(), 1, "and his stock change is still on record");
        // he cannot log in: the real username no longer finds him, and what is left of him has no password
        assert!(ctx.users.find_by_username("bob").unwrap().is_none());
        let left = ctx.users.find_by_username(&format!("BOB~{bob_id}")).unwrap().unwrap();
        assert!(!left.user.is_active && left.password_hash.is_empty());
        // the username is free again
        u.invoke_add();
        u.set_d_name("second bob".into());
        u.set_d_username("bob".into());
        u.set_d_password("pw".into());
        u.invoke_save();
        assert_eq!(u.get_d_error().to_string(), "");
        assert!(names(&u).contains(&"SECOND BOB".to_string()));

        // delete asks first
        u.invoke_edit(names(&u).iter().position(|n| n == "JANE Q SMITH").unwrap() as i32);
        u.invoke_delete_user();
        assert_eq!(win.get_confirm_title().to_string(), "Delete User");
        assert_eq!(
            win.get_confirm_message().to_string(),
            "Delete 'JANE Q SMITH'?\n\nThe account leaves the list and can no longer log in. Its username can be used again.\n\nTransaction history will not be affected."
        );
        win.invoke_cancelled();
        assert!(ctx.users.get_user(jane).unwrap().is_some());
        u.invoke_delete_user();
        win.invoke_confirmed();
        assert!(ctx.users.get_user(jane).unwrap().is_none());
        assert!(!u.get_dialog_open());

        // the only active manager, when it is not you, can't be deleted either
        ctx.users.update_user(omar, &UserEdit { full_name: "OMAR BROWN".into(), username: "OBROWN".into(), password_hash: None, role: Role::Manager, is_active: false }).unwrap();
        let sole = ctx.users.add_user("sole manager", "sole", "H", Role::Manager, true).unwrap();
        win.invoke_page_selected("users".into()); // coming back reloads the list
        u.invoke_edit(names(&u).iter().position(|n| n == "SOLE MANAGER").unwrap() as i32);
        assert!(u.get_d_can_delete());
        u.invoke_delete_user();
        assert_eq!(u.get_d_error().to_string(), "This is the only active manager account.");
        assert!(ctx.users.get_user(sole).unwrap().is_some());
    }

    // ── Printing > Printer Setup ──

    fn printer_window() -> (SupervisorWindow, Arc<supervisor::Ctx>, pos_print::FakePrinterSystem) {
        init_backend();
        let fake = pos_print::FakePrinterSystem::default();
        *fake.queues.lock().unwrap() = vec![
            pos_core::printer_check::PrintQueue { name: "EPSON TM-T20".into(), driver: "EPSON TM-T88 Receipt".into(), port: "USB001".into() },
            pos_core::printer_check::PrintQueue { name: "Text Printer".into(), driver: "Generic / Text Only".into(), port: "LPT1:".into() },
        ];
        fake.widths.lock().unwrap().insert("EPSON TM-T20".into(), 79);
        fake.widths.lock().unwrap().insert("Text Printer".into(), 216);
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(fake.clone()),
        });
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        win.invoke_area_selected("inventory".into()); // the window opens on Sales
        (win, ctx, fake)
    }

    fn printer_setup_lists_checks_detects_saves_and_test_prints_with_a_warning_on_failure() {
        use pos_core::ConfigRepository;
        use slint::{ComponentHandle, Model};
        let (win, ctx, fake) = printer_window();
        win.invoke_area_selected("printing".into());
        win.invoke_page_selected("printersetup".into());
        let s = win.global::<PrinterSetupState>();
        let note = |i: usize| s.get_notes().row_data(i).map(|n| (n.text.to_string(), n.level));

        // opens on what is saved (the defaults), with the installed printers listed
        assert_eq!(s.get_queues().row_count(), 2);
        assert_eq!((s.get_width_index(), s.get_copies_index(), s.get_drawer(), s.get_p_enabled()), (2, 0, false, false));
        assert_eq!(s.get_width_note().to_string(), "Prints about 38 characters per line.");
        assert_eq!(note(0).unwrap(), ("No printer chosen: receipts go to the Windows default printer.".to_string(), 1));

        // choosing a printer says what is known about it; a text-only driver gets a green light for raw
        s.set_r_printer("epson tm-t20".into());
        s.invoke_printer_changed();
        assert_eq!(note(0).unwrap().1, 0);
        assert!(note(0).unwrap().0.starts_with("Raw printing: bytes go straight to the printer"));
        assert_eq!(note(1).unwrap(), ("Connected on USB001.".to_string(), 1));
        s.set_r_printer("nowhere".into());
        s.invoke_printer_changed();
        assert_eq!(note(0).unwrap().1, 2, "a printer that is not installed is a warning");

        // Detect reads the driver's width: 79 mm becomes the 80 mm size; a 216 mm (A4) driver is not a receipt width
        s.set_r_printer("EPSON TM-T20".into());
        s.invoke_detect();
        assert_eq!(s.get_width_index(), 3);
        assert_eq!(s.get_width_note().to_string(), "Driver reports 79 mm — set to 80 mm.");
        s.set_r_printer("Text Printer".into());
        s.invoke_detect();
        assert_eq!(s.get_width_index(), 3, "left as it was");
        assert!(s.get_width_note().contains("which isn't a receipt width"));
        s.set_r_printer("EPSON TM-T20".into());

        // validation: pickup switched on with no printer, then the same printer twice
        s.set_p_enabled(true);
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "Not saved — Choose the serving-station printer, or untick the pickup ticket.");
        assert!(!s.get_status_ok());
        s.set_p_printer(" epson tm-t20 ".into());
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "Not saved — The pickup printer is the same as the receipt printer. Choose a different one.");
        assert!(ctx.config.get("receipt_printer_name").unwrap().is_none(), "nothing was written");

        // saving writes everything together
        s.set_p_printer("KITCHEN".into());
        s.set_copies_index(1);
        s.set_drawer(true);
        s.set_drawer_when_index(0);
        s.set_print_default(false);
        s.invoke_save();
        assert_eq!(s.get_status().to_string(), "✓  Printer setup saved.");
        for (k, v) in [("receipt_printer_name", "EPSON TM-T20"), ("receipt_paper_width_mm", "80"), ("receipt_copies", "2"), ("cash_drawer_kick_on_cash_sale", "1"),
                       ("cash_drawer_kick_when", "before"), ("checkout_print_receipt_default", "0"), ("pickup_enabled", "1"), ("pickup_printer_name", "KITCHEN"), ("pickup_copies", "1")] {
            assert_eq!(ctx.config.get(k).unwrap().as_deref(), Some(v), "{k}");
        }

        // an unsaved edit is caught at logout, naming the page
        s.set_copies_index(3);
        s.invoke_edited();
        win.invoke_logout();
        assert_eq!(win.get_confirm_title().to_string(), "Unsaved changes");
        assert!(win.get_confirm_message().contains("Printer Setup"), "{}", win.get_confirm_message());
        win.invoke_cancelled();
        s.set_copies_index(1);

        // the test receipt: saved copies (2), the drawer first (it opens while the receipt prints), ESC/POS
        ctx.config.set("receipt_printer_escpos", "1").unwrap();
        s.invoke_test_receipt();
        assert_eq!(s.get_status().to_string(), "✓  Test receipt sent to the receipt printer.");
        pump();
        let jobs = fake.mock.jobs();
        assert_eq!(jobs.len(), 3, "the drawer pulse, then two copies");
        assert!(jobs.iter().all(|(q, _)| q == "EPSON TM-T20"));
        assert_eq!(jobs[0].1, pos_core::escpos::drawer_kick_bytes(2));
        for (_, data) in &jobs[1..] {
            assert!(data.starts_with(&[0x1b, 0x40]));
            assert!(data.windows(8).any(|w| w == b"MY STORE"), "the sample business is printed");
        }
        assert_eq!(win.get_print_warning().to_string(), "");

        // the pickup test ticket goes to its own printer, even though only the test asked for it
        s.set_p_enabled(false);
        s.invoke_test_ticket();
        assert_eq!(s.get_status().to_string(), "✓  Test ticket sent to the pickup printer.");
        pump();
        let ticket = fake.mock.jobs().pop().unwrap();
        assert_eq!(ticket.0, "KITCHEN");
        assert!(ticket.1.windows(4).any(|w| w == b"0042"), "the big order number");
        s.set_p_printer("".into());
        s.invoke_test_ticket();
        assert_eq!(s.get_status().to_string(), "Choose a printer first.");
        s.set_p_printer("KITCHEN".into());

        // a printer that fails: the sale-side is untouched; a warning bar appears and can be dismissed
        *fake.mock.fail_with.lock().unwrap() = Some("printer offline".into());
        s.invoke_test_receipt();
        pump();
        assert!(win.get_print_warning().contains("Printer problem: printer offline"), "{}", win.get_print_warning());
        win.invoke_print_warning_dismissed();
        assert_eq!(win.get_print_warning().to_string(), "");
    }

    fn the_receipt_page_previews_unsaved_changes_saves_and_prints_the_logo() {
        use crate::ReceiptState;
        use pos_core::ConfigRepository;
        use slint::{ComponentHandle, Model};
        let (win, ctx, printers) = printer_window();
        win.invoke_area_selected("printing".into());
        win.invoke_page_selected("receipt".into());
        pump();
        let s = win.global::<ReceiptState>();
        let text = |s: &ReceiptState| s.get_preview().iter().map(|l| l.text.to_string()).collect::<Vec<_>>().join("\n");
        assert!(text(&s).contains("TOTAL"), "a sample sale is shown: {}", text(&s));
        assert!(!s.get_has_logo());

        // typed but not saved: the preview follows, the settings do not
        let before = ctx.config.get("receipt_footer_extra").unwrap();
        s.set_footer("Come again soon".into());
        s.invoke_edited();
        assert!(text(&s).contains("Come again soon"), "{}", text(&s));
        assert_eq!(s.get_status().to_string(), "Unsaved changes");
        assert_eq!(ctx.config.get("receipt_footer_extra").unwrap(), before);

        s.set_columns("500".into());
        s.invoke_save();
        assert!(s.get_status().starts_with("Not saved") && s.get_status().contains("Columns"), "{}", s.get_status());
        assert_eq!(ctx.config.get("receipt_footer_extra").unwrap(), before, "nothing is saved in part");
        s.set_columns("40".into());
        s.invoke_save();
        assert!(s.get_status_ok(), "{}", s.get_status());
        assert_eq!(ctx.config.get("receipt_footer_extra").unwrap().as_deref(), Some("Come again soon"));
        assert_eq!(ctx.config.get("receipt_columns").unwrap().as_deref(), Some("40"));

        // a logo: loaded from a path, switched on, and sent in front of the test sale only
        let path = std::env::temp_dir().join(format!("pos-app-logo-{}.png", std::process::id()));
        image::GrayImage::from_pixel(60, 30, image::Luma([0])).save(&path).unwrap();
        s.set_logo_path(path.to_string_lossy().as_ref().into());
        s.invoke_logo_load();
        assert_eq!(s.get_logo_error().to_string(), "");
        assert!(s.get_has_logo() && !s.get_logo_on());
        s.set_logo_on(true);
        s.invoke_logo_changed();
        assert_eq!(ctx.config.get("receipt_logo_print").unwrap().as_deref(), Some("1"));

        let logo = pos_print::logo::Logo::load(&*ctx.config).print_bytes();
        assert!(!logo.is_empty());
        let has_logo = |job: &[u8]| job.windows(logo.len()).any(|w| w == logo);
        s.invoke_test();
        s.set_kind_index(1);
        s.invoke_preview_changed();
        s.invoke_test();
        pump();
        let jobs: Vec<Vec<u8>> = printers.mock.jobs().into_iter().map(|j| j.1).collect();
        assert_eq!(jobs.iter().filter(|j| has_logo(j)).count(), 1, "the sale sample only");

        s.invoke_logo_remove();
        assert!(!s.get_has_logo());

        // calibration: the sheets print once each, and only answered questions change anything
        ctx.config.set("receipt_copies", "3").unwrap();
        let before = printers.mock.jobs().len();
        s.invoke_cal_start();
        assert!(s.get_cal_open());
        assert_eq!(s.get_cal_columns().to_string(), "40");
        for sheet in 0..3 {
            s.invoke_cal_print(sheet);
        }
        pump();
        let jobs = printers.mock.jobs();
        assert_eq!(jobs.len(), before + 3, "one copy of each, no drawer");
        assert!(jobs[before].1.windows(10).any(|w| w == b"WIDTH TEST"));
        s.invoke_cal_use();
        assert!(!s.get_cal_open());
        assert_eq!(s.get_columns().to_string(), "40");
        assert!(!s.get_status().contains("Calibration"), "nothing was answered: {}", s.get_status());

        s.invoke_cal_start();
        s.set_cal_last_line("99".into());
        s.invoke_cal_use();
        assert!(s.get_cal_open() && s.get_cal_failed(), "{}", s.get_cal_message());
        s.set_cal_columns("42".into());
        s.set_cal_columns_typed(true);
        s.set_cal_last_line("12".into());
        s.invoke_cal_typed();
        assert_eq!(s.get_cal_feed_hint().to_string(), "→ feed 5 blank lines");
        s.invoke_cal_use();
        assert_eq!((s.get_columns().to_string(), s.get_feed().to_string(), s.get_set_feed()), ("42".to_string(), "5".to_string(), true));
        assert_eq!(ctx.config.get("receipt_columns").unwrap().as_deref(), Some("40"), "still needs Save");

        // setup file: export what is on screen, then import it back after a change
        let file = std::env::temp_dir().join(format!("pos-app-setup-{}.json", std::process::id()));
        s.set_io_business(true);
        crate::dialogs::answer_with(&file);
        s.invoke_io_export();
        assert!(!s.get_io_failed(), "{}", s.get_io_message());
        crate::dialogs::answer_with(&file);
        s.invoke_io_import();
        assert!(s.get_io_confirm() && s.get_io_summary().contains("Columns:  40  →  42"), "{}", s.get_io_summary());
        assert_eq!(ctx.config.get("receipt_columns").unwrap().as_deref(), Some("40"), "nothing before Apply");
        s.invoke_io_apply();
        assert!(!s.get_io_confirm() && !s.get_io_failed(), "{}", s.get_io_message());
        assert_eq!(ctx.config.get("receipt_columns").unwrap().as_deref(), Some("42"));
        assert_eq!((s.get_columns().to_string(), s.get_status().to_string()), ("42".to_string(), String::new()));
        crate::dialogs::answer_with(&file);
        s.invoke_io_import();
        assert!(!s.get_io_confirm() && s.get_io_message().contains("nothing to change"), "{}", s.get_io_message());
        std::fs::write(&file, "nonsense").unwrap();
        crate::dialogs::answer_with(&file);
        s.invoke_io_import();
        assert!(s.get_io_failed() && s.get_io_message().starts_with("Nothing was changed"), "{}", s.get_io_message());
        std::fs::remove_file(file).ok();
        std::fs::remove_file(path).ok();
    }

    fn the_pickup_page_saves_checks_and_prints_a_test_ticket() {
        use crate::PickupState;
        use pos_core::ConfigRepository;
        use slint::ComponentHandle;
        let (win, ctx, printers) = printer_window();
        ctx.config.set("receipt_printer_name", "EPSON").unwrap();
        win.invoke_area_selected("printing".into());
        win.invoke_page_selected("pickup".into());
        pump();
        let s = win.global::<PickupState>();
        assert_eq!((s.get_title().to_string(), s.get_feed().to_string(), s.get_enabled()), ("PICKUP".to_string(), "5".to_string(), false));

        s.invoke_test();
        assert_eq!(s.get_status().to_string(), "Choose a printer first.");
        s.set_printer("epson".into());
        s.invoke_save();
        assert!(s.get_status().contains("same as the receipt printer"), "{}", s.get_status());
        s.set_printer("KITCHEN".into());
        s.set_columns("99".into());
        s.invoke_save();
        assert!(!s.get_status_ok() && s.get_status().contains("16 to 80"), "{}", s.get_status());
        assert_eq!(ctx.config.get("pickup_printer_name").unwrap(), None, "nothing saved in part");

        // the test saves what is on screen and prints even while the feature is off
        s.set_columns("".into());
        s.set_title("KITCHEN ORDER".into());
        s.invoke_test();
        assert!(s.get_status_ok(), "{}", s.get_status());
        assert_eq!(ctx.config.get("pickup_title").unwrap().as_deref(), Some("KITCHEN ORDER"));
        pump();
        let jobs = printers.mock.jobs();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].1.windows(13).any(|w| w == b"KITCHEN ORDER"));
    }

    fn a_shift_from_float_check_to_confirmed_count() {
        init_backend();
        let paper = pos_print::FakePrinterSystem::default();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
            sales: Arc::new(pos_db::SalesDb::open_in_memory().unwrap()),
            receipts: None,
            printers: Arc::new(paper.clone()),
        });
        ctx.products.save(None, &pw("111", "COLA 2L", 100, 300), None, 0.1).unwrap();
        ctx.products.save(None, &pw("222", "COLA CHERRY 2L", 100, 400), None, 0.1).unwrap();
        let mut flour = pw("333", "FLOUR", 100, 8000);
        flour.sold_by = pos_core::quantity::SoldBy::from_index(1);
        flour.gct = false;
        ctx.products.save(None, &flour, None, 0.1).unwrap();
        {
            use pos_core::QuickKeyRepository;
            let mut ids = vec![None; pos_core::QUICK_KEY_SLOTS];
            ids[0] = Some(1);
            ctx.config.save_quick_key_ids(&ids).unwrap();
        }
        let user = User { id: 1, full_name: "C".into(), username: "c".into(), role: Role::Cashier, is_active: true };
        use pos_core::ConfigRepository;
        ctx.config.set("require_remove_auth", "1").unwrap();
        ctx.config.set("allow_cart_qty_edit", "1").unwrap();
        let hash = pos_core::new_password_hash("secret").unwrap();
        {
            use pos_core::user_admin::UserAdminRepository;
            ctx.users.add_user("Boss", "boss", &hash, Role::Manager, true).unwrap();
            ctx.users.add_user("Till", "till", &hash, Role::Cashier, true).unwrap();
        }
        ctx.config.set("cash_drawer_count_by", "cashier").unwrap();
        ctx.config.set("cash_drawer_float", "500.00").unwrap();
        let users = ctx.users.clone();
        let out = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = out.clone();
        let win = crate::till::open(&user, ctx, move || flag.set(true)).unwrap();

        // the float is asked about at sign-in, and a scan behind the box does nothing
        assert_eq!(win.get_ask().to_string(), "float");
        assert!(win.get_ask_note().contains("500.00"), "{}", win.get_ask_note());
        win.set_search("111".into());
        win.invoke_search_enter();
        assert_eq!(win.get_lines().row_count(), 0);
        win.set_search("".into());

        // the drawer really holds 450: a supervisor signs in and says so
        win.invoke_ask_other();
        win.set_ask_user("BOSS".into());
        win.set_ask_value("WRONG".into());
        win.set_ask_amount("450".into());
        win.invoke_ask_ok();
        assert!(win.get_ask_error().contains("supervisor"), "{}", win.get_ask_error());
        win.set_ask_user("BOSS".into());
        win.set_ask_value("SECRET".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_ask().to_string(), "", "{}", win.get_ask_error());
        let session = users.open_shift(user.id).unwrap().unwrap();
        assert_eq!(users.shift_state(session).unwrap().float, Some(45_000));

        win.set_search("111".into());
        win.invoke_search_enter();
        // signed in once, the menu will not end a shift with goods in a cart
        let sign_in = || {
            win.set_ask_user("BOSS".into());
            win.set_ask_value("SECRET".into());
            win.invoke_ask_ok();
        };
        win.invoke_supervisor();
        sign_in();
        assert_eq!(win.get_ask().to_string(), "menu", "{}", win.get_ask_error());
        assert!(!win.get_menu_can_end() && win.get_menu_has_float() && win.get_menu_status().contains("Carts still have items"));
        win.invoke_ask_ok();
        assert_eq!(win.get_ask().to_string(), "");
        win.invoke_checkout();
        win.set_pay_cash("10".into());
        win.invoke_pay_confirm();
        assert!(!win.get_paying(), "{}", win.get_pay_error());


        // open the drawer with no sale
        let before = paper.mock.jobs().len();
        win.invoke_open_drawer();
        sign_in();
        pump();
        assert_eq!(win.get_ask().to_string(), "", "{}", win.get_ask_error());
        assert_eq!(paper.mock.jobs().len(), before + 1);
        assert_eq!(users.session_record(session).unwrap().drawer_opens, 1);

        // paid-out needs a reason; a safe drop does not
        win.invoke_supervisor();
        sign_in();
        win.invoke_menu_choose(0);
        win.set_ask_amount("20".into());
        win.invoke_ask_ok();
        assert!(win.get_ask_error().contains("reason"), "{}", win.get_ask_error());
        win.set_ask_reason("ICE".into());
        win.invoke_ask_ok();
        assert!(win.get_menu_status().contains("Paid-out of $20.00"), "{}", win.get_menu_status());
        win.invoke_menu_choose(1);
        win.invoke_ask_cancel();
        assert_eq!(win.get_ask().to_string(), "menu", "cancel goes back to the menu");
        win.invoke_menu_choose(1);
        win.set_ask_amount("100".into());
        win.invoke_ask_ok();
        assert_eq!(users.cash_removed(session).unwrap(), (2_000, 10_000));

        // the X-report while the cashier is still to count says nothing about the drawer
        let before = paper.mock.jobs().len();
        win.invoke_menu_choose(3);
        pump();
        assert!(win.get_menu_status().contains("sent"), "{}", win.get_menu_status());
        let slip = String::from_utf8_lossy(&paper.mock.jobs()[before].1).into_owned();
        assert!(slip.contains("X-REPORT") || slip.contains("X REPORT"), "{slip}");
        assert!(slip.contains("Gross sales (before GCT):") && slip.contains("TOTAL:") && slip.contains("3.49") && !slip.contains("333.49"), "{slip}");

        win.invoke_menu_choose(4);
        win.invoke_ask_ok();
        // blind: the cashier sees nothing about what should be there
        assert_eq!((win.get_ask().to_string(), win.get_ask_amount().to_string()), ("count".to_string(), String::new()));
        assert!(!win.get_ask_note().contains('$'), "{}", win.get_ask_note());
        assert!(!users.shift_state(session).unwrap().open);
        win.invoke_ask_ok();
        assert!(!win.get_ask_error().is_empty(), "a blank is not a count of 0");
        win.set_ask_amount("450".into());
        win.invoke_ask_ok();
        assert_eq!(win.get_ask().to_string(), "count-confirm");
        win.set_ask_user("BOSS".into());
        win.set_ask_value("SECRET".into());
        win.invoke_ask_ok();
        // 450 float + 3.49 cash sale (3.00 and GCT)
        let note = win.get_ask_note().to_string();
        assert!(note.contains("Expected: $333.49") && note.contains("OVER by $116.51"), "{note}");
        assert!(!out.get());
        win.invoke_ask_ok();
        assert!(out.get(), "OK logs out");
    }

    fn a_sale_can_be_voided_or_refunded_from_transactions() {
        use crate::{RefundState, TransactionsState};
        use pos_core::{user_admin::UserAdminRepository, ConfigRepository, StockRepository};
        use slint::{ComponentHandle, Model};
        let (win, ctx, printers) = printer_window();
        ctx.config.set("stock_tracking", "1").unwrap();
        let sam = ctx.users.add_user("Sam", "sam", "x", Role::Cashier, true).unwrap();
        ctx.users.open_session_for(sam, Some(50_000), sam).unwrap();
        let session = ctx.users.open_shifts().unwrap()[0].0;
        let cola = ctx.products.add(&pw("111", "COLA", 100, 150), 0.10).unwrap();
        let stock = || ctx.products.stock_of(cola).unwrap().unwrap().stock;
        let sell = || {
            let line = pos_core::SaleLine { product_id: cola, barcode: "111".into(), name: "COLA".into(), qty: 4.0, unit: None, unit_price: 2_500, discount: 0, gct: 0, total: 10_000 };
            let sale = pos_core::NewSale {
                user_id: sam,
                session_id: session,
                lines: vec![line],
                subtotal: 10_000,
                gct: 0,
                discount: 0,
                total: 10_000,
                method: pos_core::PayMethod::Cash,
                tender: pos_core::Tender { cash: Some(10_000), card: None, change: 0 },
                gct_rate: 0.165,
            };
            ctx.sales.save_sale(&sale, "01").unwrap();
        };
        sell();
        sell();
        pos_db::settle_stock(&*ctx.sales, &*ctx.products, true).unwrap(); // as the till does
        let start = stock();
        win.invoke_area_selected("sales".into());
        win.invoke_page_selected("transactions".into());
        pump();
        let s = win.global::<TransactionsState>();
        let r = win.global::<RefundState>();

        // void the first one listed: a reason is required, then stock and drawer follow
        s.invoke_pick(0);
        assert!(s.get_can_void() && s.get_can_refund(), "{}", s.get_void_note());
        r.invoke_open("void".into());
        r.invoke_confirm();
        assert!(r.get_error().contains("reason"), "{}", r.get_error());
        r.set_reason("wrong items".into());
        let before = printers.mock.jobs().len();
        r.invoke_confirm();
        pump();
        assert_eq!(r.get_box().to_string(), "", "{}", r.get_error());
        assert!(s.get_message().contains("Voided $100.00"), "{}", s.get_message());
        assert_eq!(stock(), start + 4.0);
        assert!(!s.get_can_void() && !s.get_can_refund());
        let slips = printers.mock.jobs();
        assert_eq!(slips.len(), before + 1);
        assert!(String::from_utf8_lossy(&slips[before].1).contains("VOID"));
        assert!(!slips[before].1.windows(2).any(|w| w == [0x1B, b'p']), "no drawer kick");

        // part refund of the other, paid by the open shift
        s.invoke_pick(1);
        r.invoke_open("refund".into());
        assert_eq!((r.get_rows().row_count(), r.get_total().to_string()), (1, "Refund total: $0.00".to_string()));
        assert_eq!(r.get_rows().row_data(0).unwrap().qty.to_string(), "", "nothing is picked to start with");
        r.set_reason("x".into());
        r.invoke_confirm();
        assert!(r.get_error().contains("at least one"), "{}", r.get_error());
        r.invoke_set_full(true);
        assert_eq!((r.get_full(), r.get_total().to_string()), (true, "Refund total: $100.00".to_string()));
        r.invoke_set_full(false);
        assert_eq!(r.get_total().to_string(), "Refund total: $0.00");
        r.invoke_qty_edited(0, "9".into());
        r.set_reason("damaged".into());
        r.invoke_confirm();
        assert!(r.get_error().contains("only 4 of 4"), "{}", r.get_error());
        r.invoke_qty_edited(0, "1".into());
        r.invoke_confirm();
        pump();
        assert!(s.get_message().contains("Refunded $25.00"), "{} {}", r.get_error(), s.get_message());
        assert_eq!(stock(), start + 5.0);
        assert_eq!(ctx.sales.takings(session).unwrap().cash_refunds, 2_500);
        assert!(!s.get_can_void() && s.get_can_refund() && s.get_void_note().contains("refunded"));
        // and it shows without opening the refund box
        assert_eq!(s.get_rows().row_data(1).unwrap().status.to_string(), "Part refunded");
        assert_eq!(s.get_lines().row_data(0).unwrap().returned.to_string(), "1 refunded");
        assert_eq!(s.get_refunded().to_string(), "Refunded: $25.00  |  Kept: $75.00");
        let history = s.get_history().row_data(0).unwrap();
        assert!(history.starts_with("Refunded $25.00") && history.ends_with("damaged"), "{history}");

        // with the shift closed only the office can pay, and a supervisor needs the permission
        ctx.users.close_shift(session, 10_000, sam).unwrap();
        r.invoke_open("refund".into());
        assert!(r.get_payers().row_count() == 1 || s.get_message().contains("none is open"), "{}", s.get_message());

        // a drawer that shouldn't hold the cash is pointed out, and the office isn't
        let ann = ctx.users.add_user("Ann", "ann", "x", Role::Cashier, true).unwrap();
        ctx.users.open_session_for(ann, Some(0), ann).unwrap();
        sell();
        s.invoke_run_search();
        s.invoke_pick(0);
        r.invoke_open("refund".into());
        let payer = |name: &str| {
            let names: Vec<String> = r.get_payers().iter().map(|p| p.to_string()).collect();
            names.iter().position(|p| p.to_lowercase().contains(&name.to_lowercase())).unwrap_or_else(|| panic!("{name} not in {names:?}; {}", r.get_error())) as i32
        };
        r.invoke_set_full(true);
        r.set_payer_index(payer("Ann"));
        r.invoke_payer_changed();
        assert!(r.get_warning().contains("$0.00"), "{}", r.get_warning());
        let shift = ctx.users.open_shifts().unwrap()[0].0;
        ctx.users.set_float(shift, 50_000, ann).unwrap();
        r.invoke_payer_changed();
        assert_eq!(r.get_warning().to_string(), "");
        r.invoke_close();
    }

    fn the_backup_page_saves_folders_backs_up_and_restores() {
        use crate::BackupState;
        use pos_core::{user_admin::UserAdminRepository, ConfigRepository};
        use slint::{ComponentHandle, Model};
        let home = std::env::temp_dir().join(format!("pos-app-backup-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        let data = home.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let ctx = Arc::new(supervisor::Ctx {
            sales: Arc::new(pos_db::SalesDb::open(data.join("checkout.db")).unwrap()),
            products: Arc::new(ProductsDb::open(data.join("products.db")).unwrap()),
            users: Arc::new(UsersDb::open(data.join("users.db")).unwrap()),
            config: Arc::new(ConfigDb::open(data.join("config.db")).unwrap()),
            receipts: Some(home.join("receipts")),
            printers: Arc::new(pos_print::FakePrinterSystem::default()),
        });
        let boss = ctx.users.add_user("Boss", "boss", "x", Role::Manager, true).unwrap();
        ctx.config.set("shop_note", "before").unwrap();
        let store = pos_db::backup::Backups::new(&home);
        // never the real Documents folder
        store.save_settings(&pos_db::backup::Settings { destinations: Vec::new(), ..Default::default() }).unwrap();

        let user = User { id: boss, full_name: "Boss".into(), username: "boss".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        assert!(win.get_backup_warning().contains("No backup"), "shown on whatever page: {}", win.get_backup_warning());
        win.invoke_area_selected("data".into());
        win.invoke_page_selected("backup".into());
        pump();
        let s = win.global::<BackupState>();
        assert!(s.get_manager() && s.get_status_level() == 2);
        s.invoke_save();
        assert!(s.get_message().contains("at least one folder"), "{}", s.get_message());
        crate::dialogs::answer_with(home.join("usb"));
        s.invoke_add_folder();
        assert_eq!(s.get_folders().row_count(), 1);
        assert!(s.get_folders().row_data(0).unwrap().ok);
        s.set_keep_daily("0".into());
        s.invoke_save();
        assert!(!s.get_message_ok(), "{}", s.get_message());
        s.set_keep_daily("7".into());
        s.invoke_save();
        assert!(s.get_message_ok(), "{}", s.get_message());
        assert_eq!(store.settings().keep_daily, 7);

        // the backup runs on its own thread and reports back
        s.invoke_backup_now();
        for _ in 0..100 {
            pump();
            if !s.get_busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!s.get_busy() && s.get_message().contains("Backup complete"), "{}", s.get_message());
        assert_eq!((s.get_history().row_count(), s.get_status_level(), win.get_backup_warning().to_string()), (1, 1, String::new()), "one copy is amber, no banner");
        let file = std::fs::read_dir(home.join("usb")).unwrap().next().unwrap().unwrap().path();

        crate::dialogs::answer_with(&file);
        s.invoke_check();
        assert!(s.get_message().contains("sound") && s.get_message().contains("1 users"), "{}", s.get_message());

        ctx.config.set("shop_note", "after").unwrap();
        crate::dialogs::answer_with(&file);
        s.invoke_restore();
        assert!(s.get_confirm().contains("replaced"), "{} {}", s.get_confirm(), s.get_message());
        s.invoke_restore_cancelled();
        assert!(!store.restore_waiting());
        crate::dialogs::answer_with(&file);
        s.invoke_restore();
        s.invoke_restore_confirmed();
        assert!(s.get_restored().contains("open it again"), "{}", s.get_message());
        assert!(store.restore_waiting());

        // "the next start"
        drop((win, ctx));
        pump();
        store.apply_pending(|d| crate::startup::open_databases(d).map(drop).map_err(|e| e.to_string())).unwrap().unwrap();
        let config = ConfigDb::open(data.join("config.db")).unwrap();
        assert_eq!(config.get("shop_note").unwrap().as_deref(), Some("before"));
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn ui_scenarios() {
        init_backend();
        let scenarios: &[(&str, fn())] = &[
            ("the_backup_page_saves_folders_backs_up_and_restores", the_backup_page_saves_folders_backs_up_and_restores),
            ("a_sale_can_be_voided_or_refunded_from_transactions", a_sale_can_be_voided_or_refunded_from_transactions),
            ("a_shift_from_float_check_to_confirmed_count", a_shift_from_float_check_to_confirmed_count),
            ("the_pickup_page_saves_checks_and_prints_a_test_ticket", the_pickup_page_saves_checks_and_prints_a_test_ticket),
            ("the_receipt_page_previews_unsaved_changes_saves_and_prints_the_logo", the_receipt_page_previews_unsaved_changes_saves_and_prints_the_logo),
            ("a_taken_barcode_is_flagged_as_entered_and_no_cost_keeps_the_price", a_taken_barcode_is_flagged_as_entered_and_no_cost_keeps_the_price),
            ("case_with_a_new_single_then_edit_then_unlink", case_with_a_new_single_then_edit_then_unlink),
            ("edit_product_adds_and_removes_stock_by_units_cases_and_shared_group", edit_product_adds_and_removes_stock_by_units_cases_and_shared_group),
            ("the_till_scans_weighs_searches_keeps_three_carts_and_asks_before_clearing", the_till_scans_weighs_searches_keeps_three_carts_and_asks_before_clearing),
            ("reports_open_close_count_and_print_a_cashiers_session", reports_open_close_count_and_print_a_cashiers_session),
            ("transactions_searches_filters_pages_and_reprints", transactions_searches_filters_pages_and_reprints),
            ("transactions_filters_live_and_by_date", transactions_filters_live_and_by_date),
            ("price_tags_are_picked_previewed_and_saved_as_a_pdf", price_tags_are_picked_previewed_and_saved_as_a_pdf),
            ("a_regular_item_can_add_its_case", a_regular_item_can_add_its_case),
            ("a_weighed_case_follows_its_singles_unit_and_takes_a_part_weight", a_weighed_case_follows_its_singles_unit_and_takes_a_part_weight),
            ("the_stock_tab_shows_and_adjusts_decimal_stock", the_stock_tab_shows_and_adjusts_decimal_stock),
            ("setup_business_saves_exactly_what_is_typed_and_can_clear_a_field", setup_business_saves_exactly_what_is_typed_and_can_clear_a_field),
            ("setup_tax_asks_before_changing_the_terminal_id_and_stores_the_rate_like_python", setup_tax_asks_before_changing_the_terminal_id_and_stores_the_rate_like_python),
            ("setup_checkout_cash_drawer_and_permissions_save_and_guard_logout", setup_checkout_cash_drawer_and_permissions_save_and_guard_logout),
            ("setup_users_list_add_edit_protect_the_last_manager_and_delete", setup_users_list_add_edit_protect_the_last_manager_and_delete),
            ("printer_setup_lists_checks_detects_saves_and_test_prints_with_a_warning_on_failure", printer_setup_lists_checks_detects_saves_and_test_prints_with_a_warning_on_failure),
            ("a_missing_single_barcode_is_refused_and_nothing_is_saved", a_missing_single_barcode_is_refused_and_nothing_is_saved),
            ("the_first_product_added_to_a_new_variant_group_gives_the_group_its_cost", the_first_product_added_to_a_new_variant_group_gives_the_group_its_cost),
            ("the_groups_page_lists_deletes_and_explains_a_refusal", the_groups_page_lists_deletes_and_explains_a_refusal),
            ("stock_settings_load_validate_save_and_guard_logout", stock_settings_load_validate_save_and_guard_logout),
            ("the_groups_list_pages_searches_clears_and_refreshes", the_groups_list_pages_searches_clears_and_refreshes),
            ("a_new_group_ticks_products_asks_before_moving_one_and_saves_everything_together", a_new_group_ticks_products_asks_before_moving_one_and_saves_everything_together),
            ("editing_a_group_shows_its_numbers_unticking_takes_a_product_out_and_errors_keep_the_form_open", editing_a_group_shows_its_numbers_unticking_takes_a_product_out_and_errors_keep_the_form_open),
        ];
        let mut failed = Vec::new();
        for (name, run) in scenarios {
            if std::panic::catch_unwind(*run).is_err() {
                failed.push(*name);
            }
        }
        assert!(failed.is_empty(), "these UI scenarios failed: {failed:?}");
    }
}

#[cfg(test)]
mod screen_characters {
    /// Windows draws a missing symbol as an empty box. Only characters its standard UI font has
    /// (and the tick and warning sign, seen working there) may be used on screen.
    #[test]
    fn the_screens_use_only_characters_windows_can_draw() {
        const ALLOWED: &str = "·×÷–—“”‘’•…‹›←→−▲▼✓⚠";
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut bad = Vec::new();
        let mut folders = vec![root.join("ui"), root.join("src")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                // test code and comments never reach the screen
                let shown = text.split("#[cfg(test)]").next().unwrap_or_default();
                for line in shown.lines().filter(|l| !l.trim_start().starts_with("//")) {
                    let code = line.split(" // ").next().unwrap_or_default();
                    bad.extend(code.chars().filter(|c| !c.is_ascii() && !ALLOWED.contains(*c)).map(|c| format!("{c} in {}", path.display())));
                }
            }
        }
        bad.sort();
        bad.dedup();
        assert!(bad.is_empty(), "{bad:#?}");
    }
}
