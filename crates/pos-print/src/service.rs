//! The print worker. Sales never wait for a printer: jobs go on a queue and one worker thread sends
//! them one at a time, in the order they were queued, so receipts come out in sale order and a slow,
//! offline or unreachable printer can't freeze the till. A failure is reported through a callback
//! (the app shows a "Printer Error" warning); it never touches the sale.

use std::{
    sync::{
        mpsc::{self, Sender},
        Arc, Condvar, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    job::{run_job, PrintJob},
    transport::Transport,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintEvent {
    /// A job could not be printed. `message` already starts with the job's label.
    Failed { message: String },
    /// The receipt printed but the cash drawer would not open.
    DrawerFailed { message: String },
}

pub struct PrintService {
    tx: Option<Sender<PrintJob>>,
    /// Jobs queued or running.
    pending: Arc<(Mutex<usize>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl PrintService {
    /// Starts the worker. `on_event` is called on the worker thread.
    pub fn start(transport: Arc<dyn Transport>, on_event: Arc<dyn Fn(PrintEvent) + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel::<PrintJob>();
        let pending: Arc<(Mutex<usize>, Condvar)> = Arc::new((Mutex::new(0), Condvar::new()));
        let worker_pending = pending.clone();
        let worker = std::thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                match run_job(&*transport, &job) {
                    Ok(None) => {}
                    Ok(Some(kick)) => on_event(PrintEvent::DrawerFailed { message: format!("{}{kick}", job.label) }),
                    Err(e) => on_event(PrintEvent::Failed { message: format!("{}{e}", job.label) }),
                }
                let (count, cv) = &*worker_pending;
                *count.lock().unwrap() -= 1;
                cv.notify_all();
            }
        });
        Self { tx: Some(tx), pending, worker: Some(worker) }
    }

    /// Queues a job and returns at once.
    pub fn submit(&self, job: PrintJob) {
        let (count, _) = &*self.pending;
        *count.lock().unwrap() += 1;
        if let Some(tx) = &self.tx {
            if tx.send(job).is_err() {
                *count.lock().unwrap() -= 1; // the worker is gone: nothing will ever print it
            }
        }
    }

    /// Waits until every queued job has been sent (or `timeout` passes): used when the program
    /// closes, so a receipt still in the queue isn't dropped. Returns whether the queue is empty.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let (count, cv) = &*self.pending;
        let deadline = Instant::now() + timeout;
        let mut n = count.lock().unwrap();
        while *n > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            n = cv.wait_timeout(n, left).unwrap().0;
        }
        true
    }
}

impl Drop for PrintService {
    fn drop(&mut self) {
        self.tx.take(); // lets the worker finish what is queued and stop
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
