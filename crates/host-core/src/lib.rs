//! The host (被控端), written once for every platform.
//!
//! Each feature is a plug with two halves: the viewer half lives in `uulan-core`, the host half
//! here. A host half is protocol and policy (what to send, when, what a message means); the
//! platform underneath only reads, writes or injects, through the small traits in [`platform`].
//! So a new platform implements those traits and gets every feature, and a new feature is
//! written here once and reaches every platform.
//!
//! - [`hello`]: the handshake, the feature flags a host grants and its capability bits.
//! - [`udp`]: video/audio out (paced, NACK repair, small packets), input/ping/telemetry in.
//! - [`adapt`]: pacing, frame rate / bitrate and resolution steps from the viewer's reports.
//! - [`regions`]: HEVC region updates: what each capture becomes and which encoder gets it.
//! - [`stream`]: stream size from the display, the request, the viewer's window.
//! - [`session`]: one viewer: dispatch, the 500 ms control loop, privacy screen, clipboard, files.
//! - [`server`]: listening, discovery, one session at a time.
//! - [`telemetry_log`]: the JSONL log of every interval and change (for tuning and the self-test).

pub mod adapt;
pub mod hello;
pub mod platform;
mod privacy;
pub mod reason;
pub mod regions;
pub mod server;
pub mod session;
pub mod stats;
pub mod stream;
pub mod tcp_video;
pub mod telemetry;
pub mod telemetry_log;
pub mod udp;

pub use platform::*;
pub use server::{Options, Server, Status};

use std::sync::OnceLock;

static LOG: OnceLock<Box<dyn Fn(&str) + Send + Sync>> = OnceLock::new();

/// Where the host's log lines go (default: stderr). Set once, before `Server::start`.
pub fn set_log(f: impl Fn(&str) + Send + Sync + 'static) {
    let _ = LOG.set(Box::new(f));
}

pub fn log(msg: impl AsRef<str>) {
    match LOG.get() {
        Some(f) => f(msg.as_ref()),
        None => eprintln!("{}", msg.as_ref()),
    }
}
