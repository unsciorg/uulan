//! 开机启动 on Windows: a Run entry that starts `uulan.exe --background` (the tray) at sign-in.
//! The setup program writes it for all users (HKLM, its 开机启动 choice); the 设置 switch changes
//! that same entry through a UAC prompt (`--set-autostart on|off`), and records the choice where
//! the setup program reads it back on an update. A copy that isn't installed uses this user's
//! Run key instead, without a prompt.

use crate::host::service;
use std::path::PathBuf;
use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ,
    RRF_RT_REG_SZ,
};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn has_run(root: HKEY) -> bool {
    let mut n = 0u32;
    unsafe { RegGetValueW(root, RUN_KEY, w!("uulan"), RRF_RT_REG_SZ, None, None, Some(&mut n)).is_ok() }
}

fn set_run(root: HKEY, exe: &std::path::Path) -> Result<(), String> {
    let cmd: Vec<u16> = format!("\"{}\" --background", exe.display()).encode_utf16().chain(Some(0)).collect();
    unsafe { RegSetKeyValueW(root, RUN_KEY, w!("uulan"), REG_SZ.0, Some(cmd.as_ptr().cast()), (cmd.len() * 2) as u32) }
        .ok()
        .map_err(|e| format!("写不进开机启动项：{}", e.message()))
}

fn delete_run(root: HKEY) -> Result<(), String> {
    match unsafe { RegDeleteKeyValueW(root, RUN_KEY, w!("uulan")) } {
        e if e.is_ok() || e.0 == 2 => Ok(()), // ERROR_FILE_NOT_FOUND: not there
        e => Err(format!("删不掉开机启动项：{}", e.to_hresult().message())),
    }
}

/// The installed copy this exe is (its folder), if it is one.
fn installed() -> Option<PathBuf> {
    let dir = service::setup_dir()?;
    let me = std::env::current_exe().ok()?;
    me.parent()
        .is_some_and(|p| p.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(dir.to_string_lossy().trim_end_matches('\\')))
        .then_some(dir)
}

/// Starts at sign-in (any of the Run entries).
pub fn enabled() -> bool {
    has_run(HKEY_LOCAL_MACHINE) || has_run(HKEY_CURRENT_USER)
}

/// The 设置 switch. Waits for the UAC prompt when the all-users entry must change.
pub fn set(on: bool) -> Result<(), String> {
    let machine = has_run(HKEY_LOCAL_MACHINE);
    match (on, installed()) {
        (true, Some(_)) => {
            let _ = delete_run(HKEY_CURRENT_USER);
            if machine {
                return Ok(());
            }
            elevated(true)
        }
        (true, None) => {
            let me = std::env::current_exe().map_err(|e| e.to_string())?;
            set_run(HKEY_CURRENT_USER, &me)
        }
        (false, _) => {
            delete_run(HKEY_CURRENT_USER)?;
            if machine {
                elevated(false)?;
            }
            Ok(())
        }
    }
}

fn elevated(on: bool) -> Result<(), String> {
    match service::run_elevated(if on { "--set-autostart on" } else { "--set-autostart off" }) {
        Some(0) => Ok(()),
        Some(code) => Err(format!("没有改成（{code}），详见日志")),
        None => Err("没有得到管理员授权，开机启动没有改".into()),
    }
}

/// `--set-autostart on|off`, elevated: the all-users entry, and the setup program's choice.
pub fn set_machine(on: bool) -> anyhow::Result<()> {
    if on {
        let dir = service::setup_dir().ok_or_else(|| anyhow::anyhow!("uulan 没有安装"))?;
        set_run(HKEY_LOCAL_MACHINE, &dir.join("uulan.exe")).map_err(anyhow::Error::msg)?;
    } else {
        delete_run(HKEY_LOCAL_MACHINE).map_err(anyhow::Error::msg)?;
    }
    let v: u32 = on.into();
    let _ = unsafe {
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, w!("Software\\uulan"), w!("Autostart"), REG_DWORD.0, Some((&v as *const u32).cast()), 4)
    };
    Ok(())
}
