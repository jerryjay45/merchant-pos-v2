//! A text copy of every receipt, filed per cashier and type:
//! `receipts/<cashier>/transactions/receipt_<number>_<stamp>.txt` (also `voids`, `refunds`,
//! `sessions/<type>`, `pickup`). Kept even when the printer is down, so a receipt is never lost.

use std::{
    io,
    path::{Path, PathBuf},
};

const UNKNOWN_CASHIER: &str = "unknown_user";

/// A name safe to use as a folder: runs of anything but letters, digits, `_`, `-` and space become
/// one `_`, spaces become `_`, and nothing left means `unknown_user`.
pub fn safe_folder_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return UNKNOWN_CASHIER.to_string();
    }
    let mut out = String::new();
    let mut in_bad_run = false;
    for c in name.chars() {
        if c.is_alphanumeric() || matches!(c, '_' | '-' | ' ') {
            out.push(c);
            in_bad_run = false;
        } else if !in_bad_run {
            out.push('_');
            in_bad_run = true;
        }
    }
    let out = out.trim().replace(' ', "_");
    if out.is_empty() { UNKNOWN_CASHIER.to_string() } else { out }
}

/// `#T01-0042` -> `T01-0042` (and no `/` in a file name).
pub fn safe_num(receipt_number: &str) -> String {
    receipt_number.replace('#', "").replace('/', "-").trim().to_string()
}

/// Saves the text under `root/<subdirs>/<filename>`. A failure is returned for the caller to log;
/// it must never stop a receipt from printing.
pub fn save_text_copy(root: &Path, subdirs: &[&str], filename: &str, text: &str) -> io::Result<PathBuf> {
    let mut dir = root.to_path_buf();
    for s in subdirs {
        dir.push(s);
    }
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(filename);
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_are_made_safe_the_way_python_does() {
        assert_eq!(safe_folder_name("JANE SMITH"), "JANE_SMITH");
        assert_eq!(safe_folder_name("  "), "unknown_user");
        assert_eq!(safe_folder_name(""), "unknown_user");
        assert_eq!(safe_folder_name("a/b\\c:d"), "a_b_c_d");
        assert_eq!(safe_folder_name("a///b"), "a_b", "a run of bad characters is one underscore");
        assert_eq!(safe_folder_name("o'brien-jr"), "o_brien-jr");
        assert_eq!(safe_folder_name("///"), "_");
        assert_eq!(safe_num("#T01/0042 "), "T01-0042");
    }

    #[test]
    fn a_copy_is_saved_under_the_cashier_and_type_and_a_failure_is_only_reported() {
        let dir = std::env::temp_dir().join(format!("pos-print-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = save_text_copy(&dir, &["JANE", "transactions"], "receipt_1.txt", "hello").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello");
        assert!(p.ends_with("JANE/transactions/receipt_1.txt") || p.ends_with("JANE\\transactions\\receipt_1.txt"));
        // a file where a folder should be: an error is returned, nothing panics
        std::fs::write(dir.join("blocked"), "x").unwrap();
        assert!(save_text_copy(&dir, &["blocked", "x"], "f.txt", "t").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
