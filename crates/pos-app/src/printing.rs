//! The app's print worker and its warning. Sales never wait for a printer: jobs are queued on a
//! `PrintService` and printed one at a time in order. When one fails, a warning bar appears under
//! the header (it stays until dismissed, never interrupts a dialog, and never touches a sale).

use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};

use pos_print::{PrintEvent, PrintJob, PrintService, Transport};
use slint::{ComponentHandle, Weak};

use crate::SupervisorWindow;

pub struct Printing {
    service: PrintService,
}

/// What the bar says: the newest problem, and how many earlier ones are behind it.
pub fn warning_text(messages: &[String]) -> String {
    match messages {
        [] => String::new(),
        [one] => format!("Printer problem: {one}"),
        [.., last] => format!("Printer problem: {last}  (and {} earlier)", messages.len() - 1),
    }
}

impl Printing {
    /// Starts the worker for this window.
    pub fn start(win: &SupervisorWindow, transport: Arc<dyn Transport>) -> Rc<Printing> {
        let warnings: Arc<Mutex<Vec<String>>> = Arc::default();
        let (weak, sink): (Weak<SupervisorWindow>, _) = (win.as_weak(), warnings.clone());
        let on_event = Arc::new(move |event: PrintEvent| {
            let message = match event {
                PrintEvent::Failed { message } => message,
                // the receipt printed; only the drawer would not open
                PrintEvent::DrawerFailed { message } => format!("The receipt printed, but the cash drawer did not open: {message}"),
            };
            let text = {
                let mut all = sink.lock().unwrap();
                all.push(message);
                warning_text(&all)
            };
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak.upgrade() {
                    win.set_print_warning(text.into());
                }
            });
        });
        let me = Rc::new(Printing { service: PrintService::start(transport, on_event) });
        let weak = win.as_weak();
        win.on_print_warning_dismissed(move || {
            warnings.lock().unwrap().clear();
            if let Some(w) = weak.upgrade() {
                w.set_print_warning("".into());
            }
        });
        me
    }

    /// Queues a print and returns at once.
    pub fn submit(&self, job: PrintJob) {
        self.service.submit(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_shows_the_newest_problem_and_counts_the_earlier_ones() {
        assert_eq!(warning_text(&[]), "");
        assert_eq!(warning_text(&["paper out".into()]), "Printer problem: paper out");
        assert_eq!(warning_text(&["a".into(), "b".into(), "c".into()]), "Printer problem: c  (and 2 earlier)");
    }
}
