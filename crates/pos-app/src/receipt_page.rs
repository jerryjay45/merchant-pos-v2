//! Printing > Receipt (advanced): the layout settings with a live preview, and the shop logo.
//! The preview uses what is on screen, saved or not, and is built by the same code that prints.
//! Also the calibration wizard. And copying the setup to another PC.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    calibration,
    logo::{LogoKind, KEY_KIND, KEY_ON, KEY_SIZE},
    print_layout::{columns_from_settings, finalize_lines, fold_target_from_values, layout_from_values, setup_code, FinishOverrides, FoldTarget, Values, DIVIDER_CHOICES, HEADING_SIZES, TOTAL_SIZES},
    print_settings::{load_values, PrintSettings},
    printer_check::STANDARD_WIDTHS_MM,
    printer_profiles::{get_profile, matching_profile, PROFILES},
    printer_setup::detect_result,
    receipt_samples::{preview_lines, sample_biz, SampleKind},
    receipt_settings::{checked_pairs, reset_layout, PAGE_KEYS},
    setup_io::{export_setup, plan_import, ImportPlan},
    BusinessInfo, ConfigRepository, TaxCurrency,
};
use pos_print::{
    logo::{import_logo, remove_logo, Logo},
    manager::{finish, finish_unadjusted, receipt_job},
};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak};

use crate::{printing::Printing, supervisor::Ctx, PreviewLine, ReceiptState, SupervisorWindow};

const KINDS: [SampleKind; 6] = [SampleKind::Sale, SampleKind::Void, SampleKind::Refund, SampleKind::ReportFull, SampleKind::ReportProducts, SampleKind::ReportSummary];

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    printing: Rc<Printing>,
    /// The page's settings as opened or last saved (None until it has been opened).
    clean: Rc<RefCell<Option<Values>>>,
    /// The import shown for confirmation.
    pending: Rc<RefCell<Option<ImportPlan>>>,
}

#[derive(Clone)]
pub struct ReceiptPage(Env);

impl ReceiptPage {
    /// Opening the page shows what is saved, unless there are unsaved edits here.
    pub fn load(&self, win: &SupervisorWindow) {
        if self.is_dirty() {
            self.0.refresh(win);
            self.0.show_logo(win); // the guess at the printer follows the paper width
            return;
        }
        self.0.load(win);
    }

    pub fn is_dirty(&self) -> bool {
        let Some(win) = self.0.weak.upgrade() else { return false };
        self.0.clean.borrow().as_ref().is_some_and(|clean| self.0.on_screen(&win) != *clean)
    }
}

fn status(win: &SupervisorWindow, ok: bool, text: &str) {
    let s = win.global::<ReceiptState>();
    s.set_status_ok(ok);
    s.set_status(text.into());
}

fn strings<'a>(items: impl IntoIterator<Item = &'a str>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn pick<'a>(choices: &[&'a str], index: i32) -> &'a str {
    choices[(index.max(0) as usize).min(choices.len() - 1)]
}

fn place(choices: &[&str], value: &str) -> i32 {
    choices.iter().position(|c| *c == value).unwrap_or(0) as i32
}

/// The dots as a picture at the printed proportions.
fn dots_image(rows: &[Vec<bool>], kind: LogoKind) -> Image {
    let (w, h) = (rows.first().map_or(0, Vec::len), rows.len());
    // a dot matrix's dots are taller than they are wide
    let shown_h = if kind == LogoKind::Dot { (h as f64 * 80.0 / 72.0).round() as usize } else { h };
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(w as u32, shown_h as u32);
    for (i, px) in buffer.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let v = if rows[(y * h / shown_h).min(h - 1)][x] { 0 } else { 255 };
        *px = Rgb8Pixel { r: v, g: v, b: v };
    }
    Image::from_rgb8(buffer)
}

impl Env {
    fn config(&self) -> &dyn ConfigRepository {
        &*self.ctx.config
    }

    /// The page's own settings as the widgets show them.
    fn on_screen(&self, win: &SupervisorWindow) -> Values {
        let s = win.global::<ReceiptState>();
        let flag = |on: bool| if on { "1" } else { "0" }.to_string();
        let width = STANDARD_WIDTHS_MM.get(s.get_width_index().max(0) as usize).copied().unwrap_or(76);
        let margin = s.get_margin().trim().to_string();
        let feed = s.get_feed().trim().to_string();
        let values = [
            width.to_string(),
            s.get_columns().trim().to_string(),
            if margin.is_empty() { "0".into() } else { margin },
            match (s.get_set_feed(), feed.is_empty()) {
                (false, _) => String::new(),
                (true, true) => "2".into(),
                (true, false) => feed,
            },
            flag(s.get_form_feed()),
            flag(s.get_escpos()),
            flag(s.get_cutter()),
            pick(&["a", "b"], s.get_font_index()).to_string(),
            pick(&HEADING_SIZES, s.get_heading_index()).to_string(),
            pick(&TOTAL_SIZES, s.get_total_index()).to_string(),
            flag(s.get_show_address()),
            flag(s.get_show_phone()),
            flag(s.get_show_trn()),
            flag(s.get_show_cashier()),
            s.get_header().trim_end().to_string(),
            s.get_footer().trim_end().to_string(),
            pick(&DIVIDER_CHOICES, s.get_divider_index()).to_string(),
            "raw".to_string(),
        ];
        PAGE_KEYS.iter().map(|(k, _)| k.to_string()).zip(values).collect()
    }

    /// Every setting: the saved ones with what is on screen over them.
    fn collected(&self, win: &SupervisorWindow) -> Result<Values, String> {
        let mut values = load_values(self.config()).map_err(|e| e.to_string())?;
        values.extend(self.on_screen(win));
        Ok(values)
    }

    fn show(&self, win: &SupervisorWindow, v: &Values) {
        let s = win.global::<ReceiptState>();
        let get = |k: &str| v.get(k).map_or("", String::as_str);
        let mm = get("receipt_paper_width_mm").trim().parse::<f64>().unwrap_or(76.0);
        let closest = (0..STANDARD_WIDTHS_MM.len()).min_by_key(|i| (f64::from(STANDARD_WIDTHS_MM[*i]) - mm).abs() as i64).unwrap_or(0);
        s.set_width_index(closest as i32);
        s.set_columns(get("receipt_columns").into());
        s.set_margin(get("receipt_left_margin").into());
        s.set_set_feed(!get("receipt_feed_lines").trim().is_empty());
        s.set_feed(get("receipt_feed_lines").into());
        s.set_form_feed(get("receipt_form_feed") != "0");
        s.set_escpos(get("receipt_printer_escpos") == "1");
        s.set_cutter(get("receipt_printer_has_cutter") != "0");
        s.set_font_index(place(&["a", "b"], get("receipt_font")));
        s.set_heading_index(place(&HEADING_SIZES, get("receipt_heading_size")));
        s.set_total_index(place(&TOTAL_SIZES, get("receipt_total_size")));
        s.set_show_address(get("receipt_show_address") != "0");
        s.set_show_phone(get("receipt_show_phone") != "0");
        s.set_show_trn(get("receipt_show_trn") != "0");
        s.set_show_cashier(get("receipt_show_cashier") != "0");
        s.set_header(get("receipt_header_extra").into());
        s.set_footer(get("receipt_footer_extra").into());
        s.set_divider_index(place(&DIVIDER_CHOICES, get("receipt_divider")));
        let profile = matching_profile(v).and_then(|id| PROFILES.iter().position(|p| p.id == id));
        s.set_profile_index(profile.map_or(0, |i| i as i32 + 1));
        s.set_profile_note(profile.map_or("", |i| PROFILES[i].description).into());
    }

    fn load(&self, win: &SupervisorWindow) {
        let values = match load_values(self.config()) {
            Ok(v) => v,
            Err(e) => return status(win, false, &format!("Could not read the receipt settings: {e}")),
        };
        let s = win.global::<ReceiptState>();
        s.set_profile_options(strings(std::iter::once("Choose a printer type to fill in suggested values…").chain(PROFILES.iter().map(|p| p.name))));
        let widths: Vec<String> = STANDARD_WIDTHS_MM.iter().map(|w| format!("{w} mm")).collect();
        s.set_width_options(strings(widths.iter().map(String::as_str)));
        let dividers: Vec<String> = DIVIDER_CHOICES.iter().map(|c| c.repeat(12)).collect();
        s.set_divider_options(strings(dividers.iter().map(String::as_str)));
        s.set_can_browse(cfg!(windows));
        s.set_width_note("".into());
        s.set_cal_open(false);
        s.set_io_confirm(false);
        s.set_io_message("".into());
        s.set_logo_path("".into());
        s.set_logo_error("".into());
        self.show(win, &values);
        *self.clean.borrow_mut() = Some(self.on_screen(win));
        status(win, true, "");
        self.show_logo(win);
        self.refresh(win);
    }

    /// The preview, the columns hint and the setup code.
    fn refresh(&self, win: &SupervisorWindow) {
        let s = win.global::<ReceiptState>();
        let values = match self.collected(win) {
            Ok(v) => v,
            Err(e) => return status(win, false, &format!("Preview unavailable: {e}")),
        };
        let layout = layout_from_values(&values);
        let fold = fold_target_from_values(&values);
        let real = self.ctx.config.business_details().unwrap_or_default();
        let currency = self.ctx.config.get("currency_symbol").ok().flatten().filter(|c| !c.is_empty()).unwrap_or_else(|| "$".into());
        let gct = TaxCurrency::load(&*self.ctx.config).map(|t| t.gct_pct).unwrap_or(16.5);
        let kind = KINDS[(s.get_kind_index().max(0) as usize).min(KINDS.len() - 1)];
        let now = chrono::Local::now().format("%d/%m/%Y %H:%M").to_string();
        let raw = preview_lines(kind, &sample_biz(&real), &currency, &layout, &now, gct);
        let lines: Vec<PreviewLine> = finalize_lines(&raw, &layout, FinishOverrides::default(), fold)
            .iter()
            .map(|l| {
                let kind = l.kind.name();
                let heading = layout.escpos && kind == "biz_name";
                let total = layout.escpos && kind == "total";
                PreviewLine {
                    text: l.text.as_str().into(),
                    bold: layout.escpos && matches!(kind, "biz_name" | "title" | "total"),
                    large: heading && layout.heading_size == "double",
                    tall: (heading && layout.heading_size == "tall") || (total && layout.total_size == "tall"),
                }
            })
            .collect();
        s.set_preview(ModelRc::new(VecModel::from(lines)));
        let ruler: String = (1..=layout.columns)
            .map(|i| if i % 10 == 0 { char::from_digit(i / 10 % 10, 10).unwrap_or('0') } else if i % 5 == 0 { '·' } else { '-' })
            .collect();
        s.set_ruler(ruler.into());
        s.set_columns_shown(layout.columns as i32);
        let width = values.get("receipt_paper_width_mm").cloned().unwrap_or_default();
        let auto = columns_from_settings(&width, "", &layout.font);
        s.set_columns_hint(format!("Auto = {auto} columns for {width} mm paper{}", if layout.font == "b" { " in Font B." } else { "." }).into());
        let sizes = if layout.escpos {
            format!(" · Font {} · name: {} · total: {}", layout.font.to_uppercase(), layout.heading_size, layout.total_size)
        } else {
            " · the printer's own font".to_string()
        };
        let folded = match fold {
            Some(FoldTarget::Ascii) => " · characters folded to ASCII",
            Some(FoldTarget::Cp437) => " · characters folded to CP437",
            None => "",
        };
        s.set_preview_info(format!("{} columns on the paper · {} for text{sizes}{folded}", layout.columns, layout.width()).into());
        if let Ok(saved) = load_values(self.config()) {
            s.set_setup_code(setup_code(&saved).into());
        }
    }

    fn edited(&self, win: &SupervisorWindow) {
        status(win, true, if self.clean.borrow().as_ref().is_some_and(|c| *c != self.on_screen(win)) { "Unsaved changes" } else { "" });
        self.refresh(win);
    }

    fn apply_profile(&self, win: &SupervisorWindow) {
        let index = win.global::<ReceiptState>().get_profile_index();
        let Some(profile) = usize::try_from(index - 1).ok().and_then(|i| PROFILES.get(i)).and_then(|p| get_profile(p.id)) else { return };
        let Ok(mut values) = self.collected(win) else { return };
        values.extend(profile.values.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self.show(win, &values);
        let s = win.global::<ReceiptState>();
        s.set_profile_index(index);
        s.set_profile_note(profile.description.into());
        self.edited(win);
    }

    fn reset(&self, win: &SupervisorWindow) {
        let Ok(mut values) = self.collected(win) else { return };
        reset_layout(&mut values);
        self.show(win, &values);
        self.edited(win);
    }

    fn detect(&self, win: &SupervisorWindow) {
        let name = self.ctx.config.get("receipt_printer_name").ok().flatten().unwrap_or_default();
        let (message, chosen) = detect_result(self.ctx.printers.reported_width_mm(&name));
        let s = win.global::<ReceiptState>();
        if let Some(mm) = chosen {
            s.set_width_index(STANDARD_WIDTHS_MM.iter().position(|w| i64::from(*w) == mm).unwrap_or(2) as i32);
            self.edited(win);
        }
        s.set_width_note(message.into());
    }

    fn save(&self, win: &SupervisorWindow) -> bool {
        let saved = self.collected(win).and_then(|v| checked_pairs(&v)).and_then(|pairs| self.ctx.config.set_many(&pairs).map_err(|e| format!("Could not save: {e}")));
        match saved {
            Ok(()) => {
                *self.clean.borrow_mut() = Some(self.on_screen(win));
                self.refresh(win);
                status(win, true, "✓  Saved.");
                true
            }
            Err(e) => {
                status(win, false, &e);
                false
            }
        }
    }

    /// Prints the sample shown, with the saved layout: unsaved changes are saved first.
    fn test(&self, win: &SupervisorWindow) {
        let dirty = self.clean.borrow().as_ref().is_some_and(|c| *c != self.on_screen(win));
        if dirty && !self.save(win) {
            return;
        }
        let kind = KINDS[(win.global::<ReceiptState>().get_kind_index().max(0) as usize).min(KINDS.len() - 1)];
        let build = || -> Result<_, String> {
            let s = PrintSettings::load(self.config()).map_err(|e| e.to_string())?;
            let real = self.ctx.config.business_details().map_err(|e| e.to_string())?;
            let currency = self.ctx.config.get("currency_symbol").ok().flatten().filter(|c| !c.is_empty()).unwrap_or_else(|| "$".into());
            let gct = TaxCurrency::load(&*self.ctx.config).map(|t| t.gct_pct).unwrap_or(16.5);
            let now = chrono::Local::now().format("%d/%m/%Y %H:%M").to_string();
            let prepared = finish(&preview_lines(kind, &sample_biz(&real), &currency, &s.layout, &now, gct), &s);
            // only the sale sample behaves like a sale: the drawer, and the logo
            let sale = kind == SampleKind::Sale;
            let mut job = receipt_job(&prepared, &s, s.drawer_if_enabled(sale && s.drawer_on_cash_sale), None);
            if sale {
                job.logo = Logo::load(self.config()).print_bytes();
            }
            Ok(job)
        };
        match build() {
            Ok(job) => {
                self.printing.submit(job);
                status(win, true, "✓  Test print sent to the receipt printer.");
            }
            Err(e) => status(win, false, &format!("Could not print: {e}")),
        }
    }

    // ── calibration ──

    /// Opens the wizard. The sheets use the saved settings, so unsaved changes are saved first.
    fn calibrate(&self, win: &SupervisorWindow) {
        let dirty = self.clean.borrow().as_ref().is_some_and(|c| *c != self.on_screen(win));
        if dirty && !self.save(win) {
            return;
        }
        let Ok(values) = self.collected(win) else { return };
        let s = win.global::<ReceiptState>();
        s.set_cal_columns(layout_from_values(&values).columns.clamp(16, 80).to_string().into());
        s.set_cal_columns_typed(false);
        s.set_cal_last_line("".into());
        s.set_cal_feed_hint("".into());
        s.set_cal_message("".into());
        s.set_cal_has_cutter(s.get_cutter());
        s.set_cal_open(true);
    }

    fn print_sheet(&self, win: &SupervisorWindow, sheet: i32) {
        let lines = match sheet {
            0 => calibration::ruler_lines(),
            1 => calibration::feed_test_lines(),
            _ => calibration::style_test_lines(),
        };
        let s = win.global::<ReceiptState>();
        match PrintSettings::load(self.config()) {
            Ok(settings) => {
                // one copy, no drawer, and nothing added that would distort the measurement
                let prepared = finish_unadjusted(&lines, &settings, None, None);
                self.printing.submit(receipt_job(&prepared, &settings, None, Some(1)));
                s.set_cal_failed(false);
                s.set_cal_message("✓  Sent to the receipt printer.".into());
            }
            Err(e) => {
                s.set_cal_failed(true);
                s.set_cal_message(format!("Could not print: {e}").into());
            }
        }
    }

    fn cal_typed(&self, win: &SupervisorWindow) {
        let s = win.global::<ReceiptState>();
        let hint = match calibration::results(None, &s.get_cal_last_line()) {
            Ok((_, Some(1))) => "→ feed 1 blank line".to_string(),
            Ok((_, Some(n))) => format!("→ feed {n} blank lines"),
            _ => String::new(),
        };
        s.set_cal_feed_hint(hint.into());
        s.set_cal_message("".into());
    }

    /// Only the answers actually given change anything; they still need Save.
    fn use_results(&self, win: &SupervisorWindow) {
        let s = win.global::<ReceiptState>();
        let typed = s.get_cal_columns_typed().then(|| s.get_cal_columns());
        match calibration::results(typed.as_deref(), &s.get_cal_last_line()) {
            Ok((columns, feed)) => {
                if let Some(c) = columns {
                    s.set_columns(c.to_string().into());
                }
                if let Some(f) = feed {
                    s.set_set_feed(true);
                    s.set_feed(f.to_string().into());
                }
                s.set_cal_open(false);
                if columns.is_some() || feed.is_some() {
                    self.refresh(win);
                    status(win, true, "Calibration results applied — check the preview, then Save.");
                }
            }
            Err(e) => {
                s.set_cal_failed(true);
                s.set_cal_message(e.into());
            }
        }
    }

    // ── setup file ──

    fn io_say(&self, win: &SupervisorWindow, ok: bool, text: &str) {
        let s = win.global::<ReceiptState>();
        s.set_io_failed(!ok);
        s.set_io_message(text.into());
    }

    /// The file to use: the Windows file box, or elsewhere the path typed on the page.
    #[cfg(windows)]
    fn setup_file(&self, _win: &SupervisorWindow, save: bool) -> Option<std::path::PathBuf> {
        let dialog = rfd::FileDialog::new().add_filter("Receipt setup", &["json"]);
        if save {
            dialog.set_title("Export receipt setup").set_file_name("receipt-setup.json").save_file()
        } else {
            dialog.set_title("Import receipt setup").pick_file()
        }
    }

    #[cfg(not(windows))]
    fn setup_file(&self, win: &SupervisorWindow, _save: bool) -> Option<std::path::PathBuf> {
        let typed = win.global::<ReceiptState>().get_io_path();
        let typed = typed.trim().trim_matches('"');
        if typed.is_empty() {
            self.io_say(win, false, "Type the file's full path first.");
            return None;
        }
        Some(typed.into())
    }

    /// Exports what is on screen, saved or not (as Python does).
    fn export(&self, win: &SupervisorWindow) {
        let s = win.global::<ReceiptState>();
        let text = self.collected(win).and_then(|values| {
            let business = if s.get_io_business() { Some(self.ctx.config.business_details().map_err(|e| e.to_string())?) } else { None };
            Ok(export_setup(&values, s.get_io_hardware(), s.get_io_name(), business.as_ref()))
        });
        let text = match text {
            Ok(t) => t,
            Err(e) => return self.io_say(win, false, &format!("Could not export: {e}")),
        };
        let Some(path) = self.setup_file(win, true) else { return };
        match std::fs::write(&path, text) {
            Ok(()) => self.io_say(win, true, &format!("✓  Exported to {}", path.display())),
            Err(e) => self.io_say(win, false, &format!("Could not export: {e}")),
        }
    }

    /// Reads a file and shows what it would change; nothing is written yet.
    fn import(&self, win: &SupervisorWindow) {
        let Some(path) = self.setup_file(win, false) else { return };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => return self.io_say(win, false, &format!("Could not read the file: {e}")),
        };
        let current = load_values(self.config()).and_then(|v| Ok((v, self.ctx.config.business_details()?)));
        let (values, business) = match current {
            Ok(c) => c,
            Err(e) => return self.io_say(win, false, &format!("Could not read the current settings: {e}")),
        };
        match plan_import(&text, &values, &business) {
            Err(errors) => self.io_say(win, false, &format!("Nothing was changed.\n• {}", errors.join("\n• "))),
            Ok(plan) if plan.changes.is_empty() => self.io_say(win, true, "This setup matches the current one — nothing to change."),
            Ok(plan) => {
                let mut summary = format!("These settings will change:\n\n• {}", plan.changes.join("\n• "));
                if !plan.skipped.is_empty() {
                    summary.push_str(&format!("\n\nIgnored (not used by this version): {}", plan.skipped.join(", ")));
                }
                if self.clean.borrow().as_ref().is_some_and(|c| *c != self.on_screen(win)) {
                    summary.push_str("\n\nYour unsaved edits on this page will be replaced.");
                }
                *self.pending.borrow_mut() = Some(plan);
                let s = win.global::<ReceiptState>();
                s.set_io_message("".into());
                s.set_io_summary(summary.into());
                s.set_io_confirm(true);
            }
        }
    }

    /// All of the shown changes, in one transaction.
    fn apply_import(&self, win: &SupervisorWindow) {
        win.global::<ReceiptState>().set_io_confirm(false);
        let Some(plan) = self.pending.borrow_mut().take() else { return };
        let mut settings = plan.settings;
        let result = match plan.business {
            Some(b) => {
                settings.push(("business_subtitle".into(), b.subtitle));
                let info = BusinessInfo { name: b.name, address: b.address, phone: b.phone, email: b.email, tax_id: b.tax_id, receipt_footer: b.receipt_footer };
                self.ctx.config.apply_setup(&info, &settings)
            }
            None => self.ctx.config.set_many(&settings),
        };
        match result {
            Ok(()) => {
                self.load(win);
                self.io_say(win, true, "✓  Setup imported.");
            }
            Err(e) => self.io_say(win, false, &format!("Import failed, nothing was changed: {e}")),
        }
    }

    // ── logo ──

    fn show_logo(&self, win: &SupervisorWindow) {
        let logo = Logo::load(self.config());
        let s = win.global::<ReceiptState>();
        let dots = logo.dots();
        s.set_has_logo(dots.is_some());
        s.set_logo_image(dots.map(|d| dots_image(&d, logo.kind)).unwrap_or_default());
        s.set_logo_on(logo.print);
        s.set_logo_kind_index(i32::from(logo.kind == LogoKind::Dot));
        s.set_logo_size_index(i32::from(logo.medium));
    }

    fn logo_changed(&self, win: &SupervisorWindow) {
        let s = win.global::<ReceiptState>();
        let mut pairs = vec![(KEY_ON.to_string(), if s.get_logo_on() { "1" } else { "0" }.to_string())];
        // only save the printer and size once they differ from what is guessed from the paper
        let now = Logo::load(self.config());
        if (s.get_logo_kind_index() == 1) != (now.kind == LogoKind::Dot) {
            pairs.push((KEY_KIND.into(), pick(&["thermal", "dot"], s.get_logo_kind_index()).into()));
        }
        if s.get_logo_kind_index() == 0 && (s.get_logo_size_index() == 1) != now.medium {
            pairs.push((KEY_SIZE.into(), pick(&["small", "medium"], s.get_logo_size_index()).into()));
        }
        let result = self.ctx.config.set_many(&pairs);
        s.set_logo_error(result.err().map(|e| format!("Could not save: {e}")).unwrap_or_default().into());
        self.show_logo(win);
    }

    fn load_logo(&self, win: &SupervisorWindow, path: &std::path::Path) {
        let result = import_logo(self.config(), path);
        let s = win.global::<ReceiptState>();
        if result.is_ok() {
            s.set_logo_path("".into());
        }
        s.set_logo_error(result.err().unwrap_or_default().into());
        self.show_logo(win);
    }

    fn remove(&self, win: &SupervisorWindow) {
        let result = remove_logo(self.config());
        win.global::<ReceiptState>().set_logo_error(result.err().unwrap_or_default().into());
        self.show_logo(win);
    }

    #[cfg(windows)]
    fn browse(&self, win: &SupervisorWindow) {
        if let Some(path) = rfd::FileDialog::new().set_title("Choose the logo").add_filter("Pictures", &["png", "jpg", "jpeg", "bmp"]).pick_file() {
            self.load_logo(win, &path);
        }
    }

    /// Elsewhere the button is hidden: the path box does the job.
    #[cfg(not(windows))]
    fn browse(&self, _win: &SupervisorWindow) {}
}

/// Connects the page to settings, printers and the print worker.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, printing: Rc<Printing>) -> ReceiptPage {
    let env = Env { weak: win.as_weak(), ctx, printing, clean: Rc::default(), pending: Rc::default() };
    let s = win.global::<ReceiptState>();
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
    on!(on_preview_changed, |e, w| e.refresh(&w));
    on!(on_profile_chosen, |e, w| e.apply_profile(&w));
    on!(on_detect, |e, w| e.detect(&w));
    on!(on_reset, |e, w| e.reset(&w));
    on!(on_save, |e, w| {
        e.save(&w);
    });
    on!(on_test, |e, w| e.test(&w));
    on!(on_cal_start, |e, w| e.calibrate(&w));
    let cal = env.clone();
    s.on_cal_print(move |sheet| {
        if let Some(w) = cal.weak.upgrade() {
            cal.print_sheet(&w, sheet);
        }
    });
    on!(on_cal_typed, |e, w| e.cal_typed(&w));
    on!(on_cal_use, |e, w| e.use_results(&w));
    on!(on_io_export, |e, w| e.export(&w));
    on!(on_io_import, |e, w| e.import(&w));
    on!(on_io_apply, |e, w| e.apply_import(&w));
    on!(on_logo_browse, |e, w| e.browse(&w));
    on!(on_logo_load, |e, w| {
        let path = w.global::<ReceiptState>().get_logo_path();
        let path = path.trim().trim_matches('"');
        if !path.is_empty() {
            e.load_logo(&w, std::path::Path::new(path));
        }
    });
    on!(on_logo_remove, |e, w| e.remove(&w));
    on!(on_logo_changed, |e, w| e.logo_changed(&w));
    ReceiptPage(env)
}
