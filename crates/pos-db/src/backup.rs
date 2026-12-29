//! Backups, a port of Python's `core/backup.py`. Both apps write the same files, so either can
//! check or restore the other's.
//!
//! A backup is one zip holding a consistent snapshot of the four databases (SQLite's online backup,
//! safe while a till is selling), optionally receipts/ and labels/, and a manifest with SHA-256
//! checksums. It is verified after writing and each copy is checked against the original. Settings
//! and history are JSON files in `<home>/backup/`, not in the databases, so restoring an old backup
//! cannot roll back the folder list or erase the history.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Mutex, TryLockError},
    time::Duration,
};

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use rusqlite::{backup::Backup, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

const FORMAT: i64 = 1;
/// The program version written into a backup, and the newest a restore accepts.
const APP_VERSION: &str = "1.0.0";
/// Sales are copied first: they point at products and users, never the other way round.
const DBS: [&str; 4] = ["checkout", "products", "users", "config"];
const LOG_LIMIT: usize = 200;

/// One backup or restore at a time.
static RUNNING: Mutex<()> = Mutex::new(());

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Destination {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub path: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub include_files: bool,
    pub daily_enabled: bool,
    /// "HH:MM"
    pub daily_time: String,
    pub on_manager_logout: bool,
    /// Rust only: when a shift is closed (Python drops the key when it saves).
    pub on_shift_close: bool,
    /// Used by the Python app's import; kept so saving here doesn't lose it.
    pub before_import: bool,
    pub keep_daily: u32,
    pub keep_weekly: u32,
    pub keep_special: u32,
    pub destinations: Vec<Destination>,
}

/// `Documents/MerchantPOS Backups`, so backups work before anything is set up.
fn default_folder() -> PathBuf {
    let documents = std::env::var_os("XDG_DOCUMENTS_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
        home.join("Documents")
    });
    documents.join("MerchantPOS Backups")
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            include_files: true,
            daily_enabled: true,
            daily_time: "21:00".into(),
            on_manager_logout: true,
            on_shift_close: true,
            before_import: true,
            keep_daily: 14,
            keep_weekly: 4,
            keep_special: 5,
            destinations: vec![Destination { id: "local".into(), label: "This computer".into(), path: default_folder().to_string_lossy().into_owned(), enabled: true }],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Copy {
    pub label: String,
    pub path: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// One line of the history.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// "2026-12-27T21:00:00"
    pub ts: String,
    pub kind: String,
    pub ok: bool,
    pub skipped: bool,
    pub fingerprint: Option<String>,
    pub file: Option<String>,
    pub size: Option<u64>,
    pub destinations: Vec<Copy>,
    pub error: Option<String>,
}

impl Entry {
    pub fn copies_made(&self) -> usize {
        self.destinations.iter().filter(|d| d.ok).count()
    }
}

/// Where everything lives, under the program's home folder.
#[derive(Debug, Clone)]
pub struct Backups {
    home: PathBuf,
}

fn say(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let part = path.with_extension("json.tmp");
    fs::write(&part, serde_json::to_string_pretty(value)?)?;
    fs::rename(part, path)
}

fn hash(mut from: impl Read, mut also: Option<&mut File>) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut chunk = vec![0; 1 << 16];
    loop {
        let n = from.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        h.update(&chunk[..n]);
        if let Some(f) = also.as_deref_mut() {
            f.write_all(&chunk[..n])?;
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Copies `from` into `to` a chunk at a time and returns what it copied: its SHA-256 and length.
fn stream(mut from: impl Read, to: &mut impl Write) -> io::Result<(String, u64)> {
    let mut h = Sha256::new();
    let mut chunk = vec![0; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = from.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        h.update(&chunk[..n]);
        to.write_all(&chunk[..n])?;
        size += n as u64;
    }
    Ok((h.finalize().iter().map(|b| format!("{b:02x}")).collect(), size))
}

fn file_hash(path: &Path) -> io::Result<String> {
    hash(File::open(path)?, None)
}

fn sound(db: &Path) -> bool {
    Connection::open(db)
        .and_then(|c| c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)))
        .is_ok_and(|answer| answer == "ok")
}

/// Copies one database over another, page by page, with other connections still open on both.
fn copy_database(from: &Path, to: &mut Connection) -> Result<(), String> {
    let source = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(say)?;
    source.busy_timeout(Duration::from_secs(30)).map_err(say)?;
    let copy = Backup::new(&source, to).map_err(say)?;
    // everything in one step; busy databases are tried again
    copy.run_to_completion(i32::MAX, Duration::from_millis(50), None).map_err(say)
}

/// A scratch folder that goes away again.
struct Scratch(PathBuf);

impl Scratch {
    fn new(what: &str) -> io::Result<Scratch> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("mpos-{what}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn files_under(folder: &Path, prefix: &str, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        match entry.file_type() {
            Ok(t) if t.is_dir() => files_under(&entry.path(), &name, out),
            Ok(t) if t.is_file() => out.push((entry.path(), name)),
            _ => {}
        }
    }
}

/// Checks a backup end to end and returns its manifest.
pub fn verify(path: &Path) -> Result<Value, String> {
    let file = File::open(path).map_err(|e| format!("Could not read the backup: {e}"))?;
    let mut zip = ZipArchive::new(file).map_err(|_| "The file is not a valid zip archive.".to_string())?;
    let manifest: Value = {
        let entry = zip.by_name("manifest.json").map_err(|_| "This is not a Merchant POS backup (no manifest).")?;
        serde_json::from_reader(entry).map_err(|_| "This is not a Merchant POS backup (no manifest).")?
    };
    if manifest["format"].as_i64().unwrap_or(0) > FORMAT {
        return Err("This backup was made by a newer version of the program.".into());
    }
    let files = manifest["files"].as_object().ok_or("The backup lists no files.")?;
    if let Some(missing) = DBS.iter().find(|db| !files.contains_key(&format!("databases/{db}.db"))) {
        return Err(format!("The backup does not contain {missing}.db."));
    }
    let scratch = Scratch::new("verify").map_err(say)?;
    for (name, meta) in files {
        let entry = zip.by_name(name).map_err(|_| format!("{name} is missing; the backup is damaged."))?;
        let database = DBS.iter().find(|db| *name == format!("databases/{db}.db")).map(|db| scratch.0.join(format!("{db}.db")));
        let mut out = database.as_ref().map(File::create).transpose().map_err(say)?;
        let found = hash(entry, out.as_mut()).map_err(|_| format!("{name} can't be read; the backup is damaged."))?;
        if Some(found.as_str()) != meta["sha256"].as_str() {
            return Err(format!("Checksum mismatch in {name}; the backup is damaged."));
        }
        drop(out);
        if database.is_some_and(|d| !sound(&d)) {
            return Err(format!("{name} in the backup is corrupt."));
        }
    }
    Ok(manifest)
}

/// (terminal, when, kind) of a `MerchantPOS_<tid>_<date>-<time>_<kind>.zip` name.
fn parse_name(name: &str) -> Option<(&str, NaiveDateTime, &str)> {
    let mut parts = name.strip_prefix("MerchantPOS_")?.strip_suffix(".zip")?.split('_');
    let (tid, ts, kind) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some((tid, NaiveDateTime::parse_from_str(ts, "%Y%m%d-%H%M%S").ok()?, kind))
}

/// Deletes this terminal's surplus backups in one folder: the newest of each recent day, then one
/// per older week; before-import and before-restore copies are counted apart. `protect` (the one
/// just made) and the newest are never deleted. Returns the names deleted.
pub fn prune(folder: &Path, tid: &str, s: &Settings, now: NaiveDateTime, protect: &str) -> Vec<String> {
    let mut mine: Vec<(NaiveDateTime, String, bool)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (owner, ts, kind) = parse_name(&name)?;
            let special = match kind {
                "daily" | "logout" | "manual" | "shift" => false,
                "pre-import" | "pre-restore" => true,
                _ => return None,
            };
            (owner == tid).then_some((ts, name, special))
        })
        .collect();
    mine.sort_by(|a, b| b.cmp(a));

    let mut keep = BTreeSet::from([protect.to_string()]);
    let regular = || mine.iter().filter(|b| !b.2);
    if let Some(newest) = regular().next() {
        keep.insert(newest.1.clone());
    }
    let mut days: Vec<NaiveDate> = Vec::new();
    for b in regular() {
        if !days.contains(&b.0.date()) {
            days.push(b.0.date());
            if days.len() <= s.keep_daily as usize {
                keep.insert(b.1.clone());
            }
        }
    }
    days.truncate(s.keep_daily as usize);
    let mut weeks = Vec::new();
    for b in regular().filter(|b| !days.contains(&b.0.date())) {
        let week = (b.0.iso_week().year(), b.0.iso_week().week());
        if !weeks.contains(&week) {
            weeks.push(week);
            if weeks.len() <= s.keep_weekly as usize {
                keep.insert(b.1.clone());
            }
        }
    }
    for (i, b) in mine.iter().filter(|b| b.2).enumerate() {
        if i < s.keep_special as usize || b.0 > now - chrono::Duration::days(30) {
            keep.insert(b.1.clone());
        }
    }
    mine.into_iter().filter(|b| !keep.contains(&b.1) && fs::remove_file(folder.join(&b.1)).is_ok()).map(|b| b.1).collect()
}

/// Writes and removes a small file there.
pub fn test_folder(folder: &str) -> Result<(), String> {
    let folder = Path::new(folder);
    let probe = folder.join(format!(".mpos-write-test-{}", std::process::id()));
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(&probe, b"ok"))
        .and_then(|()| fs::remove_file(&probe))
        .map_err(|e| format!("Cannot write to this location: {e}"))
}

fn copy_checked(from: &Path, folder: &Path, name: &str) -> Result<(), String> {
    fs::create_dir_all(folder).map_err(say)?;
    let part = folder.join(format!(".{name}.partial"));
    let done = (|| {
        fs::copy(from, &part)?;
        if file_hash(&part)? != file_hash(from)? {
            return Err(io::Error::other("The copy did not match the original (checksum differs)."));
        }
        fs::rename(&part, folder.join(name))
    })();
    let _ = fs::remove_file(&part);
    done.map_err(say)
}

/// What a restore did.
#[derive(Debug)]
pub struct Restored {
    pub safety_backup: String,
    pub files_added: usize,
}

impl Backups {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Backups { home: home.into() }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    fn database(&self, name: &str) -> PathBuf {
        self.home.join("data").join(format!("{name}.db"))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.home.join("backup").join(name)
    }

    pub fn settings(&self) -> Settings {
        let read = fs::read_to_string(self.file("settings.json")).ok();
        let mut s: Settings = read.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        s.destinations.retain(|d| !d.path.is_empty());
        s
    }

    pub fn save_settings(&self, s: &Settings) -> Result<(), String> {
        write_json(&self.file("settings.json"), s).map_err(say)
    }

    /// The history, newest first.
    pub fn log(&self) -> Vec<Entry> {
        let read = fs::read_to_string(self.file("log.json")).ok();
        let mut entries: Vec<Entry> = read.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        entries.reverse();
        entries
    }

    fn remember(&self, entry: &Entry) {
        let mut entries = self.log();
        entries.reverse();
        entries.push(entry.clone());
        let from = entries.len().saturating_sub(LOG_LIMIT);
        if let Err(e) = write_json(&self.file("log.json"), &entries[from..].to_vec()) {
            eprintln!("Could not write the backup history: {e}");
        }
    }

    pub fn last_success(&self) -> Option<Entry> {
        self.log().into_iter().find(|e| e.ok && !e.skipped)
    }

    /// Changes whenever any database file does.
    fn fingerprint(&self) -> String {
        let mut seen = String::new();
        for name in DBS {
            for suffix in ["", "-wal"] {
                let path = self.home.join("data").join(format!("{name}.db{suffix}"));
                let stamp = fs::metadata(path).ok().and_then(|m| {
                    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
                    Some(format!("{}:{}", m.len(), t.as_nanos()))
                });
                seen += &format!("{name}{suffix}:{};", stamp.unwrap_or_else(|| "-".into()));
            }
        }
        hash(seen.as_bytes(), None).unwrap_or_default()
    }

    fn terminal(&self) -> String {
        let tid: Option<String> = Connection::open_with_flags(self.database("config"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| c.query_row("SELECT value FROM settings WHERE key = 'terminal_id'", [], |r| r.get(0)))
            .ok();
        let clean: String = tid.unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
        if clean.is_empty() { "01".into() } else { clean }
    }

    /// A write lock on every database, released when dropped.
    fn hold(&self) -> Result<Vec<Connection>, String> {
        DBS.iter()
            .map(|name| {
                let c = Connection::open(self.database(name)).map_err(say)?;
                c.busy_timeout(Duration::from_secs(15)).map_err(say)?;
                c.execute_batch("BEGIN IMMEDIATE").map_err(|e| format!("{name}.db is busy: {e}"))?;
                Ok(c)
            })
            .collect()
    }

    /// Copies the four databases while they are held against writing, so they agree with each other
    /// (by this or any other till on these files). Reading carries on; a sale waits a moment. Only the
    /// copying happens in here: the lock is let go as this returns, so nothing slow (the integrity
    /// checks, the zip, the copies to the folders) ever holds a sale up.
    fn snapshot(&self, scratch: &Path) -> Result<Vec<(PathBuf, &'static str)>, String> {
        if let Some(name) = DBS.iter().find(|n| !self.database(n).exists()) {
            return Err(format!("{name}.db was not found."));
        }
        let held = self.hold()?;
        let mut copies = Vec::new();
        for name in DBS {
            let copy = scratch.join(format!("{name}.db"));
            let mut to = Connection::open(&copy).map_err(say)?;
            copy_database(&self.database(name), &mut to)?;
            // one self-contained file
            to.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(())).map_err(say)?;
            copies.push((copy, name));
        }
        drop(held);
        Ok(copies)
    }

    fn build(&self, zip_path: &Path, scratch: &Path, kind: &str, tid: &str, include_files: bool, now: NaiveDateTime) -> Result<(), String> {
        let copies = self.snapshot(scratch)?;
        // checked after the databases are free again: on a big database this takes a while
        if let Some((_, name)) = copies.iter().find(|(copy, _)| !sound(copy)) {
            return Err(format!("The copy of {name}.db failed SQLite's integrity check."));
        }
        let mut sources: Vec<(PathBuf, String)> = copies.into_iter().map(|(copy, name)| (copy, format!("databases/{name}.db"))).collect();
        if include_files {
            files_under(&self.home.join("receipts"), "receipts", &mut sources);
            files_under(&self.home.join("labels"), "labels", &mut sources);
        }
        let mut zip = ZipWriter::new(File::create(zip_path).map_err(say)?);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut listed = BTreeMap::new();
        for (path, name) in sources {
            // a receipt that vanishes before it is opened is skipped; a database must be there
            let file = match File::open(&path) {
                Ok(f) => f,
                Err(_) if !name.starts_with("databases/") => continue,
                Err(e) => return Err(say(e)),
            };
            let huge = file.metadata().is_ok_and(|m| m.len() > 3 << 30);
            zip.start_file(name.as_str(), options.large_file(huge)).map_err(say)?;
            // in chunks, so a big database never sits in memory whole
            let (sha256, size) = stream(file, &mut zip).map_err(say)?;
            listed.insert(name, json!({ "sha256": sha256, "size": size }));
        }
        let manifest = json!({
            "format": FORMAT, "app": "Merchant POS Systems", "app_version": APP_VERSION, "terminal": tid,
            "kind": kind, "created": now.format("%Y-%m-%dT%H:%M:%S").to_string(), "files": listed,
        });
        zip.start_file("manifest.json", options).map_err(say)?;
        zip.write_all(manifest.to_string().as_bytes()).map_err(say)?;
        zip.finish().map_err(say)?;
        Ok(())
    }

    /// Makes a backup and copies it to every ticked folder. `kind` is "manual", "daily", "logout"
    /// or "pre-restore". None when another backup is running. An automatic one is skipped when
    /// nothing has changed. The result is also written to the history.
    pub fn create(&self, kind: &str, now: NaiveDateTime) -> Option<Entry> {
        let _one = match RUNNING.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        Some(self.create_locked(kind, now))
    }

    fn create_locked(&self, kind: &str, now: NaiveDateTime) -> Entry {
        let settings = self.settings();
        let mut entry = Entry { ts: now.format("%Y-%m-%dT%H:%M:%S").to_string(), kind: kind.into(), ..Default::default() };
        let made = (|| -> Result<(), String> {
            let folders: Vec<&Destination> = settings.destinations.iter().filter(|d| d.enabled).collect();
            if folders.is_empty() {
                return Err("No backup folder is set up.".into());
            }
            let print = self.fingerprint();
            entry.fingerprint = Some(print.clone());
            if matches!(kind, "daily" | "logout" | "shift") && self.last_success().is_some_and(|l| l.fingerprint == Some(print)) {
                entry.skipped = true;
                entry.ok = true;
                return Ok(());
            }
            let tid = self.terminal();
            let name = format!("MerchantPOS_{tid}_{}_{kind}.zip", now.format("%Y%m%d-%H%M%S"));
            let scratch = Scratch::new("backup").map_err(say)?;
            let zip = scratch.0.join(&name);
            self.build(&zip, &scratch.0, kind, &tid, settings.include_files, now)?;
            verify(&zip)?;
            for d in folders {
                let folder = Path::new(&d.path);
                let mut copy = Copy { label: d.label.clone(), path: d.path.clone(), ok: false, error: None };
                match copy_checked(&zip, folder, &name) {
                    Ok(()) => {
                        copy.ok = true;
                        prune(folder, &tid, &settings, now, &name);
                    }
                    Err(e) => copy.error = Some(e),
                }
                entry.destinations.push(copy);
            }
            entry.size = fs::metadata(&zip).ok().map(|m| m.len());
            entry.file = Some(name);
            entry.ok = entry.copies_made() > 0;
            if !entry.ok {
                return Err("Could not save the backup to any folder.".into());
            }
            Ok(())
        })();
        if let Err(e) = made {
            entry.ok = false;
            entry.error = Some(e);
        }
        // a skipped logout says nothing; a skipped daily tells the schedule today was checked
        if !(entry.skipped && kind != "daily") {
            self.remember(&entry);
        }
        entry
    }

    /// True when today's scheduled backup should run now. A computer that was off at the time runs
    /// it at the next start; after a failure it waits 30 minutes.
    pub fn daily_due(&self, now: NaiveDateTime) -> bool {
        let s = self.settings();
        if !s.daily_enabled || !s.destinations.iter().any(|d| d.enabled) {
            return false;
        }
        let (h, m) = parse_time(&s.daily_time).unwrap_or((21, 0));
        if (now.hour(), now.minute()) < (h, m) {
            return false;
        }
        let day = now.format("%Y-%m-%d").to_string();
        let today: Vec<Entry> = self.log().into_iter().filter(|e| e.kind == "daily" && e.ts.starts_with(&day)).collect();
        if today.iter().any(|e| e.ok) {
            return false;
        }
        match today.first().and_then(|e| NaiveDateTime::parse_from_str(&e.ts, "%Y-%m-%dT%H:%M:%S").ok()) {
            Some(last) => now - last >= chrono::Duration::minutes(30),
            None => true,
        }
    }

    /// Gets a restore ready: checks the backup, makes a safety backup of what is there now and
    /// unpacks into `backup/pending/`. Nothing in use is touched; [`Backups::apply_pending`] does
    /// the swap at the next start.
    pub fn stage_restore(&self, path: &Path, now: NaiveDateTime) -> Result<String, String> {
        let manifest = verify(path)?;
        let version = |v: &str| v.split('.').map(|p| p.parse().unwrap_or(0)).collect::<Vec<u32>>();
        let made_by = manifest["app_version"].as_str().unwrap_or("0");
        if version(made_by) > version(APP_VERSION) {
            return Err(format!("This backup was made by a newer version ({made_by}) than this program ({APP_VERSION})."));
        }
        let _one = match RUNNING.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return Err("A backup is running; try again in a moment. Nothing was changed.".into()),
        };
        let pending = self.file("pending");
        let _ = fs::remove_dir_all(&pending);
        let _ = fs::remove_dir_all(self.file("previous"));
        let staged = (|| -> Result<String, String> {
            // unpacked before the safety backup, whose tidying up could delete the file chosen
            let mut zip = ZipArchive::new(File::open(path).map_err(say)?).map_err(say)?;
            let names: Vec<String> = zip.file_names().map(str::to_string).collect();
            for name in &names {
                let safe = Path::new(name).components().all(|c| matches!(c, Component::Normal(_))) && !name.contains('\\');
                if !safe || !["databases/", "receipts/", "labels/"].iter().any(|p| name.starts_with(p)) {
                    continue;
                }
                let target = pending.join(name);
                fs::create_dir_all(target.parent().ok_or("The backup is damaged.")?).map_err(say)?;
                let mut entry = zip.by_name(name).map_err(say)?;
                io::copy(&mut entry, &mut File::create(target).map_err(say)?).map_err(say)?;
            }
            let safety = self.create_locked("pre-restore", now);
            if !safety.ok {
                return Err(format!("Could not make a safety backup of the current data first: {}\nNothing was changed.", safety.error.unwrap_or_default()));
            }
            let safety = safety.file.unwrap_or_default();
            // written last: without it the folder is half unpacked and is thrown away
            write_json(&pending.join("ready.json"), &json!({ "safety": safety })).map_err(say)?;
            Ok(safety)
        })();
        if staged.is_err() {
            let _ = fs::remove_dir_all(&pending);
        }
        staged
    }

    pub fn restore_waiting(&self) -> bool {
        self.file("pending/ready.json").exists()
    }

    /// Call before anything opens the databases. Swaps a staged restore in; `opens` then tries the
    /// restored files, and if it fails the previous ones are put back. None when nothing was
    /// waiting. Safe to run again if the computer stops part way.
    pub fn apply_pending(&self, opens: impl FnOnce(&Path) -> Result<(), String>) -> Option<Result<Restored, String>> {
        let pending = self.file("pending");
        if !self.restore_waiting() {
            let _ = fs::remove_dir_all(pending);
            return None;
        }
        Some(self.swap(&pending, opens))
    }

    fn swap(&self, pending: &Path, opens: impl FnOnce(&Path) -> Result<(), String>) -> Result<Restored, String> {
        let safety: String = fs::read_to_string(pending.join("ready.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["safety"].as_str().map(str::to_string))
            .unwrap_or_default();
        let previous = self.file("previous");
        let data = self.home.join("data");
        let parts = |name: &str| ["", "-wal", "-shm"].map(|s| format!("{name}.db{s}"));
        // keep the files as they are now, once: a second run must not keep half-restored ones
        if !previous.join("complete").exists() {
            let _ = fs::remove_dir_all(&previous);
            let kept = (|| -> io::Result<()> {
                fs::create_dir_all(&previous)?;
                for file in DBS.iter().flat_map(|n| parts(n)) {
                    if data.join(&file).exists() {
                        fs::copy(data.join(&file), previous.join(&file))?;
                    }
                }
                fs::write(previous.join("complete"), "")
            })();
            if let Err(e) = kept {
                return Err(format!("The restore could not start: {e}. Nothing was changed; it will be tried again at the next start."));
            }
        }
        let put = |from: &Path| -> Result<(), String> {
            for name in DBS {
                for file in parts(name) {
                    let target = data.join(&file);
                    if target.exists() {
                        fs::remove_file(&target).map_err(say)?;
                    }
                    if from.join(&file).exists() {
                        fs::copy(from.join(&file), &target).map_err(say)?;
                    }
                }
            }
            Ok(())
        };
        let result = put(&pending.join("databases")).and_then(|()| opens(&data));
        if let Err(e) = result {
            return match put(&previous) {
                Ok(()) => {
                    let _ = fs::remove_dir_all(pending);
                    let _ = fs::remove_dir_all(&previous);
                    Err(format!("The restored data would not open ({e}), so your previous data was put back."))
                }
                Err(back) => Err(format!("The restore failed ({e}) and the previous data could not be put back ({back}). It is in {} and in the safety backup '{safety}'.", previous.display())),
            };
        }
        let mut files_added = 0;
        for prefix in ["receipts", "labels"] {
            let mut found = Vec::new();
            files_under(&pending.join(prefix), prefix, &mut found);
            for (from, name) in found {
                let target = self.home.join(name);
                if !target.exists() && target.parent().is_some_and(|d| fs::create_dir_all(d).is_ok()) && fs::copy(from, target).is_ok() {
                    files_added += 1;
                }
            }
        }
        let _ = fs::remove_dir_all(pending);
        let _ = fs::remove_dir_all(previous);
        Ok(Restored { safety_backup: safety, files_added })
    }

    /// What needs attention, for the warning on the manager's screens: nothing when all is well.
    pub fn warning(&self, now: NaiveDateTime) -> Option<String> {
        let log = self.log();
        if let Some(last) = log.first() {
            if !last.ok {
                return Some(format!("The last backup failed: {}", last.error.clone().unwrap_or_default()));
            }
            if last.copies_made() < last.destinations.len() {
                return Some("The last backup did not reach every folder.".into());
            }
        }
        // a daily check that found nothing new vouches for the copy it already has
        let Some(good) = log.iter().find(|e| e.ok) else { return Some("No backup has been made yet.".into()) };
        let age = NaiveDateTime::parse_from_str(&good.ts, "%Y-%m-%dT%H:%M:%S").map_or(0, |t| (now - t).num_days());
        (age >= 2).then(|| format!("The last good backup was {age} days ago."))
    }

    /// True while only one folder holds the copies.
    pub fn single_copy(&self) -> bool {
        self.settings().destinations.iter().filter(|d| d.enabled).count() < 2
    }
}

/// What is inside a backup, so it can be trusted before it is needed.
#[derive(Debug, Default, PartialEq)]
pub struct Contents {
    pub created: String,
    pub terminal: String,
    pub receipts: i64,
    pub first_sale: Option<String>,
    pub last_sale: Option<String>,
    pub products: i64,
    pub users: i64,
}

/// Checks a backup fully, then counts what is in it. Nothing in the program is touched.
pub fn inspect(path: &Path) -> Result<Contents, String> {
    let manifest = verify(path)?;
    let scratch = Scratch::new("look").map_err(say)?;
    let mut zip = ZipArchive::new(File::open(path).map_err(say)?).map_err(say)?;
    let text = |k: &str| manifest[k].as_str().unwrap_or_default().to_string();
    let mut found = Contents { created: text("created"), terminal: text("terminal"), ..Default::default() };
    for db in ["checkout", "products", "users"] {
        let file = scratch.0.join(format!("{db}.db"));
        let mut entry = zip.by_name(&format!("databases/{db}.db")).map_err(say)?;
        io::copy(&mut entry, &mut File::create(&file).map_err(say)?).map_err(say)?;
        let c = Connection::open(&file).map_err(say)?;
        // a table this version doesn't know about counts as empty
        let count = |table: &str| c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap_or(0);
        match db {
            "checkout" => {
                found.receipts = count("receipts");
                let edge = |f: &str| c.query_row(&format!("SELECT {f}(created_at) FROM receipts"), [], |r| r.get(0)).ok().flatten();
                (found.first_sale, found.last_sale) = (edge("MIN"), edge("MAX"));
            }
            "products" => found.products = count("products"),
            _ => found.users = count("users"),
        }
    }
    Ok(found)
}

/// "21:00" as (hour, minute).
pub fn parse_time(text: &str) -> Option<(u32, u32)> {
    let (h, m) = text.trim().split_once(':')?;
    let (h, m) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
