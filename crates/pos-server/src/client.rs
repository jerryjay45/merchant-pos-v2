use std::{
    io,
    net::{TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex},
    time::Duration,
};

use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, StreamOwned};
use serde::Serialize;
use serde_json::Value;

use crate::{tls, wire, PROTOCOL};

type Stream = StreamOwned<ClientConnection, TcpStream>;

/// A till's connection to the server. One connection, made again when it drops.
pub struct Remote {
    address: String,
    secret: String,
    tls: Arc<ClientConfig>,
    stream: Mutex<Option<Stream>>,
}

const LOST: &str = "The server can't be reached";

impl Remote {
    /// `address` is "name-or-ip:port"; `code` is the one the server shows. Connects at once, so a
    /// wrong address or code is reported now.
    pub fn connect(address: &str, code: &str) -> Result<Remote, String> {
        let (secret, tls) = tls::client_config(code)?;
        let remote = Remote { address: address.trim().into(), secret, tls, stream: Mutex::new(None) };
        let stream = remote.open()?;
        *remote.stream.lock().unwrap_or_else(|p| p.into_inner()) = Some(stream);
        Ok(remote)
    }

    fn open(&self) -> Result<Stream, String> {
        let lost = |e: io::Error| format!("{LOST} at {}: {e}", self.address);
        let address = self.address.to_socket_addrs().map_err(lost)?.next().ok_or_else(|| format!("{LOST}: no such address {}", self.address))?;
        let socket = TcpStream::connect_timeout(&address, Duration::from_secs(5)).map_err(lost)?;
        socket.set_nodelay(true).map_err(lost)?;
        socket.set_read_timeout(Some(Duration::from_secs(20))).map_err(lost)?;
        socket.set_write_timeout(Some(Duration::from_secs(20))).map_err(lost)?;
        let name = ServerName::try_from("merchantpos").map_err(|e| e.to_string())?;
        let connection = ClientConnection::new(self.tls.clone(), name).map_err(|e| e.to_string())?;
        let mut stream = StreamOwned::new(connection, socket);
        wire::send(&mut stream, &(PROTOCOL, &self.secret)).map_err(lost)?;
        match wire::receive::<Option<String>>(&mut stream, 4096).map_err(lost)? {
            None => Ok(stream),
            Some(refusal) => Err(refusal),
        }
    }

    /// The outer error is the connection's; the inner one is the server saying no. A request that
    /// may have arrived is never sent twice.
    pub(crate) fn call(&self, name: &str, args: &impl Serialize) -> Result<Result<Value, String>, String> {
        let mut held = self.stream.lock().unwrap_or_else(|p| p.into_inner());
        let mut stream = match held.take() {
            // a server restarted since the last call has closed this one: find out before sending
            Some(stream) if alive(&stream.sock) => stream,
            _ => self.open()?,
        };
        let reply = wire::send(&mut stream, &(name, args)).and_then(|()| wire::receive(&mut stream, usize::MAX));
        match reply {
            Ok(reply) => {
                *held = Some(stream);
                Ok(reply)
            }
            Err(e) => Err(format!("{LOST}: {e}. Check whether the last action was saved before doing it again.")),
        }
    }
}

/// False once the other end has closed an idle connection.
fn alive(socket: &TcpStream) -> bool {
    if socket.set_nonblocking(true).is_err() {
        return false;
    }
    let alive = match socket.peek(&mut [0]) {
        Ok(read) => read > 0,
        Err(e) => e.kind() == io::ErrorKind::WouldBlock,
    };
    socket.set_nonblocking(false).is_ok() && alive
}
