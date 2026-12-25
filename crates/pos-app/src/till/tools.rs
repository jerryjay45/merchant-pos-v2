//! Misc Item, Price Check and Remove Items.

use pos_core::{
    case_breakdown, fmt_qty, format_money, parse_decimal_qty, stock_words, ProductRepository, SearchMode, SellItem, StockRepository,
    TillRepository,
};
use slint::{Model, ModelRc, SharedString, VecModel};

use super::Env;
use crate::{PickLine, TillWindow};

impl Env {
    pub(super) fn close_tool(&self, win: &TillWindow) {
        win.set_remove_pass("".into()); // never leave a password behind
        win.set_tool("".into());
        win.invoke_focus_search();
    }

    // ── misc item ──

    pub(super) fn open_misc(&self, win: &TillWindow) {
        win.set_misc_desc("".into());
        win.set_misc_qty("1".into());
        win.set_misc_price("".into());
        win.set_misc_gct(true);
        win.set_misc_error("".into());
        self.misc_preview(win);
        win.set_tool("misc".into());
    }

    /// (description, price in cents, quantity), when all three are usable.
    fn misc_typed(win: &TillWindow) -> Option<(String, i64, f64)> {
        let desc = win.get_misc_desc().trim().to_string();
        let price = win.get_misc_price().trim().replace([',', '$'], "").parse::<f64>().ok()?;
        let qty = parse_decimal_qty(&win.get_misc_qty())?;
        let usable = !desc.is_empty() && price.is_finite() && (0.0..=999_999.0).contains(&price) && qty > 0.0 && qty <= 9999.0;
        usable.then(|| (desc, pos_core::to_cents(price), pos_core::clean_qty(qty)))
    }

    fn misc_item(&self, desc: &str, price: i64, gct: bool) -> SellItem {
        // below zero: not a product, and never merged with one
        SellItem {
            id: -1,
            barcode: "MISC".into(),
            name: format!("[Misc] {desc}"),
            price_cents: price,
            gct,
            unit: String::new(),
            is_case: false,
            pack_label: String::new(),
            discounts: Default::default(),
            sell_stock: f64::MAX,
        }
    }

    pub(super) fn misc_preview(&self, win: &TillWindow) {
        win.set_misc_error("".into());
        let typed = Self::misc_typed(win);
        win.set_misc_ready(typed.is_some());
        let text = match typed {
            Some((desc, price, qty)) => {
                let t = self.till.borrow();
                let line = pos_core::CartLine { item: self.misc_item(&desc, price, win.get_misc_gct()), qty };
                let a = line.amounts(t.gct_rate, &t.levels, &super::today());
                let gct = if a.gct > 0 { format!(" + GCT {}", format_money(a.gct, &t.symbol)) } else { String::new() };
                format!("{desc}  \u{d7}{}  @  {}{gct}  =  {}", fmt_qty(qty), format_money(price, &t.symbol), format_money(a.total, &t.symbol))
            }
            None => "Enter a description, a quantity and a price.".into(),
        };
        win.set_misc_preview(text.into());
    }

    pub(super) fn misc_add(&self, win: &TillWindow) {
        if win.get_tool() != "misc" {
            return;
        }
        let Some((desc, price, qty)) = Self::misc_typed(win) else {
            return win.set_misc_error("Check the description, quantity and price.".into());
        };
        let mut item = self.misc_item(&desc, price, win.get_misc_gct());
        {
            let mut t = self.till.borrow_mut();
            let active = t.active;
            let lines = &t.carts[active].lines;
            // the same description at the same price adds to its line
            let same = lines.iter().find(|l| l.item.id < 0 && l.item.name == item.name && l.item.price_cents == price && l.item.gct == item.gct);
            item.id = match same {
                Some(l) => l.item.id,
                None => lines.iter().map(|l| l.item.id).min().unwrap_or(0).min(0) - 1,
            };
            t.carts[active].add(item, qty);
        }
        self.close_tool(win);
        self.show(win);
    }

    // ── price check ──

    pub(super) fn open_price(&self, win: &TillWindow) {
        win.set_price_search("".into());
        self.price_clear(win);
        win.set_tool("price".into());
    }

    fn price_clear(&self, win: &TillWindow) {
        self.till.borrow_mut().checked = None;
        self.till.borrow_mut().price_found.clear();
        win.set_price_results(ModelRc::default());
        win.set_price_selected(0);
        win.set_price_name("".into());
        win.set_price_message("".into());
    }

    pub(super) fn price_edited(&self, win: &TillWindow) {
        self.price_clear(win);
        let text = win.get_price_search();
        let text = pos_core::clean_scan(&text);
        if text.is_empty() {
            return;
        }
        let (exact, mut found) = match self.ctx.products.till_search(text, SearchMode::Hybrid, 15) {
            Ok(r) => r,
            Err(e) => return win.set_price_message(format!("Could not search: {e}").into()),
        };
        if let Some(item) = exact {
            return self.price_show(win, item);
        }
        match found.len() {
            0 => win.set_price_message("Product not found".into()),
            1 => self.price_show(win, found.remove(0)),
            _ => {
                let symbol = self.till.borrow().symbol.clone();
                let rows: Vec<SharedString> = found
                    .iter()
                    .map(|p| format!("{}  \u{2014}  {}", p.line_name(), format_money(p.price_cents, &symbol)).into())
                    .collect();
                win.set_price_results(ModelRc::new(VecModel::from(rows)));
                self.till.borrow_mut().price_found = found;
            }
        }
    }

    pub(super) fn price_move(&self, win: &TillWindow, step: i32) {
        let count = win.get_price_results().row_count() as i32;
        if count > 0 {
            win.set_price_selected((win.get_price_selected() + step).clamp(0, count - 1));
        }
    }

    pub(super) fn price_pick(&self, win: &TillWindow, i: i32) {
        let item = self.till.borrow().price_found.get(i as usize).cloned();
        if let Some(item) = item {
            self.price_show(win, item);
        }
    }

    fn price_show(&self, win: &TillWindow, item: SellItem) {
        let (symbol, rate) = {
            let t = self.till.borrow();
            (t.symbol.clone(), t.gct_rate)
        };
        let money = |c| format_money(c, &symbol);
        let per = if item.unit.is_empty() { String::new() } else { format!(" / {}", item.unit) };
        let gct = if item.gct {
            let tax = (item.price_cents as f64 * rate).round() as i64;
            format!("GCT ({:.1}%): {}  \u{b7}  Total incl. tax: {}", rate * 100.0, money(tax), money(item.price_cents + tax))
        } else {
            "No GCT applicable".into()
        };
        let stock = match self.ctx.products.stock_of(item.id) {
            Ok(Some(row)) => match row.case {
                // a case is counted in what is inside it
                Some(case) => format!("Stock: {} full cases of {}", fmt_qty(item.sell_stock), stock_words(case.size, "")),
                None => {
                    let cases: String = row.sizes.iter().map(|s| case_breakdown(row.stock, *s, &row.unit, true)).filter(|b| !b.is_empty()).map(|b| format!("  \u{b7}  {b}")).collect();
                    format!("Stock: {}{cases}", stock_words(row.stock, &row.unit))
                }
            },
            _ => String::new(),
        };
        let margin = match self.ctx.products.get(item.id) {
            Ok(Some(p)) if p.cost_cents > 0 => {
                let margin = item.price_cents - p.cost_cents;
                format!("Cost: {}  \u{b7}  Margin: {} ({:.1}%)", money(p.cost_cents), money(margin), margin as f64 * 100.0 / p.cost_cents as f64)
            }
            _ => String::new(),
        };
        win.set_price_results(ModelRc::default());
        win.set_price_name(item.line_name().into());
        win.set_price_price(format!("{}{per}", money(item.price_cents)).into());
        win.set_price_gct(gct.into());
        win.set_price_stock(stock.into());
        win.set_price_margin(margin.into());
        let mut t = self.till.borrow_mut();
        t.price_found.clear();
        t.checked = Some(item);
    }

    pub(super) fn price_add(&self, win: &TillWindow) {
        let item = self.till.borrow().checked.clone();
        if let Some(item) = item {
            self.close_tool(win);
            win.set_qty("1".into());
            self.add(win, item);
        }
    }

    // ── remove items ──

    pub(super) fn open_remove(&self, win: &TillWindow) {
        let lines: Vec<PickLine> = {
            let t = self.till.borrow();
            let today = super::today();
            t.carts[t.active]
                .lines
                .iter()
                .map(|l| PickLine {
                    name: l.item.line_name().into(),
                    qty: fmt_qty(l.qty).into(),
                    total: format_money(l.amounts(t.gct_rate, &t.levels, &today).total, &t.symbol).into(),
                    checked: true, // as in Python: untick what stays
                })
                .collect()
        };
        if lines.is_empty() {
            return;
        }
        win.set_remove_needs_approval(self.till.borrow().remove_auth);
        win.set_remove_lines(ModelRc::new(VecModel::from(lines)));
        win.set_remove_user("".into());
        win.set_remove_pass("".into());
        win.set_remove_error("".into());
        self.remove_summary(win);
        win.set_tool("remove".into());
    }

    fn remove_summary(&self, win: &TillWindow) {
        let lines = win.get_remove_lines();
        let picked = lines.iter().filter(|l| l.checked).count();
        win.set_remove_summary(format!("{picked} of {} lines selected", lines.row_count()).into());
    }

    pub(super) fn remove_toggle(&self, win: &TillWindow, i: i32) {
        let lines = win.get_remove_lines();
        if let Some(mut line) = lines.row_data(i as usize) {
            line.checked = !line.checked;
            lines.set_row_data(i as usize, line);
            win.set_remove_error("".into());
            self.remove_summary(win);
        }
    }

    pub(super) fn remove_confirm(&self, win: &TillWindow) {
        if win.get_tool() != "remove" {
            return;
        }
        let picked: Vec<usize> = win.get_remove_lines().iter().enumerate().filter(|(_, l)| l.checked).map(|(i, _)| i).collect();
        if picked.is_empty() {
            return win.set_remove_error("Select at least one item.".into());
        }
        if self.till.borrow().remove_auth && !self.approves(&win.get_remove_user(), &win.get_remove_pass()) {
            win.set_remove_pass("".into());
            return win.set_remove_error("That isn't a supervisor or manager sign-in.".into());
        }
        {
            let mut t = self.till.borrow_mut();
            let active = t.active;
            // from the bottom up, so the numbers above stay right
            for i in picked.into_iter().rev() {
                if i < t.carts[active].lines.len() {
                    t.carts[active].lines.remove(i);
                }
            }
        }
        self.close_tool(win);
        self.show(win);
    }
}
