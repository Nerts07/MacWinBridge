//! Everything that touches the network. `core` is pure logic (no sockets, no clock), `link` runs it.
pub mod core;
pub mod crypto;
pub mod ifaces;
pub mod line;
pub mod link;
pub mod reliable;
pub mod wire;
