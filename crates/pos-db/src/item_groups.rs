//! Alias and variant groups: the list, the New / Edit form's operations and deleting a group. The
//! rules are the Python app's (`core/db_products.py`: `save_item_group`, `_release_members`,
//! `list_groupable_products`, `item_group_change_notes`, `delete_variant_group`).

use pos_core::{
    catalog::{GroupDeletePreview, ItemGroupRow, ListPage, ListQuery},
    item_group_form::{ChangeNotes, GroupDetail, GroupMember, GroupSave, GroupSaved, GroupSlot, Groupable},
    money::to_cents,
    quantity::clean_qty,
    product_edit::{GroupKind, ProductError},
    repo::StorageError,
};
use rusqlite::{params, Connection, OptionalExtension};

use crate::{
    products::{cascade_alias_group, cascade_variant_group, dollars, group_table, like_literal},
    storage,
};

fn member_column(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "alias_group_id",
        GroupKind::Variant => "variant_group_id",
    }
}

fn label(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "alias",
        GroupKind::Variant => "variant",
    }
}

fn invalid(msg: impl Into<String>) -> ProductError {
    ProductError::Invalid(msg.into())
}

const KINDS: [GroupKind; 2] = [GroupKind::Alias, GroupKind::Variant];

/// A single that follows a case (the case is its master) has its master already.
const NOT_A_FOLLOWER: &str = "NOT EXISTS (SELECT 1 FROM products c WHERE c.is_case = 1 AND c.case_product_id = p.id AND c.case_master = 'case')";

pub(crate) fn item_groups(conn: &Connection, kind: GroupKind, q: &ListQuery) -> Result<ListPage<ItemGroupRow>, StorageError> {
    let (table, col) = (group_table(kind), member_column(kind));
    let like = like_literal(q.search.trim());
    let total: i64 = conn
        .query_row(&format!("SELECT COUNT(*) FROM {table} WHERE name LIKE ?1 ESCAPE '\\'"), [&like], |r| r.get(0))
        .map_err(storage)?;
    let stock = if kind == GroupKind::Variant { "g.stock" } else { "0" };
    let sql = format!(
        "SELECT g.id, g.name, g.cost, g.selling_price, {stock}, (SELECT COUNT(*) FROM products p WHERE p.{col} = g.id)
         FROM (SELECT * FROM {table} WHERE name LIKE ?1 ESCAPE '\\' ORDER BY name LIMIT ?2 OFFSET ?3) g
         ORDER BY g.name"
    );
    let mut stmt = conn.prepare(&sql).map_err(storage)?;
    let rows = stmt
        .query_map(params![like, q.limit, q.offset], |r| {
            Ok(ItemGroupRow {
                id: r.get(0)?,
                name: r.get(1)?,
                cost_cents: to_cents(r.get::<_, f64>(2)?),
                price_cents: to_cents(r.get::<_, f64>(3)?),
                stock: (kind == GroupKind::Variant).then(|| r.get::<_, f64>(4)).transpose()?,
                members: r.get::<_, i64>(5)? as u32,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(ListPage { rows, total: total.max(0) as u64 })
}

/// The group's own numbers and discounts.
struct GroupData {
    name: String,
    cost: f64,
    price: f64,
    stock: f64,
    level: [Option<i64>; 2],
    qty: [Option<i64>; 2],
    pct: [Option<f64>; 2],
}

impl GroupData {
    /// Does the group have anything in this slot (a level, or a typed quantity or percent)?
    fn has_slot(&self, n: usize) -> bool {
        self.level[n].is_some() || self.qty[n].is_some() || self.pct[n].is_some()
    }
}

fn load(conn: &Connection, kind: GroupKind, id: i64) -> Result<Option<GroupData>, StorageError> {
    let stock = if kind == GroupKind::Variant { "stock" } else { "0" };
    conn.query_row(
        &format!(
            "SELECT name, cost, selling_price, {stock}, discount_level1_id, discount_level2_id,
                    inline_discount1_qty, inline_discount1_pct, inline_discount2_qty, inline_discount2_pct
             FROM {} WHERE id = ?1",
            group_table(kind)
        ),
        [id],
        |r| {
            Ok(GroupData {
                name: r.get(0)?,
                cost: r.get(1)?,
                price: r.get(2)?,
                stock: r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
                level: [r.get(4)?, r.get(5)?],
                qty: [r.get(6)?, r.get(8)?],
                pct: [r.get(7)?, r.get(9)?],
            })
        },
    )
    .optional()
    .map_err(storage)
}

fn names_of(conn: &Connection, sql: &str, id: i64) -> Result<Vec<String>, StorageError> {
    let mut stmt = conn.prepare(sql).map_err(storage)?;
    let rows = stmt.query_map([id], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<String>, _>>().map_err(storage)?;
    Ok(rows)
}

/// What is shown before a delete. A variant group that a case is made of is refused with the reason.
fn preview_in(conn: &Connection, kind: GroupKind, id: i64) -> Result<(GroupData, GroupDeletePreview), ProductError> {
    let col = member_column(kind);
    let g = load(conn, kind, id)?.ok_or_else(|| invalid("That group no longer exists."))?;
    if kind == GroupKind::Variant {
        let cases = names_of(conn, "SELECT name FROM products WHERE case_variant_group_id = ?1 ORDER BY name", id)?;
        if !cases.is_empty() {
            let one = cases.len() == 1;
            return Err(invalid(format!(
                "This group is the variant group of the case{} {}. Open {} in Products and choose a different variant group (or Unlink or delete it), then delete this group.",
                if one { "" } else { "s" },
                cases.join(", "),
                if one { "the case" } else { "each case" },
            )));
        }
    }
    let member_count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM products WHERE {col} = ?1"), [id], |r| r.get(0)).map_err(storage)?;
    let members = names_of(conn, &format!("SELECT name FROM products WHERE {col} = ?1 ORDER BY name LIMIT 5"), id)?;
    let preview = GroupDeletePreview {
        kind,
        name: g.name.clone(),
        member_count: member_count as u32,
        members,
        cost_cents: to_cents(g.cost),
        price_cents: to_cents(g.price),
        stock: g.stock,
        has_discounts: g.has_slot(0) || g.has_slot(1),
    };
    Ok((g, preview))
}

pub(crate) fn preview_delete(conn: &Connection, kind: GroupKind, id: i64) -> Result<GroupDeletePreview, ProductError> {
    preview_in(conn, kind, id).map(|(_, p)| p)
}

fn num<T: std::fmt::Debug>(v: &Option<T>) -> String {
    v.as_ref().map_or("NULL".to_string(), |x| format!("{x:?}"))
}

/// Before a group goes (or a product leaves it), copy what it gave its members onto them so what
/// the till charges does not change: its cost and price (a member's own columns can be stale while
/// the group is the authority) and its discounts. A discount slot is copied as a whole, and only
/// when the group has one in that slot. `only` limits this to those members.
fn release_members(conn: &Connection, kind: GroupKind, group_id: i64, only: Option<&[i64]>) -> Result<(), StorageError> {
    let Some(g) = load(conn, kind, group_id)? else { return Ok(()) };
    let col = member_column(kind);
    let filter = match only {
        Some([]) => return Ok(()),
        Some(ids) => format!(" AND id IN ({})", ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")),
        None => String::new(),
    };
    conn.execute(
        &format!(
            "UPDATE products SET cost = CASE WHEN ?1 > 0 THEN ?1 ELSE cost END,
                                 selling_price = CASE WHEN ?2 > 0 THEN ?2 ELSE selling_price END,
                                 updated_at = datetime('now', 'localtime')
             WHERE {col} = ?3 AND is_case = 0{filter}"
        ),
        params![g.cost, g.price, group_id],
    )
    .map_err(storage)?;
    for n in 0..2 {
        if !g.has_slot(n) {
            continue;
        }
        let k = n + 1;
        // the group's rule has no dates, so a date window the product had on its own slot goes
        conn.execute(
            &format!(
                "UPDATE products SET discount_level{k}_id = {}, inline_discount{k}_qty = {}, inline_discount{k}_pct = {},
                                     discount{k}_starts = NULL, discount{k}_ends = NULL
                 WHERE {col} = ?1 AND is_case = 0{filter}",
                num(&g.level[n]),
                num(&g.qty[n]),
                num(&g.pct[n])
            ),
            [group_id],
        )
        .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn delete(conn: &mut Connection, kind: GroupKind, id: i64) -> Result<GroupDeletePreview, ProductError> {
    let tx = conn.transaction().map_err(storage)?;
    let (_, preview) = preview_in(&tx, kind, id)?;
    release_members(&tx, kind, id, None)?;
    if kind == GroupKind::Variant {
        // the shared stock lived on the group; the products go back to their own, which starts at 0
        tx.execute("UPDATE products SET stock = 0 WHERE variant_group_id = ?1", [id]).map_err(storage)?;
    }
    tx.execute(&format!("DELETE FROM {} WHERE id = ?1", group_table(kind)), [id]).map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok(preview)
}

// ── the New / Edit form ────────────────────────────────────────────────────────────────────

fn slot_of(level: Option<i64>, qty: Option<i64>, pct: Option<f64>) -> GroupSlot {
    match (qty, pct, level) {
        (Some(q), Some(p), _) if q > 0 && p > 0.0 => GroupSlot::Typed { qty: q, pct: p },
        (_, _, Some(l)) => GroupSlot::Level(l),
        _ => GroupSlot::Empty,
    }
}

pub(crate) fn detail(conn: &Connection, kind: GroupKind, id: i64) -> Result<Option<GroupDetail>, StorageError> {
    let Some(g) = load(conn, kind, id)? else { return Ok(None) };
    let col = member_column(kind);
    let mut stmt = conn
        .prepare(&format!("SELECT id, barcode, name, stock, group_id FROM products WHERE {col} = ?1 ORDER BY name COLLATE NOCASE"))
        .map_err(storage)?;
    let members = stmt
        .query_map([id], |r| {
            Ok(GroupMember { id: r.get(0)?, barcode: r.get(1)?, name: r.get(2)?, stock: r.get::<_, Option<f64>>(3)?.unwrap_or(0.0), markup_group_id: r.get(4)? })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(Some(GroupDetail {
        id,
        kind,
        name: g.name.clone(),
        cost: g.cost,
        price_cents: to_cents(g.price),
        slots: [slot_of(g.level[0], g.qty[0], g.pct[0]), slot_of(g.level[1], g.qty[1], g.pct[1])],
        members,
    }))
}

pub(crate) fn groupable(conn: &Connection, kind: GroupKind, group_id: Option<i64>, search: &str, limit: u32) -> Result<Vec<Groupable>, StorageError> {
    let col = member_column(kind);
    let q = search.trim();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT p.id, p.barcode, p.name, p.stock, p.group_id,
                    (p.{col} IS NOT NULL AND p.{col} = ?1) AS in_group,
                    p.alias_group_id, p.variant_group_id, ag.name, vg.name
             FROM products p
             LEFT JOIN alias_groups ag ON ag.id = p.alias_group_id
             LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id
             WHERE p.is_case = 0 AND {NOT_A_FOLLOWER}
               AND (?2 = '' OR instr(upper(p.name), upper(?2)) > 0 OR instr(upper(p.barcode), upper(?2)) > 0)
             ORDER BY in_group DESC, p.name COLLATE NOCASE
             LIMIT ?3"
        ))
        .map_err(storage)?;
    let rows = stmt
        .query_map(params![group_id.unwrap_or(-1), q, limit], |r| {
            let alias: Option<i64> = r.get(6)?;
            let variant: Option<i64> = r.get(7)?;
            let (an, vn): (Option<String>, Option<String>) = (r.get(8)?, r.get(9)?);
            let other = match (alias, variant) {
                (Some(a), _) if !(kind == GroupKind::Alias && Some(a) == group_id) => Some((GroupKind::Alias, a, an.unwrap_or_default())),
                (_, Some(v)) if !(kind == GroupKind::Variant && Some(v) == group_id) => Some((GroupKind::Variant, v, vn.unwrap_or_default())),
                _ => None,
            };
            Ok(Groupable {
                id: r.get(0)?,
                barcode: r.get(1)?,
                name: r.get(2)?,
                stock: r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
                markup_group_id: r.get(4)?,
                in_group: r.get::<_, i64>(5)? != 0,
                other,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

pub(crate) fn notes(conn: &Connection, kind: GroupKind, group_id: Option<i64>, add: &[i64], moves: &[i64], remove: &[i64]) -> Result<ChangeNotes, StorageError> {
    let mut out = ChangeNotes::default();
    for pid in add {
        let row = conn
            .query_row(
                "SELECT p.name, p.stock, p.alias_group_id, p.variant_group_id, ag.name, vg.name
                 FROM products p LEFT JOIN alias_groups ag ON ag.id = p.alias_group_id
                 LEFT JOIN variant_groups vg ON vg.id = p.variant_group_id WHERE p.id = ?1",
                [pid],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<f64>>(1)?.unwrap_or(0.0),
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(storage)?;
        let Some((name, stock, alias, variant, an, vn)) = row else { continue };
        let mine = if kind == GroupKind::Alias { alias } else { variant };
        if group_id.is_some() && mine == group_id {
            continue;
        }
        if moves.contains(pid) && (alias.is_some() || variant.is_some()) {
            out.moved.push((name, an.or(vn).unwrap_or_default()));
        }
        if kind == GroupKind::Variant {
            out.stock_in = clean_qty(out.stock_in + stock);
        }
    }
    for _ in remove {
        out.removed += 1;
        if kind == GroupKind::Variant {
            out.removed_lose_stock += 1;
        }
    }
    Ok(out)
}

/// A discount slot as the group columns hold it: a saved level, or a typed "qty for pct %", or empty.
fn check_slot(conn: &Connection, n: usize, slot: GroupSlot) -> Result<(Option<i64>, Option<i64>, Option<f64>), ProductError> {
    match slot {
        GroupSlot::Empty => Ok((None, None, None)),
        GroupSlot::Level(id) => {
            let found: Option<i64> = conn.query_row("SELECT 1 FROM discount_levels WHERE id = ?1", [id], |r| r.get(0)).optional().map_err(storage)?;
            if found.is_none() {
                return Err(invalid(format!("Discount {n}: that level no longer exists.")));
            }
            Ok((Some(id), None, None))
        }
        GroupSlot::Typed { qty, pct } => {
            if qty < 1 || !(pct > 0.0 && pct < 100.0) {
                return Err(invalid(format!("Discount {n}: type a quantity of 1 or more and a percent between 0 and 100.")));
            }
            Ok((None, Some(qty), Some(pct)))
        }
    }
}

pub(crate) fn save(conn: &mut Connection, kind: GroupKind, s: &GroupSave, case_profit_pct: f64) -> Result<GroupSaved, ProductError> {
    let (col, table) = (member_column(kind), group_table(kind));
    let dedupe = |v: &[i64]| {
        let mut seen = Vec::new();
        for id in v {
            if !seen.contains(id) {
                seen.push(*id);
            }
        }
        seen
    };
    let (add, remove) = (dedupe(&s.add), dedupe(&s.remove));
    let clean = s.name.trim().to_uppercase();
    if clean.is_empty() {
        return Err(invalid("Type a name for the group."));
    }
    if s.cost < 0.0 || s.price_cents < 0 {
        return Err(invalid("Cost and price can't be negative."));
    }
    if add.iter().any(|a| remove.contains(a)) {
        return Err(invalid("A product can't be added and taken out in the same save."));
    }
    let word = label(kind);
    let mut out = GroupSaved { id: s.id.unwrap_or(0), created: s.id.is_none(), ..GroupSaved::default() };

    let tx = conn.transaction().map_err(storage)?;
    let dupe: Option<i64> = tx
        .query_row(&format!("SELECT id FROM {table} WHERE name = ?1 AND id IS NOT ?2"), params![clean, s.id], |r| r.get(0))
        .optional()
        .map_err(storage)?;
    if dupe.is_some() {
        return Err(invalid(format!("{} {word} group named \"{clean}\" already exists.", if kind == GroupKind::Alias { "An" } else { "A" })));
    }
    // a slot that was not given is not touched; an empty one is cleared
    let mut slot_sql: Vec<String> = Vec::new();
    for (i, slot) in s.slots.iter().enumerate() {
        if let Some(slot) = slot {
            let n = i + 1;
            let (level, qty, pct) = check_slot(&tx, n, *slot)?;
            slot_sql.push(format!(
                "discount_level{n}_id = {}, inline_discount{n}_qty = {}, inline_discount{n}_pct = {}",
                num(&level),
                num(&qty),
                num(&pct)
            ));
        }
    }
    let (cost, price) = (s.cost, dollars(s.price_cents));
    let group_id = match s.id {
        None => {
            tx.execute(&format!("INSERT INTO {table} (name, cost, selling_price) VALUES (?1, ?2, ?3)"), params![clean, cost, price]).map_err(storage)?;
            let id = tx.last_insert_rowid();
            if !slot_sql.is_empty() {
                tx.execute(&format!("UPDATE {table} SET {} WHERE id = ?1", slot_sql.join(", ")), [id]).map_err(storage)?;
            }
            out.id = id;
            id
        }
        Some(id) => {
            let found: Option<i64> = tx.query_row(&format!("SELECT 1 FROM {table} WHERE id = ?1"), [id], |r| r.get(0)).optional().map_err(storage)?;
            if found.is_none() {
                return Err(invalid("That group no longer exists."));
            }
            let mut sets = vec!["name = ?1".to_string(), "cost = ?2".to_string(), "selling_price = ?3".to_string()];
            sets.extend(slot_sql);
            tx.execute(&format!("UPDATE {table} SET {} WHERE id = ?4", sets.join(", ")), params![clean, cost, price, id]).map_err(storage)?;
            id
        }
    };

    // take products out first, so a product never sits in two groups half-way
    if !remove.is_empty() {
        let inside: Vec<i64> = {
            let mut stmt = tx.prepare(&format!("SELECT id FROM products WHERE {col} = ?1")).map_err(storage)?;
            let rows = stmt.query_map([group_id], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
            rows
        };
        if remove.iter().any(|p| !inside.contains(p)) {
            return Err(invalid("A product you chose to take out is not in this group."));
        }
        release_members(&tx, kind, group_id, Some(&remove))?;
        let marks = remove.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
        tx.execute(&format!("UPDATE products SET {col} = NULL, updated_at = datetime('now', 'localtime') WHERE id IN ({marks})"), []).map_err(storage)?;
        out.removed = remove.len() as u32;
    }

    // everyone in a group is sold the same way
    let mut units = std::collections::BTreeSet::new();
    let mut unit_of = |sql: String, id: i64| -> Result<(), ProductError> {
        let mut stmt = tx.prepare(&sql).map_err(storage)?;
        let rows = stmt.query_map([id], |r| r.get::<_, Option<String>>(0)).map_err(storage)?;
        for unit in rows {
            units.insert(unit.map_err(storage)?.unwrap_or_else(|| "each".to_string()));
        }
        Ok(())
    };
    unit_of(format!("SELECT sold_by FROM products WHERE {col} = ?1"), group_id)?;
    for pid in &add {
        unit_of("SELECT sold_by FROM products WHERE id = ?1".to_string(), *pid)?;
    }
    if units.len() > 1 {
        let names = units.into_iter().collect::<Vec<_>>().join(", ");
        return Err(invalid(format!("A group's products must all be sold the same way. These are sold by: {names}.")));
    }

    // put products in
    for pid in &add {
        let row = tx
            .query_row(
                "SELECT name, is_case, alias_group_id, variant_group_id, stock FROM products WHERE id = ?1",
                [pid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, Option<i64>>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, Option<f64>>(4)?.unwrap_or(0.0))),
            )
            .optional()
            .map_err(storage)?;
        let Some((name, is_case, alias, variant, own_stock)) = row else {
            return Err(invalid("A product you chose no longer exists."));
        };
        if is_case {
            return Err(invalid(format!("{name} is a case, so it can't be in an alias or variant group.")));
        }
        let follows: Option<String> = tx
            .query_row("SELECT name FROM products WHERE is_case = 1 AND case_product_id = ?1 AND case_master = 'case'", [pid], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        if let Some(case) = follows {
            return Err(invalid(format!("{name} follows the case {case}, so it can't be put in an alias or variant group.")));
        }
        let mine = if kind == GroupKind::Alias { alias } else { variant };
        if mine == Some(group_id) {
            continue;
        }
        for k in KINDS {
            let Some(ogid) = (if k == GroupKind::Alias { alias } else { variant }) else { continue };
            let gname: String = tx.query_row(&format!("SELECT name FROM {} WHERE id = ?1", group_table(k)), [ogid], |r| r.get(0)).map_err(storage)?;
            if !s.moves.contains(pid) {
                return Err(invalid(format!("{name} is already in the group {gname}. Tick \"move here\" to take it out of that group and put it in this one.")));
            }
            release_members(&tx, k, ogid, Some(&[*pid]))?;
            tx.execute(&format!("UPDATE products SET {} = NULL WHERE id = ?1", member_column(k)), [pid]).map_err(storage)?;
            out.moved += 1;
        }
        let other = if kind == GroupKind::Alias { "variant_group_id" } else { "alias_group_id" };
        tx.execute(&format!("UPDATE products SET {col} = ?1, {other} = NULL, updated_at = datetime('now', 'localtime') WHERE id = ?2"), params![group_id, pid]).map_err(storage)?;
        if kind == GroupKind::Variant && own_stock != 0.0 {
            tx.execute("UPDATE variant_groups SET stock = ROUND(stock + ?1, 3) WHERE id = ?2", params![own_stock, group_id]).map_err(storage)?;
            tx.execute("UPDATE products SET stock = 0 WHERE id = ?1", [pid]).map_err(storage)?;
            tx.execute(
                "INSERT INTO stock_adjustments (product_id, qty_change, reason, adjusted_by) VALUES (?1, ?2, 'Joined a variant group', ?3)",
                params![pid, -own_stock, s.adjusted_by],
            )
            .map_err(storage)?;
            tx.execute(
                "INSERT INTO stock_adjustments (variant_group_id, qty_change, reason, adjusted_by) VALUES (?1, ?2, ?3, ?4)",
                params![group_id, own_stock, format!("{name} joined the group"), s.adjusted_by],
            )
            .map_err(storage)?;
            out.stock_moved_in = clean_qty(out.stock_moved_in + own_stock);
        }
        out.added += 1;
    }

    // a group that sells products needs a real cost and price, or they would sell at $0.00
    let members: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM products WHERE {col} = ?1"), [group_id], |r| r.get(0)).map_err(storage)?;
    if members > 0 && (cost <= 0.0 || s.price_cents <= 0) {
        return Err(invalid("Enter the group's cost and price: its products sell at the group's price."));
    }
    if let Some(mg) = s.markup_group_id {
        let found: Option<i64> = tx.query_row("SELECT 1 FROM groups WHERE id = ?1", [mg], |r| r.get(0)).optional().map_err(storage)?;
        if found.is_none() {
            return Err(invalid("That markup group no longer exists."));
        }
        tx.execute(&format!("UPDATE products SET group_id = ?1 WHERE {col} = ?2"), params![mg, group_id]).map_err(storage)?;
    }
    out.cases = if kind == GroupKind::Alias { cascade_alias_group(&tx, group_id, case_profit_pct)? } else { cascade_variant_group(&tx, group_id, case_profit_pct)? };
    tx.commit().map_err(storage)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use pos_core::{
        case_pricing::{CaseLink, CaseSetting},
        catalog::{CatalogRepository, ListQuery},
        product::ProductRepository,
        product_edit::{GroupKind, ProductWrite},
    };

    use crate::products::ProductsDb;

    const PCT: f64 = 0.10;

    fn w(barcode: &str, name: &str, cost: i64, price: i64) -> ProductWrite {
        ProductWrite {
            sold_by: Default::default(),
            barcode: barcode.into(),
            name: name.into(),
            cost_cents: cost,
            price_cents: price,
            group_id: None,
            alias_group_id: None,
            variant_group_id: None,
            gct: true,
            discounts: Default::default(),
            case: None,
        }
    }

    fn member(db: &ProductsDb, kind: GroupKind, gid: i64, barcode: &str, name: &str, cost: i64, price: i64) -> i64 {
        let mut p = w(barcode, name, cost, price);
        match kind {
            GroupKind::Alias => p.alias_group_id = Some(gid),
            GroupKind::Variant => p.variant_group_id = Some(gid),
        }
        db.add(&p, PCT).unwrap()
    }

    fn q(search: &str) -> ListQuery {
        ListQuery { search: search.into(), limit: 50, offset: 0 }
    }

    fn product(db: &ProductsDb, id: i64) -> (f64, f64, i64, Option<i64>, Option<i64>) {
        db.with_conn(|c| {
            c.query_row("SELECT cost, selling_price, stock, alias_group_id, variant_group_id FROM products WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
        })
    }

    #[test]
    fn the_list_shows_members_cost_price_and_stock_and_searches_by_name() {
        let db = ProductsDb::open_in_memory().unwrap();
        let soda = db.create_price_group(GroupKind::Variant, "SODA").unwrap();
        db.create_price_group(GroupKind::Variant, "SOAP").unwrap();
        member(&db, GroupKind::Variant, soda.id, "A1", "SODA RED", 300, 450);
        member(&db, GroupKind::Variant, soda.id, "A2", "SODA BLUE", 999, 999);
        db.with_conn(|c| c.execute("UPDATE variant_groups SET stock = 12 WHERE id = ?1", [soda.id]).unwrap());
        let all = db.item_groups(GroupKind::Variant, &q("")).unwrap();
        assert_eq!(all.total, 2);
        let names: Vec<_> = all.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["SOAP", "SODA"]);
        let row = &all.rows[1];
        assert_eq!((row.members, row.cost_cents, row.price_cents, row.stock), (2, 300, 450, Some(12.0)));
        assert_eq!(db.item_groups(GroupKind::Variant, &q("so_")).unwrap().total, 0, "an underscore is not a wildcard");
        assert_eq!(db.item_groups(GroupKind::Variant, &q("soda")).unwrap().rows.len(), 1);
        // alias groups have no stock
        let a = db.create_price_group(GroupKind::Alias, "FANTA").unwrap();
        member(&db, GroupKind::Alias, a.id, "F1", "FANTA 500", 100, 150);
        assert_eq!(db.item_groups(GroupKind::Alias, &q("")).unwrap().rows[0].stock, None);
    }

    #[test]
    fn deleting_an_alias_group_leaves_its_products_selling_for_what_the_group_charged() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Alias, "FANTA").unwrap();
        // the first member prices the group; the second joined with stale own numbers
        let m1 = member(&db, GroupKind::Alias, g.id, "F1", "FANTA 500", 200, 300);
        let m2 = member(&db, GroupKind::Alias, g.id, "F2", "FANTA 600", 1, 1);
        let p = db.preview_delete_item_group(GroupKind::Alias, g.id).unwrap();
        assert_eq!((p.member_count, p.cost_cents, p.price_cents), (2, 200, 300));
        assert!(p.question().contains("2 products in it will become ordinary products and keep its cost and price."));
        db.delete_item_group(GroupKind::Alias, g.id).unwrap();
        assert_eq!(db.item_groups(GroupKind::Alias, &q("")).unwrap().total, 0);
        for id in [m1, m2] {
            let (cost, price, _, alias, variant) = product(&db, id);
            assert_eq!((cost, price, alias, variant), (2.0, 3.0, None, None), "product {id} keeps the group's numbers");
        }
        // gone means gone
        assert!(db.preview_delete_item_group(GroupKind::Alias, g.id).is_err());
    }

    #[test]
    fn a_variant_groups_discounts_pass_to_its_products_and_its_shared_stock_does_not() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Variant, "DOVE").unwrap();
        let m = member(&db, GroupKind::Variant, g.id, "D1", "DOVE 100G", 400, 600);
        db.with_conn(|c| {
            c.execute("UPDATE variant_groups SET stock = 40, inline_discount1_qty = 3, inline_discount1_pct = 5.0 WHERE id = ?1", [g.id]).unwrap();
            // a date the product had on its own discount 1 would no longer fit the group's rule
            c.execute("UPDATE products SET stock = 7, discount1_starts = '2026-01-01', discount1_ends = '2026-02-01' WHERE id = ?1", [m]).unwrap();
        });
        let p = db.preview_delete_item_group(GroupKind::Variant, g.id).unwrap();
        assert!(p.has_discounts && p.stock == 40.0);
        let text = p.question();
        assert!(text.contains("keep its cost and price and discounts") && text.contains("Its shared stock of 40 will be lost"), "{text}");
        db.delete_item_group(GroupKind::Variant, g.id).unwrap();
        let (cost, price, stock, _, variant) = product(&db, m);
        assert_eq!((cost, price, stock, variant), (4.0, 6.0, 0, None));
        let d: (Option<i64>, Option<f64>, Option<String>, Option<String>) = db.with_conn(|c| {
            c.query_row("SELECT inline_discount1_qty, inline_discount1_pct, discount1_starts, discount1_ends FROM products WHERE id = ?1", [m], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap()
        });
        assert_eq!(d, (Some(3), Some(5.0), None, None));
    }

    #[test]
    fn a_variant_group_with_a_mixed_case_cannot_be_deleted_until_the_case_is_unlinked() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Variant, "DOVE").unwrap();
        member(&db, GroupKind::Variant, g.id, "D1", "DOVE 100G", 400, 600);
        let mut case = w("DC", "DOVE 6 PACK", 0, 0);
        case.case = Some(CaseSetting::new(Some(CaseLink::VariantGroup(g.id)), 6.0, PriceMode::Markup));
        db.add(&case, PCT).unwrap();
        let e = db.delete_item_group(GroupKind::Variant, g.id).unwrap_err().to_string();
        assert!(e.contains("DOVE 6 PACK") && e.contains("different variant group"), "{e}");
        assert_eq!(db.item_groups(GroupKind::Variant, &q("")).unwrap().total, 1, "nothing was deleted");
    }

    #[test]
    fn an_empty_group_can_simply_be_deleted() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Alias, "OLD").unwrap();
        let p = db.preview_delete_item_group(GroupKind::Alias, g.id).unwrap();
        assert_eq!(p.question(), "Delete the alias group OLD?\n\nNo products are in it.");
        db.delete_item_group(GroupKind::Alias, g.id).unwrap();
        assert_eq!(db.item_groups(GroupKind::Alias, &q("")).unwrap().total, 0);
    }

    // ── the New / Edit form (rules ported from Python's tests/test_group_form.py) ──

    use pos_core::{
        item_group_form::{GroupSave, GroupSlot},
        NewCase, NewGroupCase, NewSingle, Packaging, PriceMode, SingleMode, StockRepository,
    };

    fn gs(id: Option<i64>, name: &str, cost: f64, price_cents: i64) -> GroupSave {
        GroupSave { id, name: name.into(), cost, price_cents, slots: [None, None], add: vec![], moves: vec![], remove: vec![], markup_group_id: None, adjusted_by: Some(1) }
    }

    fn prod(db: &ProductsDb, barcode: &str, cost: i64, price: i64, stock: i64) -> i64 {
        let id = db.add(&w(barcode, &format!("P {barcode}"), cost, price), PCT).unwrap();
        db.with_conn(|c| c.execute("UPDATE products SET stock = ?1 WHERE id = ?2", [stock, id]).unwrap());
        id
    }

    fn numbers(db: &ProductsDb, id: i64) -> (i64, i64) {
        let p = db.get(id).unwrap().unwrap();
        (p.cost_cents, p.price_cents)
    }

    fn slot1(db: &ProductsDb, table: &str, id: i64) -> (Option<i64>, Option<f64>) {
        db.with_conn(|c| c.query_row(&format!("SELECT inline_discount1_qty, inline_discount1_pct FROM {table} WHERE id = ?1"), [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap())
    }

    fn product_slot1(db: &ProductsDb, id: i64) -> (Option<i64>, Option<f64>) {
        slot1(db, "products", id)
    }

    fn ids(rows: &[pos_core::Groupable]) -> Vec<i64> {
        rows.iter().map(|r| r.id).collect()
    }

    #[test]
    fn a_new_alias_group_with_products_sets_their_cost_and_price() {
        let db = ProductsDb::open_in_memory().unwrap();
        let (a, b) = (prod(&db, "A", 100, 200, 0), prod(&db, "B", 500, 900, 0));
        let r = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![a, b], ..gs(None, "fanta", 3.0, 450) }, PCT).unwrap();
        assert!(r.created && r.added == 2);
        for id in [a, b] {
            assert_eq!(numbers(&db, id), (300, 450));
            assert_eq!(db.get(id).unwrap().unwrap().alias_group_id, Some(r.id));
        }
        assert_eq!(db.item_group_detail(GroupKind::Alias, r.id).unwrap().unwrap().name, "FANTA", "names are upper-cased");
    }

    #[test]
    fn names_are_unique_per_kind_ignoring_case() {
        let db = ProductsDb::open_in_memory().unwrap();
        db.save_item_group(GroupKind::Alias, &gs(None, "Dup", 0.0, 0), PCT).unwrap();
        let e = db.save_item_group(GroupKind::Alias, &gs(None, "dup", 0.0, 0), PCT).unwrap_err().to_string();
        assert_eq!(e, "An alias group named \"DUP\" already exists.");
        db.save_item_group(GroupKind::Variant, &gs(None, "dup", 0.0, 0), PCT).unwrap(); // the other kind has its own names
        assert!(db.save_item_group(GroupKind::Alias, &gs(None, "  ", 0.0, 0), PCT).unwrap_err().to_string().contains("Type a name"));
    }

    #[test]
    fn a_group_with_products_needs_cost_and_price_and_nothing_is_saved_without_them() {
        let db = ProductsDb::open_in_memory().unwrap();
        let a = prod(&db, "A", 100, 200, 0);
        let e = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![a], ..gs(None, "NEW", 0.0, 0) }, PCT).unwrap_err().to_string();
        assert!(e.contains("Enter the group's cost and price"), "{e}");
        assert_eq!(db.item_groups(GroupKind::Alias, &q("NEW")).unwrap().total, 0);
        assert_eq!(db.get(a).unwrap().unwrap().alias_group_id, None);
    }

    #[test]
    fn editing_changes_name_numbers_and_discounts_and_reprices_cases() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.save_item_group(GroupKind::Alias, &gs(None, "G", 1.0, 200), PCT).unwrap().id;
        let single = member(&db, GroupKind::Alias, g, "S", "SINGLE", 100, 200);
        let mut sw = w("S", "SINGLE", 100, 200);
        sw.alias_group_id = Some(g);
        let case = Packaging::AddCase(NewCase { units: 12.0, barcode: "C".into(), name: "CASE".into(), mode: PriceMode::Markup, price_cents: 0 });
        db.save(Some(single), &sw, Some(&case), PCT).unwrap();
        let case_id = db.item_groups(GroupKind::Alias, &q("")).unwrap(); // (just to touch the list)
        let _ = case_id;
        let before: f64 = db.with_conn(|c| c.query_row("SELECT selling_price FROM products WHERE name = 'CASE'", [], |r| r.get(0)).unwrap());
        let r = db
            .save_item_group(GroupKind::Alias, &GroupSave { slots: [Some(GroupSlot::Typed { qty: 3, pct: 4.0 }), None], ..gs(Some(g), "renamed", 2.0, 400) }, PCT)
            .unwrap();
        assert_eq!(r.cases, ["CASE"]);
        let after: f64 = db.with_conn(|c| c.query_row("SELECT selling_price FROM products WHERE name = 'CASE'", [], |r| r.get(0)).unwrap());
        assert_ne!(before, after);
        assert_eq!(slot1(&db, "alias_groups", g), (Some(3), Some(4.0)));
        assert_eq!(db.item_group_detail(GroupKind::Alias, g).unwrap().unwrap().name, "RENAMED");
    }

    #[test]
    fn a_discount_slot_can_be_a_level_or_typed_cleared_or_left_alone() {
        let db = ProductsDb::open_in_memory().unwrap();
        let lvl = db.with_conn(|c| {
            c.execute("INSERT INTO discount_levels (name, min_qty, percent) VALUES ('BULK', 6, 0.1)", []).unwrap();
            c.last_insert_rowid()
        });
        let g = db.save_item_group(GroupKind::Alias, &GroupSave { slots: [Some(GroupSlot::Typed { qty: 2, pct: 5.0 }), Some(GroupSlot::Level(lvl))], ..gs(None, "G", 1.0, 200) }, PCT).unwrap().id;
        let d = db.item_group_detail(GroupKind::Alias, g).unwrap().unwrap();
        assert_eq!(d.slots, [GroupSlot::Typed { qty: 2, pct: 5.0 }, GroupSlot::Level(lvl)]);
        // slots left out are not touched
        db.save_item_group(GroupKind::Alias, &gs(Some(g), "G", 1.5, 250), PCT).unwrap();
        assert_eq!(db.item_group_detail(GroupKind::Alias, g).unwrap().unwrap().slots, d.slots);
        // an empty slot is cleared
        db.save_item_group(GroupKind::Alias, &GroupSave { slots: [Some(GroupSlot::Empty), None], ..gs(Some(g), "G", 1.5, 250) }, PCT).unwrap();
        assert_eq!(db.item_group_detail(GroupKind::Alias, g).unwrap().unwrap().slots[0], GroupSlot::Empty);
        // bad slots are refused
        for bad in [GroupSlot::Typed { qty: 0, pct: 5.0 }, GroupSlot::Typed { qty: 2, pct: 100.0 }, GroupSlot::Typed { qty: 2, pct: 0.0 }, GroupSlot::Level(9999)] {
            let e = db.save_item_group(GroupKind::Alias, &GroupSave { slots: [Some(bad), None], ..gs(Some(g), "G", 1.5, 250) }, PCT).unwrap_err().to_string();
            assert!(e.starts_with("Discount 1:"), "{e}");
        }
    }

    #[test]
    fn cases_and_singles_that_follow_a_case_are_not_listed_and_are_refused() {
        let db = ProductsDb::open_in_memory().unwrap();
        let single = Packaging::AddSingle(NewSingle { units: 12.0, barcode: "SP".into(), name: "SINGLE P".into(), mode: SingleMode::Follow { premium_pct: 10.0 }, price_cents: 0 });
        let case = db.save(None, &w("CP", "CASE P", 1200, 2000), Some(&single), PCT).unwrap();
        let (cid, sid) = (case.id, case.created_id.unwrap());
        let listed = ids(&db.groupable_products(GroupKind::Alias, None, "", 300).unwrap());
        assert!(!listed.contains(&cid) && !listed.contains(&sid));
        for pid in [cid, sid] {
            let e = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![pid], ..gs(None, "X", 1.0, 200) }, PCT).unwrap_err().to_string();
            assert!(e.contains("can't be"), "{e}");
        }
        // a rolled-back save leaves no group and no half-added products behind
        let good = prod(&db, "GOOD", 100, 200, 0);
        assert!(db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![good, cid], ..gs(None, "ROLL", 1.0, 200) }, PCT).is_err());
        assert_eq!(db.item_groups(GroupKind::Alias, &q("ROLL")).unwrap().total, 0);
        assert_eq!(db.get(good).unwrap().unwrap().alias_group_id, None);
    }

    #[test]
    fn a_single_whose_case_follows_the_single_can_be_ticked() {
        let db = ProductsDb::open_in_memory().unwrap();
        let s = prod(&db, "S", 100, 200, 0);
        let add_case = Packaging::AddCase(NewCase { units: 6.0, barcode: "C".into(), name: "C".into(), mode: PriceMode::Markup, price_cents: 0 });
        db.save(Some(s), &w("S", "P S", 100, 200), Some(&add_case), PCT).unwrap();
        assert!(ids(&db.groupable_products(GroupKind::Variant, None, "", 300).unwrap()).contains(&s));
    }

    #[test]
    fn the_listing_puts_members_first_marks_other_groups_and_searches_name_or_barcode() {
        let db = ProductsDb::open_in_memory().unwrap();
        let a = prod(&db, "ZQXBAR123", 100, 200, 0);
        db.add(&w("OTHER", "Zqx Cola", 100, 200), PCT).unwrap();
        let ag = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![a], ..gs(None, "AL", 1.0, 200) }, PCT).unwrap().id;
        let b = prod(&db, "B", 100, 200, 0);
        let vg = db.save_item_group(GroupKind::Variant, &GroupSave { add: vec![b], ..gs(None, "VA", 1.0, 200) }, PCT).unwrap().id;
        let rows = db.groupable_products(GroupKind::Alias, Some(ag), "", 300).unwrap();
        assert!(rows[0].in_group && rows[0].id == a && rows[0].other.is_none());
        assert_eq!(rows.iter().find(|r| r.id == b).unwrap().other, Some((GroupKind::Variant, vg, "VA".to_string())));
        assert_eq!(db.groupable_products(GroupKind::Alias, None, "zqx c", 300).unwrap().len(), 1);
        assert_eq!(db.groupable_products(GroupKind::Alias, None, "bar123", 300).unwrap().len(), 1);
        assert_eq!(db.groupable_products(GroupKind::Alias, None, "", 1).unwrap().len(), 1, "the limit applies");
    }

    #[test]
    fn a_product_in_another_group_is_refused_unless_moved_and_moving_keeps_what_the_old_group_gave_it() {
        let db = ProductsDb::open_in_memory().unwrap();
        let a = prod(&db, "A", 900, 900, 0);
        let g1 = db.save_item_group(GroupKind::Alias, &GroupSave { slots: [Some(GroupSlot::Typed { qty: 3, pct: 4.0 }), None], add: vec![a], ..gs(None, "G1", 1.0, 200) }, PCT).unwrap().id;
        let e = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![a], ..gs(None, "G2", 3.0, 400) }, PCT).unwrap_err().to_string();
        assert!(e.contains("move here"), "{e}");
        assert_eq!(db.item_groups(GroupKind::Alias, &q("G2")).unwrap().total, 0, "nothing was created");
        assert_eq!(db.get(a).unwrap().unwrap().alias_group_id, Some(g1));
        // now move it: the new group takes over, the old group's discount stays on the product
        let g2 = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![a], moves: vec![a], ..gs(None, "G2", 5.0, 600) }, PCT).unwrap();
        assert_eq!(g2.moved, 1);
        assert_eq!(numbers(&db, a), (500, 600));
        assert_eq!(product_slot1(&db, a), (Some(3), Some(4.0)));
        assert!(db.item_group_detail(GroupKind::Alias, g1).unwrap().unwrap().members.is_empty());
        // an alias member can move to a variant group and stays in one group only
        let vg = db.save_item_group(GroupKind::Variant, &GroupSave { add: vec![a], moves: vec![a], ..gs(None, "VG", 1.0, 200) }, PCT).unwrap().id;
        let p = db.get(a).unwrap().unwrap();
        assert_eq!((p.alias_group_id, p.variant_group_id), (None, Some(vg)));
    }

    #[test]
    fn a_product_taken_out_keeps_the_groups_cost_price_and_discount_and_only_the_chosen_ones_leave() {
        let db = ProductsDb::open_in_memory().unwrap();
        let (a, b) = (prod(&db, "A", 100, 200, 0), prod(&db, "B", 100, 200, 0));
        let g = db.save_item_group(GroupKind::Alias, &GroupSave { slots: [Some(GroupSlot::Typed { qty: 3, pct: 4.0 }), None], add: vec![a, b], ..gs(None, "G", 3.0, 450) }, PCT).unwrap().id;
        let r = db.save_item_group(GroupKind::Alias, &GroupSave { remove: vec![a], ..gs(Some(g), "G", 3.0, 450) }, PCT).unwrap();
        assert_eq!(r.removed, 1);
        let p = db.get(a).unwrap().unwrap();
        assert_eq!((p.alias_group_id, p.cost_cents, p.price_cents), (None, 300, 450));
        assert_eq!(product_slot1(&db, a), (Some(3), Some(4.0)));
        assert_eq!(db.get(b).unwrap().unwrap().alias_group_id, Some(g));
        // a product that is not in the group cannot be taken out; add and remove together is refused
        let outsider = prod(&db, "O", 100, 200, 0);
        assert!(db.save_item_group(GroupKind::Alias, &GroupSave { remove: vec![outsider], ..gs(Some(g), "G", 3.0, 450) }, PCT).unwrap_err().to_string().contains("not in this group"));
        assert!(db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![outsider], remove: vec![outsider], ..gs(Some(g), "G", 3.0, 450) }, PCT).is_err());
    }

    #[test]
    fn a_products_own_stock_moves_into_a_variant_group_and_is_logged() {
        let db = ProductsDb::open_in_memory().unwrap();
        let (a, b) = (prod(&db, "A", 100, 200, 7), prod(&db, "B", 100, 200, 5));
        let notes = db.item_group_notes(GroupKind::Variant, None, &[a, b], &[], &[]).unwrap();
        assert_eq!(notes.stock_in, 12.0);
        let r = db.save_item_group(GroupKind::Variant, &GroupSave { add: vec![a, b], ..gs(None, "VS", 1.0, 200) }, PCT).unwrap();
        assert_eq!(r.stock_moved_in, 12.0);
        let g = db.item_groups(GroupKind::Variant, &q("VS")).unwrap().rows.remove(0);
        assert_eq!(g.stock, Some(12.0));
        let logged: i64 = db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM stock_adjustments WHERE variant_group_id = ?1", [r.id], |r| r.get(0)).unwrap());
        assert_eq!(logged, 2);
        // taking a member out leaves the group's stock alone and the product at zero
        db.save_item_group(GroupKind::Variant, &GroupSave { remove: vec![a], ..gs(Some(r.id), "VS", 1.0, 200) }, PCT).unwrap();
        assert_eq!(db.item_groups(GroupKind::Variant, &q("VS")).unwrap().rows[0].stock, Some(12.0));
        assert_eq!(db.stock_of(a).unwrap().unwrap().stock, 0.0);
    }

    #[test]
    fn the_confirmation_notes_count_moves_stock_and_removals() {
        let db = ProductsDb::open_in_memory().unwrap();
        let (a, b) = (prod(&db, "A", 100, 200, 3), prod(&db, "B", 100, 200, 0));
        let vg = db.save_item_group(GroupKind::Variant, &GroupSave { add: vec![b], ..gs(None, "VS", 1.0, 200) }, PCT).unwrap().id;
        let x = prod(&db, "X", 100, 200, 0);
        db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![x], ..gs(None, "OG", 1.0, 200) }, PCT).unwrap();
        let notes = db.item_group_notes(GroupKind::Variant, Some(vg), &[a, x], &[x], &[b]).unwrap();
        assert_eq!((notes.stock_in, notes.removed_lose_stock, notes.removed), (3.0, 1, 1));
        assert_eq!(notes.moved, [("P X".to_string(), "OG".to_string())]);
    }

    #[test]
    fn a_case_made_of_the_whole_group_is_repriced_when_the_group_price_changes() {
        let db = ProductsDb::open_in_memory().unwrap();
        let a = prod(&db, "A", 100, 200, 0);
        let g = db.save_item_group(GroupKind::Variant, &GroupSave { add: vec![a], ..gs(None, "VC", 1.0, 200) }, PCT).unwrap().id;
        let gc = Packaging::AddGroupCase(NewGroupCase {
            variant_group_id: g,
            case: NewCase { units: 12.0, barcode: "GC".into(), name: "GCASE".into(), mode: PriceMode::Markup, price_cents: 0 },
        });
        db.save(None, &w("GC0", "GC", 0, 0), Some(&gc), PCT).unwrap();
        let r = db.save_item_group(GroupKind::Variant, &gs(Some(g), "VC", 2.0, 400), PCT).unwrap();
        assert_eq!(r.cases, ["GCASE"]);
    }

    #[test]
    fn a_markup_group_given_is_put_on_every_product_in_the_group_and_none_leaves_them_alone() {
        let db = ProductsDb::open_in_memory().unwrap();
        let mg = db.with_conn(|c| {
            c.execute("INSERT INTO groups (name, profit_margin) VALUES ('FOODS', 0.25)", []).unwrap();
            c.last_insert_rowid()
        });
        let a = prod(&db, "A", 100, 200, 0);
        let r = db.save_item_group(GroupKind::Alias, &GroupSave { add: vec![a], ..gs(None, "G", 1.0, 200) }, PCT).unwrap();
        assert_eq!(db.get(a).unwrap().unwrap().group_id, None);
        db.save_item_group(GroupKind::Alias, &GroupSave { markup_group_id: Some(mg), ..gs(Some(r.id), "G", 1.0, 125) }, PCT).unwrap();
        assert_eq!(db.get(a).unwrap().unwrap().group_id, Some(mg));
        assert!(db.save_item_group(GroupKind::Alias, &GroupSave { markup_group_id: Some(9999), ..gs(Some(r.id), "G", 1.0, 125) }, PCT).is_err());
    }

    #[test]
    fn deleting_a_group_never_zeroes_what_its_members_charge() {
        // a group with no cost yet must not wipe a member's own numbers when it goes
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.save_item_group(GroupKind::Alias, &gs(None, "EMPTY", 0.0, 0), PCT).unwrap().id;
        let a = prod(&db, "A", 700, 900, 0);
        db.with_conn(|c| c.execute("UPDATE products SET alias_group_id = ?1 WHERE id = ?2", [g, a]).unwrap());
        db.delete_item_group(GroupKind::Alias, g).unwrap();
        assert_eq!(numbers(&db, a), (700, 900));
    }
}
