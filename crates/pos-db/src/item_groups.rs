//! Alias and variant groups as a list, and deleting one. The rules (what the members keep, what is
//! refused) are the ones the Alias & Variant Groups page tells the person before it deletes.

use pos_core::{
    catalog::{GroupDeletePreview, ItemGroupRow, ListPage, ListQuery},
    money::to_cents,
    product_edit::{GroupKind, ProductError},
    repo::StorageError,
};
use rusqlite::{params, Connection, OptionalExtension};

use crate::{
    products::{group_table, like_literal},
    storage,
};

fn member_column(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Alias => "alias_group_id",
        GroupKind::Variant => "variant_group_id",
    }
}

fn invalid(msg: impl Into<String>) -> ProductError {
    ProductError::Invalid(msg.into())
}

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
                stock: (kind == GroupKind::Variant).then(|| r.get::<_, i64>(4)).transpose()?,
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
    stock: i64,
    level1: Option<i64>,
    level2: Option<i64>,
    qty1: Option<i64>,
    pct1: Option<f64>,
    qty2: Option<i64>,
    pct2: Option<f64>,
}

impl GroupData {
    fn slot1(&self) -> bool {
        self.level1.is_some() || self.qty1.is_some()
    }
    fn slot2(&self) -> bool {
        self.level2.is_some() || self.qty2.is_some()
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
                stock: r.get(3)?,
                level1: r.get(4)?,
                level2: r.get(5)?,
                qty1: r.get(6)?,
                pct1: r.get(7)?,
                qty2: r.get(8)?,
                pct2: r.get(9)?,
            })
        },
    )
    .optional()
    .map_err(storage)
}

fn preview_in(conn: &Connection, kind: GroupKind, id: i64) -> Result<(GroupData, GroupDeletePreview), ProductError> {
    let col = member_column(kind);
    let g = load(conn, kind, id)?.ok_or_else(|| invalid("That group no longer exists."))?;
    if kind == GroupKind::Variant {
        let cases: Vec<String> = {
            let mut stmt = conn.prepare("SELECT name FROM products WHERE case_variant_group_id = ?1 ORDER BY name").map_err(storage)?;
            let rows = stmt.query_map([id], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<String>, _>>().map_err(storage)?;
            rows
        };
        if !cases.is_empty() {
            return Err(invalid(format!(
                "{} is the variant group of the case{} {}. Open {} in Products and choose Unlink (or delete it), then delete the group.",
                g.name,
                if cases.len() == 1 { "" } else { "s" },
                cases.join(", "),
                if cases.len() == 1 { "the case" } else { "each case" },
            )));
        }
    }
    let member_count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM products WHERE {col} = ?1"), [id], |r| r.get(0)).map_err(storage)?;
    let members: Vec<String> = {
        let mut stmt = conn.prepare(&format!("SELECT name FROM products WHERE {col} = ?1 ORDER BY name LIMIT 5")).map_err(storage)?;
        let rows = stmt.query_map([id], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<String>, _>>().map_err(storage)?;
        rows
    };
    let preview = GroupDeletePreview {
        kind,
        name: g.name.clone(),
        member_count: member_count as u32,
        members,
        cost_cents: to_cents(g.cost),
        price_cents: to_cents(g.price),
        stock: g.stock,
        has_discounts: g.slot1() || g.slot2(),
    };
    Ok((g, preview))
}

pub(crate) fn preview_delete(conn: &Connection, kind: GroupKind, id: i64) -> Result<GroupDeletePreview, ProductError> {
    preview_in(conn, kind, id).map(|(_, p)| p)
}

fn num<T: std::fmt::Debug>(v: &Option<T>) -> String {
    v.as_ref().map_or("NULL".to_string(), |x| format!("{x:?}"))
}

pub(crate) fn delete(conn: &mut Connection, kind: GroupKind, id: i64) -> Result<GroupDeletePreview, ProductError> {
    let tx = conn.transaction().map_err(storage)?;
    let (g, preview) = preview_in(&tx, kind, id)?;
    let (col, table) = (member_column(kind), group_table(kind));
    // The members take over what the group gave them, so what they sell for does not change. (Their
    // own cost and price columns were not authoritative while they were in the group.)
    let mut sets = vec!["cost = ?1".to_string(), "selling_price = ?2".to_string(), "updated_at = datetime('now', 'localtime')".to_string()];
    if kind == GroupKind::Variant {
        sets.push("stock = 0".into()); // the shared stock lived on the group
    }
    if g.slot1() {
        sets.push(format!("discount_level1_id = {}, inline_discount1_qty = {}, inline_discount1_pct = {}, discount1_starts = NULL, discount1_ends = NULL", num(&g.level1), num(&g.qty1), num(&g.pct1)));
    }
    if g.slot2() {
        sets.push(format!("discount_level2_id = {}, inline_discount2_qty = {}, inline_discount2_pct = {}, discount2_starts = NULL, discount2_ends = NULL", num(&g.level2), num(&g.qty2), num(&g.pct2)));
    }
    tx.execute(&format!("UPDATE products SET {} WHERE {col} = ?3", sets.join(", ")), params![g.cost, g.price, id]).map_err(storage)?;
    tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id]).map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use pos_core::{
        case_pricing::{CaseLink, CaseSetting, PriceMode},
        catalog::{CatalogRepository, ListQuery},
        product::ProductRepository,
        product_edit::{GroupKind, ProductWrite},
    };

    use crate::products::ProductsDb;

    const PCT: f64 = 0.10;

    fn w(barcode: &str, name: &str, cost: i64, price: i64) -> ProductWrite {
        ProductWrite {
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
        assert_eq!((row.members, row.cost_cents, row.price_cents, row.stock), (2, 300, 450, Some(12)));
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
        assert!(p.question("$").contains("Each keeps the cost ($2.00) and price ($3.00)"));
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
        assert!(p.has_discounts && p.stock == 40);
        let text = p.question("$");
        assert!(text.contains("and its discounts") && text.contains("shared stock (40)"), "{text}");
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
        case.case = Some(CaseSetting::new(Some(CaseLink::VariantGroup(g.id)), 6, PriceMode::Markup));
        db.add(&case, PCT).unwrap();
        let e = db.delete_item_group(GroupKind::Variant, g.id).unwrap_err().to_string();
        assert!(e.contains("DOVE 6 PACK") && e.contains("Unlink"), "{e}");
        assert_eq!(db.item_groups(GroupKind::Variant, &q("")).unwrap().total, 1, "nothing was deleted");
    }

    #[test]
    fn an_empty_group_can_simply_be_deleted() {
        let db = ProductsDb::open_in_memory().unwrap();
        let g = db.create_price_group(GroupKind::Alias, "OLD").unwrap();
        let p = db.preview_delete_item_group(GroupKind::Alias, g.id).unwrap();
        assert_eq!(p.question("$"), "Delete the alias group OLD? It has no products.");
        db.delete_item_group(GroupKind::Alias, g.id).unwrap();
        assert_eq!(db.item_groups(GroupKind::Alias, &q("")).unwrap().total, 0);
    }
}
