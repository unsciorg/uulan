//! Service mode: the lock screen, the sign-in screen and UAC prompts can be seen and used from
//! the viewer.
//!
//! Those are on the secure ("Winlogon") desktop, which a process of the signed-in user can't
//! capture or send input to: the viewer saw a frozen or black picture and could not unlock. A
//! SYSTEM process in the user's session can, so:
//!
//!   uulan.exe --install-service    (as administrator) copies uulan.exe to the setup program's
//!                                  folder, else %ProgramFiles%\uulan (unless it runs from there:
//!                                  installer/uulan.nsi installs it there) and registers
//!                                  the auto-start service "uulan" (LocalSystem); again to update it
//!   uulan.exe --uninstall-service
//!   uulan.exe --service            the service: keeps one system host running in the session
//!                                  at the console, restarts it when it exits or the session
//!                                  changes (sign-out, switch user)
//!   uulan.exe --system-host        the host as SYSTEM in that session (desktop.rs makes its
//!                                  capture / input / cursor threads follow the input desktop)
//!
//! The system host takes port, password and 允许被控 from the console user's config.json (what
//! the app's 本机 page saves; cached in %ProgramData%\uulan for the sign-in screen, readable by
//! SYSTEM and administrators only). It reports to the app through service-status.json next to
//! that config, and takes "disconnect" from a service-cmd file there. The app doesn't open its
//! own host while the service runs.
//!
//! Once someone is signed in, the system host takes connections only while the app runs, as on
//! a Mac: quitting uulan (or ending it in Task Manager) ends the session and the PC can't be
//! controlled until uulan is opened again. Nobody signed in (the sign-in screen after a restart)
//! or within APP_GRACE of signing in (the app is starting with Windows), it does without.

use super::{log, HostOptions, Server};
use crate::config::{Config, HostConfig};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uulan_core::second_screen::{Peer, Side};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_CALL_NOT_IMPLEMENTED, HANDLE, NO_ERROR, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId, TokenUIAccess,
    TOKEN_ACCESS_MASK, TOKEN_ALL_ACCESS,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, GetProcessId, OpenEventW,
    OpenProcessToken, SetEvent, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, EVENT_MODIFY_STATE, PROCESS_INFORMATION, STARTUPINFOW,
};

pub const NAME: PCWSTR = w!("uulan");
const DISPLAY_NAME: PCWSTR = w!("uulan 被控服务");
const NO_SESSION: u32 = 0xFFFF_FFFF;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// %ProgramData%\uulan: the service's logs and the cached host settings.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\ProgramData"));
    base.join("uulan")
}

/// Where --install-service puts the exe the service runs: the folder the setup program installed
/// to, else %ProgramFiles%\uulan.
pub fn installed_exe() -> PathBuf {
    setup_dir()
        .unwrap_or_else(|| {
            let base =
                std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Program Files"));
            base.join("uulan")
        })
        .join("uulan.exe")
}

/// The setup program's folder (installer/uulan.nsi; the user may choose it): InstallLocation of
/// its uninstall entry, which every version of the setup writes, while its uninstall.exe is there.
pub fn setup_dir() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let mut buf = [0u16; 1024];
    let mut n = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\uulan"),
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut n),
        )
        .ok()
        .ok()?;
    }
    let dir = PathBuf::from(String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]));
    (dir.is_absolute() && dir.join("uninstall.exe").exists()).then_some(dir)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

/// The exe the registered service runs (its binary path, without --service).
fn service_exe(svc: &Sc) -> Option<PathBuf> {
    unsafe {
        let mut need = 0u32;
        let _ = QueryServiceConfigW(svc.0, None, 0, &mut need);
        if need == 0 {
            return None;
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let cfg = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        QueryServiceConfigW(svc.0, Some(cfg), need, &mut need).ok()?;
        let line = (*cfg).lpBinaryPathName.to_string().ok()?;
        let path = match line.strip_prefix('"') {
            Some(rest) => rest.split('"').next()?,
            None => line.split(' ').next()?,
        };
        Some(PathBuf::from(path))
    }
}

/// The service ran a copy in another folder: %ProgramFiles%\uulan, made by a portable exe's
/// --install-service, before uulan was installed elsewhere. Removed (exe, driver files, the folder
/// if that leaves it empty) once the service runs the new one. Not a setup program's folder (it
/// has uninstall.exe): the setup removes that itself when it moves uulan.
fn remove_old_copy(old: &Path, current: &Path) {
    let (Some(dir), Some(cur)) = (old.parent(), current.parent()) else { return };
    let ours = old.file_name().is_some_and(|n| n.eq_ignore_ascii_case("uulan.exe"))
        && dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("uulan"));
    if !ours || same_dir(dir, cur) || dir.join("uninstall.exe").exists() {
        return;
    }
    let _ = std::fs::remove_file(old);
    let _ = std::fs::remove_dir_all(dir.join("vdd"));
    let _ = std::fs::remove_dir(dir);
}

// ---- service control manager ------------------------------------------------------

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn open(scm_access: u32, access: u32) -> Option<(Sc, Sc)> {
    unsafe {
        let scm = Sc(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), scm_access).ok()?);
        let svc = Sc(OpenServiceW(scm.0, NAME, access).ok()?);
        Some((scm, svc))
    }
}

fn query(svc: &Sc) -> Option<SERVICE_STATUS_CURRENT_STATE> {
    let mut st = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(svc.0, &mut st).ok()? };
    Some(st.dwCurrentState)
}

/// None: not installed.
pub fn state() -> Option<SERVICE_STATUS_CURRENT_STATE> {
    let (_scm, svc) = open(SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS)?;
    query(&svc)
}

pub fn running() -> bool {
    state() == Some(SERVICE_RUNNING)
}

/// Stops the service if it runs (the setup program, before it replaces the exe). A stop, not a
/// failure, so the failure actions don't start it again.
pub fn stop() {
    if let Some((_scm, svc)) = open(SC_MANAGER_CONNECT, SERVICE_STOP | SERVICE_QUERY_STATUS) {
        stop_service(&svc);
    }
}

/// Installed by the setup program: the files in its folder are its to remove.
fn setup_installed() -> bool {
    installed_exe().with_file_name("uninstall.exe").exists()
}

/// The installed copy is this build (same size and modification time: install copies it).
pub fn up_to_date() -> bool {
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
    match std::env::current_exe() {
        Ok(me) => id(&me).is_some() && id(&me) == id(&installed_exe()),
        Err(_) => false,
    }
}

fn wait_for(svc: &Sc, want: SERVICE_STATUS_CURRENT_STATE, d: Duration) -> bool {
    let end = Instant::now() + d;
    loop {
        if query(svc) == Some(want) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn stop_service(svc: &Sc) {
    if query(svc).is_some_and(|s| s != SERVICE_STOPPED) {
        let mut st = SERVICE_STATUS::default();
        unsafe {
            let _ = ControlService(svc.0, SERVICE_CONTROL_STOP, &mut st);
        }
        if !wait_for(svc, SERVICE_STOPPED, Duration::from_secs(15)) {
            crate::setup::log_line(true, "系统服务 15 秒内没有停下来");
        }
    }
}

/// SYSTEM and Administrators only (the cached settings hold the host password).
fn protect(dir: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::fs::create_dir_all(dir);
    let _ = std::process::Command::new("icacls")
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F", "/q"])
        .creation_flags(CREATE_NO_WINDOW.0)
        // Not into the setup program's details list: its text is in the OEM code page.
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

const FIREWALL_RULE: &str = "uulan 被控服务";

/// A process in the background gets no firewall prompt: allow the installed exe in (private and
/// domain networks, like the prompt's default; not public ones).
fn firewall(add: bool) {
    use std::os::windows::process::CommandExt;
    let netsh = |args: Vec<String>| {
        let _ = std::process::Command::new("netsh")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    };
    let base = |verb: &str| vec!["advfirewall".into(), "firewall".into(), verb.into(), "rule".into(), format!("name={FIREWALL_RULE}")];
    netsh(base("delete"));
    if add {
        let mut a = base("add");
        a.extend([
            "dir=in".into(),
            "action=allow".into(),
            format!("program={}", installed_exe().display()),
            "enable=yes".into(),
            "profile=private,domain".into(),
        ]);
        netsh(a);
    }
}

/// --install-service (as administrator): copies this exe to installed_exe's folder, (re)registers
/// the service and starts it.
pub fn install() -> Result<()> {
    unsafe {
        let scm = Sc(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)
            .context("需要以管理员身份运行 (run as administrator)")?);
        let existing = OpenServiceW(scm.0, NAME, SERVICE_ALL_ACCESS).ok().map(Sc);
        // The copy the service ran so far, maybe in another folder (see remove_old_copy).
        let previous = existing.as_ref().and_then(service_exe);
        if let Some(s) = &existing {
            stop_service(s);
        }
        let target = installed_exe();
        let me = std::env::current_exe()?;
        let same = me.canonicalize().ok() == target.canonicalize().ok();
        if !same {
            std::fs::create_dir_all(target.parent().unwrap())?;
            // The old system host may take a moment to exit after the service stopped.
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                match std::fs::copy(&me, &target) {
                    Ok(_) => break,
                    Err(e) if Instant::now() < end => {
                        let _ = e;
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    Err(e) => bail!("无法复制到 {}：{e}", target.display()),
                }
            }
        }
        let bin = wide(&format!("\"{}\" --service", target.display()));
        let svc = match existing {
            Some(s) => {
                ChangeServiceConfigW(
                    s.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    DISPLAY_NAME,
                )?;
                s
            }
            None => Sc(CreateServiceW(
                scm.0,
                NAME,
                DISPLAY_NAME,
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(), // LocalSystem
                PCWSTR::null(),
            )?),
        };
        let mut desc = wide("让 uulan 的控制端也能看到并操作锁屏、登录界面和 UAC 管理员授权弹窗。");
        let d = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(desc.as_mut_ptr()) };
        let _ = ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, Some(&d as *const _ as *const _));
        let mut actions = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 2000 }; 3];
        let fa = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        let _ = ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some(&fa as *const _ as *const _));
        protect(&data_dir());
        firewall(true);
        // The virtual monitor for when this PC has none (vdisplay.rs): not having it is no reason
        // to fail the service.
        let old_vdd = previous.as_deref().and_then(Path::parent).map(|d| d.join("vdd"));
        let vdd = super::vdisplay::install(&me.parent().unwrap().join("vdd"), old_vdd.as_deref());
        super::vdisplay::remember_install(&vdd);
        if let Err(e) = vdd {
            crate::setup::log_line(true, &format!("虚拟显示器没有装上（熄屏、超级屏用不了，没有显示器时连不上）：{e:#}"));
        }
        StartServiceW(svc.0, None).context("无法启动服务")?;
        if !wait_for(&svc, SERVICE_RUNNING, Duration::from_secs(10)) {
            bail!("服务没有在 10 秒内启动，见 {}", data_dir().join("service.log").display());
        }
        if let Some(old) = &previous {
            remove_old_copy(old, &target);
        }
        Ok(())
    }
}

/// --uninstall-service (as administrator).
pub fn uninstall() -> Result<()> {
    let (_scm, svc) = open(SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS).ok_or_else(|| anyhow!("服务没有安装，或需要以管理员身份运行"))?;
    let previous = service_exe(&svc);
    stop_service(&svc);
    unsafe { DeleteService(svc.0)? };
    firewall(false);
    let old_vdd = previous.as_deref().and_then(Path::parent).map(|d| d.join("vdd"));
    super::vdisplay::cleanup();
    super::vdisplay::uninstall(old_vdd.as_deref());
    super::display_off::recover();
    super::privacy::show_pointer();
    if !setup_installed() {
        let _ = std::fs::remove_dir_all(super::vdisplay::dir());
        let _ = std::fs::remove_file(installed_exe());
        let _ = std::fs::remove_dir(installed_exe().parent().unwrap());
    }
    if let Some(old) = &previous {
        remove_old_copy(old, &installed_exe());
    }
    Ok(())
}

/// The app's "安装服务" button: --install-service through a UAC prompt. True when it worked.
pub fn install_elevated() -> bool {
    run_elevated("--install-service") == Some(0)
}

/// This exe with `params` through a UAC prompt: its exit code, None when declined (or it could
/// not start or did not finish within a minute).
pub fn run_elevated(params: &str) -> Option<u32> {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let me = std::env::current_exe().ok()?;
    let file = wide(&me.display().to_string());
    let params = wide(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut info).is_err() || info.hProcess.is_invalid() {
            return None; // declined at the UAC prompt
        }
        let done = WaitForSingleObject(info.hProcess, 60_000) == WAIT_OBJECT_0;
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        done.then_some(code)
    }
}

// ---- the service ------------------------------------------------------------------

static STATUS: AtomicIsize = AtomicIsize::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

/// --service: run by the service control manager.
pub fn run_service() -> Result<()> {
    let mut name = wide("uulan");
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .context("--service is started by Windows (install it with --install-service)")
}

fn report(state: SERVICE_STATUS_CURRENT_STATE, wait_hint: u32) {
    let h = STATUS.load(Relaxed);
    if h == 0 {
        return;
    }
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint,
    };
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(h as *mut _), &st);
    }
}

unsafe extern "system" fn handler(ctl: u32, _ty: u32, _data: *mut core::ffi::c_void, _ctx: *mut core::ffi::c_void) -> u32 {
    match ctl {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.store(true, Relaxed);
            report(SERVICE_STOP_PENDING, 8000);
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let Ok(h) = RegisterServiceCtrlHandlerExW(NAME, Some(handler), None) else { return };
    STATUS.store(h.0 as isize, Relaxed);
    super::open_log_at(&data_dir().join("service.log"));
    report(SERVICE_RUNNING, 0);
    supervise();
    report(SERVICE_STOPPED, 0);
}

/// Signals the child `--system-host` to stop gracefully, falling back to `TerminateProcess`
/// only if it fails to exit within 5 seconds.
unsafe fn stop_child(p: HANDLE) {
    let pid = GetProcessId(p);
    let mut signaled = false;
    if pid != 0 {
        let name = wide(&format!("Global\\uulan-system-host-stop-{pid}"));
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) {
            signaled = SetEvent(ev).is_ok();
            let _ = CloseHandle(ev);
        }
    }
    if signaled && WaitForSingleObject(p, 5000) == WAIT_OBJECT_0 {
        return;
    }
    let _ = TerminateProcess(p, 0);
    WaitForSingleObject(p, 3000);
}

/// Keeps one system host in the console session.
fn supervise() {
    log(format!("service started ({})", std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()));
    let mut child: Option<(HANDLE, u32, Instant)> = None;
    let mut next_start = Instant::now();
    let mut quick_exits = 0u32;
    while !STOP.load(Relaxed) {
        let sid = unsafe { WTSGetActiveConsoleSessionId() };
        if let Some((p, s, started)) = child {
            let exited = unsafe { WaitForSingleObject(p, 0) } == WAIT_OBJECT_0;
            if exited || s != sid {
                unsafe {
                    if exited {
                        let mut code = 0u32;
                        let _ = GetExitCodeProcess(p, &mut code);
                        log(format!("system host exited (code {code:#x})"));
                        // Crashing at once again and again (port taken, …): back off.
                        if started.elapsed() < Duration::from_secs(10) {
                            quick_exits += 1;
                            next_start = Instant::now() + Duration::from_secs((1u64 << quick_exits.min(5)).min(30));
                        } else {
                            quick_exits = 0;
                        }
                    } else {
                        log(format!("console session {s} -> {sid}: restarting the system host"));
                        stop_child(p);
                    }
                    let _ = CloseHandle(p);
                }
                child = None;
            }
        }
        if child.is_none() && sid != NO_SESSION && Instant::now() >= next_start {
            match unsafe { spawn_system_host(sid) } {
                Ok(p) => {
                    log(format!("system host started in session {sid}"));
                    child = Some((p, sid, Instant::now()));
                }
                Err(e) => {
                    log(format!("can't start the system host in session {sid}: {e:#}"));
                    next_start = Instant::now() + Duration::from_secs(5);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Some((p, _, _)) = child {
        unsafe {
            stop_child(p);
            let _ = CloseHandle(p);
        }
    }
    log("service stopped");
}

/// This exe with --system-host, as SYSTEM, in session `sid` on its default desktop.
unsafe fn spawn_system_host(sid: u32) -> Result<HANDLE> {
    let mut tok = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut tok)?;
    let mut dup = HANDLE::default();
    let r = DuplicateTokenEx(tok, TOKEN_ACCESS_MASK(0x0200_0000 /* MAXIMUM_ALLOWED */), None, SecurityImpersonation, TokenPrimary, &mut dup);
    let _ = CloseHandle(tok);
    r?;
    let r = (|| -> Result<HANDLE> {
        SetTokenInformation(dup, TokenSessionId, &sid as *const u32 as *const _, 4)?;
        // UIAccess: the privacy screen's windows go in the band of input method candidates and
        // the touch keyboard, so they can cover those (privacy.rs). SYSTEM may set it.
        let on = 1u32;
        if let Err(e) = SetTokenInformation(dup, TokenUIAccess, &on as *const u32 as *const _, 4) {
            log(format!(
                "service: no UIAccess for the system host ({e}): the privacy screen can't cover input method candidates"
            ));
        }
        let exe = std::env::current_exe()?;
        let mut cmd = wide(&format!("\"{}\" --system-host", exe.display()));
        let mut desk = wide("winsta0\\default");
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desk.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            dup,
            PCWSTR::null(),
            PWSTR(cmd.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )?;
        let _ = CloseHandle(pi.hThread);
        Ok(pi.hProcess)
    })();
    let _ = CloseHandle(dup);
    r
}

// ---- the console user -------------------------------------------------------------

/// The signed-in user at the console (None at the sign-in screen).
pub struct UserToken(pub HANDLE);

impl Drop for UserToken {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl UserToken {
    /// This thread acts as that user (files, folders) until the result is dropped.
    pub fn impersonate(&self) -> windows::core::Result<Impersonating> {
        unsafe { windows::Win32::Security::ImpersonateLoggedOnUser(self.0) }?;
        Ok(Impersonating)
    }
}

pub struct Impersonating;

impl Drop for Impersonating {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Security::RevertToSelf();
        }
    }
}

pub fn user_token() -> Option<UserToken> {
    let mut t = HANDLE::default();
    unsafe {
        let sid = WTSGetActiveConsoleSessionId();
        if sid == NO_SESSION {
            return None;
        }
        WTSQueryUserToken(sid, &mut t).ok()?;
    }
    Some(UserToken(t))
}

/// %APPDATA%\uulan of the console user: their config.json, and where the app and the system
/// host talk.
pub fn user_data_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT};
    let t = user_token()?;
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, t.0).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        Some(PathBuf::from(s?).join("uulan"))
    }
}

/// Starts `cmdline` as the console user (Explorer showing a received file).
pub fn run_as_user(cmdline: &str) -> Result<()> {
    let t = user_token().ok_or_else(|| anyhow!("nobody signed in"))?;
    unsafe {
        let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
        CreateEnvironmentBlock(&mut env, t.0, false)?;
        let mut cmd = wide(cmdline);
        let mut desk = wide("winsta0\\default");
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desk.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(
            t.0,
            PCWSTR::null(),
            PWSTR(cmd.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            Some(env),
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        let _ = DestroyEnvironmentBlock(env);
        r?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// Runs this program with `args` as the console user, without a window, and returns what it
/// prints; it is ended after `patience`.
pub fn output_as_user(args: &[&str], patience: Duration) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Threading::{
        DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, UpdateProcThreadAttribute,
        EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };
    /// Far more than any list of copied files.
    const MAX: u64 = 64 << 20;
    let t = user_token().ok_or_else(|| anyhow!("nobody signed in"))?;
    let exe = std::env::current_exe()?;
    let mut cmd = wide(&format!("\"{}\" {}", exe.display(), args.join(" ")));
    let mut desk = wide("winsta0\\default");
    unsafe {
        let (mut rd, mut wr) = (HANDLE::default(), HANDLE::default());
        CreatePipe(&mut rd, &mut wr, None, 0)?;
        // Closes the reading end on every way out.
        let rd = std::fs::File::from_raw_handle(rd.0);
        let started = (|| -> Result<PROCESS_INFORMATION> {
            SetHandleInformation(wr, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
            // Only the pipe: the user's process must not get any other handle of this one.
            let inherit = [wr];
            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), 1, 0, &mut size);
            let mut list = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
            let attrs = LPPROC_THREAD_ATTRIBUTE_LIST(list.as_mut_ptr() as *mut _);
            InitializeProcThreadAttributeList(attrs, 1, 0, &mut size)?;
            let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut pi = PROCESS_INFORMATION::default();
            let r = UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(inherit.as_ptr() as *const _),
                std::mem::size_of_val(&inherit),
                None,
                None,
            )
            .and_then(|()| CreateEnvironmentBlock(&mut env, t.0, false))
            .and_then(|()| {
                let si = STARTUPINFOEXW {
                    StartupInfo: STARTUPINFOW {
                        cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                        lpDesktop: PWSTR(desk.as_mut_ptr()),
                        dwFlags: STARTF_USESTDHANDLES,
                        hStdOutput: wr,
                        ..Default::default()
                    },
                    lpAttributeList: attrs,
                };
                let r = CreateProcessAsUserW(
                    t.0,
                    PCWSTR::null(),
                    PWSTR(cmd.as_mut_ptr()),
                    None,
                    None,
                    true,
                    CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
                    Some(env),
                    PCWSTR::null(),
                    &si.StartupInfo,
                    &mut pi,
                );
                let _ = DestroyEnvironmentBlock(env);
                r
            });
            DeleteProcThreadAttributeList(attrs);
            r?;
            Ok(pi)
        })();
        // Ours must go, or the reading never ends.
        let _ = CloseHandle(wr);
        let pi = started?;
        let _ = CloseHandle(pi.hThread);
        // Read aside: a long list fills the pipe before the process can end.
        let reader = std::thread::Builder::new().name("user-output".into()).spawn(move || {
            let mut out = Vec::new();
            rd.take(MAX).read_to_end(&mut out).map(|_| out)
        });
        let in_time = WaitForSingleObject(pi.hProcess, patience.as_millis() as u32) == WAIT_OBJECT_0;
        if !in_time {
            let _ = TerminateProcess(pi.hProcess, 1);
        }
        let _ = CloseHandle(pi.hProcess);
        let out = reader?.join().map_err(|_| anyhow!("reading its output"))?;
        if !in_time {
            bail!("no answer within {} ms", patience.as_millis());
        }
        Ok(out?)
    }
}

// ---- the system host --------------------------------------------------------------

fn cache_path() -> PathBuf {
    data_dir().join("host.json")
}

/// The console user's config.json.
pub(crate) fn user_config() -> Option<Config> {
    let b = std::fs::read(user_data_dir()?.join("config.json")).ok()?;
    serde_json::from_slice(&b).ok()
}

/// The console user's host settings; the cached ones at the sign-in screen.
fn host_config(cached: &mut Option<HostConfig>) -> HostConfig {
    let user = user_config().map(|c| c.host);
    match user {
        Some(h) => {
            let changed = cached.as_ref().is_none_or(|c| c.port != h.port || c.password != h.password || c.enabled != h.enabled || c.web != h.web);
            if changed {
                if let Ok(b) = serde_json::to_vec(&h) {
                    let _ = std::fs::write(cache_path(), b);
                }
                *cached = Some(h.clone());
            }
            h
        }
        None => {
            if cached.is_none() {
                *cached = std::fs::read(cache_path()).ok().and_then(|b| serde_json::from_slice(&b).ok());
            }
            cached.clone().unwrap_or_default()
        }
    }
}

fn effective(h: &HostConfig) -> bool {
    h.enabled && !h.password.is_empty()
}

/// After someone signs in, how long connections are taken without the app: it starts with
/// Windows a little later, and a viewer who just signed in from the sign-in screen goes on.
const APP_GRACE: Duration = Duration::from_secs(120);

/// The app runs in this session: it holds Local\uulan-app (win/instance.rs), and this process
/// is in the same session, so Local\ is the same namespace.
fn app_running() -> bool {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\uulan-app")) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            // It exists.
            Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
        }
    }
}

/// --system-host: started by the service. Runs until the port setting changes (the service
/// starts it again) or it is terminated.
pub fn run_system_host() -> Result<()> {
    super::SYSTEM_MODE.store(true, Relaxed);
    super::open_log_at(&data_dir().join("system-host.log"));
    struct StopEvent(Option<HANDLE>);
    impl StopEvent {
        fn wait(&self, timeout_ms: u32) -> bool {
            match self.0 {
                Some(ev) => unsafe { WaitForSingleObject(ev, timeout_ms) == WAIT_OBJECT_0 },
                None => {
                    if timeout_ms > 0 {
                        std::thread::sleep(Duration::from_millis(timeout_ms as u64));
                    }
                    false
                }
            }
        }
    }
    impl Drop for StopEvent {
        fn drop(&mut self) {
            if let Some(ev) = self.0.take() {
                unsafe {
                    let _ = CloseHandle(ev);
                }
            }
        }
    }
    let stop_name = wide(&format!("Global\\uulan-system-host-stop-{}", std::process::id()));
    let stop_ev = StopEvent(unsafe { CreateEventW(None, true, false, PCWSTR(stop_name.as_ptr())).ok() });
    let mut cached = None;
    let mut cfg = host_config(&mut cached);
    log(format!("system host: port {}, enabled {}", cfg.port, effective(&cfg)));
    super::vdisplay::cleanup();
    let mut warned = false;
    let server: Arc<Server> = loop {
        if stop_ev.wait(0) {
            log("system host: stop requested before start");
            return Ok(());
        }
        match super::start(HostOptions { port: cfg.port, password: cfg.password.clone(), ..Default::default() }) {
            Ok(s) => break s,
            Err(e) => {
                if !warned {
                    log(format!("system host: {e:#}; retrying (is the app still hosting?)"));
                    warned = true;
                }
                if stop_ev.wait(2000) {
                    log("system host: stop requested during startup retry");
                    return Ok(());
                }
                cfg = host_config(&mut cached);
            }
        }
    };
    let peer: Arc<Mutex<Option<Peer>>> = Arc::new(Mutex::new(None));
    {
        let peer = peer.clone();
        server.set_on_status(Box::new(move |p| *peer.lock().unwrap() = p));
    }
    server.set_enabled(effective(&cfg));
    // Tried again only when a switch changes: the port may stay taken.
    let web = |c: &HostConfig| {
        if let Err(e) = server.set_web(c.web && effective(c), &data_dir()) {
            log(format!("web: {e:#}"));
        }
    };
    web(&cfg);
    let mut signed_in = user_data_dir().is_some();
    // Someone already signed in when this host starts (the service restarted, an update): as if
    // they had just signed in.
    let mut grace_until = signed_in.then(|| Instant::now() + APP_GRACE);
    let mut app_seen = false;
    loop {
        if stop_ev.wait(1000) {
            log("system host: stop requested, disconnecting");
            server.disconnect();
            return Ok(());
        }
        let c = host_config(&mut cached);
        if c.port != cfg.port {
            log(format!("system host: port {} -> {}: restarting", cfg.port, c.port));
            std::process::exit(0);
        }
        if c.password != cfg.password {
            server.set_password(&c.password);
        }
        if effective(&c) != effective(&cfg) {
            server.set_enabled(effective(&c));
        }
        if (c.web, effective(&c)) != (cfg.web, effective(&cfg)) {
            web(&c);
        }
        cfg = c;

        let dir = user_data_dir();
        if dir.is_some() != signed_in {
            signed_in = dir.is_some();
            grace_until = signed_in.then(|| Instant::now() + APP_GRACE);
            app_seen = false;
        }
        let app = signed_in && app_running();
        if app && !app_seen {
            log("system host: the uulan app is running");
            app_seen = true;
            grace_until = None;
        } else if !app && app_seen {
            log("system host: the uulan app quit or was ended: disconnecting, no connections until it runs again");
            app_seen = false;
            server.disconnect();
        }
        if effective(&cfg) {
            let follows = !signed_in || app || grace_until.is_some_and(|t| Instant::now() < t);
            server.set_accepting(follows, super::reason::APP_NOT_RUNNING);
        }

        if let Some(dir) = dir {
            let cmd = dir.join("service-cmd");
            if let Ok(s) = std::fs::read_to_string(&cmd) {
                let _ = std::fs::remove_file(&cmd);
                match s.trim().split_once(' ') {
                    None if s.trim() == "disconnect" => server.disconnect(),
                    Some(("second-screen", side)) => {
                        if let Some(side) = side.parse().ok().and_then(Side::from_code) {
                            server.move_second_screen(side);
                        }
                    }
                    _ => {}
                }
            }
            let now = peer.lock().unwrap().clone();
            let st = serde_json::json!({
                "peer": now.as_ref().map(|p| &p.text),
                "second_screen": now.as_ref().and_then(|p| p.second_screen.as_ref()),
                "enabled": effective(&cfg),
                "pid": std::process::id(),
                "time": crate::config::unix_now(),
            });
            let tmp = dir.join("service-status.json.tmp");
            if std::fs::write(&tmp, st.to_string()).is_ok() {
                let _ = std::fs::rename(&tmp, dir.join("service-status.json"));
            }
        }
    }
}

/// The app's side of service-status.json: the current viewer, if the system host is alive.
pub fn read_status(dir: &Path) -> Option<Option<Peer>> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("service-status.json")).ok()?).ok()?;
    let fresh = v["time"].as_u64().is_some_and(|t| crate::config::unix_now().saturating_sub(t) <= 5);
    fresh.then(|| {
        let text = v["peer"].as_str()?.to_string();
        Some(Peer { text, second_screen: serde_json::from_value(v["second_screen"].clone()).ok().flatten() })
    })
}

/// The app asks the system host to move the second screen it serves.
pub fn request_second_screen(dir: &Path, side: Side) {
    let _ = std::fs::write(dir.join("service-cmd"), format!("second-screen {}", side.code()));
}

/// The app asks the system host to end the current session.
pub fn request_disconnect(dir: &Path) {
    let _ = std::fs::write(dir.join("service-cmd"), "disconnect");
}
