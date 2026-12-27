//! uulan for Windows and macOS: the shared GPUI main window (devices, this computer,
//! settings), and per platform the viewer window and the host (Windows: D3D11 viewer and the
//! Rust host in win/ and host/; macOS: the Swift host and viewer in ../host, see mac/).
//!
//! Without arguments it opens the main window. With a host argument it opens the main window
//! and connects right away; with --headless it only receives and measures.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod host_backend;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(windows, test))]
mod pixels;
#[cfg(windows)]
mod setup;
#[cfg(windows)]
mod win;

use uulan_core::{config, discovery, headless, net, proto, session};
#[cfg(windows)]
use uulan_core::files;
#[cfg(windows)]
use uulan_core::clip_watch;

use anyhow::{bail, Context, Result};
use config::{CodecPref, Config, Resolution, VideoTransport};
use session::{SessionCtl, SessionEnd, SessionRequest};
use uulan_core::second_screen::Side;
#[cfg(not(target_os = "macos"))]
use std::sync::Arc;

const USAGE: &str = "\
usage: uulan                      open the main window
       uulan --background         start in the tray / menu bar only
       uulan <host-ip> [options]  open it and connect right away

  --port N            control port on the host (default 47800; UDP uses N+1)
  --password PW       host password (default: the one saved by the launcher)
  --res R             at most: native (no limit) | 4k | 1944p | 1800p | 2k | 1080p | 720p  (default: launcher setting)
  --width W --height H
                      exact stream size (the host keeps the aspect ratio, never upscales)
  --fps N             frame rate cap
  --bitrate KBPS      video bitrate (default: from the quality preset)
  --codec auto|h264|hevc
                      with -plain, -regions or -regions-444 after it (hevc-regions): whole
                      pictures only, region updates (of a Mac host), these in 4:4:4
  --transport auto|udp|tcp
                      video transport (default: auto; audio/mouse stay on UDP)
  --display ID        host display id (default: main display)
  --screen WxH[@PCT]  the screen to tell the host about (pixels, scale in percent; default: the
                      one the window opens on): a host with no monitor of its own makes a
                      virtual one this size
  --second-screen     be one more monitor of the host (it makes a virtual display) instead of
                      controlling it; --screen is then this device's screen
  --side SIDE         with --second-screen --headless: put it right | left | above | below
  --no-audio          don't stream the Mac's sound
  --no-clipboard      don't sync the clipboard
  --cursor-in-video   draw the Mac cursor into the video instead of locally
  --no-swap-ctrl-cmd  send Ctrl as Control (default: Ctrl<->Win swapped so
                      Ctrl+C/V on Windows is Cmd+C/V on the Mac)
  --fullscreen        start in borderless fullscreen
  --vsync             wait for vblank when presenting
  --headless          receive and print stats only (no window)
  --dump FILE         with --headless: write the elementary stream to FILE
  --seconds N         with --headless: exit after N seconds
  --discover          list uulan hosts on the LAN and exit

       uulan --host --password PW [--port N] [--web]
                      share this computer's screen without the main window
                      (--web: also to browsers, at https://ADDRESS:PORT+3/)
       uulan --install-service | --uninstall-service [--quiet]
                      (Windows, as administrator) the system service that lets the viewer
                      see and use the lock screen, the sign-in screen and UAC prompts
                      (--quiet: errors only on stderr, no message box; the setup program)
       uulan --set-autostart on|off
                      (Windows, as administrator) start in the tray when anyone signs in
       uulan --host-probe
                      list displays and hardware encoders, then exit
       uulan --decode-test FILE.h265 [--drop N,N...]
       uulan --decode-test FILE.h264 --size WxH
                      decode an HEVC file with Media Foundation and with the built-in
                      D3D11VA decoder, compare the pictures and the decode times
       uulan --selftest [SECONDS]
                      (macOS) this Mac's host and viewer against each other over 127.0.0.1:
                      no window, no input; exit code 0 = passed (tools/selftest-mac.sh)

hotkeys in the viewer (Windows): Ctrl+Alt+Shift + F fullscreen, G game mode,
  O menu, T toolbar, S stats, M minimize, Q disconnect
";

struct Cli {
    req: SessionRequest,
    headless: bool,
    dump: Option<String>,
    seconds: Option<u64>,
    side: Option<Side>,
}

fn parse_args(args: Vec<String>) -> Result<Option<Cli>> {
    let cfg = Config::load();
    let mut s = cfg.settings.clone();
    let mut it = args.into_iter();
    let mut host: Option<String> = None;
    let mut port = proto::DEFAULT_PORT;
    let mut password = None;
    let mut display = None;
    let mut screen = None;
    let (mut w, mut h) = (None, None);
    let mut bitrate = None;
    let mut headless = !cfg!(any(windows, target_os = "macos"));
    let mut dump = None;
    let mut seconds = None;
    let mut second_screen = false;
    let mut side = None;
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} needs a value"));
        match a.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--discover" => {
                let found = discovery::discover(port, std::time::Duration::from_millis(1500));
                if found.is_empty() {
                    println!("no uulan hosts found");
                }
                for f in found {
                    let id = if f.id.is_empty() { "no device id" } else { f.id.as_str() };
                    println!("{}:{}  {}  (v{}, {id})", f.addr, f.port, f.name, f.version);
                    for d in f.displays {
                        println!("    display {}  {}×{}{}  {}", d.id, d.width, d.height, if d.main { " main" } else { "" }, d.name);
                    }
                }
                return Ok(None);
            }
            "--port" => port = val("--port")?.parse()?,
            "--password" => password = Some(val("--password")?),
            "--res" => {
                s.max_resolution = match val("--res")?.to_ascii_lowercase().as_str() {
                    "native" | "原生" => Resolution::Native,
                    "4k" | "2160p" | "2160" => Resolution::R2160,
                    "1944p" | "1944" => Resolution::R1944,
                    "1800p" | "1800" | "3k" => Resolution::R1800,
                    "2k" | "1440p" | "1440" => Resolution::R1440,
                    "1080p" | "1080" => Resolution::R1080,
                    "720p" | "720" => Resolution::R720,
                    r => bail!("unknown resolution {r}"),
                }
            }
            "--width" => w = Some(val("--width")?.parse::<u16>()?),
            "--height" => h = Some(val("--height")?.parse::<u16>()?),
            "--fps" => s.fps = val("--fps")?.parse()?,
            "--bitrate" => bitrate = Some(val("--bitrate")?.parse::<u32>()?),
            "--codec" => {
                let v = val("--codec")?.to_ascii_lowercase();
                let (codec, rest) = v.split_once('-').unwrap_or((&v, ""));
                s.codec = match codec {
                    "auto" => CodecPref::Auto,
                    "h264" | "avc" => CodecPref::H264,
                    "hevc" | "h265" => CodecPref::Hevc,
                    _ => bail!("unknown codec {v}"),
                };
                match rest {
                    "" => {}
                    "plain" => s.regions = false,
                    "regions" | "regions-444" => (s.regions, s.chroma_444) = (true, rest == "regions-444"),
                    _ => bail!("unknown codec {v}"),
                }
            }
            "--transport" => {
                s.video_transport = match val("--transport")?.to_ascii_lowercase().as_str() {
                    "auto" => VideoTransport::Auto,
                    "udp" => VideoTransport::Udp,
                    "tcp" => VideoTransport::Tcp,
                    t => bail!("unknown transport {t}"),
                }
            }
            "--display" => display = Some(val("--display")?.parse::<u32>()?),
            "--screen" => {
                let v = val("--screen")?;
                let (size, pct) = v.split_once('@').unwrap_or((&v, "100"));
                let (sw, sh) = size.split_once(['x', 'X', '*']).context("--screen WxH[@PCT]")?;
                screen = Some((sw.parse()?, sh.parse()?, pct.trim_end_matches('%').parse()?));
            }
            "--no-audio" => s.audio = false,
            "--no-clipboard" => s.clipboard = false,
            "--cursor-in-video" => s.cursor_in_video = true,
            "--no-swap-ctrl-cmd" => s.set_keys(uulan_core::keymap::KeyMap::DIRECT),
            "--fullscreen" => s.fullscreen = true,
            "--second-screen" => second_screen = true,
            "--side" => {
                side = Some(match val("--side")?.as_str() {
                    "right" => Side::Right,
                    "left" => Side::Left,
                    "above" => Side::Above,
                    "below" => Side::Below,
                    x => bail!("unknown side {x}"),
                })
            }
            "--vsync" => s.vsync = true,
            "--headless" => headless = true,
            "--dump" => dump = Some(val("--dump")?),
            "--seconds" => seconds = Some(val("--seconds")?.parse()?),
            x if x.starts_with('-') => bail!("unknown option {x}\n\n{USAGE}"),
            x => {
                if host.replace(x.to_string()).is_some() {
                    bail!("more than one host given");
                }
            }
        }
    }
    let Some(host) = host else {
        print!("{USAGE}");
        return Ok(None);
    };
    let saved = cfg.host(&host, port);
    let password = match password.or_else(|| saved.map(|h| h.password.clone()).filter(|p| !p.is_empty())) {
        Some(p) => p,
        None => bail!("--password is required (no saved password for {host})"),
    };
    let size_override = match (w, h) {
        (Some(w), Some(h)) => {
            if w < 320 || h < 240 {
                bail!("stream size out of range");
            }
            Some((w, h))
        }
        (None, None) => None,
        _ => bail!("--width and --height go together"),
    };
    if s.fps == 0 || bitrate.is_some_and(|b| b < 500) {
        bail!("stream parameters out of range");
    }
    Ok(Some(Cli {
        req: SessionRequest {
            addr: host,
            port,
            password,
            display_id: display.or(saved.map(|h| h.display_id)).unwrap_or(0),
            native: None,
            host_os: None,
            settings: s,
            hevc_available: hevc_available(),
            size_override,
            bitrate_override: bitrate,
            screen,
            second_screen: second_screen.then(device_name),
        },
        headless,
        dump,
        seconds,
        side,
    }))
}

/// Whether this machine can decode HEVC in hardware/with the HEVC Video Extensions.
pub fn hevc_available() -> bool {
    #[cfg(windows)]
    return win::hevc_available();
    #[cfg(target_os = "macos")]
    return mac::hevc_available();
    #[cfg(not(any(windows, target_os = "macos")))]
    return true;
}

fn main() {
    #[cfg(windows)]
    win::init_crash_diagnostics();
    #[cfg(windows)]
    uulan_core::set_log_hook(win::log_crumb);
    // Finder / LaunchServices may add a process serial number (`-psn_0_1234`) to an app bundle's
    // arguments: not ours.
    let args: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with("-psn_")).collect();
    #[cfg(target_os = "macos")]
    let selftest = args.first().is_some_and(|a| a == "--selftest");
    #[cfg(target_os = "macos")]
    if args.first().is_some_and(|a| a == "--host-probe") {
        return mac::host_probe();
    }
    #[cfg(target_os = "macos")]
    mac::init(selftest);
    #[cfg(target_os = "macos")]
    if selftest {
        let seconds = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(5);
        std::process::exit(mac::selftest(seconds));
    }
    // Prints to a pipe (the system host asked).
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == host::CLIP_FILES_ARG) {
        return host::print_clipboard_files(&args[1..]);
    }
    #[cfg(windows)]
    if !args.is_empty() {
        win::attach_console();
    }
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--host-probe") {
        host::probe();
        return;
    }
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--host-switch-test") {
        let n = |i: usize, d: u64| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(d);
        host::switch_test(n(1, 20) as u32, n(2, 300));
        return;
    }
    #[cfg(windows)]
    if let Some(r) = service_command(&args) {
        if let Err(e) = r {
            // The setup program's calls: a message box in a session nobody sees (a silent install
            // over SSH) would hang it.
            if args.iter().any(|a| a == "--quiet") || args[0] == "--launch-unelevated" {
                setup::log_line(true, &format!("error: {e:#}"));
                std::process::exit(1);
            }
            fail(&format!("{e:#}"));
        }
        return;
    }
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--clipboard-image-test") {
        match win::clipboard::image_self_test() {
            Ok(s) => println!("{s}"),
            Err(e) => {
                println!("error: {e:#}");
                std::process::exit(1);
            }
        }
        return;
    }
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--decode-test") {
        if let Err(e) = win::decode_test(&args[1..]) {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(any(windows, target_os = "macos"))]
    if args.first().is_some_and(|a| a == "--host") {
        if let Err(e) = run_host(&args[1..]) {
            fail(&format!("{e:#}"));
        }
        return;
    }
    // Windows: one app per sign-in; a second launch hands its command line to the running one.
    #[cfg(windows)]
    let launch_args = args.clone();
    if args.is_empty() || args == ["--background"] {
        #[cfg(windows)]
        if setup::open_installed(&launch_args) {
            return;
        }
        #[cfg(windows)]
        if !win::instance::claim(&launch_args) {
            return;
        }
        #[cfg(windows)]
        uulan_core::files::clean_clip_images();
        let background = !args.is_empty();
        uulan_ui::run(platform(), uulan_ui::Launch { background, on_ready: on_ready(), ..Default::default() });
        return;
    }
    let cli = match parse_args(args) {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    };
    if cli.headless {
        if let Err(e) = run_cli(cli) {
            fail(&format!("{e:#}"));
        }
        return;
    }
    #[cfg(windows)]
    if !win::instance::claim(&launch_args) {
        return;
    }
    #[cfg(windows)]
    uulan_core::files::clean_clip_images();
    uulan_ui::run(platform(), uulan_ui::Launch { connect: Some(cli.req), on_ready: on_ready(), ..Default::default() });
}

/// Windows: later launches (Start menu, shortcut, `uulan <host>`) reach this app instead of
/// starting a second one: no arguments shows the window, a host connects to it.
#[cfg(windows)]
fn on_ready() -> Option<Box<dyn FnOnce(uulan_ui::MsgSender)>> {
    use uulan_ui::{Msg, TrayCmd};
    Some(Box::new(|tx: uulan_ui::MsgSender| {
        win::instance::on_launch(move |args| {
            if args.is_empty() {
                let _ = tx.unbounded_send(Msg::Tray(TrayCmd::ShowWindow));
            } else if args == ["--background"] {
                // Started at sign-in again: it is in the tray already.
            } else if let Ok(Some(cli)) = parse_args(args) {
                if !cli.headless {
                    let _ = tx.unbounded_send(Msg::Connect(cli.req));
                }
            }
        });
    }))
}

#[cfg(not(windows))]
fn on_ready() -> Option<Box<dyn FnOnce(uulan_ui::MsgSender)>> {
    None
}

/// This computer's name as other devices see it.
fn device_name() -> String {
    #[cfg(target_os = "macos")]
    return mac::device_name();
    #[cfg(not(target_os = "macos"))]
    return std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into());
}

/// What the shared UI needs from this platform.
#[cfg(target_os = "macos")]
fn platform() -> uulan_ui::Platform {
    mac::platform()
}

/// What the shared UI needs from this platform.
#[cfg(not(target_os = "macos"))]
fn platform() -> uulan_ui::Platform {
    #[cfg(windows)]
    let host: Option<Arc<dyn uulan_ui::HostBackend>> = Some(Arc::new(host_backend::WinHost::default()));
    #[cfg(not(windows))]
    let host: Option<Arc<dyn uulan_ui::HostBackend>> = None;
    uulan_ui::Platform {
        device_name: device_name(),
        os: if cfg!(windows) { proto::OS_WINDOWS } else { proto::OS_MAC },
        hevc_available: Arc::new(hevc_available),
        run_session: Arc::new(run_session),
        host,
        session_command: None,
        diagnostics: Arc::new(diagnostics),
    }
}

/// For 关于 → 导出日志: the app's logs (%APPDATA%\uulan), the service's (%ProgramData%\uulan),
/// this PC's graphics and encoders; the zip goes on the Desktop.
#[cfg(windows)]
fn diagnostics() -> uulan_ui::Diagnostics {
    uulan_ui::Diagnostics {
        log_dirs: [("app", uulan_core::config::data_dir()), ("service", Some(host::service::data_dir()))]
            .into_iter()
            .filter_map(|(label, dir)| Some((label, dir?)))
            .collect(),
        system: host::system_report(),
        save_dir: Some(win::shell::desktop()),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn diagnostics() -> uulan_ui::Diagnostics {
    uulan_ui::Diagnostics::default()
}

fn run_session(req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    #[cfg(windows)]
    return win::run_session(req, ctl);
    #[cfg(not(windows))]
    return headless::run_session(req, ctl);
}

/// --install-service / --uninstall-service / --service / --system-host (host/service.rs), and
/// the setup program's --setup-stop / --launch-unelevated (setup.rs).
#[cfg(windows)]
fn service_command(args: &[String]) -> Option<Result<()>> {
    use host::service;
    Some(match args.first()?.as_str() {
        "--setup-stop" => {
            if setup::stop_all() {
                std::process::exit(2);
            }
            Ok(())
        }
        "--launch-unelevated" => setup::launch_unelevated(&args[1..]),
        "--install-service" => service::install().map(|()| {
            setup::log_line(false, &format!("uulan 系统服务已安装并启动：{}", service::installed_exe().display()));
        }),
        "--uninstall-service" => service::uninstall().map(|()| setup::log_line(false, "uulan 系统服务已卸载")),
        "--set-autostart" => autostart::set_machine(args.get(1).is_some_and(|a| a == "on")),
        "--service" => service::run_service(),
        "--system-host" => service::run_system_host(),
        _ => return None,
    })
}

/// Command-line host on macOS: the same Swift host as the app's (with file transfer), no window.
#[cfg(target_os = "macos")]
fn run_host(args: &[String]) -> Result<()> {
    let (mut port, mut password, mut web) = (proto::DEFAULT_PORT, String::new(), false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().with_context(|| format!("{name} needs a value"));
        match a.as_str() {
            "--port" => port = val("--port")?.parse()?,
            "--password" => password = val("--password")?,
            "--web" => web = true,
            x => bail!("unknown host option {x}\n\n{USAGE}"),
        }
    }
    if password.is_empty() {
        bail!("--host needs --password");
    }
    mac::run_host_cli(port, &password, web)
}

#[cfg(windows)]
fn run_host(args: &[String]) -> Result<()> {
    let mut o = host::HostOptions::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().with_context(|| format!("{name} needs a value"));
        match a.as_str() {
            "--port" => o.port = val("--port")?.parse()?,
            "--password" => o.password = val("--password")?,
            "--web" => o.web = true,
            "--max-fps" => o.max_fps = val("--max-fps")?.parse()?,
            "--debug" => std::env::set_var("UULAN_ENC_DEBUG", "1"),
            x => bail!("unknown host option {x}\n\n{USAGE}"),
        }
    }
    if o.password.is_empty() {
        bail!("--host needs --password");
    }
    host::run(o)
}

fn fail(msg: &str) -> ! {
    eprintln!("error: {msg}");
    #[cfg(windows)]
    win::error_box(msg);
    std::process::exit(1);
}

fn run_cli(cli: Cli) -> Result<()> {
    let mut cli = cli;
    cli.req.resolve_native();
    if cli.headless {
        let r = &cli.req;
        let mut p = r.params(false);
        // Takes region packets to count (and dump) them; nothing is shown.
        p.regions = r.settings.regions;
        let client = net::connect(&r.addr, r.port, &p)?;
        client.signal_video_ready();
        let i = &client.info;
        eprintln!(
            "connected to {}: {} {}x{}@{} {} kbps, audio {}, clipboard {}",
            i.host_name,
            net::stream_name(i.hevc, i.chroma_444, i.regions),
            i.width,
            i.height,
            i.fps,
            i.bitrate_kbps,
            i.audio,
            i.clipboard
        );
        if let Some(side) = cli.side {
            client.input.move_second_screen(side);
        }
        // (UULAN_TEST_DROP: break off instead, as a lost network does.)
        let end = r.second_screen.is_some() && std::env::var_os("UULAN_TEST_DROP").is_none();
        let again = |resume_privacy| net::connect(&r.addr, r.port, &net::Params { resume_privacy, ..p.clone() });
        return headless::run(client, &headless::HeadlessOptions { dump: cli.dump, seconds: cli.seconds, second_screen: end }, again);
    }
    let _ = SessionCtl::default();
    bail!("the viewer window opens from the main window; use --headless here");
}
