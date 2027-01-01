use std::io::{self, Read, Write};

use serde::{de::DeserializeOwned, Serialize};

/// No shop message is near this; anything bigger is rubbish or an attack.
const LIMIT: usize = 16 * 1024 * 1024;

pub(crate) fn send(to: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(message)?;
    if body.len() > LIMIT {
        return Err(io::Error::other("message too large"));
    }
    let mut framed = (body.len() as u32).to_be_bytes().to_vec();
    framed.extend(body);
    to.write_all(&framed)?;
    to.flush()
}

pub(crate) fn receive<T: DeserializeOwned>(from: &mut impl Read, limit: usize) -> io::Result<T> {
    let mut length = [0; 4];
    from.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > limit.min(LIMIT) {
        return Err(io::Error::other("message too large"));
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}
