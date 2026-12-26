//! One session's figures, for the Reports page and for printing (the till's X-report and the
//! manager's reports), so the screen and the paper can't disagree.

use std::collections::HashMap;

use pos_core::{
    receipt_format::{format_session_lines, Biz, CashSummary, GroupTotal, RefundPaid, ReportType, SessionReport, VoidedReceipt},
    print_settings::PrintSettings,
    ConfigRepository, CountBy, DrawerRepository, ShiftCash, TakingsRepository,
};
use pos_db::report::{SalesFigures, SessionRecord};
use pos_print::{
    manager::{finish, receipt_job},
    PrintJob,
};

use crate::supervisor::Ctx;

pub struct Data {
    pub record: SessionRecord,
    pub figures: SalesFigures,
    pub groups: Vec<GroupTotal>,
    pub voided: Vec<VoidedReceipt>,
    pub refunds: Vec<RefundPaid>,
    pub cash: Option<CashSummary>,
}

pub fn gather(ctx: &Ctx, session: i64) -> Result<Data, String> {
    let text = |e: pos_core::StorageError| e.to_string();
    let record = ctx.users.session_record(session).map_err(text)?;
    let mut figures = ctx.sales.session_figures(session).map_err(text)?;

    let mut groups: HashMap<String, (f64, f64)> = HashMap::new();
    for (product, qty, total) in &figures.lines {
        let g = groups.entry(ctx.products.group_name_of(*product)).or_default();
        g.0 += qty;
        g.1 += total;
    }
    let mut groups: Vec<GroupTotal> = groups.into_iter().map(|(group_name, (item_count, total_sales))| GroupTotal { group_name, item_count, total_sales }).collect();
    groups.sort_by(|a, b| b.total_sales.total_cmp(&a.total_sales).then_with(|| a.group_name.cmp(&b.group_name)));

    let name = |id| Some(ctx.users.full_name(id)).filter(|n| !n.is_empty());
    let voided = std::mem::take(&mut figures.voided).into_iter().map(|(mut v, by)| {
        v.voided_by_name = name(by);
        v
    }).collect();
    let refunds = std::mem::take(&mut figures.refunds).into_iter().map(|(mut r, by)| {
        r.by_name = name(by);
        r
    }).collect();

    figures.money.no_sale_opens = record.drawer_opens;

    let count_by = CountBy::load(&*ctx.config).map_err(text)?;
    let shift = ctx.users.shift_state(session).map_err(text)?;
    let takings = ctx.sales.takings(session).map_err(text)?;
    let (paid_outs, safe_drops) = ctx.users.cash_removed(session).map_err(text)?;
    let dollars = |c: i64| c as f64 / 100.0;
    let cash = shift.float.map(|float| {
        let expected = dollars(ShiftCash { float, cash_sales: takings.cash_sales, cash_refunds: takings.cash_refunds, paid_outs, safe_drops }.expected());
        CashSummary {
            float: dollars(float),
            cash_sales: dollars(takings.cash_sales),
            cash_refunds: dollars(takings.cash_refunds),
            paid_outs: dollars(paid_outs),
            safe_drops: dollars(safe_drops),
            is_open: shift.open,
            expected,
            counted: record.counted,
            pending: !shift.open && record.counted.is_none() && count_by != CountBy::Nobody,
            count_on: count_by != CountBy::Nobody,
            variance: record.counted.map_or(0.0, |c| c - expected),
            counted_by: record.counted_by.clone(),
            no_sale_opens: record.drawer_opens,
            cashier_count: record.cashier_count,
            // the cashier has yet to count: the slip must not show what should be there
            blind: count_by == CountBy::Cashier && record.cashier_count.is_none() && record.counted.is_none(),
        }
    });
    Ok(Data { record, figures, groups, voided, refunds, cash })
}

pub fn session_label(user_id: Option<i64>, seq: i64) -> String {
    match user_id {
        Some(u) => format!("C{u:02}-{seq:04}"),
        None => format!("{seq:04}"),
    }
}

/// The report as a print job (one copy, never the drawer); a text copy is saved alongside.
pub fn print_job(ctx: &Ctx, session: i64, kind: ReportType) -> Result<PrintJob, String> {
    let text = |e: pos_core::StorageError| e.to_string();
    let cfg = &*ctx.config;
    let data = gather(ctx, session)?;
    let settings = PrintSettings::load(cfg).map_err(text)?;
    let b = cfg.business_details().map_err(text)?;
    let biz = Biz {
        name: b.name,
        subtitle: b.subtitle,
        address: b.address,
        phone: b.phone,
        tax_id: b.tax_id,
        receipt_footer: Some(b.receipt_footer).filter(|f| !f.is_empty()),
    };
    let symbol = cfg.get("currency_symbol").map_err(text)?.filter(|s| !s.is_empty()).unwrap_or_else(|| "$".into());
    let receipts = match kind {
        ReportType::Full | ReportType::Products => ctx.sales.session_receipts(session).map_err(text)?,
        _ => Vec::new(),
    };
    let now = chrono::Local::now();
    let printed = now.format("%d/%m/%Y %H:%M").to_string();
    let lines = format_session_lines(&SessionReport {
        session: &data.record.info,
        totals: &data.figures.totals,
        cashier_name: &data.record.cashier,
        biz: &biz,
        opened_by: &data.record.opened_by,
        closed_by: &data.record.closed_by,
        currency: &symbol,
        report_type: kind,
        group_totals: &data.groups,
        voided_receipts: &data.voided,
        all_receipts: &receipts,
        width: settings.layout.width() as usize,
        cash: data.cash.as_ref(),
        layout: &settings.layout,
        money: Some(&data.figures.money),
        refunds: &data.refunds,
        paid_outs: &data.record.removed,
        now: &printed,
    });
    let prepared = finish(&lines, &settings);
    if let Some(dir) = &ctx.receipts {
        let folder = match kind {
            ReportType::Full => "full",
            ReportType::Products => "products",
            ReportType::X => "x",
            ReportType::Summary => "summary",
        };
        let info = &data.record.info;
        let label = session_label(info.user_id, info.cashier_seq.unwrap_or(info.id));
        let file = format!("session_{label}_{folder}_{}.txt", now.format("%Y%m%d_%H%M%S"));
        let who = pos_print::safe_folder_name(&data.record.cashier);
        if let Err(e) = pos_print::save_text_copy(dir, &[&who, "sessions", folder], &file, &prepared.text) {
            eprintln!("Could not save the report copy: {e}");
        }
    }
    Ok(receipt_job(&prepared, &settings, None, Some(1)))
}
