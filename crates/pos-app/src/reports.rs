//! Sales > Reports: pick a cashier, see a session, open or close it, settle its cash and print it
//! (the Reports tab of ui/supervisor/supervisor_window.py).

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::Arc};

use pos_core::{
    fmt_qty, format_money, parse_cash, receipt_format::ReportType, setup_settings::CashDrawer, user_admin::UserAdminRepository,
    CountBy, DrawerRepository, ShiftRepository, TakingsRepository,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{
    printing::Printing,
    session_report::{gather, print_job, session_label},
    supervisor::Ctx,
    RBar, RCashier, RRow, ReportsState, SupervisorWindow,
};

#[derive(Default)]
struct State {
    /// (id, name, role) of the cashiers listed.
    listed: Vec<(i64, String, String)>,
    cashier: Option<i64>,
    session: Option<i64>,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    state: Rc<RefCell<State>>,
    printing: Rc<Printing>,
    user_id: i64,
}

#[derive(Clone)]
pub struct Reports(Env);

fn row(label: impl Into<SharedString>, value: impl Into<SharedString>, strong: bool) -> RRow {
    RRow { label: label.into(), value: value.into(), strong }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

impl Env {
    fn money(&self, amount: f64) -> String {
        let symbol = self.ctx_symbol();
        let cents = (amount * 100.0).round() as i64;
        if cents < 0 {
            format!("-{}", format_money(-cents, &symbol))
        } else {
            format_money(cents, &symbol)
        }
    }

    fn ctx_symbol(&self) -> String {
        use pos_core::ConfigRepository;
        self.ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into())
    }

    fn list(&self, win: &SupervisorWindow) {
        let s = win.global::<ReportsState>();
        let search = s.get_search().to_lowercase();
        let users = match self.ctx.users.list_users() {
            Ok(u) => u,
            Err(e) => return s.set_message(format!("Could not read the users: {e}").into()),
        };
        let listed: Vec<(i64, String, String)> = users
            .into_iter()
            .filter(|u| u.is_active)
            .map(|u| (u.id, u.full_name, u.role.as_str().to_uppercase()))
            .filter(|(_, name, role)| format!("{name} {role}").to_lowercase().contains(search.trim()))
            .collect();
        s.set_cashiers(model(listed.iter().map(|(_, n, r)| RCashier { name: n.into(), role: r.into() }).collect()));
        let mut st = self.state.borrow_mut();
        s.set_selected(listed.iter().position(|u| Some(u.0) == st.cashier).map_or(-1, |i| i as i32));
        st.listed = listed;
    }

    /// Shows `session`, or the cashier's open or latest one.
    fn show(&self, win: &SupervisorWindow, session: Option<i64>) {
        let s = win.global::<ReportsState>();
        let cashier = self.state.borrow().cashier;
        let ids = cashier.and_then(|c| self.ctx.users.session_ids(c).ok()).unwrap_or_default();
        let current = cashier.and_then(|c| self.ctx.users.open_shift(c).ok().flatten()).or_else(|| ids.first().copied());
        let session = session.or(current);
        self.state.borrow_mut().session = session;
        s.set_has_cashier(cashier.is_some());
        s.set_viewing_history(session != current);
        let data = session.map(|id| gather(&self.ctx, id));
        let data = match data {
            Some(Ok(d)) => d,
            other => {
                s.set_has_session(false);
                s.set_is_open(false);
                s.set_header(
                    match other {
                        Some(Err(e)) => format!("Could not read the session: {e}"),
                        _ if cashier.is_some() => "No sessions yet for this cashier".into(),
                        _ => "Select a cashier".into(),
                    }
                    .into(),
                );
                return;
            }
        };
        let info = &data.record.info;
        let open = info.status == "open";
        let pending = data.cash.as_ref().is_some_and(|c| c.pending);
        let opened: String = info.opened_at.chars().take(16).collect();
        s.set_header(
            format!(
                "Session {}  ·  {}  ·  opened {opened}{}",
                session_label(info.user_id, info.cashier_seq.unwrap_or(info.id)),
                if open { "Active" } else { "Closed" },
                if pending { "  ·  Count pending" } else { "" }
            )
            .into(),
        );
        s.set_has_session(true);
        s.set_is_open(open);

        let (t, m) = (&data.figures.totals, &data.figures.money);
        s.set_sales(self.money(t.total_sales).into());
        s.set_gct(self.money(m.gct_net).into());
        s.set_count(t.transaction_count.to_string().into());
        s.set_discounts(self.money(t.total_discount).into());

        let receipts = self.ctx.sales.session_receipts(info.id).unwrap_or_default();
        // takings by hour of day
        let mut hours: BTreeMap<u32, f64> = BTreeMap::new();
        let mut items: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        for r in &receipts {
            if let Some(h) = r.created_at.get(11..13).and_then(|h| h.parse().ok()) {
                *hours.entry(h).or_default() += r.total;
            }
            for i in &r.items {
                let e = items.entry(i.product_name.clone()).or_default();
                e.0 += i.quantity;
                e.1 += i.line_total;
            }
        }
        let peak = hours.values().copied().fold(0.0, f64::max);
        let bars = match (hours.keys().next(), hours.keys().next_back()) {
            (Some(&lo), Some(&hi)) if peak > 0.0 => (lo.saturating_sub(2)..=(hi + 2).min(23))
                .map(|h| {
                    let v = hours.get(&h).copied().unwrap_or(0.0);
                    let label = format!("{}{}", if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "a" } else { "p" });
                    RBar { label: label.into(), part: (v / peak).max(0.0) as f32, peak: v == peak }
                })
                .collect(),
            _ => Vec::new(),
        };
        s.set_hours(model(bars));

        let all: f64 = data.groups.iter().map(|g| g.total_sales).sum();
        let mut groups: Vec<RRow> = data
            .groups
            .iter()
            .take(8)
            .map(|g| {
                let share = if all > 0.0 { g.total_sales / all * 100.0 } else { 0.0 };
                row(format!("{}  ·  {} items", g.group_name, fmt_qty(g.item_count)), format!("{}  ({share:.0}%)", self.money(g.total_sales)), false)
            })
            .collect();
        if groups.is_empty() {
            groups.push(row("No sales yet", "", false));
        }
        s.set_groups(model(groups));

        let mut top: Vec<(String, (f64, f64))> = items.into_iter().collect();
        top.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1));
        let mut top: Vec<RRow> = top.into_iter().take(5).map(|(n, (q, a))| row(n, format!("{} ×  ·  {}", fmt_qty(q), self.money(a)), false)).collect();
        if top.is_empty() {
            top.push(row("No sales yet", "", false));
        }
        s.set_top(model(top));

        s.set_tender(model(vec![
            row("Total Collected", self.money(m.gross), true),
            row("Refunds", self.money(-m.refunds), false),
            row("Net Revenue", self.money(m.gross - m.refunds), true),
            row("Cash", self.money(m.cash), false),
            row("Card", self.money(m.card), false),
        ]));

        let mut voids = vec![
            row(format!("Voids ({})", data.voided.len()), self.money(data.voided.iter().map(|v| v.total).sum()), false),
            row(format!("Refunds ({})", data.refunds.len()), self.money(-m.refunds), false),
        ];
        voids.extend(data.voided.iter().map(|v| row(format!("{}  ·  Void", v.receipt_number), self.money(v.total), false)));
        voids.extend(data.refunds.iter().map(|r| row(format!("{}  ·  Refund", r.receipt_number), self.money(-r.amount), false)));
        if voids.len() == 2 {
            voids.push(row("None this session", "", false));
        }
        s.set_voids(model(voids));

        let mut drawer = Vec::new();
        if let Some(c) = &data.cash {
            drawer.push(row("Opening float", self.money(c.float), false));
            drawer.push(row("Cash sales", self.money(c.cash_sales), false));
            drawer.push(row("Cash refunds", self.money(-c.cash_refunds), false));
            if c.paid_outs != 0.0 {
                drawer.push(row("Paid-outs", self.money(-c.paid_outs), false));
            }
            if c.safe_drops != 0.0 {
                drawer.push(row("Safe drops", self.money(-c.safe_drops), false));
            }
            drawer.push(row("Expected cash", self.money(c.expected), true));
            if let Some(own) = c.cashier_count {
                drawer.push(row("Cashier's count", self.money(own), false));
            }
            match c.counted {
                Some(counted) => {
                    drawer.push(row("Counted cash", self.money(counted), true));
                    let cents = (c.variance * 100.0).round() as i64;
                    let v = match cents {
                        0 => "Balanced".to_string(),
                        d if d > 0 => format!("+{}  (over)", self.money(c.variance)),
                        _ => format!("{}  (short)", self.money(c.variance)),
                    };
                    drawer.push(row("Variance", v, true));
                    if let Some(who) = c.counted_by.as_deref() {
                        drawer.push(row(format!("Counted by {who}"), "", false));
                    }
                }
                None if c.pending => drawer.push(row("Count pending", "", true)),
                None => {}
            }
            if c.no_sale_opens > 0 {
                drawer.push(row("No-sale drawer opens", c.no_sale_opens.to_string(), false));
            }
        }
        s.set_drawer(model(drawer));
    }

    fn dialog(&self, win: &SupervisorWindow, kind: &str) {
        let s = win.global::<ReportsState>();
        let (cashier, session) = {
            let st = self.state.borrow();
            (st.cashier, st.session)
        };
        let shift = session.and_then(|id| self.ctx.users.shift_state(id).ok());
        let mut amount = String::new();
        let mut note = String::new();
        let (title, field) = match kind {
            "open" if cashier.is_some() => {
                let float = CashDrawer::load(&*self.ctx.config).map(|d| d.float).unwrap_or(0.0);
                if float > 0.0 {
                    amount = format!("{float:.2}");
                    note = "Opening float: the cash put in the drawer.".into();
                }
                ("Open a session", float > 0.0)
            }
            "close" if shift.is_some_and(|s| s.open) => {
                note = "The cashier's session ends. This can't be undone.".into();
                ("Close this session?", false)
            }
            "cash" => match (shift, session) {
                (Some(sh), _) if sh.open => {
                    amount = sh.float.map(|c| format!("{:.2}", c as f64 / 100.0)).unwrap_or_default();
                    note = "Change the float while the session is open. The count comes after it closes.".into();
                    ("Change float", true)
                }
                (Some(sh), Some(id)) if sh.float.is_some() => {
                    let expected = gather(&self.ctx, id).ok().and_then(|d| d.cash).map(|c| c.expected).unwrap_or(0.0);
                    note = format!("Expected in the drawer: {}. Enter all the cash counted, float included.", self.money(expected));
                    ("Count the drawer", true)
                }
                _ => return s.set_message("This session recorded no float, so there is no cash to count.".into()),
            },
            "print" if session.is_some() => {
                amount = "1".into();
                s.set_print_kind(0);
                ("Print session report", true)
            }
            _ => return,
        };
        s.set_message("".into());
        s.set_d_title(title.into());
        s.set_d_note(note.into());
        s.set_d_has_field(field);
        s.set_d_amount(amount.into());
        s.set_d_error("".into());
        s.set_dialog(kind.into());
    }

    fn confirm(&self, win: &SupervisorWindow) {
        let s = win.global::<ReportsState>();
        let kind = s.get_dialog().to_string();
        if kind.is_empty() {
            return; // a second Enter must not do it twice
        }
        match self.apply(win, &kind) {
            Err(e) => s.set_d_error(e.into()),
            Ok(session) => {
                s.set_dialog("".into());
                self.show(win, session);
                // the drawer is counted when a shift ends, if that is the supervisor's job
                let count_by = CountBy::load(&*self.ctx.config).unwrap_or_default();
                let has_float = session.and_then(|id| self.ctx.users.shift_state(id).ok()).is_some_and(|sh| sh.float.is_some());
                if kind == "close" && count_by == CountBy::Supervisor && has_float {
                    self.dialog(win, "cash");
                }
            }
        }
    }

    /// Does what the box asked; the session to show afterwards.
    fn apply(&self, win: &SupervisorWindow, kind: &str) -> Result<Option<i64>, String> {
        let s = win.global::<ReportsState>();
        let text = |e: pos_core::StorageError| e.to_string();
        let (cashier, session) = {
            let st = self.state.borrow();
            (st.cashier, st.session)
        };
        let typed = s.get_d_amount();
        match kind {
            "open" => {
                let cashier = cashier.ok_or("Select a cashier first.")?;
                let float = if s.get_d_has_field() { Some(parse_cash(&typed)?) } else { None };
                if !self.ctx.users.open_session_for(cashier, float, self.user_id).map_err(text)? {
                    return Err("This cashier already has an open session.".into());
                }
                Ok(None)
            }
            "close" => {
                let id = session.ok_or("No session.")?;
                let total = self.ctx.sales.takings(id).map_err(text)?.total_sales;
                if !self.ctx.users.close_shift(id, total, self.user_id).map_err(text)? {
                    return Err("This session was already closed.".into());
                }
                crate::backup_page::automatic(&crate::backup_page::backups(&self.ctx), "shift");
                Ok(Some(id))
            }
            "cash" => {
                let id = session.ok_or("No session.")?;
                let cents = parse_cash(&typed)?;
                if self.ctx.users.shift_state(id).map_err(text)?.open {
                    self.ctx.users.set_float(id, cents, self.user_id).map_err(text)?;
                } else {
                    self.ctx.users.set_count(id, cents, self.user_id).map_err(text)?;
                    crate::backup_page::automatic(&crate::backup_page::backups(&self.ctx), "shift");
                }
                Ok(Some(id))
            }
            _ => {
                let id = session.ok_or("No session.")?;
                let copies = typed.trim().parse::<u32>().ok().filter(|c| (1..=5).contains(c)).ok_or("Copies must be 1 to 5.")?;
                let report = match s.get_print_kind() {
                    1 => ReportType::Products,
                    2 => ReportType::Summary,
                    _ => ReportType::Full,
                };
                let mut job = print_job(&self.ctx, id, report)?;
                job.copies = copies;
                self.printing.submit(job);
                s.set_message("Report sent to the printer.".into());
                Ok(Some(id))
            }
        }
    }
}

impl Reports {
    /// Opening the page shows what is stored now.
    pub fn load(&self, win: &SupervisorWindow) {
        win.global::<ReportsState>().set_dialog("".into());
        win.global::<ReportsState>().set_message("".into());
        self.0.list(win);
        let session = self.0.state.borrow().session;
        self.0.show(win, session);
    }
}

pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, printing: Rc<Printing>, user_id: i64) -> Reports {
    let env = Env { weak: win.as_weak(), ctx, state: Default::default(), printing, user_id };
    let s = win.global::<ReportsState>();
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
    on!(on_searched, |e, w| e.list(&w));
    on!(on_pick, |e, w, i| {
        let id = e.state.borrow().listed.get(i as usize).map(|u| u.0);
        if id.is_some() {
            e.state.borrow_mut().cashier = id;
            w.global::<ReportsState>().set_selected(i);
            w.global::<ReportsState>().set_message("".into());
            e.show(&w, None);
        }
    });
    on!(on_step, |e, w, by| {
        let (cashier, session) = {
            let st = e.state.borrow();
            (st.cashier, st.session)
        };
        let ids = cashier.and_then(|c| e.ctx.users.session_ids(c).ok()).unwrap_or_default();
        let at = ids.iter().position(|i| Some(*i) == session);
        if let Some(next) = at.and_then(|a| usize::try_from(a as i32 + by).ok()).and_then(|i| ids.get(i).copied()) {
            e.show(&w, Some(next));
        }
    });
    on!(on_current, |e, w| e.show(&w, None));
    on!(on_refresh, |e, w| {
        e.list(&w);
        let history = w.global::<ReportsState>().get_viewing_history();
        let session = if history { e.state.borrow().session } else { None };
        e.show(&w, session);
    });
    on!(on_ask, |e, w, kind| e.dialog(&w, &kind));
    on!(on_confirm, |e, w| e.confirm(&w));
    on!(on_cancel, |_e, w| w.global::<ReportsState>().set_dialog("".into()));
    Reports(env)
}
