//! The Add / Edit Product dialog, the alias / variant group chooser and the Delete confirmation
//! on the Products page. The rules (price from markup, required fields, the barcode warning)
//! live in `pos_core::product_edit`; this file only moves them between the window and the
//! database.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    quantity::{parse_decimal_qty, SoldBy},
    case_preview, fmt_percent, format_money, free_in_store_barcode, join_question, parse_cost, parse_date, price_case,
    barcode_warning, form_price, price_hint, savings_cents, single_preview, warnings_for_edit, CaseLink, CaseSetting, ConfigRepository,
    DiscountLevel, DiscountSetting, Group, GroupKind, JoinGroup, Master, Membership, NewCase, NewGroupCase, NewSingle, PackInfo, PackRole,
    Packaging, PriceGroup, PriceMode, ProductDetail, ProductDraft, ProductRepository, ProductWrite, SingleMode,
    SlotSetting, SlotSource, Unit,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::product_stock;
use crate::{supervisor::Ctx, SupervisorWindow};

/// What the Yes/No box that is currently open is asking.
enum Pending {
    None,
    Delete { id: i64, close_form: bool },
    BarcodeChange,
    /// A single cut from a case is joining a group: the group takes over as master.
    JoinGroup,
    /// Unlink the case being edited from its single.
    Unlink { id: i64 },
    /// Only an OK button: nothing to decide.
    Notice,
}

/// What a row of the "Made of" list means (`form-case-kind` in the window carries the number).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseKind {
    /// A single is cut from this case; the case is the master.
    NewSingle = 0,
    ExistingSingle = 1,
    Group = 2,
    Unlinked = 3,
}

impl CaseKind {
    fn label(self, editing_pair: bool) -> &'static str {
        match self {
            CaseKind::NewSingle if editing_pair => "The single cut from this case",
            CaseKind::NewSingle => "A new single (this case is the master)",
            CaseKind::ExistingSingle => "An existing single product",
            CaseKind::Group => "A variant group (a mixed case)",
            CaseKind::Unlinked => "Not linked (cost typed above)",
        }
    }
}

/// The cost and price a member of a priced alias/variant group started with. While the cost and
/// the markup group are unchanged the form shows the group's price, not a recalculated one.
struct Baseline {
    kind: GroupKind,
    group_name: String,
    cost_cents: i64,
    price_cents: i64,
    markup_group: Option<i64>,
}

struct Chooser {
    kind: GroupKind,
    /// The names currently listed, in order (the search filter applied).
    shown: Vec<PriceGroup>,
}

/// The product or variant group picker for "this case is made of ...".
struct CaseChooser {
    /// true = single products, false = variant groups.
    products: bool,
    shown: Vec<(i64, String)>,
}

struct Form {
    /// What each row of "Made of" means, in the order shown.
    made_of: Vec<CaseKind>,
    /// How the product being edited sits in a case/single pair.
    pack: Option<PackInfo>,
    /// The person has confirmed that the group takes over (asked once per save).
    join_ok: bool,
    /// What the case is made of, and how it is shown on the picker button.
    case_parent: Option<(CaseLink, String)>,
    case_chooser: Option<CaseChooser>,
    /// Whose stock the stock box changes (`None` = adding a product).
    stock: Option<product_stock::Target>,
    /// The product being edited (`None` = adding).
    editing: Option<ProductDetail>,
    groups: Vec<Group>,
    /// The shared discount levels offered in the two discount boxes.
    levels: Vec<DiscountLevel>,
    alias_id: Option<i64>,
    variant_id: Option<i64>,
    baseline: Option<Baseline>,
    chooser: Option<Chooser>,
    pending: Pending,
    symbol: String,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    form: Rc<RefCell<Form>>,
    /// Reloads the product list.
    reload: Rc<dyn Fn()>,
    /// The action of a Yes/No box some other page opened (Groups & Discounts).
    slot: crate::groups::ConfirmSlot,
    /// Who stock changes are recorded against.
    user_id: i64,
}

fn cost_text(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

fn kind_title(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "Alias Group",
        GroupKind::Variant => "Variant Group",
    }
}

fn list(repo: &dyn ProductRepository, kind: GroupKind) -> Vec<PriceGroup> {
    repo.price_groups(kind).unwrap_or_default()
}

/// `12`, `12.5`, `12,5` or `12 %` -> a percentage; empty is 0.
fn parse_pct(text: &str) -> Option<f64> {
    let t = text.trim().trim_end_matches('%').trim().replace(',', ".");
    if t.is_empty() {
        return Some(0.0);
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Env {
    // ── discounts ──

    /// One discount box -> the setting to store. Box 0 = none, the last entry = custom.
    fn read_slot(&self, win: &SupervisorWindow, n: u8) -> Result<Option<SlotSetting>, String> {
        let (index, qty, pct, from, to) = if n == 1 {
            (win.get_form_d1_index(), win.get_form_d1_qty(), win.get_form_d1_pct(), win.get_form_d1_from(), win.get_form_d1_to())
        } else {
            (win.get_form_d2_index(), win.get_form_d2_qty(), win.get_form_d2_pct(), win.get_form_d2_from(), win.get_form_d2_to())
        };
        if index <= 0 {
            return Ok(None);
        }
        let levels = self.form.borrow().levels.clone();
        let source = if index as usize == levels.len() + 1 {
            let min_qty = qty
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("Discount {n}: enter the minimum quantity as a whole number, like 3."))?;
            let percent = pct
                .trim()
                .trim_end_matches('%')
                .replace(',', ".")
                .parse::<f64>()
                .map_err(|_| format!("Discount {n}: enter the percentage as a number, like 35 or 12.5."))?;
            SlotSource::Custom { min_qty, percent }
        } else {
            match levels.get(index as usize - 1) {
                Some(l) => SlotSource::Level(l.id),
                None => return Ok(None),
            }
        };
        let date = |t: &str| parse_date(t).map_err(|e| format!("Discount {n}: {e}"));
        Ok(Some(SlotSetting { source, starts: date(&from)?, ends: date(&to)? }))
    }

    fn read_discounts(&self, win: &SupervisorWindow) -> Result<DiscountSetting, String> {
        Ok(DiscountSetting { slot1: self.read_slot(win, 1)?, slot2: self.read_slot(win, 2)?, stack: win.get_form_stack() })
    }

    fn fill_slot(&self, win: &SupervisorWindow, n: u8, slot: &Option<SlotSetting>, levels: &[DiscountLevel]) {
        let custom_index = levels.len() as i32 + 1;
        let (index, qty, pct, from, to) = match slot {
            None => (0, String::new(), String::new(), String::new(), String::new()),
            Some(s) => {
                let (index, qty, pct) = match &s.source {
                    SlotSource::Level(id) => (levels.iter().position(|l| l.id == *id).map_or(0, |i| i as i32 + 1), String::new(), String::new()),
                    SlotSource::Custom { min_qty, percent } => (custom_index, min_qty.to_string(), fmt_percent(*percent)),
                };
                (index, qty, pct, s.starts.clone().unwrap_or_default(), s.ends.clone().unwrap_or_default())
            }
        };
        if n == 1 {
            win.set_form_d1_index(index);
            win.set_form_d1_qty(qty.into());
            win.set_form_d1_pct(pct.into());
            win.set_form_d1_from(from.into());
            win.set_form_d1_to(to.into());
        } else {
            win.set_form_d2_index(index);
            win.set_form_d2_qty(qty.into());
            win.set_form_d2_pct(pct.into());
            win.set_form_d2_from(from.into());
            win.set_form_d2_to(to.into());
        }
    }

    /// The plain-language lines under the discount boxes (blank while an entry is incomplete).
    fn refresh_discount_summary(&self, win: &SupervisorWindow) {
        let text = match self.read_discounts(win) {
            Ok(d) if d.validate().is_ok() => d.summary(&self.form.borrow().levels, &today()).join("\n"),
            _ => String::new(),
        };
        win.set_form_discount_summary(text.into());
    }

    fn with(&self, f: impl FnOnce(&Env, &SupervisorWindow)) {
        if let Some(win) = self.weak.upgrade() {
            f(self, &win);
        }
    }

    fn ask(&self, win: &SupervisorWindow, pending: Pending, title: &str, msg: &str, button: &str, can_cancel: bool) {
        self.form.borrow_mut().pending = pending;
        win.set_confirm_message(msg.into());
        win.set_confirm_button(button.into());
        win.set_confirm_cancel_visible(can_cancel);
        win.set_confirm_title(title.into()); // set last: a non-empty title opens the box
    }

    fn close_confirm(&self, win: &SupervisorWindow) -> Pending {
        win.set_confirm_title("".into());
        std::mem::replace(&mut self.form.borrow_mut().pending, Pending::None)
    }

    fn currency(&self) -> String {
        self.ctx
            .config
            .get("currency_symbol")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "$".into())
    }

    fn group_markup(&self, index: i32) -> Option<f64> {
        let f = self.form.borrow();
        usize::try_from(index - 1).ok().and_then(|i| f.groups.get(i)).map(|g| g.markup)
    }

    fn markup_group_id(&self, index: i32) -> Option<i64> {
        let f = self.form.borrow();
        usize::try_from(index - 1).ok().and_then(|i| f.groups.get(i)).map(|g| g.id)
    }

    /// Does the form still hold exactly what the group has? Then the group's price applies.
    fn at_baseline(&self, win: &SupervisorWindow, cost_cents: i64) -> bool {
        let f = self.form.borrow();
        f.baseline
            .as_ref()
            .is_some_and(|b| b.cost_cents == cost_cents && b.markup_group == self.markup_group_id_locked(&f, win.get_form_group_index()))
    }

    fn markup_group_id_locked(&self, f: &Form, index: i32) -> Option<i64> {
        usize::try_from(index - 1).ok().and_then(|i| f.groups.get(i)).map(|g| g.id)
    }

    /// Live selling price under the cost box.
    /// A case is measured the way what it is made of is: show that unit and lock the box.
    fn follow_unit(&self, win: &SupervisorWindow) {
        let parent = if win.get_form_case() { self.form.borrow().case_parent.as_ref().map(|(l, _)| *l) } else { None };
        let unit = parent.and_then(|link| match link {
            CaseLink::Product(id) => self.ctx.products.get(id).ok().flatten().map(|p| p.sold_by),
            CaseLink::VariantGroup(id) => self.ctx.products.group_sold_by(GroupKind::Variant, id).ok().flatten(),
        });
        if let Some(unit) = unit {
            win.set_form_sold_by_index(unit.index());
        }
        win.set_form_sold_by_locked(unit.is_some());
    }

    fn recalc(&self, win: &SupervisorWindow) {
        self.follow_unit(win);
        if win.get_form_case() {
            match self.case_kind(win) {
                CaseKind::ExistingSingle | CaseKind::Group => return self.recalc_case(win),
                CaseKind::NewSingle => {
                    self.recalc_regular(win);
                    return self.refresh_single_preview(win);
                }
                CaseKind::Unlinked => {}
            }
        }
        self.recalc_regular(win);
        self.refresh_pk(win);
    }

    /// Which row of "Made of" is chosen.
    fn case_kind(&self, win: &SupervisorWindow) -> CaseKind {
        let f = self.form.borrow();
        usize::try_from(win.get_form_case_link_index()).ok().and_then(|i| f.made_of.get(i)).copied().unwrap_or(CaseKind::ExistingSingle)
    }

    /// The price the form would save for this product from its cost and markup group: the group's
    /// own price while the cost is still the group's.
    fn current_price_cents(&self, win: &SupervisorWindow, cost_cents: i64) -> i64 {
        if self.at_baseline(win, cost_cents) {
            if let Some(b) = &self.form.borrow().baseline {
                return b.price_cents;
            }
        }
        form_price(cost_cents, self.group_markup(win.get_form_group_index()).unwrap_or(0.0), self.kept_price_cents())
    }

    /// What a product with no cost keeps: the price it already had.
    fn kept_price_cents(&self) -> i64 {
        self.form.borrow().editing.as_ref().map_or(0, |p| p.price_cents)
    }

    fn recalc_regular(&self, win: &SupervisorWindow) {
        // A single cut from a case follows the case: its numbers are shown, not recalculated.
        let follower = {
            let f = self.form.borrow();
            matches!(f.pack.as_ref().map(|i| i.role), Some(PackRole::SingleFollower)) && f.alias_id.is_none() && f.variant_id.is_none()
        };
        if follower {
            let (price, case_name) = {
                let f = self.form.borrow();
                (
                    f.editing.as_ref().map_or(0, |p| p.price_cents),
                    f.pack.as_ref().and_then(|i| i.case.as_ref()).map(|c| c.name.clone()).unwrap_or_default(),
                )
            };
            let symbol = self.form.borrow().symbol.clone();
            win.set_form_cost_locked(true);
            win.set_form_case_hint("".into());
            win.set_form_price_text(format_money(price, &symbol).into());
            win.set_form_price_hint(format!("Follows the case {case_name}. Change the case to change this cost and price.").into());
            return;
        }
        win.set_form_cost_locked(false);
        win.set_form_case_hint("".into());
        let symbol = self.form.borrow().symbol.clone();
        match parse_cost(&win.get_form_cost()) {
            Ok(cost) => {
                if self.at_baseline(win, cost) {
                    let f = self.form.borrow();
                    let b = f.baseline.as_ref().expect("checked by at_baseline");
                    win.set_form_price_text(format_money(b.price_cents, &symbol).into());
                    win.set_form_price_hint(
                        format!(
                            "From the {} group {}. Change the cost to change the whole group.",
                            b.kind.label(),
                            b.group_name
                        )
                        .into(),
                    );
                    return;
                }
                let markup = self.group_markup(win.get_form_group_index()).unwrap_or(0.0);
                let kept = self.kept_price_cents();
                win.set_form_price_text(format_money(form_price(cost, markup, kept), &symbol).into());
                let mut hint = if cost <= 0 && kept > 0 {
                    "No cost, so the price stays as it is.".to_string()
                } else {
                    price_hint(cost, markup, &symbol)
                };
                if let Some(b) = &self.form.borrow().baseline {
                    if !hint.is_empty() {
                        hint.push_str("   ·   ");
                    }
                    hint.push_str(&format!("Saving updates the {} group {}.", b.kind.label(), b.group_name));
                }
                win.set_form_price_hint(hint.into());
            }
            Err(_) => {
                win.set_form_price_text("".into());
                win.set_form_price_hint("".into());
            }
        }
    }

    /// "Also add a case of this item": the live preview line, and whether the choice of
    /// "all of the variant group" is offered.
    fn refresh_pk(&self, win: &SupervisorWindow) {
        let variant = self.form.borrow().variant_id;
        win.set_form_pk_group_available(win.get_form_pk_available() && variant.is_some());
        if !win.get_form_pk_available() || !win.get_form_pk_on() {
            win.set_form_pk_hint("".into());
            return;
        }
        let symbol = self.form.borrow().symbol.clone();
        let Some(units) = win.get_form_pk_units().trim().replace(',', ".").parse::<f64>().ok().filter(|u| *u > 0.0 && u.is_finite()) else {
            return win.set_form_pk_hint("Enter how many units are in the case.".into());
        };
        let mode = match win.get_form_pk_mode_index() {
            1 => match parse_pct(&win.get_form_pk_discount()) {
                Some(percent) => PriceMode::PackDiscount { percent },
                None => return win.set_form_pk_hint("Enter the pack discount %.".into()),
            },
            2 => PriceMode::Manual,
            _ => PriceMode::Markup,
        };
        let group_scope = win.get_form_pk_group_available() && win.get_form_pk_scope_index() == 1;
        let (unit_cost, unit_price) = match (group_scope, variant) {
            (true, Some(gid)) => match list(&*self.ctx.products, GroupKind::Variant).into_iter().find(|g| g.id == gid) {
                Some(g) => (g.cost_cents, g.price_cents),
                None => (0, 0),
            },
            _ => {
                let cost = parse_cost(&win.get_form_cost()).unwrap_or(0);
                (cost, self.current_price_cents(win, cost))
            }
        };
        let typed = parse_cost(&win.get_form_pk_price()).unwrap_or(0);
        let hint = case_preview(
            unit_cost as f64 / 100.0,
            unit_price as f64 / 100.0,
            units,
            mode,
            typed as f64 / 100.0,
            self.case_profit_pct(),
            &symbol,
        );
        win.set_form_pk_hint(hint.into());
    }

    /// Case with a new single: the line under "Single's price".
    fn refresh_single_preview(&self, win: &SupervisorWindow) {
        let symbol = self.form.borrow().symbol.clone();
        let Some(units) = win.get_form_case_units().trim().replace(',', ".").parse::<f64>().ok().filter(|u| *u > 0.0 && u.is_finite()) else {
            return win.set_form_sg_hint("Enter how many units are in the case.".into());
        };
        let mode = if win.get_form_sg_mode_index() == 1 {
            SingleMode::Manual
        } else {
            match parse_pct(&win.get_form_sg_premium()) {
                Some(premium_pct) => SingleMode::Follow { premium_pct },
                None => return win.set_form_sg_hint("Enter the single's premium %, like 20.".into()),
            }
        };
        let cost = parse_cost(&win.get_form_cost()).unwrap_or(0);
        let price = self.current_price_cents(win, cost);
        let typed = parse_cost(&win.get_form_sg_price()).unwrap_or(0);
        win.set_form_sg_hint(single_preview(cost as f64 / 100.0, price as f64 / 100.0, units, mode, typed as f64 / 100.0, &symbol).into());
    }

    /// How the product being edited sits in a case/single pair decides what the dialog offers:
    /// the rows of "Made of", whether the type is locked, the blue info strip and Unlink.
    fn setup_pack(&self, win: &SupervisorWindow, editing: &Option<ProductDetail>) -> Option<PackInfo> {
        let info = editing.as_ref().and_then(|p| self.ctx.products.pack_info(p.id).ok());
        let role = info.as_ref().map_or(PackRole::None, |i| i.role);
        let is_case_row = editing.as_ref().is_some_and(|p| p.case.is_some());
        let kinds: Vec<CaseKind> = match role {
            PackRole::CaseMaster => vec![CaseKind::NewSingle],
            PackRole::CaseOfSingle | PackRole::CaseOfVariantGroup => vec![CaseKind::ExistingSingle, CaseKind::Group],
            _ if is_case_row => vec![CaseKind::Unlinked, CaseKind::ExistingSingle, CaseKind::Group],
            _ => vec![CaseKind::NewSingle, CaseKind::ExistingSingle, CaseKind::Group],
        };
        let pair = role == PackRole::CaseMaster;
        let labels: Vec<SharedString> = kinds.iter().map(|k| SharedString::from(k.label(pair))).collect();
        win.set_form_made_of_options(ModelRc::new(VecModel::from(labels)));
        self.form.borrow_mut().made_of = kinds;

        let symbol = self.currency();
        let m = |c: i64| format_money(c, &symbol);
        let text = match (&info, role) {
            (Some(i), PackRole::CaseMaster) => i.single.as_ref().map(|s| {
                format!("A case with a single cut from it: {} ({}). This case is the master; the single follows it.", s.name, s.barcode)
            }),
            (Some(i), PackRole::CaseOfSingle) => i.single.as_ref().map(|s| {
                let units = editing.as_ref().and_then(|p| p.case.as_ref()).map_or(1.0, |c| c.units);
                format!("A case of {} ×{units}. Its cost and price follow that single.", s.name)
            }),
            (_, PackRole::CaseOfVariantGroup) => Some("A case of a whole variant group (a mixed case). Its cost and price follow the group.".to_string()),
            (Some(i), PackRole::SingleMaster) => {
                let list: Vec<String> = i.cases.iter().map(|c| format!("{} ×{}", c.name, c.case.as_ref().map_or(1.0, |k| k.units))).collect();
                Some(format!("This item is the single of: {}. Edit each case from the Products list.", list.join(", ")))
            }
            (Some(i), PackRole::SingleFollower) => i.case.as_ref().map(|c| {
                let units = c.case.as_ref().map_or(1.0, |k| k.units);
                format!(
                    "A single cut from {} ×{units} ({}). Its cost and price follow the case; edit the case to change them. \
                     Choosing an alias or variant group hands control to the group.",
                    c.name,
                    m(c.price_cents)
                )
            }),
            _ => None,
        };
        win.set_form_pack_info(text.unwrap_or_default().into());
        win.set_form_can_unlink(matches!(role, PackRole::CaseMaster | PackRole::CaseOfSingle | PackRole::CaseOfVariantGroup));
        win.set_form_type_locked(matches!(
            role,
            PackRole::CaseMaster | PackRole::CaseOfSingle | PackRole::CaseOfVariantGroup | PackRole::SingleMaster | PackRole::SingleFollower
        ));
        win.set_form_pk_available(!is_case_row && matches!(role, PackRole::None | PackRole::SingleMaster));
        win.set_form_pk_on(false);
        win.set_form_pk_scope_index(0);
        win.set_form_pk_units("".into());
        win.set_form_pk_name("".into());
        win.set_form_pk_barcode("".into());
        win.set_form_pk_discount("".into());
        win.set_form_pk_price("".into());
        win.set_form_pk_mode_index(0);
        win.set_form_pk_hint("".into());
        info
    }

    fn group_name(&self, kind: GroupKind, id: Option<i64>) -> String {
        let Some(id) = id else { return String::new() };
        list(&*self.ctx.products, kind).into_iter().find(|g| g.id == id).map(|g| g.name).unwrap_or_default()
    }

    fn show_group_names(&self, win: &SupervisorWindow) {
        let (a, v) = {
            let f = self.form.borrow();
            (f.alias_id, f.variant_id)
        };
        win.set_form_alias_name(self.group_name(GroupKind::Alias, a).into());
        win.set_form_variant_name(self.group_name(GroupKind::Variant, v).into());
    }

    fn open(&self, win: &SupervisorWindow, editing: Option<ProductDetail>) {
        let groups = match self.ctx.products.groups() {
            Ok(g) => g,
            Err(e) => {
                win.set_error_text(format!("Could not read the product groups: {e}").into());
                return;
            }
        };
        let mut names = vec![SharedString::from("— No Group —")];
        names.extend(groups.iter().map(|g| SharedString::from(g.name.as_str())));
        win.set_form_group_names(ModelRc::new(VecModel::from(names)));

        let levels = self.ctx.products.discount_levels().unwrap_or_default();
        let mut options = vec![SharedString::from("— None —")];
        options.extend(levels.iter().map(|l| SharedString::from(l.label())));
        options.push(SharedString::from("Custom…"));
        win.set_form_discount_options(ModelRc::new(VecModel::from(options)));
        win.set_form_custom_index(levels.len() as i32 + 1);
        let discounts = editing.as_ref().map(|p| p.discounts.clone()).unwrap_or_default();
        self.fill_slot(win, 1, &discounts.slot1, &levels);
        self.fill_slot(win, 2, &discounts.slot2, &levels);
        win.set_form_stack(discounts.stack);
        let (case, price) = editing.as_ref().map(|p| (p.case.clone(), p.price_cents)).unwrap_or((None, 0));
        let info = self.setup_pack(win, &editing);
        self.fill_case(win, &case, price, &info);

        let (title, notice, barcode, name, cost, gct, group_index) = match &editing {
            Some(p) => (
                "Edit Product",
                String::new(),
                p.barcode.clone(),
                p.name.clone(),
                cost_text(p.cost_cents),
                p.gct,
                p.group_id.and_then(|id| groups.iter().position(|g| g.id == id)).map_or(0, |i| i as i32 + 1),
            ),
            None => ("Add Product", String::new(), String::new(), String::new(), String::new(), true, 0),
        };
        let baseline = editing.as_ref().and_then(|p| match &p.membership {
            Membership::Alias(n) => Some((GroupKind::Alias, n.clone())),
            Membership::Variant(n) => Some((GroupKind::Variant, n.clone())),
            _ => None,
        });
        {
            let mut f = self.form.borrow_mut();
            f.alias_id = editing.as_ref().and_then(|p| p.alias_group_id);
            f.variant_id = editing.as_ref().and_then(|p| p.variant_group_id);
            f.baseline = match (&editing, baseline) {
                (Some(p), Some((kind, group_name))) => Some(Baseline {
                    kind,
                    group_name,
                    cost_cents: p.cost_cents,
                    price_cents: p.price_cents,
                    markup_group: p.group_id,
                }),
                _ => None,
            };
            f.editing = editing;
            f.pack = info;
            f.join_ok = false;
            f.groups = groups;
            f.levels = levels;
            f.chooser = None;
            f.pending = Pending::None;
            f.symbol = self.currency();
        }
        win.set_form_editing(self.form.borrow().editing.is_some());
        win.set_form_title(title.into());
        win.set_form_notice(notice.into());
        win.set_form_barcode(barcode.into());
        win.set_form_name(name.into());
        win.set_form_cost(cost.into());
        win.set_form_sold_by_index(self.form.borrow().editing.as_ref().map_or(0, |p| p.sold_by.index()));
        win.set_form_gct(gct);
        win.set_form_group_index(group_index);
        win.set_form_error("".into());
        self.show_group_names(win);
        self.recalc(win);
        self.refresh_discount_summary(win);
        self.check_barcodes(win);
        let id = self.form.borrow().editing.as_ref().map(|p| p.id);
        let stock = product_stock::open(win, &self.ctx, id);
        self.form.borrow_mut().stock = stock;
        win.set_form_open(true);
    }

    fn open_edit(&self, win: &SupervisorWindow, id: i64) {
        match self.ctx.products.get(id) {
            Ok(Some(p)) => self.open(win, Some(p)),
            Ok(None) => {
                win.set_error_text("That product no longer exists.".into());
                (self.reload)();
            }
            Err(e) => win.set_error_text(format!("Could not open the product: {e}").into()),
        }
    }

    // ── case / pack items ──

    fn case_profit_pct(&self) -> f64 {
        self.ctx
            .config
            .get("case_profit_pct")
            .ok()
            .flatten()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(0.10)
    }

    /// The cost and price of the single (or variant group) the case is made of.
    fn case_unit(&self) -> Option<Unit> {
        let link = self.form.borrow().case_parent.as_ref().map(|(l, _)| *l)?;
        match link {
            CaseLink::Product(id) => {
                self.ctx.products.get(id).ok().flatten().map(|p| Unit { cost_cents: p.cost_cents, price_cents: p.price_cents })
            }
            CaseLink::VariantGroup(id) => list(&*self.ctx.products, GroupKind::Variant)
                .into_iter()
                .find(|g| g.id == id)
                .map(|g| Unit { cost_cents: g.cost_cents, price_cents: g.price_cents }),
        }
    }

    fn read_case_mode(&self, win: &SupervisorWindow) -> Result<PriceMode, String> {
        match win.get_form_case_mode_index() {
            1 => win
                .get_form_case_discount()
                .trim()
                .trim_end_matches('%')
                .replace(',', ".")
                .parse::<f64>()
                .map(|percent| PriceMode::PackDiscount { percent })
                .map_err(|_| "Enter the pack discount as a number, like 10 or 7.5.".to_string()),
            2 => Ok(PriceMode::Manual),
            _ => Ok(PriceMode::Markup),
        }
    }

    /// The case settings for "made of an existing single / a variant group / not linked". A new
    /// single (this case is the master) goes through `Packaging`, not through here.
    fn read_case(&self, win: &SupervisorWindow) -> Result<Option<CaseSetting>, String> {
        if !win.get_form_case() {
            return Ok(None);
        }
        let kind = self.case_kind(win);
        let link = match kind {
            CaseKind::NewSingle => return Ok(None),
            CaseKind::Unlinked => None,
            CaseKind::ExistingSingle | CaseKind::Group => {
                let parent = self.form.borrow().case_parent.as_ref().map(|(l, _)| *l);
                Some(parent.ok_or_else(|| {
                    if kind == CaseKind::ExistingSingle { "Choose the single product this case is made of." } else { "Choose the variant group this case is made of." }
                        .to_string()
                })?)
            }
        };
        let units = parse_decimal_qty(&win.get_form_case_units()).ok_or_else(|| "Enter how many units are in the case, like 12.".to_string())?;
        let mode = if link.is_some() { self.read_case_mode(win)? } else { PriceMode::Markup };
        let mut case = CaseSetting::new(link, units, mode);
        // A case of a variant group follows the group's discount, or keeps its own (the default).
        case.follow_group_discount = kind == CaseKind::Group && win.get_form_case_disc_index() == 1;
        Ok(Some(case))
    }

    /// Live cost, price and explanation for a case linked to a single product or variant group.
    fn recalc_case(&self, win: &SupervisorWindow) {
        let symbol = self.form.borrow().symbol.clone();
        let unit = self.case_unit();
        let units = win.get_form_case_units().trim().replace(',', ".").parse::<f64>().ok().filter(|u| *u > 0.0 && u.is_finite());
        let mode = self.read_case_mode(win).ok();
        let (Some(unit), Some(units), Some(mode)) = (unit, units, mode) else {
            win.set_form_cost_locked(false);
            win.set_form_price_text("".into());
            win.set_form_price_hint("".into());
            let hint = if self.form.borrow().case_parent.is_none() {
                "Choose the single product (or variant group) this case is made of."
            } else if units.is_none() {
                "Enter how many units are in the case."
            } else {
                ""
            };
            win.set_form_case_hint(hint.into());
            return;
        };
        let typed_cost = parse_cost(&win.get_form_cost()).unwrap_or(0);
        let typed_price = parse_cost(&win.get_form_case_price()).unwrap_or(0);
        let pct = self.case_profit_pct();
        let (cost, price) = price_case(typed_cost, typed_price, unit, units, mode, pct);
        let locked = unit.cost_cents > 0;
        if locked {
            win.set_form_cost(cost_text(cost).into());
        }
        win.set_form_cost_locked(locked);
        win.set_form_price_text(format_money(price, &symbol).into());
        win.set_form_price_hint("".into());

        let m = |c: i64| format_money(c, &symbol);
        let singles = (unit.price_cents as f64 * units).round() as i64;
        let mut hint = if !locked && !matches!(mode, PriceMode::PackDiscount { .. }) {
            "The single has no cost yet, so the cost typed above is used.".to_string()
        } else {
            match mode {
                PriceMode::Markup => format!(
                    "{units} × {} = {}, plus {}% shop profit = {}.",
                    m(unit.cost_cents),
                    m(cost),
                    fmt_percent(pct * 100.0),
                    m(price)
                ),
                PriceMode::PackDiscount { percent } => format!(
                    "{units} × {} = {}, {}% off = {} (saves {}). Cost is {units} × {} = {}.",
                    m(unit.price_cents),
                    m(singles),
                    fmt_percent(percent),
                    m(price),
                    m(savings_cents(unit.price_cents, units, price)),
                    m(unit.cost_cents),
                    m(cost)
                ),
                PriceMode::Manual => format!(
                    "Cost is {units} × {} = {}. The price is yours and stays put when the single changes; {units} singles sell for {}.",
                    m(unit.cost_cents),
                    m(cost),
                    m(singles)
                ),
            }
        };
        if price < cost {
            hint.push_str("  Warning: this case would sell below its cost.");
        }
        // a variant-group member as parent: its cost and stock are the group's
        let parent = match &self.form.borrow().case_parent {
            Some((CaseLink::Product(id), _)) => Some(*id),
            _ => None,
        };
        if let Some(Ok(Some(p))) = parent.map(|id| self.ctx.products.get(id)) {
            if let Membership::Variant(group) = &p.membership {
                hint.push_str(&format!("\n{} is in the variant group {group}: the case takes the group's cost and uses the group's stock.", p.name));
            }
        }
        win.set_form_case_hint(hint.into());
    }

    fn show_case_parent(&self, win: &SupervisorWindow) {
        let name = self.form.borrow().case_parent.as_ref().map(|(_, n)| n.clone()).unwrap_or_default();
        win.set_form_case_link_name(name.into());
    }

    /// The type bar, "Made of", units, price mode or discount choice changed.
    fn case_changed(&self, win: &SupervisorWindow) {
        self.apply_case_change(win);
        self.check_barcodes(win); // the change may have emptied, filled or locked a barcode box
    }

    fn apply_case_change(&self, win: &SupervisorWindow) {
        if win.get_form_case() {
            // a case is neither in an alias group nor in a variant group
            {
                let mut f = self.form.borrow_mut();
                f.alias_id = None;
                f.variant_id = None;
                f.baseline = None;
            }
            self.show_group_names(win);
            let kind = self.case_kind(win);
            win.set_form_case_kind(kind as i32);
            // the chosen single / group has to match "Made of"
            let keep = {
                let f = self.form.borrow();
                matches!(
                    (&f.case_parent, kind),
                    (Some((CaseLink::Product(_), _)), CaseKind::ExistingSingle) | (Some((CaseLink::VariantGroup(_), _)), CaseKind::Group)
                )
            };
            if !keep {
                self.form.borrow_mut().case_parent = None;
            }
        }
        self.show_case_parent(win);
        self.recalc(win);
    }

    fn fill_case(&self, win: &SupervisorWindow, case: &Option<CaseSetting>, price_cents: i64, info: &Option<PackInfo>) {
        // sensible defaults for the single's panel
        win.set_form_sg_name("".into());
        win.set_form_sg_barcode("".into());
        win.set_form_sg_mode_index(0);
        win.set_form_sg_premium("".into());
        win.set_form_sg_price("".into());
        win.set_form_sg_locked(false);
        win.set_form_sg_hint("".into());
        win.set_form_case_disc_index(0);
        let (on, kind, units, mode_index, discount, parent) = match case {
            None => (false, CaseKind::NewSingle, String::new(), 0, String::new(), None),
            Some(c) if c.master == Master::Case => {
                // the case is the master and a single was cut from it
                let single = info.as_ref().and_then(|i| i.single.as_ref());
                win.set_form_sg_name(single.map(|s| s.name.clone()).unwrap_or_default().into());
                win.set_form_sg_barcode(single.map(|s| s.barcode.clone()).unwrap_or_default().into());
                win.set_form_sg_locked(true);
                match c.single_mode {
                    SingleMode::Follow { premium_pct } => {
                        win.set_form_sg_mode_index(0);
                        win.set_form_sg_premium(if premium_pct > 0.0 { fmt_percent(premium_pct) } else { String::new() }.into());
                    }
                    SingleMode::Manual => {
                        win.set_form_sg_mode_index(1);
                        win.set_form_sg_price(single.map(|s| cost_text(s.price_cents)).unwrap_or_default().into());
                    }
                }
                (true, CaseKind::NewSingle, c.units.to_string(), 0, String::new(), None)
            }
            Some(c) => {
                let (kind, parent) = match c.link {
                    None => (CaseKind::Unlinked, None),
                    Some(CaseLink::Product(id)) => (
                        CaseKind::ExistingSingle,
                        self.ctx
                            .products
                            .get(id)
                            .ok()
                            .flatten()
                            .map(|p| (CaseLink::Product(id), format!("{}  ·  {}", p.name, p.barcode))),
                    ),
                    Some(CaseLink::VariantGroup(id)) => (
                        CaseKind::Group,
                        list(&*self.ctx.products, GroupKind::Variant)
                            .into_iter()
                            .find(|g| g.id == id)
                            .map(|g| (CaseLink::VariantGroup(id), g.name)),
                    ),
                };
                win.set_form_case_disc_index(i32::from(c.follow_group_discount));
                let (mode_index, discount) = match c.mode {
                    PriceMode::Markup => (0, String::new()),
                    PriceMode::PackDiscount { percent } => (1, fmt_percent(percent)),
                    PriceMode::Manual => (2, String::new()),
                };
                (true, kind, c.units.to_string(), mode_index, discount, parent)
            }
        };
        let link_index = self.form.borrow().made_of.iter().position(|k| *k == kind).unwrap_or(0) as i32;
        self.form.borrow_mut().case_parent = parent;
        win.set_form_case(on);
        win.set_form_case_kind(kind as i32);
        win.set_form_case_link_index(link_index);
        win.set_form_case_units(units.into());
        win.set_form_case_mode_index(mode_index);
        win.set_form_case_discount(discount.into());
        win.set_form_case_price(if mode_index == 2 { cost_text(price_cents) } else { String::new() }.into());
        self.show_case_parent(win);
    }

    fn open_case_chooser(&self, win: &SupervisorWindow) {
        let products = self.case_kind(win) == CaseKind::ExistingSingle;
        self.form.borrow_mut().case_chooser = Some(CaseChooser { products, shown: Vec::new() });
        win.set_chooser_search("".into());
        win.set_chooser_error("".into());
        win.set_chooser_create_text("".into());
        let current = self.form.borrow().case_parent.as_ref().map(|(_, n)| n.clone()).unwrap_or_default();
        win.set_chooser_current(current.into());
        self.refilter_case(win, "");
        win.set_chooser_title(if products { "Select the single product" } else { "Select the variant group" }.into());
    }

    fn refilter_case(&self, win: &SupervisorWindow, text: &str) {
        let products = match self.form.borrow().case_chooser.as_ref() {
            Some(c) => c.products,
            None => return,
        };
        let own = self.form.borrow().editing.as_ref().map(|p| p.id);
        let needle = text.trim().to_string();
        let entries: Vec<(i64, String)> = if products {
            // a case can't be made of itself or of another case: left out in the query itself, so the
            // 40 shown are all usable. A variant-group member is allowed (the case takes the group's
            // cost and stock) and says which group it is in.
            match self.ctx.products.case_parent_candidates(&needle, own, 40) {
                Ok(rows) => rows
                    .into_iter()
                    .map(|r| {
                        let tag = match &r.membership {
                            Membership::Variant(g) => format!("  ·  in group {g}"),
                            _ => String::new(),
                        };
                        (r.id, format!("{}  ·  {}{tag}", r.name, r.barcode))
                    })
                    .collect(),
                Err(e) => {
                    win.set_chooser_error(format!("Could not search: {e}").into());
                    Vec::new()
                }
            }
        } else {
            let n = needle.to_uppercase();
            list(&*self.ctx.products, GroupKind::Variant)
                .into_iter()
                .filter(|g| g.name.contains(&n))
                .map(|g| (g.id, g.name))
                .collect()
        };
        let items: Vec<SharedString> = entries.iter().map(|(_, n)| SharedString::from(n.as_str())).collect();
        if let Some(c) = self.form.borrow_mut().case_chooser.as_mut() {
            c.shown = entries;
        }
        win.set_chooser_items(ModelRc::new(VecModel::from(items)));
    }

    fn pick_case(&self, win: &SupervisorWindow, index: i32) {
        let chosen = {
            let f = self.form.borrow();
            f.case_chooser.as_ref().and_then(|c| {
                usize::try_from(index).ok().and_then(|i| c.shown.get(i)).map(|(id, label)| {
                    (if c.products { CaseLink::Product(*id) } else { CaseLink::VariantGroup(*id) }, label.clone())
                })
            })
        };
        if let Some(parent) = chosen {
            self.form.borrow_mut().case_parent = Some(parent);
            self.close_chooser(win);
            self.show_case_parent(win);
            self.recalc(win);
        }
    }

    // ── group chooser ──

    fn open_chooser(&self, win: &SupervisorWindow, kind: GroupKind) {
        self.form.borrow_mut().chooser = Some(Chooser { kind, shown: Vec::new() });
        win.set_chooser_search("".into());
        win.set_chooser_error("".into());
        win.set_chooser_current(
            self.group_name(kind, {
                let f = self.form.borrow();
                match kind {
                    GroupKind::Alias => f.alias_id,
                    GroupKind::Variant => f.variant_id,
                }
            })
            .into(),
        );
        self.refilter(win, "");
        win.set_chooser_title(format!("Select {}", kind_title(kind)).into()); // set last: opens it
    }

    /// Shows the groups containing `text`, and offers to create `text` when it isn't a group yet.
    fn refilter(&self, win: &SupervisorWindow, text: &str) {
        if self.form.borrow().case_chooser.is_some() {
            return self.refilter_case(win, text);
        }
        let mut f = self.form.borrow_mut();
        let Some(ch) = f.chooser.as_mut() else { return };
        let needle = text.trim().to_uppercase();
        let all = list(&*self.ctx.products, ch.kind);
        let exact = all.iter().any(|g| g.name == needle);
        ch.shown = all.into_iter().filter(|g| g.name.contains(&needle)).collect();
        let items: Vec<SharedString> = ch.shown.iter().map(|g| SharedString::from(g.name.as_str())).collect();
        win.set_chooser_items(ModelRc::new(VecModel::from(items)));
        win.set_chooser_create_text(if needle.is_empty() || exact { String::new() } else { format!("+  Create “{needle}”") }.into());
        win.set_chooser_error("".into());
    }

    fn close_chooser(&self, win: &SupervisorWindow) {
        {
            let mut f = self.form.borrow_mut();
            f.chooser = None;
            f.case_chooser = None;
        }
        win.set_chooser_title("".into());
    }

    /// Records the choice (`None` = no group). A group excludes the other kind.
    fn choose(&self, win: &SupervisorWindow, kind: GroupKind, group: Option<PriceGroup>) {
        {
            let mut f = self.form.borrow_mut();
            match kind {
                GroupKind::Alias => {
                    f.alias_id = group.as_ref().map(|g| g.id);
                    if group.is_some() {
                        f.variant_id = None;
                    }
                }
                GroupKind::Variant => {
                    f.variant_id = group.as_ref().map(|g| g.id);
                    if group.is_some() {
                        f.alias_id = None;
                    }
                }
            }
            // A priced group's numbers apply: show them, and keep them unless the cost is edited.
            f.baseline = None;
        }
        if let Some(g) = group.filter(|g| g.cost_cents > 0) {
            let markup_group = self.markup_group_id(win.get_form_group_index());
            win.set_form_cost(cost_text(g.cost_cents).into());
            self.form.borrow_mut().baseline = Some(Baseline {
                kind,
                group_name: g.name,
                cost_cents: g.cost_cents,
                price_cents: g.price_cents,
                markup_group,
            });
        }
        self.show_group_names(win);
        self.recalc(win);
        self.close_chooser(win);
    }

    fn pick(&self, win: &SupervisorWindow, index: i32) {
        if self.form.borrow().case_chooser.is_some() {
            return self.pick_case(win, index);
        }
        let chosen = {
            let f = self.form.borrow();
            f.chooser
                .as_ref()
                .and_then(|c| usize::try_from(index).ok().and_then(|i| c.shown.get(i)).map(|g| (c.kind, g.clone())))
        };
        if let Some((kind, g)) = chosen {
            self.choose(win, kind, Some(g));
        }
    }

    fn create_group(&self, win: &SupervisorWindow) {
        let kind = match self.form.borrow().chooser.as_ref() {
            Some(c) => c.kind,
            None => return,
        };
        match self.ctx.products.create_price_group(kind, &win.get_chooser_search()) {
            Ok(g) => self.choose(win, kind, Some(g)),
            Err(e) => win.set_chooser_error(e.to_string().into()),
        }
    }

    /// Enter in the search box: take the only match, else create the typed name.
    fn submit_chooser(&self, win: &SupervisorWindow) {
        let only = {
            let f = self.form.borrow();
            f.chooser.as_ref().map(|c| c.shown.len()).or(f.case_chooser.as_ref().map(|c| c.shown.len())) == Some(1)
        };
        if only {
            self.pick(win, 0);
        } else if !win.get_chooser_create_text().is_empty() {
            self.create_group(win);
        }
    }

    // ── saving ──

    /// "Made of: a new single" or "Also add a case of this item": what the form asks the database to
    /// create besides the product itself. `write` is adjusted where the pair needs it.
    fn read_packaging(&self, win: &SupervisorWindow, editing: &Option<ProductDetail>, write: &mut ProductWrite) -> Result<Option<Packaging>, String> {
        let role = self.form.borrow().pack.as_ref().map_or(PackRole::None, |i| i.role);
        let units_of = |text: SharedString| -> Result<f64, String> {
            parse_decimal_qty(&text).ok_or_else(|| "Enter how many units are in the case, like 12.".to_string())
        };
        if win.get_form_case() {
            if self.case_kind(win) != CaseKind::NewSingle {
                return Ok(None);
            }
            let units = units_of(win.get_form_case_units())?;
            let mode = if win.get_form_sg_mode_index() == 1 {
                SingleMode::Manual
            } else {
                SingleMode::Follow {
                    premium_pct: parse_pct(&win.get_form_sg_premium()).ok_or_else(|| "Enter the single's premium % as a number, like 20.".to_string())?,
                }
            };
            let typed = if mode == SingleMode::Manual {
                parse_cost(&win.get_form_sg_price()).map_err(|e| e.to_string())?
            } else {
                0
            };
            if role == PackRole::CaseMaster {
                let old = editing.as_ref().and_then(|p| p.case.clone()).ok_or_else(|| "This case has lost its link. Close the dialog and open it again.".to_string())?;
                write.case = Some(CaseSetting { units, single_mode: mode, ..old });
                return Ok(Some(Packaging::PairEdit { single_price_cents: (mode == SingleMode::Manual).then_some(typed) }));
            }
            return Ok(Some(Packaging::AddSingle(NewSingle {
                units,
                barcode: win.get_form_sg_barcode().to_string(),
                name: win.get_form_sg_name().to_string(),
                mode,
                price_cents: typed,
            })));
        }
        let (alias, variant) = {
            let f = self.form.borrow();
            (f.alias_id, f.variant_id)
        };
        if role == PackRole::SingleFollower {
            // choosing a group hands control to it; the case is priced from the group by markup
            return Ok((alias.is_some() || variant.is_some()).then(|| Packaging::JoinGroup(JoinGroup { mode: PriceMode::Markup, price_cents: 0 })));
        }
        if !(win.get_form_pk_available() && win.get_form_pk_on()) {
            return Ok(None);
        }
        let units = units_of(win.get_form_pk_units())?;
        let (mode, typed) = match win.get_form_pk_mode_index() {
            1 => {
                let text = win.get_form_pk_discount();
                if text.trim().is_empty() {
                    return Err("Enter the pack discount as a number, like 10 or 7.5.".to_string());
                }
                let percent = parse_pct(&text).ok_or_else(|| "Enter the pack discount as a number, like 10 or 7.5.".to_string())?;
                (PriceMode::PackDiscount { percent }, 0)
            }
            2 => (PriceMode::Manual, parse_cost(&win.get_form_pk_price()).map_err(|e| e.to_string())?),
            _ => (PriceMode::Markup, 0),
        };
        let case = NewCase { units, barcode: win.get_form_pk_barcode().to_string(), name: win.get_form_pk_name().to_string(), mode, price_cents: typed };
        Ok(Some(match variant {
            Some(variant_group_id) if win.get_form_pk_group_available() && win.get_form_pk_scope_index() == 1 => {
                Packaging::AddGroupCase(NewGroupCase { variant_group_id, case })
            }
            _ => Packaging::AddCase(case),
        }))
    }

    /// Validates the form, asks about anything risky (once), then stores it.
    fn save(&self, win: &SupervisorWindow, confirmed: bool) {
        let cost_cents = match parse_cost(&win.get_form_cost()) {
            Ok(c) => c,
            Err(e) => return win.set_form_error(e.to_string().into()),
        };
        let (alias_group_id, variant_group_id) = {
            let f = self.form.borrow();
            (f.alias_id, f.variant_id)
        };
        let discounts = match self.read_discounts(win) {
            Ok(d) => d,
            Err(msg) => return win.set_form_error(msg.into()),
        };
        let case = match self.read_case(win) {
            Ok(c) => c,
            Err(msg) => return win.set_form_error(msg.into()),
        };
        let draft = ProductDraft {
            sold_by: SoldBy::from_index(win.get_form_sold_by_index()),
            barcode: win.get_form_barcode().to_string(),
            name: win.get_form_name().to_string(),
            cost_cents,
            group_id: self.markup_group_id(win.get_form_group_index()),
            alias_group_id,
            variant_group_id,
            gct: win.get_form_gct(),
            discounts,
            case,
        };
        let mut write = match draft.into_write(self.group_markup(win.get_form_group_index())) {
            Ok(w) => w,
            Err(e) => return win.set_form_error(e.to_string().into()),
        };
        if cost_cents <= 0 {
            write.price_cents = self.kept_price_cents();
        }
        // A case with a typed price keeps exactly that price (its cost still follows the single).
        if let Some(CaseSetting { link: Some(_), mode: PriceMode::Manual, master: Master::Single, .. }) = &write.case {
            match parse_cost(&win.get_form_case_price()) {
                Ok(p) => write.price_cents = p,
                Err(e) => return win.set_form_error(e.to_string().into()),
            }
        }
        // Still exactly the group's numbers: keep the group's price rather than a recalculation.
        if self.at_baseline(win, cost_cents) {
            if let Some(b) = &self.form.borrow().baseline {
                write.price_cents = b.price_cents;
            }
        }

        let editing = self.form.borrow().editing.clone();
        let packaging = match self.read_packaging(win, &editing, &mut write) {
            Ok(k) => k,
            Err(msg) => return win.set_form_error(msg.into()),
        };
        if let Some(k) = &packaging {
            if let Err(e) = k.validate() {
                return win.set_form_error(e.to_string().into());
            }
        }
        if let (Some(original), false) = (&editing, confirmed) {
            if let Some(w) = warnings_for_edit(original, &draft).first() {
                return self.ask(win, Pending::BarcodeChange, "Change barcode?", &w.message(), "Change it", true);
            }
        }

        let pct = self.case_profit_pct();
        // A single cut from a case joins a group: the group takes over, so say what changes first.
        if let (Some(Packaging::JoinGroup(join)), Some(p)) = (&packaging, &editing) {
            if !self.form.borrow().join_ok {
                let group = match (variant_group_id, alias_group_id) {
                    (Some(v), _) => (GroupKind::Variant, v),
                    (None, Some(a)) => (GroupKind::Alias, a),
                    (None, None) => return,
                };
                return match self.ctx.products.preview_join_group(p.id, group, join, pct) {
                    Ok(preview) => {
                        let q = join_question(&preview, &self.currency());
                        self.ask(win, Pending::JoinGroup, "The group takes over", &q, "Join the group", true)
                    }
                    Err(e) => win.set_form_error(e.to_string().into()),
                };
            }
        }

        let joined = matches!(packaging, Some(Packaging::JoinGroup(_)));
        let id = editing.as_ref().map(|p| p.id);
        match self.ctx.products.save(id, &write, packaging.as_ref(), pct) {
            Ok(outcome) => {
                self.form.borrow_mut().join_ok = false;
                win.set_form_open(false);
                (self.reload)();
                let mut lines: Vec<String> = Vec::new();
                let n = outcome.update.repriced_cases.len();
                if n > 0 {
                    let symbol = self.currency();
                    let plural = if n == 1 { "" } else { "s" };
                    lines.push(match &outcome.update.group_sync {
                        Some(g) => format!(
                            "Cost ({}) and price ({}) synced to the group {}.\nLinked case product{plural} repriced: {}",
                            format_money(g.cost_cents, &symbol),
                            format_money(g.price_cents, &symbol),
                            g.group_name,
                            outcome.update.repriced_cases.join(", ")
                        ),
                        None => format!("Cost change cascaded to {n} linked case product{plural}.\nCase selling prices have been recalculated."),
                    });
                }
                if let Some(name) = &outcome.update.repriced_single {
                    lines.push(format!("The single {name} was repriced to follow its case."));
                }
                if outcome.moved_stock != 0.0 {
                    let units = outcome.moved_stock.abs();
                    let plural = if units == 1.0 { "" } else { "s" };
                    let units = pos_core::fmt_qty(units);
                    lines.push(if joined {
                        format!("{units} unit{plural} of stock moved into the group's shared stock.")
                    } else {
                        format!("{units} unit{plural} of stock moved to the new single.")
                    });
                }
                if !lines.is_empty() {
                    let title = if n > 0 && lines.len() == 1 { "Case Prices Updated" } else { "Saved" };
                    self.ask(win, Pending::Notice, title, &lines.join("\n\n"), "OK", false);
                }
            }
            Err(e) => win.set_form_error(e.to_string().into()),
        }
    }

    /// Say under each barcode box that its barcode is taken, without waiting for Save.
    fn check_barcodes(&self, win: &SupervisorWindow) {
        let own_id = self.form.borrow().editing.as_ref().map(|p| p.id);
        let warn = |code: SharedString, own: Option<i64>, other: &str| -> SharedString {
            // a lookup that fails says nothing here; Save still refuses a duplicate
            let owner = self.ctx.products.barcode_owner(&code).ok().flatten();
            barcode_warning(&code, own, owner, other).unwrap_or_default().into()
        };
        let main = win.get_form_barcode();
        win.set_form_barcode_warning(warn(main.clone(), own_id, ""));
        // a locked box shows the product already linked, which is meant to have that barcode
        let single = if win.get_form_sg_locked() { SharedString::default() } else { win.get_form_sg_barcode() };
        win.set_form_sg_barcode_warning(warn(single, None, &main));
        win.set_form_pk_barcode_warning(warn(win.get_form_pk_barcode(), None, &main));
    }

    /// Generate: an in-store barcode no product uses (and not the other barcodes on this form).
    fn generate_barcode(&self, win: &SupervisorWindow, which: i32) {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let on_form: Vec<String> = [win.get_form_barcode(), win.get_form_sg_barcode(), win.get_form_pk_barcode()]
            .into_iter()
            .map(|b| pos_core::clean_code(&b))
            .collect();
        let repo = &self.ctx.products;
        let code = free_in_store_barcode(seed, |c| on_form.iter().any(|b| b == c) || repo.barcode_exists(c).unwrap_or(true));
        match code {
            Some(code) if which == 0 => win.set_form_pk_barcode(code.into()),
            Some(code) => win.set_form_sg_barcode(code.into()),
            None => win.set_form_error("Could not find a free barcode. Try again.".into()),
        }
        self.check_barcodes(win);
        self.refresh_pk(win);
    }

    /// The Unlink button: ask first, then both products stay with the prices they have.
    fn ask_unlink(&self, win: &SupervisorWindow) {
        let id = self.form.borrow().editing.as_ref().map(|p| p.id);
        if let Some(id) = id {
            self.ask(
                win,
                Pending::Unlink { id },
                "Unlink?",
                "Both products stay as ordinary products with the prices they have now. Nothing is deleted, and changing one no longer changes the other.",
                "Unlink",
                true,
            );
        }
    }

    fn do_unlink(&self, win: &SupervisorWindow, id: i64) {
        let detail = match self.ctx.products.get(id) {
            Ok(Some(d)) => d,
            Ok(None) => return (self.reload)(),
            Err(e) => return win.set_form_error(format!("Could not read the product: {e}").into()),
        };
        let write = ProductWrite {
            sold_by: detail.sold_by,
            barcode: detail.barcode.clone(),
            name: detail.name.clone(),
            cost_cents: detail.cost_cents,
            price_cents: detail.price_cents,
            group_id: detail.group_id,
            alias_group_id: detail.alias_group_id,
            variant_group_id: detail.variant_group_id,
            gct: detail.gct,
            discounts: detail.discounts.clone(),
            case: detail.case.clone(),
        };
        match self.ctx.products.save(Some(id), &write, Some(&Packaging::Unlink), self.case_profit_pct()) {
            Ok(_) => {
                win.set_form_open(false);
                (self.reload)();
            }
            Err(e) => {
                win.set_form_open(true);
                win.set_form_error(e.to_string().into());
            }
        }
    }

    fn ask_delete(&self, win: &SupervisorWindow, id: i64, close_form: bool) {
        match self.ctx.products.get(id) {
            Ok(Some(p)) => {
                self.ask(win, Pending::Delete { id, close_form }, "Delete", &format!("Delete '{}'?", p.name), "Delete", true)
            }
            Ok(None) => (self.reload)(),
            Err(e) => win.set_error_text(format!("Could not read the product: {e}").into()),
        }
    }
}

/// Connects the dialog and the row actions of the Products page to storage.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, reload: Rc<dyn Fn()>, slot: crate::groups::ConfirmSlot, user_id: i64) {
    let env = Env {
        weak: win.as_weak(),
        ctx,
        form: Rc::new(RefCell::new(Form {
            made_of: Vec::new(),
            pack: None,
            join_ok: false,
            case_parent: None,
            case_chooser: None,
            stock: None,
            editing: None,
            groups: Vec::new(),
            levels: Vec::new(),
            alias_id: None,
            variant_id: None,
            baseline: None,
            chooser: None,
            pending: Pending::None,
            symbol: "$".into(),
        })),
        reload,
        slot,
        user_id,
    };

    let e = env.clone();
    win.on_add_product(move || e.with(|e, w| e.open(w, None)));
    let e = env.clone();
    win.on_edit_product(move |id| e.with(|e, w| e.open_edit(w, id.into())));
    let e = env.clone();
    win.on_delete_product(move |id| e.with(|e, w| e.ask_delete(w, id.into(), false)));

    let e = env.clone();
    win.on_form_changed(move || e.with(|e, w| e.recalc(w)));
    let e = env.clone();
    win.on_form_save(move || e.with(|e, w| e.save(w, false)));
    let e = env.clone();
    win.on_form_cancel(move || e.with(|_, w| w.set_form_open(false)));
    let e = env.clone();
    win.on_form_delete(move || {
        e.with(|e, w| {
            let id = e.form.borrow().editing.as_ref().map(|p| p.id);
            if let Some(id) = id {
                e.ask_delete(w, id, true);
            }
        })
    });

    let e = env.clone();
    win.on_form_stock_changed(move || {
        e.with(|e, w| {
            let target = e.form.borrow().stock;
            if let Some(target) = target {
                product_stock::preview(w, &e.ctx, target);
            }
        })
    });
    let e = env.clone();
    win.on_form_stock_adjust(move |add| {
        e.with(|e, w| {
            let target = e.form.borrow().stock;
            if let Some(target) = target {
                if product_stock::adjust(w, &e.ctx, target, e.user_id, add) {
                    (e.reload)();
                }
            }
        })
    });
    let e = env.clone();
    win.on_form_pack_changed(move || e.with(|e, w| e.recalc(w)));
    let e = env.clone();
    win.on_form_generate_barcode(move |which| e.with(|e, w| e.generate_barcode(w, which)));
    let e = env.clone();
    win.on_form_barcode_changed(move || e.with(|e, w| e.check_barcodes(w)));
    let e = env.clone();
    win.on_form_unlink(move || e.with(|e, w| e.ask_unlink(w)));
    let e = env.clone();
    win.on_form_case_changed(move || e.with(|e, w| e.case_changed(w)));
    let e = env.clone();
    win.on_form_pick_case_parent(move || e.with(|e, w| e.open_case_chooser(w)));
    let e = env.clone();
    win.on_form_discount_changed(move || e.with(|e, w| e.refresh_discount_summary(w)));
    let e = env.clone();
    win.on_form_pick_alias(move || e.with(|e, w| e.open_chooser(w, GroupKind::Alias)));
    let e = env.clone();
    win.on_form_pick_variant(move || e.with(|e, w| e.open_chooser(w, GroupKind::Variant)));
    let e = env.clone();
    win.on_chooser_searched(move |t| e.with(|e, w| e.refilter(w, &t)));
    let e = env.clone();
    win.on_chooser_submitted(move || e.with(|e, w| e.submit_chooser(w)));
    let e = env.clone();
    win.on_chooser_picked(move |i| e.with(|e, w| e.pick(w, i)));
    let e = env.clone();
    win.on_chooser_none(move || {
        e.with(|e, w| {
            if e.form.borrow().case_chooser.is_some() {
                e.form.borrow_mut().case_parent = None;
                e.close_chooser(w);
                e.show_case_parent(w);
                e.recalc(w);
                return;
            }
            let kind = e.form.borrow().chooser.as_ref().map(|c| c.kind);
            if let Some(kind) = kind {
                e.choose(w, kind, None);
            }
        })
    });
    let e = env.clone();
    win.on_chooser_create(move || e.with(|e, w| e.create_group(w)));
    let e = env.clone();
    win.on_chooser_cancelled(move || e.with(|e, w| e.close_chooser(w)));

    let e = env.clone();
    win.on_confirmed(move || {
        e.with(|e, w| match e.close_confirm(w) {
            Pending::Delete { id, close_form } => match e.ctx.products.delete(id) {
                Ok(_) => {
                    if close_form {
                        w.set_form_open(false);
                    }
                    (e.reload)();
                }
                Err(err) => {
                    let msg = format!("Delete Failed: {err}");
                    if close_form {
                        w.set_form_error(msg.into());
                    } else {
                        w.set_error_text(msg.into());
                    }
                }
            },
            Pending::BarcodeChange => e.save(w, true),
            Pending::JoinGroup => {
                e.form.borrow_mut().join_ok = true;
                e.save(w, true);
            }
            Pending::Unlink { id } => e.do_unlink(w, id),
            Pending::Notice => {}
            // not one of this dialog's questions: another page's Yes/No box
            Pending::None => {
                let action = e.slot.borrow_mut().take();
                if let Some(action) = action {
                    action(w);
                }
            }
        })
    });
    let e = env;
    win.on_cancelled(move || {
        e.with(|e, w| {
            e.close_confirm(w);
            e.slot.borrow_mut().take();
        })
    });
}
