//! The Mac host: the shared engine (uulan_host_core: handshake, UDP, adaptation, privacy screen,
//! clipboard and file connection) with thin Swift adapters behind it
//! (host/Sources/UulanMac/HostAdapters.swift): capture + encode, input, pointer, pasteboard,
//! privacy windows. Rust calls `ls_hs_*`; Swift calls back `uulan_hs_*` with the session's id.

use super::{cstr, take};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, CStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use uulan_core::files::{self, ClipFiles, Dir};
use uulan_core::proto::{self, DisplayInfo};
use uulan_host_core::regions::{self as host_regions, Job, RegionCoder, Step};
use uulan_host_core::{
    self as hc, Clipboard, Copied, Cursor, DisplayRequest, FrameOut, Host, HostSession, Input, LinkSource, Privacy, Refusal,
    Service, SessionLink, Video, VideoInfo, VideoSpec, VideoStats,
};

extern "C" {
    /// libSystem: nonzero on the main thread.
    fn pthread_main_np() -> i32;
    fn ls_computer_name() -> *mut c_char;
    fn ls_request_permissions();
    fn ls_hs_displays() -> *mut c_char;
    fn ls_hs_open(id: u64, token: u32, fd: i32, peer: *const c_char, display_id: u32, req_w: u32, req_h: u32, fps: u32, sw: u16, sh: u16, sc: u16) -> *mut c_char;
    fn ls_hs_close(id: u64);
    /// `regions`: the region updates granted (VideoSpec::regions; 0: plain video).
    fn ls_hs_video_start(id: u64, hevc: bool, chroma_444: bool, cursor_in_video: bool, audio: bool, regions: u32) -> *mut c_char;
    fn ls_hs_video_rate(id: u64, fps: u32, kbps: u32);
    fn ls_hs_video_resize(id: u64, w: u32, h: u32, fps: u32, kbps: u32) -> *mut c_char;
    fn ls_hs_video_keyframe(id: u64);
    fn ls_hs_video_stats(id: u64, out: *mut u64, n: usize);
    fn ls_hs_video_stop(id: u64);
    /// `keycode`: the macOS virtual key code (uulan_core::keymap::to_mac).
    fn ls_hs_key(id: u64, keycode: u16, down: bool, repeat: bool);
    fn ls_hs_button(id: u64, button: u8, down: bool, x: u16, y: u16, at_current: bool);
    fn ls_hs_scroll(id: u64, dx: i16, dy: i16);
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
}

// ---- the session registry: what Swift's callbacks reach by id ----

/// The engine's side of one session, for Swift's callbacks.
struct Ctx {
    link: Arc<SessionLink>,
    video: Mutex<Option<FrameOut>>,
    audio: Mutex<Option<FrameOut>>,
    /// The request, for `uulan_hs_plan` (sizes and rates once the display's size is known).
    plan: Mutex<Option<Plan>>,
    /// Waiting for the first frame of a resize.
    announce: Mutex<Option<Box<dyn FnOnce(u32, bool) + Send>>>,
    hotkey: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// HEVC region updates (uulan_hs_region_*), once granted.
    regions: Mutex<Option<Regions>>,
}

/// The region coder of a session and the pictures it is encoding (planned on Swift's region
/// encoder thread, finished there or in the full-size encoder's output callback).
struct Regions {
    tiered: bool,
    coder: Option<RegionCoder>,
    /// The pictures being encoded, oldest first: atlas and masked ones one at a time, the
    /// full-size encoder's plain ones up to two (the next is planned while one is in flight).
    jobs: VecDeque<Job>,
    logged_us: u64,
}

struct Plan {
    req: (u32, u32),
    viewport: Option<(u32, u32)>,
    hevc: bool,
    rates: Box<dyn Fn((u32, u32), (u32, u32)) -> (u32, u32) + Send + Sync>,
}

static CTXS: LazyLock<Mutex<HashMap<u64, Arc<Ctx>>>> = LazyLock::new(Default::default);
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
    json_of(unsafe { ls_hs_displays() })
        .as_array()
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
        proto::legacy_caps(proto::OS_MAC) | proto::CAP_HEVC_REGIONS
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

    fn open(&self, req: &DisplayRequest, link: Arc<SessionLink>) -> Result<Box<dyn HostSession>, Refusal> {
        let id = NEXT_ID.fetch_add(1, Relaxed);
        let ctx = Arc::new(Ctx {
            link: link.clone(),
            video: Mutex::new(None),
            audio: Mutex::new(None),
            plan: Mutex::new(None),
            announce: Mutex::new(None),
            hotkey: Mutex::new(None),
            regions: Mutex::new(None),
        });
        CTXS.lock().unwrap().insert(id, ctx);
        let peer = cstr(&link.peer().map(|p| p.ip().to_string()).unwrap_or_default());
        let (sw, sh, sc) = req.screen.unwrap_or((0, 0, 0));
        let v = json_of(unsafe {
            ls_hs_open(id, link.token(), link.raw_fd(), peer.as_ptr(), req.display_id, req.req.0, req.req.1, req.fps, sw, sh, sc)
        });
        if let Some(why) = v["error"].as_str() {
            CTXS.lock().unwrap().remove(&id);
            return Err(Refusal { status: v["status"].as_u64().unwrap_or(3) as u8, why: why.to_string() });
        }
        Ok(Box::new(MacSession {
            id,
            display: (v["display_id"].as_u64().unwrap_or(0) as u32, v["name"].as_str().unwrap_or("").to_string()),
        }))
    }
}

struct MacSession {
    id: u64,
    display: (u32, String),
}

impl HostSession for MacSession {
    fn displays(&self) -> Vec<DisplayInfo> {
        displays()
    }

    fn display(&self) -> (u32, String) {
        self.display.clone()
    }

    fn start_video(&self, spec: VideoSpec, out: FrameOut) -> anyhow::Result<Arc<dyn Video>> {
        let c = ctx(self.id).ok_or_else(|| anyhow::anyhow!("session stopped during startup"))?;
        *c.video.lock().unwrap() = Some(out);
        *c.plan.lock().unwrap() = Some(Plan { req: spec.req, viewport: spec.viewport, hevc: spec.hevc, rates: spec.rates });
        if spec.regions != 0 {
            let tiered = spec.regions & uulan_core::regions::CAP_TIERS != 0;
            *c.regions.lock().unwrap() = Some(Regions { tiered, coder: None, jobs: VecDeque::new(), logged_us: 0 });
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
        Ok(Arc::new(MacVideo { id: self.id, info: Mutex::new(info) }))
    }

    fn input(&self) -> Option<Arc<dyn Input>> {
        Some(Arc::new(MacInput(self.id)))
    }

    fn start_cursor(&self) -> Option<Box<dyn Cursor>> {
        let scale = ctx(self.id)?.link.cursor_scale();
        unsafe { ls_hs_cursor_start(self.id, scale) };
        Some(Box::new(MacCursor(self.id)))
    }

    /// The audio is captured with the video (ScreenCaptureKit); this only forwards it.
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
    info: Mutex<VideoInfo>,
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
        let mut a = [0u64; 20];
        unsafe { ls_hs_video_stats(self.id, a.as_mut_ptr(), a.len()) };
        let stage = |i: usize| hc::stats::StageSummary { count: a[i], sum_us: a[i + 1], avg_us: a[i + 2], p95_us: a[i + 3], max_us: a[i + 4] };
        VideoStats {
            captured: a[0] as u32,
            encoded: a[1] as u32,
            superseded: a[2] as u32,
            dropped: a[3] as u32,
            keyframes: a[4] as u32,
            desktop: None,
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
    fn scroll(&self, dx: i16, dy: i16) {
        unsafe { ls_hs_scroll(self.0, dx, dy) };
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

impl Privacy for MacPrivacy {
    fn cover(&mut self, image: Option<Vec<u8>>, on_hotkey: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
        if let Some(c) = ctx(self.0) {
            *c.hotkey.lock().unwrap() = Some(Arc::from(on_hotkey));
        }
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
        if let Some(c) = ctx(self.0) {
            c.hotkey.lock().unwrap().take();
        }
    }

    fn set_image(&mut self, image: Option<Vec<u8>>) {
        let img = image.unwrap_or_default();
        unsafe { ls_hs_privacy_image(self.0, img.as_ptr(), img.len()) };
    }

    fn displays_off(&mut self, _screen: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
        if unsafe { ls_hs_privacy_dark(self.0, true) } {
            Ok(())
        } else {
            anyhow::bail!("the displays did not go dark")
        }
    }

    fn displays_on(&mut self) {
        unsafe { ls_hs_privacy_dark(self.0, false) };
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

/// During ls_hs_video_start, once the display's size is known: `out` gets base w, h, stream
/// w, h, fps, kbps.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_plan(id: u64, native_w: u32, native_h: u32, out: *mut u32) -> bool {
    let Some(c) = ctx(id) else { return false };
    let g = c.plan.lock().unwrap();
    let Some(p) = g.as_ref() else { return false };
    let native = (native_w, native_h);
    let base = hc::stream::base_size(native, p.req, p.hevc, false);
    let size = hc::stream::window_size(native, base, p.viewport, 0);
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

// ---- HEVC region updates (RegionEncoder.swift) ----

/// An NV12 picture's planes (a locked CVPixelBuffer).
#[repr(C)]
pub struct UulanNv12 {
    y: *mut u8,
    y_stride: usize,
    uv: *mut u8,
    uv_stride: usize,
}

impl UulanNv12 {
    /// The planes' bytes for a `w`×`h` picture.
    unsafe fn planes<'a>(p: *const UulanNv12, w: u16, h: u16) -> Option<(&'a mut [u8], usize, &'a mut [u8], usize)> {
        let p = p.as_ref()?;
        let (w, h) = (w as usize, h as usize);
        let ylen = uulan_core::regions::span(w, h, p.y_stride)?;
        let uvlen = uulan_core::regions::span(w, h / 2, p.uv_stride)?;
        if p.y.is_null() || p.uv.is_null() {
            return None;
        }
        Some((std::slice::from_raw_parts_mut(p.y, ylen), p.y_stride, std::slice::from_raw_parts_mut(p.uv, uvlen), p.uv_stride))
    }

    unsafe fn view<'a>(p: *const UulanNv12, w: u16, h: u16) -> Option<uulan_core::regions::Nv12<'a>> {
        let (y, ys, uv, uvs) = Self::planes(p, w, h)?;
        uulan_core::regions::Nv12::new(y, ys, uv, uvs, w, h)
    }
}

fn region_log(r: &mut Regions, now: u64) {
    if now.saturating_sub(r.logged_us) >= 5_000_000 {
        if let Some(c) = &mut r.coder {
            if r.logged_us != 0 {
                hc::log(format!("regions: {} qp {} {}", c.take_stats().summary(), c.qp(), c.choice()));
            } else {
                c.take_stats();
                c.choice();
            }
        }
        r.logged_us = now;
    }
}

/// What the capture `cur` (`w`×`h`) becomes, against `prev`: the capture sent last (null when
/// none); `busy`: full-size pictures are still being encoded. Returns 0: nothing to send; 1: a
/// packet was sent as frame `frame_id`; 2: encode, with `out` (9 values): the atlas width and
/// height (0: the whole capture, full-size encoder), kbps, whether it must be an IDR, up to two
/// atlas sizes to close first (width, height; 0 none), then the atlas picture's QP (0: the
/// encoder's rate control at kbps); 3: finish the pictures in flight, then ask again; 4: the step
/// takes the pictures themselves, which may still have no planes (NULL) until then: lock them,
/// then ask again. (Locking a capture waits for the GPU to finish it, as the encoder does itself.)
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_plan(
    id: u64,
    prev: *const UulanNv12,
    cur: *const UulanNv12,
    w: u16,
    h: u16,
    force_key: bool,
    kbps: u32,
    capture_us: u64,
    frame_id: u32,
    busy: bool,
    out: *mut u32,
) -> u8 {
    let Some(c) = ctx(id) else { return 0 };
    let has_prev = !prev.is_null();
    let pictures = UulanNv12::view(prev, w, h).zip(UulanNv12::view(cur, w, h));
    let mut g = c.regions.lock().unwrap();
    let Some(r) = g.as_mut() else { return 0 };
    if r.coder.as_ref().is_none_or(|c| c.size() != (w, h)) {
        r.coder = Some(RegionCoder::new(w, h, r.tiered));
        r.jobs.clear();
    }
    let now = uulan_core::net::now_us();
    region_log(r, now);
    let step = match r.coder.as_mut().unwrap().begin(has_prev, force_key, kbps, now, busy) {
        Some(step) => step,
        None => {
            let Some((prev, cur)) = pictures else { return 4 };
            // Compared without the lock: the full-size encoder's output, landing meanwhile, takes
            // it to go out.
            let tiered = r.tiered;
            drop(g);
            let plan = host_regions::analyze(tiered, prev, cur);
            g = c.regions.lock().unwrap();
            let Some(r) = g.as_mut() else { return 0 };
            let Some(coder) = r.coder.as_mut().filter(|c| c.size() == (w, h)) else { return 0 };
            coder.decide(plan, cur, kbps, now)
        }
    };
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
            1
        }
        Step::Encode(job) => {
            let o = std::slice::from_raw_parts_mut(out, 10);
            o.fill(0);
            let (aw, ah) = job.atlas.unwrap_or((0, 0));
            o[..4].copy_from_slice(&[aw as u32, ah as u32, job.kbps, job.key as u32]);
            for (i, &(cw, ch)) in job.close.iter().take(2).enumerate() {
                o[4 + 2 * i] = cw as u32;
                o[5 + 2 * i] = ch as u32;
            }
            o[8] = job.qp as u32;
            o[9] = job.estimate as u32;
            r.jobs.push_back(job);
            2
        }
    }
}

/// Blocks the viewer got blurred, sent again sharp from `cur` (the capture sent last), as
/// `RegionCoder::refine`: returns and does as `uulan_hs_region_plan`.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_refine(id: u64, cur: *const UulanNv12, w: u16, h: u16, kbps: u32, frame_id: u32, busy: bool, out: *mut u32) -> u8 {
    let Some(c) = ctx(id) else { return 0 };
    let Some(cur) = UulanNv12::view(cur, w, h) else { return 0 };
    let mut g = c.regions.lock().unwrap();
    let Some(coder) = g.as_mut().and_then(|r| r.coder.as_mut()).filter(|c| c.size() == (w, h)) else { return 0 };
    let now = uulan_core::net::now_us();
    let step = coder.refine(cur, kbps, now, busy);
    region_step(&c, g, step, now, frame_id, out)
}

/// When to call `uulan_hs_region_refine` next: µs from now, 0 if nothing is blurred.
#[no_mangle]
pub extern "C" fn uulan_hs_region_refine_due(id: u64) -> u64 {
    let Some(c) = ctx(id) else { return 0 };
    let g = c.regions.lock().unwrap();
    g.as_ref().and_then(|r| r.coder.as_ref()).and_then(|c| c.refine_due(uulan_core::net::now_us())).unwrap_or(0)
}

/// A plain picture handed to the encoder (out[9] of the plan): `cur` compared with `prev`, for
/// what region updates would have sent.
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_estimate(id: u64, prev: *const UulanNv12, cur: *const UulanNv12, w: u16, h: u16) {
    let Some(c) = ctx(id) else { return };
    let (Some(prev), Some(cur)) = (UulanNv12::view(prev, w, h), UulanNv12::view(cur, w, h)) else { return };
    let Some(tiered) = c.regions.lock().unwrap().as_ref().map(|r| r.tiered) else { return };
    let plan = host_regions::analyze(tiered, prev, cur);
    let mut g = c.regions.lock().unwrap();
    if let Some(Regions { coder: Some(coder), .. }) = g.as_mut() {
        if coder.size() == (w, h) {
            coder.estimate(plan, cur);
        }
    }
}

/// Copies the changed blocks of `cur` into `atlas` (the planned atlas size).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_pack(id: u64, cur: *const UulanNv12, w: u16, h: u16, atlas: *const UulanNv12) -> bool {
    let Some(c) = ctx(id) else { return false };
    let g = c.regions.lock().unwrap();
    let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_ref() else { return false };
    let Some((aw, ah)) = jobs.back().and_then(|j| j.atlas) else { return false };
    let job = jobs.back().unwrap();
    let (Some(cur), Some((y, ys, uv, uvs))) = (UulanNv12::view(cur, w, h), UulanNv12::planes(atlas, aw, ah)) else { return false };
    coder.pack(job, cur, y, ys, uv, uvs)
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

/// The oldest picture being encoded failed: its encoder starts over with an IDR.
#[no_mangle]
pub extern "C" fn uulan_hs_region_failed(id: u64) {
    let Some(c) = ctx(id) else { return };
    let mut g = c.regions.lock().unwrap();
    if let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_mut() {
        if let Some(job) = jobs.pop_front() {
            coder.failed(&job);
        }
    }
}

/// The oldest picture being encoded, its access unit: sent as frame `frame_id` (true), or not (an
/// IDR was due and this isn't one: the encoder starts over).
#[no_mangle]
pub unsafe extern "C" fn uulan_hs_region_finish(
    id: u64,
    au: *const u8,
    len: usize,
    key: bool,
    capture_us: u64,
    encode_done_us: u64,
    frame_id: u32,
) -> bool {
    let Some(c) = ctx(id) else { return false };
    let mut g = c.regions.lock().unwrap();
    let Some(Regions { coder: Some(coder), jobs, .. }) = g.as_mut() else { return false };
    let Some(job) = jobs.pop_front() else { return false };
    let Some(p) = coder.finish(job, bytes_arg(au, len), key) else { return false };
    coder.commit(frame_id);
    drop(g);
    let out = c.video.lock().unwrap().clone();
    if let Some(out) = out {
        if p.region {
            out.send_region(p.data, capture_us, encode_done_us, frame_id);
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
pub extern "C" fn uulan_hs_privacy_hotkey(id: u64) {
    let f = ctx(id).and_then(|c| c.hotkey.lock().unwrap().clone());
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

fn status_text(s: &hc::Status) -> String {
    format!("{} · {}×{} @ {} fps · {}", s.peer, s.size.0, s.size.1, s.fps, s.display)
}

/// Starts the host, or (running already) takes the new password and status callback and turns
/// it back on.
pub fn start(port: u16, password: &str, on_status: Box<dyn Fn(Option<String>) + Send + Sync>) -> anyhow::Result<()> {
    let tlog = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Logs/uulan/telemetry.jsonl"));
    start_with(port, password, on_status, true, tlog)
}

/// `ask`: asks for Screen Recording / Accessibility where missing (not in the self-test).
fn start_with(
    port: u16,
    password: &str,
    on_status: Box<dyn Fn(Option<String>) + Send + Sync>,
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
            let opts = hc::Options { port, password: password.to_string(), max_fps: 144, max_kbps: 400_000, telemetry_log, ..Default::default() };
            let s = hc::Server::start(Arc::new(MacPlatform), opts)?;
            hc::log(format!("name: {}", computer_name()));
            for d in displays() {
                hc::log(format!("display {}: {} {}x{}{}", d.id, d.name, d.width, d.height, if d.main { " (main)" } else { "" }));
            }
            *g = Some(s.clone());
            s
        }
    };
    server.set_on_status(move |s| on_status(s.as_ref().map(status_text)));
    server.set_enabled(true);
    Ok(())
}

/// Off: refuses new viewers and ends the current session (the sockets stay bound, so turning it
/// back on can't fail on a busy port).
pub fn stop() {
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.set_enabled(false);
    }
}

pub fn disconnect() {
    if let Some(s) = SERVER.lock().unwrap().as_ref() {
        s.disconnect();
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
