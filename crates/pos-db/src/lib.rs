//! SQLite implementation of the repository traits in `pos-core`.
//! File layout matches the Python app: `<data dir>/users.db` and `<data dir>/config.db`,
//! so the Rust app can be pointed at an existing data folder.

mod catalog;
mod dbf_import;
pub use dbf_import::{ImportOptions, ImportSummary};
mod packaging;
#[cfg(test)]
mod packaging_tests;
mod item_groups;
mod products;
mod stock;
mod till;
pub mod backup;
pub mod refunds;
pub mod report;
mod owed;
pub use owed::{settle_stock, Owed};
mod store;
pub use store::{ConfigStore, ProductsStore, SalesStore, UsersStore};
mod uid;
mod sales;
pub use sales::SalesDb;
pub use products::ProductsDb;

use std::{path::Path, sync::Mutex};

use pos_core::{
    shift::{DrawerRepository, Shift},
    repo::{Business, BusinessInfo, ConfigRepository, SessionRepository, StorageError, UserRepository},
    user::{Role, User, UserRecord},
};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) fn storage<E: std::fmt::Display>(e: E) -> StorageError {
    StorageError(e.to_string())
}

pub(crate) fn configure(conn: &Connection) -> Result<(), StorageError> {
    // journal_mode returns a row, so it has to go through query_row.
    let _ = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0));
    conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")
        .map_err(storage)
}

// ───────────────────────────── users.db ─────────────────────────────

// Copied from core/db_users.py. The cash-log, paid-out and drawer tables come with the
// cashier work; the Python app's migrations add any later columns to existing files.
const USERS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    full_name   TEXT    NOT NULL,
    username    TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT  NOT NULL,
    role        TEXT    NOT NULL CHECK(role IN ('cashier','supervisor','manager')),
    is_active   INTEGER NOT NULL DEFAULT 1,
    created_at  TEXT    NOT NULL DEFAULT (datetime('now', 'localtime')),
    updated_at  TEXT    NOT NULL DEFAULT (datetime('now', 'localtime'))
);
CREATE TABLE IF NOT EXISTS sessions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    opened_by   INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    closed_by   INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    opened_at   TEXT    NOT NULL DEFAULT (datetime('now', 'localtime')),
    closed_at   TEXT    DEFAULT NULL,
    total_sales REAL    NOT NULL DEFAULT 0.0,
    status      TEXT    NOT NULL DEFAULT 'open' CHECK(status IN ('open','closed'))
);
CREATE INDEX IF NOT EXISTS idx_users_username ON users(username COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_status ON sessions(status);
CREATE TABLE IF NOT EXISTS session_cash_log (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id  INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    kind        TEXT    NOT NULL CHECK(kind IN ('float','count')),
    old_value   REAL    DEFAULT NULL,
    new_value   REAL    NOT NULL,
    changed_by  INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    changed_at  TEXT    NOT NULL DEFAULT (datetime('now', 'localtime')),
    note        TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_cashlog_session ON session_cash_log(session_id);
CREATE TABLE IF NOT EXISTS session_paid_outs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id  INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    amount      REAL    NOT NULL CHECK(amount > 0),
    reason      TEXT    NOT NULL,
    kind        TEXT    NOT NULL DEFAULT 'paid_out',
    recorded_by INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    recorded_at TEXT    NOT NULL DEFAULT (datetime('now', 'localtime')),
    voided_by   INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    voided_at   TEXT    DEFAULT NULL
);
CREATE INDEX IF NOT EXISTS idx_paidouts_session ON session_paid_outs(session_id);
CREATE TABLE IF NOT EXISTS drawer_opens (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id    INTEGER DEFAULT NULL REFERENCES sessions(id) ON DELETE SET NULL,
    user_id       INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    authorised_by INTEGER DEFAULT NULL REFERENCES users(id) ON DELETE SET NULL,
    opened_at     TEXT    NOT NULL DEFAULT (datetime('now', 'localtime'))
);
CREATE INDEX IF NOT EXISTS idx_drawer_opens_session ON drawer_opens(session_id);
";

pub struct UsersDb {
    conn: Mutex<Connection>,
}

impl UsersDb {
    #[cfg(test)]
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        f(&self.conn.lock().unwrap())
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::init(Connection::open(path).map_err(storage)?)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::init(Connection::open_in_memory().map_err(storage)?)
    }

    fn init(conn: Connection) -> Result<Self, StorageError> {
        configure(&conn)?;
        conn.execute_batch(USERS_SCHEMA).map_err(storage)?;
        // "Deleted" accounts are archived, not removed. This column is the Rust app's own; the Python
        // app and the archive tool simply do not know it (an archived account is also inactive).
        let has_deleted_at = conn
            .prepare("PRAGMA table_info(users)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|rows| rows.filter_map(Result::ok).any(|n| n == "deleted_at")))
            .map_err(storage)?;
        if !has_deleted_at {
            conn.execute("ALTER TABLE users ADD COLUMN deleted_at TEXT DEFAULT NULL", []).map_err(storage)?;
        }
        // the till's shift columns, as the Python app adds them
        for (column, ddl) in [("cashier_seq", "INTEGER DEFAULT NULL"), ("float_amount", "REAL DEFAULT NULL"), ("float_confirmed_at", "TEXT DEFAULT NULL"),
            ("counted_cash", "REAL DEFAULT NULL"), ("counted_by", "INTEGER DEFAULT NULL"), ("counted_at", "TEXT DEFAULT NULL"),
            ("cashier_count", "REAL DEFAULT NULL"), ("cashier_counted_at", "TEXT DEFAULT NULL")] {
            if conn.prepare(&format!("SELECT {column} FROM sessions LIMIT 0")).is_err() {
                conn.execute(&format!("ALTER TABLE sessions ADD COLUMN {column} {ddl}"), []).map_err(storage)?;
            }
        }
        crate::uid::unique_ids(&conn, "sessions").map_err(storage)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Test/setup helper: open a session for a cashier.
    pub fn open_session(&self, user_id: i64) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute("INSERT INTO sessions (user_id) VALUES (?1)", params![user_id])
            .map_err(storage)?;
        Ok(())
    }
}

impl UserRepository for UsersDb {
    fn full_names(&self, ids: &[i64]) -> Result<Vec<(i64, String)>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().map_err(storage)?;
        let marks = vec!["?"; ids.len()].join(",");
        let mut stmt = conn.prepare(&format!("SELECT id, full_name FROM users WHERE id IN ({marks})")).map_err(storage)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(ids.iter()), |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(rows)
    }

    fn find_by_username(&self, username: &str) -> Result<Option<UserRecord>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let row = conn
            .query_row(
                "SELECT id, full_name, username, password_hash, role, is_active
                 FROM users WHERE username = ?1 COLLATE NOCASE",
                params![username],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(storage)?;

        row.map(|(id, full_name, username, password_hash, role, active)| {
            let role = role.parse::<Role>().map_err(StorageError)?;
            Ok(UserRecord {
                user: User { id, full_name, username, role, is_active: active != 0 },
                password_hash,
            })
        })
        .transpose()
    }

    fn user_count(&self) -> Result<u64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))
            .map(|n| n as u64)
            .map_err(storage)
    }

    fn manager_count(&self) -> Result<u64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT COUNT(*) FROM users WHERE role = 'manager'", [], |r| r.get::<_, i64>(0))
            .map(|n| n as u64)
            .map_err(storage)
    }

    /// `username` is stored upper-case, like the Python app does.
    fn insert_user(
        &self,
        full_name: &str,
        username: &str,
        password_hash: &str,
        role: Role,
    ) -> Result<i64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute(
            "INSERT INTO users (full_name, username, password_hash, role, is_active)
             VALUES (?1, ?2, ?3, ?4, 1)",
            params![full_name.trim(), username.trim().to_uppercase(), password_hash, role.as_str()],
        )
        .map_err(storage)?;
        Ok(conn.last_insert_rowid())
    }
}

impl pos_core::UserAdminRepository for UsersDb {
    fn list_users(&self) -> Result<Vec<User>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare("SELECT id, full_name, username, role, is_active FROM users WHERE deleted_at IS NULL ORDER BY role, full_name COLLATE NOCASE")
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?)))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        rows.into_iter()
            .map(|(id, full_name, username, role, active)| Ok(User { id, full_name, username, role: role.parse::<Role>().map_err(StorageError)?, is_active: active != 0 }))
            .collect()
    }

    fn get_user(&self, id: i64) -> Result<Option<User>, StorageError> {
        Ok(pos_core::UserAdminRepository::list_users(self)?.into_iter().find(|u| u.id == id))
    }

    fn add_user(&self, full_name: &str, username: &str, password_hash: &str, role: Role, active: bool) -> Result<i64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute(
            "INSERT INTO users (full_name, username, password_hash, role, is_active) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![full_name.trim().to_uppercase(), username.trim().to_uppercase(), password_hash, role.as_str(), i64::from(active)],
        )
        .map_err(user_error)?;
        Ok(conn.last_insert_rowid())
    }

    fn update_user(&self, id: i64, e: &pos_core::UserEdit) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let n = match &e.password_hash {
            Some(hash) => conn.execute(
                "UPDATE users SET full_name = ?1, username = ?2, password_hash = ?3, role = ?4, is_active = ?5,
                                  updated_at = datetime('now', 'localtime') WHERE id = ?6",
                params![e.full_name.trim().to_uppercase(), e.username.trim().to_uppercase(), hash, e.role.as_str(), i64::from(e.is_active), id],
            ),
            None => conn.execute(
                "UPDATE users SET full_name = ?1, username = ?2, role = ?3, is_active = ?4,
                                  updated_at = datetime('now', 'localtime') WHERE id = ?5",
                params![e.full_name.trim().to_uppercase(), e.username.trim().to_uppercase(), e.role.as_str(), i64::from(e.is_active), id],
            ),
        }
        .map_err(user_error)?;
        Ok(n > 0)
    }

    fn count_active_managers(&self, exclude_id: Option<i64>) -> Result<u64, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row(
            "SELECT COUNT(*) FROM users WHERE role = 'manager' AND is_active = 1 AND deleted_at IS NULL AND id != ?1",
            [exclude_id.unwrap_or(-1)],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n as u64)
        .map_err(storage)
    }

    fn history_of(&self, id: i64) -> Result<Vec<String>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        history_in(&conn, id)
    }

    fn delete_user(&self, id: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        // Archive, never remove: removing would cascade away the account's sessions and blank who
        // opened, closed or authorised others. The username gets the id appended so it can be used
        // again (it is unique), and the password is cleared so nobody can log in as it.
        conn.execute(
            "UPDATE users SET is_active = 0, password_hash = '', username = username || '~' || id,
                              deleted_at = datetime('now', 'localtime'), updated_at = datetime('now', 'localtime')
             WHERE id = ?1 AND deleted_at IS NULL",
            [id],
        )
        .map(|n| n > 0)
        .map_err(storage)
    }
}

/// Everything in the users database that points at this account. Found from the schema (every
/// foreign key to `users`), so the cash-log, paid-out and drawer tables the Python app adds are
/// covered without naming them here.
fn history_in(conn: &Connection, id: i64) -> Result<Vec<String>, StorageError> {
    let tables: Vec<String> = {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").map_err(storage)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(storage)?.collect::<Result<Vec<String>, _>>().map_err(storage)?;
        rows
    };
    let mut found: Vec<String> = Vec::new();
    for table in tables.iter().filter(|t| t.as_str() != "users") {
        let columns: Vec<String> = {
            let mut stmt = conn.prepare(&format!("PRAGMA foreign_key_list(\"{table}\")")).map_err(storage)?;
            // columns: id, seq, table, from, to, on_update, on_delete, match
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
                .map_err(storage)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage)?;
            rows.into_iter().filter(|(to, _)| to == "users").map(|(_, from)| from).collect()
        };
        for col in columns {
            let used: Option<i64> = conn.query_row(&format!("SELECT 1 FROM \"{table}\" WHERE \"{col}\" = ?1 LIMIT 1"), [id], |r| r.get(0)).optional().map_err(storage)?;
            if used.is_some() {
                let label = match table.as_str() {
                    "sessions" => "cashier sessions".to_string(),
                    "session_cash_log" => "cash float and count changes".to_string(),
                    "session_paid_outs" => "paid-outs and safe drops".to_string(),
                    "drawer_opens" => "no-sale drawer opens".to_string(),
                    other => other.replace('_', " "),
                };
                if !found.contains(&label) {
                    found.push(label);
                }
            }
        }
    }
    Ok(found)
}

/// A taken username is the one mistake a person can make here, so say it plainly.
fn user_error(e: rusqlite::Error) -> StorageError {
    if e.to_string().contains("UNIQUE constraint failed: users.username") {
        return StorageError("That username is already taken.".to_string());
    }
    storage(e)
}

fn cents(dollars: f64) -> i64 {
    (dollars * 100.0).round() as i64
}

impl DrawerRepository for UsersDb {
    fn shift_state(&self, session_id: i64) -> Result<Shift, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT status, float_amount, float_confirmed_at FROM sessions WHERE id = ?1", [session_id], |r| {
            Ok(Shift { open: r.get::<_, String>(0)? == "open", float: r.get::<_, Option<f64>>(1)?.map(cents), float_confirmed: r.get::<_, Option<String>>(2)?.is_some() })
        })
        .map_err(storage)
    }

    fn confirm_float(&self, session_id: i64) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute("UPDATE sessions SET float_confirmed_at = datetime('now', 'localtime') WHERE id = ?1 AND float_confirmed_at IS NULL", [session_id]).map_err(storage)?;
        Ok(())
    }

    fn set_float(&self, session_id: i64, amount: i64, by: i64) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        tx.execute(
            "INSERT INTO session_cash_log (session_id, kind, old_value, new_value, changed_by)
             SELECT id, 'float', float_amount, ?2, ?3 FROM sessions WHERE id = ?1 AND status = 'open' AND float_amount IS NOT ?2",
            params![session_id, amount as f64 / 100.0, by],
        )
        .map_err(storage)?;
        tx.execute(
            "UPDATE sessions SET float_amount = ?2, float_confirmed_at = datetime('now', 'localtime') WHERE id = ?1 AND status = 'open'",
            params![session_id, amount as f64 / 100.0],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    fn close_shift(&self, session_id: i64, total_sales: i64, by: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let n = conn
            .execute(
                "UPDATE sessions SET status = 'closed', closed_at = datetime('now', 'localtime'), total_sales = ?2, closed_by = ?3 WHERE id = ?1 AND status = 'open'",
                params![session_id, total_sales as f64 / 100.0, by],
            )
            .map_err(storage)?;
        Ok(n > 0)
    }

    fn set_cashier_count(&self, session_id: i64, amount: i64, cashier: i64) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        let n = tx
            .execute(
                "UPDATE sessions SET cashier_count = ?2, cashier_counted_at = datetime('now', 'localtime')
                 WHERE id = ?1 AND user_id = ?3 AND status = 'closed' AND cashier_count IS NULL AND counted_cash IS NULL",
                params![session_id, amount as f64 / 100.0, cashier],
            )
            .map_err(storage)?;
        if n == 0 {
            return Err(StorageError("This shift has already been counted.".into()));
        }
        tx.execute(
            "INSERT INTO session_cash_log (session_id, kind, new_value, changed_by, note) VALUES (?1, 'count', ?2, ?3, 'Cashier''s count')",
            params![session_id, amount as f64 / 100.0, cashier],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    fn set_count(&self, session_id: i64, amount: i64, by: i64) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        tx.execute(
            "INSERT INTO session_cash_log (session_id, kind, old_value, new_value, changed_by)
             SELECT id, 'count', counted_cash, ?2, ?3 FROM sessions WHERE id = ?1 AND status = 'closed'",
            params![session_id, amount as f64 / 100.0, by],
        )
        .map_err(storage)?;
        tx.execute(
            "UPDATE sessions SET counted_cash = ?2, counted_by = ?3, counted_at = datetime('now', 'localtime') WHERE id = ?1 AND status = 'closed'",
            params![session_id, amount as f64 / 100.0, by],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    fn cash_removed(&self, session_id: i64) -> Result<(i64, i64), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row(
            "SELECT COALESCE(SUM(CASE kind WHEN 'paid_out' THEN amount END), 0), COALESCE(SUM(CASE kind WHEN 'safe_drop' THEN amount END), 0)
             FROM session_paid_outs WHERE session_id = ?1 AND voided_at IS NULL",
            [session_id],
            |r| Ok((cents(r.get(0)?), cents(r.get(1)?))),
        )
        .map_err(storage)
    }
}

impl SessionRepository for UsersDb {
    fn has_open_session(&self, user_id: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row(
            "SELECT 1 FROM sessions WHERE user_id = ?1 AND status = 'open' LIMIT 1",
            params![user_id],
            |_| Ok(()),
        )
        .optional()
        .map(|o| o.is_some())
        .map_err(storage)
    }
}

// ───────────────────────────── config.db ─────────────────────────────

const CONFIG_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS business (
    id              INTEGER PRIMARY KEY CHECK(id = 1),
    name            TEXT    NOT NULL DEFAULT 'My Business',
    address         TEXT    NOT NULL DEFAULT '',
    phone           TEXT    NOT NULL DEFAULT '',
    email           TEXT    NOT NULL DEFAULT '',
    tax_id          TEXT    NOT NULL DEFAULT '',
    receipt_footer  TEXT    NOT NULL DEFAULT 'Thank you for your business!',
    logo_path       TEXT    DEFAULT NULL
);
CREATE TABLE IF NOT EXISTS settings (
    key     TEXT PRIMARY KEY,
    value   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS quick_keys (
    slot        INTEGER PRIMARY KEY,   -- 1-8 (F1 = 1 ... F8 = 8)
    product_id  INTEGER DEFAULT NULL   -- soft reference to products.db, looked up live
);
INSERT OR IGNORE INTO business (id) VALUES (1);
INSERT OR IGNORE INTO quick_keys (slot) VALUES (1), (2), (3), (4), (5), (6), (7), (8);
";

pub struct ConfigDb {
    conn: Mutex<Connection>,
}

impl ConfigDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::init(Connection::open(path).map_err(storage)?)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::init(Connection::open_in_memory().map_err(storage)?)
    }

    fn init(conn: Connection) -> Result<Self, StorageError> {
        configure(&conn)?;
        conn.execute_batch(CONFIG_SCHEMA).map_err(storage)?;
        Ok(Self { conn: Mutex::new(conn) })
    }
}

impl pos_core::QuickKeyRepository for ConfigDb {
    fn quick_key_ids(&self) -> Result<Vec<Option<i64>>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        let mut stmt = conn
            .prepare("SELECT slot, product_id FROM quick_keys WHERE slot BETWEEN 1 AND ?1 ORDER BY slot")
            .map_err(storage)?;
        let mut ids = vec![None; pos_core::QUICK_KEY_SLOTS];
        let rows = stmt
            .query_map([pos_core::QUICK_KEY_SLOTS as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)))
            .map_err(storage)?;
        for row in rows {
            let (slot, product) = row.map_err(storage)?;
            ids[(slot - 1) as usize] = product;
        }
        Ok(ids)
    }

    fn save_quick_key_ids(&self, ids: &[Option<i64>]) -> Result<(), StorageError> {
        if ids.len() != pos_core::QUICK_KEY_SLOTS {
            return Err(StorageError(format!("expected {} quick keys, got {}", pos_core::QUICK_KEY_SLOTS, ids.len())));
        }
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        for (i, id) in ids.iter().enumerate() {
            tx.execute("UPDATE quick_keys SET product_id = ?1 WHERE slot = ?2", params![id, (i + 1) as i64]).map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }
}

impl ConfigRepository for ConfigDb {
    fn get(&self, key: &str) -> Result<Option<String>, StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .map_err(storage)
    }

    fn set(&self, key: &str, value: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(storage)?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(storage)?;
        Ok(())
    }

    fn set_many(&self, pairs: &[(String, String)]) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        for (k, v) in pairs {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }

    fn business(&self) -> Result<Business, StorageError> {
        let name: Option<String> = {
            let conn = self.conn.lock().map_err(storage)?;
            conn.query_row("SELECT name FROM business WHERE id = 1", [], |r| r.get(0))
                .optional()
                .map_err(storage)?
        };
        let subtitle = self.get("business_subtitle")?.unwrap_or_default();
        Ok(Business { name: name.unwrap_or_default(), subtitle })
    }

    fn business_details(&self) -> Result<pos_core::BusinessDetails, StorageError> {
        let subtitle = self.get("business_subtitle")?.unwrap_or_default();
        let conn = self.conn.lock().map_err(storage)?;
        let row = conn
            .query_row("SELECT name, address, phone, email, tax_id, receipt_footer FROM business WHERE id = 1", [], |r| {
                Ok(pos_core::BusinessDetails {
                    name: r.get(0)?,
                    subtitle: String::new(),
                    address: r.get(1)?,
                    phone: r.get(2)?,
                    email: r.get(3)?,
                    tax_id: r.get(4)?,
                    receipt_footer: r.get(5)?,
                })
            })
            .optional()
            .map_err(storage)?;
        Ok(pos_core::BusinessDetails { subtitle, ..row.unwrap_or_default() })
    }

    fn save_business_details(&self, d: &pos_core::BusinessDetails) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        tx.execute("INSERT OR IGNORE INTO business (id) VALUES (1)", []).map_err(storage)?;
        tx.execute(
            "UPDATE business SET name = ?1, address = ?2, phone = ?3, email = ?4, tax_id = ?5, receipt_footer = ?6 WHERE id = 1",
            params![d.name, d.address, d.phone, d.email, d.tax_id, d.receipt_footer],
        )
        .map_err(storage)?;
        // the second line lives in settings, not in the business table (as in Python)
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('business_subtitle', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&d.subtitle],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    fn apply_setup(
        &self,
        business: &BusinessInfo,
        settings: &[(String, String)],
    ) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(storage)?;
        let tx = conn.transaction().map_err(storage)?;
        // Empty fields keep their current value (the Python wizard skips blank fields too).
        tx.execute(
            "UPDATE business SET
                name           = COALESCE(NULLIF(?1, ''), name),
                address        = COALESCE(NULLIF(?2, ''), address),
                phone          = COALESCE(NULLIF(?3, ''), phone),
                email          = COALESCE(NULLIF(?4, ''), email),
                tax_id         = COALESCE(NULLIF(?5, ''), tax_id),
                receipt_footer = COALESCE(NULLIF(?6, ''), receipt_footer)
             WHERE id = 1",
            params![
                business.name,
                business.address,
                business.phone,
                business.email,
                business.tax_id,
                business.receipt_footer
            ],
        )
        .map_err(storage)?;
        for (k, v) in settings {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn business_details_save_exactly_what_is_given_including_blank_fields() {
        use pos_core::BusinessDetails;
        let db = ConfigDb::open_in_memory().unwrap();
        let full = BusinessDetails {
            name: "JOHN'S\nSUPERMARKET".into(),
            subtitle: "PORTMORE BRANCH".into(),
            address: "12 MAIN STREET\nPORTMORE".into(),
            phone: "876-555-0100".into(),
            email: "me@shop.com".into(),
            tax_id: "ABC123".into(),
            receipt_footer: "THANKS!".into(),
        };
        db.save_business_details(&full).unwrap();
        assert_eq!(db.business_details().unwrap(), full);
        assert_eq!(db.business().unwrap().subtitle, "PORTMORE BRANCH");
        // the page can clear a field (unlike the first-run wizard, which keeps what is there)
        let cleared = BusinessDetails { phone: String::new(), email: String::new(), subtitle: String::new(), ..full.clone() };
        db.save_business_details(&cleared).unwrap();
        assert_eq!(db.business_details().unwrap(), cleared);
        assert_eq!(db.get_float("nothing here", 1.5).unwrap(), 1.5);
        db.set("some number", "0.165").unwrap();
        assert_eq!(db.get_float("some number", 0.0).unwrap(), 0.165);
        db.set("some number", "abc").unwrap();
        assert_eq!(db.get_float("some number", 2.0).unwrap(), 2.0);
    }

    #[test]
    fn users_are_added_edited_listed_and_deleted_with_the_manager_count_kept() {
        use pos_core::{Role, UserAdminRepository, UserEdit};
        let db = UsersDb::open_in_memory().unwrap();
        let m = db.add_user(" omar brown ", " obrown ", "HASH-M", Role::Manager, true).unwrap();
        let c = db.add_user("jane smith", "jane", "HASH-C", Role::Cashier, true).unwrap();
        let s = db.add_user("ana smith", "ana", "HASH-S", Role::Supervisor, false).unwrap();
        // stored upper case; listed by role then name
        let all = db.list_users().unwrap();
        assert_eq!(all.iter().map(|u| (u.username.as_str(), u.role, u.is_active)).collect::<Vec<_>>(), [("JANE", Role::Cashier, true), ("OBROWN", Role::Manager, true), ("ANA", Role::Supervisor, false)]);
        assert_eq!(db.get_user(m).unwrap().unwrap().full_name, "OMAR BROWN");
        // the username is unique in any letter case, and the message says so
        assert_eq!(db.add_user("x", "Jane", "H", Role::Cashier, true).unwrap_err().to_string(), "That username is already taken.");
        let clash = UserEdit { full_name: "JANE".into(), username: "ana".into(), password_hash: None, role: Role::Cashier, is_active: true };
        assert_eq!(db.update_user(c, &clash).unwrap_err().to_string(), "That username is already taken.");
        // an edit without a password leaves the stored hash alone; with one it replaces it
        let keep = UserEdit { full_name: "jane q smith".into(), username: "jane".into(), password_hash: None, role: Role::Supervisor, is_active: true };
        assert!(db.update_user(c, &keep).unwrap());
        let rec = pos_core::UserRepository::find_by_username(&db, "jane").unwrap().unwrap();
        assert_eq!((rec.password_hash.as_str(), rec.user.role, rec.user.full_name.as_str()), ("HASH-C", Role::Supervisor, "JANE Q SMITH"));
        assert!(db.update_user(c, &UserEdit { password_hash: Some("NEW".into()), ..keep.clone() }).unwrap());
        assert_eq!(pos_core::UserRepository::find_by_username(&db, "JANE").unwrap().unwrap().password_hash, "NEW");
        // the manager count leaves one account out, and only counts active managers
        assert_eq!(db.count_active_managers(None).unwrap(), 1);
        assert_eq!(db.count_active_managers(Some(m)).unwrap(), 0);
        let m2 = db.add_user("second", "second", "H", Role::Manager, false).unwrap();
        assert_eq!(db.count_active_managers(Some(m)).unwrap(), 0, "an inactive manager does not count");
        assert!(pos_core::is_only_active_manager(&db, &db.get_user(m).unwrap().unwrap()).unwrap());
        assert!(!pos_core::is_only_active_manager(&db, &db.get_user(m2).unwrap().unwrap()).unwrap(), "an inactive account is never 'the only active manager'");
        // delete
        assert!(db.delete_user(s).unwrap());
        assert!(!db.delete_user(s).unwrap());
        assert!(db.get_user(s).unwrap().is_none());
    }

    #[test]
    fn deleting_an_account_archives_it_so_every_history_stays_readable() {
        use pos_core::{Role, UserAdminRepository, UserRepository};
        let db = UsersDb::open_in_memory().unwrap();
        let sup = db.add_user("sue supervisor", "sue", "H", Role::Supervisor, true).unwrap();
        let cashier = db.add_user("cara cashier", "cara", "HASH", Role::Cashier, true).unwrap();
        db.with_conn(|c| {
            // the Python app's extra tables (the Rust app does not create them yet)
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS session_paid_outs (id INTEGER PRIMARY KEY, session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                     amount REAL, recorded_by INTEGER REFERENCES users(id) ON DELETE SET NULL);",
            )
            .unwrap();
            c.execute("INSERT INTO sessions (user_id, opened_by, closed_by, status, total_sales) VALUES (?1, ?2, ?2, 'closed', 1250.0)", [cashier, sup]).unwrap();
            c.execute("INSERT INTO session_paid_outs (session_id, amount, reason, recorded_by) VALUES (1, 20.0, 'ice', ?1)", [sup]).unwrap();
        });
        assert_eq!(db.history_of(cashier).unwrap(), ["cashier sessions"]);
        assert_eq!(db.history_of(sup).unwrap(), ["cashier sessions", "paid-outs and safe drops"]);

        // delete the supervisor, then the cashier: nothing in the history changes
        assert!(db.delete_user(sup).unwrap());
        assert!(db.delete_user(cashier).unwrap());
        assert!(!db.delete_user(cashier).unwrap(), "a second delete does nothing");
        let rows: (i64, Option<i64>, Option<i64>, f64) = db.with_conn(|c| c.query_row("SELECT user_id, opened_by, closed_by, total_sales FROM sessions", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap());
        assert_eq!(rows, (cashier, Some(sup), Some(sup), 1250.0), "the session and who opened and closed it are all still there");
        assert_eq!(db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM session_paid_outs", [], |r| r.get::<_, i64>(0)).unwrap()), 1);
        // names stay readable wherever a history shows them
        assert_eq!(pos_core::UserRepository::full_names(&db, &[sup, cashier]).unwrap(), [(sup, "SUE SUPERVISOR".to_string()), (cashier, "CARA CASHIER".to_string())]);
        // gone from the list, not countable as a manager, and no way to log in
        assert!(db.list_users().unwrap().is_empty());
        assert!(db.get_user(cashier).unwrap().is_none());
        let rec = db.find_by_username("CARA~2").unwrap().unwrap();
        assert!(!rec.user.is_active && rec.password_hash.is_empty() && !pos_core::verify_password("HASH", &rec.password_hash));
        assert!(db.find_by_username("cara").unwrap().is_none(), "the real username is free");
        // so the username can be used again by someone new, who has none of the old history
        let new = db.add_user("new cara", "cara", "H2", Role::Cashier, true).unwrap();
        assert_ne!(new, cashier);
        assert!(db.history_of(new).unwrap().is_empty());
        assert_eq!(db.list_users().unwrap().len(), 1);
        // an archived manager no longer counts as one
        let m = db.add_user("m", "m", "H", Role::Manager, true).unwrap();
        assert_eq!(db.count_active_managers(None).unwrap(), 1);
        db.delete_user(m).unwrap();
        assert_eq!(db.count_active_managers(None).unwrap(), 0);
    }

    #[test]
    fn an_existing_users_database_without_the_archive_column_is_upgraded_on_open() {
        let dir = std::env::temp_dir().join(format!("posrs-users-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.db");
        let _ = std::fs::remove_file(&path);
        // a users.db as the Python app made it: no deleted_at
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(USERS_SCHEMA).unwrap();
            c.execute("INSERT INTO users (full_name, username, password_hash, role) VALUES ('OLD', 'OLD', 'salt:hash', 'cashier')", []).unwrap();
        }
        let db = UsersDb::open(&path).unwrap();
        use pos_core::UserAdminRepository;
        assert_eq!(db.list_users().unwrap().len(), 1);
        assert!(db.delete_user(1).unwrap());
        assert!(db.list_users().unwrap().is_empty());
        drop(db);
        UsersDb::open(&path).unwrap(); // opening again does not try to add the column twice
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn stock_settings_round_trip_and_read_what_python_wrote() {
        use pos_core::StockSettings;
        let db = ConfigDb::open_in_memory().unwrap();
        // nothing stored yet: the Python defaults
        assert_eq!(StockSettings::load(&db).unwrap(), StockSettings { tracking: false, low_warning: false, threshold: 5 });
        let s = StockSettings { tracking: true, low_warning: true, threshold: 12 };
        s.save(&db).unwrap();
        assert_eq!(StockSettings::load(&db).unwrap(), s);
        assert_eq!(db.get("stock_tracking").unwrap().as_deref(), Some("1"));
        assert_eq!(db.get("low_stock_threshold").unwrap().as_deref(), Some("12"));
        // saving again replaces, never duplicates
        StockSettings { tracking: false, ..s }.save(&db).unwrap();
        assert_eq!(db.get("stock_tracking").unwrap().as_deref(), Some("0"));
        // a threshold the page cannot show is shown as the nearest one it can
        for (stored, shown) in [("0", 1), ("5000", 999), ("abc", 5)] {
            db.set("low_stock_threshold", stored).unwrap();
            assert_eq!(StockSettings::load(&db).unwrap().threshold, shown, "stored {stored:?}");
        }
    }
    use super::*;
    use pos_core::{auth::legacy_password_hash, check_session_gate, new_password_hash, AuthError, AuthService};
    use std::sync::Arc;

    #[test]
    fn logs_in_with_both_hash_formats() {
        let db = Arc::new(UsersDb::open_in_memory().unwrap());
        db.insert_user("Jay", "jay", &new_password_hash("secret").unwrap(), Role::Manager).unwrap();
        db.insert_user("Old", "old", &legacy_password_hash("pin1", "abcd"), Role::Cashier).unwrap();

        let svc = AuthService::new(db.clone()).unwrap();
        assert_eq!(svc.login("JAY", "Secret").unwrap().role, Role::Manager);
        assert_eq!(svc.login("old", "PIN1").unwrap().role, Role::Cashier);
        assert!(svc.login("jay", "wrong").is_err());
        assert_eq!(db.user_count().unwrap(), 2);
    }

    #[test]
    fn session_gate_only_blocks_cashiers_without_an_open_session() {
        let users = Arc::new(UsersDb::open_in_memory().unwrap());
        let config = ConfigDb::open_in_memory().unwrap();
        let cashier_id = users.insert_user("C", "c", "x:y", Role::Cashier).unwrap();
        let mgr_id = users.insert_user("M", "m", "x:y", Role::Manager).unwrap();
        let svc = AuthService::new(users.clone()).unwrap();
        let find = |name: &str| users.find_by_username(name).unwrap().unwrap().user;
        let (cashier, manager) = (find("C"), find("M"));
        assert_eq!((cashier.id, manager.id), (cashier_id, mgr_id));
        let _ = svc;

        // gate off (default): everyone gets in
        assert!(check_session_gate(&config, &*users, &cashier).is_ok());

        config.set("session_gate", "1").unwrap();
        assert!(matches!(check_session_gate(&config, &*users, &cashier), Err(AuthError::NoActiveSession)));
        assert!(check_session_gate(&config, &*users, &manager).is_ok());

        users.open_session(cashier_id).unwrap();
        assert!(check_session_gate(&config, &*users, &cashier).is_ok());
    }

    #[test]
    fn config_defaults_and_settings() {
        let config = ConfigDb::open_in_memory().unwrap();
        assert_eq!(config.business().unwrap().name, "My Business");
        assert_eq!(config.get_int("ui_scale_pct", 100).unwrap(), 100);
        config.set("ui_scale_pct", "120").unwrap();
        config.set("ui_scale_pct", "130").unwrap();
        assert_eq!(config.get_int("ui_scale_pct", 100).unwrap(), 130);
    }

    #[test]
    fn first_run_setup_creates_everything_and_only_runs_once() {
        use pos_core::{needs_setup, run_setup, SetupData, SetupError};
        let users = Arc::new(UsersDb::open_in_memory().unwrap());
        let config = ConfigDb::open_in_memory().unwrap();
        assert!(needs_setup(&*users).unwrap());

        let mut data = SetupData::default();
        data.business.name = "john's\nsupermarket".into();
        data.business.address = "12 main st\nkingston".into();
        data.business.email = "Info@Shop.com".into();
        data.terminal_id = "t01".into();
        data.currency_symbol = "J$".into();
        data.gct_rate_pct = 16.5;
        data.manager_full_name = "john smith".into();
        data.manager_username = "boss".into();
        data.manager_password = "pw1234".into();
        data.receipt_printer_name = "EPSON TM-U220".into();
        data.receipt_copies = 2;
        run_setup(&config, &*users, &data).unwrap();

        assert!(!needs_setup(&*users).unwrap());
        assert_eq!(config.business().unwrap().name, "JOHN'S\nSUPERMARKET");
        assert_eq!(config.get("terminal_id").unwrap().as_deref(), Some("T01"));
        assert_eq!(config.get("currency_symbol").unwrap().as_deref(), Some("J$"));
        assert_eq!(config.get("gct_rate").unwrap().as_deref(), Some("0.165"));
        assert_eq!(config.get("gct_enabled").unwrap().as_deref(), Some("1"));
        assert_eq!(config.get("receipt_copies").unwrap().as_deref(), Some("2"));
        assert_eq!(config.get("receipt_printer_name").unwrap().as_deref(), Some("EPSON TM-U220"));

        // the new manager can log in (case-insensitive) and has the manager role
        let svc = AuthService::new(users.clone()).unwrap();
        let u = svc.login("BOSS", "PW1234").unwrap();
        assert_eq!((u.role, u.full_name.as_str()), (Role::Manager, "JOHN SMITH"));

        // second run is refused and changes nothing
        data.business.name = "other".into();
        assert!(matches!(run_setup(&config, &*users, &data), Err(SetupError::AlreadySetUp)));
        assert_eq!(config.business().unwrap().name, "JOHN'S\nSUPERMARKET");
    }

    #[test]
    fn invalid_setup_writes_nothing() {
        use pos_core::{run_setup, SetupData};
        let users = UsersDb::open_in_memory().unwrap();
        let config = ConfigDb::open_in_memory().unwrap();
        let mut data = SetupData::default();
        data.terminal_id = "T01".into();
        data.manager_full_name = "J".into();
        data.manager_username = "j".into();
        data.manager_password = "pw1234".into();
        // business name missing
        assert!(run_setup(&config, &users, &data).is_err());
        assert_eq!(config.get("terminal_id").unwrap(), None);
        assert_eq!(users.user_count().unwrap(), 0);
    }

    #[test]
    fn quick_keys_start_empty_and_round_trip() {
        use pos_core::QuickKeyRepository;
        let config = ConfigDb::open_in_memory().unwrap();
        assert_eq!(config.quick_key_ids().unwrap(), vec![None; 8], "F1 to F8, all empty on a new install");
        let ids = [Some(5), None, Some(9), None, None, Some(5), None, Some(1)];
        config.save_quick_key_ids(&ids).unwrap();
        assert_eq!(config.quick_key_ids().unwrap(), ids, "the same product may sit on two keys");
        config.save_quick_key_ids(&[None; 8]).unwrap();
        assert_eq!(config.quick_key_ids().unwrap(), vec![None; 8], "clearing works");
        // all or nothing: a wrong count is refused and changes nothing
        config.save_quick_key_ids(&ids).unwrap();
        assert!(config.save_quick_key_ids(&[Some(1)]).is_err());
        assert!(config.save_quick_key_ids(&[None; 9]).is_err());
        assert_eq!(config.quick_key_ids().unwrap(), ids);
    }

    #[test]
    fn an_existing_python_config_keeps_its_quick_keys() {
        use pos_core::QuickKeyRepository;
        let path = std::env::temp_dir().join(format!("merchantpos-qk-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            // what the Python app wrote: the same table, F1 and F8 assigned
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE quick_keys (slot INTEGER PRIMARY KEY, product_id INTEGER DEFAULT NULL);
                 INSERT INTO quick_keys (slot, product_id) VALUES (1, 42), (2, NULL), (3, NULL), (4, NULL), (5, NULL), (6, NULL), (7, NULL), (8, 7);",
            )
            .unwrap();
        }
        let config = ConfigDb::open(&path).unwrap();
        assert_eq!(config.quick_key_ids().unwrap(), [Some(42), None, None, None, None, None, None, Some(7)]);
        let _ = std::fs::remove_file(&path);
    }
}
