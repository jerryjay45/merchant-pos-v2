//! The stock box on Edit Product (ui/supervisor/product_dialog.py, "Stock Adjustment" and
//! "Restock via Case"). It works on what is saved, not on what is typed in the form, and Add /
//! Remove apply at once, into the same history as Inventory > Stock.

use pos_core::{
    amount_text, case_breakdown, cases_text, fmt_qty, parse_cases, parse_qty, stock_words, Inside,
    StockRepository, REASONS,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::{supervisor::Ctx, SupervisorWindow};

#[derive(Clone, Copy)]
enum Place {
    Product(i64),
    Pool(i64),
}

/// Whose stock the box changes: the product itself, or what is inside a saved case.
#[derive(Clone, Copy)]
pub struct Target {
    product: i64,
    place: Option<Place>,
    case_size: Option<f64>,
}

struct Current {
    stock: f64,
    unit: String,
    name: String,
    shared: Option<String>,
    sizes: Vec<f64>,
}

fn current(ctx: &Ctx, place: Place) -> Option<Current> {
    match place {
        Place::Product(id) => ctx.products.stock_of(id).ok().flatten().map(|r| Current {
            stock: r.stock,
            unit: r.unit,
            name: r.name,
            shared: r.shared_with,
            sizes: r.sizes,
        }),
        Place::Pool(id) => ctx.products.pool_of(id).ok().flatten().map(|p| Current {
            stock: p.stock,
            unit: p.unit,
            shared: Some(p.name.clone()),
            name: p.name,
            sizes: p.sizes,
        }),
    }
}

/// Fills the box for the product being edited (`None` = a new product: no box).
pub fn open(win: &SupervisorWindow, ctx: &Ctx, product: Option<i64>) -> Option<Target> {
    win.set_form_stock_on(false);
    win.set_form_stock_qty("".into());
    win.set_form_stock_feedback("".into());
    win.set_form_stock_preview("".into());
    win.set_form_stock_reason_index(0);
    win.set_form_stock_reasons(ModelRc::new(VecModel::from(REASONS.iter().map(|r| SharedString::from(*r)).collect::<Vec<_>>())));
    let product = product?;
    let row = ctx.products.stock_of(product).ok().flatten()?;
    let target = match row.case {
        None => Target { product, place: Some(Place::Product(product)), case_size: None },
        Some(case) => Target {
            product,
            place: case.inside.map(|i| match i {
                Inside::Product(id) => Place::Product(id),
                Inside::Pool(id) => Place::Pool(id),
            }),
            case_size: Some(case.size),
        },
    };
    win.set_form_stock_saved_case(target.case_size.is_some());
    win.set_form_stock_linked(target.place.is_some());
    show(win, ctx, target);
    win.set_form_stock_on(true);
    Some(target)
}

fn show(win: &SupervisorWindow, ctx: &Ctx, target: Target) {
    let Some((place, c)) = target.place.and_then(|p| current(ctx, p).map(|c| (p, c))) else {
        win.set_form_stock_linked(false);
        return;
    };
    let mut text = stock_words(c.stock, &c.unit);
    let sizes = target.case_size.map_or(c.sizes, |size| vec![size]);
    for size in sizes {
        let breakdown = case_breakdown(c.stock, size, &c.unit, true);
        if !breakdown.is_empty() {
            text = format!("{text}  \u{b7}  {breakdown}");
        }
    }
    let note = match (target.case_size, place, c.shared) {
        (Some(size), _, Some(group)) => {
            format!("Case of {}. This is the shared stock of the variant group {group}.", stock_words(size, &c.unit))
        }
        (Some(size), _, None) => format!("Case of {}. This is the stock of {}, inside it.", stock_words(size, &c.unit), c.name),
        (None, _, Some(group)) => format!("Shared with the variant group {group}: this changes the whole group's stock."),
        (None, _, None) => String::new(),
    };
    win.set_form_stock_current(text.into());
    win.set_form_stock_note(note.into());
}

/// (total quantity, "3 cases × 24" for a case) for what is typed.
fn change(win: &SupervisorWindow, ctx: &Ctx, target: Target) -> Result<(f64, Option<String>), String> {
    let text = win.get_form_stock_qty();
    match target.case_size {
        Some(size) => {
            let cases = parse_cases(&text)?;
            let unit = target.place.and_then(|p| current(ctx, p)).map(|c| c.unit).unwrap_or_default();
            Ok((cases * size, Some(cases_text(cases, size, &unit))))
        }
        None => Ok((parse_qty(&text)?, None)),
    }
}

/// What Add would do, before it is pressed.
pub fn preview(win: &SupervisorWindow, ctx: &Ctx, target: Target) {
    win.set_form_stock_feedback("".into());
    let now = target.place.and_then(|p| current(ctx, p));
    let text = match (change(win, ctx, target), now) {
        (Ok((total, cases)), Some(c)) => {
            let after = fmt_qty(pos_core::quantity::clean_qty(c.stock + total));
            let line = format!("Stock {} \u{2192} {after} when added", fmt_qty(c.stock));
            match cases {
                Some(cases) => format!("{cases} = {}.  {line}", amount_text(total, &c.unit)),
                None => line,
            }
        }
        _ => String::new(),
    };
    win.set_form_stock_preview(text.into());
}

fn feedback(win: &SupervisorWindow, ok: bool, text: &str) {
    win.set_form_stock_feedback_ok(ok);
    win.set_form_stock_feedback(text.into());
}

/// Add or Remove. Returns true when the stock changed.
pub fn adjust(win: &SupervisorWindow, ctx: &Ctx, target: Target, user_id: i64, add: bool) -> bool {
    let Some(place) = target.place else { return false };
    let (qty, cases) = match change(win, ctx, target) {
        Ok(c) => c,
        Err(e) => {
            feedback(win, false, &e);
            return false;
        }
    };
    let delta = if add { qty } else { -qty };
    let mut reason = REASONS.get(win.get_form_stock_reason_index().max(0) as usize).copied().unwrap_or("Other").to_string();
    if let Some(cases) = &cases {
        reason = format!("{reason}: {cases}");
    }
    let result = match place {
        Place::Product(id) => ctx.products.adjust_product(id, delta, &reason, Some(user_id)),
        Place::Pool(id) => ctx.products.adjust_pool(id, delta, &reason, Some(user_id)),
    };
    match result {
        Ok(done) => {
            let message = match &cases {
                Some(cases) => format!("{cases}: {}", done.message()),
                None => done.message(),
            };
            win.set_form_stock_qty("".into()); // so a second click can't apply it twice
            win.set_form_stock_preview("".into());
            // read again: the product may have been changed at another till
            if ctx.products.stock_of(target.product).ok().flatten().is_some() {
                show(win, ctx, target);
            }
            feedback(win, true, &message);
            true
        }
        Err(e) => {
            feedback(win, false, &e.to_string());
            false
        }
    }
}
