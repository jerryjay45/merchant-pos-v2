//! Inventory > Stock Settings: three settings that are read when the page opens and written
//! together by Save (all or none). Leaving edits unsaved is caught at logout, like the Python tab.
//! The rules (limits, defaults, keys) live in `pos_core::stock_settings`.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{parse_threshold, StockSettings};
use slint::{ComponentHandle, Weak};

use crate::{supervisor::Ctx, SupervisorWindow};

struct State {
    /// What is stored (what the page showed when it opened, or what was last saved).
    saved: StockSettings,
    /// Has the page been opened? A page that never was has nothing that could be unsaved.
    loaded: bool,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    st: Rc<RefCell<State>>,
}

#[derive(Clone)]
pub struct Page(Env);

impl Page {
    /// Opening the page shows what is stored now.
    pub fn load(&self, win: &SupervisorWindow) {
        self.0.load(win);
    }

    /// Are there edits that were never saved? (Asked before logging out.)
    pub fn is_dirty(&self) -> bool {
        let Some(win) = self.0.weak.upgrade() else { return false };
        if !self.0.st.borrow().loaded {
            return false;
        }
        // a threshold that is not a number counts as an edit too
        match self.0.read(&win) {
            Ok(now) => now != self.0.st.borrow().saved,
            Err(_) => true,
        }
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    win.set_ss_status_ok(ok);
    win.set_ss_status(text.into());
}

impl Env {
    fn show(&self, win: &SupervisorWindow, s: StockSettings) {
        win.set_ss_tracking(s.tracking);
        win.set_ss_warning(s.low_warning);
        win.set_ss_threshold(s.threshold.to_string().into());
    }

    fn load(&self, win: &SupervisorWindow) {
        match StockSettings::load(&*self.ctx.config) {
            Ok(s) => {
                {
                    let mut st = self.st.borrow_mut();
                    st.saved = s;
                    st.loaded = true;
                }
                self.show(win, s);
                status(win, true, "");
            }
            Err(e) => status(win, false, &format!("Could not read the stock settings: {e}")),
        }
    }

    /// The page as it stands now.
    fn read(&self, win: &SupervisorWindow) -> Result<StockSettings, String> {
        Ok(StockSettings { tracking: win.get_ss_tracking(), low_warning: win.get_ss_warning(), threshold: parse_threshold(&win.get_ss_threshold())? })
    }

    fn save(&self, win: &SupervisorWindow) {
        let now = match self.read(win) {
            Ok(s) => s,
            Err(msg) => return status(win, false, &msg),
        };
        match now.save(&*self.ctx.config) {
            Ok(()) => {
                self.st.borrow_mut().saved = now;
                win.set_ss_threshold(now.threshold.to_string().into()); // shows " 7 " as 7
                status(win, true, "✓  Stock settings saved.");
            }
            Err(e) => status(win, false, &format!("Could not save the stock settings: {e}")),
        }
    }
}

/// Connects the page to storage.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>) -> Page {
    let env = Env { weak: win.as_weak(), ctx, st: Rc::new(RefCell::new(State { saved: StockSettings::default(), loaded: false })) };
    let e = env.clone();
    // an edit clears yesterday's "saved" message so it never describes the new, unsaved state
    win.on_ss_edited(move || {
        if let Some(w) = e.weak.upgrade() {
            if w.get_ss_status_ok() {
                w.set_ss_status("".into());
            }
        }
    });
    let e = env.clone();
    win.on_ss_save(move || {
        if let Some(w) = e.weak.upgrade() {
            e.save(&w);
        }
    });
    Page(env)
}
