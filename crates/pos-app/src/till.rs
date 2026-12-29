//! The cashier screen: scanning into three carts, with totals. Payment, receipts and sessions
//! come next. The money rules are in `pos_core::cart`.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::cashier_prefs::{receipt_locked, CashierPrefs};
use pos_core::{
    parse_cash, CountBy, DrawerRepository, ShiftCash, TakingsRepository,
    receipt_format::{format_sale_lines, Biz, Receipt, SaleItem},
    pickup_ticket::{PickupItem, PickupReceipt},
    print_settings::PrintSettings,
    settle, NewSale, PayMethod, SaleLine, SaleStock, SalesRepository, ShiftRepository,
};
use pos_print::{
    logo::Logo,
    manager::{drawer_only_job, finish, load_pickup_settings, pickup_job, receipt_job},
    PrintEvent, PrintService,
};

use pos_core::{
    clean_scan, fmt_qty, format_money, parse_decimal_qty, Cart, ConfigRepository, DiscountLevel, ProductRepository,
    QuickKeyRepository, Role, SearchMode, SellItem, TillRepository, User,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{supervisor::Ctx, TillKey, TillLine, TillResult, TillWindow};

mod tools;

mod menu;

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
    /// The float to agree before selling.
    Float(i64),
    FloatChange(i64),
    OpenDrawer,
    /// Signing in to the Supervisor menu.
    Supervisor,
    Menu,
    Cash(menu::CashKind),
    ConfirmEnd,
    /// The cashier's blind count of the closed shift.
    CashierCount(i64),
    /// A supervisor confirms or corrects what the cashier counted.
    ConfirmCount(i64),
    /// (session, supervisor) counts the drawer.
    Count(i64, i64),
    /// The shift is over: OK logs out.
    Done,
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
    prefs: CashierPrefs,
    role: Role,
    results: Vec<SellItem>,
    selected: Option<usize>,
    quick: Vec<Option<i64>>,
    ask: Option<Ask>,
    /// Who signed in to the Supervisor menu.
    boss: Option<User>,
    gct_rate: f64,
    levels: Vec<DiscountLevel>,
    symbol: String,
    remove_auth: bool,
    low_stock: Option<f64>,
    user_id: i64,
    cashier: String,
    session: i64,
    quick_cash: Vec<f64>,
    last_receipt: Option<Receipt>,
    /// Price check: the matches listed, and the product shown.
    price_found: Vec<SellItem>,
    checked: Option<SellItem>,
}

#[derive(Clone)]
struct Env {
    win: slint::Weak<TillWindow>,
    ctx: Arc<Ctx>,
    till: Rc<RefCell<Till>>,
    printer: Rc<PrintService>,
    /// Closes an untouched Supervisor menu.
    idle: Rc<slint::Timer>,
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
            let typed = if qty == 1.0 { String::new() } else { fmt_qty(qty) };
            let (name, unit, price) = (item.name.clone(), item.unit.clone(), item.price_cents);
            self.weigh(win, Ask::Weigh(item), &name, &unit, price, &typed, "Add (Enter)");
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

    /// Adds something found through the search box, then switches the type back if asked to.
    fn add_searched(&self, win: &TillWindow, item: SellItem) {
        {
            let mut t = self.till.borrow_mut();
            if t.prefs.switch_back {
                t.mode = t.prefs.return_mode;
            }
        }
        self.add(win, item);
        self.show(win);
    }

    fn save_prefs(&self, win: &TillWindow, prefs: CashierPrefs) {
        let user = self.till.borrow().user_id;
        match prefs.save(&*self.ctx.config, user) {
            Ok(()) => self.till.borrow_mut().prefs = prefs,
            Err(e) => win.set_notice(format!("Could not save your settings: {e}").into()),
        }
    }

    fn enter(&self, win: &TillWindow) {
        let selected = {
            let t = self.till.borrow();
            t.selected.and_then(|i| t.results.get(i).cloned())
        };
        if let Some(item) = selected {
            return self.add_searched(win, item);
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
            return self.add_searched(win, item);
        }
        if found.len() == 1 {
            return self.add_searched(win, found.remove(0));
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
        let rows: Vec<TillResult> = found
            .iter()
            .map(|p| {
                let unit = if p.unit.is_empty() { String::new() } else { format!("/{}", p.unit) };
                let gct = if p.gct { "GCT" } else { "No GCT" };
                TillResult {
                    name: p.name.as_str().into(),
                    badge: p.pack_label.as_str().into(),
                    rest: format!("—  {}{unit}   [{gct}]", format_money(p.price_cents, &symbol)).into(),
                }
            })
            .collect();
        win.set_matches(
            if over { format!("{SHOWN}+ matches: showing the first {SHOWN}. Keep typing to narrow it down.") } else { format!("{} matches for \"{text}\"", found.len()) }.into(),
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
        if self.till.borrow().ask.is_some() {
            return;
        }
        let Some(id) = self.till.borrow().quick.get(slot).copied().flatten() else { return };
        match self.ctx.products.sell_item(id) {
            Ok(Some(item)) => self.add(win, item),
            Ok(None) => win.set_notice("That quick key's product has been deleted.".into()),
            Err(e) => win.set_notice(format!("Could not read the product: {e}").into()),
        }
    }

    // ── payment ──

    /// The open shift, or a new one unless the shop wants a supervisor to open them.
    fn shift(&self) -> Result<i64, String> {
        let user = self.till.borrow().user_id;
        let cfg = &self.ctx.config;
        if let Some(id) = self.ctx.users.open_shift(user).map_err(|e| e.to_string())? {
            return Ok(id);
        }
        if cfg.get_bool("session_gate", false).unwrap_or(false) {
            return Err("You don't have an active session. Please ask your supervisor to open one.".into());
        }
        let float = pos_core::setup_settings::CashDrawer::load(&**cfg).map_err(|e| e.to_string())?.float;
        self.ctx.users.start_shift(user, pos_core::to_cents(float)).map_err(|e| e.to_string())
    }

    // ── the shift and its drawer ──

    fn money(&self, cents: i64) -> String {
        let symbol = self.till.borrow().symbol.clone();
        if cents < 0 { format!("-{}", format_money(-cents, &symbol)) } else { format_money(cents, &symbol) }
    }

    /// Asks about an unconfirmed float. True when there is one to agree first.
    fn check_float(&self, win: &TillWindow, session: i64) -> bool {
        let Ok(Some(float)) = self.ctx.users.shift_state(session).map(|s| s.unconfirmed_float()) else { return false };
        let note = format!("{}\n\nIf the drawer holds a different amount, call a supervisor before selling.", self.money(float));
        self.ask(win, Ask::Float(session), "float", "Count the float in the drawer", &note, "");
        true
    }

    /// The signed-in supervisor or manager, from the box's name and password.
    fn approver(&self, win: &TillWindow) -> Option<User> {
        let user = pos_core::AuthService::new(self.ctx.users.clone()).and_then(|a| a.login(&win.get_ask_user(), &win.get_ask_value()));
        win.set_ask_value("".into()); // never leave a password behind
        match user {
            Ok(u) if matches!(u.role, Role::Supervisor | Role::Manager) => Some(u),
            _ => {
                win.set_ask_error("That isn't a supervisor or manager sign-in.".into());
                None
            }
        }
    }

    /// Closes the shift as `by`, then whoever Setup says counts the drawer.
    fn end_shift(&self, win: &TillWindow, by: &User) -> Result<(), String> {
        let text = |e: pos_core::StorageError| e.to_string();
        let user = self.till.borrow().user_id;
        let Some(session) = self.ctx.users.open_shift(user).map_err(text)? else { return Err("There is no open shift.".into()) };
        let count_by = CountBy::load(&*self.ctx.config).map_err(text)?;
        let total = self.ctx.sales.takings(session).map_err(text)?.total_sales;
        if !self.ctx.users.close_shift(session, total, by.id).map_err(text)? {
            return Err("This shift was already closed.".into());
        }
        crate::backup_page::automatic(&crate::backup_page::backups(&self.ctx), "shift");
        let float = self.ctx.users.shift_state(session).map_err(text)?.float;
        match (float, count_by) {
            (Some(_), CountBy::Cashier) => {
                self.ask(win, Ask::CashierCount(session), "count", "Count your drawer", "Enter all the cash in the drawer, float included. It can't be changed after you save it.", "");
                win.set_ask_ok_text("Save count".into());
                win.set_ask_cancel_text("Count later".into());
            }
            (Some(_), CountBy::Supervisor) => {
                let expected = self.expected(session)?;
                let note = format!("Expected in the drawer: {}\nEnter all the cash counted, float included.", self.money(expected));
                self.ask(win, Ask::Count(session, by.id), "count", "Count the drawer", &note, "");
                win.set_ask_ok_text("Save count".into());
                win.set_ask_cancel_text("Count later".into());
            }
            _ => self.done(win, "The shift is closed."),
        }
        Ok(())
    }

    fn expected(&self, session: i64) -> Result<i64, String> {
        let text = |e: pos_core::StorageError| e.to_string();
        let float = self.ctx.users.shift_state(session).map_err(text)?.float.unwrap_or(0);
        let t = self.ctx.sales.takings(session).map_err(text)?;
        let (paid_outs, safe_drops) = self.ctx.users.cash_removed(session).map_err(text)?;
        Ok(ShiftCash { float, cash_sales: t.cash_sales, cash_refunds: t.cash_refunds, paid_outs, safe_drops }.expected())
    }

    fn done(&self, win: &TillWindow, note: &str) {
        self.ask(win, Ask::Done, "info", "End of shift", note, "");
    }

    /// Saves the count of record and says how it came out.
    fn record_count(&self, win: &TillWindow, session: i64, counted: i64, by: i64) -> Result<(), String> {
        self.ctx.users.set_count(session, counted, by).map_err(|e| e.to_string())?;
        // the day's money is final now
        crate::backup_page::automatic(&crate::backup_page::backups(&self.ctx), "shift");
        let expected = self.expected(session)?;
        let difference = match counted - expected {
            0 => "The drawer balances.".to_string(),
            d if d < 0 => format!("SHORT by {}", self.money(-d)),
            d => format!("OVER by {}", self.money(d)),
        };
        let note = format!("Expected: {}\nCounted: {}\n{difference}", self.money(expected), self.money(counted));
        self.done(win, &note);
        Ok(())
    }

    fn checkout(&self, win: &TillWindow) {
        if self.till.borrow().ask.is_some() {
            return;
        }
        {
            let t = self.till.borrow();
            if t.carts[t.active].lines.is_empty() {
                return;
            }
        }
        let session = match self.shift() {
            Ok(id) => id,
            Err(e) => return win.set_notice(e.into()),
        };
        self.till.borrow_mut().session = session;
        self.close_results(win);
        if self.check_float(win, session) {
            return;
        }
        let cfg = &self.ctx.config;
        let default = cfg.get_bool("checkout_print_receipt_default", true).unwrap_or(true);
        let (role, mine) = {
            let t = self.till.borrow();
            (t.role, t.prefs.print_receipt)
        };
        let locked = receipt_locked(&**cfg, role).unwrap_or(false);
        win.set_pay_print(if locked { default } else { mine.unwrap_or(default) });
        win.set_pay_print_locked(locked);
        win.set_pay_total(win.get_total());
        win.set_pay_method(0);
        win.set_pay_cash("".into());
        win.set_pay_card("".into());
        win.set_pay_change("".into());
        win.set_pay_error("".into());
        win.set_notice("".into());
        self.pay_preview(win);
        win.set_paying(true);
    }

    fn method(win: &TillWindow) -> PayMethod {
        match win.get_pay_method() {
            1 => PayMethod::Card,
            2 => PayMethod::Split,
            _ => PayMethod::Cash,
        }
    }

    fn pay_preview(&self, win: &TillWindow) {
        let t = self.till.borrow();
        let total = t.carts[t.active].totals(t.gct_rate, &t.levels, &today()).total;
        let text = match settle(Self::method(win), total, &win.get_pay_cash(), &win.get_pay_card(), &t.symbol) {
            Ok(tender) if Self::method(win) != PayMethod::Card => format_money(tender.change, &t.symbol),
            _ => String::new(),
        };
        let ready = settle(Self::method(win), total, &win.get_pay_cash(), &win.get_pay_card(), &t.symbol).is_ok();
        win.set_pay_ready(ready);
        win.set_pay_change(text.into());
        win.set_pay_error("".into());
    }

    fn pay_confirm(&self, win: &TillWindow) {
        if !win.get_paying() {
            return; // a second Enter must not sell twice
        }
        let today = today();
        let (sale, symbol) = {
            let t = self.till.borrow();
            let cart = &t.carts[t.active];
            let sum = cart.totals(t.gct_rate, &t.levels, &today);
            let method = Self::method(win);
            let tender = match settle(method, sum.total, &win.get_pay_cash(), &win.get_pay_card(), &t.symbol) {
                Ok(x) => x,
                Err(e) => return win.set_pay_error(e.into()),
            };
            let lines = cart
                .lines
                .iter()
                .map(|l| {
                    let a = l.amounts(t.gct_rate, &t.levels, &today);
                    SaleLine {
                        product_id: l.item.id.max(0), // 0: a misc item
                        barcode: l.item.barcode.clone(),
                        name: l.item.line_name(),
                        qty: l.qty,
                        unit: Some(l.item.unit.clone()).filter(|u| !u.is_empty()),
                        unit_price: l.item.price_cents,
                        discount: a.discount,
                        gct: a.gct,
                        total: a.total,
                    }
                })
                .collect();
            let sale = NewSale {
                user_id: t.user_id,
                session_id: t.session,
                lines,
                subtotal: sum.subtotal,
                gct: sum.gct,
                discount: sum.discount,
                total: sum.total,
                method,
                tender,
                gct_rate: t.gct_rate,
            };
            (sale, t.symbol.clone())
        };
        let terminal = self.ctx.config.get("terminal_id").ok().flatten().unwrap_or_default();
        let saved = match self.ctx.sales.save_sale(&sale, &terminal) {
            Ok(s) => s,
            Err(e) => return win.set_pay_error(format!("The sale was NOT saved: {e}. Please try again.").into()),
        };
        // The sale is recorded from here on. Nothing below may ask the cashier to try again.
        let mut problems = Vec::new();
        if self.ctx.users.add_shift_sales(sale.session_id, sale.total).is_err() {
            problems.push("the session's running total was not updated");
        }
        if self.ctx.config.get_bool("stock_tracking", false).unwrap_or(false) {
            let sold: Vec<(i64, f64)> = sale.lines.iter().filter(|l| l.product_id > 0).map(|l| (l.product_id, l.qty)).collect();
            if self.ctx.products.take_sold(&sold).is_err() {
                problems.push("stock levels were not updated");
            }
        }
        let dollars = |c: i64| c as f64 / 100.0;
        let receipt = Receipt {
            gct_rate: Some(sale.gct_rate),
            receipt_number: saved.number.clone(),
            created_at: saved.created_at.clone(),
            payment_method: sale.method.key().into(),
            cashier_name: Some(self.till.borrow().cashier.clone()),
            items: sale
                .lines
                .iter()
                .map(|l| SaleItem {
                    product_name: l.name.clone(),
                    quantity: l.qty,
                    unit_price: dollars(l.unit_price),
                    gct_amount: dollars(l.gct),
                    line_total: dollars(l.total),
                    discount_amount: dollars(l.discount),
                    unit: l.unit.clone(),
                })
                .collect(),
            subtotal: dollars(sale.subtotal),
            gct_amount: dollars(sale.gct),
            discount_amount: dollars(sale.discount),
            total: dollars(sale.total),
            cash_tendered: dollars(sale.tender.cash.unwrap_or(0)),
            change_given: dollars(sale.tender.change),
            card_amount: dollars(sale.tender.card.unwrap_or(0)),
            status: "completed".into(),
        };
        if self.print(&receipt, win.get_pay_print(), true).is_err() {
            problems.push("the receipt could not be prepared");
        }
        {
            let mut t = self.till.borrow_mut();
            let active = t.active;
            t.carts[active] = Cart::default();
            t.last_receipt = Some(receipt);
        }
        win.set_paying(false);
        win.set_can_reprint(true);
        win.set_last_change(format_money(sale.tender.change, &symbol).into());
        if !problems.is_empty() {
            win.set_notice(
                format!("Receipt {} WAS saved: do NOT charge again. But {}. Please tell a supervisor.", saved.number, problems.join(" and "))
                    .into(),
            );
        }
        self.show(win);
    }

    /// Queues the paper. `sale`: a new sale also saves a text copy, opens the drawer for cash
    /// and prints the pickup ticket; a reprint only prints the receipt.
    fn print(&self, r: &Receipt, paper: bool, sale: bool) -> Result<(), String> {
        let cfg = &*self.ctx.config;
        let s = PrintSettings::load(cfg).map_err(|e| e.to_string())?;
        let b = cfg.business_details().map_err(|e| e.to_string())?;
        let biz = Biz {
            name: b.name,
            subtitle: b.subtitle,
            address: b.address,
            phone: b.phone,
            tax_id: b.tax_id,
            receipt_footer: Some(b.receipt_footer).filter(|f| !f.is_empty()),
        };
        let currency = self.till.borrow().symbol.clone();
        let prepared = finish(&format_sale_lines(r, &biz, &currency, s.layout.width() as usize, &s.layout), &s);
        let cash = sale && r.payment_method != "card";
        let drawer = s.drawer_if_enabled(cash && s.drawer_on_cash_sale);
        if paper {
            let mut job = receipt_job(&prepared, &s, drawer, None);
            job.logo = Logo::load(cfg).print_bytes();
            self.printer.submit(job);
        } else if drawer.is_some() {
            self.printer.submit(drawer_only_job(&s));
        }
        if !sale {
            return Ok(());
        }
        if let Some(dir) = &self.ctx.receipts {
            let file = format!("receipt_{}_{}.txt", pos_print::safe_num(&r.receipt_number), chrono::Local::now().format("%Y%m%d_%H%M%S"));
            let who = pos_print::safe_folder_name(r.cashier_name.as_deref().unwrap_or(""));
            if let Err(e) = pos_print::save_text_copy(dir, &[&who, "transactions"], &file, &prepared.text) {
                eprintln!("Could not save the receipt copy: {e}");
            }
        }
        let pickup = load_pickup_settings(cfg).map_err(|e| e.to_string())?;
        let ticket = PickupReceipt {
            receipt_number: r.receipt_number.clone(),
            created_at: r.created_at.clone(),
            cashier_name: r.cashier_name.clone(),
            items: r.items.iter().map(|i| PickupItem { product_name: i.product_name.clone(), quantity: i.quantity, unit: i.unit.clone(), note: None }).collect(),
        };
        if let Some((_, job)) = pickup_job(&ticket, &pickup, &s, false) {
            self.printer.submit(job);
        }
        Ok(())
    }

    // ── the box on top ──

    fn ask(&self, win: &TillWindow, what: Ask, kind: &str, title: &str, note: &str, value: &str) {
        self.till.borrow_mut().ask = Some(what);
        win.set_ask_title(title.into());
        win.set_ask_note(note.into());
        win.set_ask_value(value.into());
        win.set_ask_user("".into());
        win.set_ask_error("".into());
        win.set_ask_amount("".into());
        win.set_ask_ok_text("OK".into());
        win.set_ask_cancel_text("Cancel".into());
        win.set_ask(kind.into());
    }

    #[allow(clippy::too_many_arguments)]
    fn weigh(&self, win: &TillWindow, what: Ask, name: &str, unit: &str, price: i64, typed: &str, confirm: &str) {
        let per = format!("{} per {unit}", format_money(price, &self.till.borrow().symbol));
        self.ask(win, what, "weigh", name, &per, typed);
        win.set_ask_unit(unit.into());
        win.set_ask_ok_text(confirm.into());
        win.set_ask_cancel_text("Cancel (Esc)".into());
        self.weigh_preview(win);
    }

    /// The product the weigh box is for: its unit and price.
    fn weighing(&self) -> Option<(String, i64, bool)> {
        let t = self.till.borrow();
        let item = match t.ask.as_ref()? {
            Ask::Weigh(item) => item,
            Ask::Qty(i) => &t.carts[t.active].lines.get(*i)?.item,
            _ => return None,
        };
        Some((item.unit.clone(), item.price_cents, item.gct)).filter(|w| !w.0.is_empty())
    }

    /// The typed weight in the product's own unit, if it is usable.
    fn weight(win: &TillWindow, unit: &str) -> Option<f64> {
        // the upper limit also stops a scanned barcode being taken as a weight
        let typed = parse_decimal_qty(&win.get_ask_value()).filter(|q| *q > 0.0 && *q <= 999.999)?;
        Some(pos_core::convert_weight(typed, &win.get_ask_unit(), unit)).filter(|w| *w > 0.0)
    }

    fn weigh_preview(&self, win: &TillWindow) {
        let Some((unit, price, gct)) = self.weighing() else { return };
        let text = match Self::weight(win, &unit) {
            Some(w) => {
                let converted = if win.get_ask_unit() == unit.as_str() { String::new() } else { format!("{} {unit}  \u{b7}  ", fmt_qty(w)) };
                let total = format_money((price as f64 * w).round() as i64, &self.till.borrow().symbol);
                format!("{converted}Total: {total}{}", if gct { "  + GCT" } else { "" })
            }
            None => "Total: \u{2014}".into(),
        };
        win.set_ask_total(text.into());
        win.set_ask_error("".into());
    }

    fn close_ask(&self, win: &TillWindow) {
        self.till.borrow_mut().ask = None;
        win.set_ask_value("".into()); // never leave a password behind
        win.set_ask("".into());
    }

    /// The same sign-in check as the login screen, for a supervisor or manager.
    fn approves(&self, user: &str, password: &str) -> bool {
        let user = pos_core::AuthService::new(self.ctx.users.clone()).and_then(|a| a.login(user, password));
        matches!(user, Ok(User { role: Role::Supervisor | Role::Manager, .. }))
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
        let weighed = if win.get_ask() == "weigh" {
            self.till.borrow_mut().ask = Some(ask);
            let unit = self.weighing().map(|w| w.0).unwrap_or_default();
            let weight = Self::weight(win, &unit);
            let Some(ask) = self.till.borrow_mut().ask.take() else { return false };
            (ask, weight)
        } else {
            (ask, None)
        };
        let (ask, weighed) = weighed;
        match ask {
            Ask::Weigh(_) | Ask::Qty(_) => {
                let typed = if win.get_ask() == "weigh" { weighed } else { parse_decimal_qty(&win.get_ask_value()).map(pos_core::clean_qty) };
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
                if self.approves(&win.get_ask_user(), &win.get_ask_value()) {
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
            Ask::Logout | Ask::Done => return true,
            Ask::Float(session) => match self.ctx.users.confirm_float(session) {
                Ok(()) => self.close_ask(win),
                Err(e) => {
                    self.till.borrow_mut().ask = Some(ask);
                    win.set_ask_error(e.to_string().into());
                }
            },
            Ask::FloatChange(session) => {
                self.till.borrow_mut().ask = Some(ask);
                match parse_cash(&win.get_ask_amount()) {
                    Err(e) => win.set_ask_error(e.into()),
                    Ok(amount) => {
                        if let Some(by) = self.approver(win) {
                            match self.ctx.users.set_float(session, amount, by.id) {
                                Ok(()) => self.close_ask(win),
                                Err(e) => win.set_ask_error(e.to_string().into()),
                            }
                        }
                    }
                }
            }
            Ask::OpenDrawer => {
                self.till.borrow_mut().ask = Some(ask);
                if let Some(by) = self.approver(win) {
                    self.open_drawer(win, &by);
                }
            }
            Ask::Supervisor => {
                self.till.borrow_mut().ask = Some(ask);
                if let Some(by) = self.approver(win) {
                    self.till.borrow_mut().boss = Some(by);
                    self.show_menu(win, None);
                }
            }
            Ask::Menu => self.menu_close(win),
            Ask::Cash(kind) => {
                self.till.borrow_mut().ask = Some(ask);
                if let Err(e) = self.save_cash(win, kind) {
                    win.set_ask_error(e.into());
                }
            }
            Ask::ConfirmEnd => {
                self.till.borrow_mut().ask = Some(ask);
                let by = self.till.borrow_mut().boss.take();
                self.idle.stop();
                match by {
                    Some(by) => {
                        if let Err(e) = self.end_shift(win, &by) {
                            win.set_ask_error(e.into());
                        }
                    }
                    None => self.close_ask(win),
                }
            }
            Ask::CashierCount(session) => {
                self.till.borrow_mut().ask = Some(ask);
                let user = self.till.borrow().user_id;
                let saved = parse_cash(&win.get_ask_amount()).and_then(|c| self.ctx.users.set_cashier_count(session, c, user).map(|()| c).map_err(|e| e.to_string()));
                match saved {
                    Ok(counted) => {
                        self.ask(win, Ask::ConfirmCount(session), "count-confirm", "Confirm the count", "Count saved. A supervisor or manager signs in, and corrects the amount if it is wrong.", "");
                        win.set_ask_amount(format!("{:.2}", counted as f64 / 100.0).into());
                        win.set_ask_cancel_text("Confirm later".into());
                    }
                    Err(e) => win.set_ask_error(e.into()),
                }
            }
            Ask::ConfirmCount(session) => {
                self.till.borrow_mut().ask = Some(ask);
                match parse_cash(&win.get_ask_amount()) {
                    Err(e) => win.set_ask_error(e.into()),
                    Ok(counted) => {
                        if let Some(by) = self.approver(win) {
                            if let Err(e) = self.record_count(win, session, counted, by.id) {
                                win.set_ask_error(e.into());
                            }
                        }
                    }
                }
            }
            Ask::Count(session, by) => {
                self.till.borrow_mut().ask = Some(ask);
                if let Err(e) = parse_cash(&win.get_ask_amount()).and_then(|c| self.record_count(win, session, c, by)) {
                    win.set_ask_error(e.into());
                }
            }
        }
        false
    }

    /// Cancel, Escape, or the box's second button. Returns true when the till should log out.
    fn cancel(&self, win: &TillWindow) -> bool {
        // the shift is already closed by the time these show: leaving them logs out
        // a box opened from the Supervisor menu goes back to it
        if matches!(self.till.borrow().ask, Some(Ask::Cash(_) | Ask::ConfirmEnd)) {
            self.show_menu(win, None);
            return false;
        }
        if matches!(self.till.borrow().ask, Some(Ask::Menu)) {
            self.menu_close(win);
            return false;
        }
        let over = matches!(self.till.borrow().ask, Some(Ask::CashierCount(_) | Ask::ConfirmCount(_) | Ask::Count(..) | Ask::Done));
        self.close_ask(win);
        over
    }

    /// "Call supervisor" on the float box.
    fn change_float(&self, win: &TillWindow) {
        let Some(Ask::Float(session)) = self.till.borrow().ask else { return };
        self.ask(win, Ask::FloatChange(session), "float-change", "Change the float", "A supervisor or manager signs in and enters what is really in the drawer.", "");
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
    win.set_gct_label(format!("GCT ({:.2}%)", cfg.get_float("gct_rate", 0.165).unwrap_or(0.165) * 100.0).into());
    win.set_symbol(symbol.as_str().into());
    win.set_cashier(user.full_name.as_str().into());
    win.set_qty_edit(flag("allow_cart_qty_edit"));
    let quick_cash = pos_core::CheckoutAppearance::load(&**cfg).map(|c| c.quick_amounts).unwrap_or_default();
    let quick_cash: Vec<f64> = quick_cash.into_iter().take(4).collect();
    let labels: Vec<SharedString> = quick_cash.iter().map(|a| format_money(pos_core::to_cents(*a), &symbol).into()).collect();
    win.set_quick_amounts(ModelRc::new(VecModel::from(labels)));
    let prefs = CashierPrefs::load(&**cfg, user.id).unwrap_or_default();
    let till = Till {
        user_id: user.id,
        cashier: user.full_name.clone(),
        session: 0,
        quick_cash,
        last_receipt: None,
        price_found: Vec::new(),
        checked: None,
        carts: Default::default(),
        active: 0,
        mode: prefs.starting_mode(),
        prefs,
        role: user.role,
        results: Vec::new(),
        selected: None,
        quick,
        ask: None,
        boss: None,
        gct_rate: cfg.get_float("gct_rate", 0.165).unwrap_or(0.165),
        levels: ctx.products.discount_levels().unwrap_or_default(),
        symbol,
        remove_auth: flag("require_remove_auth"),
        low_stock: flag("low_stock_warning").then(|| cfg.get_int("low_stock_threshold", 5).unwrap_or(5) as f64),
    };
    // the print worker; a failure shows on the till
    let weak = win.as_weak();
    let on_event = Arc::new(move |event: PrintEvent| {
        let message = match event {
            PrintEvent::Failed { message } => format!("Printer problem: {message}"),
            PrintEvent::DrawerFailed { message } => format!("The receipt printed, but the cash drawer did not open: {message}"),
        };
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.set_notice(message.into());
            }
        });
    });
    let printer = Rc::new(PrintService::start(ctx.printers.clone(), on_event));
    let env = Env { win: win.as_weak(), ctx: ctx.clone(), till: Rc::new(RefCell::new(till)), printer, idle: Rc::default() };
    env.show(&win);
    // a shift starts at sign-in, as in Python (checkout checks again)
    if let Ok(session) = env.shift() {
        env.check_float(&win, session);
    }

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
    // a scanner's Enter does nothing while a box is open (it must not confirm the float)
    on!(on_search_enter, |e, w| {
        if e.till.borrow().ask.is_none() {
            e.enter(w);
        }
    });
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
            e.add_searched(w, item);
        }
    });
    on!(on_next_mode, |e, w| {
        let mode = e.till.borrow().mode.next();
        e.till.borrow_mut().mode = mode;
        let prefs = CashierPrefs { search_mode: mode, ..e.till.borrow().prefs };
        e.save_prefs(w, prefs);
        e.close_results(w);
        e.show(w);
    });
    on!(on_open_prefs, |e, w| {
        if e.till.borrow().ask.is_some() || w.get_paying() {
            return;
        }
        let cfg = &e.ctx.config;
        let (p, role) = {
            let t = e.till.borrow();
            (t.prefs, t.role)
        };
        let index = |m: SearchMode| match m {
            SearchMode::Hybrid => 0,
            SearchMode::Code => 1,
            SearchMode::Name => 2,
        };
        w.set_prefs_after(i32::from(p.switch_back));
        w.set_prefs_mode(index(p.return_mode));
        w.set_prefs_receipt(match p.print_receipt {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        });
        w.set_prefs_locked(receipt_locked(&**cfg, role).unwrap_or(false));
        w.set_prefs_shop_prints(cfg.get_bool("checkout_print_receipt_default", true).unwrap_or(true));
        w.set_prefs_open(true);
        w.invoke_focus_search();
    });
    on!(on_save_prefs, |e, w| {
        let mut p = e.till.borrow().prefs;
        p.switch_back = w.get_prefs_after() == 1;
        p.return_mode = [SearchMode::Hybrid, SearchMode::Code, SearchMode::Name][w.get_prefs_mode().clamp(0, 2) as usize];
        // a locked cashier's receipt choice is never changed
        if !w.get_prefs_locked() {
            p.print_receipt = [None, Some(true), Some(false)][w.get_prefs_receipt().clamp(0, 2) as usize];
        }
        e.save_prefs(w, p);
        if p.switch_back {
            e.till.borrow_mut().mode = p.return_mode;
        }
        w.set_prefs_open(false);
        e.show(w);
        w.invoke_focus_search();
    });
    on!(on_quick_key, |e, w, i| e.quick_key(w, i as usize));
    on!(on_edit_qty, |e, w, i| {
        let line = {
            let t = e.till.borrow();
            t.carts[t.active].lines.get(i as usize).map(|l| (l.item.name.clone(), fmt_qty(l.qty)))
        };
        if let Some((name, qty)) = line {
            let weighed = {
                let t = e.till.borrow();
                t.carts[t.active].lines.get(i as usize).filter(|l| !l.item.unit.is_empty()).map(|l| (l.item.unit.clone(), l.item.price_cents))
            };
            match weighed {
                Some((unit, price)) => e.weigh(w, Ask::Qty(i as usize), &name, &unit, price, &qty, "Update (Enter)"),
                None => e.ask(w, Ask::Qty(i as usize), "qty", &format!("Quantity of {name}"), "", &qty),
            }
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
    on!(on_pay_changed, |e, w| e.pay_preview(w));
    on!(on_pay_quick, |e, w, i| {
        let amount = e.till.borrow().quick_cash.get(i as usize).copied();
        if let Some(a) = amount {
            w.set_pay_cash(format!("{a:.2}").into());
            e.pay_preview(w);
        }
    });
    on!(on_pay_confirm, |e, w| e.pay_confirm(w));
    on!(on_pay_cancel, |_e, w| w.set_paying(false));
    on!(on_reprint, |e, w| {
        let receipt = e.till.borrow().last_receipt.clone();
        if let Some(r) = receipt {
            if let Err(err) = e.print(&r, true, false) {
                w.set_notice(format!("Could not reprint: {err}").into());
            }
        }
    });
    on!(on_open_drawer, |e, w| e.open_drawer_pressed(w));
    on!(on_supervisor, |e, w| e.supervisor_pressed(w));
    on!(on_menu_choose, |e, w, what| e.menu_choose(w, what));
    on!(on_menu_close, |e, w| e.menu_close(w));
    on!(on_ask_other, |e, w| e.change_float(w));
    on!(on_ask_value_changed, |e, w| e.weigh_preview(w));
    on!(on_open_misc, |e, w| e.open_misc(w));
    on!(on_misc_changed, |e, w| e.misc_preview(w));
    on!(on_misc_add, |e, w| e.misc_add(w));
    on!(on_open_price, |e, w| e.open_price(w));
    on!(on_price_edited, |e, w| e.price_edited(w));
    on!(on_price_move, |e, w, step| e.price_move(w, step));
    on!(on_price_pick, |e, w, i| e.price_pick(w, i));
    on!(on_price_add, |e, w| e.price_add(w));
    on!(on_open_remove, |e, w| e.open_remove(w));
    on!(on_remove_toggle, |e, w, i| e.remove_toggle(w, i));
    on!(on_remove_confirm, |e, w| e.remove_confirm(w));
    on!(on_close_tool, |e, w| e.close_tool(w));

    let logout = Rc::new(logout);
    {
        let (env, logout) = (env.clone(), logout.clone());
        win.on_ask_cancel(move || {
            env.with(|e, w| {
                if e.cancel(w) {
                    logout();
                }
            })
        });
    }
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
