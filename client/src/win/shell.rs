//! Shell bits for file transfer: the Downloads folder, files copied in Explorer (CF_HDROP),
//! files dropped on a window, the file picker and "show in Explorer".

use std::path::PathBuf;
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
use windows::Win32::UI::Shell::{
    DragFinish, DragQueryFileW, FileOpenDialog, FOLDERID_Downloads, FOLDERID_LocalAppData, IFileOpenDialog, SHGetKnownFolderPath,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, HDROP, KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};

const CF_HDROP: u32 = 15;

/// The Downloads folder of the user `token` belongs to (None: this process's user).
pub fn downloads(token: Option<HANDLE>) -> PathBuf {
    unsafe {
        match SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, token.unwrap_or_default()) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                if !s.is_empty() {
                    return PathBuf::from(s);
                }
                uulan_core::files::default_downloads()
            }
            Err(_) => uulan_core::files::default_downloads(),
        }
    }
}

/// Where files this user receives go: the folder chosen in the settings, else Downloads.
pub fn save_dir() -> PathBuf {
    uulan_core::files::chosen_dir(&uulan_core::config::Config::load()).unwrap_or_else(|| downloads(None))
}

/// This user's Desktop (where 导出日志 puts the zip; it may be redirected, e.g. to OneDrive).
pub fn desktop() -> PathBuf {
    use windows::Win32::UI::Shell::FOLDERID_Desktop;
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, HANDLE::default()) {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Desktop")).unwrap_or_else(std::env::temp_dir)
}

/// The top level of what the viewer may browse here: the user's home, Desktop, Documents and
/// Downloads (of `token`'s user; None: this process's), then the drives.
pub fn browse_places(token: Option<HANDLE>) -> Vec<uulan_core::files::DirEntry> {
    use uulan_core::files::{place, DirEntry, EntryKind};
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Profile};
    let known = |id: &windows::core::GUID| unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, token.unwrap_or_default()).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    };
    let mut out = Vec::new();
    if let Some(home) = known(&FOLDERID_Profile) {
        let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "主文件夹".into());
        out.extend(place(&name, &home, EntryKind::Place));
    }
    for (name, id) in [("桌面", &FOLDERID_Desktop), ("文档", &FOLDERID_Documents), ("下载", &FOLDERID_Downloads)] {
        if let Some(p) = known(id) {
            out.extend(place(name, &p, EntryKind::Place));
        }
    }
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let wroot = HSTRING::from(root.as_str());
        // DRIVE_REMOVABLE 2, DRIVE_FIXED 3, DRIVE_REMOTE 4, DRIVE_CDROM 5, DRIVE_RAMDISK 6
        let kind = unsafe { GetDriveTypeW(&wroot) };
        let default = match kind {
            2 => "可移动磁盘",
            3 => "本地磁盘",
            4 => "网络驱动器",
            5 => "光驱",
            6 => "RAM 磁盘",
            _ => continue,
        };
        let mut label = [0u16; 261];
        let ok = unsafe { GetVolumeInformationW(&wroot, Some(&mut label), None, None, None, None) }.is_ok();
        let label = if ok { String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)]) } else { String::new() };
        let label = if label.is_empty() { default.to_string() } else { label };
        out.push(DirEntry { name: format!("{label} ({letter}:)"), path: root, kind: EntryKind::Drive, size: 0, modified_ms: 0 });
    }
    out
}

/// The temp folder of the user `token` belongs to (None: this process's), for files staged to be
/// pasted: %LOCALAPPDATA%\Temp. A host running as SYSTEM must not use its own (users can't read
/// it).
pub fn user_temp(token: Option<HANDLE>) -> PathBuf {
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, token.unwrap_or_default()) {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return PathBuf::from(s).join("Temp");
            }
        }
    }
    std::env::temp_dir()
}

unsafe fn hdrop_paths(h: HDROP) -> Vec<PathBuf> {
    let n = DragQueryFileW(h, u32::MAX, None);
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let len = DragQueryFileW(h, i, None) as usize;
        let mut buf = vec![0u16; len + 1];
        let got = DragQueryFileW(h, i, Some(&mut buf)) as usize;
        if got > 0 {
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
        }
    }
    out
}

/// Files and folders copied in Explorer (Ctrl+C), if any.
pub fn clipboard_files() -> Vec<PathBuf> {
    read_clipboard_files(std::time::Duration::from_millis(50)).unwrap_or_default()
}

/// Why no files could be taken off the clipboard.
#[derive(Debug)]
pub enum ClipRead {
    /// Nothing copied as files (text, a picture, nothing).
    NoFiles,
    /// Copied things that aren't files on a disk: inside a zip, on a phone, mail attachments.
    NotOnDisk,
    /// Another program kept the clipboard open the whole time.
    Busy,
    /// The program that copied them didn't hand the list over.
    Unreadable(windows::core::Error),
}

impl ClipRead {
    /// A reading of the clipboard as bytes for another process: "files" and the paths, or why
    /// not, each ended by a zero.
    pub fn print(r: &Result<Vec<PathBuf>, ClipRead>) -> Vec<u8> {
        let mut out = match r {
            Ok(_) => "files".to_string(),
            Err(ClipRead::NoFiles) => "none".into(),
            Err(ClipRead::NotOnDisk) => "virtual".into(),
            Err(ClipRead::Busy) => "busy".into(),
            Err(ClipRead::Unreadable(e)) => format!("error {}", e.code().0),
        };
        out.push('\0');
        for p in r.iter().flatten() {
            out.push_str(&p.to_string_lossy());
            out.push('\0');
        }
        out.into_bytes()
    }

    pub fn parse(out: &[u8]) -> Result<Vec<PathBuf>, ClipRead> {
        let bad = || ClipRead::Unreadable(windows::Win32::Foundation::E_UNEXPECTED.into());
        // Cut short (the process was ended): no list rather than half of one.
        let text = std::str::from_utf8(out).ok().and_then(|s| s.strip_suffix('\0')).ok_or_else(bad)?;
        let mut parts = text.split('\0');
        match parts.next().unwrap_or_default() {
            "files" => Ok(parts.map(PathBuf::from).collect()),
            "none" => Err(ClipRead::NoFiles),
            "virtual" => Err(ClipRead::NotOnDisk),
            "busy" => Err(ClipRead::Busy),
            e => Err(match e.strip_prefix("error ").and_then(|c| c.parse().ok()) {
                Some(code) => ClipRead::Unreadable(windows::core::HRESULT(code).into()),
                None => bad(),
            }),
        }
    }
}

/// Files and folders copied in Explorer; waits up to `patience` while another program has the
/// clipboard open.
pub fn read_clipboard_files(patience: std::time::Duration) -> Result<Vec<PathBuf>, ClipRead> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            let virtual_files = RegisterClipboardFormatW(windows::core::w!("FileGroupDescriptorW"));
            return Err(if virtual_files != 0 && IsClipboardFormatAvailable(virtual_files).is_ok() {
                ClipRead::NotOnDisk
            } else {
                ClipRead::NoFiles
            });
        }
        let until = std::time::Instant::now() + patience;
        while OpenClipboard(None).is_err() {
            if std::time::Instant::now() >= until {
                return Err(ClipRead::Busy);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let out = match GetClipboardData(CF_HDROP) {
            Ok(h) => Ok(hdrop_paths(HDROP(h.0))),
            Err(e) => Err(ClipRead::Unreadable(e)),
        };
        let _ = CloseClipboard();
        match out {
            Ok(paths) if paths.is_empty() => Err(ClipRead::NoFiles),
            out => out,
        }
    }
}

/// WM_DROPFILES: the dropped paths (and frees the drop handle).
pub fn dropped(wparam: usize) -> Vec<PathBuf> {
    unsafe {
        let h = HDROP(wparam as *mut _);
        let out = hdrop_paths(h);
        DragFinish(h);
        out
    }
}

/// Accept files dropped from Explorer, also when this process runs elevated and Explorer does
/// not (UIPI would drop the messages otherwise).
pub fn accept_drops(hwnd: HWND) {
    use windows::Win32::UI::Shell::DragAcceptFiles;
    use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW, WM_COPYDATA, WM_DROPFILES};
    unsafe {
        DragAcceptFiles(hwnd, true);
        for m in [WM_DROPFILES, WM_COPYDATA, 0x0049 /* WM_COPYGLOBALDATA */] {
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
        }
    }
}

/// The file picker (several files at once). Empty when cancelled.
pub fn pick_files(owner: HWND, title: &str) -> Vec<PathBuf> {
    pick(owner, title, false)
}

/// The folder picker (several at once); empty when cancelled.
pub fn pick_folders(owner: HWND, title: &str) -> Vec<PathBuf> {
    pick(owner, title, true)
}

/// Single picture picker (PNG, JPEG, BMP, GIF, TIFF); None when cancelled.
pub fn pick_image(owner: HWND, title: &str) -> Option<PathBuf> {
    unsafe {
        let _com = super::ComGuard::init_sta();
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        if let Ok(o) = dlg.GetOptions() {
            let _ = dlg.SetOptions(o | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        }
        let spec = windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
            pszName: windows::core::w!("图片（PNG / JPEG / BMP / GIF / TIFF）"),
            pszSpec: windows::core::w!("*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.tif;*.tiff"),
        };
        let _ = dlg.SetFileTypes(&[spec]);
        let _ = dlg.SetTitle(&HSTRING::from(title));
        dlg.Show(owner).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        Some(PathBuf::from(pwstr(p)))
    }
}

fn pick(owner: HWND, title: &str, folders: bool) -> Vec<PathBuf> {
    unsafe {
        let _com = super::ComGuard::init_sta();
        let Ok(dlg) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else {
            return Vec::new();
        };
        if let Ok(o) = dlg.GetOptions() {
            let kind = if folders { FOS_PICKFOLDERS } else { FOS_FILEMUSTEXIST };
            let _ = dlg.SetOptions(o | FOS_ALLOWMULTISELECT | kind | FOS_FORCEFILESYSTEM);
        }
        let _ = dlg.SetTitle(&HSTRING::from(title));
        if dlg.Show(owner).is_err() {
            return Vec::new();
        }
        let Ok(items) = dlg.GetResults() else { return Vec::new() };
        let n = items.GetCount().unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..n {
            if let Ok(item) = items.GetItemAt(i) {
                if let Ok(p) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    out.push(PathBuf::from(pwstr(p)));
                }
            }
        }
        out
    }
}

unsafe fn pwstr(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// Explorer with `path` selected (command line for CreateProcess; the path is quoted).
pub fn reveal_command(path: &std::path::Path) -> String {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    format!("\"{windir}\\explorer.exe\" /select,\"{}\"", path.display())
}

/// Opens Explorer with `path` selected.
pub fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let _ = std::process::Command::new(format!("{windir}\\explorer.exe"))
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}
