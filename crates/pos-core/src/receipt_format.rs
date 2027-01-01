//! Receipt text: a sale, a void, a refund and the session reports (X-report, Z-report, product and
//! summary reports) as a list of styled lines, ready for the ESC/POS builder. A port of the Python
//! `utils/receipt_formatter.py`, line for line (`tests/receipt_golden.rs` checks it against the
//! Python output). Pure formatting: no printing, no database.
//!
//! Differences from Python, all deliberate:
//!  * "now" (void, refund and report timestamps) is passed in, so a reprint can be tested and the
//!    caller decides the clock.

use crate::{
    escpos::{Line, LineKind},
    print_layout::Layout,
    quantity::fmt_qty,
};

// ───────────────────────────── the data a receipt is made from ─────────────────────────────

/// The business details printed at the top.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Biz {
    pub name: String,
    pub subtitle: String,
    pub address: String,
    pub phone: String,
    pub tax_id: String,
    /// None = the default "Thank you for your business!"; "" prints one blank line.
    pub receipt_footer: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SaleItem {
    pub product_name: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub gct_amount: f64,
    pub line_total: f64,
    pub discount_amount: f64,
    /// "lb" or "kg" for weighed goods; `None` for items sold by the piece.
    pub unit: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Receipt {
    /// The GCT rate charged (0.165), or `None` on an older sale that did not record it.
    pub gct_rate: Option<f64>,
    pub receipt_number: String,
    /// As stored: "2026-10-16 10:30:00".
    pub created_at: String,
    pub payment_method: String,
    pub cashier_name: Option<String>,
    pub items: Vec<SaleItem>,
    pub subtotal: f64,
    pub gct_amount: f64,
    pub discount_amount: f64,
    pub total: f64,
    pub cash_tendered: f64,
    pub change_given: f64,
    pub card_amount: f64,
    /// "completed", "voided" or "refunded".
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionInfo {
    pub id: i64,
    pub user_id: Option<i64>,
    pub cashier_seq: Option<i64>,
    pub status: String,
    pub opened_at: String,
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionTotals {
    pub transaction_count: i64,
    pub voided_count: i64,
    pub refunded_count: i64,
    pub total_sales: f64,
    pub total_gct: f64,
    pub total_discount: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GroupTotal {
    pub group_name: String,
    pub item_count: f64,
    pub total_sales: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoidedReceipt {
    pub receipt_number: String,
    pub created_at: String,
    pub total: f64,
    pub reason: Option<String>,
    pub voided_at: Option<String>,
    pub voided_by_name: Option<String>,
}

/// What the shift took and paid back. Gross includes receipts refunded later.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMoney {
    pub gross: f64,
    pub refunds: f64,
    /// GCT after refunds.
    pub gct_net: f64,
    pub cash: f64,
    pub card: f64,
    pub exchanges: i64,
    pub first_receipt: Option<String>,
    pub last_receipt: Option<String>,
    /// Only when every sale was charged the same known rate (0.165).
    pub gct_rate: Option<f64>,
    pub no_sale_opens: i64,
}

/// A refund this shift paid out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RefundPaid {
    pub receipt_number: String,
    pub amount: f64,
    pub reason: Option<String>,
    pub by_name: Option<String>,
}

/// A paid-out or safe drop.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CashRemoved {
    pub safe_drop: bool,
    pub amount: f64,
    pub reason: String,
    pub recorded_by_name: Option<String>,
}

/// The cash-drawer figures of a session (float + cash sales - refunds = expected).
#[derive(Debug, Clone, PartialEq)]
pub struct CashSummary {
    pub float: f64,
    pub cash_sales: f64,
    pub cash_refunds: f64,
    pub paid_outs: f64,
    pub safe_drops: f64,
    pub is_open: bool,
    pub expected: f64,
    pub counted: Option<f64>,
    pub pending: bool,
    /// Counting at close is switched on (Setup > Cash Drawer).
    pub count_on: bool,
    pub variance: f64,
    pub counted_by: Option<String>,
    pub no_sale_opens: i64,
    /// What the cashier counted, before a supervisor confirmed or corrected it.
    pub cashier_count: Option<f64>,
    /// The cashier has not counted yet, so the cash figures are hidden.
    pub blind: bool,
}

/// Which session report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportType {
    /// Interim totals for a session still open.
    X,
    /// Line items + product totals + group totals.
    Full,
    /// Product totals only.
    Products,
    /// Totals only.
    Summary,
}

impl ReportType {
    pub fn from_name(name: &str) -> Self {
        match name {
            "x" => Self::X,
            "full" => Self::Full,
            "products" => Self::Products,
            _ => Self::Summary,
        }
    }
}

// ───────────────────────────── text helpers (Python semantics) ─────────────────────────────

fn len(s: &str) -> usize {
    s.chars().count()
}

fn slice(s: &str, from: usize, to: usize) -> String {
    s.chars().skip(from).take(to.saturating_sub(from)).collect()
}

fn lstrip(s: &str) -> &str {
    s.trim_start()
}

/// Python's `str.center`: the extra column of an odd margin goes on the left when the width is odd.
pub(crate) fn center(text: &str, width: usize) -> String {
    let n = len(text);
    if n >= width {
        return text.to_string();
    }
    let marg = width - n;
    let left = marg / 2 + (marg & width & 1);
    format!("{}{}{}", " ".repeat(left), text, " ".repeat(marg - left))
}

fn rjust(text: &str, width: usize) -> String {
    let n = len(text);
    if n >= width { text.to_string() } else { format!("{}{}", " ".repeat(width - n), text) }
}

fn div(width: usize, ch: char) -> String {
    ch.to_string().repeat(width)
}

/// A left-aligned label with a right-aligned value on one line.
fn right(label: &str, value: &str, width: usize) -> String {
    let space = width as i64 - len(label) as i64 - len(value) as i64;
    format!("{label}{}{value}", " ".repeat(space.max(1) as usize))
}

/// Python's `str.splitlines()` (the line breaks it knows, none of them kept).
fn splitlines(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}' => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Word-wrap to `width`, with `indent` on continuation lines. (Python's quirk is kept: once a second
/// word is added to an indented continuation line, the indent is stripped again.)
fn wrap(text: &str, width: usize, indent: usize) -> Vec<String> {
    let prefix = " ".repeat(indent);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if len(&line) + len(word) + usize::from(!line.is_empty()) <= width {
            line = lstrip(&format!("{line} {word}")).to_string();
        } else {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            line = format!("{prefix}{word}");
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.is_empty() { vec![String::new()] } else { lines }
}

/// Word-wrap, then split any single word that is still too long, so nothing runs past the paper.
fn wrap_hard(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in wrap(&joined, width, 0) {
        let mut part = part;
        while len(&part) > width {
            out.push(slice(&part, 0, width));
            part = slice(&part, width, len(&part));
        }
        out.push(part);
    }
    out
}

/// Spaces inside "(...)" are kept together while wrapping (Python marks them with a NUL).
fn keep_parens(label: &str) -> String {
    let chars: Vec<char> = label.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' {
            if let Some(close) = chars[i + 1..].iter().position(|c| *c == ')') {
                out.push('(');
                for c in &chars[i + 1..i + 1 + close] {
                    out.push(if *c == ' ' { '\0' } else { *c });
                }
                out.push(')');
                i += close + 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn line(text: impl Into<String>, kind: LineKind) -> Line {
    Line::new(text, kind)
}

fn normal(text: impl Into<String>) -> Line {
    Line::new(text, LineKind::Normal)
}

/// A label on the left and a value on the right, for rows where either can be long (a person's name,
/// a group name with its item count). If both fit it is exactly `right`; if not, nothing is cut: the
/// label goes on its own line(s) and the value right-aligned on the line below.
fn right_rows(label: &str, value: &str, width: usize, kind: LineKind) -> Vec<Line> {
    if len(label) + 1 + len(value) <= width {
        return vec![line(right(label, value, width), kind)];
    }
    let indent = " ".repeat(len(label) - len(lstrip(label)));
    let kept = keep_parens(label.trim());
    let mut rows: Vec<Line> = wrap_hard(&kept, 8.max(width.saturating_sub(len(&indent))))
        .into_iter()
        .map(|part| line(format!("{indent}{}", part.replace('\0', " ")), kind.clone()))
        .collect();
    rows.extend(wrap_hard(value, width).into_iter().map(|part| line(rjust(&part, width), kind.clone())));
    rows
}

fn item_value_cols(width: usize) -> (usize, usize, usize, usize) {
    let qty_w = 4;
    let remaining = 3.max(width as i64 - qty_w as i64) as usize;
    let price_w = remaining / 3;
    let gct_w = remaining / 3;
    (qty_w, price_w, gct_w, remaining - price_w - gct_w)
}

/// `$1,258.00`, with a thousands separator (a price in the thousands is easy to misread without one).
pub fn cur(amount: f64, symbol: &str) -> String {
    let body = |a: f64| {
        let s = format!("{a:.2}");
        let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
        let mut grouped = String::new();
        for (i, c) in int.chars().enumerate() {
            if i > 0 && (int.len() - i) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(c);
        }
        format!("{grouped}.{frac}")
    };
    if amount < 0.0 { format!("-{symbol}{}", body(-amount)) } else { format!("{symbol}{}", body(amount)) }
}

/// Indent of a product's name in the Z-report's product rows.
const ROW_INDENT: usize = 4;

/// The lines for one product in a Z-report: its full name (wrapped, never cut), then a line with the
/// quantity on the left and the total on the right.
fn item_rows(name: &str, qty: f64, unit: Option<&str>, total: &str, width: usize) -> Vec<String> {
    let qty_str = match unit {
        Some(u) => format!("{} {u}", fmt_qty(qty)),
        None => format!("{}x", fmt_qty(qty)),
    };
    let indent = " ".repeat(ROW_INDENT);
    let avail = 8.max(width.saturating_sub(ROW_INDENT));
    let mut out: Vec<String> = wrap_hard(name, avail).into_iter().map(|p| format!("{indent}{p}")).collect();
    let pad = (2 * ROW_INDENT).min((width as i64 - len(&qty_str) as i64 - 1 - len(total) as i64 - 1).max(0) as usize);
    out.push(right(&format!("{}{qty_str}", " ".repeat(pad)), total, width));
    out
}

fn item_cells(item: &SaleItem, currency: &str) -> [String; 4] {
    [format!("{}{}", fmt_qty(item.quantity), item.unit.as_deref().unwrap_or("")), cur(item.unit_price, currency), cur(item.gct_amount, currency), cur(item.line_total, currency)]
}

/// Column widths for the Qty / Price / GCT / Total table, or None if it can't fit the paper.
///
/// The usual fixed columns are kept when every value fits them with a space in front. A longer value
/// (a weight such as 4.765lb, a large amount) widens its own column, taking room from the others.
fn table_widths(cells: &[[String; 4]], width: usize) -> Option<[usize; 4]> {
    let (qty, price, gct, total) = item_value_cols(width);
    let usual = [qty, price, gct, total];
    let need: [usize; 4] = std::array::from_fn(|col| {
        cells.iter().map(|c| len(&c[col])).chain([len(["Qty", "Price", "GCT", "Total"][col])]).max().unwrap_or(0) + 1
    });
    if need.iter().zip(usual).all(|(n, u)| *n <= u) {
        return Some(usual);
    }
    let needed: usize = need.iter().sum();
    let spare = width.checked_sub(needed)?;
    let qty_w = need[0].max(usual[0].min(need[0] + spare));
    let spare = width - needed - (qty_w - need[0]);
    let share = spare / 3;
    Some([qty_w, need[1] + share, need[2] + share, need[3] + spare - 2 * share])
}

fn items_section(items: &[SaleItem], currency: &str, w: usize) -> Vec<Line> {
    let cells: Vec<[String; 4]> = items.iter().map(|i| item_cells(i, currency)).collect();
    let widths = table_widths(&cells, w);
    let table = widths.is_some();
    let (usual_qty_w, ..) = item_value_cols(w);
    let [qty_w, price_w, gct_w, total_w] = widths.unwrap_or([usual_qty_w, 0, 0, 0]);
    // a widened Qty column grows to the right, so "Qty" and short quantities stay where they were
    let qty_cell = |text: &str| format!("{:<qty_w$}", format!("{text:>usual_qty_w$}"));
    let mut lines = Vec::new();
    if table {
        lines.push(normal(format!("{}{:>price_w$}{:>gct_w$}{:>total_w$}", qty_cell("Qty"), "Price", "GCT", "Total")));
    } else {
        lines.push(normal(right("  Qty x Price", "Total", w)));
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    for (item, [qty, price, gct, total]) in items.iter().zip(&cells) {
        for l in wrap(&item.product_name, w, 2) {
            lines.push(normal(l));
        }
        if table {
            lines.push(normal(format!("{}{price:>price_w$}{gct:>gct_w$}{total:>total_w$}", qty_cell(qty))));
        } else {
            let left = format!("  {qty} x {price}");
            if len(&left) + 1 + len(total) <= w {
                lines.push(normal(right(&left, total, w)));
            } else {
                // absurdly large amounts: the total on its own line
                lines.push(normal(left));
                lines.push(normal(right("  Total:", total, w)));
            }
            if item.gct_amount > 0.0 {
                lines.push(normal(right("  GCT:", gct, w)));
            }
        }
        if item.discount_amount > 0.0 {
            lines.push(normal(right("  Discount:", &format!("-{}", cur(item.discount_amount, currency)), w)));
        }
    }
    lines
}

// ───────────────────────────── dates ─────────────────────────────

fn two(s: &str) -> Option<u32> {
    (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
}

/// `2026-10-16 10:30:00` -> `16/10/2026 10:30`. Text that is not a date prints its first 16 characters.
pub fn ts(dt: &str) -> String {
    parse_ts(dt).unwrap_or_else(|| slice(dt, 0, 16))
}

fn parse_ts(dt: &str) -> Option<String> {
    let b = dt.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' || !dt.is_char_boundary(10) {
        return None;
    }
    let year: u32 = (dt[0..4].bytes().all(|c| c.is_ascii_digit())).then(|| dt[0..4].parse().ok()).flatten()?;
    let (month, day) = (two(&dt[5..7])?, two(&dt[8..10])?);
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => return None,
    };
    if year == 0 || day == 0 || day > days {
        return None;
    }
    let rest = &dt[10..];
    let (hour, minute) = if rest.is_empty() {
        (0, 0)
    } else {
        let mut chars = rest.chars();
        let sep = chars.next()?;
        if sep != ' ' && sep != 'T' {
            return None;
        }
        let t = chars.as_str();
        // HH[:MM[:SS[.ffffff]]] then an optional Z or +HH:MM offset
        let t = t.trim_end_matches('Z');
        let t = match t.rfind(['+', '-']) {
            Some(i) if i >= 2 => &t[..i],
            _ => t,
        };
        let mut parts = t.split(':');
        let h = two(parts.next()?)?;
        let m = match parts.next() {
            Some(m) => two(m)?,
            None => 0,
        };
        if let Some(sec) = parts.next() {
            let (whole, frac) = sec.split_once('.').unwrap_or((sec, ""));
            two(whole).filter(|s| *s < 60)?;
            if !frac.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
        }
        if h > 23 || m > 59 {
            return None;
        }
        (h, m)
    };
    Some(format!("{day:02}/{month:02}/{year:04} {hour:02}:{minute:02}"))
}

// ───────────────────────────── header and footer ─────────────────────────────

/// The business name as centred lines. Each line the user typed is its own printed line, and one
/// that is too long wraps instead of running past the paper. In double-width size every character
/// takes two columns, so a line only has HALF the width.
fn name_lines(name: &str, width: usize, double: bool) -> Vec<String> {
    let avail = if double { 8.max(width / 2) } else { width };
    let mut out = Vec::new();
    for raw in splitlines(name) {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let parts = if double || len(raw) > avail { wrap_hard(raw, avail) } else { vec![raw.to_string()] };
        out.extend(parts.iter().map(|l| center(l, avail)));
    }
    if out.is_empty() { vec![center("", avail)] } else { out }
}

fn header(biz: &Biz, width: usize, lay: &Layout) -> Vec<Line> {
    let mut lines = Vec::new();
    let double = lay.escpos && lay.heading_size == "double";
    for l in name_lines(&biz.name, width, double) {
        lines.push(line(l, LineKind::BizName));
    }
    // optional second line (a branch or tagline), in regular type so it reads smaller than the name
    let subtitle = biz.subtitle.split_whitespace().collect::<Vec<_>>().join(" ");
    if !subtitle.is_empty() {
        for l in wrap_hard(&subtitle, width) {
            lines.push(normal(center(&l, width)));
        }
    }
    if lay.show_address && !biz.address.is_empty() {
        // one typed line = one printed line (a long one wraps); blank lines are ignored
        for raw in splitlines(&biz.address) {
            if !raw.trim().is_empty() {
                for l in wrap_hard(&raw, width) {
                    lines.push(normal(center(&l, width)));
                }
            }
        }
    }
    if lay.show_phone && !biz.phone.is_empty() {
        lines.push(normal(center(&format!("Tel: {}", biz.phone), width)));
    }
    if lay.show_trn && !biz.tax_id.is_empty() {
        lines.push(normal(center(&format!("TRN: {}", biz.tax_id), width)));
    }
    for extra in &lay.header_extra {
        for l in wrap(extra, width, 0) {
            lines.push(normal(center(&l, width)));
        }
    }
    lines.push(line(div(width, '-'), LineKind::Div));
    lines
}

fn footer(biz: &Biz, width: usize, lay: &Layout) -> Vec<Line> {
    let mut lines = vec![line(div(width, '-'), LineKind::Div)];
    let msg = biz.receipt_footer.as_deref().unwrap_or("Thank you for your business!");
    for chunk in msg.split('\n') {
        for l in wrap(chunk, width, 0) {
            lines.push(normal(center(&l, width)));
        }
    }
    for extra in &lay.footer_extra {
        for l in wrap(extra, width, 0) {
            lines.push(normal(center(&l, width)));
        }
    }
    // two blank lines of paper feed, replaced by the "feed lines" setting (`finalize_lines`)
    lines.push(normal(""));
    lines.push(normal(""));
    lines
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
}

/// Prints `15` for 15.0 and `16.5` for 16.5 (the GCT rate in the label).
fn rate_text(pct: f64) -> String {
    format!("{pct}")
}

// ───────────────────────────── sale, void, refund ─────────────────────────────

/// A completed sale.
pub fn format_sale_lines(r: &Receipt, biz: &Biz, currency: &str, width: usize, lay: &Layout) -> Vec<Line> {
    let w = width;
    let mut lines = header(biz, w, lay);
    lines.push(normal(right("Receipt:", &r.receipt_number, w)));
    lines.push(normal(right("Date:", &ts(&r.created_at), w)));
    lines.push(normal(right("Method:", &capitalize(&r.payment_method), w)));
    if let Some(cashier) = r.cashier_name.as_deref().filter(|c| !c.is_empty()) {
        if lay.show_cashier {
            lines.extend(right_rows("Cashier:", cashier, w, LineKind::Normal));
        }
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.extend(items_section(&r.items, currency, w));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(normal(right("Subtotal:", &cur(r.subtotal, currency), w)));
    let gct_label = match r.gct_rate {
        Some(rate) => format!("GCT ({}%):", rate_text((rate * 10_000.0).round() / 100.0)),
        None => "GCT:".to_string(),
    };
    lines.push(normal(right(&gct_label, &cur(r.gct_amount, currency), w)));
    if r.discount_amount > 0.0 {
        lines.push(normal(right("Discount:", &format!("-{}", cur(r.discount_amount, currency)), w)));
    }
    lines.push(line(right("TOTAL:", &cur(r.total, currency), w), LineKind::Total));
    lines.push(line(div(w, '-'), LineKind::Div));
    match r.payment_method.as_str() {
        "cash" => {
            lines.push(normal(right("Cash Tendered:", &cur(r.cash_tendered, currency), w)));
            if r.change_given > 0.0 {
                lines.push(normal(right("Change:", &cur(r.change_given, currency), w)));
            }
        }
        "card" => lines.push(normal(right("Card:", &cur(r.total, currency), w))),
        "split" => {
            if r.cash_tendered != 0.0 {
                lines.push(normal(right("Cash:", &cur(r.cash_tendered, currency), w)));
            }
            if r.card_amount != 0.0 {
                lines.push(normal(right("Card:", &cur(r.card_amount, currency), w)));
            }
            if r.change_given > 0.0 {
                lines.push(normal(right("Change:", &cur(r.change_given, currency), w)));
            }
        }
        _ => {}
    }
    lines.extend(footer(biz, w, lay));
    lines
}

/// A void notice. `now` is the print time as `16/10/2026 15:10`.
pub fn format_void_lines(r: &Receipt, biz: &Biz, voided_by: &str, reason: &str, currency: &str, width: usize, lay: &Layout, now: &str) -> Vec<Line> {
    let w = width;
    let mut lines = header(biz, w, lay);
    lines.push(line(center("*** VOID ***", w), LineKind::Title));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(normal(right("Original Receipt:", &r.receipt_number, w)));
    lines.push(normal(right("Sale Date:", &ts(&r.created_at), w)));
    lines.push(normal(right("Voided:", now, w)));
    if !voided_by.is_empty() {
        lines.extend(right_rows("Voided By:", voided_by, w, LineKind::Normal));
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    if !reason.is_empty() {
        lines.push(normal("Reason:"));
        for l in wrap(reason, w, 2) {
            lines.push(normal(l));
        }
        lines.push(normal(""));
    }
    lines.push(normal(right("Item", "Total", w)));
    lines.push(line(div(w, '-'), LineKind::Div));
    for item in &r.items {
        for l in wrap(&item.product_name, w, 0) {
            lines.push(normal(l));
        }
        let total = cur(item.line_total, currency);
        let sold = match &item.unit {
            Some(u) => format!("  {} {u}", fmt_qty(item.quantity)),
            None => format!("  x{}", fmt_qty(item.quantity)),
        };
        lines.push(normal(right(&sold, &total, w)));
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(normal(right("Original Total:", &cur(r.total, currency), w)));
    lines.push(line(right("Amount Voided:", &cur(r.total, currency), w), LineKind::Total));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(line(center("THIS SALE HAS BEEN VOIDED", w), LineKind::Title));
    lines.extend(footer(biz, w, lay));
    lines
}

/// A refund receipt. `refund_type` is "full" or "partial".
#[allow(clippy::too_many_arguments)]
/// One line of what a refund gave back.
#[derive(Debug, Clone, PartialEq)]
pub struct RefundedItem {
    pub product_name: String,
    pub quantity: f64,
    pub unit: Option<String>,
    pub amount: f64,
}

#[allow(clippy::too_many_arguments)]
pub fn format_refund_lines(
    r: &Receipt,
    biz: &Biz,
    refund_amount: f64,
    refund_type: &str,
    refunded_by: &str,
    reason: &str,
    currency: &str,
    width: usize,
    lay: &Layout,
    now: &str,
    items: &[RefundedItem],
) -> Vec<Line> {
    let w = width;
    let mut lines = header(biz, w, lay);
    let label = if refund_type == "full" { "*** FULL REFUND ***" } else { "*** PARTIAL REFUND ***" };
    lines.push(line(center(label, w), LineKind::Title));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(normal(right("Original Receipt:", &r.receipt_number, w)));
    lines.push(normal(right("Sale Date:", &ts(&r.created_at), w)));
    lines.push(normal(right("Refunded:", now, w)));
    if !refunded_by.is_empty() {
        lines.extend(right_rows("Refunded By:", refunded_by, w, LineKind::Normal));
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    if !reason.is_empty() {
        lines.push(normal("Reason:"));
        for l in wrap(reason, w, 2) {
            lines.push(normal(l));
        }
        lines.push(normal(""));
    }
    // what came back: the amounts add up to the refund amount below
    if !items.is_empty() {
        lines.push(normal("Refunded Items:"));
        for it in items {
            lines.extend(wrap(&it.product_name, w, 0).into_iter().map(normal));
            let unit = it.unit.as_deref().filter(|u| !u.is_empty()).map(|u| format!(" {u}")).unwrap_or_default();
            let qty = format!("  Qty {}{unit}", fmt_qty(it.quantity));
            let amount = cur(it.amount, currency);
            let gap = w.saturating_sub(qty.chars().count() + amount.chars().count()).max(1);
            lines.push(normal(format!("{qty}{}{amount}", " ".repeat(gap))));
        }
        lines.push(line(div(w, '-'), LineKind::Div));
    }
    lines.push(normal(right("Original Total:", &cur(r.total, currency), w)));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(line(right("REFUND AMOUNT:", &cur(refund_amount, currency), w), LineKind::Total));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(normal(center("Please retain this receipt", w)));
    lines.extend(footer(biz, w, lay));
    lines
}

// ───────────────────────────── session reports ─────────────────────────────

/// One product's quantity and money across the session.
struct ProductTotal {
    name: String,
    unit: Option<String>,
    qty: f64,
    total: f64,
}

/// Quantity and money per product across every completed receipt, in first-seen order.
fn compute_product_totals(receipts: &[Receipt]) -> Vec<ProductTotal> {
    let mut totals: Vec<ProductTotal> = Vec::new();
    for r in receipts.iter().filter(|r| r.status != "voided") {
        for item in &r.items {
            match totals.iter_mut().find(|t| t.name == item.product_name) {
                Some(t) => {
                    t.qty = crate::quantity::clean_qty(t.qty + item.quantity);
                    t.total += item.line_total;
                }
                None => totals.push(ProductTotal {
                    name: item.product_name.clone(),
                    unit: item.unit.clone(),
                    qty: crate::quantity::clean_qty(0.0 + item.quantity),
                    total: item.line_total,
                }),
            }
        }
    }
    totals
}

/// PRODUCT SUMMARY: best sellers (by money) first. Empty when there is nothing to show.
fn product_summary_section(totals: &[ProductTotal], currency: &str, w: usize) -> Vec<Line> {
    if totals.is_empty() {
        return Vec::new();
    }
    let mut lines = heading("PRODUCT SUMMARY");
    let mut sorted: Vec<&ProductTotal> = totals.iter().collect();
    // a stable sort, highest total first (Python's sorted(..., reverse=True) keeps equal items in order)
    sorted.sort_by(|a, b| b.total.partial_cmp(&a.total).unwrap_or(std::cmp::Ordering::Equal));
    for t in sorted {
        for row in item_rows(&t.name, t.qty, t.unit.as_deref(), &cur(t.total, currency), w) {
            lines.push(normal(row));
        }
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    lines
}

fn signed(v: f64, currency: &str) -> String {
    if v < 0.0 { format!("-{}", cur(v.abs(), currency)) } else { cur(v, currency) }
}

fn heading(text: &str) -> Vec<Line> {
    vec![line(text, LineKind::Title)]
}

fn money_line(label: &str, amount: f64, currency: &str, w: usize, kind: LineKind) -> Line {
    line(right(label, &signed(amount, currency), w), kind)
}

/// Float + cash sales - cash refunds - money removed = expected; then what was counted.
fn cash_drawer_section(c: &CashSummary, currency: &str, w: usize) -> Vec<Line> {
    let money = |label: &str, amount: f64| money_line(label, amount, currency, w, LineKind::Normal);
    let mut lines = heading("CASH DRAWER");
    lines.push(money("Opening float:", c.float));
    lines.push(money("Cash sales:", c.cash_sales));
    if c.cash_refunds != 0.0 {
        lines.push(money("Cash refunds:", -c.cash_refunds));
    }
    if c.paid_outs != 0.0 {
        lines.push(money("Paid out:", -c.paid_outs));
    }
    if c.safe_drops != 0.0 {
        lines.push(money("Safe drops:", -c.safe_drops));
    }
    let expected = if !c.is_open { "Expected cash:" } else { "Expected so far:" };
    lines.push(money_line(expected, c.expected, currency, w, LineKind::Total));
    if let Some(count) = c.cashier_count {
        lines.push(money("Cashier's count:", count));
    }
    match c.counted {
        None => {
            if c.count_on {
                lines.push(normal(right("Counted cash:", if c.pending { "PENDING" } else { "-" }, w)));
            }
        }
        Some(counted) => {
            let v = c.variance;
            lines.push(money("Counted cash:", counted));
            let verdict = if v == 0.0 {
                "BALANCED:"
            } else if v > 0.0 {
                "OVER:"
            } else {
                "SHORT:"
            };
            lines.push(money_line(verdict, v, currency, w, LineKind::Total));
            if let Some(by) = c.counted_by.as_deref().filter(|b| !b.is_empty()) {
                lines.extend(right_rows("Counted by:", by, w, LineKind::Normal));
            }
        }
    }
    lines.push(line(div(w, '-'), LineKind::Div));
    lines
}

/// Money taken by how it was paid, less the refunds this shift paid = the sales total.
fn payments_section(m: &SessionMoney, currency: &str, w: usize) -> Vec<Line> {
    let money = |label: &str, amount: f64| money_line(label, amount, currency, w, LineKind::Normal);
    let mut lines = heading("PAYMENTS");
    lines.push(money("Cash:", m.cash));
    lines.push(money("Card:", m.card));
    if m.refunds != 0.0 {
        lines.push(money("Refunds paid:", -m.refunds));
    }
    lines.push(money_line("Total:", m.cash + m.card - m.refunds, currency, w, LineKind::Total));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines
}

/// To cents, the way Python's `round(x, 2)` does it.
fn to_2dp(v: f64) -> f64 {
    format!("{v:.2}").parse().unwrap_or(v)
}

/// Gross (before GCT) - discounts - returns = net; net + GCT = TOTAL. Worked backwards from the
/// total so the printed lines always add up.
fn sales_section(t: &SessionTotals, m: Option<&SessionMoney>, currency: &str, w: usize) -> Vec<Line> {
    let discounts = to_2dp(t.total_discount);
    let refunds = m.map_or(0.0, |m| m.refunds);
    let gct = to_2dp(m.map_or(t.total_gct, |m| m.gct_net));
    let total = to_2dp(t.total_sales - refunds);
    let net = to_2dp(total - gct);
    let returns = to_2dp(refunds - (t.total_gct - gct)); // refunds without their GCT
    let gross = to_2dp(net + discounts + returns);
    let money = |label: &str, amount: f64| money_line(label, amount, currency, w, LineKind::Normal);

    let mut lines = heading("SALES");
    lines.extend(right_rows("Gross sales (before GCT):", &cur(gross, currency), w, LineKind::Normal));
    if discounts != 0.0 {
        lines.push(money("Discounts:", -discounts));
    }
    if returns != 0.0 {
        lines.extend(right_rows("Returns (before GCT):", &signed(-returns, currency), w, LineKind::Normal));
    }
    lines.push(money("Net sales:", net));
    let label = match m.and_then(|m| m.gct_rate).filter(|r| *r != 0.0) {
        Some(rate) => format!("GCT ({}%):", rate_text((rate * 10_000.0).round() / 100.0)),
        None => "GCT:".to_string(),
    };
    lines.push(money(&label, gct));
    lines.push(money_line("TOTAL:", total, currency, w, LineKind::Total));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines
}

/// One "Shift:" line when it opened and closed on the same day, else Opened / Closed.
fn shift_rows(s: &SessionInfo, w: usize) -> Vec<Line> {
    let closed = s.closed_at.as_deref().filter(|c| !c.is_empty());
    let twelve = |hhmm: &str| {
        let (hour, minute) = (two(&hhmm[0..2]).unwrap_or(0), &hhmm[3..5]);
        let shown = if hour % 12 == 0 { 12 } else { hour % 12 };
        format!("{shown:02}:{minute} {}", if hour < 12 { "AM" } else { "PM" })
    };
    // parsed times read "16/10/2026 16:45"
    if let Some((a, z)) = parse_ts(&s.opened_at).zip(closed.and_then(parse_ts)) {
        if a[..10] == z[..10] {
            let text = format!("{} {}-{}", &a[..5], twelve(&a[11..]), twelve(&z[11..]));
            return right_rows("Shift:", &text, w, LineKind::Normal);
        }
    }
    let mut rows = right_rows("Opened:", &ts(&s.opened_at), w, LineKind::Normal);
    if let Some(closed) = closed {
        rows.extend(right_rows("Closed:", &ts(closed), w, LineKind::Normal));
    }
    rows
}

/// The session number people see and print: `C02-0007` (the cashier's id and how many sessions that
/// cashier has had). Sessions from before the per-cashier count use the old program-wide number.
pub fn session_label(s: &SessionInfo) -> String {
    let seq = s.cashier_seq.filter(|n| *n != 0).or(Some(s.id).filter(|n| *n != 0)).unwrap_or(0);
    match s.user_id {
        Some(uid) => format!("C{uid:02}-{seq:04}"),
        None => format!("{seq:04}"),
    }
}

/// Everything a session report is made from.
pub struct SessionReport<'a> {
    pub session: &'a SessionInfo,
    pub totals: &'a SessionTotals,
    pub cashier_name: &'a str,
    pub biz: &'a Biz,
    pub opened_by: &'a str,
    pub closed_by: &'a str,
    pub currency: &'a str,
    pub report_type: ReportType,
    pub group_totals: &'a [GroupTotal],
    pub voided_receipts: &'a [VoidedReceipt],
    pub all_receipts: &'a [Receipt],
    pub width: usize,
    pub cash: Option<&'a CashSummary>,
    pub layout: &'a Layout,
    pub money: Option<&'a SessionMoney>,
    pub refunds: &'a [RefundPaid],
    pub paid_outs: &'a [CashRemoved],
    /// The print time as `16/10/2026 16:45`.
    pub now: &'a str,
}

pub fn format_session_lines(rep: &SessionReport<'_>) -> Vec<Line> {
    let (w, currency, t) = (rep.width, rep.currency, rep.totals);
    let mut lines = header(rep.biz, w, rep.layout);
    let blind = rep.cash.is_some_and(|c| c.blind); // the cashier has not counted yet
    let (full, products_only) = (rep.report_type == ReportType::Full, rep.report_type == ReportType::Products);
    let title = match rep.report_type {
        ReportType::Full => "FULL Z-REPORT",
        ReportType::Products => "PRODUCT SUMMARY REPORT",
        ReportType::X => "X-REPORT (SESSION STILL OPEN)",
        ReportType::Summary => "SHIFT SUMMARY",
    };
    lines.push(line(center(title, w), LineKind::Title));
    lines.push(line(div(w, '-'), LineKind::Div));
    lines.push(normal(right("Session #:", &session_label(rep.session), w)));
    lines.extend(right_rows("Cashier:", rep.cashier_name, w, LineKind::Normal));
    if !rep.opened_by.is_empty() {
        lines.extend(right_rows("Opened by:", rep.opened_by, w, LineKind::Normal));
    }
    if !rep.closed_by.is_empty() {
        lines.extend(right_rows("Closed by:", rep.closed_by, w, LineKind::Normal));
    }
    lines.extend(shift_rows(rep.session, w));
    if let Some(first) = rep.money.and_then(|m| m.first_receipt.as_deref()).filter(|f| !f.is_empty()) {
        let last = rep.money.and_then(|m| m.last_receipt.as_deref()).unwrap_or(first);
        let range = if first == last { first.to_string() } else { format!("{first} to {last}") };
        lines.extend(right_rows("Receipts:", &range, w, LineKind::Normal));
    }
    lines.push(line(div(w, '-'), LineKind::Div));

    if !products_only {
        if let Some(m) = rep.money.filter(|_| !blind) {
            lines.extend(payments_section(m, currency, w));
        }
        if let Some(cash) = rep.cash {
            if blind {
                lines.extend(heading("CASH DRAWER"));
                lines.extend(wrap("Cash figures are shown after the cashier counts.", w, 0).into_iter().map(normal));
                lines.push(line(div(w, '-'), LineKind::Div));
            } else {
                lines.extend(cash_drawer_section(cash, currency, w));
            }
        }
        lines.push(normal(right("Transactions:", &t.transaction_count.to_string(), w)));
        lines.push(normal(right("Voids:", &t.voided_count.to_string(), w)));
        if let Some(m) = rep.money.filter(|m| m.exchanges != 0) {
            lines.push(normal(right("Exchanges:", &m.exchanges.to_string(), w)));
        }
        let opens = rep.money.map(|m| m.no_sale_opens).filter(|n| *n != 0).or_else(|| rep.cash.map(|c| c.no_sale_opens)).unwrap_or(0);
        if opens != 0 {
            lines.push(normal(right("No-sale opens:", &opens.to_string(), w)));
        }
        lines.push(line(div(w, '-'), LineKind::Div));
    }

    // detail: refunds and money removed, then voids
    let narrow = 10.max(w.saturating_sub(4));
    if full && rep.money.is_some() && !rep.refunds.is_empty() {
        lines.extend(heading("REFUNDS PAID"));
        for r in rep.refunds {
            lines.extend(right_rows(&format!("  {}", r.receipt_number), &cur(r.amount, currency), w, LineKind::Normal));
            let reason = r.reason.as_deref().filter(|x| !x.is_empty()).map(|x| format!("Reason: {}", slice(x, 0, 30)));
            let by = r.by_name.as_deref().filter(|x| !x.is_empty()).map(|x| format!("By: {x}"));
            for detail in reason.into_iter().chain(by) {
                for part in wrap(&detail, narrow, 0) {
                    lines.push(normal(format!("    {}", lstrip(&part))));
                }
            }
        }
        lines.push(line(div(w, '-'), LineKind::Div));
    }
    // without a float there is no drawer block to show the totals, so every report lists them
    if !rep.paid_outs.is_empty() && !products_only && (full || rep.cash.is_none()) {
        lines.extend(heading("CASH REMOVED"));
        for p in rep.paid_outs {
            let what = if p.safe_drop { "  Safe drop" } else { "  Paid out" };
            lines.extend(right_rows(what, &cur(p.amount, currency), w, LineKind::Normal));
            let who = p.recorded_by_name.as_deref().filter(|x| !x.is_empty()).map(|x| format!(" ({x})")).unwrap_or_default();
            for part in wrap(&format!("{}{who}", p.reason), narrow, 0) {
                lines.push(normal(format!("    {}", lstrip(&part))));
            }
        }
        lines.push(line(div(w, '-'), LineKind::Div));
    }
    if full && !rep.voided_receipts.is_empty() {
        lines.extend(heading("VOIDED TRANSACTIONS"));
        for v in rep.voided_receipts {
            let label = format!("  {}  {}", v.receipt_number, ts(&v.created_at));
            let amount = cur(v.total, currency);
            if len(&label) + len(&amount) < w {
                lines.push(normal(right(&label, &amount, w)));
            } else {
                // narrow paper (e.g. 57 mm): the date goes on its own line
                lines.push(normal(right(&format!("  {}", v.receipt_number), &amount, w)));
                lines.push(normal(format!("    {}", ts(&v.created_at))));
            }
            if let Some(at) = v.voided_at.as_deref().filter(|x| !x.is_empty()) {
                let who = v.voided_by_name.as_deref().filter(|x| !x.is_empty()).map(|x| format!(" by {x}")).unwrap_or_default();
                for part in wrap(&format!("Voided {}{who}", ts(at)), 10.max(w.saturating_sub(4)), 0) {
                    lines.push(normal(format!("    {}", lstrip(&part))));
                }
            }
            if let Some(reason) = v.reason.as_deref().filter(|r| !r.is_empty()) {
                // wrapped, so a long reason can't run off the paper
                for part in wrap(&format!("Reason: {}", slice(reason, 0, 30)), 10.max(w.saturating_sub(4)), 0) {
                    lines.push(normal(format!("    {}", lstrip(&part))));
                }
            }
        }
        let voided_total: f64 = rep.voided_receipts.iter().map(|v| v.total).sum();
        lines.push(normal(right("Total voided:", &cur(voided_total, currency), w)));
        lines.push(line(div(w, '-'), LineKind::Div));
    }

    // detail: what was sold
    if full && !rep.all_receipts.is_empty() {
        lines.extend(heading("LINE ITEMS"));
        for r in rep.all_receipts.iter().filter(|r| r.status != "voided") {
            lines.push(normal(slice(&format!("  {}  {}", r.receipt_number, ts(&r.created_at)), 0, w)));
            for item in &r.items {
                let total = cur(item.line_total, currency);
                for row in item_rows(&item.product_name, item.quantity, item.unit.as_deref(), &total, w) {
                    lines.push(normal(row));
                }
            }
            lines.push(normal(right("  Receipt Total:", &cur(r.total, currency), w)));
            lines.push(normal(""));
        }
        lines.push(line(div(w, '-'), LineKind::Div));
    }
    if full && !rep.group_totals.is_empty() {
        lines.extend(heading("SALES BY GROUP"));
        for g in rep.group_totals {
            let label = format!("{} ({} items)", g.group_name, fmt_qty(g.item_count));
            lines.extend(right_rows(&label, &cur(g.total_sales, currency), w, LineKind::Normal));
        }
        lines.push(line(div(w, '-'), LineKind::Div));
    }
    if (full || products_only) && !rep.all_receipts.is_empty() {
        lines.extend(product_summary_section(&compute_product_totals(rep.all_receipts), currency, w));
    }

    lines.extend(sales_section(t, rep.money, currency, w));

    if rep.money.is_some() && !products_only {
        for role in ["Cashier", "Supervisor"] {
            lines.push(normal(""));
            lines.push(normal(format!("{role}: {}", "_".repeat(w)).chars().take(w).collect::<String>()));
        }
        lines.push(normal(""));
    }

    lines.push(normal(center(&format!("Printed: {}", rep.now), w)));
    lines.extend(footer(rep.biz, w, rep.layout));
    lines
}

/// The plain-text form (printers without ESC/POS): the lines joined with newlines.
pub fn lines_to_text(lines: &[Line]) -> String {
    lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt() -> Receipt {
        Receipt {
            receipt_number: "T01-0001".into(),
            created_at: "2026-10-16 10:30:00".into(),
            payment_method: "card".into(),
            items: vec![SaleItem { product_name: "TEA".into(), quantity: 1.0, unit_price: 100.0, gct_amount: 15.0, line_total: 100.0, discount_amount: 0.0, unit: None }],
            subtotal: 100.0,
            gct_amount: 15.0,
            total: 115.0,
            status: "completed".into(),
            ..Receipt::default()
        }
    }

    #[test]
    fn the_gct_label_shows_the_rate_on_the_receipt_and_none_when_it_was_not_recorded() {
        let biz = Biz { name: "SHOP".into(), ..Biz::default() };
        let label = |rate: Option<f64>| {
            format_sale_lines(&Receipt { gct_rate: rate, ..receipt() }, &biz, "$", 38, &Layout::default())
                .into_iter()
                .map(|l| l.text)
                .find(|t| t.starts_with("GCT ("))
                .unwrap()
        };
        assert!(format_sale_lines(&receipt(), &biz, "$", 38, &Layout::default()).iter().any(|l| l.text.starts_with("GCT:")));
        for (rate, text) in [(0.15, "GCT (15%):"), (0.165, "GCT (16.5%):"), (0.0, "GCT (0%):")] {
            let l = label(Some(rate));
            assert!(l.starts_with(text) && l.ends_with("$15.00"), "{l:?}");
            assert_eq!(l.chars().count(), 38, "the line fills the paper: {l:?}");
        }
    }

    #[test]
    fn dates_that_are_not_dates_print_their_first_16_characters_like_python() {
        assert_eq!(ts("2026-10-16 10:30:00"), "16/10/2026 10:30");
        assert_eq!(ts("2026-10-16T10:30:00.123456"), "16/10/2026 10:30");
        assert_eq!(ts("2026-10-16"), "16/10/2026 00:00");
        assert_eq!(ts("2026-02-29 10:00:00"), "2026-02-29 10:00", "there is no 29 Feb in 2026, so the text is cut to 16 characters");
        assert_eq!(ts("not a date at all, really"), "not a date at al");
        assert_eq!(ts(""), "");
    }

    #[test]
    fn money_has_thousands_separators_and_a_leading_minus() {
        assert_eq!(cur(1258.0, "$"), "$1,258.00");
        assert_eq!(cur(1234567.5, "J$"), "J$1,234,567.50");
        assert_eq!(cur(-4.5, "$"), "-$4.50");
        assert_eq!(cur(0.0, "$"), "$0.00");
        assert_eq!(cur(999.999, "$"), "$1,000.00");
    }

    fn sold(name: &str, qty: f64, unit: Option<&str>, price: f64, gct: f64, total: f64) -> SaleItem {
        SaleItem { product_name: name.into(), quantity: qty, unit: unit.map(Into::into), unit_price: price, gct_amount: gct, line_total: total, ..Default::default() }
    }

    fn rows(items: &[SaleItem], width: usize) -> Vec<String> {
        items_section(items, "$", width).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn weights_and_cases_stay_in_the_table() {
        let items = [sold("FLOUR POUND [SINGLE]", 42.531, Some("lb"), 80.0, 0.0, 3164.23), sold("1 C/S COOL FRUIT 24X200ML [CASE x24]", 3.0, None, 1050.62, 520.05, 3671.91)];
        for width in [38, 40, 42, 48] {
            let r = rows(&items, width);
            assert_eq!(r[0].split_whitespace().collect::<Vec<_>>(), ["Qty", "Price", "GCT", "Total"], "{width}");
            let values: Vec<&String> = r.iter().filter(|l| l.contains('$')).collect();
            assert_eq!(values[0].split_whitespace().collect::<Vec<_>>(), ["42.531lb", "$80.00", "$0.00", "$3,164.23"]);
            assert!(values.iter().all(|l| len(l) == width), "columns end at the paper edge: {values:?}");
        }
    }

    /// The hash is of Python's `_items_section` output for the same receipts and widths.
    #[test]
    fn the_item_block_is_pythons() {
        use sha2::{Digest, Sha256};
        let sets = [
            vec![sold("FLOUR POUND [SINGLE]", 42.531, Some("lb"), 80.0, 0.0, 3164.23), sold("1 C/S COOL FRUIT 24X200ML [CASE x24]", 3.0, None, 1050.62, 520.05, 3671.91)],
            vec![sold("THING", 3.0, None, 100.0, 49.5, 337.5)],
            vec![sold("THING", 1234.567, Some("lb"), 123456.78, 99999.99, 9999999.99)],
            vec![sold("THING", 4.765, Some("lb"), 80.0, 0.0, 381.2)],
        ];
        let out: Vec<String> = sets.iter().flat_map(|items| [24, 32, 38, 40, 42, 48].into_iter().flat_map(|w| rows(items, w))).collect();
        let hash: String = Sha256::digest(out.join("\n").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hash, "2ed9b15519d569d373b9d8936cfd3642e63dcd6c987e49638e87f1e341dccf64");
    }
}
