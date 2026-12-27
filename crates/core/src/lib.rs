//! Platform-neutral parts of uulan: wire protocol, settings, LAN discovery, the viewer's
//! network session (reassembly, NACK, input) and what the launcher hands to a session.

#![cfg_attr(not(windows), allow(dead_code))]
// A browser has no sockets, files or threads: what needs them is there, but never used.
#![cfg_attr(target_arch = "wasm32", allow(unused))]

pub mod audio;
pub mod clip_watch;
pub mod config;
pub mod device;
pub mod keymap;
pub mod discovery;
pub mod files;
pub mod headless;
pub mod net;
pub mod overlay;
pub mod placement;
pub mod proto;
pub mod regions;
pub mod second_screen;
pub mod session;
pub mod session_ui;
#[cfg(feature = "pictures")]
pub mod srgb;
pub mod tunnel;
pub mod update;
#[cfg(target_arch = "wasm32")]
pub mod wasm;
pub mod wetype;
pub mod work;

use std::sync::OnceLock;

static LOG_HOOK: OnceLock<fn(&str)> = OnceLock::new();

/// Where diagnostic one-liners go (the Windows client writes them to client.log).
pub fn set_log_hook(f: fn(&str)) {
    let _ = LOG_HOOK.set(f);
}

/// A line for the log.
pub fn crumb(msg: &str) {
    match LOG_HOOK.get() {
        Some(f) => f(msg),
        #[cfg(target_arch = "wasm32")]
        None => wasm::log(msg),
        #[cfg(not(target_arch = "wasm32"))]
        None => eprintln!("{msg}"),
    }
}
