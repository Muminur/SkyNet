//! Shared core of the SkyNet Windows and Linux clients.
//!
//! Everything here is OS-neutral and runs on any machine: the wire protocol,
//! the session, the command grammar and event planning, the safety and
//! privacy rules, and fake OS backends. The `skynet-windows` and
//! `skynet-linux` crates add the real capture, accessibility and input
//! backends behind the traits in [`backend`].

pub mod backend;
pub mod clip;
pub mod displays;
pub mod draw;
pub mod fakes;
pub mod frame_gate;
pub mod lines;
pub mod looks;
pub mod media;
pub mod open;
pub mod plan;
pub mod privacy;
pub use skynet_protocol as protocol;
pub mod runner;
pub mod safety;
pub mod session;
mod state;
pub mod transport;

pub use session::{Client, ClientConfig};
