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
use pos_db::{ConfigDb, ProductsDb, UsersDb};
use slint::ComponentHandle;

mod groups;
mod item_groups;
mod stock_settings;
mod stock;
mod product_form;
mod quick_keys;
mod supervisor;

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
    std::fs::create_dir_all(&dir)?;
    let users = Arc::new(UsersDb::open(dir.join("users.db"))?);
    let config = Arc::new(ConfigDb::open(dir.join("config.db"))?);
    let products = Arc::new(ProductsDb::open(dir.join("products.db"))?);
    let ctx = Arc::new(supervisor::Ctx { config: config.clone(), products, users: users.clone() });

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

    win.run()?;
    Ok(())
}

thread_local! {
    // The signed-in window must stay alive while it is shown. Replaced on the next sign-in.
    static OPEN_WINDOW: std::cell::RefCell<Option<SupervisorWindow>> = const { std::cell::RefCell::new(None) };
}

/// Opens the window for `user.role` and hides the login window; Logout brings the login back.
/// Cashiers don't have a window yet (the cashier screen is the next big piece).
fn on_signed_in(win: &LoginWindow, user: User, ctx: Arc<supervisor::Ctx>) {
    println!("Signed in: {} ({})", user.full_name, user.role);
    win.set_username("".into());
    win.set_password("".into());

    if user.role == Role::Cashier {
        win.set_info_text(format!("Signed in as {} (cashier). The cashier window comes next.", user.full_name).into());
        return;
    }
    let login = win.as_weak();
    let present_ctx = ctx.clone();
    match supervisor::open(&user, ctx, move || {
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
    use std::sync::Arc;

    use pos_core::{PackRole, ProductRepository, Role, User};
    use pos_db::{ConfigDb, ProductsDb, UsersDb};

    use crate::{supervisor, SupervisorWindow};

    fn window() -> (SupervisorWindow, Arc<supervisor::Ctx>) {
        i_slint_backend_testing::init_no_event_loop();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
        });
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        (win, ctx)
    }

    fn id_of(ctx: &supervisor::Ctx, barcode: &str) -> i64 {
        let page = ctx.products.list(&pos_core::ProductQuery { search: barcode.into(), limit: 10, offset: 0 }).unwrap();
        page.rows.into_iter().find(|r| r.barcode == barcode).unwrap_or_else(|| panic!("no product {barcode}")).id
    }

    #[test]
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

    #[test]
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

    #[test]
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
    #[test]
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
    /// Runs the event loop for a moment, so background list loads can land.
    fn pump() {
        slint::Timer::single_shot(std::time::Duration::from_millis(400), || {
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
    }

    #[test]
    fn the_groups_page_lists_deletes_and_explains_a_refusal() {
        use pos_core::{CaseLink, CaseSetting, GroupKind, PriceMode, ProductWrite};
        use slint::Model;
        i_slint_backend_testing::init_integration_test_with_system_time();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
        });
        let w = |barcode: &str, name: &str, cost: i64, price: i64| ProductWrite {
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
        case.case = Some(CaseSetting::new(Some(CaseLink::VariantGroup(dove.id)), 6, PriceMode::Markup));
        ctx.products.add(&case, 0.10).unwrap();

        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Supervisor, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), || {}).unwrap();
        win.invoke_page_selected("itemgroups".into());
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 1);
        assert_eq!(win.get_ig_rows().row_data(0).unwrap().name.to_string(), "FANTA");

        // delete the alias group: asked first, then the product stays with the group's numbers
        win.invoke_ig_delete(0);
        assert_eq!(win.get_confirm_title().to_string(), "Delete group");
        assert!(win.get_confirm_message().contains("1 product will leave the group: FANTA 500"));
        win.invoke_confirmed();
        pump();
        assert!(win.get_ig_status().contains("Deleted the alias group FANTA"), "{}", win.get_ig_status());
        assert_eq!(win.get_ig_rows().row_count(), 0);
        let p = ctx.products.get(member).unwrap().unwrap();
        assert_eq!((p.cost_cents, p.price_cents, p.alias_group_id), (200, 300, None));

        // the variant group has a mixed case: refused, with the reason, and nothing asked
        win.set_ig_kind_index(1);
        win.invoke_ig_kind_changed();
        pump();
        assert_eq!(win.get_ig_rows().row_count(), 1);
        assert_eq!(win.get_ig_rows().row_data(0).unwrap().stock.to_string(), "Out");
        win.invoke_ig_delete(0);
        assert_eq!(win.get_confirm_title().to_string(), "");
        assert!(win.get_ig_status().contains("DOVE 6 PACK") && win.get_ig_status().contains("Unlink"), "{}", win.get_ig_status());
        assert!(!win.get_ig_status_ok());
    }
    #[test]
    fn stock_settings_load_validate_save_and_guard_logout() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use pos_core::ConfigRepository;
        i_slint_backend_testing::init_no_event_loop();
        let ctx = Arc::new(supervisor::Ctx {
            config: Arc::new(ConfigDb::open_in_memory().unwrap()),
            products: Arc::new(ProductsDb::open_in_memory().unwrap()),
            users: Arc::new(UsersDb::open_in_memory().unwrap()),
        });
        ctx.config.set("stock_tracking", "1").unwrap();
        ctx.config.set("low_stock_threshold", "8").unwrap();
        let logged_out = Arc::new(AtomicBool::new(false));
        let flag = logged_out.clone();
        let user = User { id: 1, full_name: "T".into(), username: "t".into(), role: Role::Manager, is_active: true };
        let win = supervisor::open(&user, ctx.clone(), move || flag.store(true, Ordering::SeqCst)).unwrap();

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
}
