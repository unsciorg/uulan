//! The host's listening side, written once: TCP control port, UDP media port, LAN discovery,
//! and one viewer session at a time (a new one replaces the old).

use crate::platform::Host;
use crate::privacy::{Left, To};
use crate::session::{self, Over, Session};
use crate::telemetry_log::TelemetryLog;
use crate::udp::Udp;
use crate::{log, reason};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uulan_core::proto::*;
use uulan_core::second_screen::{Shown, Side};

/// How long the privacy screen stays up for a viewer that is coming back.
const COMING_BACK: Duration = Duration::from_secs(30);
/// How long a new session waits for the one before it to let go of the displays.
const LET_GO: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct Options {
    /// TCP control port; UDP media is port + 1, discovery port + 2.
    pub port: u16,
    pub password: String,
    pub max_fps: u32,
    pub max_kbps: u32,
    /// Upper bound of the UDP pacing rate (Mbit/s).
    pub pace_max_mbps: u32,
    /// Answer discovery requests.
    pub discovery: bool,
    /// Where the JSONL telemetry log goes (None: not written).
    pub telemetry_log: Option<std::path::PathBuf>,
    /// The file that keeps where each second screen was on this computer's desktop (None: not kept).
    pub second_screens: Option<std::path::PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            port: DEFAULT_PORT,
            password: String::new(),
            max_fps: 240,
            max_kbps: 400_000,
            pace_max_mbps: crate::adapt::pace::MAX_MBPS,
            discovery: true,
            telemetry_log: None,
            second_screens: None,
        }
    }
}

/// The current session, for the host's UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub peer: String,
    pub size: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    pub display: String,
    pub audio: bool,
    /// The viewer is this computer's second screen (副屏), not in control of it.
    pub second_screen: Option<Shown>,
}

type StatusFn = Box<dyn Fn(Option<Status>) + Send + Sync>;

/// The privacy screen between two sessions of a viewer that is coming back.
#[derive(Default)]
struct Held {
    left: Option<Left>,
    /// Counts what was held (the timer of an earlier one must not end a later one).
    count: u64,
    /// The last one that was let go of: putting the displays back takes seconds.
    going: Option<Arc<Over>>,
}

pub struct Server {
    pub opts: Options,
    pub host: Arc<dyn Host>,
    pub udp: Arc<Udp>,
    password: Mutex<String>,
    /// Off: new connections are refused and discovery stays silent (sockets stay bound, so
    /// switching back on is instant).
    enabled: Arc<AtomicBool>,
    /// What a refused viewer is told.
    off_reason: Mutex<String>,
    current: Mutex<Option<Arc<Session>>>,
    /// Viewers that come through a tunnel on this computer (`tunnel`): the tunnel's end of the
    /// connection, and where the viewer is.
    tunnels: Mutex<HashMap<SocketAddr, SocketAddr>>,
    /// Whether the newest session has let go of everything.
    last: Mutex<Option<Arc<Over>>>,
    held: Mutex<Held>,
    on_status: Mutex<Option<StatusFn>>,
    pub(crate) tlog: Option<Arc<TelemetryLog>>,
}

impl Server {
    /// Binds both ports (before any thread starts: a failed try must not leave a socket behind),
    /// then answers discovery and accepts viewers. Returns once listening.
    pub fn start(host: Arc<dyn Host>, opts: Options) -> Result<Arc<Server>> {
        let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], opts.port))).with_context(|| {
            format!("TCP 端口 {} 已被占用：另一个 uulan（或别的程序）正在用它，退出它后再打开「允许被控」", opts.port)
        })?;
        let tcp_port = listener.local_addr()?.port();
        let udp = Udp::bind(if opts.port == 0 { 0 } else { opts.port + 1 })?;
        udp.start();
        let enabled = Arc::new(AtomicBool::new(true));
        let who = host.who();
        let server = Arc::new(Server {
            password: Mutex::new(opts.password.clone()),
            host,
            udp,
            enabled: enabled.clone(),
            off_reason: Mutex::new(reason::host_off(who)),
            current: Mutex::new(None),
            tunnels: Mutex::default(),
            last: Mutex::new(None),
            held: Mutex::default(),
            on_status: Mutex::new(None),
            tlog: opts.telemetry_log.clone().map(TelemetryLog::open),
            opts: Options { port: tcp_port, ..opts },
        });
        if server.opts.discovery {
            if let Err(e) = start_discovery(&server, tcp_port + 2, tcp_port) {
                log(format!("discovery responder: {e:#}"));
            }
        }
        let s = server.clone();
        std::thread::Builder::new().name("host-accept".into()).spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if !s.enabled.load(Relaxed) {
                    // The viewer is told why instead of seeing the connection close.
                    let why = s.off_reason.lock().unwrap().clone();
                    let _ = std::thread::Builder::new()
                        .name("host-refuse".into())
                        .spawn(move || session::refuse_off(stream, &why));
                    continue;
                }
                let s = s.clone();
                let _ = std::thread::Builder::new().name("host-session".into()).spawn(move || session::run(s, stream));
            }
        })?;
        if let Some(t) = &server.tlog {
            log(format!("telemetry log: {}", t.path().display()));
        }
        let ds = server.host.displays();
        log(format!(
            "uulan host \"{}\" listening on TCP {tcp_port} / UDP {} (discovery {}), {} display(s): {}",
            server.host.name(),
            server.udp.port,
            tcp_port + 2,
            ds.len(),
            ds.iter().map(|d| format!("{} {}×{}", d.name, d.width, d.height)).collect::<Vec<_>>().join(", ")
        ));
        Ok(server)
    }

    pub fn port(&self) -> u16 {
        self.opts.port
    }

    /// Connections from `local`, a port of this computer, are really `viewer`'s: a web page, which can't
    /// open them itself (the web gateway, crates/web). Until the value returned is dropped.
    pub fn tunnel(self: &Arc<Self>, local: SocketAddr, viewer: SocketAddr) -> Tunnel {
        self.tunnels.lock().unwrap().insert(local, viewer);
        Tunnel { server: self.clone(), local }
    }

    /// The viewer behind a connection from `peer`, if that is a tunnel.
    pub(crate) fn behind(&self, peer: SocketAddr) -> Option<SocketAddr> {
        self.tunnels.lock().unwrap().get(&peer).copied()
    }

    pub(crate) fn current(&self) -> Option<Arc<Session>> {
        self.current.lock().unwrap().clone()
    }

    pub(crate) fn is_current(&self, s: &Arc<Session>) -> bool {
        self.current.lock().unwrap().as_ref().is_some_and(|c| Arc::ptr_eq(c, s))
    }

    /// A session whose password checked out becomes the active one; the old viewer gets Bye. The
    /// old session is over when this returns, and the displays are as they were before it, except
    /// for the privacy screen that `s` goes on with (`resume`: its viewer had one on), and the
    /// display of a second screen that is the same device's again.
    pub(crate) fn take_over(&self, s: &Arc<Session>, resume: bool) -> Option<Left> {
        let before = self.last.lock().unwrap().replace(s.over.clone());
        let old = self.current.lock().unwrap().replace(s.clone());
        if let Some(old) = old {
            old.makes_way_for(s);
            old.stop("replaced by a new connection", BYE_REPLACED, resume);
        }
        // (It may have been ending already, on another thread.)
        if before.is_some_and(|b| !b.wait(LET_GO)) {
            log("the session before this one is still ending: not waiting any longer");
        }
        if !resume {
            self.put_back("another connection", None);
        }
        let (left, going) = {
            let mut h = self.held.lock().unwrap();
            (h.left.take(), h.going.take())
        };
        if let Some(l) = &left {
            l.on.shortcut.hand_to(To::Nobody);
        }
        if let Some(g) = going {
            g.wait(LET_GO);
        }
        left
    }

    /// A session ends whose viewer is coming back: what is on stays on for a while. (`over`: that
    /// session's; the next one may have given up waiting for it.)
    pub(crate) fn hold(self: &Arc<Self>, left: Left, over: &Over) {
        let count = {
            let mut h = self.held.lock().unwrap();
            if over.given_up() || !self.enabled.load(Relaxed) {
                drop(h);
                return log("privacy screen off (nobody goes on with it)"); // `left` goes
            }
            h.count += 1;
            let (server, count) = (Arc::downgrade(self), h.count);
            // On a thread of its own: this one is the cover's, which putting back waits for.
            left.on.shortcut.hand_to(To::Holder(Box::new(move || {
                let server = server.clone();
                let _ = std::thread::Builder::new().name("host-held".into()).spawn(move || {
                    if let Some(s) = server.upgrade() {
                        s.put_back("shortcut typed here", Some(count));
                    }
                });
            })));
            h.left = Some(left);
            count
        };
        let server = Arc::downgrade(self);
        let timer = std::thread::Builder::new().name("host-held".into()).spawn(move || {
            std::thread::sleep(COMING_BACK);
            if let Some(s) = server.upgrade() {
                s.put_back("the viewer did not come back", Some(count));
            }
        });
        if timer.is_err() {
            self.put_back("no thread", Some(count));
        }
    }

    /// The displays as they were before the privacy screen that is held, if one is (`count`: that
    /// one only).
    fn put_back(&self, why: &str, count: Option<u64>) {
        let (left, gone) = {
            let mut h = self.held.lock().unwrap();
            if count.is_some_and(|c| c != h.count) {
                return;
            }
            let Some(left) = h.left.take() else { return };
            let gone = Arc::new(Over::default());
            h.going = Some(gone.clone());
            (left, gone)
        };
        log(format!("privacy screen off ({why})"));
        drop(left);
        gone.set();
    }

    /// Session `s` is over (once or more: the first time counts).
    pub(crate) fn finished(&self, s: &Session) {
        let mut cur = self.current.lock().unwrap();
        if cur.as_ref().is_some_and(|c| std::ptr::eq(Arc::as_ptr(c), s)) {
            *cur = None;
            drop(cur);
            self.status(None);
        }
    }

    pub(crate) fn status(&self, s: Option<Status>) {
        if let Some(f) = self.on_status.lock().unwrap().as_ref() {
            f(s);
        }
    }

    pub fn password_matches(&self, pw: &[u8]) -> bool {
        crate::hello::constant_time_eq(pw, self.password.lock().unwrap().as_bytes())
    }

    /// Takes effect for the next connection.
    pub fn set_password(&self, pw: &str) {
        *self.password.lock().unwrap() = pw.to_string();
    }

    pub fn set_on_status(&self, f: impl Fn(Option<Status>) + Send + Sync + 'static) {
        *self.on_status.lock().unwrap() = Some(Box::new(f));
    }

    pub fn set_enabled(&self, on: bool) {
        *self.off_reason.lock().unwrap() = reason::host_off(self.host.who());
        self.enabled.store(on, Relaxed);
        if !on {
            self.disconnect();
        }
        log(format!("host {}", if on { "enabled" } else { "disabled" }));
    }

    /// Takes new connections or not (refused ones are told `why_off`); the current session, if
    /// any, goes on.
    pub fn set_accepting(&self, on: bool, why_off: &str) {
        *self.off_reason.lock().unwrap() = why_off.to_string();
        if self.enabled.swap(on, Relaxed) != on {
            log(format!("host {}", if on { "takes connections" } else { "refuses new connections" }));
        }
    }

    /// Writes out what the telemetry log holds (before quitting).
    pub fn flush_telemetry(&self) {
        if let Some(t) = &self.tlog {
            t.flush();
        }
    }

    /// Moves the second screen to that side of the main display (from the host's UI).
    pub fn move_second_screen(&self, side: Side) {
        if let Some(s) = self.current() {
            s.move_second_screen(side);
        }
    }

    /// Disconnects the current viewer (from the host's UI).
    pub fn disconnect(&self) {
        if let Some(s) = self.current() {
            s.end_second_screen();
            s.stop("disconnected on the host", BYE_CLOSED_ON_HOST, false);
        }
        self.put_back("disconnected on the host", None);
    }

    /// The session ended on the host for a reason the viewer should see (T_HOST_ERROR).
    pub fn fail_current(&self, why: &str, for_viewer: &str) {
        if let Some(s) = self.current() {
            s.link.fail(why.to_string(), for_viewer.to_string());
        }
    }
}

/// See [`Server::tunnel`].
pub struct Tunnel {
    server: Arc<Server>,
    local: SocketAddr,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.server.tunnels.lock().unwrap().remove(&self.local);
    }
}

/// The discovery reply: version, TCP port, name, displays; then this computer's IPv4 addresses
/// with their link kind (1 wired, 2 Wi-Fi), the OS, its device id and what it can do (CAP_*).
pub fn discovery_reply(host: &dyn Host, tcp_port: u16) -> Vec<u8> {
    let mut w = Writer::with_capacity(256);
    w.udp_header(D_REPLY, 0, 0).u16(VERSION).u16(tcp_port).str8(&host.name());
    write_displays(&mut w, &host.displays());
    let links: Vec<_> = uulan_core::discovery::local_links().into_iter().take(16).collect();
    w.u8(links.len() as u8);
    for (ip, kind) in links {
        w.bytes(&ip.octets()).u8(kind);
    }
    w.u8(host.os()).str8(uulan_core::device::id()).u32(host.caps());
    w.0
}

fn start_discovery(server: &Arc<Server>, port: u16, tcp_port: u16) -> Result<()> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    let _ = s.set_reuse_address(true);
    s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())?;
    let sock: UdpSocket = s.into();
    let (host, enabled) = (server.host.clone(), server.enabled.clone());
    std::thread::Builder::new().name("host-discovery".into()).spawn(move || {
        let mut buf = [0u8; 512];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            let mut r = Reader::new(&buf[..n]);
            if r.u16() != Some(MAGIC) || r.u8() != Some(D_REQUEST) || !enabled.load(Relaxed) {
                continue;
            }
            let _ = sock.send_to(&discovery_reply(&*host, tcp_port), from);
        }
    })?;
    Ok(())
}
