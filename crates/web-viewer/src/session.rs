//! One viewer session in a page: connecting, reconnecting, settings, menus, privacy screen,
//! clipboard and files, as `MacSession` (client/src/mac/mod.rs) does it for the Mac's window. The
//! page (page/engine.js) owns the connections, the decoders and the canvas; it calls in here with
//! what happened, and gets told what to do through [`Page`].

use crate::video::{Shot, Video};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use uulan_core::net::carried::{Carried, Running};
use uulan_core::config::{self, EdgeSide, Quality, Settings};
use uulan_core::files::carried::{Answer, CarriedFiles, Item, Page as FilePage, Save};
use uulan_core::files::{self, ClipFiles, Dir, FileEvent, Purpose, Transfers};
use uulan_core::net::{now_us, Event, Params};
use uulan_core::proto::{self, ScrollKind};
use uulan_core::keymap;
use uulan_core::overlay::StatsView;
use uulan_core::session::{self, Privacy, SessionRequest};
use uulan_core::session_ui::{self, Cmd, Entry, MenuKind, Viewer};

/// What the page does. None of these may call back into the session.
pub trait Page: Send + Sync {
    /// For the host's UDP port.
    fn packet(&self, packet: &[u8]);
    /// For its control connection, which `connect` (an event) opened.
    fn control(&self, bytes: &[u8]);
    /// For the file connection (`files_connect`).
    fn files(&self, bytes: &[u8]);
    /// To be decoded and drawn, in order. `captured_ms`: on the page's clock, NaN if not known.
    fn shot(&self, shot: &Shot, captured_ms: f64);
    /// The pointer `id` looks like this.
    /// `display_w`: as in `Event::CursorShape`.
    fn cursor(&self, id: u32, hot: (u16, u16), size: (u16, u16), bgra: &[u8], display_w: u32);
    /// The body of a sound packet (`AudioQueue::packet`).
    fn sound(&self, packet: &[u8]);
    /// Bytes of the batch `id`, `at` in its file `index`, are to be handed to `file_bytes`.
    fn read(&self, id: u32, index: usize, at: u64, len: usize);
    /// Bytes of a batch coming in, for the file the last `save` event began.
    fn saved(&self, id: u32, bytes: &[u8]);
    /// Everything else, as {"event": …}.
    fn event(&self, v: Value);
}

/// What the browser can do.
#[derive(Clone, Copy, Debug, Default)]
pub struct Can {
    /// It has Apple's keys.
    pub mac: bool,
    /// Compose region updates.
    pub regions: bool,
    /// With full chroma as well: the decoder's pixels come through unchanged.
    pub regions_444: bool,
    pub hevc: bool,
    pub hevc_444: bool,
    /// The range flag with which the decoder's pixels come through unchanged.
    pub full_range: bool,
}

/// The host hasn't answered the Hello.
const ANSWER_US: u64 = 20_000_000;
/// How long a broken connection is tried again.
const RETRY_US: u64 = 60_000_000;
/// A copied picture gets to the host before the paste key does; then the host needs a moment to
/// put it on its clipboard.
const PICTURE_US: u64 = 3_000_000;
const PICTURE_TAKEN_US: u64 = 150_000;
/// A picture on the host's clipboard bigger than this isn't fetched unasked.
const PICTURE_MAX: u64 = 32 << 20;

#[derive(Clone, Debug, PartialEq)]
enum Why {
    First,
    /// New settings; `game`: game mode went on or off.
    Apply { game: bool },
    /// The new settings didn't work: back to the ones before.
    Restore,
    /// The connection broke; since when it is being tried.
    Retry { since: u64 },
}

enum Phase {
    Closed,
    Connecting { why: Why, since: u64 },
    Up,
    /// Until the next try.
    Waiting { since: u64, until: u64 },
}

/// How the control connection ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lost {
    /// The host closed it.
    Closed,
    /// The page can't reach the gateway (any more).
    Network,
    /// The gateway couldn't pass it on, for this reason.
    Refused(String),
}

pub struct Web {
    page: Arc<dyn Page>,
    can: Can,
    /// What decodes here, in words.
    decoder: Option<String>,
    phase: Phase,
    link: Option<Carried>,
    video: Arc<Mutex<Video>>,
    req: SessionRequest,
    /// What the session last came up with.
    good: SessionRequest,
    good_game: bool,
    /// As the page last got them to keep.
    saved: String,
    /// 4:4:4 can't be shown here after all.
    no_444: bool,
    stream: Option<session_ui::Stream>,
    fullscreen: bool,
    game: bool,
    /// Settings were changed again while the last ones were being applied.
    again: bool,
    privacy: Privacy,
    viewport: Option<(u16, u16)>,
    visible: bool,
    bye: Option<u8>,
    host_error: Option<(bool, String)>,
    files: Option<CarriedFiles>,
    transfers: Transfers,
    /// Files were copied on the host.
    host_copied: Option<ClipFiles>,
    next_clip: u32,
    /// The paste key follows a picture: when at the latest.
    paste_at: Option<u64>,
    stats_at: u64,
    /// When the session came up (it lasts through reconnects).
    since: u64,
}

struct FilesOut(Arc<dyn Page>);

impl FilePage for FilesOut {
    fn send(&mut self, bytes: &[u8]) {
        self.0.files(bytes);
    }

    fn read(&mut self, id: u32, index: usize, at: u64, len: usize) {
        self.0.read(id, index, at, len);
    }

    fn save(&mut self, id: u32, step: Save) {
        let step = match step {
            Save::Data(b) => return self.0.saved(id, b),
            Save::Begin { purpose, label, files, total } => {
                let clip = matches!(purpose, Purpose::Fetch(_));
                json!({ "step": "begin", "clip": clip, "label": label, "files": files, "total": total })
            }
            Save::Folder(path) => json!({ "step": "folder", "path": path }),
            Save::File { path, size } => json!({ "step": "file", "path": path, "size": size }),
            Save::FileEnd => json!({ "step": "file_end" }),
            Save::Done => json!({ "step": "done" }),
            Save::Discard => json!({ "step": "discard" }),
        };
        self.0.event(json!({ "event": "save", "id": id, "do": step }));
    }
}

fn params_key(p: &Params) -> impl PartialEq {
    (
        (p.width, p.height, p.fps, p.bitrate_kbps, p.hevc, p.prefer_hevc, p.chroma_444),
        (p.audio, p.clipboard, p.display_id, p.cursor_in_video, p.regions),
    )
}

/// What a menu has, by what it is: `"Audio": {…}`, and all of a kind together, `"Fps": [{…}, …]`. For
/// the phone's panel, which offers the same laid out its own way.
fn by_name(menu: &[Entry], out: &mut serde_json::Map<String, Value>) {
    for e in menu {
        match e {
            Entry::Sub { items, .. } => by_name(items, out),
            Entry::Item { cmd: Some(cmd), .. } => {
                let v = session_ui::entries_json(std::slice::from_ref(e))[0].take();
                let name = format!("{cmd:?}");
                match name.split_once('(') {
                    Some((kind, _)) => match out.entry(kind).or_insert_with(|| json!([])) {
                        Value::Array(all) => all.push(v),
                        _ => {}
                    },
                    None => _ = out.insert(name, v),
                }
            }
            _ => {}
        }
    }
}

fn round(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

impl Web {
    /// `v`: {host, port, password, display, native: [w, h], os, screen: [w, h, scale],
    /// viewport: [w, h], decoder, settings}. Connects at once.
    pub fn new(page: Arc<dyn Page>, can: Can, v: &Value) -> Web {
        let num = |v: &Value| v.as_u64().unwrap_or(0);
        let size = |v: &Value| Some((num(&v[0]) as u32, num(&v[1]) as u32)).filter(|s| s.0 > 0 && s.1 > 0);
        let settings: Settings = serde_json::from_value(v["settings"].clone()).unwrap_or_default();
        let req = SessionRequest {
            addr: v["host"].as_str().unwrap_or_default().into(),
            port: num(&v["port"]) as u16,
            password: v["password"].as_str().unwrap_or_default().into(),
            display_id: num(&v["display"]) as u32,
            native: size(&v["native"]),
            host_os: v["os"].as_u64().map(|o| o as u8),
            settings,
            hevc_available: can.hevc,
            size_override: None,
            bitrate_override: None,
            screen: size(&v["screen"]).map(|(w, h)| (w as u16, h as u16, num(&v["screen"][2]).clamp(100, 400) as u16)),
            second_screen: None,
        };
        let mut s = Web {
            page,
            can,
            decoder: v["decoder"].as_str().map(str::to_string),
            phase: Phase::Closed,
            link: None,
            video: Arc::new(Mutex::new(Video::new(false, false, false, (0, 0)))),
            good: req.clone(),
            good_game: false,
            saved: serde_json::to_string(&req.settings).unwrap_or_default(),
            no_444: false,
            stream: None,
            fullscreen: false,
            game: false,
            again: false,
            privacy: Privacy::default(),
            viewport: size(&v["viewport"]).map(|(w, h)| (w as u16, h as u16)),
            visible: true,
            bye: None,
            host_error: None,
            files: None,
            transfers: Transfers::default(),
            host_copied: None,
            next_clip: 1,
            paste_at: None,
            stats_at: 0,
            since: 0,
            req,
        };
        s.connect(Why::First);
        s
    }

    fn params(&self) -> Params {
        let mut req = self.req.clone();
        req.settings.regions &= self.can.regions;
        let mut p = req.params(self.game);
        p.hevc &= self.can.hevc;
        // Region updates bring 4:4:4 without a decoder for it, but not to every browser.
        let decodes_444 = p.hevc && self.can.hevc_444;
        p.chroma_444 &= !self.no_444 && (p.regions && self.can.regions_444 || decodes_444);
        p.regions &= !p.chroma_444 || self.can.regions_444;
        // A phone shows the picture larger than it comes.
        p.sharp_pointer = true;
        p.viewport = self.viewport;
        p.resume_privacy = self.privacy.reapply().is_some();
        p
    }

    fn connect(&mut self, why: Why) {
        // The host's name stands in for its address: the page doesn't know what it resolves to.
        let host = SocketAddr::from((self.req.addr.parse().unwrap_or(std::net::Ipv4Addr::LOCALHOST), self.req.port));
        self.drop_files();
        self.coming_back();
        self.page.event(json!({ "event": "connect" }));
        let out = self.page.clone();
        self.link = Some(Carried::new(self.params(), host, Arc::new(move |p| out.packet(p))));
        (self.bye, self.host_error) = (None, None);
        self.phase = Phase::Connecting { why, since: now_us() };
        self.pump();
    }

    /// Before a connection is closed to make the next: the host leaves the privacy screen as it is.
    fn coming_back(&mut self) {
        if let Some(l) = &self.link {
            l.coming_back();
        }
        self.pump();
    }

    fn session(&self) -> Option<&Running> {
        self.link.as_ref().and_then(|l| l.session())
    }

    fn up(&self) -> Option<&Running> {
        self.session().filter(|_| matches!(self.phase, Phase::Up))
    }

    fn toast(&self, text: &str) {
        self.page.event(json!({ "event": "toast", "text": text }));
    }

    /// What was sent meanwhile goes out.
    fn pump(&mut self) {
        if let Some(l) = &mut self.link {
            while let Some(m) = l.take_control() {
                self.page.control(&m);
            }
        }
    }

    // ---- from the connections ----

    /// Bytes of the control connection.
    pub fn control(&mut self, bytes: &[u8]) {
        let Some(l) = &mut self.link else { return };
        let was = l.session().is_some();
        let r = l.control(bytes);
        if !was && l.session().is_some() {
            self.connected();
        }
        match r {
            Ok(events) => self.events(events),
            Err(e) if matches!(self.phase, Phase::Up) => self.broke(format!("{e:#}")),
            Err(e) => self.refused(format!("{e:#}"), false),
        }
        self.pump();
    }

    pub fn control_lost(&mut self, how: Lost) {
        let Some(l) = &self.link else { return };
        let up = l.session().is_some();
        let why = match how {
            Lost::Closed => l.closed(),
            Lost::Refused(why) => why,
            Lost::Network if up => session::connection_broke(&std::io::ErrorKind::TimedOut.into()),
            Lost::Network => "连不上被控端的网页入口：那台电脑没开机、不在同一个局域网，或 uulan 没打开「允许网页控制」".into(),
        };
        if up {
            self.broke(why);
        } else {
            self.refused(why, true);
        }
        self.pump();
    }

    /// Packets from the host's UDP port.
    pub fn packet(&mut self, p: &[u8]) {
        if let Some(l) = &mut self.link {
            l.packet(p);
        }
    }

    /// To be called every few ms and after each batch of packets.
    pub fn tick(&mut self) {
        if let Some(l) = &mut self.link {
            let events = l.tick();
            self.events(events);
        }
        let now = now_us();
        match &self.phase {
            Phase::Connecting { since, .. } if now.saturating_sub(*since) > ANSWER_US => {
                self.refused("被控端没有回应".into(), true);
            }
            Phase::Waiting { since, until } if now >= *until => {
                let since = *since;
                self.connect(Why::Retry { since });
            }
            _ => {}
        }
        if self.paste_at.is_some_and(|at| now >= at) {
            self.paste_key();
        }
        if now.saturating_sub(self.stats_at) >= 1_000_000 {
            self.stats_at = now;
            self.stats();
            if let Some(f) = &mut self.files {
                f.tick();
                self.files_happened();
            }
        }
        self.resized();
        self.pump();
    }

    fn events(&mut self, events: Vec<Event>) {
        for e in events {
            self.event(e);
        }
    }

    fn event(&mut self, e: Event) {
        match e {
            // (A page is never a second screen.)
            Event::SecondScreen(_) => {}
            Event::CursorShape { id, hot_x, hot_y, w, h, bgra, display_w } => self.page.cursor(id, (hot_x, hot_y), (w, h), &bgra, display_w),
            Event::CursorSet(id) => self.page.event(json!({ "event": "cursor", "id": id })),
            Event::Clipboard(text) => {
                self.host_copied = None;
                self.page.event(json!({ "event": "clipboard", "text": text }));
            }
            Event::ClipboardFiles(c) => self.host_copied(c),
            Event::Privacy(state, why) => {
                let was = self.privacy.state;
                let (note, resend) = self.privacy.on_state(state, &why);
                if let (Some(mode), Some(s)) = (resend, self.session()) {
                    s.input.privacy(mode, None);
                }
                if let Some(n) = note {
                    self.toast(&n);
                }
                if state != was {
                    self.push_ui();
                }
            }
            Event::Bye(code) => self.bye = Some(code),
            Event::HostError { retry, text } => self.host_error = Some((retry, text)),
            Event::Chroma(on) => {
                self.video.lock().unwrap().set_chroma_444(on);
                if let Some(s) = self.stream.as_mut().filter(|s| s.chroma_444 != on) {
                    s.chroma_444 = on;
                    self.push_ui();
                }
                self.toast(if on { "画面色彩已切换为 4:4:4" } else { "对方编码不支持当前尺寸 4:4:4，已回退为 4:2:0" });
            }
            Event::Disconnected(why) => self.broke(why),
            Event::SecureDesktop(true) => self.toast(session::SECURE_DESKTOP_NOTICE),
            Event::InputBlocked(Some(app)) => self.toast(&session::input_blocked_notice(&app)),
            Event::Notice(text) => self.toast(&text),
            Event::SecureDesktop(false) | Event::InputBlocked(None) | Event::StreamTargets { .. } => {}
        }
    }

    // ---- up and down ----

    fn connected(&mut self) {
        let l = self.link.as_mut().unwrap();
        let run = l.session().unwrap();
        let (info, stats, input) = (run.info.clone(), run.stats.clone(), run.input.clone());
        let why = match std::mem::replace(&mut self.phase, Phase::Up) {
            Phase::Connecting { why, .. } => why,
            _ => Why::First,
        };
        if info.chroma_444 && !info.regions && !(info.hevc && self.can.hevc_444) {
            // Asked for with region updates, granted without them.
            self.no_444 = true;
            return self.connect(why);
        }

        let video = Video::new(info.hevc, info.chroma_444, self.can.full_range, (info.width, info.height));
        *self.video.lock().unwrap() = video;
        let (video, page) = (self.video.clone(), self.page.clone());
        l.set_frame_sink(Box::new(move |f| {
            let mut v = video.lock().unwrap();
            let size = stats.pending_size.load(Relaxed);
            if size != 0 && f.id.wrapping_sub(size as u32) as i32 >= 0 {
                v.resize(((size >> 48) as u32, (size >> 32) as u32 & 0xFFFF));
                let _ = stats.pending_size.compare_exchange(size, 0, Relaxed, Relaxed);
            }
            let captured = f.capture_us.map_or(f64::NAN, |us| us as f64 / 1000.0);
            if v.frame(&f, |shot| page.shot(shot, captured)).is_err() {
                input.request_keyframe_throttled();
            }
        }));
        let page = self.page.clone();
        l.set_audio_out(Box::new(move |p| page.sound(p)));
        l.start_video();
        if !self.visible {
            l.session().unwrap().input.set_visible(false);
        }
        if let Some(mode) = self.privacy.reapply() {
            // An older host turned it off with the old session.
            l.session().unwrap().input.privacy(mode, self.privacy.screen);
        }

        if self.since == 0 {
            self.since = now_us();
        }
        self.host_copied = None;
        self.req.display_id = info.display_id;
        self.req.host_os = Some(info.host_os);
        if let Some(d) = info.display() {
            self.req.native = Some((d.width as u32, d.height as u32));
        }
        let stream = session_ui::Stream::from_info(&info, self.decoder.clone());
        let codec = session_ui::codec_name(info.hevc, info.chroma_444, info.regions);
        self.page.event(json!({
            "event": "connected",
            "name": info.host_name, "id": info.host_id, "os": info.host_os,
            "width": info.width, "height": info.height,
            "audio": info.audio, "clipboard": info.clipboard,
            "cursor_in_video": info.cursor_in_video, "paste_files": info.file_clip, "paste_pictures": info.file_clip_bidir,
            "display": info.display_id,
            "displays": info.displays.iter().map(|d| json!({ "id": d.id, "name": d.name, "width": d.width, "height": d.height, "main": d.main })).collect::<Vec<_>>(),
        }));
        let switched = format!("已切换：{}×{} @ {} fps · {codec}", info.width, info.height, info.fps);
        self.stream = Some(stream);
        self.map_keys();
        if why != Why::Restore {
            self.good = self.req.clone();
            self.good_game = self.game;
        }
        self.keep_settings();
        if info.file_clip_bidir {
            self.open_files(); // the host fetches pictures copied here
        }
        self.push_ui();
        match why {
            Why::First => {}
            Why::Apply { .. } if std::mem::take(&mut self.again) => self.apply(false),
            Why::Apply { game: true } => self.game_toast(),
            Why::Apply { game: false } => self.toast(&switched),
            Why::Restore => self.toast("新设置无法生效，已恢复原设置"),
            Why::Retry { .. } => self.toast("已重新连接"),
        }
    }

    /// The host didn't let us in, or can't be reached (`retry`: that may pass).
    fn refused(&mut self, why: String, retry: bool) {
        let Phase::Connecting { why: which, .. } = &self.phase else { return };
        let which = which.clone();
        match which {
            Why::First => self.close(&why),
            Why::Apply { .. } => {
                self.req = self.good.clone();
                self.again = false;
                if self.game != self.good_game {
                    self.game = self.good_game;
                    self.page.event(json!({ "event": "game", "on": self.game }));
                }
                self.connect(Why::Restore);
            }
            Why::Restore if retry => self.wait(now_us(), why),
            Why::Retry { since } if retry && now_us().saturating_sub(since) < RETRY_US => self.wait(since, why),
            Why::Restore | Why::Retry { .. } => self.close(&why),
        }
    }

    /// The session is over without us having ended it.
    fn broke(&mut self, why: String) {
        if !matches!(self.phase, Phase::Up) {
            return;
        }
        match (self.bye.take(), self.host_error.take()) {
            (Some(code), _) => self.close(session::bye_message(code)),
            (None, Some((false, text))) => self.close(&text),
            (None, Some((true, text))) => self.wait(now_us(), text),
            (None, None) => self.wait(now_us(), why),
        }
    }

    /// Tries again in a moment.
    fn wait(&mut self, since: u64, why: String) {
        let now = now_us();
        // At once, then more and more seldom.
        let gone = now.saturating_sub(since);
        let pause = if gone < 100_000 { 0 } else { (gone / 4).clamp(500_000, 5_000_000) };
        self.coming_back();
        self.hang_up();
        self.page.event(json!({ "event": "reconnecting", "text": why }));
        self.phase = Phase::Waiting { since, until: now + pause };
    }

    fn close(&mut self, why: &str) {
        self.hang_up();
        self.phase = Phase::Closed;
        self.page.event(json!({ "event": "closed", "text": why }));
    }

    fn hang_up(&mut self) {
        self.drop_files();
        self.link = None;
        self.page.event(json!({ "event": "disconnect" }));
    }

    pub fn is_closed(&self) -> bool {
        matches!(self.phase, Phase::Closed)
    }

    // ---- settings and menus ----

    fn ui_state(&self) -> session_ui::State<'_> {
        session_ui::State {
            viewer: Viewer::Web { mac: self.can.mac, regions: self.can.regions, regions_444: self.can.regions_444 },
            settings: &self.req.settings,
            stream: self.stream.as_ref(),
            resolution_overridden: false,
            hevc_available: self.can.hevc,
            hevc_444_available: self.can.hevc_444,
            fullscreen: self.fullscreen,
            game: self.game,
            privacy: self.privacy,
            transfers: self.transfers.is_active(),
            as_screen: None,
        }
    }

    fn push_ui(&self) {
        let st = self.ui_state();
        let mut ui = session_ui::ui_json(&st);
        let mut items = serde_json::Map::new();
        by_name(&session_ui::menu(MenuKind::Full, &st), &mut items);
        ui["items"] = Value::Object(items);
        ui["game"] = json!(self.game);
        ui["privacy"] = json!(if self.privacy.cover() { "cover" } else if self.privacy.dark() { "dark" } else { "off" });
        if let Some(s) = &self.stream {
            // What each quality takes at the size the picture has here: far less than the host's
            // screen has on a phone.
            let size = (s.width as u32, s.height as u32);
            let mbps = |q: &Quality| Settings { quality: *q, ..self.req.settings.clone() }.bitrate_kbps(size) as f64 / 1000.0;
            ui["mbps"] = json!(Quality::ALL.iter().map(|q| mbps(q).round()).collect::<Vec<_>>());
        }
        self.page.event(json!({ "event": "ui", "ui": ui }));
    }

    /// The page keeps changed settings.
    fn keep_settings(&mut self) {
        let now = serde_json::to_string(&self.req.settings).unwrap_or_default();
        if now != self.saved {
            self.page.event(json!({ "event": "settings", "settings": self.req.settings }));
            self.saved = now;
        }
    }

    /// Reconnects with the settings as they are now.
    fn apply(&mut self, game: bool) {
        if matches!(self.phase, Phase::Connecting { .. }) {
            self.again = true;
            return;
        }
        if !matches!(self.phase, Phase::Up) {
            return;
        }
        if !game {
            self.toast("正在应用新设置…");
        }
        self.connect(Why::Apply { game });
    }

    fn game_toast(&self) {
        self.toast(match (self.game, self.can.mac) {
            (true, true) => "游戏模式：鼠标已锁定，按 Esc 或 ⌃⌥⇧G 退出",
            (true, false) => "游戏模式：鼠标已锁定，按 Esc 或 Ctrl+Alt+Shift+G 退出",
            _ => "已退出游戏模式",
        });
    }

    fn set_game(&mut self, on: bool) {
        if self.game == on {
            return;
        }
        self.game = on;
        self.page.event(json!({ "event": "game", "on": on }));
        self.push_ui();
        if self.req.settings.cursor_in_video {
            self.game_toast();
        } else {
            self.apply(true);
        }
    }

    /// 按键映射, for this host: a browser may have either system's keys.
    fn map_keys(&self) {
        if let Some(s) = self.session() {
            s.input.set_keys(self.ui_state().keys());
        }
    }

    fn command(&mut self, cmd: Cmd) {
        let before = params_key(&self.params());
        if let Some(reconnect) = session_ui::apply(cmd, &mut self.req.settings, self.game) {
            if matches!(cmd, Cmd::MapKey(..) | Cmd::ResetKeys) {
                self.map_keys();
            }
            if cmd == Cmd::Chroma444 {
                self.no_444 = false;
            }
            self.keep_settings();
            self.push_ui();
            if reconnect && params_key(&self.params()) != before {
                self.apply(false);
            }
            return;
        }
        match cmd {
            Cmd::Display(k) => {
                let Some(d) = self.stream.as_ref().and_then(|s| s.displays.get(k)).cloned() else { return };
                if self.req.display_id != d.id {
                    self.req.display_id = d.id;
                    self.req.native = Some((d.width as u32, d.height as u32));
                    self.push_ui();
                    self.apply(false);
                }
            }
            Cmd::NextDisplay => {
                let next = self.stream.as_ref().and_then(|s| session_ui::next_display(&s.displays, self.req.display_id));
                if let Some(k) = next {
                    self.command(Cmd::Display(k));
                }
            }
            Cmd::Fullscreen => self.page.event(json!({ "event": "fullscreen", "on": !self.fullscreen })),
            Cmd::Game => self.set_game(!self.game),
            Cmd::Privacy | Cmd::DisplayOff => {
                let mode = if cmd == Cmd::DisplayOff { proto::PRIVACY_MODE_DISPLAYS_OFF } else { proto::PRIVACY_MODE_COVER };
                let (send, note) = self.privacy.toggle(mode);
                self.ask_privacy(send, note);
            }
            Cmd::SuperScreen(k) => {
                if let Some((_, screen)) = session::SUPER_SCREENS.get(k) {
                    let (send, note) = self.privacy.super_screen(*screen);
                    self.ask_privacy(send, note);
                }
            }
            Cmd::PickPrivacyImage => self.page.event(json!({ "event": "pick", "what": "picture" })),
            Cmd::ClearPrivacyImage => self.privacy_image(None),
            Cmd::SendFiles => self.page.event(json!({ "event": "pick", "what": "files" })),
            Cmd::SendFolder => self.page.event(json!({ "event": "pick", "what": "folder" })),
            Cmd::PullFiles => self.pull(),
            Cmd::BrowseFiles => {
                if self.session().is_some_and(|s| s.info.file_browse) {
                    self.page.event(json!({ "event": "browse" }));
                } else {
                    self.toast("对方的 uulan 版本较旧，不能浏览它的文件；请先更新对方，或在对方电脑上复制文件后用「接收对方复制的文件」");
                }
            }
            Cmd::CancelFiles => self.cancel_files(&[Dir::Send, Dir::Recv]),
            Cmd::Disconnect => {
                self.phase = Phase::Closed;
                self.hang_up();
                self.page.event(json!({ "event": "closed" }));
            }
            Cmd::Refresh => {
                self.video.lock().unwrap().failed();
                if let Some(s) = self.up() {
                    s.input.request_keyframe();
                }
            }
            Cmd::Combo(k) => {
                let Some(s) = self.up() else { return };
                if let Some(c) = session_ui::combos(s.info.host_os).get(k) {
                    s.input.combo(c.scancodes);
                }
            }
            _ => {}
        }
    }

    fn ask_privacy(&self, mode: u8, note: &str) {
        if let Some(s) = self.up() {
            self.toast(note);
            s.input.privacy(mode, self.privacy.screen);
        }
    }

    /// The picture for the host's privacy screen; None: black.
    pub fn privacy_image(&mut self, bytes: Option<&[u8]>) {
        if let Err(e) = config::set_privacy_image_bytes(bytes) {
            return self.toast(&e);
        }
        if bytes.is_none() {
            self.page.event(json!({ "event": "no_privacy_image" }));
        }
        if let Some(s) = self.up() {
            s.input.sync_privacy_image();
        }
        self.toast(if bytes.is_some() { "隐私屏图片已更新（开启隐私屏时将在对方电脑显示）" } else { "隐私屏已恢复为黑屏" });
        self.push_ui();
        self.pump();
    }

    fn stats(&mut self) {
        let Some(s) = self.up() else { return };
        let n = s.stats.take();
        let Some(st) = &self.stream else { return };
        let fps = if n.target_fps > 0 { n.target_fps } else { st.fps };
        let shown = if fps == st.fps { format!("{} fps", n.rendered) } else { format!("{}/{fps} fps", n.rendered) };
        let (codec, mbps) = (session_ui::codec_name(st.hevc, st.chroma_444, st.regions), n.bytes as f64 * 8.0 / 1e6);
        let rows = StatsView {
            elapsed_s: now_us().saturating_sub(self.since) / 1_000_000,
            width: st.width,
            height: st.height,
            codec: codec.clone(),
            fps: n.rendered,
            target_fps: (fps != st.fps).then_some(fps),
            mbps,
            latency_ms: (n.latency_avg_ms > 0.0).then_some(n.latency_avg_ms),
            rtt_ms: n.rtt_ms,
            loss: n.loss,
        }
        .rows();
        self.page.event(json!({
            "event": "stats", "rows": rows,
            "text": format!("{}×{} {codec}  ·  {shown}  ·  延迟 {:.0} ms  ·  {mbps:.0} Mbit/s", st.width, st.height, n.latency_avg_ms),
            "short": format!("{shown} · {:.0} ms", n.latency_avg_ms),
            "rendered": n.rendered, "received": n.frames, "mbps": round(mbps),
            "latency": round(n.latency_avg_ms), "latency_max": round(n.latency_max_ms), "net": round(n.net_avg_ms),
            "decode": round(n.decode_avg_ms), "present": round(n.present_avg_ms), "rtt": round(n.rtt_ms),
            "dropped": n.dropped, "nacks": n.nacks, "keyframes": n.keyframe_requests,
        }));
    }

    /// The size of what the host sends may have changed with the last frames.
    fn resized(&mut self) {
        let (w, h) = self.video.lock().unwrap().size();
        let Some(s) = self.stream.as_mut().filter(|s| w > 0 && (s.width, s.height) != (w, h)) else { return };
        (s.width, s.height) = (w, h);
        self.push_ui();
    }

    // ---- from the page ----

    /// Everything the page asks for that isn't a key or the pointer: {"do": …}.
    pub fn ask(&mut self, v: &Value) {
        let text = |k: &str| v[k].as_str().unwrap_or_default();
        match text("do") {
            "cmd" => {
                if let Some(c) = v["id"].as_u64().and_then(|id| Cmd::from_id(id as u32)) {
                    self.command(c);
                }
            }
            // ⌃⌥⇧ and a letter.
            "hotkey" => {
                let c = text("key").chars().next().and_then(|c| session_ui::hotkey(c.to_ascii_uppercase()));
                match c {
                    Some(session_ui::Action::Cmd(c)) => self.command(c),
                    Some(_) => self.page.event(json!({ "event": "menu" })),
                    None => {}
                }
            }
            "fullscreen" => {
                let on = v["on"] == true;
                if self.fullscreen != on {
                    self.fullscreen = on;
                    self.push_ui();
                }
            }
            "game" => self.set_game(v["on"] == true),
            "viewport" => {
                let size = (v["w"].as_u64().unwrap_or(0) as u16, v["h"].as_u64().unwrap_or(0) as u16);
                if size.0 > 0 && size.1 > 0 && self.viewport != Some(size) {
                    self.viewport = Some(size);
                    if let Some(s) = self.up() {
                        s.input.viewport(size.0 as u32, size.1 as u32);
                    }
                }
            }
            "visible" => {
                self.visible = v["on"] == true;
                if let Some(s) = self.up() {
                    s.input.set_visible(self.visible);
                    if !self.visible {
                        s.input.release_all();
                    }
                } else if let (true, Phase::Waiting { until, .. }) = (self.visible, &mut self.phase) {
                    *until = 0;
                }
            }
            "retry" => {
                if let Phase::Waiting { until, .. } = &mut self.phase {
                    *until = 0;
                }
            }
            "clipboard" => {
                if let Some(s) = self.up().filter(|s| s.info.clipboard && self.req.settings.clipboard) {
                    s.input.clipboard(text("text"));
                }
            }
            "edge_pos" => {
                if let Some(side) = EdgeSide::from_id(text("side")) {
                    self.req.settings.edge_side = side;
                }
                self.req.settings.edge_pos = v["pos"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0) as f32;
                self.keep_settings();
            }
            // 自定义码率.
            "mbps" => {
                let v = v["mbps"].as_u64().unwrap_or(80).clamp(2, 400) as u32;
                (self.req.settings.custom_mbps, self.req.settings.quality) = (v, Quality::Custom);
                self.keep_settings();
                self.push_ui();
                self.apply(false);
            }
            // Keys on the screen are called what the host calls them.
            "hold" => {
                if let (Some(s), Some(sc)) = (self.up(), v["key"].as_u64()) {
                    s.input.host_key(sc as u16, v["on"] == true);
                }
            }
            "combo" => {
                let keys: Vec<u16> = v["keys"].as_array().into_iter().flatten().filter_map(|k| Some(k.as_u64()? as u16)).collect();
                if let Some(s) = self.up() {
                    s.input.combo(&keys);
                }
            }
            // From a soft keyboard, which has characters rather than keys.
            "text" => self.type_text(text("text")),
            // The page couldn't show 4:4:4 after all.
            "no_444" => {
                if !std::mem::replace(&mut self.no_444, true) {
                    self.apply(false);
                    self.toast("这个浏览器无法显示 4:4:4 画面，已改用普通画质（4:2:0）");
                }
            }
            // WebGPU gave up: without region updates it isn't needed.
            "no_regions" => {
                if std::mem::replace(&mut self.can.regions, false) {
                    self.apply(false);
                    self.toast("这个浏览器的显卡接口出了问题，已关闭局部更新");
                }
            }
            "dir" => {
                if let Some(f) = self.open_files() {
                    f.list_dir(text("path"), v["hidden"] == true);
                }
                self.files_happened();
            }
            "download" => {
                let paths: Vec<String> = v["paths"].as_array().into_iter().flatten().filter_map(|p| Some(p.as_str()?.to_string())).collect();
                if let Some(f) = self.open_files() {
                    f.download(&paths);
                }
                self.files_happened();
            }
            "pull" => self.pull(),
            "cancel" => self.cancel_files(if text("dir") == "recv" { &[Dir::Recv] } else { &[Dir::Send] }),
            "disconnect" => self.command(Cmd::Disconnect),
            other => uulan_core::crumb(&format!("viewer: the page asks for {other:?}")),
        }
        self.pump();
    }

    pub fn key(&mut self, sc: u16, down: bool) {
        if let Some(s) = self.up() {
            s.input.key(sc, down);
        }
        self.pump();
    }

    /// Whether `sc` pressed now would paste there.
    pub fn is_paste(&self, sc: u16) -> bool {
        self.up().is_some_and(|s| s.input.is_paste(sc, s.info.host_os))
    }

    pub fn release_all(&mut self) {
        if let Some(s) = self.up() {
            s.input.release_all();
        }
        self.pump();
    }

    pub fn mouse_move(&mut self, x: u16, y: u16) {
        if let Some(s) = self.up() {
            s.input.mouse_move(x, y);
        }
    }

    pub fn mouse_relative(&mut self, dx: i32, dy: i32) {
        if let Some(s) = self.up() {
            s.input.mouse_relative(dx, dy);
        }
    }

    /// `at`: None: where the pointer is there.
    pub fn mouse_button(&mut self, button: u8, down: bool, at: Option<(u16, u16)>) {
        if let Some(s) = self.up() {
            match at {
                Some((x, y)) => s.input.mouse_button(button, down, x, y),
                None => s.input.mouse_button_here(button, down),
            }
        }
        self.pump();
    }

    pub fn scroll(&mut self, dx: i16, dy: i16, flags: u8) {
        if let Some(s) = self.up() {
            s.input.scroll(dx, dy, ScrollKind::from_flags(flags));
        }
        self.pump();
    }

    /// A frame is on the canvas: how long the decoder had it, how long ago it was captured (NaN:
    /// not known), how many wait in the decoders.
    pub fn drawn(&mut self, decode_ms: f64, total_ms: f64, present_ms: f64, queued: u32) {
        let Some(s) = self.session() else { return };
        let us = |ms: f64| (ms.max(0.0) * 1000.0) as u64;
        s.stats.record_rendered();
        s.stats.record_decode(us(decode_ms));
        s.stats.record_present(us(present_ms));
        s.stats.record_decode_queue_len(queued);
        if !total_ms.is_nan() {
            s.stats.record_end_to_end(us(total_ms));
        }
    }

    /// A decoder or the canvas failed, or fell behind, and `dropped` frames won't be shown: a whole
    /// picture has to come.
    pub fn drawing_failed(&mut self, dropped: u32) {
        self.video.lock().unwrap().failed();
        if let Some(s) = self.session() {
            s.stats.record_drop_decode(dropped as u64);
            s.input.request_keyframe_throttled();
        }
        self.pump();
    }

    pub fn ask_for_sound(&self, missing: &[u32]) {
        if let Some(l) = &self.link {
            l.ask_for_sound(missing);
        }
    }

    pub fn rtt_us(&self) -> u64 {
        self.session().map_or(0, |s| s.rtt_us())
    }

    // ---- files ----

    fn drop_files(&mut self) {
        if let Some(mut f) = self.files.take() {
            f.lost();
            self.files = Some(f);
            self.files_happened();
            self.files = None;
        }
        self.paste_at = None;
    }

    /// The file connection, opened if there is none.
    fn open_files(&mut self) -> Option<&mut CarriedFiles> {
        let Some(token) = self.up().map(|s| s.info.token) else {
            self.toast("未连接，无法传输文件");
            return None;
        };
        if self.files.as_ref().is_none_or(|f| f.is_closed()) {
            self.page.event(json!({ "event": "files_connect" }));
            self.files = Some(CarriedFiles::new(token, Box::new(FilesOut(self.page.clone()))));
        }
        self.files.as_mut()
    }

    /// Bytes of the file connection.
    pub fn files_received(&mut self, bytes: &[u8]) {
        if let Some(f) = &mut self.files {
            f.received(bytes);
            self.files_happened();
        }
    }

    pub fn files_lost(&mut self) {
        if let Some(f) = &mut self.files {
            f.lost();
            self.files_happened();
        }
    }

    pub fn file_bytes(&mut self, id: u32, index: usize, at: u64, bytes: Result<&[u8], String>) {
        if let Some(f) = &mut self.files {
            f.read(id, index, at, bytes);
            self.files_happened();
        }
    }

    pub fn save_failed(&mut self, id: u32, why: String) {
        if let Some(f) = &mut self.files {
            f.save_failed(id, why);
            self.files_happened();
        }
    }

    /// Sends files of the page's: [{rel, size, dir}]; `paste`: the host pastes them. The batch's id.
    pub fn send_files(&mut self, items: &Value, paste: bool) -> u32 {
        let items: Vec<Item> = items
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| Item { rel: i["rel"].as_str().unwrap_or_default().into(), size: i["size"].as_u64().unwrap_or(0), dir: i["dir"] == true })
            .collect();
        let paste = paste && self.up().is_some_and(|s| s.info.file_clip);
        let Some(f) = self.open_files() else { return 0 };
        let id = f.send(items, if paste { Purpose::Paste } else { Purpose::Save });
        self.files_happened();
        id
    }

    /// A picture was pasted here: onto the host's clipboard, then the paste key.
    pub fn paste_picture(&mut self, png: Vec<u8>) {
        if !self.up().is_some_and(|s| s.info.file_clip_bidir) {
            return self.toast("对方的 uulan 版本较旧，不能粘贴图片");
        }
        if png.len() as u64 > files::MAX_CLIP_IMAGE {
            return self.toast("图片太大，没有粘贴");
        }
        let id = self.next_clip;
        self.next_clip += 1;
        let clip = ClipFiles { id, tops: vec![(files::CLIP_IMAGE_NAME.into(), false)], files: Some(1), total: Some(png.len() as u64), image: true };
        if let Some(f) = self.open_files() {
            f.offer_picture(id, png);
        }
        if let Some(s) = self.up() {
            s.input.clipboard_files(&clip);
        }
        self.paste_at = Some(now_us() + PICTURE_US);
        self.pump();
    }

    fn paste_key(&mut self) {
        self.paste_at = None;
        if let Some(s) = self.up() {
            s.input.combo(if s.info.host_os == proto::OS_MAC { &[0xE05B, 0x2F] } else { &[0x1D, 0x2F] });
        }
    }

    /// As the Android app does it: key by key where there are keys for it, else by way of the
    /// clipboard.
    fn type_text(&mut self, text: &str) {
        let Some(s) = self.up() else { return };
        if let Some(keys) = text.chars().map(keymap::for_char).collect::<Option<Vec<_>>>() {
            for (sc, shift) in keys {
                if shift {
                    s.input.key(keymap::SHIFT, true);
                }
                s.input.key(sc, true);
                s.input.key(sc, false);
                if shift {
                    s.input.key(keymap::SHIFT, false);
                }
            }
        } else if s.info.clipboard && self.req.settings.clipboard {
            s.input.clipboard(text);
            self.paste_key();
        } else {
            self.toast("先打开「剪贴板同步」，才能输入中文等键盘上没有的字");
        }
    }

    fn pull(&mut self) {
        if self.open_files().is_none() {
            return;
        }
        self.toast("正在接收对方复制的文件…");
        if let Some(s) = self.up() {
            s.input.file_pull();
        }
    }

    /// A browser can't put a file on the clipboard: they are offered in a message. Pictures can.
    fn host_copied(&mut self, c: ClipFiles) {
        if c.tops.is_empty() {
            self.host_copied = None;
            return self.page.event(json!({ "event": "host_files", "label": Value::Null }));
        }
        if c.image {
            if c.total.is_some_and(|t| t <= PICTURE_MAX) {
                if let Some(f) = self.open_files() {
                    f.fetch_clip(c.id);
                }
            }
            return;
        }
        let size = c.total.map(|t| format!("（{}）", files::size(t))).unwrap_or_default();
        self.page.event(json!({ "event": "host_files", "label": format!("对方复制了{}{size}", c.label()) }));
        self.host_copied = Some(c);
    }

    fn cancel_files(&mut self, dirs: &[Dir]) {
        let mut any = false;
        for d in dirs {
            any |= self.files.as_mut().is_some_and(|f| f.cancel(*d));
        }
        if !any {
            self.toast("没有正在进行的文件传输");
        }
        self.files_happened();
    }

    fn files_happened(&mut self) {
        let Some(f) = &mut self.files else { return };
        let (events, answers) = (f.take_events(), f.take_answers());
        let was = self.transfers.is_active();
        let mut changed = false;
        for e in events {
            if let Some(line) = e.log_line() {
                uulan_core::crumb(&line);
            }
            if e.is_clip_image() {
                if let (FileEvent::Done { dir: Dir::Send, .. }, Some(_)) = (&e, self.paste_at) {
                    self.paste_at = Some(now_us() + PICTURE_TAKEN_US);
                }
                if !matches!(e, FileEvent::Progress { .. }) {
                    changed |= self.transfers.apply(&e);
                }
                continue;
            }
            changed |= self.transfers.apply(&e);
            match &e {
                FileEvent::Done { dir: Dir::Recv, label, total, .. } => {
                    self.toast(&format!("已接收{label}（{}），由浏览器保存", files::size(*total)));
                }
                e if e.is_progress() => {}
                e => {
                    if let Some(m) = e.message() {
                        self.toast(&m);
                    }
                }
            }
        }
        for Answer::Dir(r) in answers {
            self.page.event(match r {
                Ok(l) => json!({
                    "event": "dir", "dir": l.dir, "parent": l.parent,
                    "entries": l.entries.iter().map(|e| json!({
                        "name": e.name, "path": e.path, "folder": e.kind.is_folder(), "kind": format!("{:?}", e.kind).to_lowercase(),
                        "size": files::size(e.size), "bytes": e.size, "modified": e.modified_ms,
                    })).collect::<Vec<_>>(),
                }),
                Err(why) => json!({ "event": "dir", "error": why }),
            });
        }
        if changed {
            self.page.event(json!({ "event": "transfers", "rows": self.transfers.to_json() }));
        }
        if self.transfers.is_active() != was {
            self.push_ui();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uulan_core::net::frame_msg;
    use uulan_core::proto::*;

    #[derive(Default)]
    struct Seen {
        control: Vec<u8>,
        packets: usize,
        events: Vec<Value>,
        shots: usize,
    }

    #[derive(Default)]
    struct Fake(Mutex<Seen>);

    impl Page for Fake {
        fn packet(&self, _: &[u8]) {
            self.0.lock().unwrap().packets += 1;
        }
        fn control(&self, b: &[u8]) {
            self.0.lock().unwrap().control.extend_from_slice(b);
        }
        fn files(&self, _: &[u8]) {}
        fn shot(&self, _: &Shot, _: f64) {
            self.0.lock().unwrap().shots += 1;
        }
        fn cursor(&self, _: u32, _: (u16, u16), _: (u16, u16), _: &[u8], _: u32) {}
        fn sound(&self, _: &[u8]) {}
        fn read(&self, _: u32, _: usize, _: u64, _: usize) {}
        fn saved(&self, _: u32, _: &[u8]) {}
        fn event(&self, v: Value) {
            self.0.lock().unwrap().events.push(v);
        }
    }

    impl Fake {
        fn events(&self) -> Vec<Value> {
            std::mem::take(&mut self.0.lock().unwrap().events)
        }

        /// Of the control messages sent since the last call: their types.
        fn sent(&self) -> Vec<u8> {
            let b = std::mem::take(&mut self.0.lock().unwrap().control);
            let (mut at, mut types) = (0, Vec::new());
            while at < b.len() {
                types.push(b[at + 4]);
                at += 4 + u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            }
            types
        }
    }

    fn names(events: &[Value]) -> Vec<&str> {
        events.iter().map(|e| e["event"].as_str().unwrap()).collect()
    }

    fn toasts(events: &[Value]) -> Vec<&str> {
        events.iter().filter(|e| e["event"] == "toast").map(|e| e["text"].as_str().unwrap()).collect()
    }

    fn ack(fps: u16) -> Vec<u8> {
        ack_from(OS_MAC, fps)
    }

    fn ack_from(os: u8, fps: u16) -> Vec<u8> {
        let mut w = Writer::default();
        w.u8(0).u32(7).u16(47801).u16(1920).u16(1080).u16(fps).u32(50_000).u8(1);
        w.u8(F_TELEMETRY | F_AUDIO | F_CLIPBOARD).u32(1);
        write_displays(&mut w, &[DisplayInfo { id: 1, width: 1920, height: 1080, main: true, name: "D".into() }]);
        w.str8("host").u8(os).u32(CAP_STREAM_RESIZE);
        w.u32(0).str8("id");
        frame_msg(T_HELLO_ACK, &w.0)
    }

    fn start() -> (Arc<Fake>, Web) {
        let page = Arc::new(Fake::default());
        let can = Can { mac: true, regions: true, regions_444: true, hevc: true, ..Default::default() };
        let v = json!({ "host": "10.0.0.5", "port": 47800, "password": "1234", "screen": [2560, 1440, 200], "viewport": [800, 600], "settings": {} });
        let w = Web::new(page.clone(), can, &v);
        (page, w)
    }

    fn up() -> (Arc<Fake>, Web) {
        let (page, mut w) = start();
        assert_eq!(names(&page.events()), ["connect"]);
        assert_eq!(page.sent(), [T_HELLO]);
        w.control(&ack(120));
        let events = page.events();
        assert_eq!(names(&events), ["connected", "ui"]);
        assert_eq!(events[0]["name"], "host");
        page.sent();
        (page, w)
    }

    #[test]
    fn a_session() {
        let (page, mut w) = up();
        w.tick();
        assert!(page.0.lock().unwrap().packets > 0);
        page.events();
        w.key(0x1E, true);
        w.mouse_button(0, true, Some((5, 5)));
        w.ask(&json!({ "do": "viewport", "w": 800, "h": 600 }));
        assert_eq!(page.sent(), [T_KEY, T_MOUSE_BUTTON]);
        w.ask(&json!({ "do": "viewport", "w": 1000, "h": 600 }));
        w.ask(&json!({ "do": "clipboard", "text": "你好" }));
        assert_eq!(page.sent(), [T_VIEWPORT, T_CLIPBOARD]);

        w.control(&frame_msg(T_CLIPBOARD, "\0abc".as_bytes()));
        assert_eq!(page.events(), [json!({ "event": "clipboard", "text": "abc" })]);

        w.ask(&json!({ "do": "cmd", "id": Cmd::Disconnect.id() }));
        assert_eq!(names(&page.events()), ["disconnect", "closed"]);
        assert!(w.is_closed());
    }

    /// The phone's panel finds what it shows under these names.
    #[test]
    fn the_panel_has_what_the_menu_has() {
        let (page, mut w) = start();
        w.control(&ack(120));
        let e = page.events();
        let ui = &e.iter().find(|e| e["event"] == "ui").unwrap()["ui"];
        let items = &ui["items"];
        for one in [
            "Audio", "Clipboard", "CursorInVideo", "Chroma444", "Regions", "Game", "Refresh", "Stats", "Toolbar",
            "SendFiles", "SendFolder", "BrowseFiles", "CancelFiles", "Fullscreen", "Disconnect",
        ] {
            assert!(items[one]["id"].is_u64(), "{one}: {items}");
        }
        for many in ["Fps", "Quality", "Codec", "Resolution", "Combo"] {
            assert!(items[many].as_array().is_some_and(|a| a.len() > 2 && a[0]["id"].is_u64()), "{many}: {items}");
        }
        // One display, a Mac's keys, and a host without a privacy screen.
        assert!(["Display", "MapKey", "Privacy"].iter().all(|k| items[*k].is_null()), "{items}");
        assert_eq!((&ui["privacy"], ui["mbps"].as_array().unwrap().len()), (&json!("off"), 5));

        w.ask(&json!({ "do": "mbps", "mbps": 24 }));
        assert_eq!((w.req.settings.quality, w.req.settings.custom_mbps), (Quality::Custom, 24));
        assert!(matches!(w.phase, Phase::Connecting { .. }));
    }

    #[test]
    fn keys_on_the_screen_are_the_hosts() {
        let page = Arc::new(Fake::default());
        let can = Can { mac: false, hevc: true, ..Default::default() };
        let mut w = Web::new(page.clone(), can, &json!({ "host": "10.0.0.5", "port": 47800, "password": "1234", "settings": {} }));
        w.control(&ack(120));
        // The scancodes sent, down.
        let keys = |w: &mut Web| {
            w.pump();
            let b = std::mem::take(&mut page.0.lock().unwrap().control);
            let (mut at, mut keys) = (0, Vec::new());
            while at < b.len() {
                let len = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
                if b[at + 4] == T_KEY && b[at + 7] == 1 {
                    keys.push(u16::from_le_bytes(b[at + 5..at + 7].try_into().unwrap()));
                }
                at += 4 + len;
            }
            keys
        };
        keys(&mut w);
        w.key(keymap::CTRL, true);
        w.key(keymap::CTRL, false);
        assert_eq!(keys(&mut w), [keymap::WIN], "a PC's Ctrl is the Mac's ⌘");
        w.ask(&json!({ "do": "hold", "key": keymap::CTRL, "on": true }));
        w.ask(&json!({ "do": "hold", "key": keymap::CTRL, "on": false }));
        assert_eq!(keys(&mut w), [keymap::CTRL]);
        w.ask(&json!({ "do": "cmd", "id": Cmd::MapKey(keymap::ModKey::Ctrl, keymap::ModKey::Ctrl).id() }));
        w.key(keymap::CTRL, true);
        assert_eq!(keys(&mut w), [keymap::CTRL]);
    }

    /// ⌘ is Ctrl on the other system only, whichever of the two this browser runs on.
    #[test]
    fn keys_are_mapped_between_the_systems() {
        use keymap::{ModKey, CTRL, WIN};
        for (mac, os, ctrl, win) in [(true, OS_MAC, CTRL, WIN), (true, OS_WINDOWS, WIN, CTRL), (false, OS_MAC, WIN, CTRL), (false, OS_WINDOWS, CTRL, WIN)] {
            let (page, mut w) = start();
            w.can.mac = mac;
            w.control(&ack_from(os, 120));
            let sends = |w: &mut Web, sc| {
                page.sent();
                w.key(sc, true);
                let sent = std::mem::take(&mut page.0.lock().unwrap().control);
                u16::from_le_bytes([sent[5], sent[6]])
            };
            assert_eq!((sends(&mut w, CTRL), sends(&mut w, WIN)), (ctrl, win), "mac browser: {mac}, host {os}");
            w.ask(&json!({ "do": "cmd", "id": Cmd::MapKey(ModKey::Ctrl, ModKey::Ctrl).id() }));
            assert_eq!((sends(&mut w, CTRL), sends(&mut w, WIN)), (CTRL, WIN));
        }
    }

    #[test]
    fn a_wrong_password_ends_it() {
        let (page, mut w) = start();
        page.events();
        w.control(&frame_msg(T_HELLO_ACK, &[1]));
        let e = page.events();
        assert_eq!(names(&e), ["disconnect", "closed"]);
        assert!(e[1]["text"].as_str().unwrap().starts_with("密码不对"));
    }

    #[test]
    fn new_settings_reconnect() {
        let (page, mut w) = up();
        w.ask(&json!({ "do": "cmd", "id": Cmd::Fps(60).id() }));
        let e = page.events();
        assert_eq!(names(&e), ["settings", "ui", "toast", "connect"]);
        assert_eq!(e[0]["settings"]["fps"], 60);
        assert_eq!(page.sent(), [T_BYE, T_HELLO]);
        w.control(&ack(60));
        assert!(toasts(&page.events())[0].starts_with("已切换：1920×1080 @ 60 fps"));

        // The host can't do the next ones: back to these.
        w.ask(&json!({ "do": "cmd", "id": Cmd::Fps(144).id() }));
        page.events();
        w.control(&frame_msg(T_HELLO_ACK, "\u{3}没有编码器".as_bytes()));
        assert_eq!(names(&page.events()), ["connect"]);
        assert_eq!(w.req.settings.fps, 60);
        w.control(&ack(60));
        let e = page.events();
        assert_eq!(names(&e), ["connected", "settings", "ui", "toast"]);
        assert_eq!(toasts(&e), ["新设置无法生效，已恢复原设置"]);
    }

    #[test]
    fn the_privacy_screen_stays_over_a_reconnect() {
        let (page, mut w) = up();
        assert!(!w.params().resume_privacy);
        w.control(&frame_msg(T_PRIVACY, &[PRIVACY_ON]));
        assert!(w.params().resume_privacy);
        page.sent();
        w.ask(&json!({ "do": "cmd", "id": Cmd::Fps(60).id() }));
        assert_eq!(page.sent(), [T_BYE, T_HELLO]);
        // Back to the old settings: there is no session to say goodbye in, and it still stays.
        w.control_lost(Lost::Network);
        assert_eq!(page.sent(), [T_HELLO]);
        assert!(w.params().resume_privacy);
    }

    #[test]
    fn a_broken_connection_is_tried_again() {
        let (page, mut w) = up();
        w.control_lost(Lost::Network);
        assert_eq!(names(&page.events()), ["disconnect", "reconnecting"]);
        w.tick();
        assert_eq!(names(&page.events()), ["connect"]);
        w.control_lost(Lost::Network);
        assert_eq!(names(&page.events()), ["disconnect", "reconnecting"]);
        w.control(&ack(120)); // too late
        assert!(page.events().is_empty());
        // Looked at again: at once.
        w.ask(&json!({ "do": "visible", "on": true }));
        w.tick();
        assert_eq!(names(&page.events()), ["connect"]);
        w.control(&ack(120));
        assert_eq!(toasts(&page.events()), ["已重新连接"]);

        // The host said goodbye: no more.
        w.control(&frame_msg(T_BYE, &[BYE_REPLACED]));
        w.control_lost(Lost::Closed);
        let e = page.events();
        assert_eq!(names(&e), ["disconnect", "closed"]);
        assert_eq!(e[1]["text"], session::bye_message(BYE_REPLACED));
    }

    #[test]
    fn game_mode_and_pictures() {
        let (page, mut w) = up();
        w.ask(&json!({ "do": "game", "on": true }));
        assert_eq!(names(&page.events()), ["game", "ui", "connect"]);
        w.control(&ack(120));
        assert!(toasts(&page.events())[0].contains("Esc"));
        // Full chroma with region updates only where the decoder's pixels are exact.
        w.req.settings.chroma_444 = true;
        assert!(w.params().regions && w.params().chroma_444);
        w.can.regions_444 = false;
        assert!(w.params().regions && !w.params().chroma_444);
        w.can.hevc_444 = true;
        assert!(!w.params().regions && w.params().chroma_444);
        (w.can.hevc_444, w.can.regions) = (false, false);
        assert!(!w.params().regions && !w.params().chroma_444);
        w.can.hevc = false;
        assert!(!w.params().hevc);
    }
}
