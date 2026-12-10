//! ESC/POS: turns a receipt's styled line list into the command bytes a receipt printer understands,
//! and the cash-drawer kick. A port of the Python `utils/escpos_builder.py` that reproduces the
//! exact byte stream python-escpos produced for it (including the repeated style commands), so a
//! printer that worked with the Python app gets the same bytes (`tests/print_golden.rs` compares
//! them). No printer needs to be connected to build the bytes.

/// What a line is, which decides its style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineKind {
    /// The business name banner: centred and bold (size: see the heading setting).
    BizName,
    /// A section banner (`*** VOID ***`): bold.
    Title,
    /// The receipt's headline total: bold (size: see the total setting).
    Total,
    /// A divider rule, printed as-is.
    Div,
    /// Everything else, printed as-is.
    Normal,
}

impl LineKind {
    /// The Python names (`biz_name`, `title`, `total`, `div`, `normal`); anything else is normal.
    pub fn from_name(name: &str) -> Self {
        match name {
            "biz_name" => LineKind::BizName,
            "title" => LineKind::Title,
            "total" => LineKind::Total,
            "div" => LineKind::Div,
            _ => LineKind::Normal,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            LineKind::BizName => "biz_name",
            LineKind::Title => "title",
            LineKind::Total => "total",
            LineKind::Div => "div",
            LineKind::Normal => "normal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub kind: LineKind,
}

impl Line {
    pub fn new(text: impl Into<String>, kind: LineKind) -> Self {
        Self { text: text.into(), kind }
    }

    pub fn normal(text: impl Into<String>) -> Self {
        Self::new(text, LineKind::Normal)
    }
}

/// Code page 437 (the printers' default), characters 0x80 to 0xFF.
const CP437_HIGH: [char; 128] = [
    '\u{00c7}', '\u{00fc}', '\u{00e9}', '\u{00e2}', '\u{00e4}', '\u{00e0}', '\u{00e5}', '\u{00e7}', '\u{00ea}', '\u{00eb}', '\u{00e8}', '\u{00ef}', '\u{00ee}', '\u{00ec}', '\u{00c4}', '\u{00c5}',
    '\u{00c9}', '\u{00e6}', '\u{00c6}', '\u{00f4}', '\u{00f6}', '\u{00f2}', '\u{00fb}', '\u{00f9}', '\u{00ff}', '\u{00d6}', '\u{00dc}', '\u{00a2}', '\u{00a3}', '\u{00a5}', '\u{20a7}', '\u{0192}',
    '\u{00e1}', '\u{00ed}', '\u{00f3}', '\u{00fa}', '\u{00f1}', '\u{00d1}', '\u{00aa}', '\u{00ba}', '\u{00bf}', '\u{2310}', '\u{00ac}', '\u{00bd}', '\u{00bc}', '\u{00a1}', '\u{00ab}', '\u{00bb}',
    '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{2561}', '\u{2562}', '\u{2556}', '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255d}', '\u{255c}', '\u{255b}', '\u{2510}',
    '\u{2514}', '\u{2534}', '\u{252c}', '\u{251c}', '\u{2500}', '\u{253c}', '\u{255e}', '\u{255f}', '\u{255a}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}', '\u{2550}', '\u{256c}', '\u{2567}',
    '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}', '\u{2558}', '\u{2552}', '\u{2553}', '\u{256b}', '\u{256a}', '\u{2518}', '\u{250c}', '\u{2588}', '\u{2584}', '\u{258c}', '\u{2590}', '\u{2580}',
    '\u{03b1}', '\u{00df}', '\u{0393}', '\u{03c0}', '\u{03a3}', '\u{03c3}', '\u{00b5}', '\u{03c4}', '\u{03a6}', '\u{0398}', '\u{03a9}', '\u{03b4}', '\u{221e}', '\u{03c6}', '\u{03b5}', '\u{2229}',
    '\u{2261}', '\u{00b1}', '\u{2265}', '\u{2264}', '\u{2320}', '\u{2321}', '\u{00f7}', '\u{2248}', '\u{00b0}', '\u{2219}', '\u{00b7}', '\u{221a}', '\u{207f}', '\u{00b2}', '\u{25a0}', '\u{00a0}',
];

/// The cp437 byte for a character, if the code page has it.
pub fn cp437_byte(ch: char) -> Option<u8> {
    if (ch as u32) < 128 {
        return Some(ch as u8);
    }
    CP437_HIGH.iter().position(|c| *c == ch).map(|i| 0x80 + i as u8)
}

fn encode_cp437(text: &str, out: &mut Vec<u8>) {
    for ch in text.chars() {
        out.push(cp437_byte(ch).unwrap_or(b'?'));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Size {
    /// No size command at all.
    Keep,
    Normal,
    TallOnly,
    WideOnly,
    Double,
}

/// What `style(...)` sends. python-escpos' `set()` sends a command for every argument given, in this
/// order: text size, bold, font, alignment. Size is sticky in the printer, so it must be put back
/// explicitly (Normal), and Font B has to ride along on every change or a heading would silently drop
/// the printer back to Font A.
struct Writer {
    out: Vec<u8>,
    font_b: bool,
    code_page_sent: bool,
}

impl Writer {
    fn set(&mut self, align: Option<u8>, bold: Option<bool>, size: Size) {
        match size {
            Size::Keep => {}
            Size::Normal => self.out.extend_from_slice(&[0x1b, 0x21, 0x00, 0x1b, 0x21, 0x00, 0x1b, 0x21, 0x00]),
            Size::TallOnly => self.out.extend_from_slice(&[0x1b, 0x21, 0x00, 0x1b, 0x21, 0x00, 0x1b, 0x21, 0x10]),
            Size::WideOnly => self.out.extend_from_slice(&[0x1b, 0x21, 0x00, 0x1b, 0x21, 0x00, 0x1b, 0x21, 0x20]),
            Size::Double => self.out.extend_from_slice(&[0x1b, 0x21, 0x00, 0x1b, 0x21, 0x00, 0x1b, 0x21, 0x30]),
        }
        if let Some(b) = bold {
            self.out.extend_from_slice(&[0x1b, 0x45, u8::from(b)]);
        }
        if self.font_b {
            self.out.extend_from_slice(&[0x1b, 0x4d, 0x01]);
        }
        if let Some(a) = align {
            self.out.extend_from_slice(&[0x1b, 0x61, a]);
        }
    }

    /// Only the Font B command (Font A is "nothing": naming it would send an ESC M 0 the original
    /// receipts never contained).
    fn set_font_only(&mut self) {
        if self.font_b {
            self.out.extend_from_slice(&[0x1b, 0x4d, 0x01]);
        }
    }

    fn text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if !self.code_page_sent {
            // python-escpos selects the code page once, before the first text it writes
            self.out.extend_from_slice(&[0x1b, 0x74, 0x00]);
            self.code_page_sent = true;
        }
        encode_cp437(text, &mut self.out);
    }
}

/// The raw ESC/POS byte stream for a receipt.
///
///  * `cut`: send a paper cut at the end. Only for printers with an automatic cutter (a dot-matrix
///    TM-U220 has none, and the command risks garbled trailing output on printers that don't know it).
///  * `font`: "a" (the printer's standard font) or "b" (the compact font, about 4/3 as many columns).
///  * `heading`: business-name size: "normal" (bold), "tall" (double height) or "double" (both).
///  * `total`: TOTAL-line size: "normal" (bold) or "tall" (double height).
///
/// Characters the printer's code page lacks print as `?`; the layout's folding step has already
/// turned everything it can into plain characters.
pub fn build_escpos_bytes(lines: &[Line], cut: bool, font: &str, heading: &str, total: &str) -> Vec<u8> {
    let mut w = Writer { out: Vec::new(), font_b: font == "b", code_page_sent: false };
    // start every job from a known state (ESC @): text size is sticky in the printer, so a job that
    // left it in double size would make every later receipt print huge. This comes BEFORE the font
    // is chosen, since ESC @ puts the printer back to Font A.
    w.out.extend_from_slice(&[0x1b, 0x40]);
    w.set_font_only();
    for l in lines {
        match l.kind {
            LineKind::BizName => {
                let big_h = heading == "tall" || heading == "double";
                let big_w = heading == "double";
                let size = match (big_h, big_w) {
                    (true, true) => Size::Double,
                    (true, false) => Size::TallOnly,
                    (false, true) => Size::WideOnly,
                    (false, false) => Size::Normal,
                };
                w.set(Some(1), Some(true), size);
                w.text(&format!("{}\n", l.text.trim()));
                w.set(Some(0), Some(false), Size::Normal);
            }
            LineKind::Title | LineKind::Total => {
                let tall = l.kind == LineKind::Total && total == "tall";
                w.set(None, Some(true), if tall { Size::TallOnly } else { Size::Keep });
                w.text(&format!("{}\n", l.text));
                // a size WAS set: put it back
                w.set(None, Some(false), if tall { Size::Normal } else { Size::Keep });
            }
            _ => w.text(&format!("{}\n", l.text)),
        }
    }
    if cut {
        // print and feed 6 lines, then a full cut
        w.out.extend_from_slice(&[0x1b, 0x64, 0x06, 0x1d, 0x56, 0x00]);
    }
    w.out
}

/// The standard ESC/POS cash-drawer-open pulse: `ESC p m t1 t2`. Which connector pin fires the drawer
/// depends on how the drawer cable is wired into the printer's RJ11/RJ12 port, which the app can't
/// detect: pin 2 (the common default, byte 0x00) or pin 5 (byte 0x01).
pub fn drawer_kick_bytes(pin: u8) -> Vec<u8> {
    vec![0x1b, 0x70, if pin != 5 { 0x00 } else { 0x01 }, 50, 50]
}
