//! The host's listening side, written once: TCP control port, UDP media port, LAN discovery,
//! and one viewer session at a time (a new one replaces the old).

use crate::platform::{DisplayRequest, Host};
use crate::session::{self, Session};
use crate::telemetry_log::TelemetryLog;
use crate::udp::Udp;
use crate::{log, reason};
use anyhow::{Context, Result};
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use uulan_core::proto::*;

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
}

type StatusFn = Box<dyn Fn(Option<Status>) + Send + Sync>;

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

    pub(crate) fn current(&self) -> Option<Arc<Session>> {
        self.current.lock().unwrap().clone()
    }

    pub(crate) fn is_current(&self, s: &Arc<Session>) -> bool {
        self.current.lock().unwrap().as_ref().is_some_and(|c| Arc::ptr_eq(c, s))
    }

    /// A session whose password checked out becomes the active one; the old viewer gets Bye.
    pub(crate) fn activate(&self, s: &Arc<Session>) {
        let old = self.current.lock().unwrap().replace(s.clone());
        if let Some(old) = old.filter(|o| !Arc::ptr_eq(o, s)) {
            old.stop("replaced by a new connection", BYE_REPLACED);
        }
    }

    pub(crate) fn release_before_display_setup(&self, req: &DisplayRequest) {
        if let Some(old) = self.current().filter(|s| s.blocks_display_setup(req)) {
            old.stop("replaced by a new connection", BYE_REPLACED);
        }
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

    /// Disconnects the current viewer (from the host's UI).
    pub fn disconnect(&self) {
        if let Some(s) = self.current() {
            s.stop("disconnected on the host", BYE_CLOSED_ON_HOST);
        }
    }

    /// The session ended on the host for a reason the viewer should see (T_HOST_ERROR).
    pub fn fail_current(&self, why: &str, for_viewer: &str) {
        if let Some(s) = self.current() {
            s.link.fail(why.to_string(), for_viewer.to_string());
        }
    }
}

/// The discovery reply: version, TCP port, name, displays; then this computer's IPv4 addresses
/// with their link kind (1 wired, 2 Wi-Fi), then the OS.
pub fn discovery_reply(host: &dyn Host, tcp_port: u16) -> Vec<u8> {
    let mut w = Writer::with_capacity(256);
    w.udp_header(D_REPLY, 0, 0).u16(VERSION).u16(tcp_port).str8(&host.name());
    write_displays(&mut w, &host.displays());
    let links: Vec<_> = uulan_core::discovery::local_links().into_iter().take(16).collect();
    w.u8(links.len() as u8);
    for (ip, kind) in links {
        w.bytes(&ip.octets()).u8(kind);
    }
    w.u8(host.os());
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
