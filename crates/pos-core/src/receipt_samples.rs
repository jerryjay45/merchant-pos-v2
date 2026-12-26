//! Sample data for the test print and the live preview: a sale, a void, a refund and the three
//! session reports, built by the real formatter so they follow the saved (or unsaved) layout like a
//! real print. A port of the Python `utils/receipt_samples.py`, checked against it
//! (`tests/samples_golden.rs`).

use crate::{
    escpos::Line,
    print_layout::Layout,
    receipt_format::{
        format_refund_lines, format_sale_lines, format_session_lines, format_void_lines, Biz, GroupTotal, Receipt, ReportType, SaleItem, SessionInfo,
        CashRemoved, RefundPaid, SessionMoney,
        SessionReport, SessionTotals, VoidedReceipt,
    },
    setup_settings::BusinessDetails,
};

/// What can be previewed or test-printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleKind {
    Sale,
    Void,
    Refund,
    ReportFull,
    ReportProducts,
    ReportSummary,
}

impl SampleKind {
    pub const ALL: [SampleKind; 6] =
        [SampleKind::Sale, SampleKind::Void, SampleKind::Refund, SampleKind::ReportFull, SampleKind::ReportProducts, SampleKind::ReportSummary];

    /// The Python names (`sale`, `void`, `refund`, `report_full`, ...).
    pub fn name(self) -> &'static str {
        match self {
            SampleKind::Sale => "sale",
            SampleKind::Void => "void",
            SampleKind::Refund => "refund",
            SampleKind::ReportFull => "report_full",
            SampleKind::ReportProducts => "report_products",
            SampleKind::ReportSummary => "report_summary",
        }
    }

    pub fn from_name(name: &str) -> Self {
        Self::ALL.into_iter().find(|k| k.name() == name).unwrap_or(SampleKind::Sale)
    }
}

fn item(name: &str, qty: f64, price: f64, gct: f64) -> SaleItem {
    SaleItem { product_name: name.into(), quantity: qty, unit_price: price, gct_amount: gct, line_total: qty * price, discount_amount: 0.0, unit: None }
}

/// The sale shown in the sale preview (and the first of the report's receipts).
pub fn sample_receipt() -> Receipt {
    Receipt {
        gct_rate: None,
        receipt_number: "01-0001".into(),
        created_at: "2026-10-16 10:30:00".into(),
        payment_method: "cash".into(),
        cashier_name: Some("SAMPLE CASHIER".into()),
        items: vec![
            item("JUICE BOX 200ML", 2.0, 250.0, 0.0),
            SaleItem { discount_amount: 100.0, ..item("POST HONEY BUNCHES OF OATS W/CINNAMON 14.5 OZ", 1.0, 2000.0, 0.0) },
            item("BREAD", 3.0, 600.0, 0.0),
        ],
        subtotal: 4300.0,
        gct_amount: 0.0,
        discount_amount: 100.0,
        total: 4200.0,
        cash_tendered: 5000.0,
        change_given: 800.0,
        card_amount: 0.0,
        status: "completed".into(),
    }
}

/// Three completed sales (the first is the same sample as the sale preview).
pub fn sample_session_receipts() -> Vec<Receipt> {
    let mk = |num: &str, when: &str, method: &str, items: Vec<SaleItem>| {
        let total: f64 = items.iter().map(|i| i.line_total).sum();
        Receipt {
            gct_rate: None,
            receipt_number: num.into(),
            created_at: when.into(),
            payment_method: method.into(),
            cashier_name: Some("SAMPLE CASHIER".into()),
            gct_amount: items.iter().map(|i| i.gct_amount).sum(),
            subtotal: total,
            total,
            items,
            status: "completed".into(),
            ..Receipt::default()
        }
    };
    vec![
        sample_receipt(),
        mk("01-0002", "2026-10-16 11:05:00", "card", vec![item("JUICE BOX 200ML", 1.0, 250.0, 0.0), item("BREAD", 2.0, 600.0, 0.0)]),
        mk(
            "01-0003",
            "2026-10-16 14:20:00",
            "cash",
            vec![item("BREAD", 1.0, 600.0, 0.0), item("RICE 2LB", 2.0, 380.0, 0.0), item("DISH SOAP 500ML", 1.0, 450.0, 58.70)],
        ),
    ]
}

pub fn sample_session() -> SessionInfo {
    SessionInfo {
        id: 12,
        user_id: Some(1),
        cashier_seq: Some(12),
        status: "closed".into(),
        opened_at: "2026-10-16 08:00:00".into(),
        closed_at: Some("2026-10-16 16:45:00".into()),
    }
}

pub fn sample_session_voided() -> Vec<VoidedReceipt> {
    vec![VoidedReceipt { receipt_number: "01-0004".into(), created_at: "2026-10-16 15:10:00".into(), total: 750.0, reason: Some("Customer changed mind".into()), ..VoidedReceipt::default() }]
}

pub fn sample_money(receipts: &[Receipt]) -> SessionMoney {
    let gross: f64 = receipts.iter().map(|r| r.total).sum();
    let card: f64 = receipts.iter().filter(|r| r.payment_method == "card").map(|r| r.total).sum();
    SessionMoney {
        gross, refunds: 500.0, gct_net: receipts.iter().map(|r| r.gct_amount).sum(), cash: gross - card,
        card,
        exchanges: 0,
        gct_rate: None,
        no_sale_opens: 1,
        first_receipt: Some("01-0001".into()),
        last_receipt: Some("01-0004".into()),
    }
}

pub fn sample_session_totals(receipts: &[Receipt], voided: &[VoidedReceipt]) -> SessionTotals {
    SessionTotals {
        transaction_count: (receipts.len() + voided.len()) as i64,
        voided_count: voided.len() as i64,
        refunded_count: 0,
        total_sales: receipts.iter().map(|r| r.total).sum(),
        total_gct: receipts.iter().map(|r| r.gct_amount).sum(),
        total_discount: receipts.iter().map(|r| r.discount_amount).sum(),
    }
}

/// product -> sales group, for the sample "SALES BY GROUP" section.
fn group_of(product: &str) -> &'static str {
    match product {
        "JUICE BOX 200ML" => "BEVERAGES",
        "BREAD" => "BAKERY",
        "RICE 2LB" | "POST HONEY BUNCHES OF OATS W/CINNAMON 14.5 OZ" => "GROCERY",
        "DISH SOAP 500ML" => "HOUSEHOLD",
        _ => "OTHER",
    }
}

pub fn sample_group_totals(receipts: &[Receipt]) -> Vec<GroupTotal> {
    let mut groups: Vec<GroupTotal> = Vec::new();
    for r in receipts {
        for it in &r.items {
            let name = group_of(&it.product_name);
            match groups.iter_mut().find(|g| g.group_name == name) {
                Some(g) => {
                    g.item_count += it.quantity;
                    g.total_sales += it.line_total;
                }
                None => groups.push(GroupTotal { group_name: name.into(), item_count: it.quantity, total_sales: it.line_total }),
            }
        }
    }
    // biggest first; equal totals keep their order (a stable sort, like Python's)
    groups.sort_by(|a, b| b.total_sales.partial_cmp(&a.total_sales).unwrap_or(std::cmp::Ordering::Equal));
    groups
}

/// The business details when they are filled in, otherwise a stand-in, field by field. The default
/// name "My Business" counts as not filled in.
pub fn sample_biz(real: &BusinessDetails) -> Biz {
    let pick = |value: &str, fallback: &str| if value.is_empty() { fallback.to_string() } else { value.to_string() };
    Biz {
        name: if real.name.is_empty() || real.name == "My Business" { "MY STORE".to_string() } else { real.name.clone() },
        address: pick(&real.address, "1 MAIN STREET, PORTMORE"),
        phone: pick(&real.phone, "876-555-0100"),
        tax_id: pick(&real.tax_id, "123-456-789"),
        subtitle: real.subtitle.clone(),
        receipt_footer: Some(pick(&real.receipt_footer, "Thank you for your business!")),
    }
}

/// The unfinished lines for a sample (the caller applies the finish pass). `now` is the print time as
/// `16/10/2026 16:45`; `gct_rate_pct` is the rate shown on the sale sample.
pub fn preview_lines(kind: SampleKind, biz: &Biz, currency: &str, lay: &Layout, now: &str, gct_rate_pct: f64) -> Vec<Line> {
    let width = lay.width() as usize;
    let r = sample_receipt();
    match kind {
        SampleKind::ReportFull | SampleKind::ReportProducts | SampleKind::ReportSummary => {
            let report_type = match kind {
                SampleKind::ReportFull => ReportType::Full,
                SampleKind::ReportProducts => ReportType::Products,
                _ => ReportType::Summary,
            };
            let receipts = sample_session_receipts();
            let voided = sample_session_voided();
            let totals = sample_session_totals(&receipts, &voided);
            let groups = sample_group_totals(&receipts);
            let session = sample_session();
            let with_receipts: &[Receipt] = if matches!(report_type, ReportType::Full | ReportType::Products) { &receipts } else { &[] };
            format_session_lines(&SessionReport {
                session: &session,
                totals: &totals,
                cashier_name: "SAMPLE CASHIER",
                biz,
                opened_by: "SAMPLE SUPERVISOR",
                closed_by: "SAMPLE SUPERVISOR",
                currency,
                report_type,
                group_totals: &groups,
                voided_receipts: &voided,
                all_receipts: with_receipts,
                width,
                cash: None,
                layout: lay,
                money: Some(&SessionMoney { gct_rate: Some(gct_rate_pct / 100.0), ..sample_money(&receipts) }),
                refunds: &[RefundPaid {
                    receipt_number: "01-0001".into(),
                    amount: 500.0,
                    reason: Some("Damaged item".into()),
                    by_name: Some("SAMPLE SUPERVISOR".into()),
                }],
                paid_outs: &[CashRemoved { safe_drop: false, amount: 300.0, reason: "Ice".into(), recorded_by_name: Some("SAMPLE SUPERVISOR".into()) }],
                now,
            })
        }
        SampleKind::Void => format_void_lines(&r, biz, "SAMPLE SUPERVISOR", "Customer changed mind", currency, width, lay, now),
        SampleKind::Refund => format_refund_lines(&r, biz, 500.0, "partial", "SAMPLE SUPERVISOR", "Damaged item", currency, width, lay, now, &[]),
        SampleKind::Sale => format_sale_lines(&Receipt { gct_rate: Some(gct_rate_pct / 100.0), ..r }, biz, currency, width, lay),
    }
}
