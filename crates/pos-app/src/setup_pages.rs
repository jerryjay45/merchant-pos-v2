//! Setup (manager): Business, Tax & Currency, Checkout & Appearance, Cash Drawer and Permissions.
//! Each page reads what is stored when it opens and writes its settings together when you press
//! Save (all or none). What is typed lives in a Slint global per page; leaving edits unsaved is
//! caught at logout, like the Python tabs. The rules are in `pos_core::setup_settings`.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::CountBy;
use pos_core::{
    parse_quick_amounts, BusinessDetails, CashDrawer, CashierPermissions, CheckoutAppearance, ConfigRepository, TaxCurrency, THEMES,
};
use slint::{ComponentHandle, Weak};

use crate::{groups::ConfirmSlot, supervisor::Ctx, BusinessState, CheckoutState, DrawerState, PermState, SupervisorWindow, TaxState};

/// What each page showed when it opened or was last saved; None until the page has been opened.
fn count_by_at(index: i32) -> CountBy {
    CountBy::ALL.get(index.max(0) as usize).copied().unwrap_or_default()
}

#[derive(Default)]
struct Baselines {
    business: Option<BusinessDetails>,
    tax: Option<(f64, String, String)>,
    checkout: Option<(i32, String)>,
    drawer: Option<(i32, String)>,
    perms: Option<CashierPermissions>,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    slot: ConfirmSlot,
    base: Rc<RefCell<Baselines>>,
}

#[derive(Clone)]
pub struct Pages(Env, crate::users_page::Users, crate::printer_setup::PrinterSetup, crate::receipt_page::ReceiptPage, crate::pickup_page::PickupPage, crate::reports::Reports, crate::transactions::Transactions, crate::price_tags::PriceTags, crate::backup_page::BackupPage);

/// "7" and "7.0" are the same rate: compare numbers to two decimals.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

impl Pages {
    /// The Setup pages this module builds.
    pub const KEYS: [&'static str; 13] = ["backup", "pricetags", "transactions", "reports", "printersetup", "receipt", "pickup", "users", "business", "tax", "checkout", "cashdrawer", "permissions"];

    /// Opening a page shows what is stored now.
    pub fn load(&self, key: &str, win: &SupervisorWindow) {
        let e = &self.0;
        match key {
            "reports" => self.5.load(win),
            "transactions" => self.6.load(win),
            "pricetags" => self.7.load(win),
            "backup" => self.8.load(win),
            "printersetup" => self.2.load(win),
            "receipt" => self.3.load(win),
            "pickup" => self.4.load(win),
            "users" => self.1.load(win),
            "business" => e.load_business(win),
            "tax" => e.load_tax(win),
            "checkout" => e.load_checkout(win),
            "cashdrawer" => e.load_drawer(win),
            "permissions" => e.load_perms(win),
            _ => {}
        }
    }

    /// The names (as the logout warning lists them) of pages with edits that were never saved.
    pub fn unsaved(&self) -> Vec<&'static str> {
        let Some(win) = self.0.weak.upgrade() else { return Vec::new() };
        let e = &self.0;
        let b = e.base.borrow();
        let mut out = Vec::new();
        if self.2.is_dirty() {
            out.push("Printer Setup");
        }
        if self.8.is_dirty() {
            out.push("Backup");
        }
        if self.4.is_dirty() {
            out.push("Pickup (advanced)");
        }
        if self.3.is_dirty() {
            out.push("Receipt (advanced)");
        }
        if b.business.as_ref().is_some_and(|saved| e.business_now(&win) != *saved) {
            out.push("Business Info");
        }
        if b.tax.as_ref().is_some_and(|saved| e.tax_now(&win).as_ref() != Some(saved)) {
            out.push("Tax & Currency");
        }
        if b.checkout.as_ref().is_some_and(|saved| e.checkout_now(&win) != *saved) {
            out.push("Checkout & Appearance");
        }
        if b.drawer.as_ref().is_some_and(|saved| e.drawer_now(&win).as_ref() != Some(saved)) {
            out.push("Cash Drawer");
        }
        if b.perms.as_ref().is_some_and(|saved| e.perms_now(&win) != *saved) {
            out.push("Permissions");
        }
        out
    }
}

macro_rules! status {
    ($win:expr, $state:ident, $ok:expr, $text:expr) => {{
        $win.global::<$state>().set_status_ok($ok);
        $win.global::<$state>().set_status(($text).into());
    }};
}

impl Env {
    // ── Business ──
    fn business_now(&self, win: &SupervisorWindow) -> BusinessDetails {
        let s = win.global::<BusinessState>();
        BusinessDetails {
            name: s.get_name().to_string(),
            subtitle: s.get_subtitle().to_string(),
            address: s.get_address().to_string(),
            phone: s.get_phone().to_string(),
            email: s.get_email().to_string(),
            tax_id: s.get_tax_id().to_string(),
            receipt_footer: s.get_footer().to_string(),
        }
    }

    fn show_business(&self, win: &SupervisorWindow, d: &BusinessDetails) {
        let s = win.global::<BusinessState>();
        s.set_name(d.name.as_str().into());
        s.set_subtitle(d.subtitle.as_str().into());
        s.set_address(d.address.as_str().into());
        s.set_phone(d.phone.as_str().into());
        s.set_email(d.email.as_str().into());
        s.set_tax_id(d.tax_id.as_str().into());
        s.set_footer(d.receipt_footer.as_str().into());
    }

    fn load_business(&self, win: &SupervisorWindow) {
        match self.ctx.config.business_details() {
            Ok(d) => {
                self.show_business(win, &d);
                self.base.borrow_mut().business = Some(self.business_now(win));
                status!(win, BusinessState, true, "");
            }
            Err(e) => status!(win, BusinessState, false, format!("Could not read the business info: {e}")),
        }
    }

    fn save_business(&self, win: &SupervisorWindow) {
        let typed = self.business_now(win);
        if let Err(msg) = typed.check() {
            return status!(win, BusinessState, false, msg);
        }
        match self.ctx.config.save_business_details(&typed.normalized()) {
            Ok(()) => {
                self.load_business(win); // show it back as it is stored and will print
                status!(win, BusinessState, true, "✓  Business info saved.");
            }
            Err(e) => status!(win, BusinessState, false, format!("Could not save the business info: {e}")),
        }
    }

    // ── Tax & Currency ──
    /// None while the GCT box does not hold a number (which counts as an edit).
    fn tax_now(&self, win: &SupervisorWindow) -> Option<(f64, String, String)> {
        let s = win.global::<TaxState>();
        let pct = s.get_gct().trim().trim_end_matches('%').trim().replace(',', ".").parse::<f64>().ok()?;
        Some((round2(pct), s.get_currency().trim().to_string(), s.get_terminal().trim().to_uppercase()))
    }

    fn load_tax(&self, win: &SupervisorWindow) {
        match TaxCurrency::load(&*self.ctx.config) {
            Ok(t) => {
                let s = win.global::<TaxState>();
                s.set_gct(format!("{:.2}", t.gct_pct).into());
                s.set_currency(t.currency.as_str().into());
                s.set_terminal(t.terminal_id.as_str().into());
                self.base.borrow_mut().tax = self.tax_now(win);
                status!(win, TaxState, true, "");
            }
            Err(e) => status!(win, TaxState, false, format!("Could not read the tax settings: {e}")),
        }
    }

    fn save_tax(&self, win: &SupervisorWindow) {
        let s = win.global::<TaxState>();
        let t = match TaxCurrency::parse(&s.get_gct(), &s.get_currency(), &s.get_terminal()) {
            Ok(t) => t,
            Err(msg) => return status!(win, TaxState, false, msg),
        };
        let stored = self.ctx.config.get("terminal_id").ok().flatten().unwrap_or_else(|| "01".into());
        if !t.terminal_changed(&stored) {
            return self.do_save_tax(win, &t);
        }
        // receipts get a new prefix from the next sale on: ask first (the answer defaults to No)
        let env = self.clone();
        let question = t.terminal_change_question();
        crate::groups::ask(win, &self.slot, "Change Terminal ID", &question, "Change it", Box::new(move |win| env.do_save_tax(win, &t)));
    }

    fn do_save_tax(&self, win: &SupervisorWindow, t: &TaxCurrency) {
        match self.ctx.config.set_many(&t.pairs()) {
            Ok(()) => {
                self.load_tax(win);
                status!(win, TaxState, true, "✓  Tax & currency saved.");
            }
            Err(e) => status!(win, TaxState, false, format!("Could not save the tax settings: {e}")),
        }
    }

    // ── Checkout & Appearance ──
    fn checkout_now(&self, win: &SupervisorWindow) -> (i32, String) {
        let s = win.global::<CheckoutState>();
        (s.get_theme_index(), s.get_quick().trim().to_string())
    }

    fn load_checkout(&self, win: &SupervisorWindow) {
        match CheckoutAppearance::load(&*self.ctx.config) {
            Ok(c) => {
                let s = win.global::<CheckoutState>();
                s.set_theme_index(THEMES.iter().position(|(k, _)| *k == c.theme).unwrap_or(0) as i32);
                s.set_quick(c.amounts_text().into());
                self.base.borrow_mut().checkout = Some(self.checkout_now(win));
                status!(win, CheckoutState, true, "");
            }
            Err(e) => status!(win, CheckoutState, false, format!("Could not read the checkout settings: {e}")),
        }
    }

    fn save_checkout(&self, win: &SupervisorWindow) {
        let s = win.global::<CheckoutState>();
        let quick = match parse_quick_amounts(&s.get_quick()) {
            Ok(q) => q,
            Err(msg) => return status!(win, CheckoutState, false, msg),
        };
        let theme = THEMES.get(s.get_theme_index().max(0) as usize).map_or("amber", |(k, _)| *k);
        let c = CheckoutAppearance { theme: theme.to_string(), quick_amounts: quick };
        match self.ctx.config.set_many(&c.pairs()) {
            Ok(()) => {
                s.set_quick(c.amounts_text().into());
                self.base.borrow_mut().checkout = Some(self.checkout_now(win));
                status!(win, CheckoutState, true, "✓  Checkout & appearance saved.");
            }
            Err(e) => status!(win, CheckoutState, false, format!("Could not save the checkout settings: {e}")),
        }
    }

    // ── Cash Drawer ──
    fn drawer_now(&self, win: &SupervisorWindow) -> Option<(i32, String)> {
        let s = win.global::<DrawerState>();
        Some((s.get_count_by(), s.get_float().trim().to_string()))
    }

    fn load_drawer(&self, win: &SupervisorWindow) {
        match CashDrawer::load(&*self.ctx.config) {
            Ok(d) => {
                let s = win.global::<DrawerState>();
                s.set_count_by(CountBy::ALL.iter().position(|c| *c == d.count_by).unwrap_or(0) as i32);
                s.set_float(format!("{:.2}", d.float).into());
                self.base.borrow_mut().drawer = self.drawer_now(win);
                status!(win, DrawerState, true, "");
            }
            Err(e) => status!(win, DrawerState, false, format!("Could not read the cash drawer settings: {e}")),
        }
    }

    fn save_drawer(&self, win: &SupervisorWindow) {
        let s = win.global::<DrawerState>();
        let float = match CashDrawer::parse_float(&s.get_float()) {
            Ok(f) => f,
            Err(msg) => return status!(win, DrawerState, false, msg),
        };
        let d = CashDrawer { count_by: count_by_at(s.get_count_by()), float };
        match self.ctx.config.set_many(&d.pairs()) {
            Ok(()) => {
                s.set_float(format!("{float:.2}").into());
                self.base.borrow_mut().drawer = self.drawer_now(win);
                status!(win, DrawerState, true, "✓  Cash drawer settings saved. The standard float applies to new sessions; the count setting applies now.");
            }
            Err(e) => status!(win, DrawerState, false, format!("Could not save the cash drawer settings: {e}")),
        }
    }

    // ── Permissions ──
    fn perms_now(&self, win: &SupervisorWindow) -> CashierPermissions {
        let s = win.global::<PermState>();
        CashierPermissions { require_remove_auth: s.get_remove_auth(), session_gate: s.get_session_gate(), allow_cart_qty_edit: s.get_cart_qty_edit(), supervisor_office_refunds: s.get_office_refunds(),
            print_receipt_default: s.get_print_default(),
            cashier_can_skip_receipt: s.get_cashier_skip(),
        }
    }

    fn load_perms(&self, win: &SupervisorWindow) {
        match CashierPermissions::load(&*self.ctx.config) {
            Ok(p) => {
                let s = win.global::<PermState>();
                s.set_remove_auth(p.require_remove_auth);
                s.set_session_gate(p.session_gate);
                s.set_office_refunds(p.supervisor_office_refunds);
                s.set_print_default(p.print_receipt_default);
                s.set_cashier_skip(p.cashier_can_skip_receipt);
                s.set_cart_qty_edit(p.allow_cart_qty_edit);
                self.base.borrow_mut().perms = Some(p);
                status!(win, PermState, true, "");
            }
            Err(e) => status!(win, PermState, false, format!("Could not read the permissions: {e}")),
        }
    }

    fn save_perms(&self, win: &SupervisorWindow) {
        let p = self.perms_now(win);
        match self.ctx.config.set_many(&p.pairs()) {
            Ok(()) => {
                self.base.borrow_mut().perms = Some(p);
                status!(win, PermState, true, "✓  Permissions saved.");
            }
            Err(e) => status!(win, PermState, false, format!("Could not save the permissions: {e}")),
        }
    }
}

/// Connects the five pages to storage.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, slot: ConfirmSlot, me: i64, printing: Rc<crate::printing::Printing>) -> Pages {
    let users = crate::users_page::wire(win, ctx.clone(), slot.clone(), me);
    let printer = crate::printer_setup::wire(win, ctx.clone(), printing.clone());
    let receipt = crate::receipt_page::wire(win, ctx.clone(), printing.clone());
    let pickup = crate::pickup_page::wire(win, ctx.clone(), printing.clone());
    let reports = crate::reports::wire(win, ctx.clone(), printing.clone(), me);
    let transactions = crate::transactions::wire(win, ctx.clone(), printing, me);
    let pricetags = crate::price_tags::wire(win, ctx.clone());
    let backup = crate::backup_page::wire(win, ctx.clone(), me);
    let env = Env { weak: win.as_weak(), ctx, slot, base: Rc::new(RefCell::new(Baselines::default())) };

    macro_rules! hook {
        ($state:ident, $save:ident) => {{
            let e = env.clone();
            win.global::<$state>().on_save(move || {
                if let Some(w) = e.weak.upgrade() {
                    e.$save(&w);
                }
            });
            // an edit clears yesterday's "saved" message so it never describes the new, unsaved state
            let weak = win.as_weak();
            win.global::<$state>().on_edited(move || {
                if let Some(w) = weak.upgrade() {
                    if w.global::<$state>().get_status_ok() {
                        w.global::<$state>().set_status("".into());
                    }
                }
            });
        }};
    }
    hook!(BusinessState, save_business);
    hook!(TaxState, save_tax);
    hook!(CheckoutState, save_checkout);
    hook!(DrawerState, save_drawer);
    hook!(PermState, save_perms);
    Pages(env, users, printer, receipt, pickup, reports, transactions, pricetags, backup)
}
