//! Sends laid-out label sheets straight to a page printer (A4, Letter, Legal) at actual size.
//! Windows draws them with GDI; elsewhere the PDF goes to CUPS.

use pos_core::labels::{layout, LabelOptions, LabelProduct, Paper};

use crate::labels::Fonts;

/// The `lp` arguments: actual size, never fitted to the page.
pub fn lp_args(printer: &str, paper: Paper, file: &str) -> Vec<String> {
    let mut args = Vec::new();
    if !printer.is_empty() {
        args.extend(["-d".to_string(), printer.to_string()]);
    }
    args.extend(["-o".into(), format!("media={paper:?}"), "-o".into(), "print-scaling=none".into(), file.into()]);
    args
}

/// Prints the job; a blank `printer` is the system's default. Returns the number of sheets.
pub fn print_labels(printer: &str, job: &[(LabelProduct, u32)], paper: Paper, columns: usize, options: LabelOptions, symbol: &str) -> Result<usize, String> {
    let fonts = Fonts::default();
    let pages = layout(job, paper, columns, options, symbol, &fonts);
    if pages.is_empty() {
        return Err("There are no labels to print.".into());
    }
    send(printer.trim(), &pages, paper, &fonts)?;
    Ok(pages.len())
}

#[cfg(not(windows))]
fn send(printer: &str, pages: &[Vec<pos_core::labels::Op>], paper: Paper, fonts: &Fonts) -> Result<(), String> {
    let file = std::env::temp_dir().join(format!("merchantpos-labels-{}.pdf", std::process::id()));
    std::fs::write(&file, crate::labels::pdf(pages, paper, fonts)).map_err(|e| e.to_string())?;
    let out = std::process::Command::new("lp").args(lp_args(printer, paper, &file.to_string_lossy())).output();
    // lp has copied the file into its queue by the time it returns
    let _ = std::fs::remove_file(&file);
    let out = out.map_err(|e| format!("Could not run lp (is CUPS installed?): {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(windows)]
fn send(printer: &str, pages: &[Vec<pos_core::labels::Op>], paper: Paper, _fonts: &Fonts) -> Result<(), String> {
    windows::send(printer, pages, paper)
}

#[cfg(windows)]
mod windows {
    use std::ptr::{null, null_mut};

    use pos_core::labels::{Font, Op, Paper};
    use windows_sys::Win32::{
        Graphics::{Gdi::*, Printing::*},
        Storage::Xps::{AbortDoc, EndDoc, EndPage, StartDocW, StartPage, DOCINFOW},
    };

    const BOLD: &[u8] = include_bytes!("../fonts/LiberationSans-Bold.ttf");
    const MONO: &[u8] = include_bytes!("../fonts/LiberationMono-Regular.ttf");

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn default_printer() -> Result<String, String> {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        if unsafe { GetDefaultPrinterW(buf.as_mut_ptr(), &mut len) } == 0 {
            return Err("Windows has no default printer. Choose one from the list.".into());
        }
        Ok(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
    }

    /// The printer's own settings with the paper set to ours, portrait. Empty if it can't be read.
    fn settings(name: &[u16], paper: Paper) -> Vec<u64> {
        unsafe {
            let mut handle = std::mem::zeroed();
            if OpenPrinterW(name.as_ptr(), &mut handle, null()) == 0 {
                return Vec::new();
            }
            let size = DocumentPropertiesW(null_mut(), handle, name.as_ptr(), null_mut(), null(), 0);
            // u64 for alignment
            let mut mode = vec![0u64; (size.max(0) as usize).div_ceil(8)];
            let p = mode.as_mut_ptr().cast::<DEVMODEW>();
            if size <= 0 || DocumentPropertiesW(null_mut(), handle, name.as_ptr(), p, null(), DM_OUT_BUFFER) < 0 {
                mode.clear();
            } else {
                (*p).dmFields |= DM_PAPERSIZE | DM_ORIENTATION;
                (*p).Anonymous1.Anonymous1.dmOrientation = 1; // portrait
                (*p).Anonymous1.Anonymous1.dmPaperSize = match paper {
                    Paper::Letter => 1,
                    Paper::Legal => 5,
                    Paper::A4 => 9,
                };
                DocumentPropertiesW(null_mut(), handle, name.as_ptr(), p, p, DM_IN_BUFFER | DM_OUT_BUFFER);
            }
            ClosePrinter(handle);
            mode
        }
    }

    pub fn send(printer: &str, pages: &[Vec<Op>], paper: Paper) -> Result<(), String> {
        let name = wide(&if printer.is_empty() { default_printer()? } else { printer.to_string() });
        let mode = settings(&name, paper);
        unsafe {
            // the label fonts, for this process only
            let count = 0u32;
            for font in [BOLD, MONO] {
                AddFontMemResourceEx(font.as_ptr().cast(), font.len() as u32, null(), &count);
            }
            let devmode = if mode.is_empty() { null() } else { mode.as_ptr().cast() };
            let dc = CreateDCW(wide("WINSPOOL").as_ptr(), name.as_ptr(), null(), devmode);
            if dc.is_null() {
                return Err("Windows could not open that printer.".into());
            }
            let result = draw(dc, pages);
            DeleteDC(dc);
            result
        }
    }

    unsafe fn draw(dc: HDC, pages: &[Vec<Op>]) -> Result<(), String> {
        let title = wide("Price tags");
        let info = DOCINFOW { cbSize: std::mem::size_of::<DOCINFOW>() as i32, lpszDocName: title.as_ptr(), lpszOutput: null(), lpszDatatype: null(), fwType: 0 };
        if StartDocW(dc, &info) <= 0 {
            return Err("The printer did not accept the job.".into());
        }
        let dpi_x = GetDeviceCaps(dc, LOGPIXELSX as _) as f32;
        let dpi_y = GetDeviceCaps(dc, LOGPIXELSY as _) as f32;
        // drawing starts at the printable area, not the paper's edge
        let off_x = GetDeviceCaps(dc, PHYSICALOFFSETX as _);
        let off_y = GetDeviceCaps(dc, PHYSICALOFFSETY as _);
        let x = |mm: f32| (mm * dpi_x / 25.4).round() as i32 - off_x;
        let y = |mm: f32| (mm * dpi_y / 25.4).round() as i32 - off_y;
        for ops in pages {
            if StartPage(dc) <= 0 {
                AbortDoc(dc);
                return Err("The printer stopped accepting pages.".into());
            }
            SetBkMode(dc, TRANSPARENT as _);
            SetTextAlign(dc, TA_BASELINE | TA_LEFT);
            SetTextColor(dc, 0);
            for op in ops {
                match op {
                    Op::Box { x: bx, y: by, w, h, radius, pen } => {
                        let line = CreatePen(PS_SOLID, ((pen * dpi_x / 25.4).round() as i32).max(1), 0);
                        let old_pen = SelectObject(dc, line);
                        let old_brush = SelectObject(dc, GetStockObject(WHITE_BRUSH));
                        let d = (2.0 * radius * dpi_x / 25.4).round() as i32;
                        RoundRect(dc, x(*bx), y(*by), x(bx + w), y(by + h), d, d);
                        SelectObject(dc, old_brush);
                        SelectObject(dc, old_pen);
                        DeleteObject(line);
                    }
                    Op::Text { x: tx, y: ty, pt, font, text, clip } => {
                        let mono = *font == Font::Mono;
                        let face = wide(if mono { "Liberation Mono" } else { "Liberation Sans" });
                        // negative: the em height, as the layout measured it
                        let height = -((pt / 72.0 * dpi_y).round() as i32);
                        let weight = if mono { FW_NORMAL } else { FW_BOLD };
                        let handle = CreateFontW(height, 0, 0, 0, weight as _, 0, 0, 0, DEFAULT_CHARSET as _, 0, 0, 0, 0, face.as_ptr());
                        let saved = SaveDC(dc);
                        let (cx, cy, cw, ch) = *clip;
                        IntersectClipRect(dc, x(cx), y(cy), x(cx + cw), y(cy + ch));
                        SelectObject(dc, handle);
                        let glyphs: Vec<u16> = text.encode_utf16().collect();
                        TextOutW(dc, x(*tx), y(*ty), glyphs.as_ptr(), glyphs.len() as i32);
                        RestoreDC(dc, saved);
                        DeleteObject(handle);
                    }
                }
            }
            if EndPage(dc) <= 0 {
                AbortDoc(dc);
                return Err("A sheet could not be printed.".into());
            }
        }
        if EndDoc(dc) <= 0 {
            return Err("The print job did not finish.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lp_prints_at_actual_size_on_the_chosen_printer() {
        assert_eq!(lp_args("HP", Paper::A4, "f.pdf"), ["-d", "HP", "-o", "media=A4", "-o", "print-scaling=none", "f.pdf"]);
        assert_eq!(lp_args("", Paper::Legal, "f.pdf")[1], "media=Legal");
    }
}
