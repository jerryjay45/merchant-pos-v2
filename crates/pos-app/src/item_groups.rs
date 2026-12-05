//! Inventory > Item Groups: the alias and variant groups, and the New / Edit form for one group.
//!
//! The list is paged in the database (50 a page), searched after a short pause in typing (Enter
//! searches at once), with a Clear button that empties the search and reloads from page 1 and a
//! Refresh button that reloads the page you are on. It loads on a background thread; a late answer
//! to an old request is dropped. The form (name, cost, markup group, discounts, ticking products in
//! and out) runs on the window thread and asks the database to do everything in one go.
//! What a save or a delete does to the products is decided in `pos_core` / `pos_db`.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use pos_core::{
    fmt_percent, form_hint, format_money, kind_word, markup_price, move_question, parse_group_cost, price_working, save_confirm_text,
    saved_summary, CatalogRepository, ConfigRepository, DiscountLevel, GroupKind, GroupSave, GroupSlot, Group, Groupable, ItemGroupRow,
    ListQuery, Pager, ProductRepository,
};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{groups::ConfirmSlot, supervisor::Ctx, GroupFormRow, ItemGroupRowData, SupervisorWindow};

const PAGE_SIZE: u32 = 50;
/// The product list in the form shows this many at most; search to narrow it.
const LIST_LIMIT: u32 = 300;
const SEARCH_DELAY: Duration = Duration::from_millis(300);

// ───────────────────────────── the list ─────────────────────────────

struct State {
    kind: GroupKind,
    search: String,
    pager: Pager,
    token: u64,
    rows: Vec<ItemGroupRow>,
}

type Shared = Arc<Mutex<State>>;

/// What the form is doing: a group being made or edited, who is ticked, and what the price is.
struct Form {
    kind: GroupKind,
    group_id: Option<i64>,
    initial: BTreeSet<i64>,
    ticked: BTreeSet<i64>,
    /// Ticked products that leave another group (the person said yes).
    moves: BTreeSet<i64>,
    /// The markup group of every product seen, ticked or not.
    product_markup: HashMap<i64, Option<i64>>,
    markup_touched: bool,
    price_cents: i64,
    shown: Vec<Groupable>,
    more: bool,
    markups: Vec<Group>,
    levels: Vec<DiscountLevel>,
    /// The cost text and markup row the price was last worked out from.
    last_cost: String,
    last_markup: i32,
}

impl Form {
    fn empty() -> Self {
        Form {
            kind: GroupKind::Alias,
            group_id: None,
            initial: BTreeSet::new(),
            ticked: BTreeSet::new(),
            moves: BTreeSet::new(),
            product_markup: HashMap::new(),
            markup_touched: false,
            price_cents: 0,
            shown: Vec::new(),
            more: false,
            markups: Vec::new(),
            levels: Vec::new(),
            last_cost: String::new(),
            last_markup: 0,
        }
    }
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    st: Shared,
    slot: ConfirmSlot,
    user_id: i64,
    form: Rc<RefCell<Form>>,
    timer: Rc<Timer>,
}

#[derive(Clone)]
pub struct Page(Env);

impl Page {
    /// Opening the page starts fresh on the alias groups, with nothing searched.
    pub fn load(&self, win: &SupervisorWindow) {
        {
            let mut s = self.0.st.lock().unwrap();
            s.kind = GroupKind::Alias;
            s.search.clear();
            s.pager = Pager::new(PAGE_SIZE);
        }
        self.0.timer.stop();
        win.set_ig_kind_index(0);
        win.set_ig_search("".into());
        win.set_ig_status("".into());
        load_rows(win, &self.0.ctx, &self.0.st);
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    win.set_ig_status_ok(ok);
    win.set_ig_status(text.into());
}

fn symbol(ctx: &Ctx) -> String {
    ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into())
}

fn case_profit_pct(ctx: &Ctx) -> f64 {
    ctx.config.get("case_profit_pct").ok().flatten().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.10)
}

/// `1 group`, `120 groups`, or while searching `1 group matches`, `12 groups match`.
fn count_text(total: u64, searching: bool) -> String {
    let noun = if total == 1 { "group" } else { "groups" };
    if !searching {
        return format!("{total} {noun}");
    }
    format!("{total} {noun} {}", if total == 1 { "matches" } else { "match" })
}

fn load_rows(win: &SupervisorWindow, ctx: &Arc<Ctx>, st: &Shared) {
    let (kind, query, token) = {
        let mut s = st.lock().unwrap();
        s.token += 1;
        (s.kind, ListQuery { search: s.search.clone(), limit: PAGE_SIZE, offset: s.pager.offset() }, s.token)
    };
    win.set_ig_loading(true);
    let (ctx, weak, st) = (ctx.clone(), win.as_weak(), st.clone());
    std::thread::spawn(move || {
        let result = ctx.products.item_groups(kind, &query);
        let symbol = symbol(&ctx);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = weak.upgrade() else { return };
            let mut s = st.lock().unwrap();
            if token != s.token {
                return; // a newer request replaced this one
            }
            win.set_ig_loading(false);
            match result {
                Ok(page) => {
                    let before = s.pager.page;
                    s.pager.set_total(page.total);
                    if s.pager.page != before {
                        drop(s); // the last row of the last page was deleted: fetch the last page that exists
                        return load_rows(&win, &ctx, &st);
                    }
                    s.rows = page.rows;
                    show(&win, &s, &symbol);
                }
                Err(e) => status(&win, false, &format!("Could not read the groups: {e}")),
            }
        });
    });
}

fn show(win: &SupervisorWindow, s: &State, symbol: &str) {
    let rows: Vec<ItemGroupRowData> = s
        .rows
        .iter()
        .map(|g| ItemGroupRowData {
            name: g.name.as_str().into(),
            members: g.members.to_string().into(),
            cost: format_money(g.cost_cents, symbol).into(),
            price: format_money(g.price_cents, symbol).into(),
            stock: g.stock.map_or("—".to_string(), pos_core::fmt_qty).into(),
        })
        .collect();
    let searching = !s.search.trim().is_empty();
    win.set_ig_rows(ModelRc::new(VecModel::from(rows)));
    win.set_ig_range(format!("Page {} of {}  ({})", s.pager.page + 1, s.pager.page_count(), count_text(s.pager.total, searching)).into());
    win.set_ig_can_prev(s.pager.has_prev());
    win.set_ig_can_next(s.pager.has_next());
    let label = if s.kind == GroupKind::Alias { "alias groups" } else { "variant groups" };
    win.set_ig_empty(
        if searching { format!("No {label} match “{}”.", s.search.trim()) } else { format!("No {label} yet. Click “New group” to make one.") }.into(),
    );
}

impl Env {
    fn with(&self, f: impl FnOnce(&Env, &SupervisorWindow)) {
        if let Some(win) = self.weak.upgrade() {
            f(self, &win);
        }
    }

    fn reload(&self, win: &SupervisorWindow) {
        load_rows(win, &self.ctx, &self.st);
    }

    fn first_page(&self, win: &SupervisorWindow) {
        self.st.lock().unwrap().pager = Pager::new(PAGE_SIZE);
        self.reload(win);
    }

    fn kind_changed(&self, win: &SupervisorWindow) {
        self.timer.stop();
        {
            let mut s = self.st.lock().unwrap();
            s.kind = if win.get_ig_kind_index() == 1 { GroupKind::Variant } else { GroupKind::Alias };
            s.search.clear();
        }
        win.set_ig_search("".into());
        win.set_ig_status("".into());
        self.first_page(win);
    }

    /// Search now (Enter, or the pause after typing): back to the first page.
    fn run_search(&self, win: &SupervisorWindow) {
        self.timer.stop();
        self.st.lock().unwrap().search = win.get_ig_search().trim().to_string();
        self.first_page(win);
    }

    /// Typing: search after a short pause, so a fast typist does not fire a search per letter.
    fn search_edited(&self) {
        let env = self.clone();
        self.timer.start(TimerMode::SingleShot, SEARCH_DELAY, move || env.with(|e, w| e.run_search(w)));
    }

    /// The Clear button: empty the search and reload from page 1.
    fn clear(&self, win: &SupervisorWindow) {
        self.timer.stop();
        win.set_ig_search("".into());
        win.set_ig_status("".into());
        self.st.lock().unwrap().search.clear();
        self.first_page(win);
    }

    /// Refresh: reload the page you are on (groups may have changed elsewhere).
    fn refresh(&self, win: &SupervisorWindow) {
        self.timer.stop();
        self.reload(win);
    }

    fn turn(&self, win: &SupervisorWindow, forward: bool) {
        {
            let mut s = self.st.lock().unwrap();
            if forward { s.pager.next() } else { s.pager.prev() }
        }
        self.reload(win);
    }

    fn row(&self, index: usize) -> Option<(GroupKind, ItemGroupRow)> {
        let s = self.st.lock().unwrap();
        s.rows.get(index).map(|r| (s.kind, r.clone()))
    }

    /// The Delete button: say exactly what will happen, then delete if the answer is yes.
    fn ask_delete(&self, win: &SupervisorWindow, index: usize) {
        let Some((kind, row)) = self.row(index) else { return };
        let preview = match self.ctx.products.preview_delete_item_group(kind, row.id) {
            Ok(p) => p,
            Err(e) => return status(win, false, &e.to_string()), // e.g. a mixed case is made of it
        };
        win.set_ig_status("".into());
        let env = self.clone();
        crate::groups::ask(
            win,
            &self.slot,
            &format!("Delete {} group", kind_word(kind)),
            &preview.question(),
            "Delete group",
            Box::new(move |win| match env.ctx.products.delete_item_group(kind, row.id) {
                Ok(done) => {
                    status(win, true, &format!("Deleted the {} group {}.", kind_word(kind), done.name));
                    env.reload(win);
                }
                Err(e) => status(win, false, &e.to_string()),
            }),
        );
    }

    // ───────────────────────────── the New / Edit form ─────────────────────────────

    fn kind(&self) -> GroupKind {
        self.st.lock().unwrap().kind
    }

    fn open_form(&self, win: &SupervisorWindow, group_id: Option<i64>) {
        let kind = self.kind();
        let detail = match group_id {
            Some(id) => match self.ctx.products.item_group_detail(kind, id) {
                Ok(Some(d)) => Some(d),
                Ok(None) => {
                    status(win, false, "That group no longer exists.");
                    return self.reload(win);
                }
                Err(e) => return status(win, false, &format!("Could not open the group: {e}")),
            },
            None => None,
        };
        let markups = self.ctx.products.groups().unwrap_or_default();
        let levels = self.ctx.products.discount_levels().unwrap_or_default();

        let mut markup_options = vec![SharedString::from("— None —")];
        markup_options.extend(markups.iter().map(|g| SharedString::from(format!("{}  ({:.0}%)", g.name, g.markup * 100.0))));
        let mut discount_options = vec![SharedString::from("— None —")];
        discount_options
            .extend(levels.iter().map(|l| SharedString::from(format!("{}  ({}% off, min qty {})", l.name, fmt_percent(l.percent), l.min_qty))));
        discount_options.push("Custom…".into());
        let custom = (discount_options.len() - 1) as i32;

        let mut f = Form::empty();
        f.kind = kind;
        f.group_id = group_id;
        f.markups = markups;
        f.levels = levels;
        win.set_gf_title(format!("{} {} group", if group_id.is_some() { "Edit" } else { "New" }, kind_word(kind)).into());
        win.set_gf_hint(form_hint(kind).into());
        win.set_gf_markup_options(ModelRc::new(VecModel::from(markup_options)));
        win.set_gf_discount_options(ModelRc::new(VecModel::from(discount_options)));
        win.set_gf_search("".into());
        win.set_gf_error("".into());
        let (mut d1, mut d2) = ((0, String::new(), String::new()), (0, String::new(), String::new()));
        match &detail {
            None => {
                win.set_gf_name("".into());
                win.set_gf_cost("".into());
                win.set_gf_markup_index(0);
                win.set_gf_price("0.00".into());
            }
            Some(d) => {
                win.set_gf_name(d.name.as_str().into());
                win.set_gf_cost(format!("{:.4}", d.cost).into());
                // the markup group all its products share, if they share exactly one
                let shared: BTreeSet<Option<i64>> = d.members.iter().map(|m| m.markup_group_id).collect();
                let index = match shared.iter().collect::<Vec<_>>().as_slice() {
                    [Some(id)] => f.markups.iter().position(|g| g.id == *id).map_or(0, |i| i + 1),
                    _ => 0,
                };
                win.set_gf_markup_index(index as i32);
                // show the stored price as it is: it is only worked out again when you change the cost or markup
                f.price_cents = d.price_cents;
                win.set_gf_price(format!("{:.2}", d.price_cents as f64 / 100.0).into());
                win.set_gf_price_hint("The price is calculated from the cost and the markup group.".into());
                f.initial = d.members.iter().map(|m| m.id).collect();
                f.ticked = f.initial.clone();
                f.product_markup = d.members.iter().map(|m| (m.id, m.markup_group_id)).collect();
                for (slot, out) in d.slots.iter().zip([&mut d1, &mut d2]) {
                    match *slot {
                        GroupSlot::Empty => {}
                        GroupSlot::Typed { qty, pct } => *out = (custom, qty.to_string(), fmt_percent(pct)),
                        GroupSlot::Level(id) => out.0 = f.levels.iter().position(|l| l.id == id).map_or(0, |i| i as i32 + 1),
                    }
                }
            }
        }
        win.set_gf_d1_index(d1.0);
        win.set_gf_d1_qty(d1.1.into());
        win.set_gf_d1_pct(d1.2.into());
        win.set_gf_d2_index(d2.0);
        win.set_gf_d2_qty(d2.1.into());
        win.set_gf_d2_pct(d2.2.into());
        f.last_cost = win.get_gf_cost().to_string();
        f.last_markup = win.get_gf_markup_index();
        *self.form.borrow_mut() = f;
        if group_id.is_none() {
            self.recalc_price(win);
        }
        self.reload_products(win);
        win.set_gf_open(true);
    }

    /// Cost × (1 + markup), to the cent, and the line that shows the working.
    fn recalc_price(&self, win: &SupervisorWindow) {
        let cost = match parse_group_cost(&win.get_gf_cost()) {
            Ok(c) => c,
            Err(e) => return win.set_gf_price_hint(e.into()),
        };
        let index = win.get_gf_markup_index();
        let markup = usize::try_from(index - 1).ok().and_then(|i| self.form.borrow().markups.get(i).map(|g| g.markup));
        let price = markup_price(cost, markup.unwrap_or(0.0));
        self.form.borrow_mut().price_cents = (price * 100.0).round() as i64;
        win.set_gf_price(format!("{price:.2}").into());
        win.set_gf_price_hint(price_working(cost, markup.map(|m| m * 100.0)).into());
    }

    /// Cost, markup group or a discount was edited. The price is worked out again only when the cost
    /// or the markup group changed, so a stored price survives editing a discount.
    fn changed(&self, win: &SupervisorWindow) {
        let (cost, markup) = (win.get_gf_cost().to_string(), win.get_gf_markup_index());
        let (cost_changed, markup_changed) = {
            let f = self.form.borrow();
            (f.last_cost != cost, f.last_markup != markup)
        };
        if markup_changed {
            self.form.borrow_mut().markup_touched = true; // from now on it is the person's choice
        }
        if cost_changed || markup_changed {
            {
                let mut f = self.form.borrow_mut();
                f.last_cost = cost;
                f.last_markup = markup;
            }
            self.recalc_price(win);
        }
    }

    /// Until the person picks one, use the markup group the ticked products share (new groups only).
    fn suggest_markup(&self, win: &SupervisorWindow) {
        let index = {
            let f = self.form.borrow();
            if f.markup_touched || f.group_id.is_some() {
                return;
            }
            let ids: BTreeSet<Option<i64>> = f.ticked.iter().map(|id| f.product_markup.get(id).copied().flatten()).collect();
            match ids.iter().collect::<Vec<_>>().as_slice() {
                [Some(id)] => f.markups.iter().position(|g| g.id == *id).map(|i| i as i32 + 1),
                _ => None,
            }
        };
        if let Some(i) = index {
            if i != win.get_gf_markup_index() {
                win.set_gf_markup_index(i);
                self.form.borrow_mut().last_markup = i; // chosen for them, not by them
                self.recalc_price(win);
            }
        }
    }

    fn reload_products(&self, win: &SupervisorWindow) {
        let (kind, group_id) = {
            let f = self.form.borrow();
            (f.kind, f.group_id)
        };
        let search = win.get_gf_search().to_string();
        let mut rows = match self.ctx.products.groupable_products(kind, group_id, &search, LIST_LIMIT + 1) {
            Ok(r) => r,
            Err(e) => return win.set_gf_error(format!("Could not list the products: {e}").into()),
        };
        let more = rows.len() > LIST_LIMIT as usize;
        rows.truncate(LIST_LIMIT as usize);
        {
            let mut f = self.form.borrow_mut();
            for r in &rows {
                f.product_markup.entry(r.id).or_insert(r.markup_group_id);
            }
            f.shown = rows;
            f.more = more;
        }
        self.show_products(win);
    }

    fn show_products(&self, win: &SupervisorWindow) {
        let f = self.form.borrow();
        let rows: Vec<GroupFormRow> = f
            .shown
            .iter()
            .map(|r| GroupFormRow {
                ticked: f.ticked.contains(&r.id),
                text: format!("{}   ·   {}", r.name, r.barcode).into(),
                stock: pos_core::fmt_qty(r.stock).into(),
                now_in: r.other.as_ref().map(|(k, _, name)| format!("{} group {name}", kind_word(*k))).unwrap_or_default().into(),
            })
            .collect();
        win.set_gf_rows(ModelRc::new(VecModel::from(rows)));
        let (add, remove) = (f.ticked.difference(&f.initial).count(), f.initial.difference(&f.ticked).count());
        let n = f.ticked.len();
        let mut bits = vec![format!("{n} product{} in the group", if n == 1 { "" } else { "s" })];
        if add > 0 {
            bits.push(format!("{add} to add"));
        }
        if remove > 0 {
            bits.push(format!("{remove} to take out"));
        }
        if f.more {
            bits.push(format!("showing the first {LIST_LIMIT}: search to narrow the list"));
        }
        win.set_gf_count(bits.join("  ·  ").into());
    }

    /// A row was clicked. A product that sits in another group is only moved after the person says so.
    fn toggle(&self, win: &SupervisorWindow, index: usize, on: bool) {
        let Some(row) = self.form.borrow().shown.get(index).cloned() else { return };
        if !on {
            {
                let mut f = self.form.borrow_mut();
                f.ticked.remove(&row.id);
                f.moves.remove(&row.id);
            }
            return self.show_products(win);
        }
        let (kind, already_member) = {
            let f = self.form.borrow();
            (f.kind, f.initial.contains(&row.id))
        };
        match (&row.other, already_member) {
            (Some((other_kind, _, other_name)), false) => {
                let env = self.clone();
                let id = row.id;
                crate::groups::ask(
                    win,
                    &self.slot,
                    "Move to this group?",
                    &move_question(&row.name, *other_kind, other_name),
                    "Move it here",
                    Box::new(move |win| {
                        {
                            let mut f = env.form.borrow_mut();
                            f.moves.insert(id);
                            f.ticked.insert(id);
                        }
                        let _ = kind;
                        env.suggest_markup(win);
                        env.show_products(win);
                    }),
                );
            }
            _ => {
                self.form.borrow_mut().ticked.insert(row.id);
                self.suggest_markup(win);
                self.show_products(win);
            }
        }
    }

    fn read_slot(&self, n: u8, index: i32, qty: &str, pct: &str) -> Result<GroupSlot, String> {
        let f = self.form.borrow();
        let custom = f.levels.len() as i32 + 1;
        if index <= 0 {
            return Ok(GroupSlot::Empty);
        }
        if index == custom {
            let bad = || format!("Discount {n}: type a quantity of 1 or more and a percent between 0 and 100.");
            let q: i64 = qty.trim().parse().map_err(|_| bad())?;
            let p: f64 = pct.trim().trim_end_matches('%').replace(',', ".").parse().map_err(|_| bad())?;
            return Ok(GroupSlot::Typed { qty: q, pct: p });
        }
        f.levels.get(index as usize - 1).map(|l| GroupSlot::Level(l.id)).ok_or_else(|| format!("Discount {n}: that level no longer exists."))
    }

    fn save_form(&self, win: &SupervisorWindow) {
        win.set_gf_error("".into());
        let fail = |msg: String| win.set_gf_error(msg.into());
        let cost = match parse_group_cost(&win.get_gf_cost()) {
            Ok(c) => c,
            Err(e) => return fail(e),
        };
        let slots = match (
            self.read_slot(1, win.get_gf_d1_index(), &win.get_gf_d1_qty(), &win.get_gf_d1_pct()),
            self.read_slot(2, win.get_gf_d2_index(), &win.get_gf_d2_qty(), &win.get_gf_d2_pct()),
        ) {
            (Ok(a), Ok(b)) => [Some(a), Some(b)],
            (Err(e), _) | (_, Err(e)) => return fail(e),
        };
        let (kind, group_id, add, remove, moves, price_cents, ticked, product_markup) = {
            let f = self.form.borrow();
            let add: Vec<i64> = f.ticked.difference(&f.initial).copied().collect();
            let remove: Vec<i64> = f.initial.difference(&f.ticked).copied().collect();
            let moves: Vec<i64> = f.moves.iter().copied().filter(|m| add.contains(m)).collect();
            (f.kind, f.group_id, add, remove, moves, f.price_cents, f.ticked.clone(), f.product_markup.clone())
        };
        let markup = usize::try_from(win.get_gf_markup_index() - 1).ok().and_then(|i| self.form.borrow().markups.get(i).cloned());
        let save = GroupSave {
            id: group_id,
            name: win.get_gf_name().to_string(),
            cost,
            price_cents,
            slots,
            add: add.clone(),
            moves: moves.clone(),
            remove: remove.clone(),
            markup_group_id: markup.as_ref().map(|g| g.id),
            adjusted_by: Some(self.user_id),
        };
        let notes = match self.ctx.products.item_group_notes(kind, group_id, &add, &moves, &remove) {
            Ok(n) => n,
            Err(e) => return fail(e.to_string()),
        };
        let markup_note = markup.as_ref().map(|g| {
            let changing = ticked.iter().filter(|id| product_markup.get(id).copied().flatten() != Some(g.id)).count();
            (g.name.clone(), changing)
        });
        let text = save_confirm_text(&notes, markup_note.as_ref().map(|(n, c)| (n.as_str(), *c)));
        let env = self.clone();
        if text.is_empty() {
            return env.do_save(win, kind, save);
        }
        let name = win.get_gf_name().trim().to_uppercase();
        crate::groups::ask(
            win,
            &self.slot,
            "Save group",
            &format!("Save the {} group {name}?\n\n{text}", kind_word(kind)),
            "Save group",
            Box::new(move |win| env.do_save(win, kind, save)),
        );
    }

    fn do_save(&self, win: &SupervisorWindow, kind: GroupKind, save: GroupSave) {
        match self.ctx.products.save_item_group(kind, &save, case_profit_pct(&self.ctx)) {
            Ok(done) => {
                win.set_gf_open(false);
                status(win, true, &saved_summary(kind, &done));
                self.reload(win);
            }
            // the form stays open with what was typed, so nothing is lost
            Err(e) => win.set_gf_error(e.to_string().into()),
        }
    }
}

/// Connects the page and its form to storage.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, slot: ConfirmSlot, user_id: i64) -> Page {
    let env = Env {
        weak: win.as_weak(),
        ctx,
        st: Arc::new(Mutex::new(State { kind: GroupKind::Alias, search: String::new(), pager: Pager::new(PAGE_SIZE), token: 0, rows: Vec::new() })),
        slot,
        user_id,
        form: Rc::new(RefCell::new(Form::empty())),
        timer: Rc::new(Timer::default()),
    };
    let e = env.clone();
    win.on_ig_kind_changed(move || e.with(|e, w| e.kind_changed(w)));
    let e = env.clone();
    win.on_ig_search_submitted(move || e.with(|e, w| e.run_search(w)));
    let e = env.clone();
    win.on_ig_search_edited(move || e.search_edited());
    let e = env.clone();
    win.on_ig_search_cleared(move || e.with(|e, w| e.clear(w)));
    let e = env.clone();
    win.on_ig_refresh(move || e.with(|e, w| e.refresh(w)));
    let e = env.clone();
    win.on_ig_prev(move || e.with(|e, w| e.turn(w, false)));
    let e = env.clone();
    win.on_ig_next(move || e.with(|e, w| e.turn(w, true)));
    let e = env.clone();
    win.on_ig_delete(move |i| e.with(|e, w| e.ask_delete(w, i.max(0) as usize)));
    let e = env.clone();
    win.on_ig_new(move || e.with(|e, w| e.open_form(w, None)));
    let e = env.clone();
    win.on_ig_edit(move |i| {
        e.with(|e, w| {
            if let Some((_, row)) = e.row(i.max(0) as usize) {
                e.open_form(w, Some(row.id));
            }
        })
    });
    // the form
    let e = env.clone();
    win.on_gf_changed(move || e.with(|e, w| e.changed(w)));
    let e = env.clone();
    win.on_gf_search_changed(move || e.with(|e, w| e.reload_products(w)));
    let e = env.clone();
    win.on_gf_toggle(move |i, on| e.with(|e, w| e.toggle(w, i.max(0) as usize, on)));
    let e = env.clone();
    win.on_gf_save(move || e.with(|e, w| e.save_form(w)));
    win.on_gf_cancel({
        let weak = win.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.set_gf_open(false);
            }
        }
    });
    Page(env)
}
