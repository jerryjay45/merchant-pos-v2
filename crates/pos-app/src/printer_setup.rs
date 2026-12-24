//! Printing > Printer Setup: the receipt printer, paper width, copies, cash drawer and the optional
//! pickup printer, plus the two test prints. Every rule and message is in `pos_core::printer_setup`
//! (Python's wording); this file connects them to the page, the settings and the print worker.
//! A failed test print shows the warning bar; saving is all-or-nothing.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    pickup_ticket::sample_receipt as sample_ticket,
    print_layout::layout_from_values,
    print_settings::{DrawerWhen, PrintSettings},
    printer_check::{check_queue, PrintQueue, Severity, STANDARD_WIDTHS_MM},
    printer_setup::{detect_result, width_note, PickupPrinterForm, ReceiptPrinterForm},
    receipt_samples::{preview_lines, sample_biz, SampleKind},
    ConfigRepository, TaxCurrency,
};
use pos_print::manager::{finish, load_pickup_settings, pickup_job, receipt_job};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{printing::Printing, supervisor::Ctx, CheckNote, PrinterSetupState, SupervisorWindow};

#[derive(Default)]
struct State {
    queues: Vec<PrintQueue>,
    /// What the page showed when it opened or was last saved (None until it has been opened).
    clean: Option<(ReceiptPrinterForm, PickupPrinterForm)>,
    raster_saved: bool,
    /// Does a calibration set the line length by hand?
    manual_columns: bool,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    printing: Rc<Printing>,
    st: Rc<RefCell<State>>,
}

#[derive(Clone)]
pub struct PrinterSetup(Env);

impl PrinterSetup {
    /// Opening the page shows what is saved now, unless there are unsaved edits here (a manager may
    /// have changed things on the advanced pages in between, but typing is never thrown away).
    pub fn load(&self, win: &SupervisorWindow) {
        if self.is_dirty() {
            self.0.refresh_check(win);
            return;
        }
        self.0.load(win);
    }

    pub fn is_dirty(&self) -> bool {
        let Some(win) = self.0.weak.upgrade() else { return false };
        match &self.0.st.borrow().clean {
            Some(clean) => self.0.forms(&win) != *clean,
            None => false,
        }
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    let s = win.global::<PrinterSetupState>();
    s.set_status_ok(ok);
    s.set_status(text.into());
}

/// "dd/mm/yyyy hh:mm", the print time on a void, refund or report sample.
fn now_text() -> String {
    chrono::Local::now().format("%d/%m/%Y %H:%M").to_string()
}

impl Env {
    fn forms(&self, win: &SupervisorWindow) -> (ReceiptPrinterForm, PickupPrinterForm) {
        let s = win.global::<PrinterSetupState>();
        let width = STANDARD_WIDTHS_MM.get(s.get_width_index().max(0) as usize).copied().unwrap_or(76);
        (
            ReceiptPrinterForm {
                printer_name: s.get_r_printer().trim().to_string(),
                width_mm: i64::from(width),
                copies: i64::from(s.get_copies_index().max(0)) + 1,
                drawer_on_cash_sale: s.get_drawer(),
                drawer_when: if s.get_drawer_when_index() == 1 { DrawerWhen::After } else { DrawerWhen::Before },
                print_by_default: s.get_print_default(),
            },
            PickupPrinterForm { enabled: s.get_p_enabled(), printer_name: s.get_p_printer().trim().to_string(), copies: i64::from(s.get_p_copies_index().max(0)) + 1 },
        )
    }

    fn list_queues(&self, win: &SupervisorWindow) {
        let queues = self.ctx.printers.queues();
        let names: Vec<SharedString> = queues.iter().map(|q| SharedString::from(q.name.as_str())).collect();
        win.global::<PrinterSetupState>().set_queues(ModelRc::new(VecModel::from(names)));
        self.st.borrow_mut().queues = queues;
    }

    /// The findings under the printer box.
    fn refresh_check(&self, win: &SupervisorWindow) {
        let name = win.global::<PrinterSetupState>().get_r_printer().to_string();
        let st = self.st.borrow();
        let mut notes: Vec<CheckNote> = check_queue(&name, "raw", &st.queues)
            .into_iter()
            .map(|(sev, text)| CheckNote { text: text.into(), level: match sev { Severity::Ok => 0, Severity::Info => 1, Severity::Warn => 2 } })
            .collect();
        if st.raster_saved {
            notes.push(CheckNote {
                text: "This printer was saved in graphics (raster) mode, which this program does not use. Receipts print as raw text and ESC/POS. Save to confirm.".into(),
                level: 2,
            });
        }
        win.global::<PrinterSetupState>().set_notes(ModelRc::new(VecModel::from(notes)));
    }

    fn update_width_note(&self, win: &SupervisorWindow) {
        let (r, _) = self.forms(win);
        let Ok(s) = PrintSettings::load(&*self.ctx.config) else { return };
        let mut values = s.values.clone();
        values.insert("receipt_paper_width_mm".into(), r.width_mm.to_string());
        let columns = layout_from_values(&values).columns;
        win.global::<PrinterSetupState>().set_width_note(width_note(columns, self.st.borrow().manual_columns).into());
    }

    fn load(&self, win: &SupervisorWindow) {
        let (r, p) = match (ReceiptPrinterForm::load(&*self.ctx.config), load_pickup_settings(&*self.ctx.config)) {
            (Ok(r), Ok(v)) => (r, PickupPrinterForm::load(&v)),
            (Err(e), _) | (_, Err(e)) => return status(win, false, &format!("Could not read the printer settings: {e}")),
        };
        {
            let mut st = self.st.borrow_mut();
            st.raster_saved = PrintSettings::load(&*self.ctx.config).map(|s| s.raster_saved).unwrap_or(false);
            st.manual_columns = self.ctx.config.get("receipt_columns").ok().flatten().is_some_and(|c| !c.trim().is_empty());
        }
        self.list_queues(win);
        let s = win.global::<PrinterSetupState>();
        let widths: Vec<SharedString> = STANDARD_WIDTHS_MM.iter().map(|w| SharedString::from(format!("{w} mm"))).collect();
        s.set_width_options(ModelRc::new(VecModel::from(widths)));
        s.set_r_printer(r.printer_name.as_str().into());
        s.set_width_index(STANDARD_WIDTHS_MM.iter().position(|w| i64::from(*w) == r.width_mm).unwrap_or(2) as i32);
        s.set_copies_index((r.copies - 1).clamp(0, 4) as i32);
        s.set_drawer(r.drawer_on_cash_sale);
        s.set_drawer_when_index(i32::from(r.drawer_when == DrawerWhen::After));
        s.set_print_default(r.print_by_default);
        s.set_p_enabled(p.enabled);
        s.set_p_printer(p.printer_name.as_str().into());
        s.set_p_copies_index((p.copies - 1).clamp(0, 2) as i32);
        self.st.borrow_mut().clean = Some(self.forms(win));
        self.update_width_note(win);
        self.refresh_check(win);
        status(win, true, "");
    }

    fn edited(&self, win: &SupervisorWindow) {
        let s = win.global::<PrinterSetupState>();
        if s.get_status_ok() {
            s.set_status("".into());
        }
        self.update_width_note(win);
    }

    fn detect(&self, win: &SupervisorWindow) {
        let name = win.global::<PrinterSetupState>().get_r_printer().to_string();
        let (message, chosen) = detect_result(self.ctx.printers.reported_width_mm(&name));
        let s = win.global::<PrinterSetupState>();
        if let Some(mm) = chosen {
            s.set_width_index(STANDARD_WIDTHS_MM.iter().position(|w| i64::from(*w) == mm).unwrap_or(2) as i32);
        }
        s.set_width_note(message.into());
    }

    fn save(&self, win: &SupervisorWindow) {
        let (r, p) = self.forms(win);
        if let Err(e) = r.validate().and_then(|()| p.validate(&r.printer_name)) {
            return status(win, false, &format!("Not saved — {e}"));
        }
        let mut pairs = r.pairs();
        pairs.extend(p.pairs());
        match self.ctx.config.set_many(&pairs) {
            Ok(()) => {
                self.st.borrow_mut().clean = Some((r, p));
                status(win, true, "✓  Printer setup saved.");
            }
            Err(e) => status(win, false, &format!("Could not save the printer setup: {e}")),
        }
    }

    /// Saves just the receipt printer's settings (the test print must use what is on screen).
    fn save_receipt_part(&self, win: &SupervisorWindow) -> bool {
        let (r, p) = self.forms(win);
        if let Err(e) = r.validate().and_then(|()| p.conflict_with(&r.printer_name)) {
            status(win, false, &e);
            return false;
        }
        if let Err(e) = self.ctx.config.set_many(&r.pairs()) {
            status(win, false, &format!("Could not save the printer setup: {e}"));
            return false;
        }
        if let Some(clean) = self.st.borrow_mut().clean.as_mut() {
            clean.0 = r;
        }
        true
    }

    fn test_receipt(&self, win: &SupervisorWindow) {
        if !self.save_receipt_part(win) {
            return;
        }
        let build = || -> Result<_, String> {
            let s = PrintSettings::load(&*self.ctx.config).map_err(|e| e.to_string())?;
            let real = self.ctx.config.business_details().map_err(|e| e.to_string())?;
            let currency = self.ctx.config.get("currency_symbol").ok().flatten().filter(|c| !c.is_empty()).unwrap_or_else(|| "$".into());
            let gct = TaxCurrency::load(&*self.ctx.config).map(|t| t.gct_pct).unwrap_or(16.5);
            let lines = preview_lines(SampleKind::Sale, &sample_biz(&real), &currency, &s.layout, &now_text(), gct);
            let prepared = finish(&lines, &s);
            // the test sale opens the drawer when cash sales do, like a real one
            let mut job = receipt_job(&prepared, &s, s.drawer_if_enabled(s.drawer_on_cash_sale), None);
            job.logo = pos_print::logo::Logo::load(&*self.ctx.config).print_bytes();
            Ok(job)
        };
        match build() {
            Ok(job) => {
                self.printing.submit(job);
                status(win, true, "✓  Test receipt sent to the receipt printer.");
            }
            Err(e) => status(win, false, &format!("Could not print: {e}")),
        }
    }

    fn test_ticket(&self, win: &SupervisorWindow) {
        let (r, p) = self.forms(win);
        if p.printer_name.is_empty() {
            return status(win, false, "Choose a printer first.");
        }
        if let Err(e) = p.validate(&r.printer_name) {
            return status(win, false, &e);
        }
        if let Err(e) = self.ctx.config.set_many(&p.pairs()) {
            return status(win, false, &format!("Could not save the pickup printer: {e}"));
        }
        if let Some(clean) = self.st.borrow_mut().clean.as_mut() {
            clean.1 = p;
        }
        let build = || -> Result<_, String> {
            let s = PrintSettings::load(&*self.ctx.config).map_err(|e| e.to_string())?;
            let pickup = load_pickup_settings(&*self.ctx.config).map_err(|e| e.to_string())?;
            pickup_job(&sample_ticket(), &pickup, &s, true).map(|(_, job)| job).ok_or_else(|| "Choose a printer first.".to_string())
        };
        match build() {
            Ok(job) => {
                self.printing.submit(job);
                status(win, true, "✓  Test ticket sent to the pickup printer.");
            }
            Err(e) => status(win, false, &format!("Could not print: {e}")),
        }
    }
}

/// Connects the page to settings, printers and the print worker.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, printing: Rc<Printing>) -> PrinterSetup {
    let env = Env { weak: win.as_weak(), ctx, printing, st: Rc::new(RefCell::new(State::default())) };
    let s = win.global::<PrinterSetupState>();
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
    on!(on_edited, |e, w| e.edited(&w));
    on!(on_printer_changed, |e, w| {
        e.refresh_check(&w);
        e.edited(&w);
    });
    on!(on_refresh, |e, w| {
        e.list_queues(&w);
        e.refresh_check(&w);
    });
    on!(on_detect, |e, w| e.detect(&w));
    on!(on_save, |e, w| e.save(&w));
    on!(on_test_receipt, |e, w| e.test_receipt(&w));
    on!(on_test_ticket, |e, w| e.test_ticket(&w));
    PrinterSetup(env)
}
