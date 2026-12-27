//! 关于 → 导出日志: the platform's log files and a description of this machine, packed into one
//! zip the user can send with a bug report (no passwords: only *.log / *.jsonl files are taken,
//! never config.json).

use crate::Platform;
use anyhow::{Context, Result};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Per file: the end of a longer log is the part that matters.
const MAX_FILE: u64 = 8 << 20;

/// Writes the zip into the platform's save folder and returns its path. Slow (reads and
/// compresses the logs, the platform probes the hardware): call it off the UI thread.
pub fn export(platform: &Platform, app: &str) -> Result<PathBuf> {
    let diag = (platform.diagnostics)();
    let now = chrono::Local::now();
    let mut zip = Zip::new(dos_time(&now));
    let mut info = format!(
        "uulan {}\n系统 {}\n设备名 {}\n导出时间 {}\n",
        crate::view::app_version(),
        if cfg!(target_os = "macos") { "macOS" } else { "Windows" },
        platform.device_name,
        now.format("%Y-%m-%d %H:%M:%S %:z"),
    );
    if let Some(host) = &platform.host {
        for p in host.permissions() {
            info += &format!("权限 {}：{}\n", p.name, if p.granted { "已允许" } else { "未允许" });
        }
    }
    info += &format!("\n{}\n\n{}\n", app.trim_end(), diag.system.trim_end());
    let mut packed = Vec::new();
    for (label, dir) in &diag.log_dirs {
        for path in log_files(dir) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let entry = if label.is_empty() { name } else { format!("{label}/{name}") };
            match read_tail(&path, MAX_FILE) {
                Ok(data) => {
                    packed.push(format!("{entry}（{} 字节）", data.len()));
                    zip.add(&entry, &data)?;
                }
                Err(e) => packed.push(format!("{entry}：读取失败 {e:#}")),
            }
        }
    }
    info += "\n打包的日志：\n";
    if packed.is_empty() {
        info += "（没有找到日志文件）\n";
    }
    for p in &packed {
        info += &format!("  {p}\n");
    }
    zip.add("system-info.txt", info.as_bytes())?;

    let dir = diag.save_dir.unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
    let name = format!("uulan-日志-{}-{}.zip", file_safe(&platform.device_name), now.format("%Y%m%d-%H%M%S"));
    let path = dir.join(name);
    let part = path.with_extension("zip.part");
    std::fs::write(&part, zip.finish()).with_context(|| format!("写入 {}", part.display()))?;
    std::fs::rename(&part, &path).with_context(|| format!("写入 {}", path.display()))?;
    Ok(path)
}

/// The log files in `dir`, sorted by name (none if it doesn't exist).
fn log_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| is_log(p))
        .collect();
    v.sort();
    v
}

/// *.log and *.jsonl (telemetry); not the rotated *.jsonl.N, settings (*.json) or anything else.
fn is_log(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()), Some("log" | "jsonl"))
}

/// The whole file, or its last `max` bytes after a note saying how much was left out.
fn read_tail(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut out = Vec::new();
    if len > max {
        out.extend_from_slice(format!("…（前面 {} 字节省略）\n", len - max).as_bytes());
        f.seek(SeekFrom::Start(len - max))?;
    }
    f.take(max).read_to_end(&mut out)?;
    Ok(out)
}

/// A device name usable in a file name on both systems.
fn file_safe(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '-' } else { c }).collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() {
        "uulan".into()
    } else {
        s
    }
}

/// MS-DOS (time, date) of a zip entry.
fn dos_time(t: &chrono::DateTime<chrono::Local>) -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    let time = ((t.hour() << 11) | (t.minute() << 5) | (t.second() / 2)) as u16;
    let date = ((((t.year().clamp(1980, 2107) - 1980) as u32) << 9) | (t.month() << 5) | t.day()) as u16;
    (time, date)
}

/// A minimal zip writer: deflated entries, ASCII names, all in memory (the logs are capped).
struct Zip {
    buf: Vec<u8>,
    central: Vec<u8>,
    entries: u16,
    time: (u16, u16),
}

impl Zip {
    fn new(time: (u16, u16)) -> Zip {
        Zip { buf: Vec::new(), central: Vec::new(), entries: 0, time }
    }

    fn add(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(data)?;
        let packed = enc.finish()?;
        let crc = crc32fast::hash(data);
        let offset = self.buf.len() as u32;
        let (time, date) = self.time;
        // Flag bit 11: the name is UTF-8 (ours are ASCII; set so a reader never guesses a code page).
        let head = |sig: u32, central: bool| {
            let mut h = Vec::with_capacity(46);
            h.extend_from_slice(&sig.to_le_bytes());
            if central {
                h.extend_from_slice(&20u16.to_le_bytes()); // made by
            }
            for v in [20u16, 0x0800, 8, time, date] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            for v in [crc, packed.len() as u32, data.len() as u32] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // extra
            if central {
                for v in [0u16, 0, 0] {
                    h.extend_from_slice(&v.to_le_bytes()); // comment, disk, internal attributes
                }
                h.extend_from_slice(&0u32.to_le_bytes()); // external attributes
                h.extend_from_slice(&offset.to_le_bytes());
            }
            h.extend_from_slice(name.as_bytes());
            h
        };
        self.buf.extend_from_slice(&head(0x0403_4b50, false));
        self.buf.extend_from_slice(&packed);
        self.central.extend_from_slice(&head(0x0201_4b50, true));
        self.entries += 1;
        Ok(())
    }

    fn finish(mut self) -> Vec<u8> {
        let cd_offset = self.buf.len() as u32;
        let cd_size = self.central.len() as u32;
        self.buf.append(&mut self.central);
        self.buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        for v in [0u16, 0, self.entries, self.entries] {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        self.buf.extend_from_slice(&cd_size.to_le_bytes());
        self.buf.extend_from_slice(&cd_offset.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_logs_only() {
        for (name, yes) in [
            ("host.log", true),
            ("system-host.old.log", true),
            ("telemetry.jsonl", true),
            ("telemetry.jsonl.1", false),
            ("config.json", false),
            ("service-status.json", false),
            ("uulan-日志.zip", false),
        ] {
            assert_eq!(is_log(Path::new(name)), yes, "{name}");
        }
    }

    #[test]
    fn file_names() {
        assert_eq!(file_safe("DESKTOP-PC"), "DESKTOP-PC");
        assert_eq!(file_safe("Allen 的 MacBook Pro"), "Allen 的 MacBook Pro");
        assert_eq!(file_safe("a/b:c*"), "a-b-c-");
        assert_eq!(file_safe("  .. "), "uulan");
    }

    #[test]
    fn tail_of_a_long_file() {
        let dir = std::env::temp_dir().join(format!("uulan-logs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.log");
        std::fs::write(&p, b"0123456789").unwrap();
        assert_eq!(read_tail(&p, 100).unwrap(), b"0123456789");
        let t = String::from_utf8(read_tail(&p, 4).unwrap()).unwrap();
        assert!(t.ends_with("\n6789"), "{t}");
        assert!(t.contains("6 字节"), "{t}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The whole export: logs from each folder under its label, settings left out, the report.
    #[test]
    fn export_packs_logs_only() {
        let root = std::env::temp_dir().join(format!("uulan-export-test-{}", std::process::id()));
        let (app, svc, out) = (root.join("app"), root.join("svc"), root.join("out"));
        for d in [&app, &svc] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(app.join("client.log"), "viewer log\n").unwrap();
        std::fs::write(app.join("config.json"), r#"{"host":{"password":"123456"}}"#).unwrap();
        std::fs::write(svc.join("system-host.log"), "failed to start: 没有硬件编码器\n").unwrap();
        std::fs::write(svc.join("telemetry.jsonl.1"), "{}\n").unwrap();
        let (a, v, o) = (app.clone(), svc.clone(), out.clone());
        let platform = Platform {
            device_name: "PC/1".into(),
            os: 0,
            hevc_available: std::sync::Arc::new(|| false),
            run_session: std::sync::Arc::new(|req, _| uulan_core::session::SessionEnd {
                settings: req.settings,
                display_id: 0,
                host_name: None,
                host_id: None,
                displays: Vec::new(),
                host_os: None,
                error: None,
            }),
            host: None,
            session_command: None,
            diagnostics: std::sync::Arc::new(move || crate::Diagnostics {
                log_dirs: vec![("app", a.clone()), ("service", v.clone()), ("gone", PathBuf::from("/nonexistent/uulan"))],
                system: "显卡：Microsoft Basic Render Driver".into(),
                save_dir: Some(o.clone()),
            }),
        };
        let zip = export(&platform, "允许被控：开").unwrap();
        assert_eq!(zip.parent(), Some(out.as_path()));
        let name = zip.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("uulan-日志-PC-1-") && name.ends_with(".zip"), "{name}");
        assert!(!out.join(format!("{name}.part")).exists());
        if let Ok(l) = std::process::Command::new("unzip").arg("-l").arg(&zip).output() {
            let l = String::from_utf8_lossy(&l.stdout);
            for want in ["system-info.txt", "app/client.log", "service/system-host.log"] {
                assert!(l.contains(want), "{want} missing: {l}");
            }
            assert!(!l.contains("config.json") && !l.contains("telemetry.jsonl.1"), "{l}");
            let info = std::process::Command::new("unzip").arg("-p").arg(&zip).arg("system-info.txt").output().unwrap();
            let info = String::from_utf8(info.stdout).unwrap();
            assert!(info.contains("设备名 PC/1") && info.contains("允许被控：开") && info.contains("Basic Render Driver"), "{info}");
            assert!(info.contains("service/system-host.log"), "{info}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The archive opens with a real zip reader (`unzip -t` where there is one).
    #[test]
    fn zip_round_trip() {
        let mut z = Zip::new((0, (45 << 9) | (12 << 5) | 8));
        let big: Vec<u8> = (0..200_000u32).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
        z.add("system-info.txt", "设备名 PC\n".as_bytes()).unwrap();
        z.add("app/host.log", &big).unwrap();
        z.add("empty.log", b"").unwrap();
        let bytes = z.finish();
        // End of central directory: 3 entries.
        let eocd = &bytes[bytes.len() - 22..];
        assert_eq!(&eocd[..4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([eocd[10], eocd[11]]), 3);
        let dir = std::env::temp_dir().join(format!("uulan-zip-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.zip");
        std::fs::write(&p, &bytes).unwrap();
        if let Ok(out) = std::process::Command::new("unzip").arg("-t").arg(&p).output() {
            let s = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && s.contains("No errors"), "{s}");
            let out = std::process::Command::new("unzip").arg("-p").arg(&p).arg("app/host.log").output().unwrap();
            assert_eq!(out.stdout, big);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
