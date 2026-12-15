//! Platform-neutral parts of uulan: wire protocol, settings, LAN discovery, the viewer's
//! network session (reassembly, NACK, input) and what the launcher hands to a session.

#![cfg_attr(not(windows), allow(dead_code))]

pub mod clip_watch;
pub mod config;
pub mod keymap;
pub mod discovery;
pub mod files;
pub mod headless;
pub mod net;
pub mod placement;
pub mod proto;
pub mod regions;
pub mod session;
pub mod session_ui;
pub mod update;
pub mod wetype;

use std::sync::OnceLock;

static LOG_HOOK: OnceLock<fn(&str)> = OnceLock::new();

/// Where diagnostic one-liners go (the Windows client writes them to client.log).
pub fn set_log_hook(f: fn(&str)) {
    let _ = LOG_HOOK.set(f);
}

pub(crate) fn crumb(msg: &str) {
    match LOG_HOOK.get() {
        Some(f) => f(msg),
        None => eprintln!("{msg}"),
    }
}
