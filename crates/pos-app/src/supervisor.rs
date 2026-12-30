//! The supervisor / manager window. All decisions (which areas a role sees, paging, money format,
//! what a search matches) live in `pos-core` / `pos-db`; this file only moves data between them
//! and the window.

use std::sync::{Arc, Mutex};

use pos_core::{
    areas_for, format_money, nav, ConfigRepository, Pager, ProductQuery, ProductRepository, ProductRow, Role, User,
};
use pos_db::{ConfigStore, ProductsStore, SalesStore, UsersStore};
use slint::{platform::WindowEvent, ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{groups, product_form, quick_keys, stock, NavItem, ProductRowData, SupervisorWindow};

const PAGE_SIZE: u32 = 50; // same as the Python list

/// Everything a signed-in window needs from storage.
pub struct Ctx {
    pub config: Arc<dyn ConfigStore>,
    pub products: Arc<dyn ProductsStore>,
    /// For names in places like the stock history.
    pub users: Arc<dyn UsersStore>,
    /// The sales record.
    pub sales: Arc<dyn SalesStore>,
    /// Where text copies of receipts go (`None` in tests).
    pub receipts: Option<std::path::PathBuf>,
    /// The printers of this PC: what is installed, what a driver reports, and where bytes are sent.
    pub printers: Arc<dyn pos_print::PrinterSystem>,
}

/// Search text, current page, and a counter so a slow, older load can't overwrite a newer one.
struct ListState {
    search: String,
    pager: Pager,
    token: u64,
    currency: String,
}

type Shared = Arc<Mutex<ListState>>;

fn nav_model(items: impl IntoIterator<Item = (&'static str, &'static str)>) -> ModelRc<NavItem> {
    ModelRc::new(VecModel::from(
        items.into_iter().map(|(k, t)| NavItem { key: k.into(), title: t.into() }).collect::<Vec<_>>(),
    ))
}

fn row_data(r: &ProductRow, currency: &str) -> ProductRowData {
    let tags = r.tags();
    ProductRowData {
        id: i32::try_from(r.id).unwrap_or(i32::MAX),
        name: r.name.as_str().into(),
        barcode: r.barcode.as_str().into(),
        cost: format_money(r.cost_cents, currency).into(),
        price: format_money(r.price_cents, currency).into(),
        tags: if tags.is_empty() { "—".into() } else { tags.join("  ·  ").into() },
    }
}

/// Loads the current page off the UI thread. Only the newest request may update the window.
fn load(win: &SupervisorWindow, ctx: &Arc<Ctx>, state: &Shared) {
    let (query, token) = {
        let mut s = state.lock().unwrap();
        s.token += 1;
        (
            ProductQuery { search: s.search.clone(), limit: PAGE_SIZE, offset: s.pager.offset() },
            s.token,
        )
    };
    win.set_loading(true);
    win.set_error_text("".into());

    let (ctx, weak, state) = (ctx.clone(), win.as_weak(), state.clone());
    std::thread::spawn(move || {
        let result = ctx.products.list(&query);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = weak.upgrade() else { return };
            let mut s = state.lock().unwrap();
            if token != s.token {
                return; // a newer request replaced this one
            }
            win.set_loading(false);
            match result {
                Ok(page) => {
                    let before = s.pager.page;
                    s.pager.set_total(page.total);
                    if s.pager.page != before {
                        // The list got shorter (e.g. a narrower search): the page we asked for no
                        // longer exists, so fetch the last one that does.
                        drop(s);
                        return load(&win, &ctx, &state);
                    }
                    let rows: Vec<_> = page.rows.iter().map(|r| row_data(r, &s.currency)).collect();
                    let shown = rows.len();
                    win.set_rows(ModelRc::new(VecModel::from(rows)));
                    win.set_page_label(s.pager.page_label().into());
                    win.set_range_label(s.pager.range_label(shown).into());
                    win.set_can_prev(s.pager.has_prev());
                    win.set_can_next(s.pager.has_next());
                    win.set_empty_text(if s.search.trim().is_empty() {
                        "No products yet. Add one, or import your list, to get started.".into()
                    } else {
                        SharedString::from(format!("No products match “{}”.", s.search.trim()))
                    });
                }
                Err(e) => {
                    win.set_rows(ModelRc::new(VecModel::from(Vec::<ProductRowData>::new())));
                    win.set_range_label("".into());
                    win.set_error_text(format!("Could not read the product list: {e}").into());
                }
            }
        });
    });
}

fn show_page(win: &SupervisorWindow, key: &str, title: &str, ctx: &Arc<Ctx>, state: &Shared, first_time: &mut bool, groups: &groups::Page, stock: &stock::Page, quick: &quick_keys::Page, item_groups: &crate::item_groups::Page, stock_settings: &crate::stock_settings::Page, setup: &crate::setup_pages::Pages) {
    win.set_current_page(key.into());
    win.set_page_title(title.into());
    let built = nav::is_built(key);
    win.set_page_built(built);
    if key == "groups" && built {
        groups.load(win); // the page always shows what is stored now
    }
    if built && crate::setup_pages::Pages::KEYS.contains(&key) {
        setup.load(key, win);
    }
    if key == "stocksettings" && built {
        stock_settings.load(win); // the page always shows what is stored now
    }
    if key == "itemgroups" && built {
        item_groups.load(win);
    }
    if key == "quickkeys" && built {
        quick.load(win);
    }
    if key == "stock" && built {
        stock.load(win); // stock changes at every till, so always read it fresh
    }
    if key == "products" && built && *first_time {
        *first_time = false; // pages load the first time they are opened, like the Python tabs
        load(win, ctx, state);
    }
}

/// Shows the window the way a till wants it: maximized, at the zoom saved with the login
/// screen's zoom buttons (`ui_scale_pct`, 70 to 150, default 100).
///
/// The zoom multiplies the window's scale factor, so text, buttons and spacing all grow together.
pub fn present(win: &SupervisorWindow, ctx: &Ctx) -> Result<(), slint::PlatformError> {
    win.show()?;
    // Maximizing is a request to the window manager, so it only works once the window is on screen;
    // asked for straight after show() it is ignored. Ask again a moment later, from the event loop.
    let weak = win.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(150), move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_maximized(true);
        }
    });
    let pct = ctx.config.get_int("ui_scale_pct", 100).unwrap_or(100).clamp(70, 150);
    if pct != 100 {
        let base = win.window().scale_factor();
        win.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: base * pct as f32 / 100.0 });
    }
    Ok(())
}

/// Builds the window for a signed-in supervisor or manager. `on_logout` runs when Logout is pressed.
pub fn open(user: &User, ctx: Arc<Ctx>, on_logout: impl Fn() + 'static) -> Result<SupervisorWindow, slint::PlatformError> {
    let win = SupervisorWindow::new()?;
    let currency = ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into());
    let state: Shared = Arc::new(Mutex::new(ListState {
        search: String::new(),
        pager: Pager::new(PAGE_SIZE),
        token: 0,
        currency,
    }));

    let role_text = match user.role {
        Role::Manager => "Manager",
        _ => "Supervisor",
    };
    win.set_role_text(role_text.into());
    win.set_user_name(user.full_name.to_uppercase().into());

    let areas = areas_for(user.role);
    win.set_areas(nav_model(areas.iter().map(|a| (a.key, a.title))));

    let areas = Arc::new(areas);
    let first_load = std::rc::Rc::new(std::cell::Cell::new(true));
    // The Yes/No box is shared: the product dialog and the Groups & Discounts page both use it.
    let confirm_slot: groups::ConfirmSlot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let groups_page = groups::wire(&win, ctx.clone(), confirm_slot.clone());
    let stock_page = stock::wire(&win, ctx.clone(), user.id);
    let quick_page = quick_keys::wire(&win, ctx.clone());
    let item_groups_page = crate::item_groups::wire(&win, ctx.clone(), confirm_slot.clone(), user.id);
    let stock_settings_page = crate::stock_settings::wire(&win, ctx.clone());
    crate::dbf_page::wire(&win, ctx.clone());
    // the print worker: receipts are queued and printed in order; a failure shows the warning bar
    let printing = crate::printing::Printing::start(&win, ctx.printers.clone());
    let setup_pages = crate::setup_pages::wire(&win, ctx.clone(), confirm_slot.clone(), user.id, printing.clone());

    // Open the first area / first page.
    let select_area = {
        let (weak, areas, ctx, state, first_load, groups_page, stock_page, quick_page, ig_page, ss_page, setup) = (win.as_weak(), areas.clone(), ctx.clone(), state.clone(), first_load.clone(), groups_page.clone(), stock_page.clone(), quick_page.clone(), item_groups_page.clone(), stock_settings_page.clone(), setup_pages.clone());
        move |key: &str, page_key: Option<&str>| {
            let Some(win) = weak.upgrade() else { return };
            let Some(area) = areas.iter().find(|a| a.key == key) else { return };
            win.set_current_area(area.key.into());
            win.set_pages(nav_model(area.pages.iter().map(|p| (p.key, p.title))));
            let page = page_key
                .and_then(|k| area.pages.iter().find(|p| p.key == k))
                .or_else(|| area.pages.first());
            if let Some(p) = page {
                let mut first = first_load.get();
                show_page(&win, p.key, p.title, &ctx, &state, &mut first, &groups_page, &stock_page, &quick_page, &ig_page, &ss_page, &setup);
                first_load.set(first);
            }
        }
    };
    let select_area = std::rc::Rc::new(select_area);

    // The Python window opens on Sales; until the Sales pages exist here, start on Inventory > Products.
    let start = areas.iter().find(|a| a.pages.iter().any(|p| nav::is_built(p.key))).or_else(|| areas.first());
    if let Some(a) = start {
        let built = a.pages.iter().find(|p| nav::is_built(p.key)).map(|p| p.key);
        select_area(a.key, built);
    }

    let sa = select_area.clone();
    win.on_area_selected(move |k| sa(k.as_str(), None));

    let (weak, areas2, ctx2, state2, first2, groups2, stock2, quick2, ig2, ss2, setup2) = (win.as_weak(), areas.clone(), ctx.clone(), state.clone(), first_load.clone(), groups_page.clone(), stock_page.clone(), quick_page.clone(), item_groups_page.clone(), stock_settings_page.clone(), setup_pages.clone());
    win.on_page_selected(move |k| {
        let Some(win) = weak.upgrade() else { return };
        let area_key = win.get_current_area();
        let Some(p) = areas2.iter().find(|a| a.key == area_key.as_str()).and_then(|a| a.pages.iter().find(|p| p.key == k.as_str())) else { return };
        let mut first = first2.get();
        show_page(&win, p.key, p.title, &ctx2, &state2, &mut first, &groups2, &stock2, &quick2, &ig2, &ss2, &setup2);
        first2.set(first);
    });

    // search / paging
    let (weak, c, s) = (win.as_weak(), ctx.clone(), state.clone());
    win.on_search(move |text| {
        let Some(win) = weak.upgrade() else { return };
        {
            let mut st = s.lock().unwrap();
            st.search = text.trim().to_string();
            st.pager.first();
        }
        load(&win, &c, &s);
    });
    let (weak, c, s) = (win.as_weak(), ctx.clone(), state.clone());
    win.on_clear_search(move || {
        let Some(win) = weak.upgrade() else { return };
        {
            let mut st = s.lock().unwrap();
            st.search.clear();
            st.pager.first();
        }
        win.set_search_text("".into());
        load(&win, &c, &s);
    });
    let (weak, c, s) = (win.as_weak(), ctx.clone(), state.clone());
    win.on_refresh(move || {
        let Some(win) = weak.upgrade() else { return };
        s.lock().unwrap().pager.first();
        load(&win, &c, &s);
    });
    let (weak, c, s) = (win.as_weak(), ctx.clone(), state.clone());
    win.on_prev_page(move || {
        let Some(win) = weak.upgrade() else { return };
        s.lock().unwrap().pager.prev();
        load(&win, &c, &s);
    });
    let (weak, c, s) = (win.as_weak(), ctx.clone(), state.clone());
    win.on_next_page(move || {
        let Some(win) = weak.upgrade() else { return };
        s.lock().unwrap().pager.next();
        load(&win, &c, &s);
    });

    // Add / Edit / Delete: after a change the list reloads (same search and page).
    let reload: std::rc::Rc<dyn Fn()> = {
        let (weak, c, s) = (win.as_weak(), ctx.clone(), state.clone());
        std::rc::Rc::new(move || {
            if let Some(win) = weak.upgrade() {
                load(&win, &c, &s);
            }
        })
    };
    product_form::wire(&win, ctx, reload, confirm_slot.clone(), user.id);

    // Logging out with edits that were never saved asks first (like the Python app).
    let on_logout = std::rc::Rc::new(on_logout);
    {
        let (weak, groups_page, quick_page, stock_settings_page, setup_for_logout, slot) = (win.as_weak(), groups_page.clone(), quick_page.clone(), stock_settings_page.clone(), setup_pages.clone(), confirm_slot);
        win.on_logout(move || {
            let mut unsaved = Vec::new();
            if groups_page.is_dirty() {
                unsaved.push("Groups & Discounts");
            }
            if quick_page.is_dirty() {
                unsaved.push("Quick Keys");
            }
            if stock_settings_page.is_dirty() {
                unsaved.push("Stock Settings");
            }
            unsaved.extend(setup_for_logout.unsaved());
            if unsaved.is_empty() {
                return on_logout();
            }
            let Some(win) = weak.upgrade() else { return };
            let on_logout = on_logout.clone();
            groups::ask(
                &win,
                &slot,
                "Unsaved changes",
                &format!("You have unsaved changes in: {}.\n\nLogging out will discard them. Log out anyway?", unsaved.join(", ")),
                "Log out anyway",
                Box::new(move |_| on_logout()),
            );
        });
    }
    Ok(win)
}
