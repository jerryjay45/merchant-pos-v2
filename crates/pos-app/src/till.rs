//! The cashier screen: scanning into three carts, with totals. Payment, receipts and sessions
//! come next. The money rules are in `pos_core::cart`.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    clean_scan, fmt_qty, format_money, parse_decimal_qty, Cart, ConfigRepository, DiscountLevel, ProductRepository,
    QuickKeyRepository, Role, SearchMode, SellItem, TillRepository, User,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{supervisor::Ctx, TillKey, TillLine, TillWindow};

const CARTS: usize = 3;
const SHOWN: usize = 30;

/// What the open box will do on OK.
enum Ask {
    Weigh(SellItem),
    Qty(usize),
    /// A removal waiting for a supervisor's password.
    Remove(Removal),
    Clear,
    Logout,
}

#[derive(Clone, Copy)]
enum Removal {
    Line(usize),
    All,
}

struct Till {
    carts: [Cart; CARTS],
    active: usize,
    mode: SearchMode,
    results: Vec<SellItem>,
    selected: Option<usize>,
    quick: Vec<Option<i64>>,
    ask: Option<Ask>,
    gct_rate: f64,
    levels: Vec<DiscountLevel>,
    symbol: String,
    remove_auth: bool,
    low_stock: Option<f64>,
}

#[derive(Clone)]
struct Env {
    win: slint::Weak<TillWindow>,
    ctx: Arc<Ctx>,
    till: Rc<RefCell<Till>>,
}

/// "25 Dec 2026   05:47:09 PM", as the Python top bar shows it.
fn clock_text() -> String {
    chrono::Local::now().format("%d %b %Y   %I:%M:%S %p").to_string()
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Env {
    fn with(&self, f: impl FnOnce(&Env, &TillWindow)) {
        if let Some(w) = self.win.upgrade() {
            f(self, &w);
        }
    }

    fn show(&self, win: &TillWindow) {
        let t = self.till.borrow();
        let today = today();
        let money = |c: i64| SharedString::from(format_money(c, &t.symbol));
        let cart = &t.carts[t.active];
        let lines: Vec<TillLine> = cart
            .lines
            .iter()
            .map(|l| {
                let a = l.amounts(t.gct_rate, &t.levels, &today);
                let unit = &l.item.unit;
                TillLine {
                    name: l.item.line_name().into(),
                    qty: if unit.is_empty() { fmt_qty(l.qty) } else { format!("{} {unit}", fmt_qty(l.qty)) }.into(),
                    price: if unit.is_empty() { money(l.item.price_cents) } else { format!("{}/{unit}", money(l.item.price_cents)).into() },
                    discount: if a.discount > 0 { format!("-{}", money(a.discount)).into() } else { "—".into() },
                    gct: money(a.gct),
                    total: money(a.total),
                }
            })
            .collect();
        let sum = cart.totals(t.gct_rate, &t.levels, &today);
        win.set_lines(ModelRc::new(VecModel::from(lines)));
        win.set_cart_number(t.active as i32 + 1);
        win.set_subtotal(money(sum.subtotal));
        win.set_gct(money(sum.gct));
        win.set_discount(money(sum.discount));
        win.set_total(money(sum.total));
        win.set_mode(t.mode.label().into());
    }

    fn close_results(&self, win: &TillWindow) {
        {
            let mut t = self.till.borrow_mut();
            t.results.clear();
            t.selected = None;
        }
        win.set_results(ModelRc::default());
        win.set_result_index(-1);
        win.set_matches("".into());
    }

    fn reset_search(&self, win: &TillWindow) {
        self.close_results(win);
        win.set_search("".into());
        win.set_qty("1".into());
        win.invoke_focus_search();
    }

    /// The quantity box; anything that isn't a positive number counts as 1.
    fn qty(win: &TillWindow) -> f64 {
        parse_decimal_qty(&win.get_qty()).filter(|q| *q > 0.0 && *q <= 9999.0).unwrap_or(1.0)
    }

    /// Adds what was found; weighed goods ask for the weight first.
    fn add(&self, win: &TillWindow, item: SellItem) {
        let qty = Self::qty(win);
        win.set_notice("".into());
        self.reset_search(win);
        if item.unit.is_empty() {
            self.put(win, item, qty);
        } else {
            let price = format!("{} per {}", format_money(item.price_cents, &self.till.borrow().symbol), item.unit);
            let typed = if qty == 1.0 { String::new() } else { fmt_qty(qty) };
            let title = format!("Weight of {} ({})", item.name, item.unit);
            self.ask(win, Ask::Weigh(item), "qty", &title, &price, &typed);
        }
    }

    fn put(&self, win: &TillWindow, item: SellItem, qty: f64) {
        let mut t = self.till.borrow_mut();
        if t.low_stock.is_some_and(|limit| item.sell_stock <= limit) {
            win.set_banner(format!("⚠  Low stock: {}  ({})", item.line_name(), fmt_qty(item.sell_stock)).into());
        }
        let active = t.active;
        t.carts[active].add(item, qty);
        drop(t);
        self.show(win);
    }

    fn enter(&self, win: &TillWindow) {
        let selected = {
            let t = self.till.borrow();
            t.selected.and_then(|i| t.results.get(i).cloned())
        };
        if let Some(item) = selected {
            return self.add(win, item);
        }
        let raw = win.get_search();
        let text = clean_scan(&raw);
        if text.is_empty() {
            return self.checkout(win);
        }
        let mode = self.till.borrow().mode;
        let (exact, mut found) = match self.ctx.products.till_search(text, mode, SHOWN as u32 + 1) {
            Ok(r) => r,
            Err(e) => return win.set_notice(format!("Could not search: {e}").into()),
        };
        if let Some(item) = exact {
            return self.add(win, item);
        }
        if found.len() == 1 {
            return self.add(win, found.remove(0));
        }
        self.close_results(win);
        if found.is_empty() {
            win.set_notice(format!("Product not found: {text}").into());
            win.set_search("".into());
            return;
        }
        win.set_notice("".into());
        let over = found.len() > SHOWN;
        found.truncate(SHOWN);
        let symbol = self.till.borrow().symbol.clone();
        let rows: Vec<SharedString> = found
            .iter()
            .map(|p| {
                let unit = if p.unit.is_empty() { String::new() } else { format!("/{}", p.unit) };
                let gct = if p.gct { "GCT" } else { "No GCT" };
                format!("{}  —  {}{unit}   [{gct}]", p.line_name(), format_money(p.price_cents, &symbol)).into()
            })
            .collect();
        win.set_matches(
            if over { format!("{SHOWN}+ matches: showing the first {SHOWN}. Keep typing to narrow it down.") } else { format!("{} matches", found.len()) }.into(),
        );
        win.set_results(ModelRc::new(VecModel::from(rows)));
        win.set_result_index(0);
        let mut t = self.till.borrow_mut();
        t.results = found;
        t.selected = Some(0);
    }

    fn move_selection(&self, win: &TillWindow, step: i32) {
        let mut t = self.till.borrow_mut();
        let Some(i) = t.selected else { return };
        let next = (i as i32 + step).clamp(0, t.results.len() as i32 - 1) as usize;
        t.selected = Some(next);
        win.set_result_index(next as i32);
    }

    fn quick_key(&self, win: &TillWindow, slot: usize) {
        let Some(id) = self.till.borrow().quick.get(slot).copied().flatten() else { return };
        match self.ctx.products.sell_item(id) {
            Ok(Some(item)) => self.add(win, item),
            Ok(None) => win.set_notice("That quick key's product has been deleted.".into()),
            Err(e) => win.set_notice(format!("Could not read the product: {e}").into()),
        }
    }

    fn checkout(&self, win: &TillWindow) {
        let t = self.till.borrow();
        if !t.carts[t.active].lines.is_empty() {
            win.set_notice("Payment isn't built yet: it is the next piece.".into());
        }
    }

    // ── the box on top ──

    fn ask(&self, win: &TillWindow, what: Ask, kind: &str, title: &str, note: &str, value: &str) {
        self.till.borrow_mut().ask = Some(what);
        win.set_ask_title(title.into());
        win.set_ask_note(note.into());
        win.set_ask_value(value.into());
        win.set_ask_user("".into());
        win.set_ask_error("".into());
        win.set_ask(kind.into());
    }

    fn close_ask(&self, win: &TillWindow) {
        self.till.borrow_mut().ask = None;
        win.set_ask_value("".into()); // never leave a password behind
        win.set_ask("".into());
    }

    fn removal(&self, win: &TillWindow, what: Removal) {
        let (auth, count) = {
            let t = self.till.borrow();
            (t.remove_auth, t.carts[t.active].lines.len())
        };
        if count == 0 {
            return;
        }
        let title = match what {
            Removal::Line(_) => "Remove this item?",
            Removal::All => "Clear the whole cart?",
        };
        if auth {
            self.ask(win, Ask::Remove(what), "auth", title, "A supervisor or manager must approve this.", "");
        } else if matches!(what, Removal::All) {
            self.ask(win, Ask::Clear, "confirm", title, "This cannot be undone.", "");
        } else {
            self.remove_now(win, what);
        }
    }

    fn remove_now(&self, win: &TillWindow, what: Removal) {
        {
            let mut t = self.till.borrow_mut();
            let active = t.active;
            let lines = &mut t.carts[active].lines;
            match what {
                Removal::Line(i) if i < lines.len() => {
                    lines.remove(i);
                }
                Removal::Line(_) => {}
                Removal::All => lines.clear(),
            }
        }
        self.show(win);
    }

    /// OK on the box. Returns true when the till should log out.
    fn ok(&self, win: &TillWindow) -> bool {
        let Some(ask) = self.till.borrow_mut().ask.take() else { return false };
        match ask {
            Ask::Weigh(_) | Ask::Qty(_) => {
                let typed = parse_decimal_qty(&win.get_ask_value()).map(pos_core::clean_qty);
                let Some(qty) = typed.filter(|q| *q > 0.0 && *q <= 9999.0) else {
                    self.till.borrow_mut().ask = Some(ask);
                    win.set_ask_error("Enter a number above 0, like 2 or 1.5.".into());
                    return false;
                };
                self.close_ask(win);
                match ask {
                    Ask::Weigh(item) => self.put(win, item, qty),
                    Ask::Qty(i) => {
                        let mut t = self.till.borrow_mut();
                        let active = t.active;
                        if let Some(l) = t.carts[active].lines.get_mut(i) {
                            l.qty = qty;
                        }
                        drop(t);
                        self.show(win);
                    }
                    _ => {}
                }
            }
            Ask::Remove(what) => {
                // the same sign-in check as the login screen
                let user = pos_core::AuthService::new(self.ctx.users.clone())
                    .and_then(|a| a.login(&win.get_ask_user(), &win.get_ask_value()));
                if matches!(user, Ok(User { role: Role::Supervisor | Role::Manager, .. })) {
                    self.close_ask(win);
                    self.remove_now(win, what);
                } else {
                    self.till.borrow_mut().ask = Some(ask);
                    win.set_ask_value("".into());
                    win.set_ask_error("That isn't a supervisor or manager sign-in.".into());
                }
            }
            Ask::Clear => {
                self.close_ask(win);
                self.remove_now(win, Removal::All);
            }
            Ask::Logout => return true,
        }
        false
    }
}

/// Builds the till for `user`. `logout` runs when the cashier leaves.
pub fn open(user: &User, ctx: Arc<Ctx>, logout: impl Fn() + 'static) -> Result<TillWindow, slint::PlatformError> {
    let win = TillWindow::new()?;
    let cfg = &ctx.config;
    let flag = |k: &str| cfg.get_bool(k, false).unwrap_or(false);
    let symbol = cfg.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into());
    let quick = ctx.config.quick_key_ids().unwrap_or_default();
    let keys: Vec<TillKey> = quick
        .iter()
        .map(|id| match id.and_then(|id| ctx.products.sell_item(id).ok().flatten()) {
            Some(p) => TillKey { label: p.name.into(), price: format_money(p.price_cents, &symbol).into() },
            None => TillKey::default(),
        })
        .collect();
    win.set_keys(ModelRc::new(VecModel::from(keys)));
    win.set_cashier(user.full_name.as_str().into());
    win.set_qty_edit(flag("allow_cart_qty_edit"));
    let till = Till {
        carts: Default::default(),
        active: 0,
        mode: SearchMode::default(),
        results: Vec::new(),
        selected: None,
        quick,
        ask: None,
        gct_rate: cfg.get_float("gct_rate", 0.165).unwrap_or(0.165),
        levels: ctx.products.discount_levels().unwrap_or_default(),
        symbol,
        remove_auth: flag("require_remove_auth"),
        low_stock: flag("low_stock_warning").then(|| cfg.get_int("low_stock_threshold", 5).unwrap_or(5) as f64),
    };
    let env = Env { win: win.as_weak(), ctx: ctx.clone(), till: Rc::new(RefCell::new(till)) };
    env.show(&win);

    macro_rules! on {
        ($setter:ident, |$e:ident, $w:ident $(, $a:ident)*| $body:expr) => {{
            let env = env.clone();
            win.$setter(move |$($a),*| env.with(|$e, $w| $body));
        }};
    }
    win.set_clock(clock_text().into());
    let timer = slint::Timer::default();
    let weak = win.as_weak();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
        if let Some(w) = weak.upgrade() {
            w.set_clock(clock_text().into());
        }
    });
    on!(on_qty_step, |_e, w, step| {
        // stays above 0: from 1 the Down arrow does nothing
        let next = pos_core::clean_qty(Env::qty(w) + f64::from(step));
        if next > 0.0 && next <= 9999.0 {
            w.set_qty(fmt_qty(next).into());
        }
    });
    on!(on_search_enter, |e, w| e.enter(w));
    on!(on_search_edited, |e, w| {
        e.close_results(w);
        w.set_notice("".into());
    });
    on!(on_dismiss, |e, w| {
        e.close_results(w);
        w.set_search("".into());
        w.set_notice("".into());
        w.invoke_focus_search();
    });
    on!(on_move, |e, w, step| e.move_selection(w, step));
    on!(on_pick, |e, w, i| {
        let item = e.till.borrow().results.get(i as usize).cloned();
        if let Some(item) = item {
            e.add(w, item);
        }
    });
    on!(on_next_mode, |e, w| {
        let mode = e.till.borrow().mode.next();
        e.till.borrow_mut().mode = mode;
        e.close_results(w);
        e.show(w);
    });
    on!(on_quick_key, |e, w, i| e.quick_key(w, i as usize));
    on!(on_edit_qty, |e, w, i| {
        let line = {
            let t = e.till.borrow();
            t.carts[t.active].lines.get(i as usize).map(|l| (l.item.name.clone(), fmt_qty(l.qty)))
        };
        if let Some((name, qty)) = line {
            e.ask(w, Ask::Qty(i as usize), "qty", &format!("Quantity of {name}"), "", &qty);
        }
    });
    on!(on_remove, |e, w, i| e.removal(w, Removal::Line(i as usize)));
    on!(on_clear, |e, w| e.removal(w, Removal::All));
    on!(on_cart_step, |e, w, step| {
        {
            let mut t = e.till.borrow_mut();
            t.active = (t.active as i32 + step).rem_euclid(CARTS as i32) as usize;
        }
        e.reset_search(w);
        w.set_notice("".into());
        e.show(w);
    });
    on!(on_checkout, |e, w| e.checkout(w));
    on!(on_ask_cancel, |e, w| e.close_ask(w));

    let logout = Rc::new(logout);
    {
        let (env, logout) = (env.clone(), logout.clone());
        win.on_ask_ok(move || {
            env.with(|e, w| {
                if e.ok(w) {
                    logout();
                }
            })
        });
    }
    win.on_logout(move || {
        let _running = &timer;
        env.with(|e, w| {
            // carts aren't stored: say so before they are lost
            if e.till.borrow().carts.iter().all(|c| c.lines.is_empty()) {
                logout();
            } else {
                e.ask(w, Ask::Logout, "confirm", "Log out?", "Items still in a cart will be lost.", "");
            }
        })
    });
    Ok(win)
}
