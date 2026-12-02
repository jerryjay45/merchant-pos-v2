//! Inventory > Alias & Variant Groups: lists the groups the product dialog creates and deletes the
//! ones nobody wants. Loaded one page at a time on a background thread (a late answer to an old
//! request is dropped), like the other lists. What a delete does to the products is decided in
//! `pos_core::catalog` / `pos_db`; the page only asks, with the real numbers, before it deletes.

use std::sync::{Arc, Mutex};

use pos_core::{format_money, CatalogRepository, ConfigRepository, GroupKind, ItemGroupRow, ListQuery, Pager};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{groups::ConfirmSlot, supervisor::Ctx, ItemGroupRowData, SupervisorWindow};

const PAGE_SIZE: u32 = 20;

struct State {
    kind: GroupKind,
    search: String,
    pager: Pager,
    token: u64,
    rows: Vec<ItemGroupRow>,
}

type Shared = Arc<Mutex<State>>;

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    st: Shared,
    slot: ConfirmSlot,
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
        win.set_ig_kind_index(0);
        win.set_ig_search("".into());
        win.set_ig_status("".into());
        load_rows(win, &self.0.ctx, &self.0.st);
    }
}

fn kind_words(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "alias",
        GroupKind::Variant => "variant",
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    win.set_ig_status_ok(ok);
    win.set_ig_status(text.into());
}

fn symbol(ctx: &Ctx) -> String {
    ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into())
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
                        drop(s); // the list got shorter: fetch the last page that still exists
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
            members: if g.members == 0 { "none".to_string() } else { g.members.to_string() }.into(),
            cost: format_money(g.cost_cents, symbol).into(),
            price: format_money(g.price_cents, symbol).into(),
            stock: g.stock.map(|n| pos_core::stock_text(n, 0)).unwrap_or_default().into(),
        })
        .collect();
    let shown = rows.len();
    win.set_ig_rows(ModelRc::new(VecModel::from(rows)));
    win.set_ig_range(s.pager.range_label_of(shown, "group", "groups").into());
    win.set_ig_can_prev(s.pager.has_prev());
    win.set_ig_can_next(s.pager.has_next());
    let what = kind_words(s.kind);
    win.set_ig_empty(
        if s.search.trim().is_empty() {
            format!("No {what} groups yet. They are created in the product dialog, from the {} Group box.", if s.kind == GroupKind::Alias { "Alias" } else { "Variant" })
        } else {
            format!("No {what} groups match “{}”.", s.search.trim())
        }
        .into(),
    );
}

impl Env {
    fn with(&self, f: impl FnOnce(&Env, &SupervisorWindow)) {
        if let Some(win) = self.weak.upgrade() {
            f(self, &win);
        }
    }

    fn reload_from_start(&self, win: &SupervisorWindow) {
        self.st.lock().unwrap().pager = Pager::new(PAGE_SIZE);
        load_rows(win, &self.ctx, &self.st);
    }

    fn kind_changed(&self, win: &SupervisorWindow) {
        {
            let mut s = self.st.lock().unwrap();
            s.kind = if win.get_ig_kind_index() == 1 { GroupKind::Variant } else { GroupKind::Alias };
            s.search.clear();
        }
        win.set_ig_search("".into());
        win.set_ig_status("".into());
        self.reload_from_start(win);
    }

    fn search(&self, win: &SupervisorWindow, text: &str) {
        self.st.lock().unwrap().search = text.trim().to_string();
        self.reload_from_start(win);
    }

    fn turn(&self, win: &SupervisorWindow, forward: bool) {
        {
            let mut s = self.st.lock().unwrap();
            if forward { s.pager.next() } else { s.pager.prev() }
        }
        load_rows(win, &self.ctx, &self.st);
    }

    /// The Delete button: say exactly what will happen, then delete if the answer is yes.
    fn ask_delete(&self, win: &SupervisorWindow, index: usize) {
        let (kind, row) = {
            let s = self.st.lock().unwrap();
            match s.rows.get(index) {
                Some(r) => (s.kind, r.clone()),
                None => return,
            }
        };
        let preview = match self.ctx.products.preview_delete_item_group(kind, row.id) {
            Ok(p) => p,
            Err(e) => return status(win, false, &e.to_string()), // e.g. a mixed case is made of it
        };
        win.set_ig_status("".into());
        let env = self.clone();
        let symbol = symbol(&self.ctx);
        crate::groups::ask(
            win,
            &self.slot,
            "Delete group",
            &preview.question(&symbol),
            "Delete group",
            Box::new(move |win| match env.ctx.products.delete_item_group(kind, row.id) {
                Ok(done) => {
                    let n = done.member_count;
                    status(
                        win,
                        true,
                        &format!(
                            "Deleted the {} group {}.{}",
                            kind_words(kind),
                            done.name,
                            if n == 0 { String::new() } else { format!(" {n} product{} now stand{} alone.", if n == 1 { "" } else { "s" }, if n == 1 { "s" } else { "" }) }
                        ),
                    );
                    load_rows(win, &env.ctx, &env.st);
                }
                Err(e) => status(win, false, &e.to_string()),
            }),
        );
    }
}

/// Connects the page to storage.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, slot: ConfirmSlot) -> Page {
    let env = Env {
        weak: win.as_weak(),
        ctx,
        st: Arc::new(Mutex::new(State { kind: GroupKind::Alias, search: String::new(), pager: Pager::new(PAGE_SIZE), token: 0, rows: Vec::new() })),
        slot,
    };
    let e = env.clone();
    win.on_ig_kind_changed(move || e.with(|e, w| e.kind_changed(w)));
    let e = env.clone();
    win.on_ig_search_submitted(move || e.with(|e, w| e.search(w, &w.get_ig_search())));
    let e = env.clone();
    win.on_ig_search_cleared(move || {
        e.with(|e, w| {
            w.set_ig_search("".into());
            e.search(w, "");
        })
    });
    let e = env.clone();
    win.on_ig_prev(move || e.with(|e, w| e.turn(w, false)));
    let e = env.clone();
    win.on_ig_next(move || e.with(|e, w| e.turn(w, true)));
    let e = env.clone();
    win.on_ig_delete(move |i| e.with(|e, w| e.ask_delete(w, i.max(0) as usize)));
    Page(env)
}
