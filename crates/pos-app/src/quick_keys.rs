//! Inventory > Quick Keys: the cashier's F1 to F8 keys. Each key holds one product, picked from
//! a search; Save writes all eight at once. Only the product id is stored, so names and prices
//! are looked up live. The rules live in `pos_core::quick_keys`.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    build_views, format_money, ConfigRepository, ProductQuery, ProductRepository, QuickKeyProduct, QuickKeyRepository,
    QuickKeyView, QUICK_KEY_SLOTS,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{supervisor::Ctx, QuickKeyRowData, SupervisorWindow};

/// Results shown in the picker (the search narrows them).
const PICK_LIMIT: u32 = 40;

struct State {
    /// What is stored now (to tell whether there is anything to save).
    saved: Vec<Option<i64>>,
    keys: Vec<QuickKeyView>,
    /// The key whose picker is open.
    picking: Option<usize>,
    shown: Vec<QuickKeyProduct>,
    symbol: String,
}

impl State {
    fn ids(&self) -> Vec<Option<i64>> {
        self.keys.iter().map(QuickKeyView::product_id).collect()
    }
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    st: Rc<RefCell<State>>,
}

/// Handle the window keeps to (re)open the page and to ask about unsaved changes.
#[derive(Clone)]
pub struct Page(Env);

impl Page {
    pub fn load(&self, win: &SupervisorWindow) {
        self.0.load(win);
    }

    pub fn is_dirty(&self) -> bool {
        let s = self.0.st.borrow();
        s.ids() != s.saved
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    win.set_qk_status_ok(ok);
    win.set_qk_status(text.into());
}

impl Env {
    fn with(&self, f: impl FnOnce(&Env, &SupervisorWindow)) {
        if let Some(win) = self.weak.upgrade() {
            f(self, &win);
        }
    }

    fn load(&self, win: &SupervisorWindow) {
        let symbol = self
            .ctx
            .config
            .get("currency_symbol")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "$".into());
        let ids = match self.ctx.config.quick_key_ids() {
            Ok(ids) => ids,
            Err(e) => {
                status(win, false, &format!("Could not read the quick keys: {e}"));
                vec![None; QUICK_KEY_SLOTS]
            }
        };
        let products = self.ctx.products.clone();
        let keys = build_views(&ids, |id| {
            products
                .get(id)
                .ok()
                .flatten()
                .map(|p| QuickKeyProduct { id: p.id, name: p.name, barcode: p.barcode, price_cents: p.price_cents })
        });
        {
            let mut s = self.st.borrow_mut();
            *s = State { saved: ids, keys, picking: None, shown: Vec::new(), symbol };
        }
        win.set_qk_chooser_title("".into());
        if win.get_qk_status().is_empty() {
            status(win, true, "");
        }
        self.show(win);
    }

    fn show(&self, win: &SupervisorWindow) {
        let s = self.st.borrow();
        let rows: Vec<QuickKeyRowData> = s
            .keys
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let slot: SharedString = format!("F{}", i + 1).into();
                match k {
                    QuickKeyView::Empty => QuickKeyRowData { slot, name: "".into(), detail: "".into(), price: "".into(), state: 0 },
                    QuickKeyView::Product(p) => QuickKeyRowData {
                        slot,
                        name: p.name.as_str().into(),
                        detail: p.barcode.as_str().into(),
                        price: format_money(p.price_cents, &s.symbol).into(),
                        state: 1,
                    },
                    QuickKeyView::Missing(_) => QuickKeyRowData {
                        slot,
                        name: "".into(),
                        detail: "This product no longer exists (it was deleted). Clear this key or pick another.".into(),
                        price: "".into(),
                        state: 2,
                    },
                }
            })
            .collect();
        win.set_qk_keys(ModelRc::new(VecModel::from(rows)));
        win.set_qk_dirty(s.ids() != s.saved);
    }

    fn set_key(&self, win: &SupervisorWindow, slot: usize, view: QuickKeyView) {
        if let Some(k) = self.st.borrow_mut().keys.get_mut(slot) {
            *k = view;
        }
        status(win, true, "");
        self.show(win);
    }

    // ── picker ──

    fn pick(&self, win: &SupervisorWindow, slot: usize) {
        if slot >= QUICK_KEY_SLOTS {
            return;
        }
        let current = match self.st.borrow().keys.get(slot) {
            Some(QuickKeyView::Product(p)) => p.name.clone(),
            _ => String::new(),
        };
        self.st.borrow_mut().picking = Some(slot);
        win.set_qk_chooser_search("".into());
        win.set_qk_chooser_current(current.into());
        self.refilter(win, "");
        win.set_qk_chooser_title(format!("Choose the product for F{}", slot + 1).into()); // set last: opens it
    }

    fn refilter(&self, win: &SupervisorWindow, text: &str) {
        // Any sellable product, cases and flavours included.
        let found = self.ctx.products.list(&ProductQuery { search: text.trim().to_string(), limit: PICK_LIMIT, offset: 0 });
        let shown: Vec<QuickKeyProduct> = match found {
            Ok(page) => page
                .rows
                .into_iter()
                .map(|r| QuickKeyProduct { id: r.id, name: r.name, barcode: r.barcode, price_cents: r.price_cents })
                .collect(),
            Err(e) => {
                status(win, false, &format!("Could not search the products: {e}"));
                Vec::new()
            }
        };
        let symbol = self.st.borrow().symbol.clone();
        let items: Vec<SharedString> = shown
            .iter()
            .map(|p| SharedString::from(format!("{}  ·  {}  ·  {}", p.name, p.barcode, format_money(p.price_cents, &symbol))))
            .collect();
        self.st.borrow_mut().shown = shown;
        win.set_qk_chooser_items(ModelRc::new(VecModel::from(items)));
    }

    fn close_picker(&self, win: &SupervisorWindow) {
        self.st.borrow_mut().picking = None;
        win.set_qk_chooser_title("".into());
    }

    fn picked(&self, win: &SupervisorWindow, index: usize) {
        let (slot, product) = {
            let s = self.st.borrow();
            (s.picking, s.shown.get(index).cloned())
        };
        if let (Some(slot), Some(p)) = (slot, product) {
            self.close_picker(win);
            self.set_key(win, slot, QuickKeyView::Product(p));
        }
    }

    /// Enter in the search box: take the only match.
    fn submitted(&self, win: &SupervisorWindow) {
        if self.st.borrow().shown.len() == 1 {
            self.picked(win, 0);
        }
    }

    fn none(&self, win: &SupervisorWindow) {
        let slot = self.st.borrow().picking;
        self.close_picker(win);
        if let Some(slot) = slot {
            self.set_key(win, slot, QuickKeyView::Empty);
        }
    }

    // ── save ──

    fn save(&self, win: &SupervisorWindow) {
        let ids = self.st.borrow().ids();
        match self.ctx.config.save_quick_key_ids(&ids) {
            Ok(()) => {
                self.st.borrow_mut().saved = ids;
                status(win, true, "Quick keys saved.");
                win.set_qk_dirty(false);
            }
            Err(e) => status(win, false, &format!("Could not save the quick keys: {e}")),
        }
    }
}

/// Connects the page and its picker to storage and returns the handle the window uses.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>) -> Page {
    let env = Env {
        weak: win.as_weak(),
        ctx,
        st: Rc::new(RefCell::new(State { saved: vec![None; QUICK_KEY_SLOTS], keys: vec![QuickKeyView::Empty; QUICK_KEY_SLOTS], picking: None, shown: Vec::new(), symbol: "$".into() })),
    };

    let e = env.clone();
    win.on_qk_pick(move |i| e.with(|e, w| e.pick(w, i.max(0) as usize)));
    let e = env.clone();
    win.on_qk_clear(move |i| e.with(|e, w| e.set_key(w, i.max(0) as usize, QuickKeyView::Empty)));
    let e = env.clone();
    win.on_qk_save(move || e.with(|e, w| e.save(w)));
    let e = env.clone();
    win.on_qk_chooser_searched(move |t| e.with(|e, w| e.refilter(w, &t)));
    let e = env.clone();
    win.on_qk_chooser_submitted(move || e.with(|e, w| e.submitted(w)));
    let e = env.clone();
    win.on_qk_chooser_picked(move |i| e.with(|e, w| e.picked(w, i.max(0) as usize)));
    let e = env.clone();
    win.on_qk_chooser_none(move || e.with(|e, w| e.none(w)));
    let e = env.clone();
    win.on_qk_chooser_cancelled(move || e.with(|e, w| e.close_picker(w)));

    Page(env)
}
