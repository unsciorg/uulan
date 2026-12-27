//! 桌面端检查更新：启动半分钟后在后台查一次，之后每 6 小时一次，不打扰人；有新版本就在主窗口顶部、
//! 侧栏「关于」和托盘菜单里提示，支持应用内一键下载、SHA-256 校验并启动系统安装程序。判断在 uulan_core::update。
//!
//! 网络请求用系统自带的 curl：macOS 一直有 /usr/bin/curl，Windows 10 1803 起有 System32\curl.exe
//! （uulan 本来就要 1803 以上），不为一个请求多带一套 HTTP 和 TLS 库。

use crate::state::Msg;
use futures::channel::mpsc::UnboundedSender;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use uulan_core::update::{self, Channel, Update, RELEASES_URL};

/// 应用内安装更新的阶段。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InstallStage {
    #[default]
    Idle,
    Downloading,
    Verifying,
    Launching,
    /// 安装程序已拉起（文案提示接下来的步骤）。
    Launched(String),
    Error(String),
}

impl InstallStage {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Downloading | Self::Verifying | Self::Launching)
    }
}

/// 后台检查的间隔（uulan 常驻托盘，一开就是好几天）。
pub const INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// 启动后先等一会儿：开机自启时网络常常还没连上，也不跟启动抢时间。
const FIRST_DELAY: Duration = Duration::from_secs(30);

fn curl() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let system = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "C:\\Windows".into())
            .join("System32\\curl.exe");
        let mut c = Command::new(if system.exists() { system.into_os_string() } else { "curl.exe".into() });
        // CREATE_NO_WINDOW: no console window flashing up.
        c.creation_flags(0x0800_0000);
        // Schannel's certificate revocation check fails behind many proxies and firewalls.
        c.arg("--ssl-no-revoke");
        c
    }
    #[cfg(not(windows))]
    Command::new("/usr/bin/curl")
}

/// 取一次发布列表，判断有没有比 `current`（view::app_version）新的桌面版。
pub fn check_now(current: &str) -> Result<Option<Update>, String> {
    let out = curl()
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "20",
            "--header",
            "Accept: application/vnd.github+json",
            "--user-agent",
            "uulan-update-check",
            RELEASES_URL,
        ])
        .output()
        .map_err(|e| format!("运行 curl 失败：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("连不上 GitHub（{}）", err.trim()));
    }
    // No --fail: a refusal (rate limit) comes back as JSON whose message check() shows.
    update::check(&String::from_utf8_lossy(&out.stdout), Channel::Desktop, current)
}

/// The background checks, for as long as the app runs.
pub fn spawn(current: String, tx: UnboundedSender<Msg>) {
    let _ = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        std::thread::sleep(FIRST_DELAY);
        loop {
            let r = check_now(&current);
            if let Err(e) = &r {
                eprintln!("update check: {e}");
            }
            if tx.unbounded_send(Msg::UpdateChecked(r)).is_err() {
                return;
            }
            std::thread::sleep(INTERVAL);
        }
    });
}

/// The file to download from the release page for this computer.
pub fn asset(u: &Update) -> &'static str {
    match (cfg!(target_os = "macos"), intel_mac(), u.nightly) {
        (true, false, false) => "uulan-macos-arm64.pkg",
        (true, false, true) => "uulan-macos-arm64-nightly.pkg",
        (true, true, false) => "uulan-macos-x64.pkg",
        (true, true, true) => "uulan-macos-x64-nightly.pkg",
        (false, _, false) => "uulan-windows-x64-setup.exe",
        (false, _, true) => "uulan-windows-x64-nightly-setup.exe",
    }
}

/// Not where Rosetta runs the Intel build (moved over from an old Mac): the next update is the
/// Apple silicon one.
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
fn intel_mac() -> bool {
    use std::ffi::{c_char, c_int, c_void};
    extern "C" {
        fn sysctlbyname(name: *const c_char, old: *mut c_void, old_len: *mut usize, new: *const c_void, new_len: usize) -> c_int;
    }
    let mut translated: c_int = 0;
    let mut len = std::mem::size_of::<c_int>();
    // SAFETY: an int and its size, as documented. An Intel Mac doesn't know the name.
    let known = unsafe {
        sysctlbyname(c"sysctl.proc_translated".as_ptr(), (&raw mut translated).cast(), &mut len, std::ptr::null(), 0) == 0
    };
    !(known && translated == 1)
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn intel_mac() -> bool {
    false
}

/// 这一版发布页是否直接提供了本机安装包的 HTTPS 下载链接。
pub fn can_auto_install(u: &Update) -> bool {
    u.asset_url(asset(u)).is_some_and(|url| url.starts_with("https://"))
}

fn temp_installer_path(name: &str) -> Result<(PathBuf, PathBuf), String> {
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err("安装包文件名无效".into());
    }
    let dir = std::env::temp_dir().join("uulan-update");
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建临时目录：{e}"))?;
    let dest = dir.join(name);
    let part = dir.join(format!("{name}.part"));
    Ok((part, dest))
}

fn verify_file(path: &Path, sums: &str, name: &str) -> Result<(), String> {
    let expected = update::parse_sha256(sums, name)
        .ok_or_else(|| format!("校验文件里找不到 {name} 的 SHA-256，已中止安装"))?;
    let f = File::open(path).map_err(|e| format!("读取安装包失败：{e}"))?;
    let actual = update::sha256_hex(f).map_err(|e| format!("计算安装包校验值失败：{e}"))?;
    if actual != expected {
        return Err("安装包 SHA-256 校验不一致，文件可能已损坏，请重试或前往发布页下载".into());
    }
    Ok(())
}

/// 下载安装包、核对 SHA-256 并启动系统安装程序。
pub fn download_and_launch(u: &Update, mut on_stage: impl FnMut(InstallStage)) -> Result<String, String> {
    let name = asset(u);
    let url = u
        .asset_url(name)
        .filter(|s| s.starts_with("https://"))
        .ok_or_else(|| format!("发布页里没有 {name} 的下载链接，请前往发布页手动下载"))?;
    let (part, dest) = temp_installer_path(name)?;
    let _ = fs::remove_file(&part);

    on_stage(InstallStage::Downloading);
    let out = curl()
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "600",
            "--user-agent",
            "uulan-updater",
            "--output",
        ])
        .arg(&part)
        .arg(url)
        .output()
        .map_err(|e| format!("运行 curl 下载失败：{e}"))?;
    if !out.status.success() {
        let _ = fs::remove_file(&part);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("下载安装包失败（{}）", err.trim()));
    }

    let Some(sums_url) = u.checksums_url().filter(|s| s.starts_with("https://")) else {
        let _ = fs::remove_file(&part);
        return Err("发布页缺少 SHA-256 校验文件，为安全起见已中止自动安装，请前往发布页手动下载".into());
    };
    on_stage(InstallStage::Verifying);
    let sums_out = curl()
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "30",
            "--user-agent",
            "uulan-updater",
            sums_url,
        ])
        .output()
        .map_err(|e| {
            let _ = fs::remove_file(&part);
            format!("获取校验文件失败：{e}")
        })?;
    if !sums_out.status.success() {
        let _ = fs::remove_file(&part);
        let err = String::from_utf8_lossy(&sums_out.stderr);
        return Err(format!("下载校验文件失败（{}）", err.trim()));
    }
    let sums = String::from_utf8_lossy(&sums_out.stdout);
    if let Err(e) = verify_file(&part, &sums, name) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }

    let _ = fs::remove_file(&dest);
    fs::rename(&part, &dest).map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("保存安装包失败：{e}")
    })?;

    on_stage(InstallStage::Launching);
    launch_installer(&dest)
}

#[cfg(target_os = "macos")]
fn launch_installer(path: &Path) -> Result<String, String> {
    let status = Command::new("/usr/bin/open")
        .arg(path)
        .status()
        .map_err(|e| format!("无法打开安装器：{e}"))?;
    if !status.success() {
        return Err("打开系统安装器失败，可点击「发布页」手动下载".into());
    }
    Ok("已打开系统安装器，按提示完成后会自动重启 uulan".into())
}

#[cfg(windows)]
fn launch_installer(path: &Path) -> Result<String, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }
    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    let verb = wide(OsStr::new("runas"));
    let file = wide(path.as_os_str());
    let params = wide(OsStr::new("/S"));
    // SW_HIDE = 0：静默升级，uulan-setup.exe 会停掉旧进程、更新驱动和服务，并以普通权限重启 uulan。
    let rc = unsafe {
        ShellExecuteW(0, verb.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), 0)
    };
    if rc > 32 {
        Ok("正在后台静默安装更新，完成后会自动重启 uulan".into())
    } else if rc == 5 {
        Err("已取消管理员授权，未开始安装".into())
    } else {
        Err(format!("启动安装程序失败（错误码 {rc}），可点击「发布页」手动下载"))
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn launch_installer(_path: &Path) -> Result<String, String> {
    Err("当前系统不支持自动安装，请前往发布页手动下载".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uulan_core::update::Asset;

    #[test]
    fn verify_file_accepts_matching_sha_and_rejects_mismatch() {
        let dir = std::env::temp_dir().join(format!("uulan-verify-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("test.pkg");
        fs::write(&p, b"abc").unwrap();
        let good_sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{good_sha}  uulan-macos-arm64.pkg\n");
        assert!(verify_file(&p, &sums, "uulan-macos-arm64.pkg").is_ok());
        assert!(verify_file(&p, &sums, "other.pkg").is_err());
        let bad = "0000000000000000000000000000000000000000000000000000000000000000  uulan-macos-arm64.pkg\n";
        assert!(verify_file(&p, bad, "uulan-macos-arm64.pkg").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn can_auto_install_requires_https_asset() {
        let mut u = Update {
            version: "0.5.0".into(),
            nightly: false,
            url: "https://github.com/jizizr/uulan/releases/tag/v0.5.0".into(),
            date: String::new(),
            notes: Vec::new(),
            assets: vec![Asset { name: asset(&Update {
                version: "0.5.0".into(),
                nightly: false,
                url: String::new(),
                date: String::new(),
                notes: Vec::new(),
                assets: Vec::new(),
            }).into(), url: "http://example.com/pkg".into() }],
        };
        assert!(!can_auto_install(&u));
        u.assets[0].url = "https://github.com/jizizr/uulan/releases/download/v0.5.0/pkg".into();
        assert!(can_auto_install(&u));
    }

    /// Against the real GitHub (network): `cargo test -p uulan-ui live_update_check -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_update_check() {
        for v in ["0.3.0", "0.4.0", "0.4.0-nightly (c103bfa)"] {
            println!("{v}: {:?}", super::check_now(v));
        }
    }
}
