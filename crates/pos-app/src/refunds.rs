//! Void and Refund on the Transactions page (supervisor_window.py `_vr_do_void` / `_vr_do_refund`).
//! Once the record is written, nothing that fails afterwards (stock, paper) may look as if it
//! wasn't: the person would do it again.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    fmt_qty, format_money,
    print_settings::PrintSettings,
    quantity::parse_decimal_qty,
    receipt_format::{format_refund_lines, format_void_lines, Biz, Receipt},
    user_admin::UserAdminRepository,
    ConfigRepository, Role, ShiftCash, };
use pos_db::refunds::{RefundableLine, Reversal, OFFICE_PAID};
use pos_print::manager::{finish, receipt_job};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{printing::Printing, session_report::session_label, supervisor::Ctx, RefundRow, RefundState, SupervisorWindow};

#[derive(Default)]
struct Pending {
    receipt: i64,
    lines: Vec<RefundableLine>,
    /// What is typed against each of `lines`.
    typed: Vec<String>,
    /// The session ids behind "Money comes from".
    payers: Vec<i64>,
}

#[derive(Clone)]
pub struct Refunds {
    ctx: Arc<Ctx>,
    printing: Rc<Printing>,
    me: i64,
    pending: Rc<RefCell<Pending>>,
}

impl Refunds {
    pub fn new(ctx: Arc<Ctx>, printing: Rc<Printing>, me: i64) -> Refunds {
        Refunds { ctx, printing, me, pending: Default::default() }
    }

    fn symbol(&self) -> String {
        self.ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into())
    }

    fn money(&self, amount: f64) -> String {
        format_money(pos_core::to_cents(amount), &self.symbol())
    }

    /// (can void, can refund, why not void) for a receipt with this status.
    pub fn allowed(&self, receipt: i64, status: &str) -> (bool, bool, String) {
        if status != "completed" {
            return (false, false, String::new());
        }
        let left = self.ctx.sales.refundable(receipt).is_ok_and(|l| l.iter().any(|l| l.left > 0.0));
        let why = if self.ctx.sales.was_refunded(receipt).unwrap_or(true) {
            "Part of this receipt was refunded, so it can't be voided."
        } else if self.shift_closed(receipt) {
            "The sale's shift is closed, so it can't be voided. Use a refund."
        } else {
            ""
        };
        (why.is_empty(), left, why.to_string())
    }

    fn shift_closed(&self, receipt: i64) -> bool {
        let open = self.ctx.sales.receipt_session(receipt).and_then(|s| self.ctx.users.session_is_open(s));
        // a session that no longer exists doesn't block a void; one that can't be read does
        !matches!(open, Ok(Some(true) | None))
    }

    /// Open shifts, then the office for those allowed to pay from it.
    fn payers(&self) -> Result<(Vec<i64>, Vec<SharedString>), String> {
        let text = |e: pos_core::StorageError| e.to_string();
        let (mut ids, mut names): (Vec<i64>, Vec<SharedString>) = self
            .ctx
            .users
            .open_shifts()
            .map_err(text)?
            .into_iter()
            .map(|(id, name, user, seq)| (id, SharedString::from(format!("{name}  \u{b7}  {}", session_label(Some(user), seq)))))
            .unzip();
        if self.may_use_office() {
            ids.push(OFFICE_PAID);
            names.push("Office / safe (no drawer)".into());
        }
        if ids.is_empty() {
            return Err("A refund is paid by an open shift, and none is open. Open a shift first, or ask a manager to refund from the office.".into());
        }
        Ok((ids, names))
    }

    fn may_use_office(&self) -> bool {
        match self.ctx.users.list_users().unwrap_or_default().into_iter().find(|u| u.id == self.me).map(|u| u.role) {
            Some(Role::Manager) => true,
            Some(Role::Supervisor) => self.ctx.config.get_bool("supervisor_office_refunds", false).unwrap_or(false),
            _ => false,
        }
    }

    /// Opens the box for a receipt. Err is a message for the page.
    pub fn open(&self, win: &SupervisorWindow, receipt: i64, number: &str, kind: &str) -> Result<(), String> {
        let s = win.global::<RefundState>();
        let lines = self.ctx.sales.refundable(receipt).map_err(|e| e.to_string())?;
        let mut pending = Pending { receipt, ..Default::default() };
        if kind == "refund" {
            pending.lines = lines.into_iter().filter(|l| l.left > 0.0).collect();
            // nothing is picked until asked for
            pending.typed = vec![String::new(); pending.lines.len()];
            let (ids, names) = self.payers()?;
            pending.payers = ids;
            s.set_payers(ModelRc::new(VecModel::from(names)));
            s.set_payer_index(0);
            s.set_full(false);
            Self::show_rows(&s, &pending);
            s.set_title(format!("Refund receipt {number}").into());
            s.set_note("Enter how many of each item came back, or choose Full refund. This can't be undone.".into());
        } else {
            s.set_title(format!("Void receipt {number}?").into());
            s.set_note("The whole sale is cancelled. This can't be undone.".into());
        }
        *self.pending.borrow_mut() = pending;
        s.set_reason("".into());
        s.set_error("".into());
        s.set_box(kind.into());
        self.total(win);
        Ok(())
    }

    fn show_rows(s: &RefundState, p: &Pending) {
        let rows: Vec<RefundRow> = p
            .lines
            .iter()
            .zip(&p.typed)
            .map(|(l, typed)| {
                let unit = l.unit.as_deref().map(|u| format!(" {u}")).unwrap_or_default();
                RefundRow { name: l.name.as_str().into(), left: format!("{} of {}{unit} left", fmt_qty(l.left), fmt_qty(l.sold)).into(), qty: typed.as_str().into() }
            })
            .collect();
        s.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// "Full refund" fills in everything left; "Choose items" starts from nothing again.
    pub fn set_full(&self, win: &SupervisorWindow, full: bool) {
        let s = win.global::<RefundState>();
        {
            let mut p = self.pending.borrow_mut();
            p.typed = p.lines.iter().map(|l| if full { fmt_qty(l.left) } else { String::new() }).collect();
            Self::show_rows(&s, &p);
        }
        s.set_full(full);
        s.set_error("".into());
        self.total(win);
    }

    /// (item, quantity) as typed; a blank or 0 leaves the line out.
    fn wanted(&self) -> Result<Vec<(i64, f64)>, String> {
        let p = self.pending.borrow();
        let mut out = Vec::new();
        for (line, typed) in p.lines.iter().zip(&p.typed) {
            let typed = typed.trim();
            if typed.is_empty() {
                continue;
            }
            let qty = parse_decimal_qty(typed).ok_or_else(|| format!("{}: enter the quantity as a number.", line.name))?;
            if qty > 0.0 {
                out.push((line.item_id, qty));
            }
        }
        Ok(out)
    }

    fn total(&self, win: &SupervisorWindow) {
        let wanted = self.wanted().unwrap_or_default();
        let p = self.pending.borrow();
        let sum: f64 = wanted.iter().filter_map(|(id, q)| p.lines.iter().find(|l| l.item_id == *id).map(|l| l.amount(*q))).sum();
        win.global::<RefundState>().set_total(format!("Refund total: {}", self.money(sum)).into());
        let (receipt, payers) = (p.receipt, p.payers.clone());
        drop(p);
        self.warn(win, receipt, sum, &payers);
    }

    /// Says when the chosen drawer shouldn't have the cash this refund takes from it. It warns
    /// and doesn't stop: the figure is what the records expect, not a count.
    pub fn warn(&self, win: &SupervisorWindow, receipt: i64, sum: f64, payers: &[i64]) {
        let s = win.global::<RefundState>();
        s.set_warning("".into());
        let Some(&payer) = usize::try_from(s.get_payer_index()).ok().and_then(|i| payers.get(i)) else { return };
        if payer == OFFICE_PAID || s.get_box() == "void" {
            return;
        }
        // the cash share of the refund, as the drawer figures count it
        let Ok(Some((r, _))) = self.ctx.sales.receipt(receipt) else { return };
        let share = match r.payment_method.as_str() {
            "cash" => 1.0,
            "split" if r.total > 0.0 => ((r.total - r.card_amount) / r.total).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let cash = pos_core::to_cents(sum * share);
        let (Ok(t), Ok((paid_outs, safe_drops)), Ok(shift)) =
            (self.ctx.sales.takings(payer), self.ctx.users.cash_removed(payer), self.ctx.users.shift_state(payer))
        else {
            return;
        };
        let expected = ShiftCash { float: shift.float.unwrap_or(0), cash_sales: t.cash_sales, cash_refunds: t.cash_refunds, paid_outs, safe_drops }.expected();
        if cash > 0 && cash > expected {
            let have = format_money(expected.max(0), &self.symbol());
            s.set_warning(
                format!("That drawer should only hold {have}, less than the {} in cash to pay out. If the money is coming from the safe or office, choose that instead.", format_money(cash, &self.symbol())).into(),
            );
        }
    }

    pub fn payer_changed(&self, win: &SupervisorWindow) {
        self.total(win);
    }

    pub fn qty_edited(&self, win: &SupervisorWindow, index: usize, text: &str) {
        if let Some(t) = self.pending.borrow_mut().typed.get_mut(index) {
            *t = text.to_string();
        }
        win.global::<RefundState>().set_error("".into());
        win.global::<RefundState>().set_full(false);
        self.total(win);
    }

    /// Records it. None keeps the box open with the reason shown; Some is the message for the page.
    pub fn confirm(&self, win: &SupervisorWindow) -> Option<String> {
        let s = win.global::<RefundState>();
        let kind = s.get_box();
        if kind.is_empty() {
            return None;
        }
        let reason: String = s.get_reason().trim().chars().take(200).collect();
        let receipt = self.pending.borrow().receipt;
        let done = if reason.is_empty() {
            Err("Enter a reason.".to_string())
        } else if kind == "void" {
            if self.shift_closed(receipt) {
                Err("The shift this sale was made in is closed. Use a refund instead.".to_string())
            } else {
                self.ctx.sales.void_receipt(receipt, self.me, &reason)
            }
        } else {
            self.refund(win, receipt, &reason)
        };
        match done {
            Ok(done) => {
                s.set_box("".into());
                Some(self.finish_up(receipt, &done, &reason))
            }
            Err(e) => {
                s.set_error(e.into());
                None
            }
        }
    }

    fn refund(&self, win: &SupervisorWindow, receipt: i64, reason: &str) -> Result<Reversal, String> {
        let wanted = self.wanted()?;
        let index = win.global::<RefundState>().get_payer_index();
        let payer = usize::try_from(index).ok().and_then(|i| self.pending.borrow().payers.get(i).copied()).ok_or("Choose who pays the refund.")?;
        // checked again now: the shift may have closed while the box was open
        if payer == OFFICE_PAID {
            if !self.may_use_office() {
                return Err("Only a manager can refund from the office / safe.".into());
            }
        } else if !matches!(self.ctx.users.session_is_open(payer), Ok(Some(true))) {
            return Err("That shift is not open. Cancel and choose an open shift.".into());
        }
        self.ctx.sales.refund_receipt(receipt, self.me, reason, &wanted, payer)
    }

    /// Stock and paper, after the record is safe.
    fn finish_up(&self, receipt: i64, done: &Reversal, reason: &str) -> String {
        let what = if done.kind == "void" { "void" } else { "refund" };
        let mut problems = Vec::new();
        let tracking = self.ctx.config.get_bool("stock_tracking", false).unwrap_or(false);
        if pos_db::settle_stock(&*self.ctx.sales, &*self.ctx.products, tracking).is_err() {
            problems.push("stock will be put back at the next start");
        }
        if self.slip(receipt, done, reason).is_err() {
            problems.push("the slip could not be printed");
        }
        let done = if what == "void" { format!("\u{2713} Voided {}.", self.money(done.amount)) } else { format!("\u{2713} Refunded {}.", self.money(done.amount)) };
        if problems.is_empty() {
            done
        } else {
            format!("The {what} WAS recorded: do not do it again. But {}.", problems.join(" and "))
        }
    }

    fn slip(&self, receipt: i64, done: &Reversal, reason: &str) -> Result<(), String> {
        let text = |e: pos_core::StorageError| e.to_string();
        let cfg = &*self.ctx.config;
        let (mut r, user): (Receipt, _) = self.ctx.sales.receipt(receipt).map_err(text)?.ok_or("gone")?;
        r.cashier_name = Some(self.ctx.users.full_name(user)).filter(|n| !n.is_empty());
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
        let by = self.ctx.users.full_name(Some(self.me));
        let now = chrono::Local::now();
        let printed = now.format("%d/%m/%Y %H:%M").to_string();
        let (symbol, width) = (self.symbol(), settings.layout.width() as usize);
        let void = done.kind == "void";
        let lines = if void {
            format_void_lines(&r, &biz, &by, reason, &symbol, width, &settings.layout, &printed)
        } else {
            format_refund_lines(&r, &biz, done.amount, done.kind, &by, reason, &symbol, width, &settings.layout, &printed, &done.items)
        };
        let prepared = finish(&lines, &settings);
        // never the drawer, as in Python
        self.printing.submit(receipt_job(&prepared, &settings, None, None));
        if let Some(dir) = &self.ctx.receipts {
            let (folder, stem) = if void { ("voids", "void") } else { ("refunds", "refund") };
            let who = pos_print::safe_folder_name(r.cashier_name.as_deref().unwrap_or(""));
            let file = format!("{stem}_{}_{}.txt", pos_print::safe_num(&r.receipt_number), now.format("%Y%m%d_%H%M%S"));
            if let Err(e) = pos_print::save_text_copy(dir, &[&who, folder], &file, &prepared.text) {
                eprintln!("Could not save the {stem} copy: {e}");
            }
        }
        Ok(())
    }
}
