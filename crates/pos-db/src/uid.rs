//! A permanent ID for every sale, refund/void and shift, unique across tills. Row numbers only
//! count within one database; a server database needs something two tills can't both produce, so
//! that a record sent twice is stored once.

use rusqlite::Connection;

/// Gives `table` a `uid` (32 random hex digits). Rows already there are numbered now; a trigger
/// numbers new ones, so no way of inserting can miss it. Safe to run at every start.
pub(crate) fn unique_ids(conn: &Connection, table: &str) -> rusqlite::Result<()> {
    if conn.prepare(&format!("SELECT uid FROM {table} LIMIT 0")).is_err() {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN uid TEXT DEFAULT NULL"), [])?;
    }
    conn.execute_batch(&format!(
        "UPDATE {table} SET uid = lower(hex(randomblob(16))) WHERE uid IS NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_{table}_uid ON {table}(uid);
         CREATE TRIGGER IF NOT EXISTS {table}_uid AFTER INSERT ON {table} WHEN NEW.uid IS NULL
         BEGIN
             UPDATE {table} SET uid = lower(hex(randomblob(16))) WHERE rowid = NEW.rowid;
         END;"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(c: &Connection) -> Vec<String> {
        let mut s = c.prepare("SELECT uid FROM sales ORDER BY id").unwrap();
        let rows = s.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        rows
    }

    #[test]
    fn old_and_new_rows_get_their_own_id_and_keep_it() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE sales (id INTEGER PRIMARY KEY, what TEXT); INSERT INTO sales (what) VALUES ('a'), ('b');").unwrap();
        unique_ids(&c, "sales").unwrap();
        c.execute("INSERT INTO sales (what) VALUES ('c')", []).unwrap();
        let first = ids(&c);
        assert!(first.iter().all(|u| u.len() == 32 && u.bytes().all(|b| b.is_ascii_hexdigit())), "{first:?}");
        assert!(first[0] != first[1] && first[1] != first[2]);
        unique_ids(&c, "sales").unwrap();
        assert_eq!(ids(&c), first, "a restart renumbers nothing");
        // one that arrives with its ID keeps it, and the same ID can't be stored twice
        c.execute("INSERT INTO sales (what, uid) VALUES ('d', 'from-another-till')", []).unwrap();
        assert_eq!(ids(&c)[3], "from-another-till");
        assert!(c.execute("INSERT INTO sales (what, uid) VALUES ('d', 'from-another-till')", []).is_err());
    }
}
