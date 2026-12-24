//! The cases-and-singles rules, checked with the same numbers as the Python tests
//! (tests/test_packaging.py) and the shared examples of docs/packaging.md.

use pos_core::{
    quantity::SoldBy,
    case_pricing::{CaseLink, CaseSetting, Master, PriceMode, SingleMode},
    catalog::{CatalogRepository, MarkupChange},
    discount::{DiscountSetting, SlotSetting, SlotSource},
    packaging::{JoinGroup, NewCase, NewGroupCase, NewSingle, PackRole, Packaging},
    product::ProductRepository,
    product_edit::{GroupKind, ProductDetail, ProductError, ProductWrite},
};

use crate::products::ProductsDb;

const PCT: f64 = 0.10;

fn db() -> ProductsDb {
    let db = ProductsDb::open_in_memory().unwrap();
    db.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO groups (id, name) VALUES (1, 'DRINKS');
             INSERT INTO variant_groups (id, name, cost, selling_price, stock) VALUES (1, 'DOVE SOAP', 120.0, 250.0, 40);
             INSERT INTO variant_groups (id, name, cost, selling_price, stock) VALUES (2, 'NO COST YET', 0, 0, 0);
             INSERT INTO alias_groups (id, name, cost, selling_price) VALUES (1, 'SODA 500ML', 30.0, 45.0);",
        )
        .unwrap()
    });
    db
}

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

fn add(db: &ProductsDb, barcode: &str, name: &str, cost: i64, price: i64) -> i64 {
    db.add(&w(barcode, name, cost, price), PCT).unwrap()
}

/// The write that saves a product exactly as it is now.
fn write_of(d: &ProductDetail) -> ProductWrite {
    ProductWrite {
        sold_by: d.sold_by,
        barcode: d.barcode.clone(),
        name: d.name.clone(),
        cost_cents: d.cost_cents,
        price_cents: d.price_cents,
        group_id: d.group_id,
        alias_group_id: d.alias_group_id,
        variant_group_id: d.variant_group_id,
        gct: d.gct,
        discounts: d.discounts.clone(),
        case: d.case.clone(),
    }
}

fn edit(db: &ProductsDb, id: i64, f: impl FnOnce(&mut ProductWrite)) -> Result<pos_core::PackagingOutcome, ProductError> {
    let mut p = write_of(&db.get(id).unwrap().unwrap());
    f(&mut p);
    db.save(Some(id), &p, None, PCT)
}

#[derive(Debug)]
struct Row {
    cost: f64,
    price: f64,
    stock: f64,
    is_case: i64,
    qty: Option<i64>,
    master: Option<String>,
    link: Option<i64>,
    group_link: Option<i64>,
    case_mode: Option<String>,
    single_mode: Option<String>,
    group: Option<i64>,
    gct: i64,
    name: String,
}

fn row(db: &ProductsDb, id: i64) -> Row {
    db.with_conn(|c| {
        c.query_row(
            "SELECT cost, selling_price, stock, is_case, case_qty, case_master, case_product_id, case_variant_group_id,
                    case_price_mode, single_price_mode, group_id, gct_applicable, name FROM products WHERE id = ?1",
            [id],
            |r| {
                Ok(Row {
                    cost: r.get(0)?,
                    price: r.get(1)?,
                    stock: r.get(2)?,
                    is_case: r.get(3)?,
                    qty: r.get(4)?,
                    master: r.get(5)?,
                    link: r.get(6)?,
                    group_link: r.get(7)?,
                    case_mode: r.get(8)?,
                    single_mode: r.get(9)?,
                    group: r.get(10)?,
                    gct: r.get(11)?,
                    name: r.get(12)?,
                })
            },
        )
        .unwrap()
    })
}

fn count(db: &ProductsDb) -> i64 {
    db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM products", [], |r| r.get(0)).unwrap())
}

fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} is not {b}");
}

fn money(r: &Row, cost: f64, price: f64) {
    near(r.cost, cost);
    near(r.price, price);
}

fn single_spec(barcode: &str) -> NewSingle {
    NewSingle { units: 24.0, barcode: barcode.into(), name: "COLA 330ML".into(), mode: SingleMode::Follow { premium_pct: 20.0 }, price_cents: 0 }
}

fn case_spec(barcode: &str) -> NewCase {
    NewCase { units: 24.0, barcode: barcode.into(), name: "COLA CASE 24".into(), mode: PriceMode::Markup, price_cents: 0 }
}

/// A new case the shop enters itself, with its single cut from it: (case id, single id).
fn make_pair(db: &ProductsDb, case_barcode: &str, single_barcode: &str) -> (i64, i64) {
    let out = db
        .save(None, &w(case_barcode, "COLA CASE 24", 2400, 3000), Some(&Packaging::AddSingle(single_spec(single_barcode))), PCT)
        .unwrap();
    (out.id, out.created_id.unwrap())
}

fn invalid(e: ProductError) -> String {
    match e {
        ProductError::Invalid(m) => m,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

// ───────────────────────────── the database ─────────────────────────────

#[test]
fn the_packaging_columns_exist() {
    let db = db();
    let have: Vec<String> = db.with_conn(|c| {
        let mut s = c.prepare("SELECT name FROM pragma_table_info('products')").unwrap();
        s.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
    });
    for col in ["case_price_mode", "pack_discount_pct", "case_master", "single_price_mode", "single_premium_pct"] {
        assert!(have.iter().any(|h| h == col), "missing {col}");
    }
}

// ───────────────────────────── the single is the master ─────────────────────────────

#[test]
fn a_new_case_of_a_single_costs_cost_plus_the_shops_case_profit() {
    let db = db();
    let s = add(&db, "S1", "SINGLE", 100, 180);
    let out = db.save(Some(s), &w("S1", "SINGLE", 100, 180), Some(&Packaging::AddCase(case_spec("C1"))), PCT).unwrap();
    let c = row(&db, out.created_id.unwrap());
    money(&c, 24.00, 26.40);
    assert_eq!((c.is_case, c.qty, c.case_mode.clone(), c.link), (1, Some(24), None, Some(s)));
    assert_eq!(db.pack_info(s).unwrap().role, PackRole::SingleMaster);
    assert_eq!(db.pack_info(out.created_id.unwrap()).unwrap().role, PackRole::CaseOfSingle);
}

#[test]
fn a_pack_discount_case_follows_the_singles_price_and_cost() {
    let db = db();
    let s = add(&db, "S1", "SINGLE", 100, 180);
    let mut spec = case_spec("C1");
    spec.mode = PriceMode::PackDiscount { percent: 5.0 };
    let c = db.save(Some(s), &w("S1", "SINGLE", 100, 180), Some(&Packaging::AddCase(spec)), PCT).unwrap().created_id.unwrap();
    money(&row(&db, c), 24.00, 41.04);
    let out = db.update(s, &w("S1", "SINGLE", 110, 200), PCT).unwrap();
    assert_eq!(out.repriced_cases, ["COLA CASE 24"]);
    money(&row(&db, c), 26.40, 45.60);
}

#[test]
fn a_manual_case_keeps_its_price_but_takes_the_cost() {
    let db = db();
    let s = add(&db, "S1", "SINGLE", 100, 180);
    let mut spec = case_spec("C1");
    spec.mode = PriceMode::Manual;
    spec.price_cents = 3999;
    let c = db.save(Some(s), &w("S1", "SINGLE", 100, 180), Some(&Packaging::AddCase(spec)), PCT).unwrap().created_id.unwrap();
    db.update(s, &w("S1", "SINGLE", 150, 180), PCT).unwrap();
    money(&row(&db, c), 36.00, 39.99);
}

#[test]
fn two_cases_may_follow_one_master_single() {
    let db = db();
    let s = add(&db, "S1", "SINGLE", 100, 180);
    let mut six = case_spec("C6");
    six.units = 6.0;
    six.name = "PACK 6".into();
    let a = db.save(Some(s), &w("S1", "SINGLE", 100, 180), Some(&Packaging::AddCase(six)), PCT).unwrap().created_id.unwrap();
    let b = db.save(Some(s), &w("S1", "SINGLE", 100, 180), Some(&Packaging::AddCase(case_spec("C24"))), PCT).unwrap().created_id.unwrap();
    let info = db.pack_info(s).unwrap();
    assert_eq!(info.cases.iter().map(|c| c.id).collect::<Vec<_>>(), [a, b], "smallest case first");
    money(&row(&db, a), 6.00, 6.60);
    money(&row(&db, b), 24.00, 26.40);
}

// ───────────────────────────── the case is the master ─────────────────────────────

#[test]
fn adding_a_single_creates_both_products_linked() {
    let db = db();
    let (case, single) = make_pair(&db, "CASE", "SINGLE");
    let (c, s) = (row(&db, case), row(&db, single));
    assert_eq!((c.is_case, c.qty, c.master.clone(), c.link), (1, Some(24), Some("case".into()), Some(single)));
    assert_eq!((c.single_mode.clone(), s.is_case, s.name.clone()), (Some("follow".into()), 0, "COLA 330ML".to_string()));
    money(&s, 1.00, 1.50);
    assert_eq!(db.pack_info(case).unwrap().role, PackRole::CaseMaster);
    let f = db.pack_info(single).unwrap();
    assert_eq!(f.role, PackRole::SingleFollower);
    assert_eq!(f.case.unwrap().id, case);
    let detail = db.get(case).unwrap().unwrap().case.unwrap();
    assert_eq!((detail.master, detail.single_mode), (Master::Case, SingleMode::Follow { premium_pct: 20.0 }));
}

#[test]
fn a_manual_single_keeps_its_price_while_the_cost_follows() {
    let db = db();
    let mut spec = single_spec("SINGLE");
    spec.mode = SingleMode::Manual;
    spec.price_cents = 175;
    let out = db.save(None, &w("CASE", "COLA CASE 24", 2400, 3000), Some(&Packaging::AddSingle(spec)), PCT).unwrap();
    let (case, single) = (out.id, out.created_id.unwrap());
    money(&row(&db, single), 1.00, 1.75);
    let o = edit(&db, case, |p| {
        p.cost_cents = 3600;
        p.price_cents = 4500;
    })
    .unwrap();
    assert_eq!(o.update.repriced_single.as_deref(), Some("COLA 330ML"));
    money(&row(&db, single), 1.50, 1.75);
    // editing the single's typed price goes through PairEdit
    let o = {
        let mut p = write_of(&db.get(case).unwrap().unwrap());
        p.price_cents = 4500;
        db.save(Some(case), &p, Some(&Packaging::PairEdit { single_price_cents: Some(199) }), PCT).unwrap()
    };
    assert_eq!(o.id, case);
    money(&row(&db, single), 1.50, 1.99);
    // ...and a typed single needs a price
    let mut p = write_of(&db.get(case).unwrap().unwrap());
    p.price_cents = 4500;
    assert_eq!(invalid(db.save(Some(case), &p, Some(&Packaging::PairEdit { single_price_cents: None }), PCT).unwrap_err()), "Enter the single's price.");
}

#[test]
fn a_following_single_moves_with_the_case() {
    let db = db();
    let (case, single) = make_pair(&db, "CASE", "SINGLE");
    let out = edit(&db, case, |p| {
        p.cost_cents = 3000;
        p.price_cents = 3600;
    })
    .unwrap();
    assert_eq!(out.update.repriced_single.as_deref(), Some("COLA 330ML"));
    money(&row(&db, single), 1.25, 1.80);
    // fewer units per case: dearer singles
    edit(&db, case, |p| p.case.as_mut().unwrap().units = 12.0).unwrap();
    money(&row(&db, single), 2.50, 3.60);
    // a premium of 0 %
    edit(&db, case, |p| p.case.as_mut().unwrap().single_mode = SingleMode::Follow { premium_pct: 0.0 }).unwrap();
    near(row(&db, single).price, 3.00);
}

#[test]
fn the_single_keeps_four_decimals_of_cost_and_is_not_overwritten_by_its_own_form() {
    let db = db();
    let mut spec = single_spec("SINGLE");
    spec.mode = SingleMode::Follow { premium_pct: 0.0 };
    let out = db.save(None, &w("CASE", "COLA CASE 24", 2500, 3000), Some(&Packaging::AddSingle(spec)), PCT).unwrap();
    let single = out.created_id.unwrap();
    money(&row(&db, single), 1.0417, 1.25);
    // the form shows 1.04 / 1.25; saving the single (a name change) must not round what is stored
    let mut p = write_of(&db.get(single).unwrap().unwrap());
    p.name = "COLA SINGLE".into();
    p.cost_cents = 999;
    p.price_cents = 999;
    db.update(single, &p, PCT).unwrap();
    let r = row(&db, single);
    assert_eq!(r.name, "COLA SINGLE");
    money(&r, 1.0417, 1.25);
    // and a single that follows a case cannot be put in a group
    let mut p = write_of(&db.get(single).unwrap().unwrap());
    p.alias_group_id = Some(1);
    assert!(invalid(db.update(single, &p, PCT).unwrap_err()).contains("follows the case"));
}

#[test]
fn the_markup_group_reprices_the_case_and_its_single() {
    let db = db();
    let mut case = w("CASE", "COLA CASE 24", 2400, 2400);
    case.group_id = Some(1);
    let out = db.save(None, &case, Some(&Packaging::AddSingle(single_spec("SINGLE"))), PCT).unwrap();
    let (case, single) = (out.id, out.created_id.unwrap());
    db.save_markups(&[MarkupChange { group_id: 1, markup: 0.25 }], PCT).unwrap();
    near(row(&db, case).price, 30.00);
    near(row(&db, single).price, 1.50);
    db.save_markups(&[MarkupChange { group_id: 1, markup: 0.50 }], PCT).unwrap();
    money(&row(&db, single), 1.00, 1.80);
    near(row(&db, case).price, 36.00);
}

#[test]
fn the_new_single_inherits_the_group_and_gct() {
    let db = db();
    let mut case = w("CASE", "COLA CASE 24", 2400, 3000);
    case.group_id = Some(1);
    case.gct = false;
    let out = db.save(None, &case, Some(&Packaging::AddSingle(single_spec("SINGLE"))), PCT).unwrap();
    let s = row(&db, out.created_id.unwrap());
    assert_eq!((s.group, s.gct), (Some(1), 0));
}

#[test]
fn turning_an_existing_product_into_a_case_moves_its_stock_to_the_single() {
    let db = db();
    let existing = add(&db, "COLA", "COLA", 2400, 3000);
    db.with_conn(|c| c.execute("UPDATE products SET stock = 5 WHERE id = ?1", [existing]).unwrap());
    let out = db.save(Some(existing), &w("COLA", "COLA", 2400, 3000), Some(&Packaging::AddSingle(single_spec("SINGLE"))), PCT).unwrap();
    let single = out.created_id.unwrap();
    assert_eq!((out.moved_stock, row(&db, single).stock, row(&db, existing).stock), (120.0, 120.0, 0.0));
    let reasons: Vec<String> = db.with_conn(|c| {
        let mut s = c.prepare("SELECT reason FROM stock_adjustments WHERE product_id IN (?1, ?2) ORDER BY id").unwrap();
        s.query_map([existing, single], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
    });
    assert_eq!(reasons, ["Converted to a case", "Cut from the case"]);
}

// ───────────────────────────── all or nothing ─────────────────────────────

#[test]
fn a_duplicate_barcode_saves_nothing() {
    let db = db();
    add(&db, "TAKEN", "TAKEN", 100, 150);
    let before = count(&db);
    let e = db.save(None, &w("CASE", "COLA CASE 24", 2400, 3000), Some(&Packaging::AddSingle(single_spec("TAKEN"))), PCT).unwrap_err();
    assert_eq!(e, ProductError::DuplicateBarcode("TAKEN".into()));
    assert_eq!(count(&db), before, "neither product was saved");
    let e = db.save(None, &w("TAKEN", "COLA CASE 24", 2400, 3000), Some(&Packaging::AddSingle(single_spec("SINGLE"))), PCT).unwrap_err();
    assert_eq!(e, ProductError::DuplicateBarcode("TAKEN".into()));
    assert_eq!(count(&db), before);
}

#[test]
fn bad_input_is_refused_before_anything_is_saved() {
    let db = db();
    let before = count(&db);
    let mut specs = Vec::new();
    let mut s = single_spec("S1");
    s.name = "".into();
    specs.push(s);
    let mut s = single_spec("S2");
    s.units = 0.0;
    specs.push(s);
    let mut s = single_spec("S3");
    s.mode = SingleMode::Manual;
    specs.push(s);
    let mut s = single_spec("S4");
    s.mode = SingleMode::Follow { premium_pct: -1.0 };
    specs.push(s);
    for spec in specs {
        assert!(db.save(None, &w("CASE", "COLA CASE 24", 2400, 3000), Some(&Packaging::AddSingle(spec)), PCT).is_err());
    }
    assert_eq!(count(&db), before);
}

// ───────────────────────────── the family rules ─────────────────────────────

#[test]
fn a_product_that_already_has_cases_cannot_become_a_case() {
    let db = db();
    let s = add(&db, "S1", "S", 100, 180);
    db.save(Some(s), &w("S1", "S", 100, 180), Some(&Packaging::AddCase(case_spec("C1"))), PCT).unwrap();
    let e = db.save(Some(s), &w("S1", "S", 100, 180), Some(&Packaging::AddSingle(single_spec("X"))), PCT).unwrap_err();
    assert!(invalid(e).contains("already has a case"));
}

#[test]
fn a_case_cannot_get_a_case_or_be_linked_twice() {
    let db = db();
    let (case, _) = make_pair(&db, "CASE", "SINGLE");
    let p = write_of(&db.get(case).unwrap().unwrap());
    let e = db.save(Some(case), &w("CASE", "X", 1, 1), Some(&Packaging::AddCase(case_spec("C2"))), PCT).unwrap_err();
    assert!(invalid(e).contains("is a case"));
    let e = db.save(Some(case), &p, Some(&Packaging::AddSingle(single_spec("S2"))), PCT).unwrap_err();
    assert!(invalid(e).contains("already a case"));
}

#[test]
fn a_single_that_follows_a_case_cannot_be_master_of_another_case() {
    let db = db();
    let (_, single) = make_pair(&db, "CASE", "SINGLE");
    let p = write_of(&db.get(single).unwrap().unwrap());
    let e = db.save(Some(single), &p, Some(&Packaging::AddCase(case_spec("C2"))), PCT).unwrap_err();
    assert!(invalid(e).contains("follows the case"));
}

#[test]
fn a_single_cannot_follow_two_cases_or_follow_after_having_followers() {
    use crate::packaging::check_pair;
    let db = db();
    let s = add(&db, "S1", "S", 100, 180);
    db.save(Some(s), &w("S1", "S", 100, 180), Some(&Packaging::AddCase(case_spec("C1"))), PCT).unwrap();
    let e = db.with_conn(|c| check_pair(c, None, s, Master::Case)).unwrap_err();
    assert!(invalid(e).contains("already has cases"));
    let (_, s2) = make_pair(&db, "CASE", "SINGLE");
    let e = db.with_conn(|c| check_pair(c, None, s2, Master::Case)).unwrap_err();
    assert!(invalid(e).contains("already follows"));
}

#[test]
fn a_single_in_an_alias_group_cannot_follow_a_case_but_can_be_master() {
    use crate::packaging::check_pair;
    let db = db();
    let mut m = w("M1", "MEMBER", 100, 180);
    m.alias_group_id = Some(1);
    let member = db.add(&m, PCT).unwrap();
    let e = db.with_conn(|c| check_pair(c, None, member, Master::Case)).unwrap_err();
    assert!(invalid(e).contains("alias or variant group"));
    let out = db.save(Some(member), &write_of(&db.get(member).unwrap().unwrap()), Some(&Packaging::AddCase(case_spec("C1"))), PCT).unwrap();
    near(row(&db, out.created_id.unwrap()).cost, 720.0); // 24 x the alias group's $30.00
}

#[test]
fn unlinking_leaves_two_ordinary_products_with_their_prices() {
    let db = db();
    let (case, single) = make_pair(&db, "CASE", "SINGLE");
    let p = write_of(&db.get(case).unwrap().unwrap());
    db.save(Some(case), &p, Some(&Packaging::Unlink), PCT).unwrap();
    let c = row(&db, case);
    assert_eq!((c.is_case, c.link, c.qty, c.master.clone(), c.single_mode.clone()), (0, None, None, None, None));
    money(&c, 24.00, 30.00);
    near(row(&db, single).price, 1.50);
    assert_eq!(db.pack_info(case).unwrap().role, PackRole::None);
    edit(&db, case, |p| {
        p.cost_cents = 9900;
        p.price_cents = 12000;
    })
    .unwrap();
    near(row(&db, single).price, 1.50);
    // only a case can be unlinked
    let s = add(&db, "S9", "S9", 100, 150);
    let e = db.save(Some(s), &w("S9", "S9", 100, 150), Some(&Packaging::Unlink), PCT).unwrap_err();
    assert_eq!(invalid(e), "Only a case can be unlinked.");
}

// ───────────────────────────── groups ─────────────────────────────

#[test]
fn the_group_takes_over_a_single_that_followed_a_case() {
    let db = db();
    let (case, single) = make_pair(&db, "CASE", "SINGLE"); // single stock 0 so far
    db.with_conn(|c| c.execute("UPDATE products SET stock = 120 WHERE id = ?1", [single]).unwrap());
    let join = JoinGroup { mode: PriceMode::Markup, price_cents: 0 };
    let pre = db.preview_join_group(single, (GroupKind::Variant, 1), &join, PCT).unwrap();
    assert_eq!((pre.case_name.as_str(), pre.units, pre.moved_stock, pre.group_stock_before, pre.group_stock_after), ("COLA CASE 24", 24.0, 120.0, 40.0, 160.0));
    assert_eq!((pre.old_cost_cents, pre.old_price_cents, pre.new_cost_cents, pre.new_price_cents), (2400, 3000, 288000, 316800));
    // previewing changed nothing
    assert_eq!(row(&db, case).master.as_deref(), Some("case"));

    let mut p = write_of(&db.get(single).unwrap().unwrap());
    p.variant_group_id = Some(1);
    let out = db.save(Some(single), &p, Some(&Packaging::JoinGroup(join)), PCT).unwrap();
    assert_eq!(out.moved_stock, 120.0);
    let c = row(&db, case);
    assert_eq!((c.master.clone(), c.single_mode.clone(), c.case_mode.clone()), (None, None, None));
    money(&c, 2880.00, 3168.00);
    assert_eq!((row(&db, single).stock, db.with_conn(|c| c.query_row("SELECT stock FROM variant_groups WHERE id = 1", [], |r| r.get::<_, f64>(0)).unwrap())), (0.0, 160.0));
    assert_eq!(db.pack_info(case).unwrap().role, PackRole::CaseOfSingle);
}

#[test]
fn an_alias_group_takes_over_without_moving_stock_and_a_priceless_group_is_refused() {
    let db = db();
    let (_, single) = make_pair(&db, "CASE", "SINGLE");
    db.with_conn(|c| c.execute("UPDATE products SET stock = 7 WHERE id = ?1", [single]).unwrap());
    let join = JoinGroup { mode: PriceMode::PackDiscount { percent: 10.0 }, price_cents: 0 };
    let pre = db.preview_join_group(single, (GroupKind::Alias, 1), &join, PCT).unwrap();
    assert_eq!((pre.moved_stock, pre.new_cost_cents, pre.new_price_cents), (0.0, 72000, 97200), "24 x 30.00 cost, 24 x 45.00 less 10 %");
    let e = db.preview_join_group(single, (GroupKind::Variant, 2), &join, PCT).unwrap_err();
    assert!(invalid(e).contains("has no cost yet"));
    let plain = add(&db, "P1", "PLAIN", 100, 150);
    let e = db.preview_join_group(plain, (GroupKind::Alias, 1), &join, PCT).unwrap_err();
    assert!(invalid(e).contains("doesn't follow a case"));
}

#[test]
fn a_case_of_a_whole_variant_group_takes_its_numbers_from_the_group() {
    let db = db();
    let mut member = w("D1", "DOVE LAVENDER", 12000, 25000);
    member.variant_group_id = Some(1);
    let member = db.add(&member, PCT).unwrap();
    let g = NewGroupCase { variant_group_id: 1, case: NewCase { units: 6.0, barcode: "G6".into(), name: "DOVE 6 PACK".into(), mode: PriceMode::Markup, price_cents: 0 } };
    let out = db.save(Some(member), &write_of(&db.get(member).unwrap().unwrap()), Some(&Packaging::AddGroupCase(g)), PCT).unwrap();
    let case = out.created_id.unwrap();
    let r = row(&db, case);
    money(&r, 720.00, 792.00);
    assert_eq!((r.group_link, r.link, r.qty), (Some(1), None, Some(6)));
    assert_eq!(db.pack_info(case).unwrap().role, PackRole::CaseOfVariantGroup);
    // no discount of its own: it follows the group's
    let c = db.get(case).unwrap().unwrap().case.unwrap();
    assert!(c.follow_group_discount);
    // an unknown group is refused and saves nothing
    let n = count(&db);
    let g = NewGroupCase { variant_group_id: 99, case: NewCase { units: 6.0, barcode: "G7".into(), name: "X".into(), mode: PriceMode::Markup, price_cents: 0 } };
    let e = db.save(None, &w("N1", "NEW", 1, 2), Some(&Packaging::AddGroupCase(g)), PCT).unwrap_err();
    assert_eq!(invalid(e), "Pick the variant group the case is made of.");
    assert_eq!(count(&db), n);
}

#[test]
fn a_variant_group_case_tells_follow_the_group_from_custom_with_no_discount() {
    let db = db();
    let case = db
        .add(
            &{
                let mut c = w("G6", "DOVE 6 PACK", 0, 0);
                c.case = Some(CaseSetting::new(Some(CaseLink::VariantGroup(1)), 6.0, PriceMode::Markup));
                c.case.as_mut().unwrap().follow_group_discount = true;
                c
            },
            PCT,
        )
        .unwrap();
    let discount_columns = |db: &ProductsDb| -> (Option<i64>, Option<i64>, Option<f64>) {
        db.with_conn(|c| c.query_row("SELECT discount_level1_id, inline_discount1_qty, inline_discount1_pct FROM products WHERE id = ?1", [case], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap())
    };
    let get = |db: &ProductsDb| db.get(case).unwrap().unwrap();
    assert_eq!(discount_columns(&db), (None, None, None));
    assert!(get(&db).case.unwrap().follow_group_discount);

    // custom, and none: stored as the zero rule so it is not mistaken for "follow"
    edit(&db, case, |p| p.case.as_mut().unwrap().follow_group_discount = false).unwrap();
    assert_eq!(discount_columns(&db), (None, Some(0), Some(0.0)));
    let d = get(&db);
    assert!(!d.case.unwrap().follow_group_discount);
    assert_eq!(d.discounts.slot1, None, "the zero rule reads as no discount");

    // custom with a real discount
    edit(&db, case, |p| {
        p.case.as_mut().unwrap().follow_group_discount = false;
        p.discounts = DiscountSetting { slot1: Some(SlotSetting { source: SlotSource::Custom { min_qty: 3, percent: 5.0 }, starts: None, ends: None }), slot2: None, stack: false };
    })
    .unwrap();
    assert_eq!(discount_columns(&db), (None, Some(3), Some(5.0)));
    assert!(!get(&db).case.unwrap().follow_group_discount);

    // and back to following the group
    edit(&db, case, |p| {
        p.case.as_mut().unwrap().follow_group_discount = true;
        p.discounts = Default::default();
    })
    .unwrap();
    assert_eq!(discount_columns(&db), (None, None, None));
    assert!(get(&db).case.unwrap().follow_group_discount);
}

// ───────────────────────────── the Python app on the same file ─────────────────────────────

/// Writes a pair with the Rust app into the file named by POS_INTEROP_DB, for the Python app to open
/// (run by hand: `POS_INTEROP_DB=/tmp/x/data/products.db cargo test -p pos-db interop -- --ignored`).
#[test]
#[ignore]
fn interop_write_pair_for_python() {
    let path = std::env::var("POS_INTEROP_DB").expect("POS_INTEROP_DB");
    let db = ProductsDb::open(&path).unwrap();
    let (case, single) = make_pair(&db, "RUSTCASE", "RUSTSINGLE");
    let single_master = add(&db, "RS1", "RUST SINGLE M", 100, 180);
    db.save(Some(single_master), &w("RS1", "RUST SINGLE M", 100, 180), Some(&Packaging::AddCase(case_spec("RUSTC24"))), PCT).unwrap();
    println!("PAIR {case} {single} {single_master}");
}

/// Reads a pair the Python app made (see `interop_write_pair_for_python`) and edits it from Rust.
#[test]
#[ignore]
fn interop_read_pair_from_python() {
    let path = std::env::var("POS_INTEROP_DB").expect("POS_INTEROP_DB");
    let db = ProductsDb::open(&path).unwrap();
    let case: i64 = std::env::var("PY_CASE").unwrap().parse().unwrap();
    let single: i64 = std::env::var("PY_SINGLE").unwrap().parse().unwrap();
    assert_eq!(db.pack_info(case).unwrap().role, PackRole::CaseMaster);
    assert_eq!(db.pack_info(single).unwrap().role, PackRole::SingleFollower);
    let d = db.get(case).unwrap().unwrap().case.unwrap();
    assert_eq!((d.master, d.units, d.single_mode), (Master::Case, 24.0, SingleMode::Follow { premium_pct: 20.0 }));
    edit(&db, case, |p| {
        p.cost_cents = 3000;
        p.price_cents = 3600;
    })
    .unwrap();
    let s = row(&db, single);
    println!("RUST CASCADE {} {}", s.cost, s.price);
    near(s.cost, 1.25);
    near(s.price, 1.80);
}

#[test]
fn barcode_exists_ignores_case_and_spaces() {
    let db = db();
    add(&db, "ABC123", "ONE", 100, 150);
    assert!(db.barcode_exists(" abc123 ").unwrap());
    assert!(!db.barcode_exists("NOPE").unwrap());
}

/// A group nobody belongs to yet has cost 0. The first product put in it, new or existing, gives it
/// its cost and price, through `save` (the dialog's path) as well as `add` / `update`.
#[test]
fn the_first_product_in_an_empty_group_gives_it_its_cost_through_save() {
    use pos_core::GroupKind;
    for (kind, table) in [(GroupKind::Variant, "variant_groups"), (GroupKind::Alias, "alias_groups")] {
        let db = db();
        let group = db.create_price_group(kind, "NEW GROUP").unwrap();
        let cost_price = |db: &ProductsDb| -> (f64, f64) {
            db.with_conn(|c| c.query_row(&format!("SELECT cost, selling_price FROM {table} WHERE id = ?1"), [group.id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap())
        };
        assert_eq!(cost_price(&db), (0.0, 0.0));

        // a new product, saved the way the dialog saves it
        let mut p = w("M1", "MEMBER ONE", 500, 700);
        match kind {
            GroupKind::Variant => p.variant_group_id = Some(group.id),
            GroupKind::Alias => p.alias_group_id = Some(group.id),
        }
        let m1 = db.save(None, &p, None, PCT).unwrap().id;
        assert_eq!(cost_price(&db), (5.0, 7.0), "{table}: the first member sets the group's cost");

        // a second member follows the group and leaves it alone
        let mut q = w("M2", "MEMBER TWO", 900, 1200);
        match kind {
            GroupKind::Variant => q.variant_group_id = Some(group.id),
            GroupKind::Alias => q.alias_group_id = Some(group.id),
        }
        db.save(None, &q, None, PCT).unwrap();
        assert_eq!(cost_price(&db), (5.0, 7.0));
        let _ = m1;

        // an existing product moved into another empty group gives that group its cost too
        let g2 = db.create_price_group(kind, "OTHER GROUP").unwrap();
        let loose = add(&db, "L1", "LOOSE", 250, 350);
        edit(&db, loose, |p| match kind {
            GroupKind::Variant => p.variant_group_id = Some(g2.id),
            GroupKind::Alias => p.alias_group_id = Some(g2.id),
        })
        .unwrap();
        let (c, pr): (f64, f64) = db.with_conn(|c| c.query_row(&format!("SELECT cost, selling_price FROM {table} WHERE id = ?1"), [g2.id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap());
        assert_eq!((c, pr), (2.5, 3.5), "{table}: an existing product moved in sets the empty group's cost");
    }
}

/// A case's parent picker leaves cases (and the case itself) out in the query, so a long run of cases
/// can never push every valid product beyond the limit.
#[test]
fn the_parent_picker_filters_in_the_query_and_keeps_variant_members() {
    use pos_core::GroupKind;
    let db = db();
    // 5 cases whose names sort before the real product
    for i in 0..5 {
        let mut c = w(&format!("C{i}"), &format!("AAA CASE {i}"), 100, 200);
        c.case = Some(pos_core::CaseSetting::new(None, 6.0, pos_core::PriceMode::Markup));
        db.add(&c, 0.10).unwrap();
    }
    let real = add(&db, "R1", "AAA REAL SINGLE", 100, 200);
    let got = db.case_parent_candidates("AAA", None, 3).unwrap();
    assert_eq!(got.iter().map(|r| r.id).collect::<Vec<_>>(), [real], "limit 3, yet the one valid match is found");
    assert!(db.case_parent_candidates("AAA", Some(real), 3).unwrap().is_empty(), "the case itself is never offered");
    assert_eq!(db.case_parent_candidates("", None, 50).unwrap().len(), 1);
    // a variant-group member is allowed, and says which group it is in
    let g = db.create_price_group(GroupKind::Variant, "DOVE").unwrap();
    let mut m = w("V1", "DOVE ROSE", 400, 600);
    m.variant_group_id = Some(g.id);
    db.add(&m, 0.10).unwrap();
    let got = db.case_parent_candidates("dove", None, 10).unwrap();
    assert_eq!(got.len(), 1);
    assert!(matches!(&got[0].membership, pos_core::Membership::Variant(n) if n == "DOVE"));
}

/// Editing a group member compares with the GROUP's numbers, not its stale own columns: an edit that
/// happens to equal the stale value must still reach the group.
#[test]
fn an_edit_that_matches_a_members_stale_own_cost_still_updates_the_group() {
    use pos_core::GroupKind;
    let db = db();
    let g = db.create_price_group(GroupKind::Alias, "FANTA").unwrap();
    let mut m = w("F1", "FANTA 500", 500, 700);
    m.alias_group_id = Some(g.id);
    let id = db.add(&m, 0.10).unwrap(); // the group now costs 5.00 / 7.00
    // the member's own columns go stale (the group is the authority)
    db.with_conn(|c| c.execute("UPDATE products SET cost = 1.0, selling_price = 2.0 WHERE id = ?1", [id]).unwrap());
    let mut edit = m.clone();
    edit.cost_cents = 100; // the same as the stale own value, different from the group's 5.00
    edit.price_cents = 200;
    let out = db.update(id, &edit, 0.10).unwrap();
    assert_eq!(out.group_sync.map(|s| (s.cost_cents, s.price_cents)), Some((100, 200)), "the edit reached the group");
    assert_eq!(db.get(id).unwrap().unwrap().cost_cents, 100);
}

// ── weighed goods ─────────────────────────────────────────────────────────

fn add_weighed(db: &ProductsDb, barcode: &str, name: &str, unit: SoldBy) -> i64 {
    let mut p = w(barcode, name, 100, 150);
    p.sold_by = unit;
    db.add(&p, PCT).unwrap()
}

fn unit(db: &ProductsDb, id: i64) -> SoldBy {
    db.get(id).unwrap().unwrap().sold_by
}

#[test]
fn a_weighed_case_of_18_and_a_half_pounds_prices_and_cuts_its_single_in_pounds() {
    let db = db();
    let mut p = w("BOX", "CHICKEN BOX", 3700, 5550);
    p.sold_by = SoldBy::Lb;
    let single = NewSingle { units: 18.5, ..single_spec("LB") };
    let out = db.save(None, &p, Some(&Packaging::AddSingle(single)), PCT).unwrap();
    let (case, loose) = (out.id, out.created_id.unwrap());
    assert_eq!(db.get(case).unwrap().unwrap().case.unwrap().units, 18.5);
    assert_eq!((unit(&db, case), unit(&db, loose)), (SoldBy::Lb, SoldBy::Lb));
    near(row(&db, loose).cost, 2.0);
}

#[test]
fn part_of_a_piece_is_refused_unless_the_item_is_weighed() {
    let db = db();
    let single = NewSingle { units: 2.5, ..single_spec("S") };
    let e = db.save(None, &w("BOX", "BOX", 1000, 1500), Some(&Packaging::AddSingle(single)), PCT).unwrap_err();
    assert_eq!(invalid(e), "Units per case must be a whole number unless the item is sold by lb or kg.");
    assert_eq!(count(&db), 0, "nothing was saved");
}

#[test]
fn changing_the_unit_of_a_single_carries_to_its_case() {
    let db = db();
    let (case, single) = make_pair(&db, "C", "S");
    edit(&db, single, |p| p.sold_by = SoldBy::Kg).unwrap();
    assert_eq!((unit(&db, case), unit(&db, single)), (SoldBy::Kg, SoldBy::Kg));
}

#[test]
fn a_group_takes_only_products_sold_the_same_way() {
    let db = db();
    db.with_conn(|c| c.execute("INSERT INTO variant_groups (id, name, cost, selling_price) VALUES (9, 'CUTS', 1.0, 1.5)", [])).unwrap();
    let first = add_weighed(&db, "A", "A", SoldBy::Lb);
    edit(&db, first, |p| p.variant_group_id = Some(9)).unwrap();
    let each = add_weighed(&db, "B", "B", SoldBy::Each);
    let e = edit(&db, each, |p| p.variant_group_id = Some(9)).unwrap_err();
    assert_eq!(invalid(e), "That group is sold by lb. Set \"Sold by\" to match before adding this product.");
}
