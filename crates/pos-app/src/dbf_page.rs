//! Data > Import: choose a file, see what would happen, then do it (after a backup).

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{dbf, ConfigRepository};
use pos_db::{backup::Backups, ImportOptions};
use slint::ComponentHandle;

use crate::{dialogs, supervisor::Ctx, DbfState, SupervisorWindow};

fn options(s: &DbfState, ctx: &Ctx) -> ImportOptions {
    let tracking = ctx.config.get_bool("stock_tracking", false).unwrap_or(false);
    ImportOptions {
        create: s.get_create(),
        update: s.get_update(),
        keep_names: s.get_keep_names(),
        price: s.get_price(),
        keep_shelf_price: s.get_keep_shelf(),
        cost: s.get_cost(),
        gct: s.get_gct(),
        groups: s.get_groups(),
        discounts: s.get_discounts(),
        stock: s.get_stock() && tracking,
        gct_rate: ctx.config.get_float("gct_rate", 0.165).unwrap_or(0.165),
    }
}

/// A safety copy first, when the shop has backup folders and asks for one before imports.
fn backup(ctx: &Ctx) -> Result<&'static str, String> {
    let none = "No backup was made: set up a folder under Data > Backup.";
    let Some(home) = ctx.receipts.as_ref().and_then(|r| r.parent()) else { return Ok(none) };
    let backups = Backups::new(home);
    let settings = backups.settings();
    if !settings.before_import || !settings.destinations.iter().any(|d| d.enabled) {
        return Ok(none);
    }
    match backups.create("pre-import", chrono::Local::now().naive_local()) {
        Some(e) if e.ok => Ok("A backup was made first."),
        _ => Err("Nothing was imported: the backup before it failed. See Data > Backup.".into()),
    }
}

fn process(win: &SupervisorWindow, ctx: &Ctx, path: &std::path::Path, commit: bool) {
    let s = win.global::<DbfState>();
    let result = (|| -> Result<String, String> {
        let data = std::fs::read(path).map_err(|e| format!("Could not read the file: {e}"))?;
        let rows = dbf::read(&data)?;
        let note = if commit { backup(ctx)? } else { "" };
        let r = ctx.products.import_dbf(&rows, options(&s, ctx), commit).map_err(|e| e.to_string())?;
        let head = if commit { "Imported." } else { "Check only, nothing has changed yet. Import would:" };
        Ok(format!(
            "{head} {note}\n{} added, {} updated, {} skipped.\n{} repeated barcodes (the later row wins). {} priced at zero.\n{} linked products (cases, groups) keep their price.\n{} GCT items: today's GCT on the old price does not give the old shelf price.",
            r.created, r.updated, r.skipped, r.repeated, r.zero_price, r.linked, r.price_differs
        ))
    })();
    s.set_failed(result.is_err());
    s.set_ready(!commit && result.is_ok());
    s.set_report(result.unwrap_or_else(|e| e).into());
}

pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>) {
    let chosen = Rc::new(RefCell::new(None::<std::path::PathBuf>));
    let s = win.global::<DbfState>();
    {
        let (weak, ctx, chosen) = (win.as_weak(), ctx.clone(), chosen.clone());
        s.on_choose(move || {
            let (Some(win), Some(path)) = (weak.upgrade(), dialogs::open("Old system stock file", dialogs::DBF)) else { return };
            win.global::<DbfState>().set_file(path.display().to_string().into());
            process(&win, &ctx, &path, false);
            *chosen.borrow_mut() = Some(path);
        });
    }
    for commit in [false, true] {
        let (weak, ctx, chosen) = (win.as_weak(), ctx.clone(), chosen.clone());
        let act = move || {
            let path = chosen.borrow().clone();
            if let (Some(win), Some(path)) = (weak.upgrade(), path) {
                process(&win, &ctx, &path, commit);
            }
        };
        if commit {
            s.on_run(act);
        } else {
            s.on_check(act);
        }
    }
}
