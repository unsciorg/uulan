//! A host with nothing behind it, to work on the page: no screen is captured, no mouse moved, no
//! clipboard touched. What a viewer does is printed, one JSON object a line; lines on stdin do what
//! happens at a host ({"copy":"text"}, {"copy_file":"/path"}, {"copy_picture":"/path.png"},
//! {"notice":"text"}, {"end":true}).
//!
//!     UULAN_WEB_PAGE=crates/web/page cargo run -p uulan-web --example fake_host -- DIR [PORT] [VIDEO.h264]
//!
//! DIR gets the certificate and what is sent (DIR/received), and is what the viewer may browse.
//! The video is an Annex B file with one keyframe, at its start, and an access unit delimiter
//! before every picture; without one, a small still. It has one size: a session whose rate falls so
//! far that a real host would send smaller pictures ends, and the page connects again.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uulan_core::files::{place, Browse, ClipFiles, EntryKind};
use uulan_core::net::now_us;
use uulan_core::proto::*;
use uulan_host_core::*;

fn say(v: Value) {
    println!("{v}");
}

/// The session's link, and what is copied here.
#[derive(Default)]
struct Here {
    link: Option<Arc<SessionLink>>,
    files: Vec<PathBuf>,
}

struct Fake {
    dir: PathBuf,
    video: Arc<Vec<Vec<u8>>>,
    size: (u32, u32),
    here: Arc<Mutex<Here>>,
}

impl Fake {
    fn displays(&self) -> Vec<DisplayInfo> {
        let (width, height) = (self.size.0 as u16, self.size.1 as u16);
        [(1, true, "Left"), (2, false, "Right")].map(|(id, main, name)| DisplayInfo { id, width, height, main, name: name.into() }).to_vec()
    }
}

impl Host for Fake {
    fn os(&self) -> u8 {
        OS_WINDOWS
    }
    fn caps(&self) -> u32 {
        CAP_PRIVACY_COVER | CAP_PRIVACY_IMAGE | CAP_SMALL_PACKETS | CAP_FILE_PULL
    }
    fn name(&self) -> String {
        "fake".into()
    }
    fn displays(&self) -> Vec<DisplayInfo> {
        Fake::displays(self)
    }
    fn files(&self) -> Option<Arc<dyn Files>> {
        Some(Arc::new(Dir(self.dir.clone())))
    }
    fn open(&self, req: &DisplayRequest, link: Arc<SessionLink>, kept: Option<Kept>) -> Result<Box<dyn HostSession>, Refusal> {
        self.here.lock().unwrap().link = Some(link.clone());
        let display = if req.display_id == 2 { 2 } else { 1 };
        say(json!({ "open": display, "covered": kept.is_some() }));
        Ok(Box::new(Session {
            host: Fake { dir: self.dir.clone(), video: self.video.clone(), size: self.size, here: self.here.clone() },
            link,
            display,
            kept: Mutex::new(kept.map(|k| k.downcast().unwrap())),
        }))
    }
}

struct Session {
    host: Fake,
    link: Arc<SessionLink>,
    display: u32,
    /// The cover of the session before.
    kept: Mutex<Option<Box<Cover>>>,
}

impl HostSession for Session {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.host.displays()
    }
    fn display(&self) -> (u32, String) {
        (self.display, if self.display == 1 { "Left" } else { "Right" }.into())
    }
    fn start_video(&self, spec: VideoSpec, out: FrameOut) -> anyhow::Result<Arc<dyn Video>> {
        let size = self.host.size;
        let (fps, _) = (spec.rates)(size, size);
        let info = VideoInfo { native: size, base: size, size, encoder: "a file".into(), ..Default::default() };
        let v = Arc::new(Film { info, fps: AtomicU32::new(fps), key: AtomicBool::new(false), stop: AtomicBool::new(false), sent: AtomicU32::new(0) });
        let (film, frames, link) = (v.clone(), self.host.video.clone(), self.link.clone());
        std::thread::spawn(move || {
            let (mut at, mut next) = (0, Instant::now());
            for id in 1.. {
                if film.stop.load(Relaxed) || link.stopped() {
                    break;
                }
                if film.key.swap(false, Relaxed) || at == frames.len() {
                    at = 0;
                }
                let t = now_us();
                out.send_frame(frames[at].clone(), at == 0, t, t, id);
                film.sent.fetch_add(1, Relaxed);
                at += 1;
                next += Duration::from_micros(1_000_000 / film.fps.load(Relaxed).clamp(1, 120) as u64);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Ok(v)
    }
    fn input(&self) -> Option<Arc<dyn Input>> {
        Some(Arc::new(Print))
    }
    /// An arrow with an empty border, as a Mac's; then every ten seconds a bar in its place, or the
    /// arrow again. As from a real host a shape is sent once, `CursorSet` only goes back to it.
    fn start_cursor(&self) -> Option<Box<dyn Cursor>> {
        let link = self.link.clone();
        std::thread::spawn(move || {
            for n in 0u32.. {
                let id = 1 + n % 2;
                let mut w = Writer::with_capacity(4096);
                w.u32(id);
                if n < 2 {
                    let (cols, rows, at) = if id == 1 { (17u16, 24u16, 3) } else { (9, 18, 0) };
                    w.u16(at).u16(at).u16(cols).u16(rows);
                    for (y, x) in (0..rows).flat_map(|y| (0..cols).map(move |x| (y, x))) {
                        let on = id == 2 || (x >= at && y >= at && x - at <= (y - at) * 3 / 4 && y < 19);
                        w.bytes(&[if on { 255 } else { 0 }; 4]);
                    }
                }
                if link.stopped() || !link.send(if n < 2 { T_CURSOR_SHAPE } else { T_CURSOR_SET }, &w.0) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(10));
            }
        });
        None
    }
    /// A quiet 440 Hz.
    fn start_audio(&self, out: FrameOut) -> Option<Box<dyn Service>> {
        let link = self.link.clone();
        std::thread::spawn(move || {
            let (mut n, mut next) = (0u32, Instant::now());
            while !link.stopped() {
                let mut pcm = Vec::with_capacity(960);
                for _ in 0..480 {
                    let v = ((n as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 1000.0) as i16;
                    pcm.extend([v, v]);
                    n = (n + 1) % 48000;
                }
                out.send_audio(&pcm, 2, 48000, now_us());
                next += Duration::from_millis(10);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        struct Playing;
        impl Service for Playing {
            fn stop(&self) {}
        }
        Some(Box::new(Playing))
    }
    fn start_clipboard(&self, _files: bool) -> Option<Arc<dyn Clipboard>> {
        Some(Arc::new(Print))
    }
    fn privacy(&self) -> Option<Box<dyn Privacy>> {
        Some(Box::new(Covers(self.kept.lock().unwrap().take())))
    }
    fn copied_files(&self) -> Result<Vec<PathBuf>, String> {
        Ok(self.host.here.lock().unwrap().files.clone())
    }
    fn stop(&self) {
        say(json!({ "over": true }));
    }
}

struct Film {
    info: VideoInfo,
    fps: AtomicU32,
    key: AtomicBool,
    stop: AtomicBool,
    sent: AtomicU32,
}

impl Video for Film {
    fn info(&self) -> VideoInfo {
        self.info.clone()
    }
    fn set_rate(&self, fps: u32, kbps: u32) {
        self.fps.store(fps, Relaxed);
        say(json!({ "rate": [fps, kbps] }));
    }
    fn resize(&self, _: (u32, u32), _: u32, _: u32, _: Box<dyn FnOnce(u32, bool) + Send>) -> anyhow::Result<()> {
        anyhow::bail!("a file has one size")
    }
    fn request_keyframe(&self) {
        self.key.store(true, Relaxed);
    }
    fn take_stats(&self) -> VideoStats {
        let n = self.sent.swap(0, Relaxed);
        VideoStats { captured: n, encoded: n, ..Default::default() }
    }
    fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}

/// Says what is done to it.
struct Print;

impl Input for Print {
    fn key(&self, sc: u16, down: bool, repeat: bool) {
        say(json!({ "key": sc, "down": down, "repeat": repeat }));
    }
    fn button(&self, button: u8, down: bool, x: u16, y: u16, at_current: bool) {
        say(json!({ "button": button, "down": down, "at": if at_current { Value::Null } else { json!([x, y]) } }));
    }
    fn scroll(&self, dx: i16, dy: i16, kind: ScrollKind) {
        say(json!({ "scroll": [dx, dy], "kind": format!("{kind:?}") }));
    }
    fn mouse_move(&self, x: u16, y: u16) {
        say(json!({ "move": [x, y] }));
    }
    fn mouse_rel(&self, dx: i16, dy: i16) {
        say(json!({ "relative": [dx, dy] }));
    }
    fn release_all(&self) {
        say(json!({ "release_all": true }));
    }
    fn paste(&self) {
        say(json!({ "paste": true }));
    }
}

impl Clipboard for Print {
    fn apply_text(&self, text: String) {
        say(json!({ "clipboard": text }));
    }
    fn offer_files(&self, clip: ClipFiles, _: LinkSource) {
        say(json!({ "offered": clip.tops }));
    }
    fn withdraw_files(&self) {}
    fn begin_image(&self) -> u64 {
        0
    }
    fn apply_image(&self, _: u64, png: Vec<u8>) {
        say(json!({ "picture": png.len() }));
    }
    fn paste_files(&self, items: Vec<PathBuf>, then: Box<dyn FnOnce() + Send>) {
        say(json!({ "paste_files": items }));
        then();
    }
    fn stop(&self) {}
}

/// Up as long as it is there.
struct Cover;

impl Drop for Cover {
    fn drop(&mut self) {
        say(json!({ "cover": false }));
    }
}

struct Covers(Option<Box<Cover>>);

impl Privacy for Covers {
    fn cover(&mut self, image: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
        say(json!({ "cover": image.map_or(0, |i| i.len()) }));
        self.0 = Some(Box::new(Cover));
        Ok("fake".into())
    }
    fn uncover(&mut self) {
        self.0 = None;
    }
    fn keep(&mut self) -> Option<Kept> {
        Some(self.0.take()?)
    }
    fn on(&self) -> (bool, bool) {
        (self.0.is_some(), false)
    }
    fn set_image(&mut self, image: Option<Vec<u8>>) {
        say(json!({ "cover_image": image.map(|i| i.len()) }));
    }
    fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
        anyhow::bail!("没有显示器可以关")
    }
    fn displays_on(&mut self) {}
}

struct Dir(PathBuf);

impl Files for Dir {
    fn save_dir(&self) -> PathBuf {
        self.0.join("received")
    }
    fn stage_dir(&self) -> PathBuf {
        self.0.join("staged")
    }
    fn browse(&self) -> Arc<Browse> {
        let dir = self.0.clone();
        Arc::new(Browse::plain(move || place("测试文件夹", &dir, EntryKind::Place).into_iter().collect()))
    }
    fn reveal(&self, p: &Path) {
        say(json!({ "received": p }));
    }
}

/// The access units of an Annex B file.
fn pictures(all: &[u8]) -> Vec<Vec<u8>> {
    let mut at: Vec<usize> = all.windows(5).enumerate().filter(|(_, w)| w[..4] == [0, 0, 0, 1] && w[4] & 31 == 9).map(|(i, _)| i).collect();
    if at.first() != Some(&0) {
        at.insert(0, 0);
    }
    at.push(all.len());
    at.windows(2).map(|w| all[w[0]..w[1]].to_vec()).collect()
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("a folder for its files"));
    let port = args.next().map_or(Ok(47930), |p| p.parse())?;
    let (video, size) = match args.next() {
        Some(p) => {
            let size = std::env::var("SIZE").ok().and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))));
            (std::fs::read(p)?, size.unwrap_or((1920, 1080)))
        }
        None => (include_bytes!("../../web-viewer/src/test.h264").to_vec(), (320, 192)),
    };
    for d in ["received", "staged"] {
        std::fs::create_dir_all(dir.join(d))?;
    }
    let here = Arc::new(Mutex::new(Here::default()));
    let host = Arc::new(Fake { dir: dir.clone(), video: Arc::new(pictures(&video)), size, here: here.clone() });
    let server = Server::start(host, Options { port, password: "fake".into(), ..Default::default() })?;
    let web = uulan_web::Gateway::start(server.clone(), &dir)?;
    say(json!({ "page": format!("https://127.0.0.1:{}/", web.port()), "password": "fake" }));

    for line in std::io::stdin().lines() {
        let Ok(v) = serde_json::from_str::<Value>(&line?) else { continue };
        let link = here.lock().unwrap().link.clone();
        let Some(link) = link else { continue };
        if let Some(t) = v["copy"].as_str() {
            link.copied(Copied::Text(t.into()));
        } else if let Some(p) = v["copy_file"].as_str() {
            here.lock().unwrap().files = vec![p.into()];
            link.copied(Copied::Files(vec![p.into()]));
        } else if let Some(p) = v["copy_picture"].as_str() {
            link.copied(Copied::Image(std::fs::read(p)?));
        } else if let Some(t) = v["notice"].as_str() {
            link.notice(t);
        } else if v["end"] == true {
            server.disconnect();
        }
    }
    Ok(())
}
