//! What the core needs from the browser it runs in: a clock and a log. The page provides them as
//! the WebAssembly module's imports ("uulan").

#[link(wasm_import_module = "uulan")]
extern "C" {
    #[link_name = "now_ms"]
    fn js_now_ms() -> f64;
    #[link_name = "unix_ms"]
    fn js_unix_ms() -> f64;
    #[link_name = "log"]
    fn js_log(text: *const u8, len: usize);
}

/// `performance.now()`: monotonic since the page (or its worker) started.
pub fn now_us() -> u64 {
    (unsafe { js_now_ms() } * 1000.0) as u64
}

pub fn unix_ms() -> u64 {
    unsafe { js_unix_ms() as u64 }
}

pub fn log(text: &str) {
    unsafe { js_log(text.as_ptr(), text.len()) }
}
