//! The module's face to the page (page/engine.js, page/sound.js): plain functions on numbers.
//! Bytes come in through `inbox`: the page writes them there, then calls with their length. What
//! goes out are the imports, whose pointers are good during the call only.

use crate::session::{Can, Lost, Page, Web};
use crate::video::{Pixels, Shot};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use uulan_core::audio::AudioQueue;
use uulan_core::net::now_us;
use uulan_core::tunnel::{next_packet, Joiner};
use uulan_core::{keymap, proto, session_ui};

mod js {
    #[link(wasm_import_module = "uulan")]
    extern "C" {
        pub fn packet(at: *const u8, len: usize);
        pub fn control(at: *const u8, len: usize);
        pub fn files(at: *const u8, len: usize);
        pub fn shot(head: *const u32, captured_ms: f64);
        pub fn cursor(id: u32, hot_x: u32, hot_y: u32, w: u32, h: u32, at: *const u8, len: usize, display_w: u32);
        pub fn sound(at: *const u8, len: usize);
        pub fn read(id: u32, index: usize, at: f64, len: usize);
        pub fn saved(id: u32, at: *const u8, len: usize);
        pub fn event(at: *const u8, len: usize);
    }
}

struct Js;

fn event(v: Value) {
    let s = v.to_string();
    unsafe { js::event(s.as_ptr(), s.len()) }
}

/// Words of `Shot`'s head for the page: see `shot` in engine.js.
const HEAD: usize = 28;

impl Page for Js {
    fn packet(&self, p: &[u8]) {
        unsafe { js::packet(p.as_ptr(), p.len()) }
    }

    fn control(&self, b: &[u8]) {
        unsafe { js::control(b.as_ptr(), b.len()) }
    }

    fn files(&self, b: &[u8]) {
        unsafe { js::files(b.as_ptr(), b.len()) }
    }

    fn shot(&self, s: &Shot, captured_ms: f64) {
        let mut head = [0u32; HEAD];
        let flags = s.region as u32 | (s.packed as u32) << 1 | (s.full as u32) << 2;
        head[..8].copy_from_slice(&[
            s.id,
            flags,
            s.size.0,
            s.size.1,
            s.moves as u32,
            (s.blocks.len() - s.moves) as u32,
            s.first as u32,
            s.blocks.as_ptr() as u32,
        ]);
        for (p, h) in s.pictures.iter().zip(head[8..].chunks_exact_mut(10)) {
            let (w, hgt) = p.size;
            h.copy_from_slice(&match &p.pixels {
                Pixels::Coded { slot, key, codec, data } => {
                    [1, *slot, *key as u32, w, hgt, data.as_ptr() as u32, data.len() as u32, codec.as_ptr() as u32, codec.len() as u32, 0]
                }
                Pixels::Plain(data) => [2, 0, 0, w, hgt, data.as_ptr() as u32, data.len() as u32, 0, 0, 0],
            });
        }
        unsafe { js::shot(head.as_ptr(), captured_ms) }
    }

    fn cursor(&self, id: u32, hot: (u16, u16), size: (u16, u16), bgra: &[u8], display_w: u32) {
        unsafe { js::cursor(id, hot.0 as u32, hot.1 as u32, size.0 as u32, size.1 as u32, bgra.as_ptr(), bgra.len(), display_w) }
    }

    fn sound(&self, p: &[u8]) {
        unsafe { js::sound(p.as_ptr(), p.len()) }
    }

    fn read(&self, id: u32, index: usize, at: u64, len: usize) {
        unsafe { js::read(id, index, at as f64, len) }
    }

    fn saved(&self, id: u32, b: &[u8]) {
        unsafe { js::saved(id, b.as_ptr(), b.len()) }
    }

    fn event(&self, v: Value) {
        event(v);
    }
}

thread_local! {
    static INBOX: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static WEB: RefCell<Option<Web>> = const { RefCell::new(None) };
    static JOINER: RefCell<Joiner> = RefCell::default();
    static SOUND: AudioQueue = AudioQueue::default();
    static PCM: RefCell<Vec<i16>> = const { RefCell::new(Vec::new()) };
    static MISSING: Cell<Vec<u32>> = const { Cell::new(Vec::new()) };
}

fn inboxed<T>(len: usize, f: impl FnOnce(&[u8]) -> T) -> T {
    INBOX.with_borrow(|b| f(&b[..len.min(b.len())]))
}

fn json_in(len: usize) -> Value {
    inboxed(len, |b| serde_json::from_slice(b).unwrap_or_default())
}

fn web<T: Default>(f: impl FnOnce(&mut Web) -> T) -> T {
    WEB.with_borrow_mut(|w| w.as_mut().map(f).unwrap_or_default())
}

/// Room for `len` bytes. (The memory may have grown: views of it have to be made anew.)
#[no_mangle]
extern "C" fn inbox(len: usize) -> *mut u8 {
    INBOX.with_borrow_mut(|b| {
        if b.len() < len {
            b.resize(len.max(64 * 1024), 0);
        }
        b.as_mut_ptr()
    })
}

/// What the page builds its settings and its keyboard from, as an event.
#[no_mangle]
extern "C" fn options() {
    event(json!({
        "event": "options",
        "stream": session_ui::stream_options_json(),
        "settings": uulan_core::config::Settings::default(),
        "keys": keymap::dom_codes().into_iter().collect::<std::collections::HashMap<_, _>>(),
        "combos": { "mac": session_ui::combos_json(proto::OS_MAC), "windows": session_ui::combos_json(proto::OS_WINDOWS) },
        "version": env!("CARGO_PKG_VERSION"),
    }));
}

/// A picture with known colours for the page to try its decoder and its shaders on (page/video.js),
/// with the range flag as given: an event with where it is, good until the next call.
#[no_mangle]
extern "C" fn test_picture(full_range: bool) {
    // 320×192, a colour per 16×16 block. H.264 at QP 18, which still decodes to exactly these colours;
    // at QP 1 an iPhone's decoder gets the chroma wrong.
    let (au, codec) = crate::sps::prepare(include_bytes!("test.h264"), false, full_range).expect("the test picture");
    INBOX.set(au);
    let (at, len) = INBOX.with_borrow(|b| (b.as_ptr() as usize, b.len()));
    event(json!({ "event": "test_picture", "at": at, "len": len, "codec": codec }));
}

/// A session: `Web::new`'s JSON, with "can": {mac, regions, regions_444, hevc, hevc_444, full_range}.
#[no_mangle]
extern "C" fn start(len: usize) {
    let v = json_in(len);
    let can = |k: &str| v["can"][k] == true;
    let can = Can {
        mac: can("mac"),
        regions: can("regions"),
        regions_444: can("regions_444"),
        hevc: can("hevc"),
        hevc_444: can("hevc_444"),
        full_range: can("full_range"),
    };
    WEB.set(None);
    let w = Web::new(Arc::new(Js), can, &v);
    WEB.set(Some(w));
}

#[no_mangle]
extern "C" fn ask(len: usize) {
    let v = json_in(len);
    web(|w| w.ask(&v));
}

#[no_mangle]
extern "C" fn tick() {
    web(Web::tick);
}

#[no_mangle]
extern "C" fn control(len: usize) {
    inboxed(len, |b| web(|w| w.control(b)));
}

#[no_mangle]
extern "C" fn control_lost(network: bool) {
    web(|w| w.control_lost(if network { Lost::Network } else { Lost::Closed }));
}

/// The gateway ended it and said why: the inbox's text.
#[no_mangle]
extern "C" fn control_refused(len: usize) {
    let why = inboxed(len, |b| String::from_utf8_lossy(b).into_owned());
    web(|w| w.control_lost(Lost::Refused(why)));
}

/// Packets as in a WebSocket message (`tunnel::push_packet`).
#[no_mangle]
extern "C" fn packets(len: usize) {
    inboxed(len, |mut b| {
        web(|w| {
            while let Some(p) = next_packet(&mut b) {
                w.packet(p);
            }
        })
    });
}

/// A WebTransport datagram (`tunnel::Splitter`).
#[no_mangle]
extern "C" fn datagram(len: usize) {
    inboxed(len, |b| {
        JOINER.with_borrow_mut(|j| {
            if let Some(p) = j.datagram(b) {
                web(|w| w.packet(p));
            }
        })
    });
}

#[no_mangle]
extern "C" fn key(sc: u32, down: bool) {
    web(|w| w.key(sc as u16, down));
}

#[no_mangle]
extern "C" fn is_paste(sc: u32) -> bool {
    web(|w| w.is_paste(sc as u16))
}

#[no_mangle]
extern "C" fn release_all() {
    web(Web::release_all);
}

#[no_mangle]
extern "C" fn mouse_move(x: u32, y: u32) {
    web(|w| w.mouse_move(x as u16, y as u16));
}

#[no_mangle]
extern "C" fn mouse_relative(dx: i32, dy: i32) {
    web(|w| w.mouse_relative(dx, dy));
}

#[no_mangle]
extern "C" fn mouse_button(button: u32, down: bool, x: u32, y: u32) {
    web(|w| w.mouse_button(button as u8, down, Some((x as u16, y as u16))));
}

#[no_mangle]
extern "C" fn mouse_button_here(button: u32, down: bool) {
    web(|w| w.mouse_button(button as u8, down, None));
}

#[no_mangle]
extern "C" fn scroll(dx: i32, dy: i32, flags: u32) {
    let part = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    web(|w| w.scroll(part(dx), part(dy), flags as u8));
}

#[no_mangle]
extern "C" fn drawn(decode_ms: f64, total_ms: f64, present_ms: f64, queued: u32) {
    web(|w| w.drawn(decode_ms, total_ms, present_ms, queued));
}

#[no_mangle]
extern "C" fn drawing_failed(dropped: u32) {
    web(|w| w.drawing_failed(dropped));
}

#[no_mangle]
extern "C" fn rtt_ms() -> f64 {
    web(|w| w.rtt_us() as f64 / 1000.0)
}

/// Sound packets to ask for again: `len` bytes of u32.
#[no_mangle]
extern "C" fn ask_for_sound(len: usize) {
    let missing: Vec<u32> = inboxed(len, |b| b.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect());
    web(|w| w.ask_for_sound(&missing));
}

#[no_mangle]
extern "C" fn files_received(len: usize) {
    inboxed(len, |b| web(|w| w.files_received(b)));
}

#[no_mangle]
extern "C" fn files_lost() {
    web(Web::files_lost);
}

/// `ok`: the bytes; else why there are none.
#[no_mangle]
extern "C" fn file_bytes(id: u32, index: usize, at: f64, len: usize, ok: bool) {
    inboxed(len, |b| {
        let bytes = if ok { Ok(b) } else { Err(String::from_utf8_lossy(b).into_owned()) };
        web(|w| w.file_bytes(id, index, at as u64, bytes))
    });
}

#[no_mangle]
extern "C" fn save_failed(id: u32, len: usize) {
    let why = inboxed(len, |b| String::from_utf8_lossy(b).into_owned());
    web(|w| w.save_failed(id, why));
}

#[no_mangle]
extern "C" fn send_files(len: usize, paste: bool) -> u32 {
    let items = json_in(len);
    web(|w| w.send_files(&items, paste))
}

#[no_mangle]
extern "C" fn paste_picture(len: usize) {
    inboxed(len, |b| web(|w| w.paste_picture(b.to_vec())));
}

/// The picture for the privacy screen; none: black. Before a session: kept for it.
#[no_mangle]
extern "C" fn privacy_image(len: usize) {
    inboxed(len, |b| {
        let b = Some(b).filter(|b| !b.is_empty());
        if WEB.with_borrow(|w| w.is_some()) {
            web(|w| w.privacy_image(b));
        } else {
            let _ = uulan_core::config::set_privacy_image_bytes(b);
        }
    });
}

// ---- the player's end of the sound: an instance of its own on the audio thread (page/sound.js) ----

/// As the Mac viewer's player.
const PREBUFFER_MS: u32 = 30;

#[no_mangle]
extern "C" fn sound_packet(len: usize) {
    inboxed(len, |b| SOUND.with(|q| q.packet(b, now_us())));
}

/// How many packets to ask for again; `sound_missing_at` has their numbers.
#[no_mangle]
extern "C" fn sound_missing(rtt_ms: f64) -> usize {
    let m = SOUND.with(|q| q.missing(now_us(), (rtt_ms * 1000.0) as u64));
    let n = m.len();
    MISSING.set(m);
    n
}

#[no_mangle]
extern "C" fn sound_missing_at() -> *const u32 {
    let m = MISSING.take();
    let at = m.as_ptr();
    MISSING.set(m);
    at
}

#[no_mangle]
extern "C" fn sound_rate() -> u32 {
    SOUND.with(|q| q.format().map_or(0, |f| f.0))
}

#[no_mangle]
extern "C" fn sound_channels() -> u32 {
    SOUND.with(|q| q.format().map_or(0, |f| f.1 as u32))
}

/// `frames` to play next, interleaved (silence where there is nothing).
#[no_mangle]
extern "C" fn sound_pop(frames: usize) -> *const i16 {
    PCM.with_borrow_mut(|out| {
        SOUND.with(|q| {
            out.resize(frames * q.format().map_or(2, |f| f.1 as usize), 0);
            q.pop(out, PREBUFFER_MS);
        });
        out.as_ptr()
    })
}
