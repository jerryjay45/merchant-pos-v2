//! Saving a case and its single as a pair, in one transaction (the Rust side of the `packaging`
//! argument of Python's `save_product`; the rules are in docs/packaging.md).

use pos_core::{
    quantity::clean_qty,
    case_pricing::{price_case_f, price_single_f, CaseLink, CaseSetting, Master, PriceMode, SingleMode},
    money::to_cents,
    packaging::{JoinGroup, JoinPreview, NewCase, PackInfo, PackProduct, PackRole, Packaging, PackagingOutcome},
    product_edit::{GroupKind, ProductError, ProductWrite, UpdateOutcome},
    repo::StorageError,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::{
    products::{add_tx, check_case_size, units_from_column, units_value, cases_where, dollars, get_detail, group_row, group_table, group_unit, reprice_case, target_group, update_tx, write_error, ProductsDb},
    storage,
};

fn invalid(msg: impl Into<String>) -> ProductError {
    ProductError::Invalid(msg.into())
}

/// The columns of a product that packaging cares about, straight from the table (dollars, not cents).
struct Raw {
    id: i64,
    name: String,
    cost: f64,
    price: f64,
    stock: f64,
    group_id: Option<i64>,
    gct: i64,
    is_case: bool,
    alias_group_id: Option<i64>,
    variant_group_id: Option<i64>,
    case_master: Option<String>,
    case_qty: f64,
    sold_by: Option<String>,
}

fn raw(conn: &Connection, id: i64) -> Result<Option<Raw>, StorageError> {
    conn.query_row(
        "SELECT id, name, cost, selling_price, stock, group_id, gct_applicable, is_case, alias_group_id, variant_group_id,
                case_master, case_qty, sold_by
         FROM products WHERE id = ?1",
        [id],
        |r| {
            Ok(Raw {
                id: r.get(0)?,
                name: r.get(1)?,
                cost: r.get(2)?,
                price: r.get(3)?,
                stock: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                group_id: r.get(5)?,
                gct: r.get(6)?,
                is_case: r.get::<_, i64>(7)? != 0,
                alias_group_id: r.get(8)?,
                variant_group_id: r.get(9)?,
                case_master: r.get(10)?,
                case_qty: units_from_column(r.get(11)?),
                sold_by: r.get(12)?,
            })
        },
    )
    .optional()
    .map_err(storage)
}

/// (name, id) of the case this single follows (a case whose master is the case), if any.
pub(crate) fn case_this_follows(conn: &Connection, single_id: i64) -> Result<Option<(String, i64)>, StorageError> {
    conn.query_row(
        "SELECT name, id FROM products WHERE is_case = 1 AND case_product_id = ?1 AND case_master = 'case'",
        [single_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(storage)
}

/// Refuses a link that would give a family two masters or a loop. `case_id` is None when the case
/// does not exist yet.
pub(crate) fn check_pair(conn: &Connection, case_id: Option<i64>, single_id: i64, master: Master) -> Result<(), ProductError> {
    let Some(s) = raw(conn, single_id)? else {
        return Err(invalid("The single product no longer exists."));
    };
    if case_id == Some(single_id) {
        return Err(invalid("A product can't be a case of itself."));
    }
    if s.is_case {
        return Err(invalid(format!("{} is a case itself, so it can't be the single of another case.", s.name)));
    }
    let others: Vec<(i64, String, Option<String>)> = {
        let mut stmt = conn
            .prepare("SELECT id, name, case_master FROM products WHERE is_case = 1 AND case_product_id = ?1 AND (?2 IS NULL OR id != ?2)")
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![single_id, case_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        rows
    };
    let following: Vec<&(i64, String, Option<String>)> = others.iter().filter(|o| o.2.as_deref() == Some("case")).collect();
    if master == Master::Case {
        if s.alias_group_id.is_some() || s.variant_group_id.is_some() {
            return Err(invalid(format!("{} is in an alias or variant group. A single that follows a case can't also be in a group.", s.name)));
        }
        if let Some(f) = following.first() {
            return Err(invalid(format!("{} already follows the case {}.", s.name, f.1)));
        }
        if !others.is_empty() {
            return Err(invalid(format!("{} already has cases that are priced from it, so it can't also follow a case.", s.name)));
        }
    } else if let Some(f) = following.first() {
        return Err(invalid(format!("{} follows the case {}, so it can't be the master of another case.", s.name, f.1)));
    }
    Ok(())
}

/// (cost, price) of a product as it is sold, in dollars: its group's if it is in one.
fn effective_unit(conn: &Connection, id: i64) -> Result<(f64, f64), StorageError> {
    Ok(conn
        .query_row(
            "SELECT COALESCE(vg.cost, ag.cost, p.cost), COALESCE(vg.selling_price, ag.selling_price, p.selling_price)
             FROM products p
             LEFT JOIN alias_groups   ag ON ag.id = p.alias_group_id
             LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id
             WHERE p.id = ?1",
            [id],
            |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)),
        )
        .optional()
        .map_err(storage)?
        .unwrap_or((0.0, 0.0)))
}

/// Reprices the single that follows a shop-entered case (case_master = 'case'). Returns its name.
pub(crate) fn cascade_case_to_single(conn: &Connection, case_id: i64) -> Result<Option<String>, StorageError> {
    let case = conn
        .query_row(
            "SELECT cost, selling_price, case_qty, case_master, case_product_id, single_price_mode, single_premium_pct
             FROM products WHERE id = ?1 AND is_case = 1",
            [case_id],
            |r| {
                Ok((
                    r.get::<_, f64>(0)?,
                    r.get::<_, f64>(1)?,
                    units_from_column(r.get(2)?),
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<f64>>(6)?,
                ))
            },
        )
        .optional()
        .map_err(storage)?;
    let Some((cost, price, units, master, Some(single_id), mode, premium)) = case else { return Ok(None) };
    if master.as_deref() != Some("case") || cost <= 0.0 {
        return Ok(None);
    }
    let Some(single) = raw(conn, single_id)? else { return Ok(None) };
    let mode = crate::products::single_mode_from_columns(mode, premium);
    let (new_cost, new_price) = price_single_f(cost, price, units, mode, single.price);
    conn.execute(
        "UPDATE products SET cost = ?1, selling_price = ?2, updated_at = datetime('now', 'localtime') WHERE id = ?3",
        params![new_cost, new_price, single_id],
    )
    .map_err(storage)?;
    Ok(Some(single.name))
}

fn mode_columns(mode: PriceMode) -> (Option<&'static str>, Option<f64>) {
    match mode {
        PriceMode::Markup => (None, None),
        PriceMode::PackDiscount { percent } => (Some("pack_discount"), Some(percent)),
        PriceMode::Manual => (Some("manual"), None),
    }
}

fn log_adjustment(conn: &Connection, product: Option<i64>, group: Option<i64>, change: f64, reason: &str) -> Result<(), StorageError> {
    conn.execute(
        "INSERT INTO stock_adjustments (product_id, variant_group_id, qty_change, reason) VALUES (?1, ?2, ?3, ?4)",
        params![product, group, change, reason],
    )
    .map_err(storage)?;
    Ok(())
}

fn write(tx: &Transaction, id: Option<i64>, p: &ProductWrite, pct: f64, allow_follower_group: bool) -> Result<(i64, UpdateOutcome), ProductError> {
    match id {
        None => Ok((add_tx(tx, p, pct)?, UpdateOutcome::default())),
        Some(id) => Ok((id, update_tx(tx, id, p, pct, allow_follower_group)?)),
    }
}

/// Inserts the new case of a single product or variant group.
fn insert_case(tx: &Transaction, c: &NewCase, now: &Raw, cost: f64, price: f64, link: CaseLink) -> Result<i64, ProductError> {
    let (mode, pct) = mode_columns(c.mode);
    let (product, group) = match link {
        CaseLink::Product(id) => (Some(id), None),
        CaseLink::VariantGroup(id) => (None, Some(id)),
    };
    let barcode = pos_core::packaging::clean_code(&c.barcode);
    tx.execute(
        "INSERT INTO products (barcode, name, cost, selling_price, group_id, gct_applicable, is_case, case_qty,
                               case_product_id, case_variant_group_id, case_price_mode, pack_discount_pct)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, ?10, ?11)",
        params![barcode, pos_core::packaging::clean_code(&c.name), cost, price, now.group_id, now.gct, units_value(c.units), product, group, mode, pct],
    )
    .map_err(|e| write_error(e, &barcode))?;
    Ok(tx.last_insert_rowid())
}

fn check_not_a_case(before: &Option<Raw>, p: &ProductWrite) -> Result<(), ProductError> {
    if before.as_ref().is_some_and(|b| b.is_case) {
        return Err(invalid("This product is a case, so a case can't be added to it."));
    }
    if p.case.is_some() {
        return Err(invalid("A case can't have a case of its own."));
    }
    Ok(())
}

pub(crate) fn save(db: &ProductsDb, id: Option<i64>, p: &ProductWrite, packaging: Option<&Packaging>, pct: f64) -> Result<PackagingOutcome, ProductError> {
    if let Some(k) = packaging {
        k.validate()?;
    }
    let mut conn = db.conn.lock().map_err(storage)?;
    let tx = conn.transaction().map_err(storage)?;
    let before = match id {
        Some(i) => Some(raw(&tx, i)?.ok_or(ProductError::NotFound)?),
        None => None,
    };
    let mut p = p.clone();
    let mut out = PackagingOutcome::default();

    match packaging {
        None => {
            let (pid, upd) = write(&tx, id, &p, pct, false)?;
            out.id = pid;
            out.update = upd;
        }

        Some(Packaging::Unlink) => {
            if !before.as_ref().is_some_and(|b| b.is_case) {
                return Err(invalid("Only a case can be unlinked."));
            }
            p.case = None;
            let (pid, upd) = write(&tx, id, &p, pct, false)?;
            out.id = pid;
            out.update = upd;
        }

        Some(Packaging::AddSingle(s)) => {
            if let Some(b) = &before {
                if b.is_case {
                    return Err(invalid("This product is already a case. Unlink it first to change how it is linked."));
                }
                let has_case: Option<String> = tx
                    .query_row("SELECT name FROM products WHERE is_case = 1 AND case_product_id = ?1", [b.id], |r| r.get(0))
                    .optional()
                    .map_err(storage)?;
                if let Some(name) = has_case {
                    return Err(invalid(format!("{} already has a case ({name}), so it can't become a case itself.", b.name)));
                }
                if b.alias_group_id.is_some() || b.variant_group_id.is_some() || target_group(&p).is_some() {
                    return Err(invalid("A case can't be in an alias or variant group. Take it out of the group first."));
                }
            }
            p.alias_group_id = None;
            p.variant_group_id = None;
            let mut case = CaseSetting::new(None, s.units, PriceMode::Markup);
            case.master = Master::Case;
            case.single_mode = s.mode;
            p.case = Some(case);
            let (pid, upd) = write(&tx, id, &p, pct, false)?;
            out.id = pid;
            out.update = upd;

            let now = raw(&tx, pid)?.ok_or(ProductError::NotFound)?;
            let typed = dollars(s.price_cents);
            let (cost, mut price) = price_single_f(now.cost, now.price, s.units, s.mode, typed);
            if s.mode == SingleMode::Manual {
                price = typed;
            }
            let moved = before.as_ref().map_or(0.0, |b| clean_qty(b.stock * s.units));
            let barcode = pos_core::packaging::clean_code(&s.barcode);
            tx.execute(
                "INSERT INTO products (barcode, name, cost, selling_price, group_id, gct_applicable, stock, sold_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![barcode, pos_core::packaging::clean_code(&s.name), cost, price, now.group_id, now.gct, moved, now.sold_by],
            )
            .map_err(|e| write_error(e, &barcode))?;
            let single_id = tx.last_insert_rowid();
            tx.execute("UPDATE products SET case_product_id = ?1, stock = 0 WHERE id = ?2", params![single_id, pid]).map_err(storage)?;
            if let Some(b) = before.as_ref().filter(|b| b.stock != 0.0) {
                out.moved_stock = moved;
                log_adjustment(&tx, Some(pid), None, -b.stock, "Converted to a case")?;
                log_adjustment(&tx, Some(single_id), None, moved, "Cut from the case")?;
            }
            out.created_id = Some(single_id);
        }

        Some(Packaging::AddCase(c)) => {
            check_not_a_case(&before, &p)?;
            let (pid, upd) = write(&tx, id, &p, pct, false)?;
            out.id = pid;
            out.update = upd;
            check_pair(&tx, None, pid, Master::Single)?;
            let (ucost, uprice) = effective_unit(&tx, pid)?;
            let typed = dollars(c.price_cents);
            let (cost, mut price) = price_case_f(0.0, typed, ucost, uprice, c.units, c.mode, pct);
            if c.mode == PriceMode::Manual {
                price = typed;
            }
            let now = raw(&tx, pid)?.ok_or(ProductError::NotFound)?;
            out.created_id = Some(insert_case(&tx, c, &now, cost, price, CaseLink::Product(pid))?);
        }

        Some(Packaging::AddGroupCase(g)) => {
            let group = tx
                .query_row("SELECT cost, selling_price FROM variant_groups WHERE id = ?1", [g.variant_group_id], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)))
                .optional()
                .map_err(storage)?
                .ok_or_else(|| invalid("Pick the variant group the case is made of."))?;
            check_not_a_case(&before, &p)?;
            let (pid, upd) = write(&tx, id, &p, pct, false)?;
            out.id = pid;
            out.update = upd;
            let typed = dollars(g.case.price_cents);
            let (cost, mut price) = price_case_f(0.0, typed, group.0, group.1, g.case.units, g.case.mode, pct);
            if g.case.mode == PriceMode::Manual {
                price = typed;
            }
            let now = raw(&tx, pid)?.ok_or(ProductError::NotFound)?;
            out.created_id = Some(insert_case(&tx, &g.case, &now, cost, price, CaseLink::VariantGroup(g.variant_group_id))?);
        }

        Some(Packaging::JoinGroup(j)) => {
            let group = target_group(&p).ok_or_else(|| invalid("Pick one alias group or one variant group."))?;
            let before = before.as_ref();
            let check = check_join(&tx, before, group, j)?;
            let (pid, mut upd) = write(&tx, id, &p, pct, true)?;
            out.id = pid;
            out.moved_stock = apply_join(&tx, pid, &check, j, pct, &mut upd)?;
            out.update = upd;
        }

        Some(Packaging::PairEdit { single_price_cents }) => {
            let case = p.case.clone();
            if let Some(CaseSetting { master: Master::Case, single_mode: SingleMode::Manual, link: Some(CaseLink::Product(single)), .. }) = case {
                let typed = single_price_cents.map(dollars).unwrap_or(0.0);
                if typed <= 0.0 {
                    return Err(invalid("Enter the single's price."));
                }
                tx.execute(
                    "UPDATE products SET selling_price = ?1, updated_at = datetime('now', 'localtime') WHERE id = ?2",
                    params![pos_core::round_money(typed), single],
                )
                .map_err(storage)?;
            }
            let (pid, upd) = write(&tx, id, &p, pct, false)?;
            out.id = pid;
            out.update = upd;
        }
    }
    for cid in [Some(out.id), out.created_id].into_iter().flatten() {
        check_case_size(&tx, cid)?;
    }
    tx.commit().map_err(storage)?;
    Ok(out)
}

/// What a join needs, checked before anything is written.
struct JoinCheck {
    case: Raw,
    kind: GroupKind,
    gid: i64,
    group_name: String,
    group_cost: f64,
    group_price: f64,
    group_stock: f64,
}

fn check_join(conn: &Connection, before: Option<&Raw>, group: (GroupKind, i64), j: &JoinGroup) -> Result<JoinCheck, ProductError> {
    let Some(before) = before else { return Err(invalid("Only an existing single can join a group this way.")) };
    if before.is_case {
        return Err(invalid("A case can't be in an alias or variant group."));
    }
    let case_id: Option<i64> = conn
        .query_row("SELECT id FROM products WHERE is_case = 1 AND case_product_id = ?1 AND case_master = 'case'", [before.id], |r| r.get(0))
        .optional()
        .map_err(storage)?;
    let Some(case) = case_id.map(|c| raw(conn, c)).transpose()?.flatten() else {
        return Err(invalid(format!("{} doesn't follow a case, so there is nothing to hand over.", before.name)));
    };
    let (kind, gid) = group;
    let sql = match kind {
        GroupKind::Variant => "SELECT name, cost, selling_price, stock FROM variant_groups WHERE id = ?1",
        GroupKind::Alias => "SELECT name, cost, selling_price, 0 FROM alias_groups WHERE id = ?1",
    };
    let (group_name, group_cost, group_price, group_stock): (String, f64, f64, f64) = conn
        .query_row(sql, [gid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<f64>>(3)?.unwrap_or(0.0))))
        .optional()
        .map_err(storage)?
        .ok_or_else(|| invalid("That group no longer exists."))?;
    if group_cost <= 0.0 {
        return Err(invalid(format!("The group {group_name} has no cost yet, so it can't price the case. Set the group's cost first.")));
    }
    let _ = j;
    Ok(JoinCheck { case, kind, gid, group_name, group_cost, group_price, group_stock })
}

/// The single `pid` has just been put in its group: hand the case over to the group, move a
/// variant group's stock, and re-price the case from the group. Returns the stock moved.
fn apply_join(tx: &Transaction, pid: i64, c: &JoinCheck, j: &JoinGroup, pct: f64, out: &mut UpdateOutcome) -> Result<f64, ProductError> {
    let (mode, mode_pct) = mode_columns(j.mode);
    let typed = pos_core::round_money(dollars(j.price_cents));
    tx.execute(
        "UPDATE products SET case_master = NULL, case_price_mode = ?1, pack_discount_pct = ?2,
                single_price_mode = NULL, single_premium_pct = NULL,
                selling_price = CASE WHEN ?3 = 'manual' THEN ?4 ELSE selling_price END,
                updated_at = datetime('now', 'localtime')
         WHERE id = ?5",
        params![mode, mode_pct, mode.unwrap_or("markup"), typed, c.case.id],
    )
    .map_err(storage)?;
    let now = raw(tx, pid)?.ok_or(ProductError::NotFound)?;
    let mut moved = 0.0;
    if c.kind == GroupKind::Variant && now.stock != 0.0 {
        moved = now.stock;
        tx.execute("UPDATE variant_groups SET stock = ROUND(stock + ?1, 3) WHERE id = ?2", params![moved, c.gid]).map_err(storage)?;
        tx.execute("UPDATE products SET stock = 0 WHERE id = ?1", [pid]).map_err(storage)?;
        log_adjustment(tx, Some(pid), None, -moved, "Joined a variant group")?;
        log_adjustment(tx, None, Some(c.gid), moved, &format!("{} joined the group", now.name))?;
    }
    let unit = group_unit(tx, c.kind, c.gid)?;
    for row in cases_where(tx, "id = ?1", c.case.id)? {
        if reprice_case(tx, &row, unit, pct)? {
            out.repriced_cases.push(row.name);
        }
    }
    Ok(moved)
}

pub(crate) fn preview_join_group(conn: &Connection, single_id: i64, group: (GroupKind, i64), j: &JoinGroup, pct: f64) -> Result<JoinPreview, ProductError> {
    j.mode_ok()?;
    let before = raw(conn, single_id)?;
    let c = check_join(conn, before.as_ref(), group, j)?;
    let typed = dollars(j.price_cents);
    let (cost, mut price) = price_case_f(c.case.cost, typed, c.group_cost, c.group_price, c.case.case_qty, j.mode, pct);
    if j.mode == PriceMode::Manual {
        price = pos_core::round_money(typed);
    }
    let before = before.expect("checked by check_join");
    let moved = if c.kind == GroupKind::Variant { before.stock } else { 0.0 };
    Ok(JoinPreview {
        single: before.name,
        group: c.group_name,
        group_kind: c.kind,
        case_name: c.case.name,
        units: c.case.case_qty,
        old_cost_cents: to_cents(c.case.cost),
        old_price_cents: to_cents(c.case.price),
        new_cost_cents: to_cents(cost),
        new_price_cents: to_cents(price),
        moved_stock: moved,
        group_stock_before: c.group_stock,
        group_stock_after: clean_qty(c.group_stock + moved),
    })
}

fn pack_product(conn: &Connection, id: i64) -> Result<Option<PackProduct>, StorageError> {
    let Some(d) = get_detail(conn, id).map_err(storage)? else { return Ok(None) };
    let stock = raw(conn, id)?.map_or(0.0, |r| r.stock);
    Ok(Some(PackProduct { id: d.id, name: d.name, barcode: d.barcode, cost_cents: d.cost_cents, price_cents: d.price_cents, stock, case: d.case }))
}

pub(crate) fn pack_info(conn: &Connection, id: i64) -> Result<PackInfo, StorageError> {
    let mut info = PackInfo { role: PackRole::None, single: None, case: None, cases: Vec::new() };
    let Some(p) = raw(conn, id)? else { return Ok(info) };
    if p.is_case {
        let (link, master): (Option<i64>, Option<String>) = conn
            .query_row("SELECT case_product_id, case_variant_group_id IS NOT NULL FROM products WHERE id = ?1", [id], |r| {
                Ok((r.get::<_, Option<i64>>(0)?, if r.get::<_, i64>(1)? != 0 { Some("group".to_string()) } else { None }))
            })
            .map_err(storage)?;
        if master.is_some() {
            info.role = PackRole::CaseOfVariantGroup;
        } else if let Some(single) = link {
            info.single = pack_product(conn, single)?;
            info.role = if p.case_master.as_deref() == Some("case") { PackRole::CaseMaster } else { PackRole::CaseOfSingle };
        }
        return Ok(info);
    }
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM products WHERE is_case = 1 AND case_product_id = ?1 ORDER BY case_qty, name").map_err(storage)?;
        let rows = stmt.query_map([id], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        rows
    };
    let mut cases = Vec::new();
    for c in ids {
        if let Some(pp) = pack_product(conn, c)? {
            cases.push(pp);
        }
    }
    if let Some(f) = cases.iter().position(|c| c.case.as_ref().is_some_and(|s| s.master == Master::Case)) {
        info.role = PackRole::SingleFollower;
        info.case = Some(cases.swap_remove(f));
    } else if !cases.is_empty() {
        info.role = PackRole::SingleMaster;
        info.cases = cases;
    }
    Ok(info)
}

#[allow(dead_code)]
fn unused(_: &str) {
    let _ = group_row;
    let _ = group_table;
}
