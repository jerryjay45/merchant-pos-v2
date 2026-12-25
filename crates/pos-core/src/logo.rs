//! The shop logo at the top of sale receipts: the settings keys, turning a grey picture into printer
//! dots, and the bytes that print them. A port of Python's `utils/receipt_logo.py` (reading picture
//! files is done by `pos_print::logo`).
//!
//! The picture is kept inside the settings database as base64 PNG, so backups carry it and the
//! original file can be moved or deleted.

pub const KEY_IMAGE: &str = "receipt_logo_png";
pub const KEY_ON: &str = "receipt_logo_print";
/// "thermal" / "dot"; "" = guess from the paper width.
pub const KEY_KIND: &str = "receipt_logo_kind";
/// "small" / "medium".
pub const KEY_SIZE: &str = "receipt_logo_size";

/// The stored copy is never bigger than this.
pub const KEEP: (u32, u32) = (800, 500);

/// A grey picture, row by row, 0 = black.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gray {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoKind {
    /// GS v 0 raster image.
    Thermal,
    /// ESC * 8-dot single density (Epson TM-U220: 80 x 72 dpi).
    Dot,
}

/// The printer the logo is for: the saved choice, else a 76 mm roll means a dot matrix.
pub fn logo_kind(saved: &str, paper_width_mm: &str) -> LogoKind {
    match saved {
        "thermal" => LogoKind::Thermal,
        "dot" => LogoKind::Dot,
        _ if paper_width_mm.trim() == "76" => LogoKind::Dot,
        _ => LogoKind::Thermal,
    }
}

/// Impact printing is slow, so a dot matrix is only offered the small size.
pub fn logo_medium(kind: LogoKind, saved: &str) -> bool {
    kind == LogoKind::Thermal && saved == "medium"
}

/// (widest, tallest) in printer dots.
pub fn max_dots(kind: LogoKind, medium: bool) -> (u32, u32) {
    match (kind, medium) {
        (LogoKind::Thermal, false) => (256, 120),
        (LogoKind::Thermal, true) => (384, 200),
        (LogoKind::Dot, _) => (160, 56),
    }
}

impl Gray {
    /// Cuts the white margins off (blank rows are paper and printing time wasted). None when the
    /// picture has nothing dark enough to print.
    pub fn trimmed(&self) -> Option<Gray> {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for y in 0..self.height {
            for x in 0..self.width {
                if self.pixels[(y * self.width + x) as usize] < 128 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                }
            }
        }
        if x0 == u32::MAX {
            return None;
        }
        let (width, height) = (x1 - x0 + 1, y1 - y0 + 1);
        let pixels = (y0..=y1).flat_map(|y| self.pixels[(y * self.width + x0) as usize..=(y * self.width + x1) as usize].iter().copied()).collect();
        Some(Gray { width, height, pixels })
    }

    /// Resized by averaging the source area under each new pixel.
    pub fn resized(&self, width: u32, height: u32) -> Gray {
        let (sx, sy) = (f64::from(self.width) / f64::from(width), f64::from(self.height) / f64::from(height));
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            let (top, bottom) = (f64::from(y) * sy, f64::from(y + 1) * sy);
            for x in 0..width {
                let (left, right) = (f64::from(x) * sx, f64::from(x + 1) * sx);
                let (mut sum, mut area) = (0.0, 0.0);
                for v in top as u32..(bottom.ceil() as u32).min(self.height) {
                    let h = bottom.min(f64::from(v + 1)) - top.max(f64::from(v));
                    for u in left as u32..(right.ceil() as u32).min(self.width) {
                        let a = h * (right.min(f64::from(u + 1)) - left.max(f64::from(u)));
                        sum += a * f64::from(self.pixels[(v * self.width + u) as usize]);
                        area += a;
                    }
                }
                pixels.push(if area > 0.0 { (sum / area).round() as u8 } else { 255 });
            }
        }
        Gray { width, height, pixels }
    }
}

/// The logo as printer dots, row by row (true = print a dot).
pub fn mono(img: &Gray, kind: LogoKind, medium: bool) -> Vec<Vec<bool>> {
    let (max_w, max_h) = max_dots(kind, medium);
    // a TM-U220's dots are 1/80" across and 1/72" down
    let squash = if kind == LogoKind::Dot { 72.0 / 80.0 } else { 1.0 };
    let ratio = f64::from(img.height) * squash / f64::from(img.width);
    let w = if f64::from(max_w) * ratio <= f64::from(max_h) { max_w } else { ((f64::from(max_h) / ratio).round_ties_even() as u32).max(1) };
    let h = ((f64::from(w) * ratio).round_ties_even() as u32).max(1);
    let s = img.resized(w, h);
    s.pixels.chunks(w as usize).map(|row| row.iter().map(|p| *p < 160).collect()).collect()
}

fn byte_of(dots: impl Iterator<Item = bool>) -> u8 {
    dots.enumerate().filter(|(_, on)| *on).fold(0, |b, (i, _)| b | (0x80 >> i))
}

/// The centred logo, leaving the printer's alignment and line spacing as they were.
pub fn logo_bytes(rows: &[Vec<bool>], kind: LogoKind) -> Vec<u8> {
    let (h, w) = (rows.len(), rows.first().map_or(0, Vec::len));
    let mut out = b"\x1ba\x01".to_vec();
    match kind {
        LogoKind::Dot => {
            // Feed about 4 mm first: after a receipt is torn off the paper is slack, and the first
            // pass of the logo came out squashed. Then one print direction so the bands line up.
            out.extend_from_slice(b"\x1bJ\x18\x1bU\x01\x1b3\x10");
            for top in (0..h).step_by(8) {
                out.extend_from_slice(&[0x1B, 0x2A, 0, (w & 0xFF) as u8, (w >> 8) as u8]);
                out.extend((0..w).map(|x| byte_of((0..8).map(|i| top + i < h && rows[top + i][x]))));
                out.push(b'\n');
            }
            out.extend_from_slice(b"\x1b2\x1bU\x00");
        }
        LogoKind::Thermal => {
            let wb = w.div_ceil(8);
            out.extend_from_slice(&[0x1D, 0x76, 0x30, 0, (wb & 0xFF) as u8, (wb >> 8) as u8, (h & 0xFF) as u8, (h >> 8) as u8]);
            for row in rows {
                out.extend(row.chunks(8).map(|c| byte_of(c.iter().copied())));
            }
        }
    }
    out.extend_from_slice(b"\x1ba\x00");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn pattern(w: usize, h: usize) -> Vec<Vec<bool>> {
        (0..h).map(|y| (0..w).map(|x| (x * 7 + y * 3) % 5 < 2).collect()).collect()
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Expected values come from running Python's `escpos_bytes` on the same patterns.
    #[test]
    fn the_printer_bytes_are_pythons() {
        let cases = [
            (LogoKind::Dot, 1, 1, "1b61011b4a181b55011b33101b2a000100800a1b321b55001b6100"),
            (LogoKind::Dot, 13, 11, "1b61011b4a181b55011b33101b2a000d00a55229944aa55229944aa552290a1b2a000d00208040a040208040a0402080400a1b321b55001b6100"),
            (LogoKind::Thermal, 1, 1, "1b61011d76300001000100801b6100"),
            (LogoKind::Thermal, 13, 11, "1b61011d76300002000b0094a04a50a5285290294894a04a50a5285290294894a01b6100"),
        ];
        for (kind, w, h, expected) in cases {
            assert_eq!(hex(&logo_bytes(&pattern(w, h), kind)), expected, "{kind:?} {w}x{h}");
        }
        for (kind, expected) in [
            (LogoKind::Dot, "e53ba9c42ff537dbc8305ee1a3735fa214a8959c02e9bf4c80b9f74ccbd6c551"),
            (LogoKind::Thermal, "094819196851014c202d93c3273a21de09cc1943b65c27ed8d3cc02b9a9c6953"),
        ] {
            assert_eq!(hex(&Sha256::digest(logo_bytes(&pattern(160, 56), kind))), expected, "{kind:?}");
        }
    }

    #[test]
    fn margins_are_trimmed_and_the_logo_fits_the_printer() {
        let mut img = Gray { width: 400, height: 200, pixels: vec![255; 80_000] };
        assert_eq!(img.trimmed(), None, "a blank picture is refused");
        for y in 50..150 {
            for x in 100..300 {
                img.pixels[y * 400 + x] = 0;
            }
        }
        let t = img.trimmed().unwrap();
        assert_eq!((t.width, t.height), (200, 100));
        let size = |kind, medium| {
            let m = mono(&t, kind, medium);
            (m[0].len(), m.len())
        };
        assert_eq!(size(LogoKind::Thermal, false), (240, 120), "as tall as allowed");
        assert_eq!(size(LogoKind::Thermal, true), (384, 192), "as wide as allowed");
        assert_eq!(size(LogoKind::Dot, false), (124, 56), "squashed for the dot matrix's taller dots");
        assert!(mono(&t, LogoKind::Dot, false).iter().flatten().all(|on| *on), "solid black stays solid");
    }

    #[test]
    fn the_kind_is_guessed_from_the_paper_until_chosen() {
        assert_eq!(logo_kind("", "76"), LogoKind::Dot);
        assert_eq!(logo_kind("", "80"), LogoKind::Thermal);
        assert_eq!(logo_kind("thermal", "76"), LogoKind::Thermal);
        assert!(!logo_medium(LogoKind::Dot, "medium"));
    }
}
