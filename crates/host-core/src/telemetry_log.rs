//! The host's telemetry log: one JSON object per line (session start / end, every 500 ms
//! interval with the host's and the viewer's numbers, rate, pace and size changes), buffered
//! (16 KiB or 2 s) and rotated at 20 MiB, keeping 3 files. The self-test reads it for latency.

use crate::session::reason_name;
use serde_json::{json, Map, Value};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FLUSH_AT: usize = 16 * 1024;
const MAX_FILE: u64 = 20 * 1024 * 1024;
const KEEP: usize = 3;

pub struct TelemetryLog {
    path: PathBuf,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    buf: Vec<u8>,
    file: Option<File>,
    size: u64,
}

impl TelemetryLog {
    /// Writes to `path` (its folder is made), flushing every 2 s on a thread of its own.
    pub fn open(path: PathBuf) -> Arc<TelemetryLog> {
        let log = Arc::new(TelemetryLog { path, inner: Mutex::new(Inner::default()) });
        let weak: Weak<TelemetryLog> = Arc::downgrade(&log);
        let _ = std::thread::Builder::new().name("host-telemetry-log".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            match weak.upgrade() {
                Some(l) => l.flush(),
                None => return,
            }
        });
        log
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// One event: `fields` plus "event" and "ts_ms" (wall clock).
    pub fn event(&self, event: &str, fields: Value) {
        let mut o = match fields {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        o.insert("event".into(), event.into());
        o.entry("ts_ms").or_insert_with(|| json!(wall_ms()));
        let Ok(line) = serde_json::to_vec(&Value::Object(o)) else { return };
        let mut g = self.inner.lock().unwrap();
        g.buf.extend_from_slice(&line);
        g.buf.push(b'\n');
        if g.buf.len() >= FLUSH_AT {
            self.flush_locked(&mut g);
        }
    }

    pub fn flush(&self) {
        let mut g = self.inner.lock().unwrap();
        self.flush_locked(&mut g);
    }

    fn flush_locked(&self, g: &mut Inner) {
        if g.buf.is_empty() {
            return;
        }
        if g.file.is_none() {
            self.open_file(g);
        }
        if g.size + g.buf.len() as u64 >= MAX_FILE {
            g.file = None;
            for i in (1..KEEP).rev() {
                let from = if i == 1 { self.path.clone() } else { numbered(&self.path, i - 1) };
                let _ = std::fs::rename(&from, numbered(&self.path, i));
            }
            self.open_file(g);
        }
        let buf = std::mem::take(&mut g.buf);
        match g.file.as_mut().map(|f| f.write_all(&buf)) {
            Some(Ok(())) => g.size += buf.len() as u64,
            _ => g.file = None,
        }
    }

    fn open_file(&self, g: &mut Inner) {
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        g.file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        g.size = g.file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
    }
}

impl Drop for TelemetryLog {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap();
        let g = &mut *g;
        if !g.buf.is_empty() {
            if g.file.is_none() {
                self.open_file(g);
            }
            if let Some(f) = g.file.as_mut() {
                let _ = f.write_all(&g.buf);
            }
        }
    }
}

fn numbered(p: &Path, i: usize) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(format!(".{i}"));
    PathBuf::from(s)
}

pub fn wall_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A rate change, as the log has it.
pub fn rate_change(c: &crate::adapt::RateChange) -> Value {
    json!({
        "reason": reason_name(c.reason),
        "reason_code": c.reason,
        "old_fps": c.old_fps,
        "old_kbps": c.old_kbps,
        "new_fps": c.new_fps,
        "new_kbps": c.new_kbps,
        "net_cap_kbps": c.net_cap_kbps,
        "revision": c.revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_lines_and_rotates() {
        let dir = std::env::temp_dir().join(format!("uulan-tlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("t.jsonl");
        {
            let l = TelemetryLog::open(path.clone());
            l.event("session_start", json!({ "width": 1920 }));
            l.event("interval", json!({ "host": { "encode_avg_us": 3000 } }));
            l.flush();
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<Value> = text.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0]["event"], "session_start");
            assert_eq!(lines[1]["host"]["encode_avg_us"], 3000);
            assert!(lines[1]["ts_ms"].as_i64().unwrap() > 0);
            // Past the limit: the file moves to .1 and a new one starts.
            l.inner.lock().unwrap().size = MAX_FILE;
            l.event("session_end", json!({}));
            l.flush();
        }
        assert!(numbered(&path, 1).exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
