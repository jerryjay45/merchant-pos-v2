//! The lines the Python formatter produced (`tests/golden/gen_receipt_golden.py`) for a spread of
//! receipts, paper widths, business details, layouts and session reports. The Rust formatter must
//! give the same lines, kind for kind.:" on a sale; the Rust formatter
//! prints the rate it is given, so these cases pass 16.5.)

use pos_core::{
    escpos::Line,
    print_layout::Layout,
    receipt_format::{
        format_refund_lines, RefundedItem, format_sale_lines, format_session_lines, format_void_lines, session_label, Biz, CashSummary, GroupTotal, Receipt, ReportType,
        SaleItem, SessionInfo,
        CashRemoved, RefundPaid, SessionMoney, SessionReport, SessionTotals, VoidedReceipt,
    },
};
use serde_json::Value;

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn biz_of(v: &Value) -> Biz {
    Biz {
        name: s(&v["name"]),
        subtitle: s(&v["subtitle"]),
        address: s(&v["address"]),
        phone: s(&v["phone"]),
        tax_id: s(&v["tax_id"]),
        receipt_footer: v.get("receipt_footer").and_then(Value::as_str).map(str::to_string),
    }
}

fn receipt_of(v: &Value) -> Receipt {
    Receipt {
        gct_rate: v["gct_rate"].as_f64(),
        receipt_number: s(&v["receipt_number"]),
        created_at: s(&v["created_at"]),
        payment_method: s(&v["payment_method"]),
        cashier_name: v["cashier_name"].as_str().map(str::to_string),
        items: v["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|i| SaleItem {
                        product_name: s(&i["product_name"]),
                        quantity: num(&i["quantity"]),
                        unit_price: num(&i["unit_price"]),
                        gct_amount: num(&i["gct_amount"]),
                        line_total: num(&i["line_total"]),
                        discount_amount: num(&i["discount_amount"]),
                        unit: i["unit"].as_str().map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        subtotal: num(&v["subtotal"]),
        gct_amount: num(&v["gct_amount"]),
        discount_amount: num(&v["discount_amount"]),
        total: num(&v["total"]),
        cash_tendered: num(&v["cash_tendered"]),
        change_given: num(&v["change_given"]),
        card_amount: num(&v["card_amount"]),
        status: s(&v["status"]),
    }
}

fn layout_of(v: &Value) -> Layout {
    let strs = |x: &Value| x.as_array().unwrap().iter().map(s).collect::<Vec<_>>();
    Layout {
        escpos: v["escpos"].as_bool().unwrap(),
        heading_size: s(&v["heading_size"]),
        show_address: v["show_address"].as_bool().unwrap(),
        show_phone: v["show_phone"].as_bool().unwrap(),
        show_trn: v["show_trn"].as_bool().unwrap(),
        show_cashier: v["show_cashier"].as_bool().unwrap(),
        header_extra: strs(&v["header_extra"]),
        footer_extra: strs(&v["footer_extra"]),
        ..Layout::default()
    }
}

fn session_of(v: &Value) -> SessionInfo {
    SessionInfo {
        id: v["id"].as_i64().unwrap_or(0),
        user_id: v["user_id"].as_i64(),
        cashier_seq: v["cashier_seq"].as_i64(),
        status: s(&v["status"]),
        opened_at: s(&v["opened_at"]),
        closed_at: v["closed_at"].as_str().map(str::to_string),
    }
}

fn cash_of(v: &Value) -> Option<CashSummary> {
    v.as_object()?;
    Some(CashSummary {
        float: num(&v["float"]),
        cash_sales: num(&v["cash_sales"]),
        cash_refunds: num(&v["cash_refunds"]),
        paid_outs: num(&v["paid_outs"]),
        safe_drops: num(&v["safe_drops"]),
        is_open: v["is_open"].as_bool().unwrap_or(false),
        expected: num(&v["expected"]),
        counted: v["counted"].as_f64(),
        pending: v["pending"].as_bool().unwrap_or(false),
        count_on: v.get("count_on").and_then(Value::as_bool).unwrap_or(true),
        variance: num(&v["variance"]),
        counted_by: v["counted_by"].as_str().map(str::to_string),
        no_sale_opens: v["no_sale_opens"].as_i64().unwrap_or(0),
        cashier_count: v["cashier_count"].as_f64(),
        blind: v["blind"].as_bool().unwrap_or(false),
    })
}

fn lines_of(v: &Value) -> Vec<(String, String)> {
    v.as_array().unwrap().iter().map(|l| (s(&l[0]), s(&l[1]))).collect()
}

fn shown(lines: Vec<Line>) -> Vec<(String, String)> {
    lines.into_iter().map(|l| (l.text, l.kind.name().to_string())).collect()
}

#[test]
fn every_receipt_the_python_formatter_prints_comes_out_the_same() {
    let g: Value = serde_json::from_str(include_str!("golden/receipt_golden.json")).unwrap();
    let now = s(&g["now"]);
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() > 300);
    let mut done = std::collections::BTreeMap::<String, usize>::new();
    for c in cases {
        let (width, currency, lay) = (c["width"].as_u64().unwrap() as usize, s(&c["currency"]), layout_of(&c["layout"]));
        let a = &c["args"];
        let got = match s(&c["fn"]).as_str() {
            "sale" => format_sale_lines(&receipt_of(&a["receipt"]), &biz_of(&a["biz"]), &currency, width, &lay),
            "void" => format_void_lines(&receipt_of(&a["receipt"]), &biz_of(&a["biz"]), &s(&a["voided_by"]), &s(&a["reason"]), &currency, width, &lay, &now),
            "refund" => format_refund_lines(
                &receipt_of(&a["receipt"]),
                &biz_of(&a["biz"]),
                num(&a["refund_amount"]),
                &s(&a["refund_type"]),
                &s(&a["refunded_by"]),
                &s(&a["reason"]),
                &currency,
                width,
                &lay,
                &now,
                &a["items"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|i| RefundedItem {
                                product_name: s(&i["product_name"]),
                                quantity: num(&i["quantity"]),
                                unit: i["unit"].as_str().map(str::to_string),
                                amount: num(&i["line_amount"]),
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            ),
            "session" => {
                let receipts: Vec<Receipt> = a["all_receipts"].as_array().map(|r| r.iter().map(receipt_of).collect()).unwrap_or_default();
                let voided: Vec<VoidedReceipt> = a["voided_receipts"]
                    .as_array()
                    .map(|v| {
                        v.iter()
                            .map(|x| VoidedReceipt {
                                receipt_number: s(&x["receipt_number"]),
                                created_at: s(&x["created_at"]),
                                total: num(&x["total"]),
                                reason: x["reason"].as_str().map(str::to_string),
                                voided_at: x["voided_at"].as_str().map(str::to_string),
                                voided_by_name: x["voided_by_name"].as_str().map(str::to_string),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let groups: Vec<GroupTotal> = a["group_totals"]
                    .as_array()
                    .map(|v| v.iter().map(|x| GroupTotal { group_name: s(&x["group_name"]), item_count: num(&x["item_count"]), total_sales: num(&x["total_sales"]) }).collect())
                    .unwrap_or_default();
                let t = &a["totals"];
                let totals = SessionTotals {
                    transaction_count: t["transaction_count"].as_i64().unwrap_or(0),
                    voided_count: t["voided_count"].as_i64().unwrap_or(0),
                    refunded_count: t["refunded_count"].as_i64().unwrap_or(0),
                    total_sales: num(&t["total_sales"]),
                    total_gct: num(&t["total_gct"]),
                    total_discount: num(&t["total_discount"]),
                };
                let session = session_of(&a["session"]);
                let biz = biz_of(&a["biz"]);
                let cash = cash_of(&a["cash"]);
                let opt = |v: &Value| v.as_str().map(str::to_string);
                let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
                let money = a["money"].as_object().map(|_| {
                    let m = &a["money"];
                    SessionMoney {
                        gross: num(&m["gross"]),
                        refunds: num(&m["refunds"]),
                        gct_net: num(&m["gct_net"]),
                        cash: num(&m["cash"]),
                        card: num(&m["card"]),
                        exchanges: m["exchanges"].as_i64().unwrap_or(0),
                        first_receipt: opt(&m["first_receipt"]),
                        last_receipt: opt(&m["last_receipt"]),
                        gct_rate: m["gct_rate"].as_f64(),
                        no_sale_opens: m["no_sale_opens"].as_i64().unwrap_or(0),
                    }
                });
                let refunds: Vec<RefundPaid> = list(&a["refunds"])
                    .iter()
                    .map(|r| RefundPaid { receipt_number: s(&r["receipt_number"]), amount: num(&r["amount"]), reason: opt(&r["reason"]), by_name: opt(&r["by_name"]) })
                    .collect();
                let paid_outs: Vec<CashRemoved> = list(&a["paid_outs"])
                    .iter()
                    .map(|p| CashRemoved { safe_drop: p["kind"] == "safe_drop", amount: num(&p["amount"]), reason: s(&p["reason"]), recorded_by_name: opt(&p["recorded_by_name"]) })
                    .collect();
                format_session_lines(&SessionReport {
                    money: money.as_ref(),
                    refunds: &refunds,
                    paid_outs: &paid_outs,
                    session: &session,
                    totals: &totals,
                    cashier_name: &s(&a["cashier_name"]),
                    biz: &biz,
                    opened_by: &s(&a["opened_by"]),
                    closed_by: &s(&a["closed_by"]),
                    currency: &currency,
                    report_type: ReportType::from_name(&s(&a["report_type"])),
                    group_totals: &groups,
                    voided_receipts: &voided,
                    all_receipts: &receipts,
                    width,
                    cash: cash.as_ref(),
                    layout: &lay,
                    now: &now,
                })
            }
            other => panic!("unknown case kind {other}"),
        };
        let want = lines_of(&c["out"]);
        let got = shown(got);
        if got != want {
            let first = got.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
            panic!(
                "{} at width {width} differs at line {first}:\n  rust  : {:?}\n  python: {:?}\n(rust has {} lines, python {})\nargs: {a}",
                s(&c["fn"]),
                got.get(first),
                want.get(first),
                got.len(),
                want.len()
            );
        }
        *done.entry(s(&c["fn"])).or_default() += 1;
    }
    assert_eq!(done.keys().map(String::as_str).collect::<Vec<_>>(), ["refund", "sale", "session", "void"]);
}

#[test]
fn session_numbers_are_labelled_like_python() {
    let g: Value = serde_json::from_str(include_str!("golden/receipt_golden.json")).unwrap();
    for c in g["labels"].as_array().unwrap() {
        assert_eq!(session_label(&session_of(&c[0])), s(&c[1]), "{}", c[0]);
    }
}
