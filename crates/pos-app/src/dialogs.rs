//! The system's Open and "Save as" boxes. `None` = the person cancelled. On Linux they come from
//! the desktop's file portal (or zenity).

use std::path::{Path, PathBuf};

/// (what the files are called, their extensions)
pub type Kind = (&'static str, &'static [&'static str]);

pub const DBF: Kind = ("Stock file", &["dbf", "DBF"]);
pub const PDF: Kind = ("PDF", &["pdf"]);
pub const BACKUP: Kind = ("Merchant POS backup", &["zip"]);
pub const SETUP: Kind = ("Receipt setup", &["json"]);
pub const PICTURES: Kind = ("Pictures", &["png", "jpg", "jpeg", "bmp"]);

#[cfg(test)]
use rfd as _; // the real boxes are left out of test builds

#[cfg(not(test))]
fn dialog(title: &str, kind: Kind, folder: Option<&Path>) -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new().set_title(title).add_filter(kind.0, kind.1);
    match folder {
        Some(f) if f.is_dir() => dialog.set_directory(f),
        _ => dialog,
    }
}

#[cfg(not(test))]
pub fn save_as(title: &str, name: &str, kind: Kind, folder: Option<&Path>) -> Option<PathBuf> {
    dialog(title, kind, folder).set_file_name(name).save_file()
}

#[cfg(not(test))]
pub fn folder(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

#[cfg(not(test))]
pub fn open(title: &str, kind: Kind) -> Option<PathBuf> {
    dialog(title, kind, None).pick_file()
}

// Tests can't click a real box: they say beforehand what gets chosen.
#[cfg(test)]
thread_local!(static ANSWER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) });

#[cfg(test)]
pub fn answer_with(path: impl Into<PathBuf>) {
    ANSWER.with(|a| *a.borrow_mut() = Some(path.into()));
}

#[cfg(test)]
pub fn save_as(_title: &str, _name: &str, _kind: Kind, _folder: Option<&Path>) -> Option<PathBuf> {
    ANSWER.with(|a| a.borrow_mut().take())
}

#[cfg(test)]
pub fn folder(_title: &str) -> Option<PathBuf> {
    ANSWER.with(|a| a.borrow_mut().take())
}

#[cfg(test)]
pub fn open(_title: &str, _kind: Kind) -> Option<PathBuf> {
    ANSWER.with(|a| a.borrow_mut().take())
}
