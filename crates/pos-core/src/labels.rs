//! Shelf labels (price tags): what goes on a label and where, a port of `_draw_label` and `_render`
//! in Python's `ui/supervisor/price_tag_tab.py`. The layout is a list of drawing steps in
//! millimetres from the top left of the sheet, so the preview, the PDF and the printer draw the
//! same page.
//!
//! One deliberate difference: Python applies its 8 mm margin twice (16 mm from the left, the right
//! column 2 mm from the edge of A4), so here the same labels are centred on the sheet.

use crate::{format_money, quantity::fmt_qty};

pub const LABEL_W: f32 = 62.0;
pub const LABEL_H: f32 = 35.0;
pub const GAP: f32 = 3.0;
pub const MARGIN: f32 = 8.0;
const PAD: f32 = 2.0;
const PEN: f32 = 0.35;
const CORNER: f32 = 1.5;
const PT_MM: f32 = 25.4 / 72.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Paper {
    #[default]
    Letter,
    A4,
    Legal,
}

impl Paper {
    pub const ALL: [Paper; 3] = [Paper::Letter, Paper::A4, Paper::Legal];

    /// (width, height) in mm, portrait.
    pub fn size(self) -> (f32, f32) {
        match self {
            Paper::Letter => (215.9, 279.4),
            Paper::A4 => (210.0, 297.0),
            Paper::Legal => (215.9, 355.6),
        }
    }

    /// Labels per row that fit inside the margins (3 on all three sheets).
    pub fn max_columns(self) -> usize {
        ((self.size().0 - 2.0 * MARGIN + GAP) / (LABEL_W + GAP)) as usize
    }

    pub fn rows(self) -> usize {
        ((self.size().1 - 2.0 * MARGIN + GAP) / (LABEL_H + GAP)) as usize
    }
}

/// A "BUY n GET 1 FOR x" line.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier {
    pub min_qty: f64,
    pub price_cents: i64,
    pub percent: f64,
}

/// The label's tiers from a product's discounts, given as (minimum quantity, percent off) in the
/// order level 1, level 2, inline 1, inline 2: the lowest quantity first, one per quantity.
pub fn discount_tiers(price_cents: i64, discounts: &[(f64, f64)]) -> Vec<Tier> {
    let mut tiers: Vec<Tier> = discounts
        .iter()
        .filter(|(q, p)| *q > 0.0 && *p != 0.0)
        .map(|&(min_qty, percent)| Tier { min_qty, percent, price_cents: (price_cents as f64 * (1.0 - percent / 100.0)).round() as i64 })
        .collect();
    tiers.sort_by(|a, b| a.min_qty.total_cmp(&b.min_qty));
    tiers.dedup_by(|b, a| a.min_qty == b.min_qty);
    tiers
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LabelProduct {
    pub name: String,
    pub barcode: String,
    pub price_cents: i64,
    /// "lb" or "kg" for a weighed item.
    pub unit: Option<String>,
    pub gct: bool,
    pub tiers: Vec<Tier>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelOptions {
    pub show_name: bool,
    pub show_price: bool,
    pub show_barcode: bool,
    pub second_tier: bool,
    pub rounded: bool,
}

impl Default for LabelOptions {
    fn default() -> Self {
        Self { show_name: true, show_price: true, show_barcode: false, second_tier: false, rounded: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Font {
    /// Arial Bold's metrics.
    Bold,
    /// Courier New's, for the barcode digits.
    Mono,
}

/// Text sizes come from whoever holds the font files. All in mm.
pub trait Measure {
    fn width(&self, text: &str, font: Font, pt: f32) -> f32;
    /// (above, below) the baseline.
    fn height(&self, font: Font, pt: f32) -> (f32, f32);
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// White box with a black outline.
    Box { x: f32, y: f32, w: f32, h: f32, radius: f32, pen: f32 },
    /// `y` is the baseline. Nothing outside `clip` (x, y, w, h) shows.
    Text { x: f32, y: f32, pt: f32, font: Font, text: String, clip: (f32, f32, f32, f32) },
}

/// Breaks at spaces only, as Qt does: a word wider than the label is cut off, not split.
fn wrap(text: &str, max: f32, width: impl Fn(&str) -> f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if width(&format!("{line} {word}")) <= max => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// One label with its top left corner at (x, y).
pub fn draw_label(x: f32, y: f32, p: &LabelProduct, o: LabelOptions, symbol: &str, m: &impl Measure) -> Vec<Op> {
    let (w, h) = (LABEL_W, LABEL_H);
    let name_pt = (h * 0.38).max(14.0);
    let (price_pt, barcode_pt) = (14.0_f32, (h * 0.18).max(8.0));
    let (gct_pt, disc_pt) = ((h * 0.28).max(11.0), (h * 0.28).max(12.0));
    let label = (x, y, w, h);
    let mut ops = vec![Op::Box { x: x + PEN, y: y + PEN, w: w - 2.0 * PEN, h: h - 2.0 * PEN, radius: if o.rounded { CORNER } else { 0.0 }, pen: PEN }];

    let shown = &p.tiers[..p.tiers.len().min(if o.second_tier { 2 } else { 1 })];
    let disc_each = h * 0.12;
    let disc_h = if o.show_price { disc_each * shown.len() as f32 } else { 0.0 };
    let barcode_h = if o.show_barcode { barcode_pt * PT_MM * 1.6 } else { 0.0 };
    let avail = w - 2.0 * PAD;

    let (up, down) = m.height(Font::Bold, name_pt);
    let lines = if o.show_name && !p.name.is_empty() { wrap(&p.name, avail, |s| m.width(s, Font::Bold, name_pt)) } else { Vec::new() };
    let needed = if lines.is_empty() { 0.0 } else { lines.len() as f32 * (up + down) + PAD * 0.5 };
    let remaining = h - disc_h - barcode_h - 2.0 * PAD;
    let name_h = if o.show_name { needed.min(remaining * 0.55) } else { 0.0 };
    let price_h = if o.show_price { remaining - name_h } else { 0.0 };
    let mut top = y + PAD;

    if !lines.is_empty() {
        for (i, text) in lines.into_iter().enumerate() {
            let base = top + i as f32 * (up + down) + up;
            // a line is kept if its letters stand (all but) inside the box, even when the
            // descenders are clipped (it is often the pack size); no slivers of a further line
            if base <= top + name_h + 0.5 {
                ops.push(Op::Text { x: x + PAD, y: base, pt: name_pt, font: Font::Bold, text, clip: (x + PAD, top, avail, name_h) });
            }
        }
        top += name_h;
    }

    // the baseline that centres a line of text in a band
    let middle = |from: f32, height: f32, pt: f32, font: Font| {
        let (up, down) = m.height(font, pt);
        from + (height - up - down) / 2.0 + up
    };

    if o.show_price {
        let unit = p.unit.as_deref().filter(|u| !u.is_empty()).map(|u| format!("/{u}")).unwrap_or_default();
        let price = format!("{}{unit}", format_money(p.price_cents, symbol));
        let width = m.width(&price, Font::Bold, price_pt);
        ops.push(Op::Text { x: x + PAD, y: middle(top, price_h, price_pt, Font::Bold), pt: price_pt, font: Font::Bold, text: price, clip: label });
        if p.gct {
            let base = middle(top + price_h * 0.20, price_h * 0.65, gct_pt, Font::Bold);
            ops.push(Op::Text { x: x + PAD + width + PAD * 0.4, y: base, pt: gct_pt, font: Font::Bold, text: "+GCT".into(), clip: label });
        }
        top += price_h;
        for t in shown {
            let text = format!("BUY {} GET 1 FOR {}", fmt_qty(t.min_qty), format_money(t.price_cents, symbol));
            ops.push(Op::Text { x: x + PAD, y: middle(top, disc_each, disc_pt, Font::Bold), pt: disc_pt, font: Font::Bold, text, clip: label });
            top += disc_each;
        }
    }

    if o.show_barcode && !p.barcode.is_empty() {
        let width = m.width(&p.barcode, Font::Mono, barcode_pt);
        let base = middle(y + h - barcode_h - PAD * 0.5, barcode_h, barcode_pt, Font::Mono);
        ops.push(Op::Text { x: x + (w - width) / 2.0, y: base, pt: barcode_pt, font: Font::Mono, text: p.barcode.clone(), clip: label });
    }
    ops
}

/// The sheets for a job of (product, copies). `columns` is held to what fits on the paper.
pub fn layout(job: &[(LabelProduct, u32)], paper: Paper, columns: usize, o: LabelOptions, symbol: &str, m: &impl Measure) -> Vec<Vec<Op>> {
    let columns = columns.clamp(1, paper.max_columns());
    let per_page = columns * paper.rows();
    let grid = columns as f32 * (LABEL_W + GAP) - GAP;
    let left = (paper.size().0 - grid) / 2.0;
    let labels: Vec<&LabelProduct> = job.iter().flat_map(|(p, n)| std::iter::repeat_n(p, *n as usize)).collect();
    labels
        .chunks(per_page)
        .map(|page| {
            page.iter()
                .enumerate()
                .flat_map(|(i, p)| {
                    let x = left + (i % columns) as f32 * (LABEL_W + GAP);
                    let y = MARGIN + (i / columns) as f32 * (LABEL_H + GAP);
                    draw_label(x, y, p, o, symbol, m)
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character 2 mm wide, every line 4 mm up and 1 mm down.
    struct Fixed;
    impl Measure for Fixed {
        fn width(&self, text: &str, _: Font, _: f32) -> f32 {
            text.chars().count() as f32 * 2.0
        }
        fn height(&self, _: Font, _: f32) -> (f32, f32) {
            (4.0, 1.0)
        }
    }

    fn product(name: &str) -> LabelProduct {
        LabelProduct { name: name.into(), barcode: "123".into(), price_cents: 10_000, unit: None, gct: true, tiers: discount_tiers(10_000, &[(12.0, 10.0), (3.0, 5.0)]) }
    }

    fn texts(ops: &[Op]) -> Vec<&str> {
        ops.iter().filter_map(|o| if let Op::Text { text, .. } = o { Some(text.as_str()) } else { None }).collect()
    }

    #[test]
    fn tiers_are_lowest_first_and_one_per_quantity() {
        let t = discount_tiers(10_000, &[(12.0, 10.0), (3.0, 5.0), (3.0, 50.0), (0.0, 5.0), (6.0, 0.0)]);
        assert_eq!(t, [Tier { min_qty: 3.0, price_cents: 9_500, percent: 5.0 }, Tier { min_qty: 12.0, price_cents: 9_000, percent: 10.0 }]);
    }

    #[test]
    fn a_label_shows_what_is_asked_for() {
        let all = draw_label(0.0, 0.0, &product("COLA"), LabelOptions { show_barcode: true, second_tier: true, ..Default::default() }, "$", &Fixed);
        assert_eq!(texts(&all), ["COLA", "$100.00", "+GCT", "BUY 3 GET 1 FOR $95.00", "BUY 12 GET 1 FOR $90.00", "123"]);
        let plain = draw_label(0.0, 0.0, &product("COLA"), LabelOptions::default(), "$", &Fixed);
        assert_eq!(texts(&plain), ["COLA", "$100.00", "+GCT", "BUY 3 GET 1 FOR $95.00"]);
        let none = draw_label(0.0, 0.0, &product("COLA"), LabelOptions { show_name: false, show_price: false, ..Default::default() }, "$", &Fixed);
        assert!(texts(&none).is_empty());
    }

    #[test]
    fn a_second_line_that_barely_overruns_is_still_drawn() {
        // two 5 mm lines in a box just under 10 mm high
        let ops = draw_label(0.0, 0.0, &product("GRACE CORNED BEEF 198G AND MUCH MORE TEXT HERE TO WRAP ON AND ON"), LabelOptions { show_barcode: true, second_tier: true, ..Default::default() }, "$", &Fixed);
        let name: Vec<&str> = texts(&ops).into_iter().take_while(|t| !t.starts_with('$')).collect();
        assert_eq!(name.len(), 2, "{name:?}");
    }

    #[test]
    fn sheets_hold_three_across_and_stay_inside_the_margins() {
        assert_eq!(Paper::ALL.map(|p| (p.max_columns(), p.rows())), [(3, 7), (3, 7), (3, 9)]);
        let job = [(product("A"), 22)];
        for paper in Paper::ALL {
            let pages = layout(&job, paper, 6, LabelOptions::default(), "$", &Fixed);
            assert_eq!(pages.len(), 22_usize.div_ceil(3 * paper.rows()), "{paper:?}");
            let (w, h) = paper.size();
            for op in pages.iter().flatten() {
                if let Op::Box { x, y, w: bw, h: bh, .. } = op {
                    assert!(*x >= MARGIN && x + bw <= w - MARGIN && *y >= MARGIN && y + bh <= h - MARGIN, "{paper:?} {op:?}");
                }
            }
        }
    }
}
