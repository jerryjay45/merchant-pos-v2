//! Sales > Transactions: find any receipt, see its lines, print it again.

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use chrono::{Datelike, Local, NaiveDate};

use pos_core::{
    fmt_qty, format_money,
    print_settings::PrintSettings,
    receipt_format::{format_sale_lines, Biz, Receipt},
    user_admin::UserAdminRepository,
    ConfigRepository,
};
use pos_print::{
    logo::Logo,
    manager::{finish, receipt_job},
};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{date_filter::{DateFilter, MONTHS}, printing::Printing, refunds::Refunds, CalDay, RefundState, supervisor::Ctx, SupervisorWindow, TransactionsState, TxLine, TxRow};

/// How long typing has to pause before the list follows it.
const TYPING_PAUSE: Duration = Duration::from_millis(300);
const PER_PAGE: i64 = 50;
const STATUSES: [&str; 4] = ["", "completed", "voided", "refunded"];

#[derive(Default)]
struct State {
    /// What the list was last searched for (the box may hold something newer).
    search: String,
    status: usize,
    page: i64,
    ids: Vec<i64>,
    dates: DateFilter,
    /// The receipt shown on the right.
    shown: Option<i64>,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    state: Rc<RefCell<State>>,
    printing: Rc<Printing>,
    refunds: Refunds,
    typing: Rc<slint::Timer>,
}

#[derive(Clone)]
pub struct Transactions(Env);

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

impl Env {
    fn symbol(&self) -> String {
        self.ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into())
    }

    fn money(&self, amount: f64) -> String {
        format_money(pos_core::to_cents(amount), &self.symbol())
    }

    /// Searches for what is in the box now, from the first page.
    fn search(&self, win: &SupervisorWindow) {
        self.typing.stop();
        let search = win.global::<TransactionsState>().get_search().to_string();
        {
            let mut st = self.state.borrow_mut();
            st.search = search;
            st.page = 0;
        }
        win.global::<TransactionsState>().set_message("".into());
        self.list(win);
    }

    /// The button's words and the calendar as it now stands.
    fn show_dates(&self, win: &SupervisorWindow) {
        let s = win.global::<TransactionsState>();
        let st = self.state.borrow();
        let month = st.dates.month();
        s.set_date_label(st.dates.label(Local::now().date_naive()).into());
        s.set_month_title(format!("{} {}", MONTHS[month.month0() as usize], month.year()).into());
        let sales = self.ctx.sales.days_with_sales(&month.format("%Y-%m").to_string()).unwrap_or_default();
        let range = st.dates.range();
        let days: Vec<CalDay> = st
            .dates
            .grid()
            .into_iter()
            .map(|d: NaiveDate| {
                let inside = d.month() == month.month();
                CalDay {
                    day: d.day() as i32,
                    inside,
                    chosen: range.is_some_and(|(a, z)| a <= d && d <= z),
                    end: range.is_some_and(|(a, z)| d == a || d == z),
                    sales: inside && sales.contains(&d.day()),
                }
            })
            .collect();
        s.set_days(ModelRc::new(VecModel::from(days)));
    }

    /// The dates changed: back to the first page of what they leave.
    fn dates_changed(&self, win: &SupervisorWindow) {
        self.state.borrow_mut().page = 0;
        win.global::<TransactionsState>().set_message("".into());
        self.show_dates(win);
        self.list(win);
    }

    fn list(&self, win: &SupervisorWindow) {
        let s = win.global::<TransactionsState>();
        let (search, status, page, (from, to)) = {
            let st = self.state.borrow();
            (st.search.clone(), st.status, st.page, st.dates.bounds())
        };
        // users live in another database: match the names here
        let users = self.ctx.users.list_users().unwrap_or_default();
        let wanted = search.trim().to_lowercase();
        let cashiers: Vec<i64> =
            users.iter().filter(|u| !wanted.is_empty() && u.full_name.to_lowercase().contains(&wanted)).map(|u| u.id).collect();
        let (count, rows) = match self.ctx.sales.receipt_page(&search, &cashiers, STATUSES[status], (&from, &to), page * PER_PAGE, PER_PAGE) {
            Ok(r) => r,
            Err(e) => return s.set_message(format!("Could not read the receipts: {e}").into()),
        };
        self.state.borrow_mut().ids = rows.iter().map(|r| r.id).collect();
        let shown = self.state.borrow().shown;
        s.set_selected(rows.iter().position(|r| Some(r.id) == shown).map_or(-1, |i| i as i32));
        let list: Vec<TxRow> = rows
            .iter()
            .map(|r| TxRow {
                number: r.number.as_str().into(),
                cashier: users.iter().find(|u| Some(u.id) == r.user_id).map(|u| u.full_name.as_str()).unwrap_or("—").into(),
                date: r.created_at.get(0..10).unwrap_or("").into(),
                time: r.created_at.get(11..19).unwrap_or("").into(),
                total: self.money(r.total).into(),
                // a part-refunded sale is still "completed" in the database: say so
                status: if r.status == "completed" && self.ctx.sales.was_refunded(r.id).unwrap_or(false) {
                    "Part refunded".into()
                } else {
                    capitalised(&r.status).into()
                },
            })
            .collect();
        s.set_rows(ModelRc::new(VecModel::from(list)));
        let pages = ((count + PER_PAGE - 1) / PER_PAGE).max(1);
        s.set_page_label(format!("Page {} of {pages}  ({count} transactions)", page + 1).into());
        s.set_has_prev(page > 0);
        s.set_has_next(page + 1 < pages);
    }

    /// The receipt with its cashier's name, as it goes on paper.
    fn read(&self, id: i64) -> Result<Receipt, String> {
        let (mut receipt, user) = self.ctx.sales.receipt(id).map_err(|e| e.to_string())?.ok_or("That receipt is no longer there.")?;
        receipt.cashier_name = Some(self.ctx.users.full_name(user)).filter(|n| !n.is_empty());
        Ok(receipt)
    }

    fn detail(&self, win: &SupervisorWindow) {
        let s = win.global::<TransactionsState>();
        let shown = self.state.borrow().shown;
        let receipt = shown.and_then(|id| self.read(id).map_err(|e| s.set_message(e.into())).ok());
        let Some(r) = receipt else {
            s.set_title("".into());
            s.set_meta("".into());
            s.set_totals("".into());
            s.set_lines(ModelRc::default());
            s.set_history(ModelRc::default());
            s.set_refunded("".into());
            s.set_can_void(false);
            s.set_can_refund(false);
            s.set_void_note("".into());
            return;
        };
        let id = shown.unwrap_or(0);
        // same order as the receipt's lines
        let left = self.ctx.sales.refundable(id).unwrap_or_default();
        let lines: Vec<TxLine> = r
            .items
            .iter()
            .enumerate()
            .map(|(n, i)| {
                let back = left.get(n).map_or(0.0, |l| pos_core::clean_qty(l.sold - l.left));
                let voided = r.status == "voided";
                let unit = i.unit.clone().unwrap_or_default();
                TxLine {
                    name: i.product_name.as_str().into(),
                    qty: format!("{}{}{unit}", fmt_qty(i.quantity), if unit.is_empty() { "" } else { " " }).into(),
                    price: self.money(i.unit_price).into(),
                    total: self.money(i.line_total).into(),
                    returned: if back <= 0.0 || voided { "".into() } else { format!("{} refunded", fmt_qty(back)).into() },
                }
            })
            .collect();
        s.set_lines(ModelRc::new(VecModel::from(lines)));
        let past = self.ctx.sales.refund_history(id).unwrap_or_default();
        let history: Vec<slint::SharedString> = past
            .iter()
            .map(|p| {
                let what = if p.kind == "void" { "Voided" } else if p.kind == "exchange" { "Exchanged" } else { "Refunded" };
                let by = self.ctx.users.full_name(Some(p.by));
                format!("{what} {}  \u{b7}  {}  \u{b7}  {by}  \u{b7}  {}", self.money(p.amount), p.at.get(0..16).unwrap_or(&p.at), p.reason).into()
            })
            .collect();
        s.set_history(ModelRc::new(VecModel::from(history)));
        let given_back: f64 = past.iter().filter(|p| p.kind == "partial" || p.kind == "full").map(|p| p.amount).sum();
        s.set_refunded(if given_back > 0.0 { format!("Refunded: {}  |  Kept: {}", self.money(given_back), self.money(r.total - given_back)).into() } else { "".into() });
        let (can_void, can_refund, why) = self.refunds.allowed(id, &r.status);
        s.set_can_void(can_void);
        s.set_can_refund(can_refund);
        s.set_void_note(why.into());
        s.set_title(format!("Receipt {}", r.receipt_number).into());
        s.set_meta(
            format!(
                "Cashier: {}\nDate: {}\nStatus: {}  ·  Paid by {}",
                r.cashier_name.as_deref().unwrap_or("—"),
                r.created_at.get(0..16).unwrap_or(&r.created_at),
                capitalised(&r.status),
                r.payment_method
            )
            .into(),
        );
        let discount = if r.discount_amount > 0.0 { format!("  |  Discount: -{}", self.money(r.discount_amount)) } else { String::new() };
        s.set_totals(
            format!("Subtotal: {}  |  GCT: {}{discount}  |  Total: {}", self.money(r.subtotal), self.money(r.gct_amount), self.money(r.total)).into(),
        );
    }

    /// Prints the receipt again: no drawer, no pickup ticket; a text copy is kept.
    fn reprint(&self, id: i64) -> Result<String, String> {
        let text = |e: pos_core::StorageError| e.to_string();
        let cfg = &*self.ctx.config;
        let r = self.read(id)?;
        let settings = PrintSettings::load(cfg).map_err(text)?;
        let b = cfg.business_details().map_err(text)?;
        let biz = Biz {
            name: b.name,
            subtitle: b.subtitle,
            address: b.address,
            phone: b.phone,
            tax_id: b.tax_id,
            receipt_footer: Some(b.receipt_footer).filter(|f| !f.is_empty()),
        };
        let lines = format_sale_lines(&r, &biz, &self.symbol(), settings.layout.width() as usize, &settings.layout);
        let prepared = finish(&lines, &settings);
        let mut job = receipt_job(&prepared, &settings, None, None);
        job.logo = Logo::load(cfg).print_bytes();
        self.printing.submit(job);
        if let Some(dir) = &self.ctx.receipts {
            let who = pos_print::safe_folder_name(r.cashier_name.as_deref().unwrap_or(""));
            let file = format!("reprint_{}_{}.txt", pos_print::safe_num(&r.receipt_number), chrono::Local::now().format("%Y%m%d_%H%M%S"));
            if let Err(e) = pos_print::save_text_copy(dir, &[&who, "transactions"], &file, &prepared.text) {
                eprintln!("Could not save the receipt copy: {e}");
            }
        }
        Ok(format!("Receipt {} sent to the printer.", r.receipt_number))
    }
}

impl Transactions {
    /// Opening the page shows what is stored now.
    pub fn load(&self, win: &SupervisorWindow) {
        win.global::<TransactionsState>().set_message("".into());
        win.global::<RefundState>().set_box("".into());
        win.global::<TransactionsState>().set_dates_open(false);
        self.0.list(win);
        self.0.detail(win);
    }
}

pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, printing: Rc<Printing>, me: i64) -> Transactions {
    let refunds = Refunds::new(ctx.clone(), printing.clone(), me);
    let env = Env { weak: win.as_weak(), ctx, state: Default::default(), printing, refunds, typing: Default::default() };
    {
        let r = win.global::<RefundState>();
        let e = env.clone();
        r.on_open(move |kind| {
            let Some(w) = e.weak.upgrade() else { return };
            let Some(id) = e.state.borrow().shown else { return };
            let number = e.read(id).map(|r| r.receipt_number).unwrap_or_default();
            if let Err(message) = e.refunds.open(&w, id, &number, &kind) {
                w.global::<TransactionsState>().set_message(message.into());
            }
        });
        let e = env.clone();
        r.on_qty_edited(move |i, text| {
            if let Some(w) = e.weak.upgrade() {
                e.refunds.qty_edited(&w, i.max(0) as usize, &text);
            }
        });
        let e = env.clone();
        r.on_confirm(move || {
            let Some(w) = e.weak.upgrade() else { return };
            if let Some(message) = e.refunds.confirm(&w) {
                w.global::<TransactionsState>().set_message(message.into());
                e.list(&w);
                e.detail(&w);
            }
        });
        {
            let e = env.clone();
            r.on_payer_changed(move || {
                if let Some(w) = e.weak.upgrade() {
                    e.refunds.payer_changed(&w);
                }
            });
        }
        {
            let e = env.clone();
            r.on_set_full(move |full| {
                if let Some(w) = e.weak.upgrade() {
                    e.refunds.set_full(&w, full);
                }
            });
        }
        let e = env.clone();
        r.on_close(move || {
            if let Some(w) = e.weak.upgrade() {
                w.global::<RefundState>().set_box("".into());
            }
        });
    }
    let s = win.global::<TransactionsState>();
    macro_rules! on {
        ($setter:ident, |$e:ident, $w:ident $(, $a:ident)*| $body:expr) => {{
            let env = env.clone();
            s.$setter(move |$($a),*| {
                if let Some($w) = env.weak.upgrade() {
                    let $e = &env;
                    $body
                }
            });
        }};
    }
    on!(on_run_search, |e, w| e.search(&w));
    on!(on_search_typed, |e, _w| {
        let env = e.clone();
        e.typing.start(slint::TimerMode::SingleShot, TYPING_PAUSE, move || {
            if let Some(w) = env.weak.upgrade() {
                env.search(&w);
            }
        });
    });
    on!(on_open_dates, |e, w| {
        e.state.borrow_mut().dates.open(Local::now().date_naive());
        e.show_dates(&w);
        w.global::<TransactionsState>().set_dates_open(true);
    });
    on!(on_close_dates, |_e, w| w.global::<TransactionsState>().set_dates_open(false));
    on!(on_quick_range, |e, w, key| {
        e.state.borrow_mut().dates.choose(&key, Local::now().date_naive());
        w.global::<TransactionsState>().set_dates_open(false);
        e.dates_changed(&w);
    });
    on!(on_step_month, |e, w, by| {
        e.state.borrow_mut().dates.step(by);
        e.show_dates(&w);
    });
    on!(on_pick_day, |e, w, i| {
        let day = e.state.borrow().dates.grid().get(i.max(0) as usize).copied();
        if let Some(day) = day {
            // a finished range closes the calendar; one day leaves it open for the second
            let finished = e.state.borrow_mut().dates.pick(day);
            if finished {
                w.global::<TransactionsState>().set_dates_open(false);
            }
            e.dates_changed(&w);
        }
    });
    on!(on_set_status, |e, w, i| {
        // whatever has been typed goes along with the click
        e.search(&w);
        {
            let mut st = e.state.borrow_mut();
            st.status = (i.max(0) as usize).min(STATUSES.len() - 1);
            st.page = 0;
        }
        w.global::<TransactionsState>().set_status(i);
        e.list(&w);
    });
    on!(on_page, |e, w, by| {
        {
            let mut st = e.state.borrow_mut();
            st.page = (st.page + i64::from(by)).max(0);
        }
        e.list(&w);
    });
    on!(on_pick, |e, w, i| {
        let id = e.state.borrow().ids.get(i as usize).copied();
        if id.is_some() {
            e.state.borrow_mut().shown = id;
            w.global::<TransactionsState>().set_selected(i);
            w.global::<TransactionsState>().set_message("".into());
            e.detail(&w);
        }
    });
    on!(on_reprint, |e, w| {
        let shown = e.state.borrow().shown;
        if let Some(id) = shown {
            let message = e.reprint(id).unwrap_or_else(|err| format!("Could not reprint: {err}"));
            w.global::<TransactionsState>().set_message(message.into());
        }
    });
    Transactions(env)
}
