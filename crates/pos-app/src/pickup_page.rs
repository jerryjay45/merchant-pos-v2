//! Printing > Pickup (advanced): the serving-station printer's settings. Printer Setup edits a few of
//! the same ones (on/off, printer, copies).

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    pickup_ticket::{check_settings, int_in, sample_receipt},
    print_layout::Values,
    print_settings::PrintSettings,
    ConfigRepository,
};
use pos_print::manager::{load_pickup_settings, pickup_job};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{printing::Printing, supervisor::Ctx, PickupState, SupervisorWindow};

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    printing: Rc<Printing>,
    /// The settings as opened or last saved (None until the page has been opened).
    clean: Rc<RefCell<Option<Values>>>,
}

#[derive(Clone)]
pub struct PickupPage(Env);

impl PickupPage {
    /// Opening the page shows what is saved, unless there are unsaved edits here.
    pub fn load(&self, win: &SupervisorWindow) {
        self.0.list_queues(win);
        if !self.is_dirty() {
            self.0.load(win);
        }
    }

    pub fn is_dirty(&self) -> bool {
        let Some(win) = self.0.weak.upgrade() else { return false };
        self.0.clean.borrow().as_ref().is_some_and(|clean| Env::on_screen(&win) != *clean)
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    let s = win.global::<PickupState>();
    s.set_status_ok(ok);
    s.set_status(text.into());
}

impl Env {
    fn on_screen(win: &SupervisorWindow) -> Values {
        let s = win.global::<PickupState>();
        let flag = |on: bool| if on { "1" } else { "0" }.to_string();
        let feed = s.get_feed().trim().to_string();
        [
            ("pickup_enabled", flag(s.get_enabled())),
            ("pickup_printer_name", s.get_printer().trim().to_string()),
            ("pickup_title", s.get_title().trim().to_string()),
            ("pickup_show_time", flag(s.get_show_time())),
            ("pickup_show_cashier", flag(s.get_show_cashier())),
            ("pickup_bold_items", flag(s.get_bold())),
            ("pickup_copies", (s.get_copies_index().clamp(0, 2) + 1).to_string()),
            ("pickup_escpos", flag(s.get_escpos())),
            ("pickup_has_cutter", flag(s.get_cutter())),
            ("pickup_columns", s.get_columns().trim().to_string()),
            ("pickup_feed_lines", if feed.is_empty() { "5".to_string() } else { feed }),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    fn list_queues(&self, win: &SupervisorWindow) {
        let names: Vec<SharedString> = self.ctx.printers.queues().iter().map(|q| SharedString::from(q.name.as_str())).collect();
        win.global::<PickupState>().set_queues(ModelRc::new(VecModel::from(names)));
    }

    fn load(&self, win: &SupervisorWindow) {
        let v = match load_pickup_settings(&*self.ctx.config) {
            Ok(v) => v,
            Err(e) => return status(win, false, &format!("Could not read the pickup settings: {e}")),
        };
        let get = |k: &str| v.get(k).map_or("", String::as_str);
        let s = win.global::<PickupState>();
        s.set_enabled(get("pickup_enabled") == "1");
        s.set_printer(get("pickup_printer_name").into());
        s.set_title(get("pickup_title").into());
        s.set_show_time(get("pickup_show_time") == "1");
        s.set_show_cashier(get("pickup_show_cashier") == "1");
        s.set_bold(get("pickup_bold_items") == "1");
        s.set_copies_index(int_in(get("pickup_copies"), 1, 3, 1) as i32 - 1);
        s.set_escpos(get("pickup_escpos") == "1");
        s.set_cutter(get("pickup_has_cutter") == "1");
        s.set_columns(get("pickup_columns").into());
        s.set_feed(int_in(get("pickup_feed_lines"), 0, 20, 5).to_string().into());
        *self.clean.borrow_mut() = Some(Env::on_screen(win));
        status(win, true, "");
    }

    fn save(&self, win: &SupervisorWindow) -> bool {
        let v = Env::on_screen(win);
        let feed_ok = v["pickup_feed_lines"].parse::<i64>().is_ok_and(|n| (0..=20).contains(&n));
        let receipt = self.ctx.config.get("receipt_printer_name").ok().flatten().unwrap_or_default();
        let saved = check_settings(&v, &receipt)
            .and_then(|()| if feed_ok { Ok(()) } else { Err("Blank lines must be a number from 0 to 20.".to_string()) })
            .and_then(|()| {
                let pairs: Vec<(String, String)> = v.clone().into_iter().collect();
                self.ctx.config.set_many(&pairs).map_err(|e| format!("Could not save: {e}"))
            });
        match saved {
            Ok(()) => {
                *self.clean.borrow_mut() = Some(v);
                status(win, true, "✓  Saved.");
                true
            }
            Err(e) => {
                status(win, false, &e);
                false
            }
        }
    }

    /// Saves what is on screen, then prints a sample ticket with it.
    fn test(&self, win: &SupervisorWindow) {
        if win.global::<PickupState>().get_printer().trim().is_empty() {
            return status(win, false, "Choose a printer first.");
        }
        if !self.save(win) {
            return;
        }
        let job = load_pickup_settings(&*self.ctx.config)
            .and_then(|pickup| Ok((pickup, PrintSettings::load(&*self.ctx.config)?)))
            .map(|(pickup, s)| pickup_job(&sample_receipt(), &pickup, &s, true));
        match job {
            Ok(Some((_, job))) => {
                self.printing.submit(job);
                status(win, true, "✓  Test ticket sent to the pickup printer.");
            }
            Ok(None) => status(win, false, "Choose a printer first."),
            Err(e) => status(win, false, &format!("Could not print: {e}")),
        }
    }
}

/// Connects the page to settings, printers and the print worker.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, printing: Rc<Printing>) -> PickupPage {
    let env = Env { weak: win.as_weak(), ctx, printing, clean: Rc::default() };
    let s = win.global::<PickupState>();
    macro_rules! on {
        ($setter:ident, |$e:ident, $w:ident| $body:expr) => {{
            let $e = env.clone();
            s.$setter(move || {
                if let Some($w) = $e.weak.upgrade() {
                    $body
                }
            });
        }};
    }
    // an edit clears the last message
    on!(on_edited, |e, w| {
        let _ = &e;
        w.global::<PickupState>().set_status("".into())
    });
    on!(on_refresh, |e, w| e.list_queues(&w));
    on!(on_save, |e, w| {
        e.save(&w);
    });
    on!(on_test, |e, w| e.test(&w));
    PickupPage(env)
}
