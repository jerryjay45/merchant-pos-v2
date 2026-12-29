//! Data > Backup. The work is `pos_db::backup`; a backup runs on its own thread so the screen
//! stays usable.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use chrono::{Local, NaiveDateTime};
use pos_core::{user_admin::UserAdminRepository, Role};
use pos_db::backup::{inspect, parse_time, test_folder, verify, Backups, Destination, Entry, Settings};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{dialogs, supervisor::Ctx, BackupFolder, BackupLine, BackupState, SupervisorWindow};

/// The program's home folder: the one that holds `receipts/` and `data/`.
pub fn backups(ctx: &Ctx) -> Option<Backups> {
    ctx.receipts.as_deref().and_then(|r| r.parent()).map(Backups::new)
}

pub fn now() -> NaiveDateTime {
    Local::now().naive_local()
}

/// The backups nobody asks for, on their own thread; a failure shows in the history, never on the
/// till. "logout" only when the settings ask for it, "daily" only when today's is due.
pub fn automatic(backups: &Option<Backups>, kind: &'static str) {
    let Some(b) = backups.clone() else { return };
    std::thread::spawn(move || {
        let wanted = match kind {
            "logout" => b.settings().on_manager_logout,
            "shift" => b.settings().on_shift_close,
            _ => b.daily_due(now()),
        };
        if wanted {
            b.create(kind, now());
        }
    });
}

/// Checks every minute whether the daily backup is due, and once shortly after the start, which
/// catches one missed while the computer was off. Keep the timers for as long as the program runs.
pub fn schedule(backups: Option<Backups>) -> (slint::Timer, slint::Timer) {
    let (soon, minutely) = (slint::Timer::default(), slint::Timer::default());
    let first = backups.clone();
    soon.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(5), move || automatic(&first, "daily"));
    minutely.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(60), move || automatic(&backups, "daily"));
    (soon, minutely)
}

#[derive(Default)]
struct Page {
    folders: Vec<Destination>,
    notes: Vec<(String, bool)>,
    /// The settings as opened or last saved.
    clean: Option<Settings>,
    /// The file the restore question is about.
    chosen: Option<PathBuf>,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    me: i64,
    page: Rc<RefCell<Page>>,
    /// Keeps the warning banner up to date.
    watch: Rc<slint::Timer>,
}

#[derive(Clone)]
pub struct BackupPage(Env);

impl BackupPage {
    pub fn load(&self, win: &SupervisorWindow) {
        let s = win.global::<BackupState>();
        s.set_manager(self.0.manager());
        s.set_message("".into());
        s.set_confirm("".into());
        if !self.is_dirty() {
            self.0.load_settings(win);
        }
        self.0.history(win);
    }

    pub fn is_dirty(&self) -> bool {
        let Some(win) = self.0.weak.upgrade() else { return false };
        self.0.page.borrow().clean.as_ref().is_some_and(|clean| self.0.on_screen(&win).as_ref() != Ok(clean))
    }
}

fn say(win: &SupervisorWindow, ok: bool, message: &str) {
    let s = win.global::<BackupState>();
    s.set_message_ok(ok);
    s.set_message(message.into());
}

fn when(ts: &str) -> String {
    NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S").map_or_else(|_| ts.to_string(), |t| t.format("%d %b %Y  %I:%M %p").to_string())
}

fn size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// What to say about a finished backup.
fn outcome(e: &Entry) -> (String, bool) {
    if !e.ok {
        return (format!("Backup failed: {}", e.error.clone().unwrap_or_default()), false);
    }
    if e.copies_made() < e.destinations.len() {
        ("Backup made, but some folders failed; see the history.".into(), false)
    } else {
        ("\u{2713} Backup complete.".into(), true)
    }
}

impl Env {
    /// What the banner's timer needs, without holding the timer itself.
    fn clone_without_watch(&self) -> (Weak<SupervisorWindow>, Arc<Ctx>) {
        (self.weak.clone(), self.ctx.clone())
    }

    fn manager(&self) -> bool {
        self.ctx.users.list_users().unwrap_or_default().iter().any(|u| u.id == self.me && u.role == Role::Manager)
    }

    fn folders(&self, win: &SupervisorWindow) {
        let p = self.page.borrow();
        let rows: Vec<BackupFolder> = p
            .folders
            .iter()
            .zip(&p.notes)
            .map(|(d, (note, ok))| BackupFolder { label: d.label.as_str().into(), path: d.path.as_str().into(), enabled: d.enabled, note: note.as_str().into(), ok: *ok })
            .collect();
        win.global::<BackupState>().set_folders(ModelRc::new(VecModel::from(rows)));
    }

    fn load_settings(&self, win: &SupervisorWindow) {
        let Some(b) = backups(&self.ctx) else { return say(win, false, "Backups aren't available here.") };
        let settings = b.settings();
        let s = win.global::<BackupState>();
        s.set_daily(settings.daily_enabled);
        s.set_daily_time(settings.daily_time.as_str().into());
        s.set_on_logout(settings.on_manager_logout);
        s.set_include_files(settings.include_files);
        s.set_on_shift(settings.on_shift_close);
        s.set_keep_daily(settings.keep_daily.to_string().into());
        s.set_keep_weekly(settings.keep_weekly.to_string().into());
        s.set_keep_special(settings.keep_special.to_string().into());
        s.set_selected(-1);
        {
            let mut p = self.page.borrow_mut();
            p.folders = settings.destinations.clone();
            p.notes = vec![(String::new(), true); settings.destinations.len()];
            p.clean = Some(settings);
        }
        self.folders(win);
    }

    /// The settings as typed, or why they can't be saved.
    fn on_screen(&self, win: &SupervisorWindow) -> Result<Settings, String> {
        let s = win.global::<BackupState>();
        let number = |text: slint::SharedString, lowest: u32, highest: u32, what: &str| {
            text.trim().parse::<u32>().ok().filter(|n| (lowest..=highest).contains(n)).ok_or(format!("{what}: enter a number from {lowest} to {highest}."))
        };
        let (h, m) = parse_time(&s.get_daily_time()).ok_or("Enter the daily time like 21:00.")?;
        let p = self.page.borrow();
        let before = p.clean.clone().unwrap_or_default();
        Ok(Settings {
            daily_enabled: s.get_daily(),
            daily_time: format!("{h:02}:{m:02}"),
            on_manager_logout: s.get_on_logout(),
            include_files: s.get_include_files(),
            on_shift_close: s.get_on_shift(),
            keep_daily: number(s.get_keep_daily(), 1, 365, "Days to keep")?,
            keep_weekly: number(s.get_keep_weekly(), 0, 104, "Weeks to keep")?,
            keep_special: number(s.get_keep_special(), 1, 100, "Before-restore copies")?,
            destinations: p.folders.clone(),
            ..before
        })
    }

    fn save(&self, win: &SupervisorWindow) -> bool {
        if !self.manager() {
            return false;
        }
        let Some(b) = backups(&self.ctx) else { return false };
        let saved = self.on_screen(win).and_then(|s| {
            if s.daily_enabled && !s.destinations.iter().any(|d| d.enabled) {
                return Err("Turn on at least one folder, or switch off the daily backup.".into());
            }
            b.save_settings(&s)?;
            Ok(s)
        });
        match saved {
            Ok(s) => {
                win.global::<BackupState>().set_daily_time(s.daily_time.as_str().into());
                self.page.borrow_mut().clean = Some(s);
                say(win, true, "\u{2713} Backup settings saved.");
                true
            }
            Err(e) => {
                say(win, false, &e);
                false
            }
        }
    }

    fn history(&self, win: &SupervisorWindow) {
        let Some(b) = backups(&self.ctx) else { return };
        let s = win.global::<BackupState>();
        let (status, level) = match b.warning(now()) {
            Some(warning) => (format!("\u{26a0} {warning}"), 2),
            None => {
                let last = b.last_success().map(|e| when(&e.ts)).unwrap_or_default();
                if b.single_copy() {
                    (format!("Last backup: {last}. There is only one copy: add a USB drive or network folder."), 1)
                } else {
                    (format!("\u{2713} Last backup: {last}"), 0)
                }
            }
        };
        s.set_status(status.into());
        s.set_status_level(level);
        self.banner(win);
        let lines: Vec<BackupLine> = b
            .log()
            .iter()
            .take(60)
            .map(|e| {
                let (result, tone) = if e.skipped {
                    ("Skipped (no changes)".to_string(), 3)
                } else if e.ok && e.copies_made() < e.destinations.len() {
                    (format!("Partial ({} of {})", e.copies_made(), e.destinations.len()), 1)
                } else if e.ok {
                    ("OK".to_string(), 0)
                } else {
                    ("Failed".to_string(), 2)
                };
                let places: Vec<&str> = e.destinations.iter().filter(|d| d.ok).map(|d| d.label.as_str()).collect();
                BackupLine {
                    when: when(&e.ts).into(),
                    kind: match e.kind.as_str() {
                        "daily" => "Daily",
                        "shift" => "Shift closed",
                        "logout" => "Logout",
                        "manual" => "Manual",
                        "pre-restore" => "Before restore",
                        "pre-import" => "Before import",
                        other => other,
                    }
                    .into(),
                    result: result.into(),
                    size: e.size.map(size).unwrap_or_default().into(),
                    where_: e.error.clone().unwrap_or_else(|| places.join(", ")).into(),
                    tone,
                }
            })
            .collect();
        s.set_history(ModelRc::new(VecModel::from(lines)));
    }

    /// The warning across the top of every manager and supervisor screen.
    fn banner(&self, win: &SupervisorWindow) {
        let warning = backups(&self.ctx).and_then(|b| b.warning(now()));
        win.set_backup_warning(warning.unwrap_or_default().into());
    }

    fn check(&self, win: &SupervisorWindow) {
        let Some(file) = dialogs::open("Choose a backup to check", dialogs::BACKUP) else { return };
        match inspect(&file) {
            Ok(c) => {
                let day = |d: &Option<String>| d.as_deref().and_then(|d| d.get(..10)).unwrap_or("-").to_string();
                say(win, true, &format!(
                    "\u{2713} This backup is sound. Made {} on till {}: {} receipts ({} to {}), {} products, {} users.",
                    when(&c.created), c.terminal, c.receipts, day(&c.first_sale), day(&c.last_sale), c.products, c.users
                ));
            }
            Err(e) => say(win, false, &e),
        }
    }

    fn backup_now(&self, win: &SupervisorWindow) {
        let s = win.global::<BackupState>();
        if s.get_busy() {
            return;
        }
        // what is on screen is what gets used
        if self.manager() && BackupPage(self.clone()).is_dirty() && !self.save(win) {
            return;
        }
        let Some(b) = backups(&self.ctx) else { return };
        s.set_busy(true);
        say(win, true, "Backing up…");
        let weak = self.weak.clone();
        std::thread::spawn(move || {
            let (message, ok) = match b.create("manual", now()) {
                Some(entry) => outcome(&entry),
                None => ("A backup is already running.".into(), false),
            };
            let _ = weak.upgrade_in_event_loop(move |w| w.global::<BackupState>().invoke_finished(message.into(), ok));
        });
    }

    fn add_folder(&self, win: &SupervisorWindow) {
        if !self.manager() {
            return;
        }
        let Some(folder) = dialogs::folder("Choose a backup folder") else { return };
        let path = folder.to_string_lossy().into_owned();
        if self.page.borrow().folders.iter().any(|d| d.path.eq_ignore_ascii_case(&path)) {
            return say(win, false, "That folder is already in the list.");
        }
        let inside = backups(&self.ctx).is_some_and(|b| folder.starts_with(b.home()));
        let label = folder.file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
        let index = {
            let mut p = self.page.borrow_mut();
            p.folders.push(Destination { id: format!("d{}", Local::now().timestamp()), label, path, enabled: true });
            p.notes.push((String::new(), true));
            p.folders.len() - 1
        };
        win.global::<BackupState>().set_selected(index as i32);
        self.test(win);
        if inside {
            say(win, false, "That folder is inside the program's own data: a disk failure would take the backups with it. Choose another if you can, then Save.");
        } else {
            say(win, true, "Folder added. Press Save backup settings to keep it.");
        }
    }

    fn selected(&self, win: &SupervisorWindow) -> Option<usize> {
        usize::try_from(win.global::<BackupState>().get_selected()).ok().filter(|i| *i < self.page.borrow().folders.len())
    }

    fn test(&self, win: &SupervisorWindow) {
        let Some(i) = self.selected(win) else { return say(win, false, "Click a folder first.") };
        let path = self.page.borrow().folders[i].path.clone();
        self.page.borrow_mut().notes[i] = match test_folder(&path) {
            Ok(()) => ("\u{2713} Works".into(), true),
            Err(e) => (e, false),
        };
        self.folders(win);
    }

    fn restore(&self, win: &SupervisorWindow) {
        if !self.manager() || win.global::<BackupState>().get_busy() {
            return;
        }
        let Some(file) = dialogs::open("Choose a backup to restore", dialogs::BACKUP) else { return };
        match verify(&file) {
            Ok(m) => {
                let made = m["created"].as_str().map(when).unwrap_or_default();
                let text = format!(
                    "Made {made} on till {}.\n\nEverything now in the program (sales, products, users and settings) is replaced by what was there then. Anything done since is lost from the program; a safety backup of it is made first.\n\nMake sure no one else is using the program.",
                    m["terminal"].as_str().unwrap_or("?")
                );
                self.page.borrow_mut().chosen = Some(file);
                say(win, true, "");
                win.global::<BackupState>().set_confirm(text.into());
            }
            Err(e) => say(win, false, &e),
        }
    }

    fn restore_confirmed(&self, win: &SupervisorWindow) {
        let s = win.global::<BackupState>();
        s.set_confirm("".into());
        let Some(file) = self.page.borrow_mut().chosen.take() else { return };
        let Some(b) = backups(&self.ctx) else { return };
        if !self.manager() {
            return;
        }
        match b.stage_restore(&file, now()) {
            Ok(safety) => s.set_restored(format!("Close the program and open it again: the restore finishes as it starts. What you have now is in the safety backup {safety}.").into()),
            Err(e) => {
                say(win, false, &e);
                self.history(win);
            }
        }
    }
}

pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, me: i64) -> BackupPage {
    let env = Env { weak: win.as_weak(), ctx, me, page: Default::default(), watch: Default::default() };
    env.banner(win);
    {
        let e = env.clone_without_watch();
        env.watch.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(60), move || {
            if let Some(w) = e.0.upgrade() {
                let warning = backups(&e.1).and_then(|b| b.warning(now()));
                w.set_backup_warning(warning.unwrap_or_default().into());
            }
        });
    }
    let s = win.global::<BackupState>();
    macro_rules! on {
        ($setter:ident, |$e:ident, $w:ident $(, $a:ident)*| $body:expr) => {{
            let $e = env.clone();
            s.$setter(move |$($a),*| {
                if let Some($w) = $e.weak.upgrade() {
                    $body
                }
            });
        }};
    }
    on!(on_backup_now, |e, w| e.backup_now(&w));
    on!(on_finished, |e, w, message, ok| {
        w.global::<BackupState>().set_busy(false);
        say(&w, ok, &message);
        e.history(&w);
    });
    on!(on_add_folder, |e, w| e.add_folder(&w));
    on!(on_remove_folder, |e, w| {
        if let (true, Some(i)) = (e.manager(), e.selected(&w)) {
            {
                let mut p = e.page.borrow_mut();
                p.folders.remove(i);
                p.notes.remove(i);
            }
            w.global::<BackupState>().set_selected(-1);
            e.folders(&w);
        }
    });
    on!(on_toggle_folder, |e, w, i| {
        if e.manager() {
            if let Some(d) = e.page.borrow_mut().folders.get_mut(i.max(0) as usize) {
                d.enabled = !d.enabled;
            }
            e.folders(&w);
        }
    });
    on!(on_test_folder, |e, w| e.test(&w));
    on!(on_check, |e, w| e.check(&w));
    on!(on_save, |e, w| {
        e.save(&w);
    });
    on!(on_restore, |e, w| e.restore(&w));
    on!(on_restore_confirmed, |e, w| e.restore_confirmed(&w));
    on!(on_restore_cancelled, |e, w| {
        e.page.borrow_mut().chosen = None;
        w.global::<BackupState>().set_confirm("".into());
    });
    // nothing may carry on with what it had in memory
    s.on_close_program(|| {
        let _ = slint::quit_event_loop();
    });
    BackupPage(env)
}
