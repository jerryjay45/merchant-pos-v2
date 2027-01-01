//! `merchantpos-server [--home FOLDER] [--port NUMBER]`, run on the PC that owns the data.

use std::{net::TcpListener, path::PathBuf, sync::Arc};

use pos_db::{ConfigDb, UsersDb};
use pos_server::{serve, Identity, Stores, DEFAULT_PORT};

/// The folder the till program uses, so a till can be the server without moving its data.
fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("MERCHANTPOS_HOME") {
        PathBuf::from(h)
    } else if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        PathBuf::from(format!("{drive}\\MerchantPOS"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("merchantpos")
    }
}

fn run() -> Result<(), String> {
    let (mut home, mut port) = (home(), DEFAULT_PORT);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--home" => home = value()?.into(),
            "--port" => port = value()?.parse().map_err(|_| "--port needs a number".to_string())?,
            _ => return Err("usage: merchantpos-server [--home FOLDER] [--port NUMBER]".into()),
        }
    }
    let data = home.join("data");
    std::fs::create_dir_all(&data).map_err(|e| format!("{}: {e}", data.display()))?;
    let stores = Stores {
        users: Arc::new(UsersDb::open(data.join("users.db")).map_err(|e| e.to_string())?),
        config: Arc::new(ConfigDb::open(data.join("config.db")).map_err(|e| e.to_string())?),
    };
    let identity = Identity::load_or_create(&home.join("server"))?;
    let listener = TcpListener::bind(("0.0.0.0", port)).map_err(|e| format!("Port {port} can't be used: {e}"))?;
    println!("Serving {} on port {port}.\nConnection code for the tills:\n\n    {}\n", data.display(), identity.code());
    serve(listener, &identity, stores)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
