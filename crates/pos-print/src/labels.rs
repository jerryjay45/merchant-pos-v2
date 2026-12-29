//! Shelf labels as a PDF. The layout is `pos_core::labels`; this holds the fonts (Liberation, which
//! has the same widths as Arial and Courier New) and writes them into the file, so a PDF carried to
//! another PC on a USB stick looks the same there.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use pdf_writer::{
    types::{CidFontType, FontFlags, SystemInfo, UnicodeCmap},
    Content, Filter, Name, Pdf, Rect, Ref, Str,
};
use pos_core::labels::{layout, Font, LabelOptions, LabelProduct, Measure, Op, Paper};

const BOLD: &[u8] = include_bytes!("../fonts/LiberationSans-Bold.ttf");
const MONO: &[u8] = include_bytes!("../fonts/LiberationMono-Regular.ttf");

const FONTS: [(Font, &str, &str, &[u8]); 2] = [(Font::Bold, "F1", "LiberationSans-Bold", BOLD), (Font::Mono, "F2", "LiberationMono", MONO)];

pub struct Fonts {
    faces: [ttf_parser::Face<'static>; 2],
}

impl Default for Fonts {
    fn default() -> Self {
        let face = |data| ttf_parser::Face::parse(data, 0).expect("the built-in label font");
        Self { faces: [face(BOLD), face(MONO)] }
    }
}

impl Fonts {
    fn face(&self, font: Font) -> &ttf_parser::Face<'static> {
        &self.faces[usize::from(font == Font::Mono)]
    }

    fn glyph(&self, font: Font, c: char) -> u16 {
        self.face(font).glyph_index(c).map_or(0, |g| g.0)
    }

    /// The advance of a glyph in thousandths of the text size, as PDF wants it.
    fn advance(&self, font: Font, glyph: u16) -> f32 {
        let face = self.face(font);
        f32::from(face.glyph_hor_advance(ttf_parser::GlyphId(glyph)).unwrap_or(0)) * 1000.0 / f32::from(face.units_per_em())
    }
}

fn mm(pt: f32) -> f32 {
    pt * 25.4 / 72.0
}

fn pt(mm: f32) -> f32 {
    mm * 72.0 / 25.4
}

impl Measure for Fonts {
    fn width(&self, text: &str, font: Font, size: f32) -> f32 {
        text.chars().map(|c| self.advance(font, self.glyph(font, c))).sum::<f32>() / 1000.0 * mm(size)
    }

    fn height(&self, font: Font, size: f32) -> (f32, f32) {
        let face = self.face(font);
        let unit = mm(size) / f32::from(face.units_per_em());
        (f32::from(face.ascender()) * unit, -f32::from(face.descender()) * unit)
    }
}

/// A rectangle with quarter-circle corners, in PDF points from the bottom left.
fn outline(c: &mut Content, x: f32, y: f32, w: f32, h: f32, r: f32) {
    if r <= 0.0 {
        c.rect(x, y, w, h);
        return;
    }
    let k = r * 0.552_285;
    let (x1, y1) = (x + w, y + h);
    c.move_to(x + r, y);
    c.line_to(x1 - r, y);
    c.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    c.line_to(x1, y1 - r);
    c.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    c.line_to(x + r, y1);
    c.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    c.line_to(x, y + r);
    c.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    c.close_path();
}

/// The PDF of already laid out sheets.
pub fn pdf(pages: &[Vec<Op>], paper: Paper, fonts: &Fonts) -> Vec<u8> {
    let mut next = 1;
    let mut id = || {
        next += 1;
        Ref::new(next - 1)
    };
    let mut file = Pdf::new();
    let (catalog, tree) = (id(), id());
    let font_ids: Vec<Ref> = FONTS.iter().map(|_| id()).collect();
    let page_ids: Vec<(Ref, Ref)> = pages.iter().map(|_| (id(), id())).collect();
    file.catalog(catalog).pages(tree);
    file.pages(tree).kids(page_ids.iter().map(|p| p.0)).count(pages.len() as i32);

    let (width, height) = paper.size();
    // glyph -> character, for each font: the width table and copy/search of the text
    let mut used = [BTreeMap::<u16, char>::new(), BTreeMap::new()];
    for (ops, (page_id, content_id)) in pages.iter().zip(&page_ids) {
        let mut c = Content::new();
        for op in ops {
            match op {
                Op::Box { x, y, w, h, radius, pen } => {
                    c.set_fill_gray(1.0).set_stroke_gray(0.0).set_line_width(pt(*pen));
                    outline(&mut c, pt(*x), pt(height - y - h), pt(*w), pt(*h), pt(*radius));
                    c.fill_nonzero_and_stroke();
                }
                Op::Text { x, y, pt: size, font, text, clip } => {
                    let index = usize::from(*font == Font::Mono);
                    let mut glyphs = Vec::new();
                    for ch in text.chars() {
                        let g = fonts.glyph(*font, ch);
                        used[index].insert(g, ch);
                        glyphs.extend_from_slice(&g.to_be_bytes());
                    }
                    let (cx, cy, cw, ch) = *clip;
                    c.save_state();
                    c.rect(pt(cx), pt(height - cy - ch), pt(cw), pt(ch)).clip_nonzero().end_path();
                    c.set_fill_gray(0.0);
                    c.begin_text().set_font(Name(FONTS[index].1.as_bytes()), *size).next_line(pt(*x), pt(height - y)).show(Str(&glyphs)).end_text();
                    c.restore_state();
                }
            }
        }
        let data = miniz_oxide::deflate::compress_to_vec_zlib(&c.finish(), 6);
        file.stream(*content_id, &data).filter(Filter::FlateDecode);
        let mut page = file.page(*page_id);
        page.media_box(Rect::new(0.0, 0.0, pt(width), pt(height))).parent(tree).contents(*content_id);
        let mut resources = page.resources();
        let mut list = resources.fonts();
        for (font, at) in FONTS.iter().zip(&font_ids) {
            list.pair(Name(font.1.as_bytes()), *at);
        }
    }

    let system = SystemInfo { registry: Str(b"Adobe"), ordering: Str(b"Identity"), supplement: 0 };
    for (n, (font, _, name, data)) in FONTS.iter().enumerate() {
        let (cid, descriptor, stream, unicode) = (id(), id(), id(), id());
        let face = fonts.face(*font);
        let name = Name(name.as_bytes());
        file.type0_font(font_ids[n]).base_font(name).encoding_predefined(Name(b"Identity-H")).descendant_font(cid).to_unicode(unicode);
        {
            let mut f = file.cid_font(cid);
            f.subtype(CidFontType::Type2).base_font(name).system_info(system).font_descriptor(descriptor).default_width(0.0);
            f.cid_to_gid_map_predefined(Name(b"Identity"));
            let mut widths = f.widths();
            for g in used[n].keys() {
                widths.consecutive(*g, [fonts.advance(*font, *g)]);
            }
        }
        let unit = 1000.0 / f32::from(face.units_per_em());
        let b = face.global_bounding_box();
        let (up, down) = (f32::from(face.ascender()) * unit, f32::from(face.descender()) * unit);
        file.font_descriptor(descriptor)
            .name(name)
            .flags(FontFlags::NON_SYMBOLIC)
            .bbox(Rect::new(f32::from(b.x_min) * unit, f32::from(b.y_min) * unit, f32::from(b.x_max) * unit, f32::from(b.y_max) * unit))
            .italic_angle(0.0)
            .ascent(up)
            .descent(down)
            .cap_height(up)
            .stem_v(if *font == Font::Bold { 140.0 } else { 80.0 })
            .font_file2(stream);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
        file.stream(stream, &packed).filter(Filter::FlateDecode).pair(Name(b"Length1"), data.len() as i32);
        let mut map = UnicodeCmap::new(Name(b"Adobe-Identity-UCS"), system);
        for (g, c) in &used[n] {
            map.pair(*g, *c);
        }
        file.cmap(unicode, &map.finish());
    }
    file.finish()
}

/// Lays out and writes a job of (product, copies) to `path`. Returns how many sheets it took.
pub fn save_pdf(path: &Path, job: &[(LabelProduct, u32)], paper: Paper, columns: usize, options: LabelOptions, symbol: &str) -> io::Result<usize> {
    let fonts = Fonts::default();
    let pages = layout(job, paper, columns, options, symbol, &fonts);
    if pages.is_empty() {
        return Err(io::Error::other("There are no labels to save."));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, pdf(&pages, paper, &fonts))?;
    Ok(pages.len())
}

/// Where Python files them: `labels/<YYYY-MM-DD>/labels_<HHMMSS>.pdf`.
pub fn default_path(labels: &Path, date: &str, time: &str) -> PathBuf {
    labels.join(date).join(format!("labels_{time}.pdf"))
}
