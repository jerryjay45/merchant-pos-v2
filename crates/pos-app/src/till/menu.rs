//! Open Drawer and the Supervisor menu (ui/shared/supervisor_tools_dialog.py): paid-out, safe drop,
//! change float, X-report and end of shift. A supervisor or manager signs in once, and everything
//! done in the menu is recorded under them. It closes by itself after 90 seconds untouched.

use std::collections::HashMap;

use pos_core::{
    parse_cash,
    receipt_format::{format_session_lines, Biz, CashSummary, GroupTotal, ReportType, SessionReport},
    ConfigRepository, CountBy, DrawerRepository, ShiftCash, ShiftRepository, TakingsRepository, User,
};
use pos_print::manager::{drawer_only_job, finish, receipt_job};
use slint::ComponentHandle;

use super::{Ask, Env, PrintSettings};
use crate::TillWindow;

const IDLE: std::time::Duration = std::time::Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CashKind {
    PaidOut,
    SafeDrop,
    Float,
}

/// `C02-0007`: the cashier and how many sessions they have had.
fn session_label(user_id: Option<i64>, seq: i64) -> String {
    match user_id {
        Some(u) => format!("C{u:02}-{seq:04}"),
        None => format!("{seq:04}"),
    }
}

impl Env {
    pub(super) fn open_drawer_pressed(&self, win: &TillWindow) {
        if win.get_paying() || self.till.borrow().ask.is_some() {
            return;
        }
        self.close_results(win);
        self.ask(win, Ask::OpenDrawer, "auth", "Open the cash drawer?", "A supervisor or manager must sign in.", "");
    }

    /// Kicks the drawer with no sale, and records who allowed it.
    pub(super) fn open_drawer(&self, win: &TillWindow, by: &User) {
        let settings = match PrintSettings::load(&*self.ctx.config) {
            Ok(s) => s,
            Err(e) => return win.set_ask_error(format!("Could not open the drawer: {e}").into()),
        };
        self.printer.submit(drawer_only_job(&settings));
        let user = self.till.borrow().user_id;
        let session = self.ctx.users.open_shift(user).ok().flatten();
        self.close_ask(win);
        if let Err(e) = self.ctx.users.log_drawer_open(by.id, user, session) {
            win.set_notice(format!("The drawer was opened, but it could not be recorded: {e}").into());
        }
    }

    pub(super) fn supervisor_pressed(&self, win: &TillWindow) {
        if win.get_paying() || self.till.borrow().ask.is_some() {
            return;
        }
        self.close_results(win);
        self.ask(win, Ask::Supervisor, "auth", "Supervisor", "A supervisor or manager must sign in to use these tools.", "");
    }

    fn shift_id(&self) -> Option<i64> {
        let user = self.till.borrow().user_id;
        self.ctx.users.open_shift(user).ok().flatten()
    }

    /// The menu, with `status` (or the session) under its title.
    pub(super) fn show_menu(&self, win: &TillWindow, status: Option<String>) {
        let Some(by) = self.till.borrow().boss.clone() else { return self.close_ask(win) };
        let session = self.shift_id();
        let record = session.and_then(|id| self.ctx.users.session_record(id).ok());
        let float = session.and_then(|id| self.ctx.users.shift_state(id).ok()).and_then(|s| s.float);
        let carts_empty = self.till.borrow().carts.iter().all(|c| c.lines.is_empty());
        let status = status.unwrap_or_else(|| match &record {
            None => "No active session.".to_string(),
            Some(_) if !carts_empty => "Carts still have items: finish or clear them before ending the shift.".to_string(),
            Some(r) => format!(
                "Session {} \u{b7} opened {}",
                session_label(r.info.user_id, r.info.cashier_seq.unwrap_or(r.info.id)),
                r.info.opened_at.get(..16).unwrap_or(&r.info.opened_at)
            ),
        });
        self.ask(win, Ask::Menu, "menu", "Supervisor", &format!("Authorised by {}", by.full_name), "");
        win.set_menu_status(status.into());
        win.set_menu_open_shift(session.is_some());
        win.set_menu_has_float(float.is_some());
        win.set_menu_can_end(session.is_some() && carts_empty);
        self.restart_idle(win);
    }

    fn restart_idle(&self, win: &TillWindow) {
        let weak = win.as_weak();
        self.idle.start(slint::TimerMode::SingleShot, IDLE, move || {
            if let Some(w) = weak.upgrade() {
                // only the menu and its boxes time out: never a count or a float check
                if w.get_in_menu() {
                    w.invoke_menu_close();
                }
            }
        });
    }

    pub(super) fn menu_close(&self, win: &TillWindow) {
        self.till.borrow_mut().boss = None;
        self.idle.stop();
        self.close_ask(win);
    }

    /// 0 paid-out, 1 safe drop, 2 change float, 3 X-report, 4 end of shift.
    pub(super) fn menu_choose(&self, win: &TillWindow, what: i32) {
        if !matches!(self.till.borrow().ask, Some(Ask::Menu)) {
            return;
        }
        let Some(session) = self.shift_id() else { return self.show_menu(win, None) };
        self.restart_idle(win);
        match what {
            0..=2 => {
                let kind = [CashKind::PaidOut, CashKind::SafeDrop, CashKind::Float][what as usize];
                let (title, blurb, reason) = match kind {
                    CashKind::PaidOut => ("Paid-out", "Cash taken from the drawer to pay for something.", "Reason"),
                    CashKind::SafeDrop => ("Safe drop", "Cash moved from the drawer into the safe.", "Note (optional)"),
                    CashKind::Float => ("Change float", "The starting cash for this shift.", ""),
                };
                self.ask(win, Ask::Cash(kind), "cash", title, blurb, "");
                win.set_ask_reason("".into());
                win.set_ask_reason_hint(reason.into());
                if kind == CashKind::Float {
                    if let Some(float) = self.ctx.users.shift_state(session).ok().and_then(|s| s.float) {
                        win.set_ask_amount(format!("{:.2}", float as f64 / 100.0).into());
                    }
                }
                win.set_ask_ok_text("Save".into());
            }
            3 => {
                let status = match self.print_x_report(session) {
                    Ok(()) => "\u{2713} X-report sent to the printer.".to_string(),
                    Err(e) => format!("Could not print the X-report: {e}"),
                };
                self.show_menu(win, Some(status));
            }
            4 => {
                self.ask(win, Ask::ConfirmEnd, "confirm", "End this shift?", "The session closes and the cashier is logged out. The drawer is counted next, if counting is on.", "");
                win.set_ask_ok_text("End shift".into());
            }
            _ => {}
        }
    }

    pub(super) fn save_cash(&self, win: &TillWindow, kind: CashKind) -> Result<(), String> {
        let by = self.till.borrow().boss.clone().ok_or("Sign in again.")?;
        let session = self.shift_id().ok_or("There is no open shift.")?;
        let amount = parse_cash(&win.get_ask_amount())?;
        let done = match kind {
            CashKind::Float => {
                self.ctx.users.set_float(session, amount, by.id).map_err(|e| e.to_string())?;
                format!("\u{2713} Float is now {}", self.money(amount))
            }
            _ => {
                let safe = kind == CashKind::SafeDrop;
                self.ctx.users.add_paid_out(session, amount, &win.get_ask_reason(), safe, by.id)?;
                format!("\u{2713} {} of {} recorded", if safe { "Safe drop" } else { "Paid-out" }, self.money(amount))
            }
        };
        self.show_menu(win, Some(done));
        Ok(())
    }

    /// Totals so far for this shift. The session stays open.
    fn print_x_report(&self, session: i64) -> Result<(), String> {
        let text = |e: pos_core::StorageError| e.to_string();
        let cfg = &*self.ctx.config;
        let record = self.ctx.users.session_record(session).map_err(text)?;
        let figures = self.ctx.sales.session_figures(session).map_err(text)?;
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
        let symbol = self.till.borrow().symbol.clone();

        let mut groups: HashMap<String, (f64, f64)> = HashMap::new();
        for (product, qty, total) in &figures.lines {
            let g = groups.entry(self.ctx.products.group_name_of(*product)).or_default();
            g.0 += qty;
            g.1 += total;
        }
        let mut groups: Vec<GroupTotal> = groups.into_iter().map(|(group_name, (item_count, total_sales))| GroupTotal { group_name, item_count, total_sales }).collect();
        groups.sort_by(|a, b| b.total_sales.total_cmp(&a.total_sales).then_with(|| a.group_name.cmp(&b.group_name)));

        let name = |id| Some(self.ctx.users.full_name(id)).filter(|n| !n.is_empty());
        let voided: Vec<_> = figures.voided.into_iter().map(|(mut v, by)| { v.voided_by_name = name(by); v }).collect();
        let refunds: Vec<_> = figures.refunds.into_iter().map(|(mut r, by)| { r.by_name = name(by); r }).collect();

        let count_by = CountBy::load(cfg).map_err(text)?;
        let shift = self.ctx.users.shift_state(session).map_err(text)?;
        let takings = self.ctx.sales.takings(session).map_err(text)?;
        let (paid_outs, safe_drops) = self.ctx.users.cash_removed(session).map_err(text)?;
        let dollars = |c: i64| c as f64 / 100.0;
        let cash = shift.float.map(|float| {
            let expected = dollars(ShiftCash { float, cash_sales: takings.cash_sales, cash_refunds: takings.cash_refunds, paid_outs, safe_drops }.expected());
            CashSummary {
                float: dollars(float),
                cash_sales: dollars(takings.cash_sales),
                cash_refunds: dollars(takings.cash_refunds),
                paid_outs: dollars(paid_outs),
                safe_drops: dollars(safe_drops),
                is_open: shift.open,
                expected,
                counted: record.counted,
                pending: !shift.open && record.counted.is_none() && count_by != CountBy::Nobody,
                count_on: count_by != CountBy::Nobody,
                variance: record.counted.map_or(0.0, |c| c - expected),
                counted_by: record.counted_by.clone(),
                no_sale_opens: record.drawer_opens,
                cashier_count: record.cashier_count,
                // the cashier has yet to count: the slip must not show what should be there
                blind: count_by == CountBy::Cashier && record.cashier_count.is_none() && record.counted.is_none(),
            }
        });
        let now = chrono::Local::now();
        let printed = now.format("%d/%m/%Y %H:%M").to_string();
        let lines = format_session_lines(&SessionReport {
            session: &record.info,
            totals: &figures.totals,
            cashier_name: &record.cashier,
            biz: &biz,
            opened_by: &record.opened_by,
            closed_by: &record.closed_by,
            currency: &symbol,
            report_type: ReportType::X,
            group_totals: &groups,
            voided_receipts: &voided,
            all_receipts: &[],
            width: settings.layout.width() as usize,
            cash: cash.as_ref(),
            layout: &settings.layout,
            money: Some(&figures.money),
            refunds: &refunds,
            paid_outs: &record.removed,
            now: &printed,
        });
        let prepared = finish(&lines, &settings);
        // one copy, and never the drawer
        self.printer.submit(receipt_job(&prepared, &settings, None, Some(1)));
        if let Some(dir) = &self.ctx.receipts {
            let label = session_label(record.info.user_id, record.info.cashier_seq.unwrap_or(record.info.id));
            let file = format!("session_{label}_x_{}.txt", now.format("%Y%m%d_%H%M%S"));
            let who = pos_print::safe_folder_name(&record.cashier);
            if let Err(e) = pos_print::save_text_copy(dir, &[&who, "sessions", "x"], &file, &prepared.text) {
                eprintln!("Could not save the report copy: {e}");
            }
        }
        Ok(())
    }
}
