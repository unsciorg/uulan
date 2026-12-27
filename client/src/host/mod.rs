//! Windows host: shares this PC's screen with a uulan viewer (Windows or Mac), speaking the
//! same protocol v2 as the Mac host (see PROTOCOL.md).
//!
//! Desktop Duplication -> D3D11 video processor (NV12) -> hardware MFT encoder -> paced UDP,
//! with SendInput for keyboard/mouse, WASAPI loopback for sound and clipboard sync.

mod audio;
mod capture;
mod clipboard;
mod cursor;
mod desktop;
pub(crate) mod display_off;
mod displays;
mod encoder;
mod hdr;
mod input;
mod mouse;
pub(crate) use input::self_elevated;
mod nvenc;
mod places;
mod platform;
mod qsv;
mod qsv_sys;
mod power;
pub(crate) mod privacy;
mod reason;
pub(crate) mod second_screen;
pub mod service;
pub mod vdisplay;
mod worker;

use crate::proto::*;
use anyhow::Result;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use uulan_core::second_screen::{Peer, Side};

pub struct HostOptions {
    pub port: u16,
    pub password: String,
    pub max_fps: u32,
    pub max_kbps: u32,
    /// `run`: with the web viewer's page.
    pub web: bool,
}

impl Default for HostOptions {
    fn default() -> Self {
        HostOptions { port: DEFAULT_PORT, password: String::new(), max_fps: 240, max_kbps: 400_000, web: false }
    }
}

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// This process is the system host (service.rs): SYSTEM in the user's session.
static SYSTEM_MODE: AtomicBool = AtomicBool::new(false);

pub(crate) fn system_mode() -> bool {
    SYSTEM_MODE.load(Relaxed)
}

pub fn log(msg: impl AsRef<str>) {
    let line = format!("[{:10.3}] {}", crate::net::now_us() as f64 / 1e6, msg.as_ref());
    eprintln!("{line}");
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn open_log() {
    open_log_named("host.log");
}

/// The service and the system host log to %ProgramData%\uulan (SYSTEM's %APPDATA% is buried
/// in System32).
pub(crate) fn open_log_at(path: &std::path::Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::rename(path, path.with_extension("old.log"));
    if let Ok(f) = std::fs::File::create(path) {
        *LOG.lock().unwrap() = Some(f);
    }
}

fn open_log_named(name: &str) {
    if let Ok(dir) = std::env::var("APPDATA") {
        let dir = std::path::Path::new(&dir).join("uulan");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(f) = std::fs::File::create(dir.join(name)) {
            *LOG.lock().unwrap() = Some(f);
        }
    }
}

/// The host: the shared engine (crates/host-core) on this PC's adapters (platform.rs).
pub struct Server {
    core: Arc<uulan_host_core::Server>,
    web: uulan_web::Switch,
}

/// The current session for the UI: "{ip} · {w}×{h} · {display}".
fn peer(s: &uulan_host_core::Status) -> Peer {
    Peer { text: format!("{} · {}×{} · {}", s.peer, s.size.0, s.size.1, s.display), second_screen: s.second_screen.clone() }
}

impl Server {
    /// Takes effect for the next connection.
    pub fn set_password(&self, pw: &str) {
        self.core.set_password(pw);
    }

    pub fn set_on_status(&self, f: Box<dyn Fn(Option<Peer>) + Send>) {
        let f = Mutex::new(f);
        self.core.set_on_status(move |s| (f.lock().unwrap())(s.as_ref().map(peer)));
    }

    /// Moves the second screen there is now, if any.
    pub fn move_second_screen(&self, side: Side) {
        self.core.move_second_screen(side);
    }

    /// Off: the web viewer's page too (`set_web` again once it is on).
    pub fn set_enabled(&self, on: bool) {
        if !on {
            self.web.off();
        }
        self.core.set_enabled(on);
    }

    /// The web viewer's page: its port. `dir`: where its certificate is kept.
    pub fn set_web(&self, on: bool, dir: &std::path::Path) -> Result<Option<u16>> {
        self.web.set(&self.core, on, dir)
    }

    /// Takes new connections or not (refused ones are told `why_off`); the current session, if
    /// any, goes on.
    pub fn set_accepting(&self, on: bool, why_off: &'static str) {
        self.core.set_accepting(on, why_off);
    }

    /// Disconnects the current viewer (from the host's UI).
    pub fn disconnect(&self) {
        self.core.disconnect();
    }
}

/// Where files from the viewer go: the folder chosen in the settings, else the Downloads folder
/// of the user at this PC (the system host: of the signed-in user; at the sign-in screen, the
/// public Downloads).
pub(crate) fn user_save_dir() -> std::path::PathBuf {
    if !system_mode() {
        return crate::win::shell::save_dir();
    }
    match service::user_token() {
        Some(t) => service::user_config()
            // The system host may write anywhere, the user whose setting this is may not: only a
            // folder they can write to themselves. Then once more as this process (their network
            // drives aren't there for it).
            .filter(|c| !c.save_dir.trim().is_empty())
            .and_then(|c| {
                let dir = {
                    let user = t.impersonate().ok()?;
                    let dir = crate::files::chosen_dir(&c);
                    drop(user);
                    dir
                };
                let dir = dir.filter(|d| crate::files::check_save_dir(d).is_ok());
                if dir.is_none() {
                    log(format!("received files go to Downloads: can't use {}", c.save_dir));
                }
                dir
            })
            .unwrap_or_else(|| crate::win::shell::downloads(Some(t.0))),
        None => std::env::var_os("PUBLIC").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Users\\Public".into()).join("Downloads"),
    }
}

/// Where files the viewer pastes are staged: the signed-in user's temp folder (Explorer, running
/// as that user, copies them from there).
pub(crate) fn user_stage() -> std::path::PathBuf {
    let temp = if !system_mode() {
        crate::win::shell::user_temp(None)
    } else {
        match service::user_token() {
            Some(t) => crate::win::shell::user_temp(Some(t.0)),
            None => std::env::var_os("PUBLIC").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Users\\Public".into()),
        }
    };
    crate::files::stage_root(&temp)
}

/// What the viewer may browse on this PC: the signed-in user's folders and the drives, read as
/// that user (the system host impersonates them; at the sign-in screen, nothing).
pub(crate) fn browse() -> std::sync::Arc<crate::files::Browse> {
    std::sync::Arc::new(crate::files::Browse {
        places: Box::new(|| match system_mode() {
            false => crate::win::shell::browse_places(None),
            true => service::user_token().map(|t| crate::win::shell::browse_places(Some(t.0))).unwrap_or_default(),
        }),
        access: Box::new(as_user),
    })
}

/// This thread reads files as the signed-in user while the result lives (the app's own host is
/// that user already). Err: what to tell the viewer.
pub(crate) fn as_user() -> Result<Box<dyn std::any::Any>, String> {
    if !system_mode() {
        return Ok(Box::new(()));
    }
    let t = service::user_token().ok_or("对方电脑还没有用户登录，不能读取文件")?;
    let user = t.impersonate().map_err(|e| format!("无法以登录用户的身份读取文件：{e}"))?;
    Ok(Box::new(user))
}

/// Shows a received file in Explorer, on this PC's screen (the viewer sees it there).
pub(crate) fn reveal(p: &std::path::Path) {
    if !system_mode() {
        return crate::win::shell::reveal(p);
    }
    // Explorer as the signed-in user, not as SYSTEM.
    if let Err(e) = service::run_as_user(&crate::win::shell::reveal_command(p)) {
        log(format!("can't show {} in Explorer: {e:#}", p.display()));
    }
}

/// The files on the clipboard. Windows doesn't show a SYSTEM process that files were copied
/// (only text and pictures; acting as the user doesn't help), so the system host has a process
/// of the signed-in user read them.
fn read_copied_files(patience: std::time::Duration) -> Result<Vec<std::path::PathBuf>, crate::win::shell::ClipRead> {
    use crate::win::shell::{read_clipboard_files, ClipRead};
    if !system_mode() {
        return read_clipboard_files(patience);
    }
    let ms = patience.as_millis().to_string();
    match service::output_as_user(&[CLIP_FILES_ARG, &ms], patience + std::time::Duration::from_secs(3)) {
        Ok(out) => ClipRead::parse(&out),
        Err(e) => {
            log(format!("clipboard: can't ask for the copied files as the signed-in user: {e:#}"));
            // At least what this process is shown.
            read_clipboard_files(patience)
        }
    }
}

/// `uulan.exe --clipboard-files <patience ms>`: prints the files on the clipboard
/// (read_copied_files).
pub const CLIP_FILES_ARG: &str = "--clipboard-files";

pub fn print_clipboard_files(args: &[String]) {
    use std::io::Write;
    let ms = args.first().and_then(|a| a.parse().ok()).unwrap_or(0).min(5000);
    let r = crate::win::shell::read_clipboard_files(std::time::Duration::from_millis(ms));
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&crate::win::shell::ClipRead::print(&r)).and_then(|()| out.flush());
}

/// The clipboard changed: the files copied, if it was files.
fn newly_copied_files() -> Vec<std::path::PathBuf> {
    use crate::win::clipboard::{has_files, has_ole_data, has_text};
    // As SYSTEM, files look like an OLE copy of nothing in particular, or like nothing: only then
    // is it worth a process.
    let maybe = if system_mode() { has_ole_data() || !has_text() } else { has_files() };
    if !maybe {
        return Vec::new();
    }
    read_copied_files(std::time::Duration::from_millis(50)).unwrap_or_default()
}

/// Files and folders copied in Explorer, for 接收对方复制的文件 (waits up to a second while
/// another program has the clipboard open). Err: what to tell the viewer.
pub(crate) fn copied_files() -> Result<Vec<std::path::PathBuf>, String> {
    use crate::win::shell::ClipRead;
    read_copied_files(std::time::Duration::from_secs(1)).map_err(|e| {
        log(format!("file pull: no files taken off the clipboard: {e:?}"));
        match e {
            // What the viewer itself copied last, offered here as virtual files.
            ClipRead::NotOnDisk if crate::win::clipfiles::is_our_seq(crate::win::clipboard::sequence()) => {
                "对方剪贴板里现在是你这台电脑刚复制的文件：要传给对方，直接在对方电脑里按 Ctrl+V 粘贴；要接收对方的文件，先在对方电脑里选中它按 Ctrl+C".into()
            }
            ClipRead::NoFiles => "对方电脑的剪贴板里没有文件：先在那台电脑上选中文件，按 Ctrl+C 复制".into(),
            ClipRead::NotOnDisk => {
                "对方复制的不是磁盘上的文件（比如压缩包里或手机里的文件）：先在那台电脑上把它们粘贴到某个文件夹，再从那里复制".into()
            }
            ClipRead::Busy => "对方电脑的剪贴板正被其他程序占用，请稍后再试".into(),
            ClipRead::Unreadable(e) => {
                format!("读不到对方电脑剪贴板里的文件（错误 0x{:08X}）：请在那台电脑上重新复制一次再试", e.code().0)
            }
        }
    })
}

/// Grants SYSTEM / Administrators / interactive desktop users local COM access so Explorer in
/// the user's session can read virtual clipboard `IDataObject` / `IStream` served by `--system-host`.
fn ensure_com_security() {
    use std::sync::Once;
    use windows::Win32::Security::{
        AddAccessAllowedAce, CreateWellKnownSid, InitializeAcl, InitializeSecurityDescriptor,
        SetSecurityDescriptorDacl, SetSecurityDescriptorGroup, SetSecurityDescriptorOwner,
        WinBuiltinAdministratorsSid, WinInteractiveSid, WinLocalSystemSid, ACE_REVISION, ACL,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR,
    };
    use windows::Win32::System::Com::{
        CoIncrementMTAUsage, CoInitializeEx, CoInitializeSecurity, CoUninitialize, COINIT_MULTITHREADED, EOAC_NONE,
        RPC_C_AUTHN_LEVEL_CONNECT, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    const ACL_REV: ACE_REVISION = ACE_REVISION(2);
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const COM_RIGHTS_EXECUTE_LOCAL: u32 = 0x1 | 0x2;
    static ONCE: Once = Once::new();
    // Only the system host needs it (Explorer runs as another account). On a thread of its own:
    // CoInitializeSecurity needs COM started on the calling thread (it failed with
    // CO_E_NOTINITIALIZED from the main thread), and the main thread may want another apartment.
    if !system_mode() {
        return;
    }
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("com-security".into()).spawn(set_com_security).map(|t| t.join());
    });
    unsafe fn set_com_security_inner() {
        let well_known = |kind| -> Option<Vec<u8>> {
            let mut len = 68u32;
            let mut buf = vec![0u8; len as usize];
            if CreateWellKnownSid(kind, None, PSID(buf.as_mut_ptr() as *mut _), &mut len).is_ok() {
                buf.truncate(len as usize);
                Some(buf)
            } else {
                None
            }
        };
        let (Some(sys_sid), Some(adm_sid), Some(int_sid)) = (
            well_known(WinLocalSystemSid),
            well_known(WinBuiltinAdministratorsSid),
            well_known(WinInteractiveSid),
        ) else {
            return;
        };
        let mut acl_buf = [0u8; 256];
        let acl = acl_buf.as_mut_ptr() as *mut ACL;
        if InitializeAcl(acl, acl_buf.len() as u32, ACL_REV).is_err() {
            return;
        }
        for sid in [&sys_sid, &adm_sid, &int_sid] {
            if AddAccessAllowedAce(acl, ACL_REV, COM_RIGHTS_EXECUTE_LOCAL, PSID(sid.as_ptr() as *mut _)).is_err() {
                return;
            }
        }
        let mut sd = SECURITY_DESCRIPTOR::default();
        let psd = PSECURITY_DESCRIPTOR(&mut sd as *mut _ as *mut _);
        if InitializeSecurityDescriptor(psd, SECURITY_DESCRIPTOR_REVISION).is_err()
            || SetSecurityDescriptorOwner(psd, PSID(sys_sid.as_ptr() as *mut _), false).is_err()
            || SetSecurityDescriptorGroup(psd, PSID(sys_sid.as_ptr() as *mut _), false).is_err()
            || SetSecurityDescriptorDacl(psd, true, Some(acl), false).is_err()
        {
            return;
        }
        let hr = CoInitializeSecurity(
            psd,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_CONNECT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );
        match hr {
            Ok(()) => log("com security: Explorer in the user's session may read offered files"),
            Err(e) => log(format!("com security: {e}")),
        }
    }
    fn set_com_security() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            // Keeps the multithreaded apartment, and with it these settings, for the process's
            // life after this thread is gone.
            let _ = CoIncrementMTAUsage();
            set_com_security_inner();
            CoUninitialize();
        }
    }
}

fn process_setup() {
    unsafe {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        // Physical pixels everywhere (capture, cursor, SendInput).
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        windows::Win32::Media::timeBeginPeriod(1);
    }
    ensure_com_security();
}

/// Starts the host (UDP, discovery, TCP accept loop) and returns once it is listening.
pub fn start(opts: HostOptions) -> Result<Arc<Server>> {
    process_setup();
    if LOG.lock().unwrap().is_none() {
        open_log();
    }
    // A host that died with the privacy screen up left the pointer hidden for the whole session.
    privacy::show_pointer();
    // Staged by a session that did not end cleanly.
    crate::files::clean_stage(&user_stage());
    crate::files::clean_clip_images();
    uulan_host_core::set_log(|line| log(line));
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into());
    let core = uulan_host_core::Server::start(
        Arc::new(platform::WinHost { name }),
        uulan_host_core::Options {
            port: opts.port,
            password: opts.password.clone(),
            max_fps: opts.max_fps,
            max_kbps: opts.max_kbps,
            // Every 500 ms interval and change, next to host.log (for tuning; 20 MiB × 3 at most).
            telemetry_log: std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("uulan").join("telemetry.jsonl")),
            second_screens: second_screen::places_file(),
            ..Default::default()
        },
    )?;
    let server = Arc::new(Server { core, web: Default::default() });
    let ds = displays::all();
    log(format!(
        "displays: {}",
        ds.iter().map(|d| format!("{} {}×{} [{}]", d.name, d.width(), d.height(), d.adapter)).collect::<Vec<_>>().join(", ")
    ));
    Ok(server)
}

/// Command-line host: runs until the process is killed.
pub fn run(opts: HostOptions) -> Result<()> {
    let web = opts.web;
    let server = start(opts)?;
    let dir = crate::config::data_dir().unwrap_or_else(std::env::temp_dir);
    if let Some(p) = server.set_web(web, &dir)? {
        eprintln!("web viewer: https://<this computer's address>:{p}/");
    }
    loop {
        std::thread::park();
    }
}

/// --host-switch-test [rounds] [ms]: what switching displays does to the pipeline, without a
/// viewer. Alternates between the displays; each round opens the capture and an encoder (odd
/// rounds a second, smaller one, like a window-sized stream), keeps the encoder busy for `ms`
/// and closes everything, logging the times to %APPDATA%\uulan\switch-test.log (not
/// host.log: a running host is writing that one).
pub fn switch_test(rounds: u32, ms: u64) {
    use std::sync::atomic::{AtomicU32, AtomicU64};
    use std::time::{Duration, Instant};
    process_setup();
    open_log_named("switch-test.log");
    let _com = crate::win::ComGuard::init();
    let _mf = crate::win::MfGuard::startup();
    let ds = displays::all();
    if ds.is_empty() {
        return log("no displays");
    }
    let out_frames = Arc::new(AtomicU64::new(0));
    let round = |i: u32| -> Result<()> {
        let d = &ds[i as usize % ds.len()];
        let t0 = Instant::now();
        let mut cap = capture::Capture::new(d)?;
        let cap_ms = t0.elapsed().as_millis();
        let mut sizes = vec![cap.native];
        if i % 2 == 1 {
            sizes.push(((cap.native.0 * 4 / 5) & !1, (cap.native.1 * 4 / 5) & !1));
        }
        for size in sizes {
            let n = out_frames.clone();
            let out: encoder::Output = Arc::new(move |_e| {
                n.fetch_add(1, Relaxed);
            });
            let before = out_frames.load(Relaxed);
            let t1 = Instant::now();
            let enc = encoder::Encoder::new(
                &cap.device,
                cap.vendor,
                size.0,
                size.1,
                144,
                50_000,
                true,
                false,
                cap.software,
                Arc::new(AtomicU32::new(1)),
                out,
                Arc::new(encoder::EncStats::default()),
            )?;
            let enc_ms = t1.elapsed().as_millis();
            let end = Instant::now() + Duration::from_millis(ms);
            let mut submitted = 0u32;
            while Instant::now() < end {
                let fresh = cap.acquire(4)?;
                // A still screen gives no new images: re-send the last one, so frames are always
                // in flight when the encoder is closed (the case that crashed).
                let t = fresh.or_else(|| cap.has_image().then(crate::net::now_us));
                if let Some(t) = t {
                    if enc.wait_ready(Duration::from_millis(4)) {
                        if enc.software {
                            enc.submit_nv12(cap.convert_cpu(size.0, size.1)?, t)?;
                        } else {
                            let tex = cap.convert(size.0, size.1, false)?;
                            enc.submit(&tex, t)?;
                        }
                        submitted += 1;
                    }
                }
            }
            let t2 = Instant::now();
            drop(enc);
            log(format!(
                "round {i}: {} {}x{}: capture {cap_ms} ms ({}), encoder {enc_ms} ms, {submitted} in / {} out, close {} ms",
                d.name,
                size.0,
                size.1,
                cap.setup,
                out_frames.load(Relaxed) - before,
                t2.elapsed().as_millis()
            ));
        }
        let t3 = Instant::now();
        drop(cap);
        let ms = t3.elapsed().as_millis();
        if ms > 20 {
            log(format!("round {i}: capture closed in {ms} ms"));
        }
        Ok(())
    };
    let t = Instant::now();
    for i in 0..rounds {
        if let Err(e) = round(i) {
            log(format!("round {i} FAILED: {e:#}"));
        }
    }
    log(format!("done: {rounds} rounds in {:.1} s", t.elapsed().as_secs_f64()));
}

/// --host-probe: what this PC can capture and encode.
pub fn probe() {
    process_setup();
    open_log();
    let _com = crate::win::ComGuard::init();
    let _mf = crate::win::MfGuard::startup();
    for d in displays::all() {
        log(format!(
            "display {} \"{}\" {} {}×{} at ({},{}){} on {} (vendor {:04X})",
            d.id,
            d.name,
            d.device,
            d.width(),
            d.height(),
            d.rect.left,
            d.rect.top,
            if d.main { " main" } else { "" },
            d.adapter,
            d.vendor
        ));
        match capture::Capture::new(&d) {
            Ok(c) => log(format!(
                "    capture ok on {} native {}×{}, AYUV (4:4:4) conversion {}",
                c.adapter,
                c.native.0,
                c.native.1,
                c.can_output(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_AYUV, c.native)
            )),
            Err(e) => log(format!("    capture FAILED: {e:#}")),
        }
    }
    for e in encoder::describe() {
        log(format!("encoder {e}"));
    }
    log(format!("viewer HEVC 4:4:4: {}", crate::win::d3d11va::describe_444()));
}

/// For 导出日志 (crates/ui logs.rs): the Windows version, how the host runs, the graphics
/// adapters with their monitors, and the hardware video encoders. Cheap enough to run while
/// hosting: nothing is captured or encoded.
pub fn system_report() -> String {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    let _com = crate::win::ComGuard::init();
    let _mf = crate::win::MfGuard::startup();
    let mut s = format!("Windows：{}\n", windows_version());
    s += &format!(
        "系统服务：{}；本程序以管理员身份运行：{}\n",
        match service::state() {
            None => "没装".to_string(),
            Some(windows::Win32::System::Services::SERVICE_RUNNING) => "在运行".to_string(),
            Some(st) => format!("装了但没在运行（状态 {}）", st.0),
        },
        if self_elevated() { "是" } else { "否" }
    );
    s += &format!("虚拟显示器：{}\n", match vdisplay::status() {
        vdisplay::Status::Ready => "驱动已装".to_string(),
        vdisplay::Status::Borrowed => "借用别的程序装的".to_string(),
        vdisplay::Status::Missing(why) => why,
    });
    s += "\n显卡：\n";
    let mut any = false;
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            for a in 0.. {
                let Ok(ad) = f.EnumAdapters1(a) else { break };
                let Ok(d) = ad.GetDesc1() else { continue };
                any = true;
                let name = String::from_utf16_lossy(&d.Description);
                s += &format!(
                    "  {} (VEN_{:04X} DEV_{:04X}, 显存 {} MB{})\n",
                    name.trim_end_matches('\0'),
                    d.VendorId,
                    d.DeviceId,
                    d.DedicatedVideoMemory >> 20,
                    if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { "，软件渲染" } else { "" }
                );
                for o in 0.. {
                    let Ok(out) = ad.EnumOutputs(o) else { break };
                    let Ok(od) = out.GetDesc() else { continue };
                    let r = od.DesktopCoordinates;
                    s += &format!(
                        "    {} {}×{} at ({},{}){}\n",
                        String::from_utf16_lossy(&od.DeviceName).trim_end_matches('\0'),
                        r.right - r.left,
                        r.bottom - r.top,
                        r.left,
                        r.top,
                        if od.AttachedToDesktop.as_bool() { "" } else { "（未接入桌面）" }
                    );
                }
            }
        }
    }
    if !any {
        s += "  （一个都没找到）\n";
    }
    s += "\n可被控的显示器：\n";
    let all = displays::all();
    if all.is_empty() {
        s += "  （没有）\n";
    }
    for d in all {
        s += &format!("  {} \"{}\" {}×{}{} 在 {}\n", d.id, d.name, d.width(), d.height(), if d.main { " 主屏" } else { "" }, d.adapter);
    }
    s += "\nWindows 认出的显示器：\n";
    for d in displays::describe() {
        s += &format!("  {d}\n");
    }
    s += "\n硬件视频编码器：\n";
    let encoders = encoder::describe();
    if encoders.is_empty() {
        s += "  （没有）\n";
    }
    for e in encoders {
        s += &format!("  {e}\n");
    }
    s
}

/// "Windows 10 Pro 22H2 (build 19045.5131)" from the registry (ProductName still says
/// Windows 10 on Windows 11: the build number tells, 22000 and up).
fn windows_version() -> String {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
    const KEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let text = |name: PCWSTR| unsafe {
        let mut buf = [0u16; 128];
        let mut n = (buf.len() * 2) as u32;
        RegGetValueW(HKEY_LOCAL_MACHINE, KEY, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut n))
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]))
            .unwrap_or_default()
    };
    let ubr = unsafe {
        let mut v = 0u32;
        let mut n = 4u32;
        RegGetValueW(HKEY_LOCAL_MACHINE, KEY, w!("UBR"), RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut n))
            .ok()
            .map(|_| v)
    };
    format!(
        "{} {} (build {}{})",
        text(w!("ProductName")),
        text(w!("DisplayVersion")),
        text(w!("CurrentBuildNumber")),
        ubr.map(|u| format!(".{u}")).unwrap_or_default()
    )
}

