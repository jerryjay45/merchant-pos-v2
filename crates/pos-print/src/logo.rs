//! Reading the logo picture and keeping it in the settings. The dot and byte rules are in
//! `pos_core::logo`.

use std::{io::Cursor, path::Path};

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{DynamicImage, ImageDecoder, ImageReader};
use pos_core::{
    logo::{logo_bytes, logo_kind, logo_medium, mono, Gray, LogoKind, KEEP, KEY_IMAGE, KEY_KIND, KEY_ON, KEY_SIZE},
    repo::ConfigRepository,
};

const UNREADABLE: &str = "That file isn't a picture this program can read. Try a PNG or JPG.";

/// On white paper (a transparent background must not come out black), as grey.
fn grey(picture: &DynamicImage) -> Gray {
    let rgba = picture.to_rgba8();
    let pixels = rgba
        .pixels()
        .map(|p| {
            let [r, g, b, a] = p.0.map(u32::from);
            let on_white = |c: u32| (c * a + 255 * (255 - a)) / 255;
            // Qt's qGray
            ((on_white(r) * 11 + on_white(g) * 16 + on_white(b) * 5) / 32) as u8
        })
        .collect();
    Gray { width: rgba.width(), height: rgba.height(), pixels }
}

/// Reads a picture, trims it and keeps it in the settings.
pub fn import_logo(config: &(impl ConfigRepository + ?Sized), path: &Path) -> Result<(), String> {
    let mut decoder = ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|_| UNREADABLE.to_string())?
        .into_decoder()
        .map_err(|_| UNREADABLE.to_string())?;
    let turn = decoder.orientation().ok();
    let mut picture = DynamicImage::from_decoder(decoder).map_err(|_| UNREADABLE.to_string())?;
    if let Some(turn) = turn {
        picture.apply_orientation(turn);
    }
    if picture.width() > KEEP.0 || picture.height() > KEEP.1 {
        picture = picture.resize(KEEP.0, KEEP.1, image::imageops::FilterType::Triangle);
    }
    let small = grey(&picture).trimmed().ok_or("That picture is blank or too pale to print. Use a darker one.")?;
    let out = image::GrayImage::from_raw(small.width, small.height, small.pixels).ok_or(UNREADABLE)?;
    let mut png = Vec::new();
    DynamicImage::ImageLuma8(out).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    config.set(KEY_IMAGE, &STANDARD.encode(png)).map_err(|e| e.to_string())
}

pub fn remove_logo(config: &(impl ConfigRepository + ?Sized)) -> Result<(), String> {
    config.set_many(&[(KEY_IMAGE.into(), String::new()), (KEY_ON.into(), "0".into())]).map_err(|e| e.to_string())
}

/// What is saved about the logo on this PC.
#[derive(Debug, Clone, PartialEq)]
pub struct Logo {
    pub image: Option<Gray>,
    pub print: bool,
    pub kind: LogoKind,
    pub medium: bool,
}

impl Logo {
    pub fn load(config: &(impl ConfigRepository + ?Sized)) -> Logo {
        let get = |k: &str| config.get(k).ok().flatten().unwrap_or_default();
        let image = STANDARD
            .decode(get(KEY_IMAGE).trim())
            .ok()
            .filter(|b| !b.is_empty())
            .and_then(|b| image::load_from_memory(&b).ok())
            .map(|p| grey(&p));
        let width = config.get("receipt_paper_width_mm").ok().flatten().unwrap_or_else(|| "76".into());
        let kind = logo_kind(&get(KEY_KIND), &width);
        Logo { print: image.is_some() && get(KEY_ON) == "1", image, kind, medium: logo_medium(kind, &get(KEY_SIZE)) }
    }

    /// What will come out of the printer, as dots.
    pub fn dots(&self) -> Option<Vec<Vec<bool>>> {
        self.image.as_ref().map(|i| mono(i, self.kind, self.medium))
    }

    /// The bytes to put in front of a sale receipt; empty when the logo is off or unreadable (a logo
    /// problem never stops a receipt).
    pub fn print_bytes(&self) -> Vec<u8> {
        match self.dots() {
            Some(rows) if self.print => logo_bytes(&rows, self.kind),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pos_db::ConfigDb;

    #[test]
    fn a_picture_is_trimmed_kept_printed_and_removed() {
        let dir = std::env::temp_dir().join(format!("pos-logo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = ConfigDb::open_in_memory().unwrap();

        // a black block on a transparent background
        let mut img = image::RgbaImage::new(1200, 600);
        for y in 100..500 {
            for x in 200..1000 {
                img.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }
        let path = dir.join("logo.png");
        img.save(&path).unwrap();
        import_logo(&config, &path).unwrap();

        let logo = Logo::load(&config);
        let kept = logo.image.as_ref().unwrap();
        assert!(kept.width <= KEEP.0 && kept.height <= KEEP.1 && kept.width > 500, "{}x{}", kept.width, kept.height);
        assert!(logo.print_bytes().is_empty(), "not switched on yet");
        config.set(KEY_ON, "1").unwrap();
        assert!(Logo::load(&config).print_bytes().starts_with(b"\x1ba\x01"));

        std::fs::write(dir.join("notes.txt"), "not a picture").unwrap();
        assert_eq!(import_logo(&config, &dir.join("notes.txt")), Err(UNREADABLE.to_string()));
        image::RgbaImage::new(10, 10).save(dir.join("blank.png")).unwrap();
        assert!(import_logo(&config, &dir.join("blank.png")).unwrap_err().contains("blank"));

        remove_logo(&config).unwrap();
        assert_eq!(Logo::load(&config).image, None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
