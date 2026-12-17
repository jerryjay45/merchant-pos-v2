//! What printers this PC has, and what paper width a driver says it is set to. Python's
//! `list_print_queues` / `detect_reported_width_mm`. Never fails: a PC where this can't be read just
//! gets an empty list or no width, and the page says so.

use pos_core::printer_check::PrintQueue;

use crate::transport::{MockTransport, PrinterError, SystemTransport, Transport};

/// The commands used on Linux and macOS (other paths can be given for tests).
#[derive(Debug, Clone)]
pub struct Commands {
    pub lpstat: String,
    pub lpoptions: String,
}

impl Default for Commands {
    fn default() -> Self {
        Self { lpstat: "lpstat".into(), lpoptions: "lpoptions".into() }
    }
}

/// `device for NAME: port` lines from `lpstat -v`.
pub fn parse_lpstat(output: &str) -> Vec<PrintQueue> {
    output
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("device for ")?;
            // the name runs to the first colon (a queue name can't contain one)
            let (name, port) = rest.split_once(':')?;
            Some(PrintQueue { name: name.to_string(), driver: String::new(), port: port.trim().to_string() })
        })
        .collect()
}

/// `\d+(\.\d+)?` at `i`: the number's end and its value.
fn number_at(b: &[char], i: usize) -> Option<(usize, f64)> {
    let mut j = i;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return None;
    }
    if j + 1 < b.len() && b[j] == '.' && b[j + 1].is_ascii_digit() {
        j += 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
    }
    let text: String = b[i..j].iter().collect();
    text.parse::<f64>().ok().map(|v| (j, v))
}

/// The paper width, in whole millimetres, from `lpoptions -p NAME -l` output: the first
/// `<number> x <number>mm` on a `PageSize` / `media` line (`...Custom.76x297mm...`). Same search as
/// Python's `(\d+(?:\.\d+)?)\s*x\s*\d+(?:\.\d+)?mm`.
pub fn parse_lpoptions_width(output: &str) -> Option<i64> {
    for line in output.lines() {
        let lower = line.to_lowercase();
        if !(lower.starts_with("pagesize") || lower.starts_with("media")) {
            continue;
        }
        let b: Vec<char> = line.chars().collect();
        for start in 0..b.len() {
            let Some((mut j, width)) = number_at(&b, start) else { continue };
            while j < b.len() && b[j].is_whitespace() {
                j += 1;
            }
            if j >= b.len() || b[j] != 'x' {
                continue;
            }
            j += 1;
            while j < b.len() && b[j].is_whitespace() {
                j += 1;
            }
            let Some((end, _)) = number_at(&b, j) else { continue };
            if b[end..].starts_with(&['m', 'm']) {
                return Some(width.round_ties_even() as i64);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn run(program: &str, args: &[&str]) -> Option<String> {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait().ok()? {
            Some(status) => {
                let mut out = String::new();
                if let Some(mut o) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut o, &mut out);
                }
                return status.success().then_some(out);
            }
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[cfg(not(windows))]
pub fn list_queues(cmds: &Commands) -> Vec<PrintQueue> {
    run(&cmds.lpstat, &["-v"]).map(|o| parse_lpstat(&o)).unwrap_or_default()
}

#[cfg(not(windows))]
pub fn reported_width_mm(cmds: &Commands, name: &str) -> Option<i64> {
    if name.trim().is_empty() {
        return None;
    }
    run(&cmds.lpoptions, &["-p", name.trim(), "-l"]).and_then(|o| parse_lpoptions_width(&o))
}

#[cfg(windows)]
mod win {
    use pos_core::printer_check::PrintQueue;
    use std::ptr;
    use windows_sys::Win32::Graphics::Printing::{
        ClosePrinter, EnumPrintersW, GetPrinterW, OpenPrinterW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_2W,
    };

    fn text(p: *mut u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0;
        // SAFETY: Windows gives NUL-terminated strings inside the buffer it filled.
        while unsafe { *p.add(len) } != 0 {
            len += 1;
        }
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
    }

    pub fn list() -> Vec<PrintQueue> {
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let (mut needed, mut returned) = (0u32, 0u32);
        // SAFETY: the first call only asks for the buffer size.
        unsafe { EnumPrintersW(flags, ptr::null(), 2, ptr::null_mut(), 0, &mut needed, &mut returned) };
        if needed == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: the buffer is `needed` bytes, as the first call asked.
        if unsafe { EnumPrintersW(flags, ptr::null(), 2, buf.as_mut_ptr(), needed, &mut needed, &mut returned) } == 0 {
            return Vec::new();
        }
        let infos = buf.as_ptr().cast::<PRINTER_INFO_2W>();
        (0..returned as usize)
            .map(|i| {
                // SAFETY: Windows wrote `returned` PRINTER_INFO_2W structures at the start of the buffer.
                let p = unsafe { &*infos.add(i) };
                PrintQueue { name: text(p.pPrinterName), driver: text(p.pDriverName), port: text(p.pPortName) }
            })
            .collect()
    }

    /// The driver's configured paper width (DEVMODE.dmPaperWidth, tenths of a millimetre), in mm.
    pub fn reported_width_mm(name: &str) -> Option<i64> {
        const DM_PAPERWIDTH: u32 = 0x8;
        let wname: Vec<u16> = name.trim().encode_utf16().chain(std::iter::once(0)).collect();
        let mut handle = ptr::null_mut();
        // SAFETY: `wname` is NUL-terminated and outlives the call.
        if unsafe { OpenPrinterW(wname.as_ptr().cast_mut(), &mut handle, ptr::null()) } == 0 {
            return None;
        }
        let result = (|| {
            let mut needed = 0u32;
            // SAFETY: the first call only asks for the buffer size.
            unsafe { GetPrinterW(handle, 2, ptr::null_mut(), 0, &mut needed) };
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u8; needed as usize];
            // SAFETY: the buffer is `needed` bytes.
            if unsafe { GetPrinterW(handle, 2, buf.as_mut_ptr(), needed, &mut needed) } == 0 {
                return None;
            }
            // SAFETY: the buffer starts with a PRINTER_INFO_2W; its DEVMODE pointer points inside the same buffer.
            let info = unsafe { &*buf.as_ptr().cast::<PRINTER_INFO_2W>() };
            if info.pDevMode.is_null() {
                return None;
            }
            let dm = unsafe { &*info.pDevMode };
            // SAFETY: for a printer, the first union member is the printer-variant structure.
            let width = unsafe { dm.Anonymous1.Anonymous1.dmPaperWidth };
            (dm.dmFields & DM_PAPERWIDTH != 0 && width != 0).then(|| (f64::from(width) / 10.0).round_ties_even() as i64)
        })();
        // SAFETY: the handle was opened above.
        unsafe { ClosePrinter(handle) };
        result
    }
}

#[cfg(windows)]
pub fn list_queues(_cmds: &Commands) -> Vec<PrintQueue> {
    win::list()
}

#[cfg(windows)]
pub fn reported_width_mm(_cmds: &Commands, name: &str) -> Option<i64> {
    if name.trim().is_empty() { None } else { win::reported_width_mm(name) }
}

// ───────────────────────────── the printers the app talks to ─────────────────────────────

/// Everything the app needs from the print hardware: send bytes, list the printers, read a driver's
/// paper width. One object so the app (and its tests) can swap the whole thing.
pub trait PrinterSystem: Transport {
    fn queues(&self) -> Vec<PrintQueue>;
    fn reported_width_mm(&self, name: &str) -> Option<i64>;
}

/// This PC's real printers.
#[derive(Debug, Clone, Default)]
pub struct RealPrinterSystem {
    pub transport: SystemTransport,
    pub commands: Commands,
}

impl Transport for RealPrinterSystem {
    fn send(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        self.transport.send(queue, data)
    }
}

impl PrinterSystem for RealPrinterSystem {
    fn queues(&self) -> Vec<PrintQueue> {
        list_queues(&self.commands)
    }
    fn reported_width_mm(&self, name: &str) -> Option<i64> {
        reported_width_mm(&self.commands, name)
    }
}

/// A made-up set of printers, for tests: what is "installed", what widths the "drivers" report, and
/// a mock that remembers (and can fail) what is sent.
#[derive(Debug, Clone, Default)]
pub struct FakePrinterSystem {
    pub mock: MockTransport,
    pub queues: std::sync::Arc<std::sync::Mutex<Vec<PrintQueue>>>,
    pub widths: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, i64>>>,
}

impl Transport for FakePrinterSystem {
    fn send(&self, queue: &str, data: &[u8]) -> Result<(), PrinterError> {
        self.mock.send(queue, data)
    }
}

impl PrinterSystem for FakePrinterSystem {
    fn queues(&self) -> Vec<PrintQueue> {
        self.queues.lock().unwrap().clone()
    }
    fn reported_width_mm(&self, name: &str) -> Option<i64> {
        self.widths.lock().unwrap().get(name.trim()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lpstat_lines_become_queues() {
        let out = "device for EPSON_TM-T20: usb://EPSON/TM-T20\ndevice for Kitchen: socket://192.168.1.50:9100\nnot a device line\n  device for  Spaced : file:///dev/null  \n";
        let q = parse_lpstat(out);
        assert_eq!(q.len(), 3);
        assert_eq!((q[0].name.as_str(), q[0].port.as_str(), q[0].driver.as_str()), ("EPSON_TM-T20", "usb://EPSON/TM-T20", ""));
        assert_eq!(q[1].name, "Kitchen");
        assert_eq!(q[1].port, "socket://192.168.1.50:9100", "a colon in the port stays in the port");
        assert_eq!(q[2].name, " Spaced ", "the name is everything between \"device for \" and the first colon, spaces included, like Python");
    }

    #[test]
    fn the_paper_width_comes_from_the_pagesize_option() {
        let w = |o: &str| parse_lpoptions_width(o);
        assert_eq!(w("PageSize/Media Size: *Custom.76x297mm Letter A4"), Some(76));
        assert_eq!(w("media/Media: *Custom.80x200mm"), Some(80));
        assert_eq!(w("PageSize/Page Size: *Custom.57.5 x 200.0mm"), Some(58));
        assert_eq!(w("PageSize/Page Size: Custom.76.5x200mm"), Some(76), "ties round to even, like Python's round");
        assert_eq!(w("Resolution: 203dpi\nPageSize: Letter A4"), None);
        assert_eq!(w("Duplex: x5mm"), None, "only the PageSize / media lines count");
        assert_eq!(w(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_commands_are_run_and_a_missing_one_gives_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pos-print-q-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (lpstat, lpoptions) = (dir.join("lpstat"), dir.join("lpoptions"));
        std::fs::write(&lpstat, "#!/bin/sh\necho 'device for ONE: usb://x'\n").unwrap();
        std::fs::write(&lpoptions, "#!/bin/sh\n[ \"$2\" = ONE ] && echo 'PageSize/Media Size: *Custom.80x297mm' && exit 0\nexit 1\n").unwrap();
        for f in [&lpstat, &lpoptions] {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cmds = Commands { lpstat: lpstat.display().to_string(), lpoptions: lpoptions.display().to_string() };
        assert_eq!(list_queues(&cmds).iter().map(|q| q.name.as_str()).collect::<Vec<_>>(), ["ONE"]);
        assert_eq!(reported_width_mm(&cmds, "ONE"), Some(80));
        assert_eq!(reported_width_mm(&cmds, "TWO"), None, "an unknown printer");
        assert_eq!(reported_width_mm(&cmds, "  "), None, "a blank name");
        let none = Commands { lpstat: "/no/such/lpstat".into(), lpoptions: "/no/such/lpoptions".into() };
        assert!(list_queues(&none).is_empty());
        assert_eq!(reported_width_mm(&none, "ONE"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
