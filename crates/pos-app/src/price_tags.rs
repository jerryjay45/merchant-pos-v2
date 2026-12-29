//! Inventory > Price Tags: pick products and copies, preview the label, save the sheets as a PDF.
//! The layout is `pos_core::labels`, the same one the PDF is drawn from.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use pos_core::{
    format_money,
    labels::{discount_tiers, draw_label, Font, LabelOptions, LabelProduct, Measure, Op, Paper},
    ConfigRepository, ProductRepository, SellItem, TillRepository,
};
use pos_print::pages::print_labels;
use pos_print::labels::{default_path, save_pdf, Fonts};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{dialogs, supervisor::Ctx, SupervisorWindow, TagRow, TagState, TagText};

const PER_PAGE: i64 = 50;
const MOST_COPIES: u32 = 999;

#[derive(Default)]
struct State {
    page: i64,
    listed: Vec<SellItem>,
    /// (product, copies) in the order they were ticked.
    picked: Vec<(i64, u32)>,
    /// The product on the preview.
    looking: Option<i64>,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    state: Rc<RefCell<State>>,
    fonts: Rc<Fonts>,
}

#[derive(Clone)]
pub struct PriceTags(Env);

impl Env {
    fn symbol(&self) -> String {
        self.ctx.config.get("currency_symbol").ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into())
    }

    /// The product as the label shows it, with the discounts that apply today.
    fn label(&self, item: &SellItem) -> LabelProduct {
        let levels = self.ctx.products.discount_levels().unwrap_or_default();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let discounts: Vec<(f64, f64)> =
            item.discounts.rules(&levels).iter().filter(|r| r.active_on(&today)).map(|r| (f64::from(r.min_qty), r.percent)).collect();
        LabelProduct {
            name: item.name.clone(),
            barcode: item.barcode.clone(),
            price_cents: item.price_cents,
            unit: Some(item.unit.clone()).filter(|u| !u.is_empty()),
            gct: item.gct,
            tiers: discount_tiers(item.price_cents, &discounts),
        }
    }

    fn options(s: &TagState) -> LabelOptions {
        LabelOptions {
            show_name: s.get_show_name(),
            show_price: s.get_show_price(),
            show_barcode: s.get_show_barcode(),
            second_tier: s.get_second_tier(),
            rounded: s.get_rounded(),
        }
    }

    fn paper(s: &TagState) -> Paper {
        Paper::ALL.get(s.get_paper().max(0) as usize).copied().unwrap_or_default()
    }

    fn list(&self, win: &SupervisorWindow) {
        let s = win.global::<TagState>();
        let search = s.get_search().to_string();
        let page = self.state.borrow().page;
        let (count, found) = match self.ctx.products.tag_page(&search, page * PER_PAGE, PER_PAGE) {
            Ok(r) => r,
            Err(e) => return self.say(win, true, &format!("Could not read the products: {e}")),
        };
        self.state.borrow_mut().listed = found;
        let pages = ((count + PER_PAGE - 1) / PER_PAGE).max(1);
        s.set_page_label(format!("Page {} of {pages}  ({count} products)", page + 1).into());
        s.set_has_prev(page > 0);
        s.set_has_next(page + 1 < pages);
        self.show_rows(win);
    }

    fn show_rows(&self, win: &SupervisorWindow) {
        let s = win.global::<TagState>();
        let symbol = self.symbol();
        let st = self.state.borrow();
        let rows: Vec<TagRow> = st
            .listed
            .iter()
            .map(|item| {
                let copies = st.picked.iter().find(|p| p.0 == item.id).map(|p| p.1);
                let tiers = self.label(item).tiers;
                TagRow {
                    name: item.name.as_str().into(),
                    price: format!("{}{}", format_money(item.price_cents, &symbol), if item.gct { " +GCT" } else { "" }).into(),
                    discount: tiers.first().map(|t| format!("{}+ @ {:.0}%", pos_core::fmt_qty(t.min_qty), t.percent)).unwrap_or_else(|| "—".into()).into(),
                    copies: copies.map(|c| c.to_string()).unwrap_or_default().into(),
                    ticked: copies.is_some(),
                }
            })
            .collect();
        drop(st);
        s.set_rows(ModelRc::new(VecModel::from(rows)));
        self.count(win);
    }

    fn count(&self, win: &SupervisorWindow) {
        let s = win.global::<TagState>();
        let st = self.state.borrow();
        let labels: u32 = st.picked.iter().map(|p| p.1).sum();
        s.set_selected(format!("{} selected  ({labels} labels)", st.picked.len()).into());
        s.set_has_selection(!st.picked.is_empty());
    }

    fn preview(&self, win: &SupervisorWindow) {
        let s = win.global::<TagState>();
        s.set_column_choices(ModelRc::new(VecModel::from(
            (1..=Self::paper(&s).max_columns()).map(|n| SharedString::from(n.to_string())).collect::<Vec<_>>(),
        )));
        let looking = self.state.borrow().looking;
        let item = looking.and_then(|id| self.ctx.products.sell_item(id).ok().flatten());
        let options = Self::options(&s);
        s.set_corner(if options.rounded { 1.5 } else { 0.0 });
        let Some(item) = item else { return s.set_preview(ModelRc::default()) };
        let fonts = &*self.fonts;
        let texts: Vec<TagText> = draw_label(0.0, 0.0, &self.label(&item), options, &self.symbol(), fonts)
            .into_iter()
            .filter_map(|op| match op {
                Op::Box { .. } => None,
                Op::Text { x, y, pt, font, text, clip } => Some(TagText {
                    x,
                    top: y - fonts.height(font, pt).0,
                    pt,
                    mono: font == Font::Mono,
                    text: text.into(),
                    cx: clip.0,
                    cy: clip.1,
                    cw: clip.2,
                    ch: clip.3,
                }),
            })
            .collect();
        s.set_preview(ModelRc::new(VecModel::from(texts)));
    }

    fn say(&self, win: &SupervisorWindow, failed: bool, message: &str) {
        let s = win.global::<TagState>();
        s.set_failed(failed);
        s.set_message(message.into());
    }

    /// The ticked products, read again so a price changed since ticking is the new one.
    fn job(&self) -> Result<Vec<(LabelProduct, u32)>, String> {
        let picked = self.state.borrow().picked.clone();
        let mut job = Vec::new();
        for (id, copies) in picked {
            if let Some(item) = self.ctx.products.sell_item(id).map_err(|e| e.to_string())? {
                job.push((self.label(&item), copies));
            }
        }
        Ok(job)
    }

    fn write(&self, win: &SupervisorWindow, path: PathBuf) {
        let s = win.global::<TagState>();
        let result = self.job().and_then(|job| {
            let columns = s.get_columns().max(0) as usize + 1;
            save_pdf(&path, &job, Self::paper(&s), columns, Self::options(&s), &self.symbol()).map_err(|e| e.to_string())
        });
        match result {
            Ok(sheets) => self.say(win, false, &format!("Saved {sheets} sheet(s): {}\nPrint it at Actual size, not Fit to page.", path.display())),
            Err(e) => self.say(win, true, &format!("The PDF was not saved: {e}")),
        }
    }

    fn queues(&self, win: &SupervisorWindow) {
        let names: Vec<SharedString> = self.ctx.printers.queues().into_iter().map(|q| q.name.into()).collect();
        win.global::<TagState>().set_queues(ModelRc::new(VecModel::from(names)));
    }

    fn print(&self, win: &SupervisorWindow) {
        let s = win.global::<TagState>();
        let printer = s.get_printer().trim().to_string();
        let result = self.job().and_then(|job| {
            let columns = s.get_columns().max(0) as usize + 1;
            print_labels(&printer, &job, Self::paper(&s), columns, Self::options(&s), &self.symbol())
        });
        match result {
            Ok(sheets) => {
                let _ = self.ctx.config.set("price_tag_printer", &printer);
                self.say(win, false, &format!("Sent {sheets} sheet(s) to the printer."));
            }
            Err(e) => self.say(win, true, &format!("Not printed: {e}")),
        }
    }

    /// `labels/<date>/labels_<time>.pdf` beside the data folder.
    fn usual_path(&self) -> PathBuf {
        let home = self.ctx.receipts.as_ref().and_then(|r| r.parent()).map(PathBuf::from).unwrap_or_default();
        let now = chrono::Local::now();
        default_path(&home.join("labels"), &now.format("%Y-%m-%d").to_string(), &now.format("%H%M%S").to_string())
    }
}

impl PriceTags {
    /// Opening the page shows what is stored now.
    pub fn load(&self, win: &SupervisorWindow) {
        self.0.say(win, false, "");
        self.0.list(win);
        self.0.preview(win);
        let chosen = self.0.ctx.config.get("price_tag_printer").ok().flatten().unwrap_or_default();
        win.global::<TagState>().set_printer(chosen.into());
        self.0.queues(win);
    }
}

pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>) -> PriceTags {
    let env = Env { weak: win.as_weak(), ctx, state: Default::default(), fonts: Rc::new(Fonts::default()) };
    let s = win.global::<TagState>();
    let papers: Vec<SharedString> = Paper::ALL.iter().map(|p| format!("{p:?}").into()).collect();
    s.set_papers(ModelRc::new(VecModel::from(papers)));
    s.set_columns(Paper::default().max_columns() as i32 - 1);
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
    on!(on_print, |e, w| e.print(&w));
    on!(on_refresh_printers, |e, w| e.queues(&w));
    on!(on_searched, |e, w| {
        e.state.borrow_mut().page = 0;
        e.list(&w);
    });
    on!(on_page, |e, w, by| {
        {
            let mut st = e.state.borrow_mut();
            st.page = (st.page + i64::from(by)).max(0);
        }
        e.list(&w);
    });
    on!(on_look, |e, w, i| {
        let id = e.state.borrow().listed.get(i as usize).map(|p| p.id);
        e.state.borrow_mut().looking = id;
        e.preview(&w);
    });
    on!(on_toggle, |e, w, i| {
        {
            let mut st = e.state.borrow_mut();
            let Some(id) = st.listed.get(i as usize).map(|p| p.id) else { return };
            match st.picked.iter().position(|p| p.0 == id) {
                Some(at) => {
                    st.picked.remove(at);
                }
                None => st.picked.push((id, 1)),
            }
        }
        e.say(&w, false, "");
        e.show_rows(&w);
    });
    on!(on_copies_edited, |e, w, i, text| {
        {
            let mut st = e.state.borrow_mut();
            let Some(id) = st.listed.get(i as usize).map(|p| p.id) else { return };
            let copies = text.trim().parse::<u32>().ok().filter(|c| (1..=MOST_COPIES).contains(c));
            match (copies, st.picked.iter_mut().find(|p| p.0 == id)) {
                (Some(c), Some(p)) => p.1 = c,
                // an empty or unusable box counts as one label
                (None, Some(p)) => p.1 = 1,
                _ => return,
            }
        }
        // the list isn't rebuilt: the box being typed in stays as it is
        e.count(&w);
    });
    on!(on_select_all, |e, w| {
        {
            let mut st = e.state.borrow_mut();
            let new: Vec<i64> = st.listed.iter().map(|p| p.id).filter(|id| !st.picked.iter().any(|p| p.0 == *id)).collect();
            st.picked.extend(new.into_iter().map(|id| (id, 1)));
        }
        e.show_rows(&w);
    });
    on!(on_clear, |e, w| {
        e.state.borrow_mut().picked.clear();
        e.say(&w, false, "");
        e.show_rows(&w);
    });
    on!(on_changed, |e, w| {
        // a narrower sheet can't keep more labels per row than it holds
        let s = w.global::<TagState>();
        s.set_columns(s.get_columns().min(Env::paper(&s).max_columns() as i32 - 1));
        e.preview(&w);
    });
    on!(on_save, |e, w| e.write(&w, e.usual_path()));
    on!(on_save_as, |e, w| {
        let usual = e.usual_path();
        let name = usual.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "price-tags.pdf".into());
        if let Some(path) = dialogs::save_as("Save the price tags", &name, dialogs::PDF, None) {
            e.write(&w, path);
        }
    });
    PriceTags(env)
}
