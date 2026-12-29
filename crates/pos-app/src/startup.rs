//! Opening the databases, and saying why when that fails.

use std::{fmt::Display, path::Path, sync::Arc};

use pos_db::{ConfigDb, ProductsDb, SalesDb, UsersDb};
use slint::ComponentHandle;

use crate::StartupError;

pub struct Databases {
    pub users: Arc<UsersDb>,
    pub config: Arc<ConfigDb>,
    pub products: Arc<ProductsDb>,
    pub sales: Arc<SalesDb>,
}

fn named<T, E: Display>(dir: &Path, file: &str, opened: Result<T, E>) -> Result<Arc<T>, String> {
    opened.map(Arc::new).map_err(|e| {
        format!(
            "{file} could not be opened:\n{e}\n\nFolder: {}\n\nDon't delete anything. Copy the whole folder somewhere safe first. \
             A {file}-wal file left beside a database that was copied in from elsewhere can cause this.",
            dir.display()
        )
    })
}

pub fn open_databases(dir: &Path) -> Result<Databases, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("The data folder could not be created:\n{e}\n\nFolder: {}", dir.display()))?;
    Ok(Databases {
        users: named(dir, "users.db", UsersDb::open(dir.join("users.db")))?,
        config: named(dir, "config.db", ConfigDb::open(dir.join("config.db")))?,
        products: named(dir, "products.db", ProductsDb::open(dir.join("products.db")))?,
        sales: named(dir, "checkout.db", SalesDb::open(dir.join("checkout.db")))?,
    })
}

/// Keeps a copy in `startup-error.txt` and shows the message until it is closed.
pub fn report(dir: &Path, message: &str) {
    eprintln!("{message}");
    let when = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let _ = std::fs::write(dir.join("startup-error.txt"), format!("{when}\n{message}\n"));
    let shown = StartupError::new().and_then(|win| {
        win.set_message(message.into());
        let weak = win.as_weak();
        win.on_dismiss(move || {
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
        });
        win.run()
    });
    if let Err(e) = shown {
        eprintln!("The message window could not be shown: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_database_is_named() {
        let dir = std::env::temp_dir().join(format!("mpos-startup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.db"), [7u8; 4096]).unwrap();
        let message = open_databases(&dir).err().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(message.starts_with("config.db could not be opened"), "{message}");
    }
}
