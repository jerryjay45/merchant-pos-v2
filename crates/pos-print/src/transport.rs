//! How bytes reach a printer. One RAW job per send, exactly like the Python app:
//! Windows hands the bytes to the print spooler (`OpenPrinter` / `StartDocPrinter` "RAW" /
//! `WritePrinter`), other systems pipe them to `lpr -l`.

use std::{
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Printing failed. The message is shown to the cashier, so it says what happened in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterError(pub String);

impl fmt::Display for PrinterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PrinterError {}

pub trait Transport: Send + Sync {
    /// Sends one raw job to the print queue (blank = the system default printer).
    fn send(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError>;
}

// ───────────────────────────── the real printer ─────────────────────────────

/// The operating system's print spooler.
#[derive(Debug, Clone)]
pub struct SystemTransport {
    /// The `lpr` command on Linux and macOS (a different path can be given for tests).
    pub lpr: String,
    pub timeout_secs: u64,
}

impl Default for SystemTransport {
    fn default() -> Self {
        Self { lpr: "lpr".to_string(), timeout_secs: 10 }
    }
}

#[cfg(windows)]
mod win {
    use super::PrinterError;
    use std::{ffi::c_void, ptr};
    use windows_sys::Win32::{
        Foundation::{GetLastError, HANDLE},
        Graphics::Printing::{
            ClosePrinter, EndDocPrinter, EndPagePrinter, GetDefaultPrinterW, OpenPrinterW, StartDocPrinterW, StartPagePrinter, WritePrinter, DOC_INFO_1W,
        },
        System::Diagnostics::Debug::{FormatMessageW, FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS},
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// What Windows says about an error code ("The printer name is invalid.").
    fn describe(code: u32) -> String {
        let mut buf = [0u16; 512];
        // SAFETY: the buffer is valid for 512 UTF-16 units and FormatMessageW writes at most that many.
        let n = unsafe { FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, ptr::null(), code, 0, buf.as_mut_ptr(), buf.len() as u32, ptr::null()) };
        let text = String::from_utf16_lossy(&buf[..n as usize]);
        let text = text.trim();
        if text.is_empty() { format!("error {code}") } else { format!("{text} (error {code})") }
    }

    fn fail(step: &str) -> PrinterError {
        // SAFETY: GetLastError only reads the calling thread's last error.
        let code = unsafe { GetLastError() };
        PrinterError(format!("{step} failed: {}", describe(code)))
    }

    /// The name of the system default printer.
    fn default_printer() -> Result<String, PrinterError> {
        let mut len: u32 = 0;
        // SAFETY: the first call only asks how long the name is.
        unsafe { GetDefaultPrinterW(ptr::null_mut(), &mut len) };
        if len == 0 {
            return Err(PrinterError("No default printer is set on this PC. Choose a printer in Printer Setup.".into()));
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: the buffer holds `len` UTF-16 units, as the first call said was needed.
        if unsafe { GetDefaultPrinterW(buf.as_mut_ptr(), &mut len) } == 0 {
            return Err(fail("Finding the default printer"));
        }
        Ok(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
    }

    /// One RAW job: open the queue, start a document, write the bytes, close everything.
    pub fn send_raw(queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        let name = if queue.trim().is_empty() { default_printer()? } else { queue.trim().to_string() };
        let wname = wide(&name);
        let mut printer: HANDLE = ptr::null_mut();
        // SAFETY: `wname` is NUL-terminated and outlives the call; `printer` receives the handle.
        if unsafe { OpenPrinterW(wname.as_ptr().cast_mut(), &mut printer, ptr::null()) } == 0 {
            return Err(PrinterError(format!("Could not open the printer '{name}': {}", describe(unsafe { GetLastError() }))));
        }
        let mut doc_name = wide("Receipt");
        let mut data_type = wide("RAW");
        let info = DOC_INFO_1W { pDocName: doc_name.as_mut_ptr(), pOutputFile: ptr::null_mut(), pDatatype: data_type.as_mut_ptr() };
        let result = (|| {
            // SAFETY: `info` points at valid, NUL-terminated strings for the duration of the call.
            if unsafe { StartDocPrinterW(printer, 1, (&info as *const DOC_INFO_1W).cast()) } == 0 {
                return Err(fail("Starting the print job"));
            }
            let sent = (|| {
                // SAFETY: the handle is open and the document started.
                if unsafe { StartPagePrinter(printer) } == 0 {
                    return Err(fail("Starting the page"));
                }
                let mut written: u32 = 0;
                // SAFETY: `data` is valid for `data.len()` bytes.
                let ok = unsafe { WritePrinter(printer, data.as_ptr().cast::<c_void>(), data.len() as u32, &mut written) };
                let write_err = if ok == 0 || written as usize != data.len() { Some(fail("Sending to the printer")) } else { None };
                // SAFETY: closing what was opened above, whatever happened in between.
                unsafe { EndPagePrinter(printer) };
                write_err.map_or(Ok(()), Err)
            })();
            // SAFETY: the document was started.
            unsafe { EndDocPrinter(printer) };
            sent
        })();
        // SAFETY: the handle was opened above.
        unsafe { ClosePrinter(printer) };
        result
    }
}

#[cfg(not(windows))]
impl SystemTransport {
    fn send_lpr(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        use std::{
            io::Write,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        let mut cmd = Command::new(&self.lpr);
        cmd.arg("-l");
        if !queue.trim().is_empty() {
            cmd.args(["-P", queue.trim()]);
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| PrinterError(e.to_string()))?;
        let mut stdin = child.stdin.take().ok_or_else(|| PrinterError("could not open the printer command".into()))?;
        let bytes = data.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&bytes));
        let deadline = Instant::now() + Duration::from_secs(self.timeout_secs);
        let status = loop {
            match child.try_wait().map_err(|e| PrinterError(e.to_string()))? {
                Some(s) => break s,
                None if Instant::now() > deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(PrinterError(format!("The print command timed out after {} seconds", self.timeout_secs)));
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let _ = writer.join();
        if !status.success() {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut e, &mut err);
            }
            return Err(PrinterError(format!("lpr error: {}", err.trim())));
        }
        Ok(())
    }
}

impl Transport for SystemTransport {
    fn send(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        #[cfg(windows)]
        {
            win::send_raw(queue, data)
        }
        #[cfg(not(windows))]
        {
            self.send_lpr(queue, data)
        }
    }
}

// ───────────────────────────── stand-ins ─────────────────────────────

/// Writes every job to a file instead of a printer: for trying the app without hardware, and for
/// looking at exactly what would be sent. Files are named `job-0001.bin`, `job-0002.bin`, ...
#[derive(Debug)]
pub struct FileTransport {
    dir: PathBuf,
    next: Mutex<u32>,
}

impl FileTransport {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), next: Mutex::new(1) }
    }
}

impl Transport for FileTransport {
    fn send(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| PrinterError(e.to_string()))?;
        let mut n = self.next.lock().unwrap();
        let path = self.dir.join(format!("job-{:04}.bin", *n));
        *n += 1;
        std::fs::write(&path, data).map_err(|e| PrinterError(format!("{}: {e}", path.display())))?;
        std::fs::write(path.with_extension("queue.txt"), queue).map_err(|e| PrinterError(e.to_string()))
    }
}

/// A printer that remembers what it was sent, and can be told to fail. For tests.
#[derive(Debug, Clone, Default)]
pub struct MockTransport {
    pub sent: Arc<Mutex<Vec<(String, Vec<u8>)>>>,
    /// Fail every send with this message while set.
    pub fail_with: Arc<Mutex<Option<String>>>,
    /// Fail only the Nth send (1-based), once, with this message.
    pub fail_nth: Arc<Mutex<Option<(usize, String)>>>,
    /// Slow every send down (so a test can see the order and the waiting).
    pub delay_ms: Arc<Mutex<u64>>,
}

impl MockTransport {
    pub fn jobs(&self) -> Vec<(String, Vec<u8>)> {
        self.sent.lock().unwrap().clone()
    }
}

impl Transport for MockTransport {
    fn send(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        let delay = *self.delay_ms.lock().unwrap();
        if delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        if let Some(msg) = self.fail_with.lock().unwrap().clone() {
            return Err(PrinterError(msg));
        }
        let count = self.sent.lock().unwrap().len() + 1;
        let mut nth = self.fail_nth.lock().unwrap();
        if let Some((n, msg)) = nth.clone() {
            if n == count {
                *nth = None;
                // the attempt counts even though it failed
                self.sent.lock().unwrap().push((format!("FAILED {queue}"), Vec::new()));
                return Err(PrinterError(msg));
            }
        }
        self.sent.lock().unwrap().push((queue.to_string(), data.to_vec()));
        Ok(())
    }
}
