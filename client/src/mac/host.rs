//! The Mac host: the shared engine (uulan_host_core: handshake, UDP, adaptation, privacy screen,
//! clipboard and file connection) with thin Swift adapters behind it
//! (host/Sources/UulanMac/HostAdapters.swift): capture + encode, input, pointer, pasteboard,
//! privacy windows. Rust calls `ls_hs_*`; Swift calls back `uulan_hs_*` with the session's id.

use super::pool::swift;
use super::{cstr, take};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, CStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use uulan_core::files::{self, ClipFiles, Dir};
use uulan_core::placement::Rect;
use uulan_core::proto::{self, DisplayInfo, ScrollKind};
use uulan_core::second_screen::{Desk, Peer, Side};
use uulan_core::work::Work;
use uulan_host_core::regions::pace::{Admission, Motion, Pacer, Refine, Refiner};
use uulan_host_core::regions::{self as host_regions, Job, RegionCoder, Step};
use uulan_host_core::{
    self as hc, Clipboard, Copied, Cursor, DisplayRequest, FrameOut, Host, HostSession, Input, Kept, LinkSource, Place, Privacy,
    Refusal, Seen, Service, SessionLink, Video, VideoInfo, VideoSpec, VideoStats,
};

extern "C" {
    /// libSystem: nonzero on the main thread.
    fn pthread_main_np() -> i32;
}

swift! {
    fn ls_computer_name() -> *mut c_char;
    fn ls_request_permissions();
    fn ls_hs_displays() -> *mut c_char;
    fn ls_hs_open(id: u64, token: u32, fd: i32, peer: *const c_char, display_id: u32, req_w: u32, req_h: u32, fps: u32, sw: u16, sh: u16, sc: u16, go_on: bool, device_id: *const c_char, device_name: *const c_char) -> *mut c_char;
    /// 副屏 (SecondScreen.swift).
    fn ls_hs_desk(id: u64) -> *mut c_char;
    fn ls_hs_place(id: u64, x: i32, y: i32) -> *mut c_char;
    fn ls_hs_leave(id: u64);
    fn ls_hs_close(id: u64);
    fn ls_hs_look(id: u64) -> u32;
    fn ls_hs_go_to(id: u64, place: u32) -> *mut c_char;
    /// `regions`: the region updates granted (VideoSpec::regions; 0: plain video).
    fn ls_hs_video_start(id: u64, hevc: bool, chroma_444: bool, cursor_in_video: bool, audio: bool, regions: u32) -> *mut c_char;
    /// An Intel Mac tries its encoders out (EncoderTrial.swift): ahead of the first session.
    #[cfg(target_arch = "x86_64")]
    fn ls_hs_try_encoders();
    /// ENC_*: what this Mac encodes.
    fn ls_hs_encoders() -> u32;
    fn ls_hs_video_rate(id: u64, fps: u32, kbps: u32);
    fn ls_hs_video_resize(id: u64, w: u32, h: u32, fps: u32, kbps: u32) -> *mut c_char;
    fn ls_hs_video_keyframe(id: u64);
    fn ls_hs_video_stats(id: u64, out: *mut u64, n: usize);
    fn ls_hs_video_stop(id: u64);
    /// `keycode`: the macOS virtual key code (uulan_core::keymap::to_mac).
    fn ls_hs_key(id: u64, keycode: u16, down: bool, repeat: bool);
    fn ls_hs_button(id: u64, button: u8, down: bool, x: u16, y: u16, at_current: bool);
    fn ls_hs_scroll(id: u64, dx: i16, dy: i16, precise: bool);
    fn ls_hs_move(id: u64, x: u16, y: u16);
    fn ls_hs_rel(id: u64, dx: i16, dy: i16);
    fn ls_hs_release_all(id: u64);
    fn ls_hs_paste(id: u64);
    fn ls_hs_cursor_start(id: u64, scale: f32);
    fn ls_hs_cursor_scale(id: u64, scale: f32);
    fn ls_hs_cursor_stop(id: u64);
    fn ls_hs_audio(id: u64, on: bool);
    fn ls_hs_clip_start(id: u64, files: bool);
    fn ls_hs_clip_text(id: u64, text: *const c_char);
    fn ls_hs_clip_offer(id: u64, clip_json: *const c_char);
    fn ls_hs_clip_withdraw(id: u64);
    fn ls_hs_clip_begin_image(id: u64) -> u64;
    fn ls_hs_clip_image(id: u64, gen: u64, png: *const u8, len: usize);
    fn ls_hs_clip_paste_files(id: u64, paths_json: *const c_char);
    fn ls_hs_clip_stop(id: u64);
    fn ls_hs_copied_files(id: u64) -> *mut c_char;
    fn ls_hs_privacy_cover(id: u64, img: *const u8, len: usize) -> *mut c_char;
    fn ls_hs_privacy_uncover(id: u64);
    fn ls_hs_privacy_image(id: u64, img: *const u8, len: usize);
    fn ls_hs_privacy_dark(id: u64, on: bool) -> bool;
    fn ls_hs_privacy_on() -> u32;
    fn ls_hs_privacy_keep(id: u64) -> bool;
    fn ls_hs_privacy_drop();
    fn ls_hs_super_screen(id: u64, w: u16, h: u16, scale: u16) -> *mut c_char;
    fn ls_hs_super_screen_keep(id: u64) -> bool;
    fn ls_hs_super_screen_off(id: u64, stream: bool);
}

// ---- the session registry: what Swift's callbacks reach by id ----

/// The engine's side of one session, for Swift's callbacks.
struct Ctx {
    link: Arc<SessionLink>,
    video: Mutex<Option<FrameOut>>,
    /// What the stream is now (MacVideo's).
    info: Arc<Mutex<VideoInfo>>,
    audio: Mutex<Option<FrameOut>>,
    /// The request, for `uulan_hs_plan` (sizes and rates once the display's size is known).
    plan: Mutex<Option<Plan>>,
    /// Waiting for the first frame of a resize.
    announce: Mutex<Option<Box<dyn FnOnce(u32, bool) + Send>>>,
    /// Region updates (uulan_hs_region_*), once granted.
    regions: Mutex<Option<Regions>>,
    /// When the region encoder thread does what. Locked after `regions` if both are.
    pace: Mutex<Pace>,
}

#[derive(Default)]
struct Pace {
    pacer: Pacer,
    refiner: Refiner,
}

/// The region coder of a session and the pictures it is encoding (planned on Swift's region
/// encoder thread, finished in submission order from VT callbacks or the planner).
struct Regions {
    tiered: bool,
    dual: bool,
    chroma_444: bool,
    coder: Option<RegionCoder>,
    /// At most two. The tail may be a ready move/inline packet waiting on its base.
    jobs: VecDeque<Job>,
    /// Captures planned since the last `take_stats`, and those sent as whole pictures.
    planned: u32,
    whole: u32,
    /// The atlas encoders are open (uulan_hs_region_ready).
    ready: bool,
    motion: Arc<Motion>,
    logged_us: u64,
}

struct Plan {
    req: (u32, u32),
    viewport: Option<(u32, u32)>,
    hevc: bool,
    rates: Box<dyn Fn((u32, u32), (u32, u32)) -> (u32, u32) + Send + Sync>,
}

static CTXS: LazyLock<Mutex<HashMap<u64, Arc<Ctx>>>> = LazyLock::new(Default::default);
/// Called for ⌃⌥P while the cover is up, which can be longer than a session (`MacKept`).
static HOTKEY: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn ctx(id: u64) -> Option<Arc<Ctx>> {
    CTXS.lock().unwrap().get(&id).cloned()
}

fn ctx_by_token(token: u32) -> Option<Arc<Ctx>> {
    CTXS.lock().unwrap().values().find(|c| c.link.token() == token && !c.link.stopped()).cloned()
}

unsafe fn str_arg(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

unsafe fn bytes_arg<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p, len)
    }
}

fn json_of(p: *mut c_char) -> Value {
    take(p).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

fn pair(v: &Value) -> (u32, u32) {
    (v[0].as_u64().unwrap_or(0) as u32, v[1].as_u64().unwrap_or(0) as u32)
}

/// A Swift error: `{"error": what happened, "viewer": the words for the viewer}`.
fn swift_error(v: &Value) -> Option<anyhow::Error> {
    let e = v["error"].as_str()?;
    Some(match v["viewer"].as_str() {
        Some(f) => anyhow::Error::new(hc::ForViewer(f.to_string())).context(e.to_string()),
        None => anyhow::anyhow!("{e}"),
    })
}

fn displays() -> Vec<DisplayInfo> {
    display_list(&json_of(unsafe { ls_hs_displays() }))
}

fn display_list(v: &Value) -> Vec<DisplayInfo> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|d| DisplayInfo {
                    id: d["id"].as_u64().unwrap_or(0) as u32,
                    width: d["w"].as_u64().unwrap_or(0) as u16,
                    height: d["h"].as_u64().unwrap_or(0) as u16,
                    main: d["main"].as_bool().unwrap_or(false),
                    name: d["name"].as_str().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn computer_name() -> String {
    take(unsafe { ls_computer_name() }).unwrap_or_else(|| "Mac".into())
}

// ---- adapters ----

struct MacPlatform;

impl Host for MacPlatform {
    fn os(&self) -> u8 {
        proto::OS_MAC
    }

    fn caps(&self) -> u32 {
        proto::legacy_caps(proto::OS_MAC) | proto::CAP_HEVC_REGIONS | proto::CAP_REGIONS_ANY_CODEC | proto::CAP_SUPER_SCREEN | proto::CAP_SECOND_SCREEN
    }

    fn name(&self) -> String {
        computer_name()
    }

    fn who(&self) -> &'static str {
        "对方 Mac"
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        displays()
    }

    fn files(&self) -> Option<Arc<dyn hc::Files>> {
        Some(Arc::new(MacFiles))
    }

    fn open(&self, req: &DisplayRequest, link: Arc<SessionLink>, kept: Option<Kept>) -> Result<Box<dyn HostSession>, Refusal> {
        let id = NEXT_ID.fetch_add(1, Relaxed);
        let ctx = Arc::new(Ctx {
            link: link.clone(),
            video: Mutex::new(None),
            info: Default::default(),
            audio: Mutex::new(None),
            plan: Mutex::new(None),
            announce: Mutex::new(None),
            regions: Mutex::new(None),
            pace: Mutex::default(),
        });
        CTXS.lock().unwrap().insert(id, ctx);
        let peer = cstr(&link.peer().map(|p| p.ip().to_string()).unwrap_or_default());
        let (sw, sh, sc) = req.screen.unwrap_or((0, 0, 0));
        let device = req.second_screen.as_ref().map(|d| (cstr(&d.id), cstr(&d.name)));
        let (dev_id, dev_name) = device.as_ref().map_or((std::ptr::null(), std::ptr::null()), |(i, n)| (i.as_ptr(), n.as_ptr()));
        let v = json_of(unsafe {
            ls_hs_open(id, link.token(), link.raw_fd(), peer.as_ptr(), req.display_id, req.req.0, req.req.1, req.fps, sw, sh, sc, kept.is_some(), dev_id, dev_name)
        });
        if let Some(why) = v["error"].as_str() {
            CTXS.lock().unwrap().remove(&id);
            return Err(Refusal { status: v["status"].as_u64().unwrap_or(3) as u8, why: why.to_string() });
        }
        Ok(Box::new(MacSession { id, display: v["display_id"].as_u64().unwrap_or(0) as u32, displays: display_list(&v["displays"]) }))
    }
}

/// An Intel Mac finds out by trying (EncoderTrial.swift), Apple silicon has them all.
const ENC_HEVC: u32 = 1;
/// About as fast as H.264.
const ENC_HEVC_FAST: u32 = 2;
const ENC_HEVC_REGIONS: u32 = 4;
const ENC_H264_REGIONS: u32 = 8;

/// Whether HEVC, and which region updates: what the viewer asked for as far as this Mac has it (`mac`:
/// ENC_*). Where region updates fail after all, plain video of that codec replaces them.
fn pick_codec(spec: &VideoSpec, mac: u32) -> (bool, u32) {
    let has = |e: u32| mac & e != 0;
    if !spec.hevc {
        return (false, spec.regions);
    }
    if spec.regions != 0 && spec.h264_regions && !has(ENC_HEVC_REGIONS) && has(ENC_H264_REGIONS) {
        return (false, spec.regions);
    }
    if !has(ENC_HEVC) || spec.hevc_optional && !has(ENC_HEVC_FAST) {
        // Who asked for HEVC may compose region updates of that only.
        return (false, 0);
    }
    (true, spec.regions)
}

struct MacSession {
    id: u64,
    display: u32,
    displays: Vec<DisplayInfo>,
}

impl HostSession for MacSession {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.clone()
    }

    fn display(&self) -> (u32, String) {
        (self.display, self.displays.iter().find(|d| d.id == self.display).map(|d| d.name.clone()).unwrap_or_default())
    }

    fn look(&self) -> Option<Seen> {
        let bits = unsafe { ls_hs_look(self.id) };
        let on = match bits >> 8 {
            1 => Some(Place::Home),
            2 => Some(Place::Other),
            3 => Some(Place::Virtual),
            _ => None,
        };
        (bits & 1 != 0).then_some(Seen { on, home: bits & 2 != 0, real: bits & 4 != 0 })
    }

    fn go_to(&self, to: Place) -> anyhow::Result<()> {
        let place = match to {
            Place::Home => 1,
            Place::Other => 2,
            Place::Virtual => 3,
        };
        swift_error(&json_of(unsafe { ls_hs_go_to(self.id, place) })).map_or(Ok(()), Err)
    }

    fn start_video(&self, spec: VideoSpec, out: FrameOut) -> anyhow::Result<Arc<dyn Video>> {
        let c = ctx(self.id).ok_or_else(|| anyhow::anyhow!("session stopped during startup"))?;
        let mut spec = spec;
        let (hevc, regions) = pick_codec(&spec, unsafe { ls_hs_encoders() });
        if hevc != spec.hevc {
            hc::log(if regions != 0 {
                "H.264 instead of HEVC: this Mac has region updates in that only"
            } else {
                "H.264 instead of HEVC: this Mac has no encoder for it, or a slow one"
            });
        }
        (spec.hevc, spec.regions) = (hevc, regions);
        *c.video.lock().unwrap() = Some(out);
        *c.plan.lock().unwrap() = Some(Plan { req: spec.req, viewport: spec.viewport, hevc: spec.hevc, rates: spec.rates });
        if spec.regions != 0 {
            let tiered = spec.regions & uulan_core::regions::CAP_TIERS != 0;
            let dual = spec.regions & uulan_core::regions::CAP_DUAL_ATLAS != 0;
            let chroma_444 = spec.regions & uulan_core::regions::CAP_444 != 0;
            let motion = spec.motion.clone();
            *c.regions.lock().unwrap() =
                Some(Regions { tiered, dual, chroma_444, coder: None, jobs: VecDeque::new(), planned: 0, whole: 0, ready: false, motion, logged_us: 0 });
            *c.pace.lock().unwrap() = Pace::default();
        }
        let v = json_of(unsafe {
            ls_hs_video_start(self.id, spec.hevc, spec.chroma_444, spec.cursor_in_video, spec.audio, spec.regions)
        });
        if let Some(e) = swift_error(&v) {
            return Err(e);
        }
        if v.is_null() {
            anyhow::bail!("the video pipeline did not start");
        }
        let info = VideoInfo {
            native: pair(&v["native"]),
            base: pair(&v["base"]),
            size: pair(&v["size"]),
            hevc: v["hevc"].as_bool().unwrap_or(spec.hevc),
            chroma_444: v["chroma_444"].as_bool().unwrap_or(false),
            regions: v["regions"].as_bool().unwrap_or(false),
            encoder: v["encoder"].as_str().unwrap_or("VideoToolbox").to_string(),
            adapter: v["adapter"].as_str().unwrap_or("").to_string(),
        };
        *c.info.lock().unwrap() = info;
        Ok(Arc::new(MacVideo { id: self.id, info: c.info.clone() }))
    }

    fn input(&self) -> Option<Arc<dyn Input>> {
        Some(Arc::new(MacInput(self.id)))
    }

    fn start_cursor(&self) -> Option<Box<dyn Cursor>> {
        let scale = ctx(self.id)?.link.cursor_scale();
        unsafe { ls_hs_cursor_start(self.id, scale) };
        Some(Box::new(MacCursor(self.id)))
    }

    /// The Swift capture session owns system audio; this only forwards it.
    fn start_audio(&self, out: FrameOut) -> Option<Box<dyn Service>> {
        *ctx(self.id)?.audio.lock().unwrap() = Some(out);
        unsafe { ls_hs_audio(self.id, true) };
        Some(Box::new(MacAudio(self.id)))
    }

    fn start_clipboard(&self, files: bool) -> Option<Arc<dyn Clipboard>> {
        unsafe { ls_hs_clip_start(self.id, files) };
        Some(Arc::new(MacClipboard(self.id)))
    }

    fn privacy(&self) -> Option<Box<dyn Privacy>> {
        Some(Box::new(MacPrivacy(self.id)))
    }

    fn copied_files(&self) -> Result<Vec<PathBuf>, String> {
        let v = json_of(unsafe { ls_hs_copied_files(self.id) });
        if let Some(e) = v["error"].as_str() {
            return Err(e.to_string());
        }
        let paths: Vec<PathBuf> = v["paths"].as_array().map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
        if paths.is_empty() {
            return Err("对方 Mac 的剪贴板里没有文件：先在那台 Mac 的访达里选中文件，按 ⌘C 复制".into());
        }
        Ok(paths)
    }

    fn desk(&self) -> Option<Desk> {
        let v = json_of(unsafe { ls_hs_desk(self.id) });
        let rect = |v: &Value| {
            let n = |i: usize| v[i].as_i64().unwrap_or(0) as i32;
            Rect::new(n(0), n(1), n(2), n(3))
        };
        v.is_object().then(|| Desk {
            main: rect(&v["main"]),
            others: v["others"].as_array().map(|a| a.iter().map(rect).collect()).unwrap_or_default(),
            screen: rect(&v["screen"]),
        })
    }

    fn place(&self, (x, y): (i32, i32)) -> anyhow::Result<()> {
        swift_error(&json_of(unsafe { ls_hs_place(self.id, x, y) })).map_or(Ok(()), Err)
    }

    fn leave(&self) {
        unsafe { ls_hs_leave(self.id) };
    }

    /// The app's 断开 and 被控 switch end the session on the main thread, which putting the
    /// privacy cover up waits for (HostAdapters.swift): there the session ends without waiting.
    fn may_wait_here(&self) -> bool {
        unsafe { pthread_main_np() == 0 }
    }

    fn stop(&self) {
        unsafe { ls_hs_close(self.id) };
        CTXS.lock().unwrap().remove(&self.id);
    }
}

struct MacVideo {
    id: u64,
    info: Arc<Mutex<VideoInfo>>,
}

impl Video for MacVideo {
    fn info(&self) -> VideoInfo {
        self.info.lock().unwrap().clone()
    }

    fn set_rate(&self, fps: u32, kbps: u32) {
        unsafe { ls_hs_video_rate(self.id, fps, kbps) };
    }

    fn resize(&self, size: (u32, u32), fps: u32, kbps: u32, announce: Box<dyn FnOnce(u32, bool) + Send>) -> anyhow::Result<()> {
        let Some(c) = ctx(self.id) else { return Ok(()) };
        // Swift calls uulan_hs_announce before the new encoder takes a frame.
        let chroma = Arc::new(Mutex::new(None));
        let seen = chroma.clone();
        *c.announce.lock().unwrap() = Some(Box::new(move |first_id, c444| {
            *seen.lock().unwrap() = Some(c444);
            announce(first_id, c444);
        }));
        let v = json_of(unsafe { ls_hs_video_resize(self.id, size.0, size.1, fps, kbps) });
        c.announce.lock().unwrap().take();
        if let Some(e) = swift_error(&v) {
            return Err(e);
        }
        let mut info = self.info.lock().unwrap();
        info.size = size;
        if let Some(c444) = chroma.lock().unwrap().take() {
            info.chroma_444 = c444;
        }
        Ok(())
    }

    fn request_keyframe(&self) {
        unsafe { ls_hs_video_keyframe(self.id) };
    }

    fn take_stats(&self) -> VideoStats {
        let mut a = [0u64; 21];
        unsafe { ls_hs_video_stats(self.id, a.as_mut_ptr(), a.len()) };
        let stage = |i: usize| hc::stats::StageSummary { count: a[i], sum_us: a[i + 1], avg_us: a[i + 2], p95_us: a[i + 3], max_us: a[i + 4] };
        // None planned although pictures went out: the plain encoder is at work.
        let whole = ctx(self.id).and_then(|c| {
            let mut g = c.regions.lock().unwrap();
            let r = g.as_mut()?;
            let (planned, whole) = (std::mem::take(&mut r.planned), std::mem::take(&mut r.whole));
            (planned > 0 || a[1] == 0).then_some(whole)
        });
        VideoStats {
            captured: a[0] as u32,
            encoded: a[1] as u32,
            superseded: a[2] as u32,
            dropped: a[3] as u32,
            keyframes: a[4] as u32,
            whole,
            desktop: a[20].checked_sub(1).map(|n| n as u32),
            enc_queue: stage(5),
            encode: stage(10),
            capture_delay: stage(15),
        }
    }

    fn stop(&self) {
        unsafe { ls_hs_video_stop(self.id) };
    }
}

struct MacInput(u64);

impl Input for MacInput {
    fn key(&self, scancode: u16, down: bool, repeat: bool) {
        match uulan_core::keymap::to_mac(scancode) {
            Some(kc) => unsafe { ls_hs_key(self.0, kc, down, repeat) },
            None if down => hc::log(format!("unmapped scancode 0x{scancode:x}")),
            None => {}
        }
    }
    fn button(&self, button: u8, down: bool, x: u16, y: u16, at_current: bool) {
        unsafe { ls_hs_button(self.0, button, down, x, y, at_current) };
    }
    fn scroll(&self, dx: i16, dy: i16, kind: ScrollKind) {
        unsafe { ls_hs_scroll(self.0, dx, dy, kind.precise()) };
    }
    fn mouse_move(&self, x: u16, y: u16) {
        unsafe { ls_hs_move(self.0, x, y) };
    }
    fn mouse_rel(&self, dx: i16, dy: i16) {
        unsafe { ls_hs_rel(self.0, dx, dy) };
    }
    fn release_all(&self) {
        unsafe { ls_hs_release_all(self.0) };
    }
    fn paste(&self) {
        unsafe { ls_hs_paste(self.0) };
    }
}

struct MacCursor(u64);

impl Cursor for MacCursor {
    fn set_scale(&self, scale: f32) {
        unsafe { ls_hs_cursor_scale(self.0, scale) };
    }
    fn stop(&self) {
        unsafe { ls_hs_cursor_stop(self.0) };
    }
}

struct MacAudio(u64);

impl Service for MacAudio {
    fn stop(&self) {
        unsafe { ls_hs_audio(self.0, false) };
    }
}

struct MacClipboard(u64);

impl Clipboard for MacClipboard {
    fn apply_text(&self, text: String) {
        let t = cstr(&text);
        unsafe { ls_hs_clip_text(self.0, t.as_ptr()) };
    }

    fn offer_files(&self, clip: ClipFiles, _link: LinkSource) {
        if let Some(clips) = TEST_CLIPS.lock().unwrap().as_mut() {
            let token = ctx(self.0).map(|c| c.link.token()).unwrap_or(0);
            clips.push(json!({ "token": token, "clip": uulan_mobile::clip_json(&clip) }));
            return;
        }
        // Fetched over the file connection when pasted (uulan_host_files_fetch, by token).
        let j = cstr(&uulan_mobile::clip_json(&clip).to_string());
        unsafe { ls_hs_clip_offer(self.0, j.as_ptr()) };
    }

    fn withdraw_files(&self) {
        if let Some(clips) = TEST_CLIPS.lock().unwrap().as_mut() {
            let token = ctx(self.0).map(|c| c.link.token()).unwrap_or(0);
            clips.push(json!({ "token": token, "clip": { "id": 0, "tops": [] } }));
            return;
        }
        unsafe { ls_hs_clip_withdraw(self.0) };
    }

    fn begin_image(&self) -> u64 {
        unsafe { ls_hs_clip_begin_image(self.0) }
    }

    fn apply_image(&self, gen: u64, png: Vec<u8>) {
        unsafe { ls_hs_clip_image(self.0, gen, png.as_ptr(), png.len()) };
    }

    /// Swift has them on the pasteboard when this returns; then ⌘V.
    fn paste_files(&self, items: Vec<PathBuf>, then: Box<dyn FnOnce() + Send>) {
        let j = cstr(&json!(items.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()).to_string());
        unsafe { ls_hs_clip_paste_files(self.0, j.as_ptr()) };
        then();
    }

    fn stop(&self) {
        unsafe { ls_hs_clip_stop(self.0) };
    }
}

struct MacPrivacy(u64);

/// What Swift keeps on this Mac for a viewer that connects again (KeptPrivacy).
struct MacKept;

impl Drop for MacKept {
    fn drop(&mut self) {
        unsafe { ls_hs_privacy_drop() };
    }
}

impl MacPrivacy {
    /// The session isn't ending: its picture is still wanted.
    fn goes_on(&self) -> bool {
        ctx(self.0).is_some_and(|c| !c.link.stopped())
    }
}

impl Privacy for MacPrivacy {
    fn cover(&mut self, image: Option<Vec<u8>>, on_hotkey: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
        *HOTKEY.lock().unwrap() = Some(Arc::from(on_hotkey));
        let img = image.unwrap_or_default();
        // Blocks until the windows are up and left out of the capture.
        let v = json_of(unsafe { ls_hs_privacy_cover(self.0, img.as_ptr(), img.len()) });
        if let Some(e) = swift_error(&v) {
            return Err(e);
        }
        Ok(v["how"].as_str().unwrap_or("cover").to_string())
    }

    fn uncover(&mut self) {
        unsafe { ls_hs_privacy_uncover(self.0) };
    }

    fn set_image(&mut self, image: Option<Vec<u8>>) {
        let img = image.unwrap_or_default();
        unsafe { ls_hs_privacy_image(self.0, img.as_ptr(), img.len()) };
    }

    /// 熄屏 only blacks the displays out, the windows stay where they are; 超级屏 (a `screen`)
    /// gathers them on a virtual display.
    fn displays_off(&mut self, screen: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
        if let Some((w, h, scale)) = screen {
            return swift_error(&json_of(unsafe { ls_hs_super_screen(self.0, w, h, scale) })).map_or(Ok(()), Err);
        }
        if !unsafe { ls_hs_privacy_dark(self.0, true) } {
            anyhow::bail!("显示器没有变黑")
        }
        // (After 超级屏: the windows go home.)
        unsafe { ls_hs_super_screen_off(self.0, self.goes_on()) };
        Ok(())
    }

    fn keep_off(&mut self) -> anyhow::Result<()> {
        // (Displays that light up are blacked out again by PrivacyScreen itself.)
        if unsafe { ls_hs_super_screen_keep(self.0) } {
            Ok(())
        } else {
            anyhow::bail!("虚拟显示器不见了")
        }
    }

    fn displays_on(&mut self) {
        unsafe {
            ls_hs_super_screen_off(self.0, self.goes_on());
            ls_hs_privacy_dark(self.0, false);
        }
    }

    fn keep(&mut self) -> Option<Kept> {
        unsafe { ls_hs_privacy_keep(self.0) }.then(|| Box::new(MacKept) as Kept)
    }

    fn on(&self) -> (bool, bool) {
        let bits = unsafe { ls_hs_privacy_on() };
        (bits & 1 != 0, bits & 2 != 0)
    }
}

struct MacFiles;

/// Test hook: UULAN_HOST_FILES_DIR=path receives there, without showing Finder.
fn test_files_dir() -> Option<PathBuf> {
    std::env::var_os("UULAN_HOST_FILES_DIR").map(PathBuf::from)
}

impl hc::Files for MacFiles {
    fn save_dir(&self) -> PathBuf {
        test_files_dir().unwrap_or_else(|| files::default_dest(files::Purpose::Save))
    }

    fn stage_dir(&self) -> PathBuf {
        files::default_dest(files::Purpose::Paste)
    }

    fn browse(&self) -> Arc<files::Browse> {
        mac_browse()
    }

    fn reveal(&self, p: &Path) {
        if test_files_dir().is_none() {
            let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(p).spawn();
        }
    }
}

/// What the viewer may browse on this Mac: home, Desktop, Documents, Downloads, then the volumes
/// (the startup disk first).
fn mac_browse() -> Arc<files::Browse> {
    use files::EntryKind;
    Arc::new(files::Browse::plain(|| {
        let mut out = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "个人".into());
            out.extend(files::place(&name, &home, EntryKind::Place));
            for (name, sub) in [("桌面", "Desktop"), ("文稿", "Documents"), ("下载", "Downloads")] {
                out.extend(files::place(name, &home.join(sub), EntryKind::Place));
            }
        }
        let mut vols: Vec<files::DirEntry> = std::fs::read_dir("/Volumes")
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .filter_map(|e| {
                        let p = e.path();
                        let root = std::fs::canonicalize(&p).ok().is_some_and(|c| c == Path::new("/"));
                        files::place(&e.file_name().to_string_lossy(), if root { Path::new("/") } else { p.as_path() }, EntryKind::Drive)
                    })
                    .collect()
            })
            .unwrap_or_default();
        vols.sort_by(|a, b| (a.path != "/").cmp(&(b.path != "/")).then_with(|| files::natural_cmp(&a.name, &b.name)));
        out.extend(vols);
        out
    }))
}

// ---- Swift → Rust ----

/// The engine's clock (`uulan_core::net::now_us`): Swift converts its timestamps with it.
#[no_mangle]
pub extern "C" fn uulan_hs_now_us() -> u64 {
    uulan_core::net::now_us()
}

/// Once a display's size is known: `out` gets base w, h, stream w, h, fps, kbps. `full`: the
/// display's own size whatever resolution the viewer asked for (a virtual display, made for its
/// screen).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_plan(id: u64, native_w: u32, native_h: u32, full: bool, out: *mut u32) -> bool {
    let Some(c) = ctx(id) else { return false };
    let g = c.plan.lock().unwrap();
    let Some(p) = g.as_ref() else { return false };
    let native = (native_w, native_h);
    // An Intel Mac's HEVC encoders are only sure of H.264's 4096×2304 (a 5K iMac has more).
    let large = p.hevc && cfg!(not(target_arch = "x86_64"));
    let base = hc::stream::base_size(native, if full { (0, 0) } else { p.req }, large, false);
    let size = hc::stream::window_size(base, p.viewport, 0);
    let (fps, kbps) = (p.rates)(base, size);
    let o = std::slice::from_raw_parts_mut(out, 6);
    o.copy_from_slice(&[base.0, base.1, size.0, size.1, fps, kbps]);
    true
}

#[no_mangle]
pub unsafe extern "C" fn uulan_hs_frame(id: u64, data: *const u8, len: usize, key: bool, capture_us: u64, encode_done_us: u64, frame_id: u32) {
    let Some(c) = ctx(id) else { return };
    let out = c.video.lock().unwrap().clone();
    if let Some(out) = out {
        out.send_frame(bytes_arg(data, len).to_vec(), key, capture_us, encode_done_us, frame_id);
    }
}

// ---- region updates (RegionEncoder.swift) ----

/// An NV12 or 444v picture's planes (a locked CVPixelBuffer).
#[repr(C)]
pub struct UulanBiPlanar {
    y: *mut u8,
    y_stride: usize,
    uv: *mut u8,
    uv_stride: usize,
    chroma_444: bool,
    /// `BiPlanar::bt601`
    bt601: bool,
}

impl UulanBiPlanar {
    /// The lengths of the planes' bytes for a `w`×`h` picture.
    unsafe fn spans(&self, w: u16, h: u16) -> Option<(usize, usize)> {
        use uulan_core::regions::{span, BiPlanar};
        let (w, h) = (w as usize, h as usize);
        let (bytes, rows) = BiPlanar::chroma_size(w, h, self.chroma_444);
        let lens = (span(w, h, self.y_stride)?, span(bytes, rows, self.uv_stride)?);
        (!self.y.is_null() && !self.uv.is_null()).then_some(lens)
    }

    /// A `w`×`h` NV12 picture to write.
    unsafe fn planes<'a>(p: *const UulanBiPlanar, w: u16, h: u16) -> Option<uulan_core::regions::Planes<'a>> {
        let p = p.as_ref().filter(|p| !p.chroma_444)?;
        let (y, uv) = p.spans(w, h)?;
        Some(uulan_core::regions::Planes {
            y: std::slice::from_raw_parts_mut(p.y, y),
            ys: p.y_stride,
            uv: std::slice::from_raw_parts_mut(p.uv, uv),
            uvs: p.uv_stride,
        })
    }

    unsafe fn view<'a>(p: *const UulanBiPlanar, w: u16, h: u16) -> Option<uulan_core::regions::BiPlanar<'a>> {
        let p = p.as_ref()?;
        let (y, uv) = p.spans(w, h)?;
        let (y, uv) = (std::slice::from_raw_parts(p.y, y), std::slice::from_raw_parts(p.uv, uv));
        Some(uulan_core::regions::BiPlanar::new(y, p.y_stride, uv, p.uv_stride, w, h, p.chroma_444)?.bt601(p.bt601))
    }
}

fn region_log(r: &mut Regions, now: u64) {
    if now.saturating_sub(r.logged_us) >= 5_000_000 {
        if let Some(c) = &mut r.coder {
            if r.logged_us != 0 {
                hc::log(format!("regions: {} {}", c.take_stats().summary(), c.choice()));
            } else {
                c.take_stats();
                c.choice();
            }
        }
        r.logged_us = now;
    }
}

/// See uulan.h. Swift plans on one thread and serializes output across atlas sizes.
/// An uncommitted region job supplies the next comparison input. A plain picture might
/// reset all atlas decoders, so a subsequent region update must wait for it.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_plan(
    id: u64,
    prev: *const UulanBiPlanar,
    cur: *const UulanBiPlanar,
    w: u16,
    h: u16,
    force_key: bool,
    kbps: u32,
    fps: u32,
    offered: u32,
    capture_us: u64,
    frame_id: u32,
    out: *mut u32,
) -> u8 {
    let Some(c) = ctx(id) else { return 0 };
    let has_prev = !prev.is_null();
    let pictures = UulanBiPlanar::view(prev, w, h).zip(UulanBiPlanar::view(cur, w, h));
    let mut g = c.regions.lock().unwrap();
    let Some(r) = g.as_mut() else { return 0 };
    if r.coder.as_ref().is_none_or(|c| c.size() != (w, h)) {
        let mut coder = RegionCoder::new(w, h, r.tiered).with_dual_atlas(r.dual).with_chroma_444(r.chroma_444);
        coder.atlases_ready(r.ready);
        // Another size: another encoder thread, which starts afresh.
        if r.coder.replace(coder).is_some() {
            *c.pace.lock().unwrap() = Pace::default();
        }
        r.jobs.clear();
    }
    let now = uulan_core::net::now_us();
    // Counted by the coder once, on the call that gets past its first checks.
    let interacting = r.motion.until() > now;
    region_log(r, now);
    if r.jobs.len() >= 2 {
        return 3;
    }
    let busy = r.jobs.back().is_some_and(|j| !j.region());
    let step = match r.coder.as_mut().unwrap().begin_paced(has_prev, force_key, kbps, fps, offered, interacting, now, busy) {
        Some(step) => step,
        None => {
            let Some((prev, cur)) = pictures else { return 4 };
            // Avoid holding the session mutex during the parallel pixel comparison.
            let (tiered, near) = (r.tiered, r.coder.as_ref().is_some_and(|c| c.near()));
            drop(g);
            let plan = host_regions::analyze(tiered, near, prev, cur);
            g = c.regions.lock().unwrap();
            let Some(r) = g.as_mut() else { return 0 };
            let Some(coder) = r.coder.as_mut().filter(|c| c.size() == (w, h)) else { return 0 };
            coder.decide_after(plan, cur, kbps, now, r.jobs.back())
        }
    };
    if let Some(r) = g.as_mut().filter(|_| !matches!(step, Step::Wait)) {
        r.planned += 1;
        r.whole += matches!(&step, Step::Encode(job) if job.atlas.is_none() && !job.ready()) as u32;
    }
    region_step(&c, g, step, capture_us, frame_id, out)
}

/// A step of the coder as `uulan_hs_region_plan` returns it (the packet sent, the job queued).
unsafe fn region_step(
    c: &Ctx,
    mut g: std::sync::MutexGuard<'_, Option<Regions>>,
    step: Step,
    capture_us: u64,
    frame_id: u32,
    out: *mut u32,
) -> u8 {
    let Some(r) = g.as_mut() else { return 0 };
    let Some(coder) = r.coder.as_mut() else { return 0 };
    match step {
        Step::Still => 0,
        Step::Wait => 3,
        Step::Packet(bytes) => {
            coder.commit(frame_id);
            drop(g);
            let out = c.video.lock().unwrap().clone();
            if let Some(out) = out {
                out.send_region(bytes, capture_us, uulan_core::net::now_us(), frame_id);
            }
            region_sent(c);
            1
        }
        Step::Encode(job) => {
            let o = std::slice::from_raw_parts_mut(out, 14);
            o.fill(0);
            let (aw, ah) = job.atlas.unwrap_or((0, 0));
            o[..4].copy_from_slice(&[aw as u32, ah as u32, job.kbps, job.key as u32]);
            for (i, &(cw, ch)) in job.close.iter().take(2).enumerate() {
                o[4 + 2 * i] = cw as u32;
                o[5 + 2 * i] = ch as u32;
            }
            o[8] = job.qp as u32;
            o[9] = job.estimate as u32 | (job.video as u32) << 1;
            if let Some(extra) = &job.second {
                o[10..14].copy_from_slice(&[extra.size.0 as u32, extra.size.1 as u32, extra.kbps, extra.key as u32]);
            }
            let step = if job.ready() { 5 } else { 2 };
            r.jobs.push_back(job);
            step
        }
    }
}

/// The atlas sizes to open encoders of ahead (smallest first) into `out` (width, height; room for 8
/// sizes): how many.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_atlases(id: u64, w: u16, h: u16, out: *mut u32) -> u32 {
    let Some(c) = ctx(id) else { return 0 };
    let Some(tiered) = c.regions.lock().unwrap().as_ref().map(|r| r.tiered) else { return 0 };
    let sizes = uulan_core::regions::atlas_sizes(tiered, w, h);
    let o = std::slice::from_raw_parts_mut(out, 16);
    for (o, &(w, h)) in o.chunks_exact_mut(2).zip(&sizes) {
        o.copy_from_slice(&[w as u32, h as u32]);
    }
    sizes.len().min(8) as u32
}

/// The atlas encoders are being opened (false), or open: until then changes go as plain pictures.
#[no_mangle]
pub extern "C" fn uulan_hs_region_ready(id: u64, ready: bool) {
    let Some(c) = ctx(id) else { return };
    let mut g = c.regions.lock().unwrap();
    if let Some(r) = g.as_mut() {
        r.ready = ready;
        if let Some(coder) = &mut r.coder {
            coder.atlases_ready(ready);
        }
    }
}

/// The calling thread's work comes in bursts the stream waits for (uulan_core::work): NULL if the
/// system can't be told. To be used and freed on that thread.
#[no_mangle]
pub extern "C" fn uulan_work_join() -> *mut Box<Work> {
    Work::join().map_or(std::ptr::null_mut(), |w| Box::into_raw(Box::new(w)))
}

#[no_mangle]
pub unsafe extern "C" fn uulan_work_begin(work: *mut Box<Work>, us: u64) {
    if let Some(w) = work.as_mut() {
        w.begin(us);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_work_end(work: *mut Box<Work>) {
    if let Some(w) = work.as_mut() {
        w.end();
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_work_leave(work: *mut Box<Work>) {
    if !work.is_null() {
        drop(Box::from_raw(work));
    }
}

/// A region packet is on its way: the coder's notes on it, which it didn't wait for.
fn region_sent(c: &Ctx) {
    if let Some(Regions { coder: Some(coder), .. }) = c.regions.lock().unwrap().as_mut() {
        coder.sent();
    }
}

/// Blocks the viewer got blurred, sent again sharp from `cur` (the capture sent last), as
/// `RegionCoder::refine`: returns and does as `uulan_hs_region_plan`.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_refine(id: u64, cur: *const UulanBiPlanar, w: u16, h: u16, kbps: u32, frame_id: u32, out: *mut u32) -> u8 {
    let Some(c) = ctx(id) else { return 0 };
    let Some(cur) = UulanBiPlanar::view(cur, w, h) else { return 0 };
    let mut g = c.regions.lock().unwrap();
    let Some(r) = g.as_mut() else { return 0 };
    let Some(coder) = r.coder.as_mut().filter(|c| c.size() == (w, h)) else { return 0 };
    let now = uulan_core::net::now_us();
    let step = coder.refine(cur, kbps, now, !r.jobs.is_empty());
    region_step(&c, g, step, now, frame_id, out)
}

/// Whether to call `uulan_hs_region_refine` now (0), with the encoders idle; `pending`: a capture
/// is waiting, `backlogged`: the link is behind. Otherwise when to ask again (µs from now), or
/// `u64::MAX` if nothing is blurred.
#[no_mangle]
pub extern "C" fn uulan_hs_region_refine_poll(id: u64, pending: bool, backlogged: bool) -> u64 {
    let Some(c) = ctx(id) else { return u64::MAX };
    let mut g = c.regions.lock().unwrap();
    let Some(r) = g.as_mut() else { return u64::MAX };
    let now = uulan_core::net::now_us();
    let gate = r.motion.until();
    let due = || r.coder.as_mut().and_then(|c| Some((c.refine_due(now)?, c.refine_rough())));
    let refine = c.pace.lock().unwrap().refiner.poll(now, gate, pending, backlogged, due);
    match refine {
        Refine::Now => 0,
        Refine::Within(us) => us,
        Refine::Idle => u64::MAX,
    }
}

/// A refinement's picture came out of its encoder `took_us` after the refinement started.
#[no_mangle]
pub extern "C" fn uulan_hs_region_refined(id: u64, took_us: u64) {
    if let Some(c) = ctx(id) {
        c.pace.lock().unwrap().refiner.took(took_us);
    }
}

/// A capture came (for refinement to keep out of the way of the next).
#[no_mangle]
pub extern "C" fn uulan_hs_region_arrived(id: u64) {
    if let Some(c) = ctx(id) {
        c.pace.lock().unwrap().refiner.arrived(uulan_core::net::now_us());
    }
}

/// When to plan the next capture while a picture is in the encoder ([`Pacer::admission`]): 0 now,
/// µs from now, or -1: once that picture is done.
#[no_mangle]
pub extern "C" fn uulan_hs_region_admit(id: u64, pixels: u64, pictures: u32, submit_us: u64, next_region: bool, now_us: u64, fps: u32, backlog_us: u64) -> i64 {
    let Some(c) = ctx(id) else { return 0 };
    let admission = c.pace.lock().unwrap().pacer.admission(pixels, pictures, submit_us, next_region, now_us, fps, backlog_us);
    match admission {
        Admission::Now => 0,
        Admission::After(us) => us.min(i64::MAX as u64) as i64,
        Admission::OnCompletion => -1,
    }
}

/// A picture came out of the encoder ([`Pacer::observe`]): how long the hardware took (µs); `mpps`:
/// what it is estimated to sustain.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_observe(
    id: u64,
    pixels: u64,
    pictures: u32,
    prepare_us: u64,
    submit_us: u64,
    done_us: u64,
    key: bool,
    region: bool,
    fps: u32,
    mpps: *mut u32,
) -> u64 {
    let Some(c) = ctx(id) else { return done_us.saturating_sub(submit_us) };
    let mut p = c.pace.lock().unwrap();
    let busy = p.pacer.observe(pixels, pictures, prepare_us, submit_us, done_us, key, region, fps);
    if let Some(mpps) = mpps.as_mut() {
        *mpps = p.pacer.mpps();
    }
    busy
}

/// A plain picture handed to the encoder (out[9] of the plan): `cur` compared with `prev`, for
/// what region updates would have sent.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_estimate(id: u64, prev: *const UulanBiPlanar, cur: *const UulanBiPlanar, w: u16, h: u16) {
    let Some(c) = ctx(id) else { return };
    let (Some(prev), Some(cur)) = (UulanBiPlanar::view(prev, w, h), UulanBiPlanar::view(cur, w, h)) else { return };
    let Some(tiered) = c.regions.lock().unwrap().as_ref().map(|r| r.tiered) else { return };
    let plan = host_regions::analyze(tiered, true, prev, cur);
    let mut g = c.regions.lock().unwrap();
    if let Some(Regions { coder: Some(coder), .. }) = g.as_mut() {
        if coder.size() == (w, h) {
            coder.estimate(plan, cur, uulan_core::net::now_us());
        }
    }
}

/// What the newest job sends of `cur`, as the NV12 picture its encoder takes: the changed blocks in an
/// atlas (the `second`) of the planned size, or all of a 4:4:4 capture.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_pack(id: u64, cur: *const UulanBiPlanar, w: u16, h: u16, out: *const UulanBiPlanar, second: bool) -> bool {
    use uulan_core::regions::{halve, pack};
    let Some(c) = ctx(id) else { return false };
    let Some(cur) = UulanBiPlanar::view(cur, w, h) else { return false };
    // Without the lock: the encoders' outputs need it too.
    let plan = {
        let g = c.regions.lock().unwrap();
        let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_ref() else { return false };
        let Some(job) = jobs.back() else { return false };
        if job.atlas.is_none() {
            None
        } else {
            let Some(plan) = coder.part(job, second) else { return false };
            Some(plan)
        }
    };
    let Some((aw, ah)) = plan.as_ref().map_or(Some((w, h)), |p| p.dimensions(w, h)) else { return false };
    let Some(out) = UulanBiPlanar::planes(out, aw, ah) else { return false };
    match plan {
        Some(plan) => pack(&plan, cur, out),
        None => halve(cur, out),
    }
    .is_some()
}

/// The atlas encoder couldn't be opened (or packed): the picture goes to the full-size encoder
/// instead; `out` gets whether it must be an IDR, and its kbps.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_unavailable(id: u64, out: *mut u32) -> bool {
    let Some(c) = ctx(id) else { return false };
    let mut g = c.regions.lock().unwrap();
    let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_mut() else { return false };
    let Some(job) = jobs.back_mut() else { return false };
    coder.unavailable(job, uulan_core::net::now_us());
    let o = std::slice::from_raw_parts_mut(out, 2);
    o.copy_from_slice(&[job.key as u32, job.kbps]);
    true
}

/// Abort the whole chain. Swift drains/discards the corresponding VT tickets and reopens the encoders.
#[no_mangle]
pub extern "C" fn uulan_hs_region_failed(id: u64) {
    let Some(c) = ctx(id) else { return };
    let mut g = c.regions.lock().unwrap();
    if let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_mut() {
        jobs.clear();
        coder.reset();
    }
    // What the encoders can do hasn't changed: only the pictures in flight are gone.
    let mut p = c.pace.lock().unwrap();
    p.pacer.reset_pipeline();
    p.refiner.reset();
}

/// The oldest picture being encoded, its access unit: sent as frame `frame_id` (true), or not (an
/// IDR was due and this isn't one: the encoder starts over).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_finish(
    id: u64,
    au: *const u8,
    len: usize,
    key: bool,
    au2: *const u8,
    len2: usize,
    key2: bool,
    capture_us: u64,
    encode_done_us: u64,
    frame_id: u32,
) -> bool {
    let Some(c) = ctx(id) else { return false };
    let mut g = c.regions.lock().unwrap();
    let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_mut() else { return false };
    let Some(job) = jobs.pop_front() else { return false };
    let second = (len2 != 0).then(|| (bytes_arg(au2, len2), key2));
    let Some(p) = coder.finish_parts(job, bytes_arg(au, len), key, second) else {
        // No inline/move packet may escape if the planner is still comparing the next source.
        coder.reset();
        return false;
    };
    coder.commit(frame_id);
    // Keep the coder locked through the enqueue. A simultaneous comparison may turn into
    // an immediate move/inline packet once it sees an empty job queue.
    let out = c.video.lock().unwrap().clone();
    if let Some(out) = out {
        if p.region {
            out.send_region(p.data, capture_us, encode_done_us, frame_id);
            coder.sent();
        } else {
            out.send_frame(p.data, p.key, capture_us, encode_done_us, frame_id);
        }
    }
    true
}

/// Interleaved s16 PCM, `samples` values in all.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_audio(id: u64, pcm: *const i16, samples: usize, channels: u8, rate: u32, capture_us: u64) {
    if pcm.is_null() || samples == 0 {
        return;
    }
    let Some(c) = ctx(id) else { return };
    let out = c.audio.lock().unwrap().clone();
    if let Some(out) = out {
        out.send_audio(std::slice::from_raw_parts(pcm, samples), channels, rate, capture_us);
    }
}

#[no_mangle]
pub extern "C" fn uulan_hs_backlog_us(id: u64) -> u64 {
    ctx(id).and_then(|c| c.video.lock().unwrap().as_ref().map(|o| o.backlog_us())).unwrap_or(0)
}

/// A resize's new encoder is ready: its first frame id, and whether it is 4:4:4.
#[no_mangle]
pub extern "C" fn uulan_hs_announce(id: u64, first_id: u32, chroma_444: bool) {
    let Some(c) = ctx(id) else { return };
    let f = c.announce.lock().unwrap().take();
    if let Some(f) = f {
        f(first_id, chroma_444);
    }
}

/// The stream goes on from another display (超级屏, or back) with frame `first_id`.
#[no_mangle]
pub extern "C" fn uulan_hs_switched(id: u64, first_id: u32, native_w: u32, native_h: u32, w: u32, h: u32, chroma_444: bool) {
    let Some(c) = ctx(id) else { return };
    let (info, chroma_changed) = {
        let mut i = c.info.lock().unwrap();
        let changed = i.chroma_444 != chroma_444;
        (i.native, i.base, i.size, i.chroma_444) = ((native_w, native_h), (w, h), (w, h), chroma_444);
        (i.clone(), changed)
    };
    c.link.video_switched(info, first_id, chroma_changed);
}

#[no_mangle]
pub extern "C" fn uulan_hs_displays_changed(id: u64) {
    if let Some(c) = ctx(id) {
        c.link.displays_changed();
    }
}

/// A message to the viewer (pointer shapes).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_send(id: u64, ty: u8, data: *const u8, len: usize) {
    if let Some(c) = ctx(id) {
        c.link.send(ty, bytes_arg(data, len));
    }
}

#[no_mangle]
pub extern "C" fn uulan_hs_keyframe(id: u64) {
    if let Some(c) = ctx(id) {
        c.link.request_keyframe();
    }
}

/// The session can't go on (`why` for the log, `for_viewer` shown there).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_fail(id: u64, why: *const c_char, for_viewer: *const c_char, retry: bool) {
    if let Some(c) = ctx(id) {
        c.link.fail_with(str_arg(why), str_arg(for_viewer), retry);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_hs_copied_text(id: u64, text: *const c_char) {
    if let Some(c) = ctx(id) {
        c.link.copied(Copied::Text(str_arg(text)));
    }
}

/// `paths_json`: JSON array of paths.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_copied_files(id: u64, paths_json: *const c_char) {
    let Some(c) = ctx(id) else { return };
    let v: Value = serde_json::from_str(&str_arg(paths_json)).unwrap_or(Value::Null);
    let paths: Vec<PathBuf> = v.as_array().map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
    c.link.copied(if paths.is_empty() { Copied::ClearFiles } else { Copied::Files(paths) });
}

#[no_mangle]
pub unsafe extern "C" fn uulan_hs_copied_image(id: u64, png: *const u8, len: usize) {
    if let Some(c) = ctx(id) {
        c.link.copied(Copied::Image(bytes_arg(png, len).to_vec()));
    }
}

/// Files were copied here before and now something else was.
#[no_mangle]
pub extern "C" fn uulan_hs_copied_clear(id: u64) {
    if let Some(c) = ctx(id) {
        c.link.copied(Copied::ClearFiles);
    }
}

/// ⌃⌥P typed at this Mac.
#[no_mangle]
pub extern "C" fn uulan_hs_privacy_hotkey() {
    let f = HOTKEY.lock().unwrap().clone();
    if let Some(f) = f {
        f();
    }
}

// The session's file connection, by session token (Swift's pasteboard fetches files the viewer
// copied with these, and so does the self-test).

fn file_link(token: u32, wait: Duration) -> Option<files::FileLink> {
    ctx_by_token(token)?.link.file_link(wait)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_files_list(token: u32, clip: u32) -> *mut c_char {
    cstr(&uulan_mobile::list_clip_json(file_link(token, Duration::from_secs(5)), clip)).into_raw()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_files_fetch(token: u32, clip: u32) -> *mut c_char {
    cstr(&uulan_mobile::fetch_clip_json(file_link(token, Duration::from_secs(5)), clip, "the viewer")).into_raw()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_files_cancel_recv(token: u32) -> bool {
    file_link(token, Duration::ZERO).is_some_and(|l| l.cancel(Dir::Recv))
}

/// A toast at the viewer.
#[no_mangle]
pub unsafe extern "C" fn uulan_host_notice(token: u32, text: *const c_char) {
    if let Some(c) = ctx_by_token(token) {
        c.link.notice(&str_arg(text));
    }
}

// ---- the server ----

static SERVER: Mutex<Option<Arc<hc::Server>>> = Mutex::new(None);
static WEB: uulan_web::Switch = uulan_web::Switch::new();

fn peer(s: &hc::Status) -> Peer {
    Peer {
        text: format!("{} · {}×{} @ {} fps · {}", s.peer, s.size.0, s.size.1, s.fps, s.display),
        second_screen: s.second_screen.clone(),
    }
}

/// Starts the host, or (running already) takes the new password and status callback and turns
/// it back on.
pub fn start(port: u16, password: &str, on_status: Box<dyn Fn(Option<Peer>) + Send + Sync>) -> anyhow::Result<()> {
    let tlog = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Logs/uulan/telemetry.jsonl"));
    start_with(port, password, on_status, true, tlog)
}

/// `ask`: asks for Screen Recording / Accessibility where missing (not in the self-test).
fn start_with(
    port: u16,
    password: &str,
    on_status: Box<dyn Fn(Option<Peer>) + Send + Sync>,
    ask: bool,
    telemetry_log: Option<PathBuf>,
) -> anyhow::Result<()> {
    let mut g = SERVER.lock().unwrap();
    let server = match g.as_ref() {
        Some(s) => {
            s.set_password(password);
            s.clone()
        }
        None => {
            if ask {
                unsafe { ls_request_permissions() };
            }
            let opts = hc::Options { port, password: password.to_string(), max_fps: 144, max_kbps: 400_000, telemetry_log,
                second_screens: uulan_core::config::data_dir().map(|d| d.join("second-screens.json")),
                ..Default::default()
            };
            let s = hc::Server::start(Arc::new(MacPlatform), opts)?;
            hc::log(format!("name: {}", computer_name()));
            for d in displays() {
                hc::log(format!("display {}: {} {}x{}{}", d.id, d.name, d.width, d.height, if d.main { " (main)" } else { "" }));
            }
            #[cfg(target_arch = "x86_64")]
            let _ = std::thread::Builder::new().name("encoder-trial".into()).spawn(|| unsafe { ls_hs_try_encoders() });
            *g = Some(s.clone());
            s
        }
    };
    server.set_on_status(move |s| on_status(s.as_ref().map(peer)));
    server.set_enabled(true);
    Ok(())
}

/// Off: refuses new viewers and ends the current session (the sockets stay bound, so turning it
/// back on can't fail on a busy port).
pub fn stop() {
    WEB.off();
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.set_enabled(false);
    }
}

/// The web viewer's page, while the host is on: its port.
pub fn set_web(on: bool) -> anyhow::Result<Option<u16>> {
    let Some(server) = SERVER.lock().unwrap().clone() else { return Ok(None) };
    let dir = uulan_core::config::data_dir().unwrap_or_else(std::env::temp_dir);
    WEB.set(&server, on, &dir)
}

pub fn disconnect() {
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.disconnect();
    }
}

pub fn move_second_screen(side: Side) {
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.move_second_screen(side);
    }
}

pub fn set_password(password: &str) {
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.set_password(password);
    }
}

// ---- for the self-test (SelfTest.swift) ----

/// The viewer's copied files, kept here instead of going on the pasteboard while a test watches.
static TEST_CLIPS: Mutex<Option<Vec<Value>>> = Mutex::new(None);
static TEST_SESSION: AtomicU64 = AtomicU64::new(0);

/// Starts the host on `port`, its telemetry log at `telemetry_log` ("": none): NULL, or the error
/// (free with uulan_free_string).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_test_start(port: u16, password: *const c_char, telemetry_log: *const c_char) -> *mut c_char {
    let tlog = Some(str_arg(telemetry_log)).filter(|p| !p.is_empty()).map(PathBuf::from);
    let r = start_with(
        port,
        &str_arg(password),
        Box::new(|s| {
            TEST_SESSION.store(s.is_some() as u64, Relaxed);
        }),
        false,
        tlog,
    );
    match r {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => cstr(&format!("{e:#}")).into_raw(),
    }
}

/// Off, and the telemetry log written out.
#[no_mangle]
pub extern "C" fn uulan_hs_test_stop() {
    stop();
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.flush_telemetry();
    }
}

#[no_mangle]
pub extern "C" fn uulan_hs_test_disconnect() {
    disconnect();
}

#[no_mangle]
pub extern "C" fn uulan_hs_test_has_session() -> bool {
    TEST_SESSION.load(Relaxed) != 0
}

/// While on, files the viewer copies are kept for uulan_hs_test_take_clips.
#[no_mangle]
pub extern "C" fn uulan_hs_test_watch_clips(on: bool) {
    *TEST_CLIPS.lock().unwrap() = on.then(Vec::new);
}

/// JSON array of {"token": T, "clip": {...}} since the last call.
#[no_mangle]
pub extern "C" fn uulan_hs_test_take_clips() -> *mut c_char {
    let v = TEST_CLIPS.lock().unwrap().as_mut().map(std::mem::take).unwrap_or_default();
    cstr(&Value::Array(v).to_string()).into_raw()
}

/// As if `paths_json` (JSON array) was copied on this Mac during the current session.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_test_copy_files(paths_json: *const c_char) {
    let v: Value = serde_json::from_str(&str_arg(paths_json)).unwrap_or(Value::Null);
    let paths: Vec<PathBuf> = v.as_array().map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
    let c = CTXS.lock().unwrap().values().find(|c| !c.link.stopped()).cloned();
    if let Some(c) = c {
        c.link.copied(Copied::Files(paths));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_by_what_the_mac_encodes() {
        let pick = |(hevc, hevc_optional, regions, h264_regions), mac| {
            let spec = VideoSpec {
                req: (0, 0),
                regions,
                viewport: None,
                hevc,
                hevc_optional,
                h264_regions,
                chroma_444: false,
                cursor_in_video: false,
                audio: false,
                rates: Box::new(|_, _| (60, 20_000)),
                motion: Default::default(),
            };
            pick_codec(&spec, mac)
        };
        let silicon = ENC_HEVC | ENC_HEVC_FAST | ENC_HEVC_REGIONS | ENC_H264_REGIONS;
        let (intel, slow) = (ENC_HEVC | ENC_HEVC_FAST | ENC_H264_REGIONS, ENC_HEVC | ENC_H264_REGIONS);
        // Automatic, with region updates and without; set to HEVC; set to H.264; an older viewer's automatic.
        let (auto, plain, hevc, h264, old) =
            ((true, false, 8, true), (true, true, 0, false), (true, false, 8, false), (false, false, 8, false), (true, false, 8, false));
        for asked in [auto, plain, hevc, h264, old] {
            assert_eq!(pick(asked, silicon), (asked.0, asked.2), "Apple silicon does as asked");
        }
        for mac in [intel, slow] {
            assert_eq!(pick(auto, mac), (false, 8), "region updates in H.264");
            assert_eq!(pick(hevc, mac), (true, 8), "the encoder falls back to plain video");
            assert_eq!(pick(h264, mac), (false, 8));
        }
        assert_eq!((pick(plain, intel), pick(plain, slow)), ((true, 0), (false, 0)));
        // No region updates at all: HEVC. No HEVC: H.264, with region updates for who composes them.
        assert_eq!(pick(auto, ENC_HEVC | ENC_HEVC_FAST), (true, 8));
        assert_eq!((pick(auto, ENC_H264_REGIONS), pick(old, ENC_H264_REGIONS)), ((false, 8), (false, 0)));
    }
}
