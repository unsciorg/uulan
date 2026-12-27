//! uulan's viewer for browsers: the core's session (`uulan_core::net::carried`), its menus,
//! settings and file transfer, and what a page needs of region updates, as a WebAssembly module.
//! The page itself is in crates/web/page.

pub mod session;
pub mod sps;
pub mod video;
#[cfg(target_arch = "wasm32")]
mod wasm;
