use std::{
    io,
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use pos_db::{ConfigStore, UsersStore};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::Value;

use crate::{calls, tls::Identity, wire, PROTOCOL};

/// What the server serves.
pub struct Stores {
    pub users: Arc<dyn UsersStore>,
    pub config: Arc<dyn ConfigStore>,
}

/// Far more tills than a shop has; stops a flood from using up the PC.
const CONNECTIONS: usize = 64;

/// Answers tills until the program ends.
pub fn serve(listener: TcpListener, identity: &Identity, stores: Stores) -> Result<(), String> {
    let tls = identity.server_config()?;
    let secret: Arc<str> = identity.secret().into();
    let stores = Arc::new(stores);
    let open = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        if open.load(Ordering::SeqCst) >= CONNECTIONS {
            continue;
        }
        open.fetch_add(1, Ordering::SeqCst);
        let (tls, secret, stores, open) = (tls.clone(), secret.clone(), stores.clone(), open.clone());
        thread::spawn(move || {
            if let Err(e) = till(stream, tls, &secret, &stores) {
                // a till switched off is not worth reporting
                if !matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset) {
                    eprintln!("A till was disconnected: {e}");
                }
            }
            open.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

/// The same answer however wrong the secret is, and as slow to find out.
fn matches_secret(given: &str, secret: &str) -> bool {
    given.len() == secret.len() && given.bytes().zip(secret.bytes()).fold(0, |differ, (a, b)| differ | (a ^ b)) == 0
}

fn till(stream: TcpStream, tls: Arc<ServerConfig>, secret: &str, stores: &Stores) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // a stranger gets ten seconds to show who they are
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let connection = ServerConnection::new(tls).map_err(io::Error::other)?;
    let mut stream = StreamOwned::new(connection, stream);
    let (version, given): (u32, String) = wire::receive(&mut stream, 1024)?;
    let refusal = if version != PROTOCOL {
        Some("The server runs a different version of the program. Update both PCs.")
    } else if !matches_secret(&given, secret) {
        Some("The server refused the connection code.")
    } else {
        None
    };
    wire::send(&mut stream, &refusal)?;
    if refusal.is_some() {
        return Ok(());
    }
    stream.sock.set_read_timeout(None)?;
    loop {
        let (name, args): (String, Value) = wire::receive(&mut stream, usize::MAX)?;
        let reply = match calls::answer(stores, &name, args) {
            Ok(done) => done,
            Err(problem) => Err(problem),
        };
        wire::send(&mut stream, &reply)?;
    }
}
