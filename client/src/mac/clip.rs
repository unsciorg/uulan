//! The clipboard policy (uulan_core::clip_watch) for ClipboardSync in Clipboard.swift: what a
//! copy on this Mac announces, and 微信输入法's pictures put back. A handle per ClipboardSync.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use uulan_core::clip_watch::{ClipWatch, Copy, Do};

static WATCHES: LazyLock<Mutex<HashMap<u64, ClipWatch>>> = LazyLock::new(Default::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn with<R>(h: u64, f: impl FnOnce(&mut ClipWatch) -> R) -> Option<R> {
    WATCHES.lock().unwrap().get_mut(&h).map(f)
}

unsafe fn bytes<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p, len)
    }
}

#[no_mangle]
pub extern "C" fn uulan_clip_new(files: bool) -> u64 {
    let h = NEXT.fetch_add(1, Ordering::Relaxed);
    WATCHES.lock().unwrap().insert(h, ClipWatch::new(files));
    h
}

#[no_mangle]
pub extern "C" fn uulan_clip_free(h: u64) {
    WATCHES.lock().unwrap().remove(&h);
}

/// Whether files or a picture copied here were announced last.
#[no_mangle]
pub extern "C" fn uulan_clip_announced(h: u64) -> bool {
    with(h, |w| w.announced()).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn uulan_clip_reset(h: u64) {
    with(h, |w| w.reset());
}

/// The pasteboard changed here. `kind`: 0 something else, 1 files (`data` a JSON array of
/// paths), 2 a picture (PNG), 3 text (UTF-8). Returns what to do: 0 nothing, 1 send the text,
/// 2 announce the files, 3 announce the picture, 4 put the picture back, 5 withdraw what was
/// announced; with 1–4, `out` gets the text / JSON paths / PNG (free with uulan_free_bytes).
#[no_mangle]
pub unsafe extern "C" fn uulan_clip_changed(
    h: u64,
    kind: u8,
    data: *const u8,
    len: usize,
    out: *mut *mut u8,
    out_len: *mut usize,
) -> u8 {
    let d = bytes(data, len);
    let copy = match kind {
        1 => Copy::Files(serde_json::from_slice::<Vec<PathBuf>>(d).unwrap_or_default()),
        2 => Copy::Picture(d.to_vec()),
        3 => Copy::Text(String::from_utf8_lossy(d).into_owned()),
        _ => Copy::Other,
    };
    let Some(todo) = with(h, |w| w.changed(copy)) else { return 0 };
    let (code, body) = match todo {
        Do::Nothing => (0, None),
        Do::Text(t) => (1, Some(t.into_bytes())),
        Do::Files(f) => (2, serde_json::to_vec(&f).ok()),
        Do::Picture(png) => (3, Some(png)),
        Do::PutBack(png) => (4, Some(png)),
        Do::Withdraw => (5, None),
    };
    if !out.is_null() && !out_len.is_null() {
        *out = std::ptr::null_mut();
        *out_len = 0;
        if let Some(b) = body.filter(|b| !b.is_empty()) {
            let b = b.into_boxed_slice();
            *out_len = b.len();
            *out = Box::into_raw(b) as *mut u8;
        }
    }
    code
}

/// What the other side copied was put on the pasteboard here: 1 files, 2 the picture (`png`),
/// 3 text.
#[no_mangle]
pub unsafe extern "C" fn uulan_clip_remote(h: u64, kind: u8, png: *const u8, len: usize) {
    let png = bytes(png, len);
    with(h, |w| match kind {
        2 => w.remote_picture(png),
        3 => w.remote_text(),
        _ => w.remote_files(),
    });
}
