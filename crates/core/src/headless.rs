//! Receive-only viewer: verifies the transport and measures host→client latency.
//! Used with --headless, and as the session behind the launcher on non-Windows systems.

use crate::net::{now_us, Client, Event};
use crate::session::{Privacy, SessionCtl};
#[cfg(not(windows))]
use crate::session::{SessionEnd, SessionRequest};
use anyhow::Result;
use std::io::Write;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

pub struct HeadlessOptions {
    pub dump: Option<String>,
    pub seconds: Option<u64>,
    /// Tell the host at the end that the second screen is over (else it waits for a reconnect).
    pub second_screen: bool,
}

/// Returns Some(reason) if the host went away. `privacy`: what is on at the host.
fn receive(client: &Client, o: &HeadlessOptions, ctl: Option<&SessionCtl>, privacy: &mut Privacy) -> Result<Option<String>> {
    let mut dump = match &o.dump {
        Some(p) => Some(std::io::BufWriter::new(std::fs::File::create(p)?)),
        None => None,
    };
    let start = Instant::now();
    let mut last_print = Instant::now();
    let started = Instant::now();
    let mut viewport_sent = false;
    let mut privacy_sent = (false, false);
    let mut privacy_swapped = false;
    // Test hook: UULAN_TEST_SUPER_SCREEN=WxH[@PCT][;WxH[@PCT]…]: 超级屏 at that size (0x0: --screen's) 2 s in,
    // the next one every 10 s, then off.
    let mut super_screens: Vec<Option<crate::session::Screen>> = std::env::var("UULAN_TEST_SUPER_SCREEN")
        .map(|v| {
            let size = |t: &str| {
                let (size, pct) = t.split_once('@').unwrap_or((t, "100"));
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, pct.parse().ok()?))
            };
            v.split(';').map(size).chain([None]).rev().collect()
        })
        .unwrap_or_default();
    let mut super_at = Duration::from_secs(2);
    let mut files: Option<Option<crate::files::FileLink>> = None;
    let mut total_frames = 0u64;
    let mut keyframes = 0u64;
    let mut audio_last = 0u64;
    let mut regions = RegionLog::new(client.info.regions, client.info.hevc, o.dump.as_deref(), (client.info.width, client.info.height))?;
    // Test hook: UULAN_TEST_KEYFRAME_AT=SECONDS[,SECONDS…] asks for a keyframe then (pictures to
    // check a region stream's canvas against).
    let mut keyframe_at: Vec<u64> = std::env::var("UULAN_TEST_KEYFRAME_AT")
        .map(|v| v.split(',').rev().filter_map(|s| s.trim().parse().ok()).collect())
        .unwrap_or_default();
    // Takes the sound like a player: 10 ms every 10 ms, as long as the session lasts.
    let audio = std::sync::Arc::downgrade(&client.audio);
    std::thread::spawn(move || {
        let mut sink = [0i16; 960];
        let mut due = Instant::now();
        while let Some(audio) = audio.upgrade() {
            audio.pop(&mut sink, 30);
            drop(audio);
            due += Duration::from_millis(10);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
    });
    let mut ended = None;
    loop {
        if o.seconds.is_some_and(|s| start.elapsed() >= Duration::from_secs(s)) {
            break;
        }
        if ctl.is_some_and(|c| c.stop.load(Relaxed)) {
            break;
        }
        while let Ok(ev) = client.events.try_recv() {
            match ev {
                // A T_BYE / T_HOST_ERROR before the close says more than the close itself.
                Event::Disconnected(why) => {
                    ended.get_or_insert(why);
                }
                Event::HostError { text, .. } => ended = Some(text),
                Event::CursorShape { id, w, h, hot_x, hot_y, .. } => {
                    if ctl.is_none() {
                        eprintln!("cursor shape {id:08x} {w}x{h} hot=({hot_x},{hot_y})")
                    }
                }
                Event::CursorSet(_) => {}
                Event::Bye(code) => {
                    ended = Some(crate::session::bye_message(code).to_string());
                }
                Event::Clipboard(text) => {
                    let preview: String = text.chars().take(40).collect();
                    eprintln!("clipboard from host: {} chars: {preview:?}", text.chars().count());
                }
                Event::ClipboardFiles(c) => {
                    eprintln!("files copied on host: clip {} {} ({:?} files, {:?} bytes)", c.id, c.label(), c.files, c.total);
                    // Test hook: UULAN_TEST_FETCH=1 fetches them (as 粘贴 does).
                    if let Some(Some(link)) = files.as_ref().filter(|_| c.id != 0 && std::env::var("UULAN_TEST_FETCH").is_ok_and(|v| v == "1")) {
                        match link.fetch_clip(c.id).recv_timeout(Duration::from_secs(10)) {
                            Ok(r) => eprintln!("fetched clip {}: {r:?}", c.id),
                            Err(_) => eprintln!("fetched clip {}: no answer", c.id),
                        }
                    }
                }
                Event::StreamTargets { reason, fps, kbps, revision } => {
                    if ctl.is_none() {
                        eprintln!("stream targets rev={revision} reason={reason} fps={fps} kbps={kbps}");
                    }
                }
                Event::Privacy(s, why) => {
                    privacy.state = s;
                    eprintln!("privacy screen on host: {s} (0 off, 1 on, 2 unsupported, 3 displays off, 4 off at the host) {why}")
                }
                Event::SecureDesktop(on) => eprintln!("host secure desktop (lock screen / UAC) uncapturable: {on}"),
                Event::InputBlocked(app) => eprintln!("host drops input to an elevated window: {app:?}"),
                Event::Notice(text) => eprintln!("notice: {text}"),
                Event::SecondScreen(side) => {
                    eprintln!("second screen: {}", side.map_or("the host's only display", |s| s.label()));
                }
                Event::Chroma(is_444) => {
                    eprintln!("host chroma subsampling: {}", if is_444 { "4:4:4" } else { "4:2:0" })
                }
            }
        }
        if ended.is_some() {
            break;
        }
        // Test hook: UULAN_TEST_PRIVACY=1 turns the host's privacy screen on 1 s in (=2: on at
        // 1 s, off again at 4 s); =cover[:N] / =dark[:N]: that mode (dark = 熄屏) at 1 s, off
        // again at N s. Optional UULAN_TEST_PRIVACY_IMAGE=path (or path1;path2 to hot-swap 1 s
        // after turning on) pushes that picture from the viewer to the host.
        if let Ok(v) = std::env::var("UULAN_TEST_PRIVACY") {
            let (mode, off) = match v.split_once(':').unwrap_or((&v, "")) {
                ("1", _) => (crate::proto::PRIVACY_MODE_COVER, None),
                ("2", _) => (crate::proto::PRIVACY_MODE_COVER, Some(4)),
                (m, n) => (
                    if m == "dark" { crate::proto::PRIVACY_MODE_DISPLAYS_OFF } else { crate::proto::PRIVACY_MODE_COVER },
                    n.parse::<u64>().ok(),
                ),
            };
            let t = started.elapsed();
            if !privacy_sent.0 && t >= Duration::from_secs(1) {
                privacy_sent.0 = true;
                eprintln!("privacy on (mode {mode})");
                client.input.privacy(mode, None);
                if let Ok(spec) = std::env::var("UULAN_TEST_PRIVACY_IMAGE") {
                    let first = spec.split(';').next().unwrap_or("");
                    if let Ok(b) = std::fs::read(first) {
                        eprintln!("sending privacy image ({} bytes)", b.len());
                        client.input.send_privacy_image(Some(&b));
                    }
                }
            }
            if !privacy_swapped && t >= Duration::from_secs(2) {
                privacy_swapped = true;
                if let Some(next) = std::env::var("UULAN_TEST_PRIVACY_IMAGE").ok().and_then(|v| v.split(';').nth(1).map(String::from)) {
                    // An empty second entry clears it (black again).
                    let b = if next.is_empty() { None } else { std::fs::read(&next).ok() };
                    eprintln!("swapping privacy image ({} bytes)", b.as_ref().map_or(0, |b| b.len()));
                    client.input.send_privacy_image(b.as_deref());
                }
            }
            if off.is_some_and(|n| !privacy_sent.1 && t >= Duration::from_secs(n)) {
                privacy_sent.1 = true;
                eprintln!("privacy off");
                client.input.privacy(crate::proto::PRIVACY_MODE_OFF, None);
            }
        }
        if !super_screens.is_empty() && started.elapsed() >= super_at {
            super_at += Duration::from_secs(10);
            let screen = super_screens.pop().unwrap();
            eprintln!("[{:.1} s] super screen: {screen:?}", started.elapsed().as_secs_f64());
            let mode = if screen.is_some() { crate::proto::PRIVACY_MODE_DISPLAYS_OFF } else { crate::proto::PRIVACY_MODE_OFF };
            privacy.screen = screen;
            client.input.privacy(mode, screen);
        }
        // Test hooks: UULAN_TEST_SEND=path[;path...] sends those files / folders 1 s in
        // (UULAN_TEST_PASTE=path[;path...]: pastes them on the host instead);
        // UULAN_TEST_PULL=1 asks for the host's copied files; UULAN_TEST_COPY=path: that file was
        // copied here (a .png: as a picture). Received files go to UULAN_TEST_DEST (default:
        // Downloads).
        if files.is_none() && started.elapsed() >= Duration::from_secs(1) {
            let send = std::env::var("UULAN_TEST_SEND").ok().filter(|v| !v.is_empty());
            let paste = std::env::var("UULAN_TEST_PASTE").ok().filter(|v| !v.is_empty());
            let pull = std::env::var("UULAN_TEST_PULL").is_ok_and(|v| v == "1");
            let copy = std::env::var_os("UULAN_TEST_COPY").filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
            let fetch = std::env::var("UULAN_TEST_FETCH").is_ok_and(|v| v == "1");
            if send.is_some() || paste.is_some() || pull || copy.is_some() || fetch {
                let dest = std::env::var_os("UULAN_TEST_DEST").map(std::path::PathBuf::from);
                let dest = dest.unwrap_or_else(crate::files::default_downloads);
                let ev: crate::files::EventFn = std::sync::Arc::new(|e| match e.message() {
                    Some(m) => eprintln!("files: {m}"),
                    None => eprintln!("files: {e:?}"),
                });
                match crate::files::FileLink::connect(client.info.addr, client.info.token, std::sync::Arc::new(move |p| match p {
                    crate::files::Purpose::Save => dest.clone(),
                    p => crate::files::default_dest(p),
                }), ev) {
                    Ok(link) => {
                        if let Some(v) = send {
                            link.send(v.split(';').map(std::path::PathBuf::from).collect());
                        }
                        if let Some(v) = paste {
                            let r = link.paste(v.split(';').map(std::path::PathBuf::from).collect(), 1);
                            eprintln!("files: paste {r:?}");
                        }
                        if pull {
                            client.input.file_pull();
                        }
                        if let Some(p) = copy {
                            let shelf = std::sync::Arc::new(crate::files::Shelf::default());
                            link.set_shelf(shelf.clone());
                            let clip = if p.extension().is_some_and(|e| e == "png") {
                                std::fs::read(&p).ok().and_then(|b| shelf.offer_image(&b))
                            } else {
                                Some(shelf.offer(vec![p]))
                            };
                            if let Some(c) = clip {
                                eprintln!("copied here: clip {} {}", c.id, c.label());
                                client.input.clipboard_files(&c);
                            }
                        }
                        files = Some(Some(link));
                    }
                    Err(e) => {
                        eprintln!("files: {e:#}");
                        files = Some(None);
                    }
                }
            }
        }
        // Test hook: UULAN_TEST_VIEWPORT=WxH reports that viewport 3 s in (exercises stream re-sizing).
        if !viewport_sent && started.elapsed() >= Duration::from_secs(3) {
            viewport_sent = true;
            if let Some((w, h)) = std::env::var("UULAN_TEST_VIEWPORT").ok().and_then(|v| {
                let (a, b) = v.split_once('x')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            }) {
                eprintln!("sending viewport {w}x{h}");
                client.input.viewport(w, h);
            }
        }
        if keyframe_at.last().is_some_and(|&s| started.elapsed() >= Duration::from_secs(s)) {
            keyframe_at.pop();
            eprintln!("asking for a keyframe");
            client.input.request_keyframe_throttled();
        }
        match client.frames.recv_timeout(Duration::from_millis(50)) {
            Ok(f) => {
                let ps = client.stats.pending_size.load(Relaxed);
                if ps != 0 && f.key && (f.id.wrapping_sub(ps as u32) as i32) >= 0 {
                    eprintln!("stream now {}x{} from keyframe {}", ps >> 48, (ps >> 32) & 0xFFFF, f.id);
                    client.stats.pending_size.store(0, Relaxed);
                    regions.size = ((ps >> 48) as u32, (ps >> 32) as u32 & 0xFFFF);
                }
                if total_frames == 0 && ctl.is_none() {
                    eprintln!("first picture after {} ms", started.elapsed().as_millis());
                }
                total_frames += 1;
                keyframes += f.key as u64;
                if let Some(c) = f.capture_us {
                    client.stats.record_end_to_end(now_us().saturating_sub(c));
                }
                client.stats.record_rendered();
                let full = regions.frame(&f)?;
                if let (Some(d), Some(au)) = (dump.as_mut(), full) {
                    d.write_all(au)?;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // Video stopped: the control channel tells us why (bye / closed).
                while ended.is_none() {
                    match client.events.recv_timeout(Duration::from_millis(500)) {
                        Ok(Event::Bye(code)) => ended = Some(crate::session::bye_message(code).to_string()),
                        Ok(Event::HostError { text, .. }) => ended = Some(text),
                        Ok(Event::Disconnected(why)) => ended = Some(why),
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                break;
            }
        }
        if last_print.elapsed() >= Duration::from_secs(1) {
            let dt = last_print.elapsed().as_secs_f64();
            last_print = Instant::now();
            let s = client.stats.take();
            let ap = client.audio.packets.load(Relaxed);
            let line = format!(
                "{:5.1} fps  {:6.1} Mbit/s  采集→收齐 {:5.2} ms (max {:5.2})  rtt {:4.2} ms  重传 {} 丢帧 {} 关键帧请求 {}  音频包 {}/s 丢 {} 断 {} 存 {} ms",
                s.frames as f64 / dt,
                s.bytes as f64 * 8.0 / dt / 1e6,
                s.net_avg_ms,
                s.latency_max_ms,
                s.rtt_ms,
                s.nacks,
                s.dropped,
                s.keyframe_requests,
                ap - audio_last,
                client.audio.lost.load(Relaxed),
                client.audio.dropouts.load(Relaxed),
                client.audio.queued_ms(),
            );
            audio_last = ap;
            match ctl {
                Some(c) => {
                    *c.status.lock().unwrap() = line;
                    c.notify();
                }
                None => eprintln!("{line}"),
            }
        }
    }
    if let Some(d) = dump.as_mut() {
        d.flush()?;
    }
    if ctl.is_none() {
        eprintln!("received {total_frames} frames ({keyframes} keyframes)");
        if regions.on {
            eprintln!("regions: {}", regions.summary());
        }
    }
    Ok(ended)
}

/// `connect` makes another connection (true: the host's privacy screen is on).
pub fn run(mut client: Client, o: &HeadlessOptions, connect: impl Fn(bool) -> Result<Client>) -> Result<()> {
    // Test hook: UULAN_TEST_RECONNECT=SECONDS[,SECONDS…]: after that long each, closes the connection to
    // make the next one, as new settings do. The other hooks start over then, and --seconds.
    let again = std::env::var("UULAN_TEST_RECONNECT").unwrap_or_default();
    let mut privacy = Privacy::default();
    for seconds in again.split(',').filter_map(|s| s.trim().parse().ok()) {
        let o = HeadlessOptions { dump: None, seconds: Some(seconds), second_screen: false };
        if let Some(why) = receive(&client, &o, None, &mut privacy)? {
            eprintln!("{why}");
            return Ok(());
        }
        let t = Instant::now();
        client.closer.coming_back();
        client = connect(privacy.reapply().is_some())?;
        client.signal_video_ready();
        eprintln!("connected again in {} ms", t.elapsed().as_millis());
        if let Some(mode) = privacy.reapply() {
            client.input.privacy(mode, privacy.screen);
        }
    }
    let ended = receive(&client, o, None, &mut privacy);
    if o.second_screen {
        client.input.end_second_screen();
    }
    if let Some(why) = ended? {
        eprintln!("{why}");
    }
    Ok(())
}

/// Launcher session on systems without the Windows viewer: receive and report stats.
#[cfg(not(windows))]
pub fn run_session(mut req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    req.resolve_native();
    let mut end = SessionEnd {
        settings: req.settings.clone(),
        display_id: req.display_id,
        host_name: None,
        host_id: None,
        displays: Vec::new(),
        host_os: None,
        error: None,
    };
    let client = match crate::net::connect(&req.addr, req.port, &req.params(false)) {
        Ok(c) => c,
        Err(e) => {
            end.error = Some(format!("{e:#}"));
            return end;
        }
    };
    client.signal_video_ready();
    end.host_name = Some(client.info.host_name.clone());
    end.host_id = Some(client.info.host_id.clone());
    end.displays = client.info.displays.clone();
    end.host_os = Some(client.info.host_os);
    end.display_id = client.info.display_id;
    let i = &client.info;
    *ctl.status.lock().unwrap() = format!(
        "已连接 {}：{}×{} @{} {} {:.0} Mbit/s（此平台只接收不显示）",
        i.host_name,
        i.width,
        i.height,
        i.fps,
        if i.hevc { "HEVC" } else { "H.264" },
        i.bitrate_kbps as f64 / 1000.0
    );
    ctl.connected.store(true, Relaxed);
    *ctl.host_os.lock().unwrap() = Some(client.info.host_os);
    ctl.notify();
    let o = HeadlessOptions { dump: None, seconds: None, second_screen: req.second_screen.is_some() };
    match receive(&client, &o, Some(&ctl), &mut Privacy::default()) {
        Ok(Some(why)) => end.error = Some(format!("连接已断开：{why}")),
        Ok(None) => {}
        Err(e) => end.error = Some(format!("{e:#}")),
    }
    end
}

/// Region packets received: packets and bytes per route; with --dump, the full-size stream
/// goes to the dump, each atlas size's to `DUMP.atlas-WxH.hevc` (or `.h264`), and `DUMP.idx` lists every frame
/// (`id plain|region route key full# atlas WxH atlas# header-hex`) so the canvas can be rebuilt.
struct RegionLog {
    on: bool,
    size: (u32, u32),
    packets: [(u64, u64); 6],
    dump: Option<String>,
    hevc: bool,
    idx: Option<std::io::BufWriter<std::fs::File>>,
    atlases: std::collections::HashMap<(u16, u16), (std::io::BufWriter<std::fs::File>, u64)>,
    full: u64,
}

impl RegionLog {
    fn new(on: bool, hevc: bool, dump: Option<&str>, size: (u32, u32)) -> Result<Self> {
        let idx = match dump {
            Some(d) if on => Some(std::io::BufWriter::new(std::fs::File::create(format!("{d}.idx"))?)),
            _ => None,
        };
        Ok(RegionLog {
            on,
            size,
            packets: [(0, 0); 6],
            dump: dump.map(str::to_string),
            hevc,
            idx,
            atlases: Default::default(),
            full: 0,
        })
    }

    fn dump_atlas(&mut self, (w, h): (u16, u16), data: &[u8]) -> Result<(String, String)> {
        let Some(d) = &self.dump else { return Ok(("-".into(), "-".into())) };
        let e = match self.atlases.entry((w, h)) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                let file = std::fs::File::create(format!("{d}.atlas-{w}x{h}.{}", if self.hevc { "hevc" } else { "h264" }))?;
                v.insert((std::io::BufWriter::new(file), 0))
            }
        };
        e.0.write_all(data)?;
        let index = e.1;
        e.1 += 1;
        Ok((format!("{w}x{h}"), index.to_string()))
    }

    /// The access unit of the full-size stream in `f`, if any.
    fn frame<'a>(&mut self, f: &'a crate::net::Frame) -> Result<Option<&'a [u8]>> {
        use crate::regions::{Route, Update};
        if !f.region {
            self.packets[0].0 += 1;
            self.packets[0].1 += f.data.len() as u64;
            if let Some(i) = self.idx.as_mut() {
                writeln!(i, "{} plain 0 {} {} - - -", f.id, f.key as u8, self.full)?;
            }
            self.full += 1;
            return Ok(Some(&f.data));
        }
        let Some(u) = Update::decode(&f.data, self.size, f.id) else {
            eprintln!("bad region packet {}", f.id);
            return Ok(None);
        };
        let route = u.plan.route;
        let r = (route as usize).min(5);
        self.packets[r].0 += 1;
        self.packets[r].1 += f.data.len() as u64;
        // An inline packet's payload (raw blocks, at most 4 KB) is needed to rebuild the canvas.
        let payload = u.data.len() + u.second.as_ref().map_or(0, |b| b.data.len());
        let header = if route == Route::Inline { &f.data[..] } else { &f.data[..f.data.len() - payload] };
        let hex: String = header.iter().map(|b| format!("{b:02x}")).collect();
        let (mut full, mut atlas, mut atlas_n) = ("-".to_string(), "-".to_string(), "-".to_string());
        let mut out = None;
        match route {
            Route::Masked => {
                full = self.full.to_string();
                self.full += 1;
                out = Some(u.data);
            }
            Route::Atlas => {
                if let Some(size) = u.plan.dimensions(self.size.0 as u16, self.size.1 as u16) {
                    (atlas, atlas_n) = self.dump_atlas(size, u.data)?;
                    if let Some(extra) = u.second {
                        let (second, index) = self.dump_atlas(extra.size, extra.data)?;
                        atlas += &format!(",{second}");
                        atlas_n += &format!(",{index}");
                    }
                }
            }
            _ => {}
        }
        if let Some(i) = self.idx.as_mut() {
            writeln!(i, "{} region {} {} {full} {atlas} {atlas_n} {hex}", f.id, route as u8, u.intra as u8)?;
        }
        Ok(out)
    }

    fn summary(&mut self) -> String {
        for (f, _) in self.atlases.values_mut() {
            let _ = f.flush();
        }
        if let Some(i) = self.idx.as_mut() {
            let _ = i.flush();
        }
        const NAMES: [&str; 6] = ["full", "still", "moves", "atlas", "masked", "inline"];
        NAMES
            .iter()
            .zip(self.packets)
            .filter(|(_, (n, _))| *n > 0)
            .map(|(name, (n, b))| format!("{name} {n} ({:.1} MB)", b as f64 / 1e6))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

