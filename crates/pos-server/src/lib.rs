//! Tills talking to one PC that owns the data. The server runs the ordinary SQLite stores; the
//! till's [`Remote`] offers the same interfaces (`pos_db::UsersStore` and so on), so the screens
//! can't tell the difference. So far: settings, and users with their sessions and cash drawer.
//! The app doesn't use it yet: products and sales have to come over first, as a till can't have
//! its users on one PC and its sales on another.
//!
//! One message each way per call: a length, then JSON. The connection is TLS; the till accepts
//! only the certificate named in its connection code, and the server only a till that knows the
//! code's secret.

mod client;
mod calls;
mod server;
mod tls;
mod wire;

pub use client::Remote;
pub use server::{serve, Stores};
pub use tls::Identity;

/// Change whenever a message changes: a till and a server of different versions don't talk.
pub const PROTOCOL: u32 = 1;
pub const DEFAULT_PORT: u16 = 7420;
