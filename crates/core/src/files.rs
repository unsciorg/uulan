//! File transfer over a second TCP connection to the host's control port (PROTOCOL.md, "File
//! connection"). Symmetric: each side sends batches (what was dropped on / picked in the viewer,
//! what the host has copied) and receives the other side's, at the same time if need be.
//!
//! Received items land in a destination folder (Downloads), each top-level item under a name
//! that is free there ("a.txt" -> "a (1).txt"); files are written as "<name>.uulanpart" and
//! renamed when complete. Paths from the peer are sanitized: never outside the destination.
//! A batch that does not complete (cancelled on either side, an error, the connection gone)
//! leaves nothing behind on the receiving side.
//!
//! Either side's person can cancel either direction (`FileLink::cancel`); the viewers show the
//! batches under way with `Transfers` (the transfer bar).
//!
//! Copy-paste of files rides on the same link (symmetric in both directions when
//! `F_FILE_CLIP_BIDIR` is negotiated):
//! - virtual clipboard (`Shelf` / `ClipShelf`): either side announces what it copied (`ClipFiles`
//!   over `T_CLIPBOARD` format 1); the peer lists it (`list_clip`) and reads single files as
//!   windowed streams (`open_clip_file`, Windows virtual files) or fetches all of it into a staged
//!   folder (`fetch_clip`, macOS / fallback).
//! - legacy viewer -> host paste (`FileLink::paste`, for older hosts without `F_FILE_CLIP_BIDIR`):
//!   a batch staged in a fresh folder on the host, which then puts the files on its clipboard and
//!   presses paste (`FileEvent::Paste`); pasting the same copy again asks FILE_PASTE.
//!
//! Browsing: the viewer lists the host's folders (`list_dir`; the host answers with what its
//! `Browse` allows) and has what the person picks sent into its Downloads (`download`).

use crate::net::{now_us, read_msg, write_msg};
use crate::proto::*;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[path = "files_carried.rs"]
pub mod carried;

const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const PART: &str = ".uulanpart";
/// The rate is measured over (at least) this much of the recent past.
const RATE_WINDOW: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Send,
    Recv,
}

impl Dir {
    fn verb(self) -> &'static str {
        match self {
            Dir::Send => "发送",
            Dir::Recv => "接收",
        }
    }
}

/// What a batch is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Purpose {
    /// Into the Downloads folder (dropped, picked, pulled).
    #[default]
    Save,
    /// Viewer -> host copy-paste: staged in a fresh folder, then pasted there (`FileEvent::Paste`).
    Paste,
    /// Peer copy-paste: the copied files asked for with FILE_GET (request id), into a
    /// fresh folder for the receiver to paste from.
    Fetch(u32),
}

impl Purpose {
    fn code(self) -> u8 {
        match self {
            Purpose::Save => FILE_FOR_SAVE,
            Purpose::Paste => FILE_FOR_PASTE,
            Purpose::Fetch(_) => FILE_FOR_FETCH,
        }
    }

    /// Received into a folder of its own (not Downloads), named after nothing the person sees.
    fn staged(self) -> bool {
        self != Purpose::Save
    }
}

#[derive(Clone, Debug)]
pub enum FileEvent {
    /// Sending side: listing what a batch holds (a big folder takes a moment). `queued`: batches
    /// waiting behind this one.
    Preparing { dir: Dir, id: u32, label: String, queued: u32, purpose: Purpose },
    /// A batch started (done = 0) or moved on; at most every 250 ms. `bytes_per_s` is the rate
    /// over the last few seconds; `queued` as above (always 0 when receiving).
    Progress { dir: Dir, id: u32, label: String, done: u64, total: u64, bytes_per_s: f64, queued: u32, purpose: Purpose },
    /// `items`: the top-level files / folders as saved (receiving side only). `skipped`: files
    /// that could not be opened for reading (sending side only). `secs`: how long it took.
    Done { dir: Dir, id: u32, label: String, total: u64, items: Vec<PathBuf>, skipped: u32, purpose: Purpose, secs: f64 },
    /// The batch stopped on an error; the receiving side keeps nothing of it.
    Failed { dir: Dir, id: u32, label: String, why: String },
    /// Cancelled by the person here (`by_peer` false) or on the other side; nothing is kept.
    Cancelled { dir: Dir, id: u32, label: String, by_peer: bool },
    /// Host: put these on the clipboard and press paste (a Paste batch came in, or FILE_PASTE
    /// asked for one received before).
    Paste(Vec<PathBuf>),
    /// Text from the other side (e.g. "nothing copied there").
    Notice(String),
    /// The connection is gone (session ended, network); no more events after this.
    Closed(String),
}

impl FileEvent {
    /// What to show the person (a toast, a log line); None for events that need nothing shown.
    /// The viewers show Preparing / Progress in the transfer bar instead (`is_progress`).
    pub fn message(&self) -> Option<String> {
        Some(match self {
            FileEvent::Preparing { dir, label, purpose, .. } => format!("正在准备{}{label}…", verb(*dir, *purpose)),
            FileEvent::Progress { dir, label, done, total, bytes_per_s, purpose, .. } => {
                let verb = verb(*dir, *purpose);
                if *done == 0 {
                    format!("正在{verb}{label}（{}）…", size(*total))
                } else {
                    format!("正在{verb}{label}：{:.0}%  {}/s", percent(*done, *total), size(*bytes_per_s as u64))
                }
            }
            FileEvent::Done { dir: Dir::Send, label, total, skipped, purpose, .. } => {
                let mut m = match purpose {
                    Purpose::Paste => format!("已粘贴{label}到对方电脑（{}）", size(*total)),
                    _ => format!("已发送{label}（{}）", size(*total)),
                };
                if *skipped > 0 {
                    m += &format!("，{skipped} 个文件无法读取，已跳过");
                }
                m
            }
            FileEvent::Done { dir: Dir::Recv, label, items, total, purpose, .. } => match purpose {
                Purpose::Save => {
                    let folder = items
                        .first()
                        .and_then(|p| p.parent())
                        // A drive itself has no name: D:\
                        .map(|p| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned()))
                        .unwrap_or_default();
                    format!("已接收{label}（{}），在「{folder}」文件夹", size(*total))
                }
                Purpose::Paste => format!("已收到要粘贴的{label}（{}）", size(*total)),
                Purpose::Fetch(_) => format!("{label}已传到本机（{}），正在粘贴", size(*total)),
            },
            FileEvent::Failed { dir, label, why, .. } => format!("{}{label}失败：{why}", dir.verb()),
            FileEvent::Cancelled { dir, label, by_peer: false, .. } => format!("已取消{}{label}", dir.verb()),
            FileEvent::Cancelled { dir: Dir::Send, label, by_peer: true, .. } => format!("对方取消了接收{label}"),
            FileEvent::Cancelled { dir: Dir::Recv, label, by_peer: true, .. } => format!("对方取消了发送{label}"),
            FileEvent::Notice(t) => t.clone(),
            FileEvent::Paste(_) | FileEvent::Closed(_) => return None,
        })
    }

    /// About a picture copied to the clipboard (Shelf::offer_image), not files.
    pub fn is_clip_image(&self) -> bool {
        let label = match self {
            FileEvent::Preparing { label, .. }
            | FileEvent::Progress { label, .. }
            | FileEvent::Done { label, .. }
            | FileEvent::Failed { label, .. }
            | FileEvent::Cancelled { label, .. } => label,
            _ => return false,
        };
        label.strip_prefix('「').and_then(|l| l.strip_suffix('」')) == Some(CLIP_IMAGE_NAME)
    }

    /// A batch under way (shown in the transfer bar rather than as a toast).
    pub fn is_progress(&self) -> bool {
        matches!(self, FileEvent::Preparing { .. } | FileEvent::Progress { .. })
    }

    /// One line for the log (client.log, host.log): starts, ends with time and rate, failures,
    /// cancels; None for progress in between.
    pub fn log_line(&self) -> Option<String> {
        let m = match self {
            FileEvent::Preparing { .. } => return None,
            FileEvent::Progress { done, .. } if *done > 0 => return None,
            FileEvent::Done { total, secs, .. } => {
                let rate = if *secs > 0.05 { format!("，平均 {}/s", size((*total as f64 / secs) as u64)) } else { String::new() };
                format!("{}，用时 {secs:.1} 秒{rate}", self.message().unwrap_or_default())
            }
            FileEvent::Paste(items) => format!("粘贴 {} 项：{}", items.len(), items.first().map(|p| p.display().to_string()).unwrap_or_default()),
            FileEvent::Closed(why) => format!("文件连接已关闭（{why}）"),
            _ => self.message()?,
        };
        Some(format!("files: {m}"))
    }
}

/// "发送", "接收", "粘贴"
fn verb(dir: Dir, purpose: Purpose) -> &'static str {
    match (dir, purpose) {
        (Dir::Send, Purpose::Paste) => "粘贴",
        _ => dir.verb(),
    }
}

/// "12.3 MB"
pub fn size(b: u64) -> String {
    let b = b as f64;
    if b < 1024.0 {
        format!("{b:.0} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", b / 1024.0 / 1024.0 / 1024.0)
    }
}

fn percent(done: u64, total: u64) -> f64 {
    if total > 0 {
        (done as f64 / total as f64 * 100.0).min(100.0)
    } else {
        0.0
    }
}

/// "剩余 8 秒", "剩余 2 分 5 秒", "剩余约 25 分", "剩余约 1 小时 20 分"
pub fn remaining(secs: f64) -> String {
    let s = secs.max(0.0).ceil() as u64;
    match s {
        0..=59 => format!("剩余 {} 秒", s.max(1)),
        60..=599 if s % 60 == 0 => format!("剩余 {} 分", s / 60),
        60..=599 => format!("剩余 {} 分 {} 秒", s / 60, s % 60),
        600..=3599 => format!("剩余约 {} 分", (s + 30) / 60),
        _ => format!("剩余约 {} 小时 {} 分", s / 3600, s % 3600 / 60),
    }
}

/// What went wrong with a file, in words for the person (no OS error codes).
pub fn io_why(e: &io::Error) -> String {
    #[cfg(windows)]
    match e.raw_os_error() {
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
        Some(32 | 33) => return "文件正被其他程序占用".into(),
        // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL
        Some(39 | 112) => return "磁盘空间不足".into(),
        _ => {}
    }
    match e.kind() {
        io::ErrorKind::StorageFull => "磁盘空间不足".into(),
        io::ErrorKind::QuotaExceeded => "超出磁盘配额".into(),
        io::ErrorKind::PermissionDenied => "没有权限".into(),
        io::ErrorKind::NotFound => "文件不存在（可能已被移动或删除）".into(),
        io::ErrorKind::ReadOnlyFilesystem => "磁盘是只读的".into(),
        io::ErrorKind::FileTooLarge => "文件太大，这个磁盘的格式存不下（如 FAT32 最大 4 GB）".into(),
        io::ErrorKind::InvalidFilename => "文件名在这台电脑上无效".into(),
        _ => e.to_string(),
    }
}

/// Free space for a new file under `dir` (the nearest existing ancestor if `dir` is not there
/// yet); None if it can't be told.
pub fn free_space(dir: &Path) -> Option<u64> {
    let mut p = dir;
    while fs::metadata(p).is_err() {
        p = p.parent()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        Some(st.f_bavail as u64 * st.f_frsize as u64)
    }
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut free = 0u64;
        unsafe { GetDiskFreeSpaceExW(&HSTRING::from(p.as_os_str()), Some(&mut free as *mut u64), None, None) }.ok()?;
        Some(free)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Why `total` bytes can't go into `dest`, if they can't.
fn space_problem(dest: &Path, total: u64) -> Option<String> {
    let free = free_space(dest)?;
    (total > free).then(|| format!("磁盘空间不足：需要 {}，只剩 {}", size(total), size(free)))
}

pub type EventFn = Arc<dyn Fn(FileEvent) + Send + Sync>;
/// Where a batch being received goes; asked at the start of each batch. `Purpose::Save`: the
/// Downloads folder; the others: a folder for staged files (a temp folder of the signed-in user),
/// in which each batch gets a fresh subfolder.
pub type DestFn = Arc<dyn Fn(Purpose) -> PathBuf + Send + Sync>;

static DOWNLOAD_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static STAGE_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

/// Overrides the Downloads destination directory (for mobile sandboxes).
pub fn set_download_dir(dir: PathBuf) {
    *DOWNLOAD_DIR.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(dir);
}

/// Overrides the staging directory for temporary file clipboard batches (for mobile sandboxes).
pub fn set_stage_dir(dir: PathBuf) {
    *STAGE_DIR.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(dir);
}

/// The user's Downloads folder ($HOME/Downloads, %USERPROFILE%\Downloads). The Windows app uses
/// the known-folder API instead (Downloads can be moved).
pub fn default_downloads() -> PathBuf {
    if let Some(dir) = DOWNLOAD_DIR.get().and_then(|m| m.lock().unwrap().clone()) {
        return dir;
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    home.unwrap_or_else(std::env::temp_dir).join("Downloads")
}

/// The folder chosen in the settings for received files, if one is and files can be put there
/// now (it may be on a drive that isn't plugged in: then they go to Downloads as before).
pub fn chosen_dir(cfg: &crate::config::Config) -> Option<PathBuf> {
    let dir = PathBuf::from(&cfg.save_dir);
    if cfg.save_dir.is_empty() || !dir.is_absolute() {
        return None;
    }
    match check_save_dir(&dir) {
        Ok(()) => Some(dir),
        Err(e) => {
            eprintln!("files: can't save to {}: {e}", dir.display());
            None
        }
    }
}

/// Whether files can be put into `dir` (made if it is gone): tries with an empty one.
pub fn check_save_dir(dir: &Path) -> std::io::Result<()> {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".uulan-{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Relaxed)));
    fs::OpenOptions::new().write(true).create_new(true).open(&probe)?;
    fs::remove_file(&probe)
}

/// The folder chosen in the settings, else Downloads, for saved batches; this process's temp
/// folder ("uulan-files") for staged ones.
pub fn default_dest(p: Purpose) -> PathBuf {
    match p {
        Purpose::Save => chosen_dir(&crate::config::Config::load()).unwrap_or_else(default_downloads),
        _ => STAGE_DIR
            .get()
            .and_then(|m| m.lock().unwrap().clone())
            .unwrap_or_else(|| stage_root(&std::env::temp_dir())),
    }
}

/// Where staged batches go under a temp folder.
pub fn stage_root(temp: &Path) -> PathBuf {
    temp.join("uulan-files")
}

/// Removes what earlier runs staged (they end with their session, but a crash leaves them).
pub fn clean_stage(root: &Path) {
    let _ = fs::remove_dir_all(root);
}

/// Rate over the last RATE_WINDOW (or since the start, if shorter). Times are `net::now_us`.
struct Meter {
    samples: VecDeque<(u64, u64)>,
}

impl Meter {
    fn new(at: u64) -> Self {
        Meter { samples: VecDeque::from([(at, 0)]) }
    }

    fn rate(&mut self, at: u64, done: u64) -> f64 {
        self.samples.push_back((at, done));
        // Keep the newest sample that is at least RATE_WINDOW old as the base.
        while self.samples.len() > 2 && at.saturating_sub(self.samples[1].0) >= RATE_WINDOW.as_micros() as u64 {
            self.samples.pop_front();
        }
        let (t0, d0) = self.samples[0];
        let dt = at.saturating_sub(t0) as f64 / 1e6;
        if dt > 0.0 {
            done.saturating_sub(d0) as f64 / dt
        } else {
            0.0
        }
    }
}

/// What the sending thread has to do.
enum Job {
    /// `ours`: a file this program keeps itself (a copied picture), read as this process;
    /// anything else with the `Browse` access, if the host has one.
    Batch { paths: Vec<PathBuf>, purpose: Purpose, ours: bool },
    /// What the viewer picked while browsing (FILE_FETCH `req`), read with the `Browse` access.
    Download { paths: Vec<PathBuf>, req: u32 },
    /// One file of the copied ones, from `offset` (at most `max_len` bytes when Some), for a FILE_GET stream request.
    Stream { req: u32, abs: PathBuf, rel: String, offset: u64, max_len: Option<u64>, ours: bool },
}

/// Jobs waiting to be sent, in order.
struct Outbox {
    jobs: VecDeque<(u32, Job)>,
    next_id: u32,
    open: bool,
}

/// The receiver stopped a batch of ours (FILE_CANCEL).
struct PeerStop {
    id: u32,
    by_user: bool,
    why: Option<String>,
}

/// A request of ours waiting for the host's answer.
enum Want {
    Listing { tx: Sender<Result<Vec<ListEntry>, String>>, got: Vec<ListEntry> },
    Stream(Arc<Pipe>),
    Fetch(Sender<Result<Vec<PathBuf>, String>>),
    /// FILE_PASTE: if the host no longer has that batch, these go again.
    Repaste { paths: Vec<PathBuf>, key: u64 },
    /// FILE_DIR: the parts so far.
    Dir { tx: Sender<Result<DirList, String>>, got: Option<DirList> },
    /// FILE_FETCH: until its batch starts (or the host says why not).
    Download { label: String },
}

/// The last paste batch sent (viewer): what it was pasted from (the clipboard's sequence number)
/// and whether it arrived, so the same copy is pasted again without sending it again.
struct PasteMemo {
    key: u64,
    id: u32,
    arrived: bool,
}

/// What `FileLink::paste` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteStart {
    /// The files are on their way; the host pastes them when they are in.
    Sending,
    /// They went before: the host pastes what it has.
    Again,
    /// The same copy is still on its way (it is pasted when it arrives).
    Busy,
    /// The link is closed.
    Closed,
}

struct Inner {
    w: Mutex<TcpStream>,
    /// The same socket, to shut it down without waiting for a write in progress.
    sock: TcpStream,
    out: Mutex<Outbox>,
    out_cv: Condvar,
    closed: AtomicBool,
    /// Batch being sent (0: none); set under the `out` lock.
    sending: AtomicU32,
    /// Batch being sent that the person here cancelled.
    cancel_send: AtomicU32,
    peer_stop: Mutex<Option<PeerStop>>,
    /// Batch being received (0: none) / that the person here cancelled.
    receiving: AtomicU32,
    cancel_recv: AtomicU32,
    /// Host: the copied files the viewer may ask for.
    shelf: Mutex<Option<Arc<Shelf>>>,
    /// Viewer: requests waiting for an answer.
    wants: Mutex<HashMap<u32, Want>>,
    next_req: AtomicU32,
    /// Host: paste batches received, for FILE_PASTE.
    pasted: Mutex<HashMap<u32, Vec<PathBuf>>>,
    /// Staged folders of this link (removed when it closes).
    staged: Mutex<Vec<PathBuf>>,
    /// Viewer: the last paste batch.
    paste_memo: Mutex<Option<PasteMemo>>,
    /// Host: what the viewer may browse (None: FILE_DIR / FILE_FETCH are refused).
    browse: Mutex<Option<Arc<Browse>>>,
    /// The link's events (a download the host refused is told with a Notice).
    ev: EventFn,
}

impl Inner {
    fn send(&self, ty: u8, payload: &[u8]) -> bool {
        let mut s = self.w.lock().unwrap();
        write_msg(&mut s, ty, payload).is_ok()
    }

    /// Sends from a thread that must not wait for the socket (the receive loop, a UI thread):
    /// the sending thread may be blocked on a full socket, holding the writer.
    fn post(self: &Arc<Self>, ty: u8, payload: Vec<u8>) {
        let me = self.clone();
        let _ = std::thread::Builder::new().name("files-post".into()).spawn(move || me.send(ty, &payload));
    }

    fn queued(&self) -> u32 {
        self.out.lock().unwrap().jobs.iter().filter(|(_, j)| !matches!(j, Job::Stream { .. })).count() as u32
    }

    /// Queues a job; its batch id (None once the link is closed). Stream requests jump ahead of
    /// queued batches so interactive virtual-clipboard reads do not wait behind queued downloads.
    fn push(&self, job: Job) -> Option<u32> {
        let mut o = self.out.lock().unwrap();
        if !o.open {
            return None;
        }
        o.next_id = o.next_id.wrapping_add(1).max(1);
        let id = o.next_id;
        let pos = if matches!(job, Job::Stream { .. }) {
            o.jobs.iter().position(|(_, j)| !matches!(j, Job::Stream { .. })).unwrap_or(o.jobs.len())
        } else {
            o.jobs.len()
        };
        o.jobs.insert(pos, (id, job));
        self.out_cv.notify_one();
        Some(id)
    }

    /// The next job to send (blocks); None once the link is closed.
    fn next_job(&self) -> Option<(u32, Job)> {
        let mut o = self.out.lock().unwrap();
        loop {
            if !o.open {
                return None;
            }
            if let Some(b) = o.jobs.pop_front() {
                self.sending.store(b.0, Relaxed);
                return Some(b);
            }
            o = self.out_cv.wait(o).unwrap();
        }
    }

    fn shut(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut o = self.out.lock().unwrap();
        o.open = false;
        o.jobs.clear();
        self.out_cv.notify_all();
    }

    /// Why batch `id` (being sent) has to stop, if it has to.
    fn stopped(&self, id: u32) -> Option<Stop> {
        if self.cancel_send.load(Relaxed) == id {
            return Some(Stop::Cancelled);
        }
        match self.peer_stop.lock().unwrap().as_ref() {
            Some(p) if p.id == id && p.by_user => Some(Stop::PeerCancelled),
            Some(p) if p.id == id => Some(Stop::PeerFailed(p.why.clone())),
            _ => None,
        }
    }

    /// A request id, with what to do with the answer (None once the link is closed).
    fn want(&self, w: Want) -> Option<u32> {
        let mut wants = self.wants.lock().unwrap();
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let mut req = self.next_req.fetch_add(1, Relaxed).wrapping_add(1).max(1);
        while wants.contains_key(&req) {
            req = self.next_req.fetch_add(1, Relaxed).wrapping_add(1).max(1);
        }
        wants.insert(req, w);
        Some(req)
    }

    /// Request `req` can't be served: whoever waits hears why.
    fn want_failed(&self, req: u32, why: String) {
        let w = self.wants.lock().unwrap().remove(&req);
        match w {
            Some(Want::Listing { tx, .. }) => {
                let _ = tx.send(Err(why));
            }
            Some(Want::Stream(p)) => p.finish(Err(why)),
            Some(Want::Fetch(tx)) => {
                let _ = tx.send(Err(why));
            }
            Some(Want::Repaste { paths, key }) => {
                // The host no longer has them: send them again.
                if let Some(id) = self.push(Job::Batch { paths, purpose: Purpose::Paste, ours: false }) {
                    *self.paste_memo.lock().unwrap() = Some(PasteMemo { key, id, arrived: false });
                }
            }
            Some(Want::Dir { tx, .. }) => {
                let _ = tx.send(Err(why));
            }
            Some(Want::Download { label }) => (self.ev)(FileEvent::Notice(format!("无法下载{label}：{why}"))),
            None => {}
        }
    }

    /// Every request still waiting fails (the link is gone).
    fn fail_wants(&self) {
        let reqs: Vec<u32> = self.wants.lock().unwrap().keys().copied().collect();
        for r in reqs {
            if let Some(w) = self.wants.lock().unwrap().remove(&r) {
                match w {
                    Want::Listing { tx, .. } => {
                        let _ = tx.send(Err("连接已断开".into()));
                    }
                    Want::Stream(p) => p.finish(Err("连接已断开".into())),
                    Want::Fetch(tx) => {
                        let _ = tx.send(Err("连接已断开".into()));
                    }
                    Want::Dir { tx, .. } => {
                        let _ = tx.send(Err("连接已断开".into()));
                    }
                    Want::Repaste { .. } | Want::Download { .. } => {}
                }
            }
        }
    }

    fn shelf(&self) -> Option<Arc<Shelf>> {
        self.shelf.lock().unwrap().clone()
    }

    fn browse(&self) -> Option<Arc<Browse>> {
        self.browse.lock().unwrap().clone()
    }

    /// Before this thread reads files copied here: as whoever copied them where the host runs as
    /// someone else (Windows service: SYSTEM, which could read what the user may not, and
    /// doesn't have their network drives). Lasts while the value lives.
    fn access(&self) -> Result<Option<Box<dyn std::any::Any>>, String> {
        self.browse().map(|b| (b.access)()).transpose()
    }
}

/// The most file data the connection keeps on its way at once (its send buffer). Left to
/// itself TCP grows that buffer until the router's or the Wi-Fi access point's queue is full, and
/// the session's video and input packets then wait in that queue behind file data: tens of
/// milliseconds on Wi-Fi. 256 KB adds at most ~2 ms at 1 Gbit/s (~5 ms at 400 Mbit/s) and still
/// fills a gigabit link whose round trip is under 2 ms.
const FILE_SNDBUF: usize = 256 << 10;

#[derive(Clone)]
pub struct FileLink(Arc<Inner>);

impl FileLink {
    /// Viewer side: opens the file connection for the session with `token`.
    pub fn connect(addr: SocketAddr, token: u32, dest: DestFn, ev: EventFn) -> anyhow::Result<FileLink> {
        use anyhow::{bail, Context};
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).context("无法连接被控端")?;
        let _ = s.set_nodelay(true);
        write_msg(&mut s, FILE_HELLO, &token.to_le_bytes())?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        match read_msg(&mut s) {
            Ok((FILE_HELLO, b)) if b.first() == Some(&0) => {}
            Ok((FILE_HELLO, b)) if b.first() == Some(&2) => bail!("这个被控端（命令行版）不支持文件传输"),
            Ok((FILE_HELLO, _)) => bail!("被控端拒绝了文件连接（会话已结束？）"),
            _ => bail!("被控端版本较旧，不支持文件传输，请更新它"),
        }
        s.set_read_timeout(None)?;
        Ok(Self::start(s, dest, ev)?)
    }

    /// Host side: reads the FILE_HELLO body (the first message, already read by the caller's
    /// accept loop), returns the token it carries.
    pub fn hello_token(body: &[u8]) -> Option<u32> {
        Reader::new(body).u32()
    }

    /// Host side, once the token checked out: replies to FILE_HELLO and starts the link.
    pub fn accept(mut s: TcpStream, dest: DestFn, ev: EventFn) -> anyhow::Result<FileLink> {
        let _ = s.set_nodelay(true);
        write_msg(&mut s, FILE_HELLO, &[0])?;
        Ok(Self::start(s, dest, ev)?)
    }

    /// Host side: the token did not match the current session.
    pub fn reject(mut s: TcpStream) {
        let _ = write_msg(&mut s, FILE_HELLO, &[1]);
        let _ = s.shutdown(Shutdown::Both);
    }

    fn start(s: TcpStream, dest: DestFn, ev: EventFn) -> io::Result<FileLink> {
        // A copied picture moves like a file, but as part of copy-paste: nothing to show for it.
        let ev: EventFn = Arc::new(move |e: FileEvent| {
            if !e.is_clip_image() {
                ev(e)
            }
        });
        // Both ends send (files go both ways), so both cap what is on its way.
        #[cfg(not(target_arch = "wasm32"))]
        let _ = socket2::SockRef::from(&s).set_send_buffer_size(FILE_SNDBUF);
        let (rd, sock) = (s.try_clone()?, s.try_clone()?);
        let inner = Arc::new(Inner {
            w: Mutex::new(s),
            sock,
            out: Mutex::new(Outbox { jobs: VecDeque::new(), next_id: 0, open: true }),
            out_cv: Condvar::new(),
            closed: AtomicBool::new(false),
            sending: AtomicU32::new(0),
            cancel_send: AtomicU32::new(0),
            peer_stop: Mutex::new(None),
            receiving: AtomicU32::new(0),
            cancel_recv: AtomicU32::new(0),
            shelf: Mutex::new(None),
            wants: Mutex::new(HashMap::new()),
            next_req: AtomicU32::new(0),
            pasted: Mutex::new(HashMap::new()),
            staged: Mutex::new(Vec::new()),
            paste_memo: Mutex::new(None),
            browse: Mutex::new(None),
            ev: ev.clone(),
        });
        let (i, e) = (inner.clone(), ev.clone());
        std::thread::Builder::new().name("files-rx".into()).spawn(move || recv_loop(&i, rd, dest, e))?;
        let i = inner.clone();
        std::thread::Builder::new().name("files-tx".into()).spawn(move || send_loop(&i, ev))?;
        Ok(FileLink(inner))
    }

    /// Queues files / folders to send (one batch).
    pub fn send(&self, paths: Vec<PathBuf>) -> bool {
        !paths.is_empty() && !self.is_closed() && self.0.push(Job::Batch { paths, purpose: Purpose::Save, ours: false }).is_some()
    }

    /// Viewer: paste `paths` on the host (copied here, the person pressed paste in the session).
    /// `key` tells copies apart (the clipboard's sequence number): pasting the same copy again
    /// asks the host to paste what it already has.
    pub fn paste(&self, paths: Vec<PathBuf>, key: u64) -> PasteStart {
        if paths.is_empty() || self.is_closed() {
            return PasteStart::Closed;
        }
        let mut memo = self.0.paste_memo.lock().unwrap();
        if let Some(m) = memo.as_ref().filter(|m| m.key == key) {
            if !m.arrived {
                return PasteStart::Busy;
            }
            let id = m.id;
            drop(memo);
            let Some(req) = self.0.want(Want::Repaste { paths, key }) else {
                return PasteStart::Closed;
            };
            let mut w = Writer::with_capacity(8);
            w.u32(req).u32(id);
            self.0.post(FILE_PASTE, w.0);
            return PasteStart::Again;
        }
        match self.0.push(Job::Batch { paths, purpose: Purpose::Paste, ours: false }) {
            Some(id) => {
                *memo = Some(PasteMemo { key, id, arrived: false });
                PasteStart::Sending
            }
            None => PasteStart::Closed,
        }
    }

    /// Sets the local copied files that the peer may ask for via FILE_LIST / FILE_GET.
    pub fn set_shelf(&self, shelf: Arc<Shelf>) {
        *self.0.shelf.lock().unwrap() = Some(shelf);
    }

    /// Host: lets the viewer browse this side's files and download them (FILE_DIR / FILE_FETCH).
    pub fn set_browse(&self, browse: Arc<Browse>) {
        *self.0.browse.lock().unwrap() = Some(browse);
    }

    /// Viewer: what is in the host's folder `path` ("" = the top level: places, drives / volumes),
    /// folders first; hidden files only with `hidden`. Blocks until the host answers, at most
    /// `timeout`.
    pub fn list_dir(&self, path: &str, hidden: bool, timeout: Duration) -> Result<DirList, String> {
        let (tx, rx) = mpsc::channel();
        let Some(req) = self.0.want(Want::Dir { tx, got: None }) else {
            return Err("文件传输连接已断开".into());
        };
        let mut w = Writer::with_capacity(path.len() + 8);
        w.u32(req).u8(if hidden { FILE_DIR_HIDDEN } else { 0 }).str16(path);
        self.0.post(FILE_DIR, w.0);
        let r = rx.recv_timeout(timeout);
        self.0.wants.lock().unwrap().remove(&req);
        r.unwrap_or_else(|_| Err("对方电脑没有回应".into()))
    }

    /// Viewer: has the host send `paths` (as `list_dir` gave them) into this side's Downloads, as
    /// one batch that shows like any other. If the host can't, a Notice says why.
    pub fn download(&self, paths: Vec<String>) -> bool {
        if paths.is_empty() || self.is_closed() {
            return false;
        }
        let first = paths[0].trim_end_matches(['/', '\\']);
        let first = first.rsplit(['/', '\\']).next().unwrap_or(first);
        let label = match paths.len() {
            1 => format!("「{first}」"),
            n => format!("「{first}」等 {n} 项"),
        };
        let Some(req) = self.0.want(Want::Download { label }) else {
            return false;
        };
        let mut w = Writer::with_capacity(64);
        w.u32(req).u16(paths.len().min(u16::MAX as usize) as u16);
        for p in paths.iter().take(u16::MAX as usize) {
            w.str16(p);
        }
        self.0.post(FILE_FETCH, w.0);
        true
    }

    /// Lists everything under the peer's copied item(s) `clip`, folders before their contents
    /// (blocks until the peer answers, at most `timeout`).
    pub fn list_clip(&self, clip: u32, timeout: Duration) -> Result<Vec<ListEntry>, String> {
        let (tx, rx) = mpsc::channel();
        let Some(req) = self.0.want(Want::Listing { tx, got: Vec::new() }) else {
            return Err("连接已断开".into());
        };
        let mut w = Writer::with_capacity(8);
        w.u32(req).u32(clip);
        self.0.post(FILE_LIST, w.0);
        let r = rx.recv_timeout(timeout);
        self.0.wants.lock().unwrap().remove(&req);
        r.unwrap_or_else(|_| Err("对方电脑没有回应".into()))
    }

    /// Opens file `index` of `list_clip(clip)` on the peer, read on demand as a stream (`size` as listed).
    pub fn open_clip_file(&self, clip: u32, index: u32, size: u64) -> ClipStream {
        ClipStream { link: self.0.clone(), clip, index, size, pos: 0, cur: None, eof: false }
    }

    /// Has the peer send everything in `clip` into a fresh staged folder; the receiver gets the
    /// top-level items saved there, or why not. The batch shows like any other (`Purpose::Fetch`).
    pub fn fetch_clip(&self, clip: u32) -> Receiver<Result<Vec<PathBuf>, String>> {
        let (tx, rx) = mpsc::channel();
        let Some(req) = self.0.want(Want::Fetch(tx)) else {
            // Link already closed: `want` returned None without inserting.
            let (etx, erx) = mpsc::channel();
            let _ = etx.send(Err("连接已断开".into()));
            return erx;
        };
        let mut w = Writer::with_capacity(20);
        w.u32(req).u32(clip).u32(FILE_GET_ALL).u64(0);
        self.0.post(FILE_GET, w.0);
        rx
    }

    /// Stops what is under way in `dir`: sending, the batch being sent and the ones queued
    /// behind it; receiving, the batch coming in (the sender is told to stop). A `Cancelled`
    /// event follows once the batch has stopped. False if there was nothing to cancel.
    pub fn cancel(&self, dir: Dir) -> bool {
        let i = &self.0;
        match dir {
            Dir::Send => {
                let mut o = i.out.lock().unwrap();
                let before = o.jobs.len();
                o.jobs.retain(|(_, j)| matches!(j, Job::Stream { .. }));
                let dropped = o.jobs.len() != before;
                let id = i.sending.load(Relaxed);
                if id != 0 {
                    i.cancel_send.store(id, Relaxed);
                }
                id != 0 || dropped
            }
            Dir::Recv => {
                let id = i.receiving.load(Relaxed);
                if id == 0 || i.cancel_recv.swap(id, Relaxed) == id {
                    return id != 0;
                }
                let mut w = Writer::with_capacity(8);
                w.u32(id).u8(FILE_CANCEL_USER).str16("");
                i.post(FILE_CANCEL, w.0);
                true
            }
        }
    }

    /// Text for the other side to show.
    pub fn notice(&self, text: &str) {
        self.0.post(FILE_NOTICE, text.as_bytes().to_vec());
    }

    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Relaxed)
    }

    pub fn close(&self) {
        self.0.shut();
        let _ = self.0.sock.shutdown(Shutdown::Both);
    }
}

// ---- sending ----------------------------------------------------------------------

struct Entry {
    rel: String,
    abs: PathBuf,
    size: u64,
    dir: bool,
    /// Last modified, ms since 1970 (0 unknown).
    modified_ms: u64,
}

fn modified_ms(md: &fs::Metadata) -> u64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// Files and folders under `paths`, folders before their contents. Symlinks inside folders are
/// skipped (they could point anywhere, or loop). Gives up early when `stop` says so.
fn collect(paths: &[PathBuf], stop: &dyn Fn() -> bool) -> Vec<Entry> {
    fn walk(abs: &Path, rel: &str, out: &mut Vec<Entry>, depth: u32, stop: &dyn Fn() -> bool) {
        if stop() {
            return;
        }
        let Ok(rd) = fs::read_dir(abs) else { return };
        let mut kids: Vec<_> = rd.flatten().collect();
        kids.sort_by_key(|k| k.file_name());
        for k in kids {
            let Ok(md) = k.metadata() else { continue }; // DirEntry::metadata does not follow links
            if md.file_type().is_symlink() {
                continue;
            }
            let name = k.file_name().to_string_lossy().into_owned();
            let rel = format!("{rel}/{name}");
            let modified_ms = modified_ms(&md);
            if md.is_dir() {
                out.push(Entry { rel: rel.clone(), abs: k.path(), size: 0, dir: true, modified_ms });
                if depth < 64 {
                    walk(&k.path(), &rel, out, depth + 1, stop);
                }
            } else if md.is_file() {
                out.push(Entry { rel, abs: k.path(), size: md.len(), dir: false, modified_ms });
            }
        }
    }
    let mut out = Vec::new();
    for p in paths {
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let Ok(md) = fs::metadata(p) else { continue };
        let modified_ms = modified_ms(&md);
        if md.is_dir() {
            out.push(Entry { rel: name.clone(), abs: p.clone(), size: 0, dir: true, modified_ms });
            walk(p, &name, &mut out, 1, stop);
        } else if md.is_file() {
            out.push(Entry { rel: name, abs: p.clone(), size: md.len(), dir: false, modified_ms });
        }
    }
    out
}

/// "a.txt", "照片（37 个文件）", "a.txt 等 3 项"; before the files are listed (`entries` None):
/// "照片", "a.txt 等 3 项".
fn label(paths: &[PathBuf], entries: Option<&[Entry]>) -> String {
    let name = |p: &PathBuf| p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
    let Some(entries) = entries else {
        let first = format!("「{}」", paths.first().map(name).unwrap_or_default());
        return match paths.len() {
            0 | 1 => first,
            n => format!("{first} 等 {n} 项"),
        };
    };
    let tops: Vec<&Entry> = entries.iter().filter(|e| !e.rel.contains('/')).collect();
    let files = entries.iter().filter(|e| !e.dir).count();
    let first = tops.first().map(|e| e.rel.clone()).unwrap_or_else(|| paths.first().map(name).unwrap_or_default());
    let first = format!("「{first}」");
    match tops.len() {
        0 | 1 if tops.first().is_some_and(|e| e.dir) => format!("{first}（{files} 个文件）"),
        0 | 1 => first,
        n => format!("{first} 等 {n} 项"),
    }
}

/// Why a batch being sent stopped before the end.
enum Stop {
    /// The person here cancelled.
    Cancelled,
    PeerCancelled,
    /// The receiver could not take it (its words, if it said).
    PeerFailed(Option<String>),
    /// Reading here went wrong.
    Error(String),
    Lost,
}

fn send_loop(link: &Inner, ev: EventFn) {
    while let Some((id, job)) = link.next_job() {
        match job {
            Job::Batch { paths, purpose, ours } => {
                let req = match purpose {
                    Purpose::Fetch(r) => Some(r),
                    _ => None,
                };
                let arrived = match if ours { Ok(None) } else { link.access() } {
                    Ok(_access) => send_batch(link, id, &paths, purpose, req, &ev),
                    Err(why) => {
                        if let Some(r) = req {
                            refuse(link, r, &why);
                        }
                        ev(FileEvent::Failed { dir: Dir::Send, id, label: label(&paths, None), why });
                        false
                    }
                };
                if purpose == Purpose::Paste {
                    let mut memo = link.paste_memo.lock().unwrap();
                    if memo.as_ref().is_some_and(|m| m.id == id) {
                        if arrived {
                            memo.as_mut().unwrap().arrived = true;
                        } else {
                            *memo = None;
                        }
                    }
                }
            }
            Job::Stream { req, abs, rel, offset, max_len, ours } => match if ours { Ok(None) } else { link.access() } {
                Ok(_access) => send_stream(link, id, req, &abs, &rel, offset, max_len, &ev),
                Err(why) => refuse(link, req, &why),
            },
            Job::Download { paths, req } => {
                // Read as whoever the host lets the viewer browse as (Windows service: the user).
                match link.browse().map(|b| (b.access)()) {
                    Some(Ok(_access)) => {
                        send_batch(link, id, &paths, Purpose::Save, Some(req), &ev);
                    }
                    Some(Err(why)) => refuse(link, req, &why),
                    None => refuse(link, req, NO_BROWSE),
                }
            }
        }
        link.sending.store(0, Relaxed);
    }
}

/// FILE_GET / FILE_FETCH can't be served (from the sending thread, which may write directly).
fn refuse(link: &Inner, req: u32, why: &str) {
    let mut w = Writer::with_capacity(8 + why.len());
    w.u32(req).str16(why);
    link.send(FILE_REQ_FAILED, &w.0);
}

/// FILE_BATCH: u32 id, u32 files, u64 total, str8 label, u8 purpose (+ u32 req).
fn batch_head(id: u32, files: u32, total: u64, label: &str, purpose: u8, req: Option<u32>) -> Vec<u8> {
    let mut w = Writer::with_capacity(64);
    w.u32(id).u32(files).u64(total).str8(label).u8(purpose);
    if let Some(r) = req {
        w.u32(r);
    }
    w.0
}

/// Reads up to `buf.len()` bytes, retrying on `Interrupted`.
fn read_retry(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match f.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

/// Sends a batch; true when all of it went (the receiver has it once it reads the end). `req`:
/// the peer's request it answers (FILE_GET, FILE_FETCH), told if there is nothing to send.
fn send_batch(link: &Inner, id: u32, paths: &[PathBuf], purpose: Purpose, req: Option<u32>, ev: &EventFn) -> bool {
    let dir = Dir::Send;
    let started = Instant::now();
    ev(FileEvent::Preparing { dir, id, label: label(paths, None), queued: link.queued(), purpose });
    let entries = collect(paths, &|| link.cancel_send.load(Relaxed) == id);
    let label = label(paths, Some(&entries));
    if link.cancel_send.load(Relaxed) == id {
        if let Some(r) = req {
            refuse(link, r, "发送已取消");
        }
        ev(FileEvent::Cancelled { dir, id, label, by_peer: false });
        return false;
    }
    if entries.is_empty() {
        let why: String = "没有可发送的文件（不存在或无法读取）".into();
        if let Some(r) = req {
            refuse(link, r, &why);
        }
        ev(FileEvent::Failed { dir, id, label, why });
        return false;
    }
    let total: u64 = entries.iter().map(|e| e.size).sum();
    let files = entries.iter().filter(|e| !e.dir).count() as u32;
    if !link.send(FILE_BATCH, &batch_head(id, files, total, &label, purpose.code(), req)) {
        ev(FileEvent::Failed { dir, id, label, why: "连接已断开".into() });
        return false;
    }
    ev(FileEvent::Progress { dir, id, label: label.clone(), done: 0, total, bytes_per_s: 0.0, queued: link.queued(), purpose });
    let mut meter = Meter::new(now_us());
    let mut last = Instant::now();
    let mut done = 0u64;
    let mut skipped = 0u32;
    let mut buf = vec![0u8; FILE_CHUNK];
    let stop: Option<Stop> = 'batch: {
        for e in &entries {
            if let Some(s) = link.stopped(id) {
                break 'batch Some(s);
            }
            let mut b = Writer::with_capacity(e.rel.len() + 16);
            if e.dir {
                b.u8(1).u64(0).str16(&e.rel);
                if !link.send(FILE_BEGIN, &b.0) {
                    break 'batch Some(Stop::Lost);
                }
                continue;
            }
            let mut f = match File::open(&e.abs) {
                Ok(f) => f,
                Err(err) => {
                    if files == 1 {
                        break 'batch Some(Stop::Error(format!("无法读取「{}」：{}", e.rel, io_why(&err))));
                    }
                    skipped += 1;
                    continue;
                }
            };
            b.u8(0).u64(e.size).str16(&e.rel);
            if !link.send(FILE_BEGIN, &b.0) {
                break 'batch Some(Stop::Lost);
            }
            // Exactly the size announced: a file that grows meanwhile is cut there, one that
            // shrank fails the batch (the receiver would get a short file).
            let mut left = e.size;
            while left > 0 {
                if let Some(s) = link.stopped(id) {
                    break 'batch Some(s);
                }
                let want = left.min(FILE_CHUNK as u64) as usize;
                let n = match read_retry(&mut f, &mut buf[..want]) {
                    Ok(0) => break 'batch Some(Stop::Error(format!("「{}」在发送过程中被修改了", e.rel))),
                    Ok(n) => n,
                    Err(err) => break 'batch Some(Stop::Error(format!("读取「{}」出错：{}", e.rel, io_why(&err)))),
                };
                if !link.send(FILE_DATA, &buf[..n]) {
                    break 'batch Some(Stop::Lost);
                }
                done += n as u64;
                left -= n as u64;
                if last.elapsed() >= PROGRESS_EVERY {
                    last = Instant::now();
                    let bytes_per_s = meter.rate(now_us(), done);
                    let (label, queued) = (label.clone(), link.queued());
                    ev(FileEvent::Progress { dir, id, label, done, total, bytes_per_s, queued, purpose });
                }
            }
            if !link.send(FILE_END, &[]) {
                break 'batch Some(Stop::Lost);
            }
        }
        None
    };
    let mut ps = link.peer_stop.lock().unwrap();
    if ps.as_ref().is_some_and(|p| p.id == id) {
        *ps = None;
    }
    drop(ps);
    let mut end = Writer::with_capacity(8);
    match &stop {
        None => end.u32(id).u8(FILE_END_OK),
        Some(Stop::Cancelled) => end.u32(id).u8(FILE_END_CANCELLED),
        Some(Stop::Error(why)) => end.u32(id).u8(FILE_END_FAILED).str16(why),
        Some(_) => end.u32(id).u8(FILE_END_FAILED),
    };
    if !matches!(stop, Some(Stop::Lost)) {
        link.send(FILE_BATCH_END, &end.0);
    }
    let all = stop.is_none();
    let secs = started.elapsed().as_secs_f64();
    ev(match stop {
        None => FileEvent::Done { dir, id, label, total: done, items: Vec::new(), skipped, purpose, secs },
        Some(Stop::Cancelled) => FileEvent::Cancelled { dir, id, label, by_peer: false },
        Some(Stop::PeerCancelled) => FileEvent::Cancelled { dir, id, label, by_peer: true },
        Some(Stop::PeerFailed(why)) => {
            let why = why.map(|w| format!("对方电脑上{w}")).unwrap_or_else(|| "对方停止了接收".into());
            FileEvent::Failed { dir, id, label, why }
        }
        Some(Stop::Error(why)) => FileEvent::Failed { dir, id, label, why },
        Some(Stop::Lost) => FileEvent::Failed { dir, id, label, why: "连接已断开".into() },
    });
    all
}

/// One copied file from `offset` (at most `max_len` bytes when Some), for a stream request: a
/// batch of one file (FILE_FOR_STREAM) whose bytes the peer hands to whoever reads the stream.
/// Nothing shows here but failures.
fn send_stream(link: &Inner, id: u32, req: u32, abs: &Path, rel: &str, offset: u64, max_len: Option<u64>, ev: &EventFn) {
    let label = format!("「{}」", rel.rsplit('/').next().unwrap_or(rel));
    let opened = File::open(abs).and_then(|mut f| {
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(offset.min(len)))?;
        let avail = len.saturating_sub(offset);
        let total = match max_len {
            Some(m) if m > 0 => avail.min(m),
            _ => avail,
        };
        Ok((f, total))
    });
    let total = opened.as_ref().map_or(0, |(_, n)| *n);
    if !link.send(FILE_BATCH, &batch_head(id, 1, total, &label, FILE_FOR_STREAM, Some(req))) {
        return;
    }
    let fail = |why: String| {
        let mut end = Writer::with_capacity(8 + why.len());
        end.u32(id).u8(FILE_END_FAILED).str16(&why);
        link.send(FILE_BATCH_END, &end.0);
        ev(FileEvent::Failed { dir: Dir::Send, id, label: label.clone(), why });
    };
    let (mut f, total) = match opened {
        Ok(x) => x,
        Err(e) => return fail(format!("无法读取「{rel}」：{}", io_why(&e))),
    };
    let mut b = Writer::with_capacity(rel.len() + 16);
    b.u8(0).u64(total).str16(rel);
    if !link.send(FILE_BEGIN, &b.0) {
        return;
    }
    let mut buf = vec![0u8; FILE_CHUNK];
    let mut left = total;
    while left > 0 {
        match link.stopped(id) {
            Some(Stop::Cancelled) => {
                let mut end = Writer::with_capacity(8);
                end.u32(id).u8(FILE_END_CANCELLED);
                link.send(FILE_BATCH_END, &end.0);
                return;
            }
            // The reader let go (skipped the file, closed the dialog): nothing to say.
            Some(_) => {
                let mut end = Writer::with_capacity(8);
                end.u32(id).u8(FILE_END_FAILED);
                link.send(FILE_BATCH_END, &end.0);
                return;
            }
            None => {}
        }
        let want = left.min(FILE_CHUNK as u64) as usize;
        let n = match read_retry(&mut f, &mut buf[..want]) {
            Ok(0) => return fail(format!("「{rel}」在发送过程中被修改了")),
            Ok(n) => n,
            Err(e) => return fail(format!("读取「{rel}」出错：{}", io_why(&e))),
        };
        if !link.send(FILE_DATA, &buf[..n]) {
            return;
        }
        left -= n as u64;
    }
    let mut ps = link.peer_stop.lock().unwrap();
    if ps.as_ref().is_some_and(|p| p.id == id) {
        *ps = None;
    }
    drop(ps);
    if link.send(FILE_END, &[]) {
        let mut end = Writer::with_capacity(8);
        end.u32(id).u8(FILE_END_OK);
        link.send(FILE_BATCH_END, &end.0);
    }
}

// ---- receiving --------------------------------------------------------------------

/// The file being written.
struct Cur {
    f: File,
    tmp: PathBuf,
    full: PathBuf,
    rel: String,
    expect: u64,
    got: u64,
}

struct Incoming {
    id: u32,
    label: String,
    total: u64,
    done: u64,
    purpose: Purpose,
    started: Instant,
    dest: PathBuf,
    /// Top-level name from the peer -> path it is saved under.
    tops: HashMap<String, PathBuf>,
    /// Top-level items created for this batch (removed if it does not complete).
    items: Vec<PathBuf>,
    cur: Option<Cur>,
    /// Stopped and reported (cancelled or failed): the rest of the batch is ignored.
    stopped: bool,
    meter: Meter,
    last: Instant,
}

impl Incoming {
    fn drop_partial(&mut self) {
        if let Some(c) = self.cur.take() {
            drop(c.f);
            let _ = fs::remove_file(c.tmp);
        }
    }

    /// Takes away everything this batch created.
    fn discard(&mut self) {
        self.drop_partial();
        for p in self.items.drain(..) {
            match fs::symlink_metadata(&p) {
                Ok(md) if md.is_dir() => {
                    let _ = fs::remove_dir_all(&p);
                }
                Ok(_) => {
                    let _ = fs::remove_file(&p);
                }
                Err(_) => {}
            }
        }
    }

    fn begin(&mut self, kind: u8, size: u64, path: &str) -> Result<(), String> {
        let comps = sanitize(path);
        let Some(top) = comps.first() else { return Err(format!("无效的文件名「{path}」")) };
        let base = match self.tops.get(top) {
            Some(p) => p.clone(),
            None => {
                fs::create_dir_all(&self.dest).map_err(|e| format!("无法创建「{}」：{}", self.dest.display(), io_why(&e)))?;
                let p = unique(&self.dest, top);
                self.tops.insert(top.clone(), p.clone());
                self.items.push(p.clone());
                p
            }
        };
        let full = comps[1..].iter().fold(base, |p, c| p.join(c));
        if kind == 1 {
            return fs::create_dir_all(&full).map_err(|e| format!("无法创建文件夹「{}」：{}", full.display(), io_why(&e)));
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("无法创建文件夹「{}」：{}", parent.display(), io_why(&e)))?;
        }
        let mut tmp = full.clone().into_os_string();
        tmp.push(PART);
        let tmp = PathBuf::from(tmp);
        let f = File::create(&tmp).map_err(|e| format!("无法写入「{}」：{}", full.display(), io_why(&e)))?;
        self.cur = Some(Cur { f, tmp, full, rel: path.to_string(), expect: size, got: 0 });
        Ok(())
    }

    fn data(&mut self, body: &[u8]) -> Result<(), String> {
        self.done += body.len() as u64;
        let Some(c) = self.cur.as_mut() else { return Ok(()) };
        c.got += body.len() as u64;
        if c.got > c.expect {
            return Err(format!("「{}」收到的数据比大小多", c.rel));
        }
        c.f.write_all(body).map_err(|e| format!("写入「{}」出错：{}", c.full.display(), io_why(&e)))
    }

    fn end_file(&mut self) -> Result<(), String> {
        let Some(c) = self.cur.take() else { return Ok(()) };
        if c.got != c.expect {
            let _ = fs::remove_file(&c.tmp);
            return Err(format!("「{}」没有收完整（{} / {}）", c.rel, size(c.got), size(c.expect)));
        }
        drop(c.f);
        let target = if c.full.exists() { unique(c.full.parent().unwrap_or(&self.dest), &file_name(&c.full)) } else { c.full };
        fs::rename(&c.tmp, &target).map_err(|e| format!("无法保存「{}」：{}", target.display(), io_why(&e)))
    }

    /// An error here: nothing is kept, the sender is told to stop, the person is told why.
    fn fail(&mut self, link: &Arc<Inner>, ev: &EventFn, why: String) {
        self.discard();
        self.stopped = true;
        let mut c = Writer::with_capacity(8 + why.len());
        c.u32(self.id).u8(FILE_CANCEL_ERROR).str16(&why);
        link.post(FILE_CANCEL, c.0);
        ev(FileEvent::Failed { dir: Dir::Recv, id: self.id, label: self.label.clone(), why });
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A single file coming in for a stream request: its bytes go to the reader's pipe.
struct StreamIn {
    id: u32,
    pipe: Arc<Pipe>,
    /// The reader let go and the sender was told to stop: the rest is dropped.
    stopped: bool,
}

/// The fresh folder a staged batch goes into, under `root`.
fn stage_dir(link: &Inner, root: &Path) -> PathBuf {
    static STAGE_SEQ: AtomicU32 = AtomicU32::new(0);
    let seq = STAGE_SEQ.fetch_add(1, Relaxed);
    let d = unique(root, &format!("{:x}-{seq}", crate::net::now_us()));
    link.staged.lock().unwrap().push(d.clone());
    d
}

/// A Fetch batch ended: whoever waits for it hears how.
fn fetched(link: &Inner, purpose: Purpose, r: Result<Vec<PathBuf>, String>) {
    if let Purpose::Fetch(req) = purpose {
        if let Some(Want::Fetch(tx)) = link.wants.lock().unwrap().remove(&req) {
            let _ = tx.send(r);
        }
    }
}

fn recv_loop(link: &Arc<Inner>, mut rd: TcpStream, dest: DestFn, ev: EventFn) {
    let mut inc: Option<Incoming> = None;
    let mut stream: Option<StreamIn> = None;
    let why = loop {
        let (ty, body) = match read_msg(&mut rd) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break "closed by the other side".into(),
            Err(e) => break e.to_string(),
        };
        // The person here cancelled the batch coming in (FileLink::cancel told the sender).
        if let Some(b) = inc.as_mut().filter(|b| !b.stopped && link.cancel_recv.load(Relaxed) == b.id) {
            b.discard();
            b.stopped = true;
            ev(FileEvent::Cancelled { dir: Dir::Recv, id: b.id, label: b.label.clone(), by_peer: false });
            fetched(link, b.purpose, Err("已取消".into()));
        }
        let mut r = Reader::new(&body);
        match ty {
            FILE_BATCH => {
                if let Some(mut old) = inc.take().filter(|b| !b.stopped) {
                    old.discard();
                    let why = "对方没有发完就开始了下一批".to_string();
                    fetched(link, old.purpose, Err(why.clone()));
                    ev(FileEvent::Failed { dir: Dir::Recv, id: old.id, label: old.label, why });
                }
                if let Some(old) = stream.take().filter(|s| !s.stopped) {
                    old.pipe.finish(Err("对方没有发完就开始了下一批".into()));
                }
                let (Some(id), Some(_count), Some(total), Some(label)) = (r.u32(), r.u32(), r.u64(), r.str8()) else {
                    continue;
                };
                let code = r.u8().unwrap_or(FILE_FOR_SAVE);
                let req = r.u32().unwrap_or(0);
                if code == FILE_FOR_STREAM {
                    match link.wants.lock().unwrap().remove(&req) {
                        Some(Want::Stream(pipe)) if !pipe.reader_gone() => stream = Some(StreamIn { id, pipe, stopped: false }),
                        // Nobody reads it any more: tell the sender to stop.
                        _ => {
                            let mut c = Writer::with_capacity(8);
                            c.u32(id).u8(FILE_CANCEL_USER).str16("");
                            link.post(FILE_CANCEL, c.0);
                        }
                    }
                    continue;
                }
                let purpose = match code {
                    FILE_FOR_PASTE => Purpose::Paste,
                    FILE_FOR_FETCH => Purpose::Fetch(req),
                    _ => Purpose::Save,
                };
                if purpose == Purpose::Save && req != 0 {
                    // A download under way: from here on it shows like any batch.
                    let mut wants = link.wants.lock().unwrap();
                    if matches!(wants.get(&req), Some(Want::Download { .. })) {
                        wants.remove(&req);
                    }
                }
                link.receiving.store(id, Relaxed);
                let root = dest(purpose);
                let dest = if purpose.staged() { stage_dir(link, &root) } else { root };
                let now = Instant::now();
                let mut b = Incoming {
                    id,
                    label: label.clone(),
                    total,
                    done: 0,
                    purpose,
                    started: now,
                    tops: HashMap::new(),
                    items: Vec::new(),
                    cur: None,
                    stopped: false,
                    meter: Meter::new(now_us()),
                    last: now,
                    dest,
                };
                ev(FileEvent::Progress { dir: Dir::Recv, id, label, done: 0, total, bytes_per_s: 0.0, queued: 0, purpose });
                if let Some(why) = space_problem(&b.dest, total) {
                    fetched(link, purpose, Err(why.clone()));
                    b.fail(link, &ev, why);
                }
                inc = Some(b);
            }
            FILE_BEGIN | FILE_DATA | FILE_END if stream.is_some() => {
                let s = stream.as_mut().unwrap();
                if s.stopped {
                    continue;
                }
                let ok = match ty {
                    FILE_DATA => s.pipe.push(&body),
                    _ => !s.pipe.reader_gone(),
                };
                if !ok {
                    s.stopped = true;
                    let mut c = Writer::with_capacity(8);
                    c.u32(s.id).u8(FILE_CANCEL_USER).str16("");
                    link.post(FILE_CANCEL, c.0);
                }
            }
            FILE_BEGIN | FILE_DATA | FILE_END => {
                let Some(b) = inc.as_mut().filter(|b| !b.stopped) else { continue };
                let res = match ty {
                    FILE_BEGIN => {
                        b.drop_partial();
                        match (r.u8(), r.u64(), r.u16()) {
                            (Some(kind), Some(size), Some(n)) => match r.bytes(n as usize) {
                                Some(p) => b.begin(kind, size, &String::from_utf8_lossy(p)),
                                None => Ok(()),
                            },
                            _ => Ok(()),
                        }
                    }
                    FILE_DATA => b.data(&body),
                    _ => b.end_file(),
                };
                match res {
                    Err(why) => {
                        fetched(link, b.purpose, Err(why.clone()));
                        b.fail(link, &ev, why);
                    }
                    Ok(()) if b.last.elapsed() >= PROGRESS_EVERY => {
                        b.last = Instant::now();
                        let bytes_per_s = b.meter.rate(now_us(), b.done);
                        let (id, label, done, total, purpose) = (b.id, b.label.clone(), b.done, b.total, b.purpose);
                        ev(FileEvent::Progress { dir: Dir::Recv, id, label, done, total, bytes_per_s, queued: 0, purpose });
                    }
                    Ok(()) => {}
                }
            }
            FILE_BATCH_END => {
                let (Some(id), Some(status)) = (r.u32(), r.u8()) else { continue };
                let why = r.str16().filter(|w| !w.is_empty());
                if let Some(s) = stream.take_if(|s| s.id == id) {
                    if !s.stopped {
                        s.pipe.finish(match status {
                            FILE_END_OK => Ok(()),
                            FILE_END_CANCELLED => Err("对方取消了发送".into()),
                            _ => Err(why.map(|w| format!("对方电脑上{w}")).unwrap_or_else(|| "对方中止了发送".into())),
                        });
                    }
                    continue;
                }
                let Some(mut b) = inc.take_if(|b| b.id == id) else { continue };
                let _ = link.receiving.compare_exchange(id, 0, Relaxed, Relaxed);
                if b.stopped {
                    continue; // reported already
                }
                let (id, label, purpose) = (b.id, b.label.clone(), b.purpose);
                match status {
                    FILE_END_OK if b.cur.is_none() => {
                        let secs = b.started.elapsed().as_secs_f64();
                        let items = std::mem::take(&mut b.items);
                        ev(FileEvent::Done { dir: Dir::Recv, id, label, total: b.done, items: items.clone(), skipped: 0, purpose, secs });
                        match purpose {
                            Purpose::Paste => {
                                link.pasted.lock().unwrap().insert(id, items.clone());
                                ev(FileEvent::Paste(items));
                            }
                            Purpose::Fetch(_) => fetched(link, purpose, Ok(items)),
                            Purpose::Save => {}
                        }
                    }
                    FILE_END_OK => {
                        b.discard();
                        let why = "最后一个文件没有收完整".to_string();
                        fetched(link, purpose, Err(why.clone()));
                        ev(FileEvent::Failed { dir: Dir::Recv, id, label, why });
                    }
                    FILE_END_CANCELLED => {
                        b.discard();
                        fetched(link, purpose, Err("对方取消了发送".into()));
                        ev(FileEvent::Cancelled { dir: Dir::Recv, id, label, by_peer: true });
                    }
                    _ => {
                        b.discard();
                        let why = why.map(|w| format!("对方电脑上{w}")).unwrap_or_else(|| "对方中止了发送".into());
                        fetched(link, purpose, Err(why.clone()));
                        ev(FileEvent::Failed { dir: Dir::Recv, id, label, why });
                    }
                }
            }
            FILE_CANCEL => {
                if let Some(id) = r.u32() {
                    let by_user = r.u8() == Some(FILE_CANCEL_USER);
                    let why = r.str16().filter(|w| !w.is_empty());
                    *link.peer_stop.lock().unwrap() = Some(PeerStop { id, by_user, why });
                }
            }
            FILE_NOTICE => ev(FileEvent::Notice(String::from_utf8_lossy(&body).into_owned())),
            // ---- copy-paste requests (host side) ----
            FILE_PASTE => {
                let (Some(req), Some(id)) = (r.u32(), r.u32()) else { continue };
                let items = link.pasted.lock().unwrap().get(&id).cloned().filter(|v| v.iter().all(|p| p.exists()));
                match items {
                    Some(items) => ev(FileEvent::Paste(items)),
                    None => req_failed(link, req, "对方电脑上已经没有这些文件"),
                }
            }
            FILE_LIST => {
                let (Some(req), Some(clip)) = (r.u32(), r.u32()) else { continue };
                let l = link.clone();
                let _ = std::thread::Builder::new().name("files-list".into()).spawn(move || serve_list(&l, req, clip));
            }
            FILE_GET => {
                let (Some(req), Some(clip), Some(index), Some(offset)) = (r.u32(), r.u32(), r.u32(), r.u64()) else { continue };
                let max_len = r.u64().filter(|&m| m > 0);
                let l = link.clone();
                let _ = std::thread::Builder::new().name("files-get".into()).spawn(move || serve_get(&l, req, clip, index, offset, max_len));
            }
            FILE_DIR => {
                let (Some(req), Some(flags), Some(path)) = (r.u32(), r.u8(), r.str16()) else { continue };
                let l = link.clone();
                let _ = std::thread::Builder::new().name("files-dir".into()).spawn(move || serve_dir(&l, req, &path, flags & FILE_DIR_HIDDEN != 0));
            }
            FILE_FETCH => {
                let (Some(req), Some(n)) = (r.u32(), r.u16()) else { continue };
                let paths: Vec<String> = (0..n).map_while(|_| r.str16()).collect();
                let l = link.clone();
                let _ = std::thread::Builder::new().name("files-fetch".into()).spawn(move || serve_fetch(&l, req, paths));
            }
            // ---- answers to our requests (viewer side) ----
            FILE_DIR_LIST => {
                let Some((req, last, part)) = dir_part(&body) else { continue };
                let mut wants = link.wants.lock().unwrap();
                if let Some(Want::Dir { got, .. }) = wants.get_mut(&req) {
                    add_part(got, part);
                    if last {
                        if let Some(Want::Dir { tx, got: Some(list) }) = wants.remove(&req) {
                            let _ = tx.send(Ok(list));
                        }
                    }
                }
            }
            FILE_LISTING => {
                let (Some(req), Some(flags), Some(n)) = (r.u32(), r.u8(), r.u32()) else { continue };
                let mut part = Vec::with_capacity(n.min(100_000) as usize);
                for _ in 0..n {
                    let (Some(kind), Some(size), Some(modified), Some(rel)) = (r.u8(), r.u64(), r.u64(), r.str16()) else { break };
                    part.push(ListEntry { rel, dir: kind == 1, size, modified_ms: modified });
                }
                let mut wants = link.wants.lock().unwrap();
                if let Some(Want::Listing { got, .. }) = wants.get_mut(&req) {
                    got.extend(part);
                    if flags & 1 != 0 {
                        if let Some(Want::Listing { tx, got }) = wants.remove(&req) {
                            let _ = tx.send(Ok(got));
                        }
                    }
                }
            }
            FILE_REQ_FAILED => {
                let (Some(req), Some(why)) = (r.u32(), r.str16()) else { continue };
                link.want_failed(req, why);
            }
            _ => {}
        }
    };
    if let Some(mut b) = inc.take().filter(|b| !b.stopped) {
        b.discard();
        fetched(link, b.purpose, Err("连接已断开".into()));
        ev(FileEvent::Failed { dir: Dir::Recv, id: b.id, label: b.label.clone(), why: "连接已断开".into() });
    }
    if let Some(s) = stream.take().filter(|s| !s.stopped) {
        s.pipe.finish(Err("连接已断开".into()));
    }
    link.shut();
    link.fail_wants();
    link.receiving.store(0, Relaxed);
    let _ = rd.shutdown(Shutdown::Both);
    // Staged files go with the link (the session): they were only there to be pasted.
    for d in link.staged.lock().unwrap().drain(..) {
        let _ = fs::remove_dir_all(d);
    }
    ev(FileEvent::Closed(why));
}

/// FILE_DIR_LIST: the request it answers, whether it is the last part, and the part.
fn dir_part(body: &[u8]) -> Option<(u32, bool, DirList)> {
    let mut r = Reader::new(body);
    let (req, flags, dir, parent, n) = (r.u32()?, r.u8()?, r.str16()?, r.str16()?, r.u32()?);
    let mut entries = Vec::with_capacity(n.min(100_000) as usize);
    for _ in 0..n {
        let (Some(kind), Some(size), Some(modified_ms), Some(name), Some(path)) = (r.u8(), r.u64(), r.u64(), r.str16(), r.str16()) else {
            break;
        };
        entries.push(DirEntry { name, path, kind: EntryKind::from_code(kind), size, modified_ms });
    }
    Some((req, flags & 1 != 0, DirList { dir, parent: (flags & 2 != 0).then_some(parent), entries }))
}

fn add_part(got: &mut Option<DirList>, part: DirList) {
    match got {
        Some(l) => l.entries.extend(part.entries),
        None => *got = Some(part),
    }
}

fn req_failed(link: &Arc<Inner>, req: u32, why: &str) {
    let mut w = Writer::with_capacity(8 + why.len());
    w.u32(req).str16(why);
    link.post(FILE_REQ_FAILED, w.0);
}

const CLIP_GONE: &str = "对方电脑上复制的内容已经变了，请在那里重新复制";

/// What is in `clip`, looked up with the host's access (Inner::access).
fn listing(link: &Inner, shelf: &Shelf, clip: u32) -> Result<Arc<Vec<Entry>>, String> {
    let _access = link.access()?;
    shelf.listing(clip).ok_or_else(|| CLIP_GONE.into())
}

/// FILE_LIST: the listing of a copied clip, in parts of at most ~900 KB.
fn serve_list(link: &Arc<Inner>, req: u32, clip: u32) {
    let Some(shelf) = link.shelf() else { return req_failed(link, req, "对方电脑不支持复制粘贴文件") };
    let entries = match listing(link, &shelf, clip) {
        Ok(entries) => entries,
        Err(why) => return req_failed(link, req, &why),
    };
    if entries.is_empty() {
        return req_failed(link, req, "复制的文件已不存在或无法读取");
    }
    let mut i = 0;
    loop {
        let mut body = Writer::with_capacity(64 * 1024);
        let mut n = 0u32;
        while i < entries.len() && body.0.len() < 900 * 1024 {
            let e = &entries[i];
            body.u8(e.dir as u8).u64(e.size).u64(e.modified_ms).str16(&e.rel);
            i += 1;
            n += 1;
        }
        let last = i >= entries.len();
        let mut w = Writer::with_capacity(body.0.len() + 9);
        w.u32(req).u8(last as u8).u32(n).bytes(&body.0);
        if !link.send(FILE_LISTING, &w.0) || last {
            return;
        }
    }
}

/// FILE_GET: every copied item as a Fetch batch, or one file of the listing as a stream.
fn serve_get(link: &Arc<Inner>, req: u32, clip: u32, index: u32, offset: u64, max_len: Option<u64>) {
    let Some(shelf) = link.shelf() else { return req_failed(link, req, "对方电脑不支持复制粘贴文件") };
    let job = if index == FILE_GET_ALL {
        match shelf.paths(clip) {
            Some((paths, ours)) => Job::Batch { paths, purpose: Purpose::Fetch(req), ours },
            None => return req_failed(link, req, CLIP_GONE),
        }
    } else {
        let ours = shelf.paths(clip).is_some_and(|(_, ours)| ours);
        let entries = match listing(link, &shelf, clip) {
            Ok(entries) => entries,
            Err(why) => return req_failed(link, req, &why),
        };
        match entries.get(index as usize).filter(|e| !e.dir) {
            Some(e) => Job::Stream { req, abs: e.abs.clone(), rel: e.rel.clone(), offset, max_len, ours },
            None => return req_failed(link, req, "要读取的文件不在复制的内容里"),
        }
    };
    if link.push(job).is_none() {
        req_failed(link, req, "连接已断开");
    }
}

const NO_BROWSE: &str = "对方电脑不支持浏览文件";

/// FILE_DIR: what is in `path`, in parts of at most ~900 KB.
fn serve_dir(link: &Arc<Inner>, req: u32, path: &str, hidden: bool) {
    let Some(browse) = link.browse() else { return req_failed(link, req, NO_BROWSE) };
    let list = match (browse.access)() {
        // The top level is only the check: `places` runs after the access ends (see Browse).
        Ok(access) if path.is_empty() => {
            drop(access);
            browse_dir(path, hidden, &browse)
        }
        Ok(_access) => browse_dir(path, hidden, &browse),
        Err(why) => Err(why),
    };
    let list = match list {
        Ok(l) => l,
        Err(why) => return req_failed(link, req, &why),
    };
    let mut i = 0;
    loop {
        let mut body = Writer::with_capacity(64 * 1024);
        let mut n = 0u32;
        while i < list.entries.len() && body.0.len() < 900 * 1024 {
            let e = &list.entries[i];
            body.u8(e.kind.code()).u64(e.size).u64(e.modified_ms).str16(&e.name).str16(&e.path);
            i += 1;
            n += 1;
        }
        let last = i >= list.entries.len();
        let flags = last as u8 | if list.parent.is_some() { 2 } else { 0 };
        let mut w = Writer::with_capacity(body.0.len() + list.dir.len() + 64);
        w.u32(req).u8(flags).str16(&list.dir).str16(list.parent.as_deref().unwrap_or("")).u32(n).bytes(&body.0);
        if !link.send(FILE_DIR_LIST, &w.0) || last {
            return;
        }
    }
}

/// FILE_FETCH: checks that what was picked is still there, then queues it to be sent.
fn serve_fetch(link: &Arc<Inner>, req: u32, paths: Vec<String>) {
    let Some(browse) = link.browse() else { return req_failed(link, req, NO_BROWSE) };
    let checked = (browse.access)().and_then(|_access| {
        let mut out = Vec::with_capacity(paths.len());
        for p in &paths {
            let path = PathBuf::from(p);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
            match fs::metadata(&path) {
                Ok(_) if path.file_name().is_none() => return Err(format!("不能下载整个「{p}」，请进去选里面的文件或文件夹")),
                Ok(_) => out.push(path),
                Err(e) => return Err(format!("「{name}」：{}", io_why(&e))),
            }
        }
        Ok(out)
    });
    match checked {
        Ok(paths) if !paths.is_empty() => {
            if link.push(Job::Download { paths, req }).is_none() {
                req_failed(link, req, "连接已断开");
            }
        }
        Ok(_) => req_failed(link, req, "没有选中任何文件"),
        Err(why) => req_failed(link, req, &why),
    }
}

// ---- browsing the host's files ----------------------------------------------------------

/// What a FILE_DIR_LIST entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Folder,
    /// A drive (Windows) or volume (Mac), at the top level.
    Drive,
    /// A folder with a name of its own at the top level (home, Desktop, Documents, Downloads).
    Place,
}

impl EntryKind {
    fn code(self) -> u8 {
        match self {
            EntryKind::File => FILE_ENTRY_FILE,
            EntryKind::Folder => FILE_ENTRY_FOLDER,
            EntryKind::Drive => FILE_ENTRY_DRIVE,
            EntryKind::Place => FILE_ENTRY_PLACE,
        }
    }

    fn from_code(c: u8) -> EntryKind {
        match c {
            FILE_ENTRY_FILE => EntryKind::File,
            FILE_ENTRY_DRIVE => EntryKind::Drive,
            FILE_ENTRY_PLACE => EntryKind::Place,
            _ => EntryKind::Folder,
        }
    }

    /// Opens into a listing (everything but a file).
    pub fn is_folder(self) -> bool {
        self != EntryKind::File
    }
}

/// One entry of a host folder: its name as shown and its path on the host.
#[derive(Clone, Debug, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub kind: EntryKind,
    /// Files only.
    pub size: u64,
    /// Last modified, ms since 1970 (0 unknown).
    pub modified_ms: u64,
}

/// A host folder as listed: `dir` "" is the top level; `parent` is where "up" goes ("" the top
/// level, None: already there).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DirList {
    pub dir: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
}

/// Host: what the viewer may browse.
pub struct Browse {
    /// The top level: places (Place) and drives / volumes (Drive), in the order shown. Called
    /// without `access` in effect: the Windows system host looks the signed-in user up as
    /// SYSTEM, which it can't while reading as that user (the list came back empty).
    pub places: Box<dyn Fn() -> Vec<DirEntry> + Send + Sync>,
    /// Called on a thread before it reads for the viewer; the access lasts while the value
    /// returned lives (the Windows system host reads as the signed-in user). Err: why not now.
    pub access: Box<dyn Fn() -> Result<Box<dyn std::any::Any>, String> + Send + Sync>,
}

impl Browse {
    /// Read as this process, top level from `places`.
    pub fn plain(places: impl Fn() -> Vec<DirEntry> + Send + Sync + 'static) -> Browse {
        Browse { places: Box::new(places), access: Box::new(|| Ok(Box::new(()))) }
    }
}

/// A place at the top level, if it exists here.
pub fn place(name: &str, path: &Path, kind: EntryKind) -> Option<DirEntry> {
    path.is_dir().then(|| DirEntry { name: name.into(), path: path.to_string_lossy().into_owned(), kind, size: 0, modified_ms: 0 })
}

/// Hidden here: a dot file, or (Windows) marked hidden / system.
fn is_hidden(name: &str, _md: Option<&fs::Metadata>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
        if _md.is_some_and(|m| m.file_attributes() & 0x6 != 0) {
            return true;
        }
    }
    name.starts_with('.')
}

/// The listing FILE_DIR answers with: `path` "" is `browse`'s top level.
pub fn browse_dir(path: &str, hidden: bool, browse: &Browse) -> Result<DirList, String> {
    if path.is_empty() {
        return Ok(DirList { dir: String::new(), parent: None, entries: (browse.places)() });
    }
    let mut dir = PathBuf::from(path);
    // "C:" is the current folder on drive C, not its root.
    if cfg!(windows) && path.len() == 2 && path.ends_with(':') {
        dir = PathBuf::from(format!("{path}\\"));
    }
    let shown = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
    let rd = fs::read_dir(&dir).map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied if cfg!(target_os = "macos") => {
            format!("对方 Mac 不让 uulan 打开「{shown}」：在那台 Mac 上弹出的提示里点「允许」，或到「系统设置 › 隐私与安全性」里给 uulan 访问权限")
        }
        io::ErrorKind::PermissionDenied => format!("没有权限打开「{shown}」"),
        io::ErrorKind::NotFound => format!("「{shown}」不存在（可能已被移动或删除）"),
        _ => format!("无法打开「{shown}」：{}", io_why(&e)),
    })?;
    let mut entries = Vec::new();
    for k in rd.flatten() {
        let name = k.file_name().to_string_lossy().into_owned();
        let link_md = k.metadata().ok();
        if !hidden && is_hidden(&name, link_md.as_ref()) {
            continue;
        }
        // Links show as what they point at (a broken one as a file of size 0).
        let path = k.path();
        let md = fs::metadata(&path).ok().or(link_md);
        let folder = md.as_ref().is_some_and(|m| m.is_dir());
        entries.push(DirEntry {
            name,
            path: path.to_string_lossy().into_owned(),
            kind: if folder { EntryKind::Folder } else { EntryKind::File },
            size: if folder { 0 } else { md.as_ref().map_or(0, |m| m.len()) },
            modified_ms: md.as_ref().map_or(0, modified_ms),
        });
    }
    entries.sort_by(|a, b| b.kind.is_folder().cmp(&a.kind.is_folder()).then_with(|| natural_cmp(&a.name, &b.name)));
    let parent = Some(dir.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    Ok(DirList { dir: dir.to_string_lossy().into_owned(), parent, entries })
}

/// Names the way Explorer / Finder sort them: case-insensitive, digit runs by value ("2" < "10").
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(c) = x.peek().copied().filter(char::is_ascii_digit) {
                    n.push(c);
                    x.next();
                }
                let mut m = String::new();
                while let Some(d) = y.peek().copied().filter(char::is_ascii_digit) {
                    m.push(d);
                    y.next();
                }
                let (nt, mt) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let o = nt.len().cmp(&mt.len()).then_with(|| nt.cmp(mt));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

// ---- copy-paste: streams, the host's copied files ------------------------------------

/// One entry of a copied clip's listing ('/'-separated path under the copied item).
#[derive(Clone, Debug, PartialEq)]
pub struct ListEntry {
    pub rel: String,
    pub dir: bool,
    pub size: u64,
    /// Last modified, ms since 1970 (0 unknown).
    pub modified_ms: u64,
}

/// Bytes on their way from the receive loop to a stream's reader; at most PIPE_CAP waiting
/// (the receive loop, and so the sender, waits for the reader).
pub struct Pipe {
    st: Mutex<PipeState>,
    cv: Condvar,
}

const PIPE_CAP: usize = 16 << 20;
/// Window size requested per FILE_GET stream request so slow readers never stall recv_loop.
const STREAM_WINDOW: u64 = 8 << 20;

#[derive(Default)]
struct PipeState {
    chunks: VecDeque<Vec<u8>>,
    /// Bytes of the front chunk already read.
    front: usize,
    bytes: usize,
    end: Option<Result<(), String>>,
    reader_gone: bool,
}

impl Pipe {
    fn new() -> Arc<Pipe> {
        Arc::new(Pipe { st: Mutex::new(PipeState::default()), cv: Condvar::new() })
    }

    /// False when the reader let go (the rest is not wanted).
    fn push(&self, data: &[u8]) -> bool {
        let mut st = self.st.lock().unwrap();
        while st.bytes >= PIPE_CAP && !st.reader_gone {
            st = self.cv.wait(st).unwrap();
        }
        if st.reader_gone {
            return false;
        }
        st.bytes += data.len();
        st.chunks.push_back(data.to_vec());
        self.cv.notify_all();
        true
    }

    fn finish(&self, r: Result<(), String>) {
        let mut st = self.st.lock().unwrap();
        if st.end.is_none() {
            st.end = Some(r);
        }
        self.cv.notify_all();
    }

    fn reader_gone(&self) -> bool {
        self.st.lock().unwrap().reader_gone
    }

    fn let_go(&self) {
        let mut st = self.st.lock().unwrap();
        st.reader_gone = true;
        st.chunks.clear();
        st.bytes = 0;
        self.cv.notify_all();
    }

    /// Blocks until there is something to read; Ok(0) at the end.
    fn read(&self, out: &mut [u8]) -> io::Result<usize> {
        let mut st = self.st.lock().unwrap();
        while st.bytes == 0 && st.end.is_none() {
            st = self.cv.wait(st).unwrap();
        }
        if st.bytes == 0 {
            return match st.end.as_ref().unwrap() {
                Ok(()) => Ok(0),
                Err(why) => Err(io::Error::other(why.clone())),
            };
        }
        let mut n = 0;
        while n < out.len() && st.bytes > 0 {
            let front = st.front;
            let c = st.chunks.front().unwrap();
            let len = c.len();
            let k = (len - front).min(out.len() - n);
            out[n..n + k].copy_from_slice(&c[front..front + k]);
            n += k;
            st.bytes -= k;
            if front + k == len {
                st.chunks.pop_front();
                st.front = 0;
            } else {
                st.front += k;
            }
        }
        self.cv.notify_all();
        Ok(n)
    }
}

struct StreamWindow {
    pipe: Arc<Pipe>,
    limit: u64,
    read: u64,
}

/// One copied file on the peer, read on demand (Windows virtual files): reads ask the peer in
/// bounded windows from the current position; seeking elsewhere drops what is under way.
pub struct ClipStream {
    link: Arc<Inner>,
    clip: u32,
    index: u32,
    size: u64,
    pos: u64,
    cur: Option<StreamWindow>,
    eof: bool,
}

impl ClipStream {
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn pos(&self) -> u64 {
        self.pos
    }

    /// Blocks until bytes arrive; Ok(0) at the end of the file.
    pub fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.eof {
            return Ok(0);
        }
        loop {
            if self.cur.is_none() {
                let p = Pipe::new();
                let Some(req) = self.link.want(Want::Stream(p.clone())) else {
                    return Err(io::Error::other("连接已断开"));
                };
                let mut w = Writer::with_capacity(28);
                w.u32(req).u32(self.clip).u32(self.index).u64(self.pos).u64(STREAM_WINDOW);
                self.link.post(FILE_GET, w.0);
                self.cur = Some(StreamWindow { pipe: p, limit: STREAM_WINDOW, read: 0 });
            }
            let w = self.cur.as_mut().unwrap();
            let n = w.pipe.read(out)?;
            if n > 0 {
                self.pos += n as u64;
                w.read += n as u64;
                return Ok(n);
            }
            let finished = self.cur.take().unwrap();
            if finished.read == finished.limit && self.pos < self.size {
                continue;
            }
            self.eof = true;
            return Ok(0);
        }
    }

    pub fn seek(&mut self, pos: u64) {
        if pos != self.pos {
            if let Some(w) = self.cur.take() {
                w.pipe.let_go();
            }
            self.pos = pos;
            self.eof = false;
        }
    }
}

impl Drop for ClipStream {
    fn drop(&mut self) {
        if let Some(w) = self.cur.take() {
            w.pipe.let_go();
        }
    }
}

/// Alias for `Shelf` (bidirectional clipboard file shelf).
pub type ClipShelf = Shelf;

/// Local copied files kept for the peer to list and fetch (last few copies).
pub struct Shelf {
    clips: Mutex<VecDeque<Clip>>,
    next: AtomicU32,
}

struct Clip {
    id: u32,
    paths: Vec<PathBuf>,
    listing: Option<Arc<Vec<Entry>>>,
    /// A picture kept as a file of ours (offer_image).
    ours: bool,
}

/// How many copies back the peer can still paste (one being pasted while another is copied).
const SHELF_KEEP: usize = 4;
/// Counting what was copied stops here (the announcement then says "unknown size").
const COUNT_BUDGET: Duration = Duration::from_millis(1500);

impl Default for Shelf {
    fn default() -> Self {
        // Ids differ between runs: a peer holding an old session's clip can't hit a new one.
        Shelf { clips: Mutex::new(VecDeque::new()), next: AtomicU32::new(crate::net::now_us() as u32 ^ std::process::id() << 16) }
    }
}

/// Pictures kept as files (offer_image) go with the shelf (the session ended).
impl Drop for Shelf {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Shelf {
    /// `paths` were copied: keeps them and returns what to announce to the peer (counting the
    /// files takes at most COUNT_BUDGET; top-level items are always complete).
    pub fn offer(&self, paths: Vec<PathBuf>) -> ClipFiles {
        let id = self.next.fetch_add(1, Relaxed).wrapping_add(1).max(1);
        let tops: Vec<(String, bool)> = paths
            .iter()
            .filter_map(|p| {
                let name = p.file_name()?.to_string_lossy().into_owned();
                let md = fs::metadata(p).ok()?;
                Some((name, md.is_dir()))
            })
            .collect();
        let t = Instant::now();
        let entries = collect(&paths, &|| t.elapsed() > COUNT_BUDGET);
        let complete = t.elapsed() <= COUNT_BUDGET;
        let files = entries.iter().filter(|e| !e.dir).count() as u32;
        let total = entries.iter().map(|e| e.size).sum();
        let mut clips = self.clips.lock().unwrap();
        keep(&mut clips, Clip { id, paths, listing: complete.then(|| Arc::new(entries)), ours: false });
        ClipFiles { id, tops, files: complete.then_some(files), total: complete.then_some(total), image: false }
    }

    /// A picture was copied (`png`: its PNG encoding): kept as a file for the peer to fetch, and
    /// announced as one (Clipboard format 2). None when it is too big to sync (MAX_CLIP_IMAGE)
    /// or can't be written.
    pub fn offer_image(&self, png: &[u8]) -> Option<ClipFiles> {
        if png.is_empty() || png.len() as u64 > MAX_CLIP_IMAGE {
            return None;
        }
        let id = self.next.fetch_add(1, Relaxed).wrapping_add(1).max(1);
        let dir = std::env::temp_dir().join(format!("{CLIP_IMAGE_DIR}{}", std::process::id())).join(id.to_string());
        let path = dir.join(CLIP_IMAGE_NAME);
        let written = {
            let _dirs = CLIP_IMAGE_DIRS.lock().unwrap();
            fs::create_dir_all(&dir).and_then(|()| fs::write(&path, png))
        };
        let mut clip = Clip { id, paths: vec![path], listing: None, ours: true };
        if written.is_err() {
            drop_image(&clip);
            return None;
        }
        clip.listing = Some(Arc::new(collect(&clip.paths, &|| false)));
        keep(&mut self.clips.lock().unwrap(), clip);
        Some(ClipFiles { id, tops: vec![(CLIP_IMAGE_NAME.into(), false)], files: Some(1), total: Some(png.len() as u64), image: true })
    }

    /// Drops all remembered clips (e.g. when clipboard is cleared or session ends).
    pub fn clear(&self) {
        for c in self.clips.lock().unwrap().drain(..) {
            drop_image(&c);
        }
    }

    /// The files of clip `id`, and whether they are ours (a picture).
    fn paths(&self, id: u32) -> Option<(Vec<PathBuf>, bool)> {
        self.clips.lock().unwrap().iter().find(|c| c.id == id).map(|c| (c.paths.clone(), c.ours))
    }

    /// The full listing of clip `id` (made once, then kept: FILE_GET indexes into it).
    fn listing(&self, id: u32) -> Option<Arc<Vec<Entry>>> {
        let paths = {
            let clips = self.clips.lock().unwrap();
            let c = clips.iter().find(|c| c.id == id)?;
            if let Some(l) = &c.listing {
                return Some(l.clone());
            }
            c.paths.clone()
        };
        let l = Arc::new(collect(&paths, &|| false));
        let mut clips = self.clips.lock().unwrap();
        let c = clips.iter_mut().find(|c| c.id == id)?;
        Some(c.listing.get_or_insert(l).clone())
    }
}

/// Adds a clip; the oldest ones make room.
fn keep(clips: &mut VecDeque<Clip>, clip: Clip) {
    clips.push_back(clip);
    while clips.len() > SHELF_KEEP {
        if let Some(old) = clips.pop_front() {
            drop_image(&old);
        }
    }
}

/// Pictures copied here are kept as files of ours (offer_image): gone with their clip, and with
/// the last one this process's folder.
fn drop_image(c: &Clip) {
    if !c.ours {
        return;
    }
    let _dirs = CLIP_IMAGE_DIRS.lock().unwrap();
    for p in &c.paths {
        let _ = fs::remove_file(p);
        for d in p.ancestors().skip(1).take(2) {
            let _ = fs::remove_dir(d);
        }
    }
}

/// A process keeps the pictures copied while it runs in a folder of its own, this and its id,
/// under the temp folder.
const CLIP_IMAGE_DIR: &str = "uulan-clip-";
/// Held while that folder is made or removed: every session of this process has its own `Shelf`.
static CLIP_IMAGE_DIRS: Mutex<()> = Mutex::new(());

/// Removes the copied pictures of earlier runs that didn't get to it (killed, or the computer was
/// shut down with a session open). Once at the start, in the background.
pub fn clean_clip_images() {
    let _ = std::thread::Builder::new().name("clean-clips".into()).spawn(|| clean_clip_images_in(&std::env::temp_dir()));
}

fn clean_clip_images_in(temp: &Path) {
    for e in fs::read_dir(temp).into_iter().flatten().flatten() {
        let pid = e.file_name().to_str().and_then(|n| n.strip_prefix(CLIP_IMAGE_DIR)?.parse::<u32>().ok());
        // Another uulan running now (the app beside the host, a second user) still needs its own.
        if pid.is_some_and(|pid| !process_runs(pid)) && e.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// Whether there is a process with this id; true if that can't be told.
fn process_runs(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let asked = |pid| unsafe { libc::kill(pid, 0) == 0 } || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
        i32::try_from(pid).is_ok_and(asked)
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
        use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            // One that has ended is still there while somebody holds a handle to it.
            Ok(p) => {
                let mut code = 0;
                let known = GetExitCodeProcess(p, &mut code).is_ok();
                let _ = CloseHandle(p);
                !known || code == STILL_ACTIVE.0 as u32
            }
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        true
    }
}

/// The name a copied picture goes by as a file (its transfer shows nothing: FileEvent::is_clip_image).
pub const CLIP_IMAGE_NAME: &str = "uulan-clipboard-image.png";

/// Pictures bigger than this (as PNG) are not synced through the clipboard.
pub const MAX_CLIP_IMAGE: u64 = 64 << 20;

/// Files on the host's clipboard, as announced to the viewer (Clipboard format 1).
#[derive(Clone, Debug, PartialEq)]
pub struct ClipFiles {
    pub id: u32,
    /// The copied items: name, is a folder.
    pub tops: Vec<(String, bool)>,
    /// Files in all (None: too many to count quickly).
    pub files: Option<u32>,
    pub total: Option<u64>,
    /// A copied picture (Clipboard format 2: one PNG file), not files.
    pub image: bool,
}

impl ClipFiles {
    /// Empty announcement (withdraws any remote virtual file offer on the peer).
    pub fn empty() -> ClipFiles {
        ClipFiles { id: 0, tops: Vec::new(), files: None, total: None, image: false }
    }

    /// The Clipboard (0x0A) payload: u8 format (1, or 2 for a picture), u32 id, u32 files, u64
    /// total (u32::MAX / u64::MAX: unknown), u16 n, n x (u8 is_folder, str16 name).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(32);
        w.u8(if self.image { CLIP_IMAGE } else { CLIP_FILES }).u32(self.id).u32(self.files.unwrap_or(u32::MAX)).u64(self.total.unwrap_or(u64::MAX));
        let mut n = 0u16;
        let mut names = Writer::default();
        for (name, dir) in &self.tops {
            if names.0.len() > 512 * 1024 || n == u16::MAX {
                break;
            }
            names.u8(*dir as u8).str16(name);
            n += 1;
        }
        w.u16(n).bytes(&names.0);
        w.0
    }

    /// From a Clipboard payload after the format byte.
    pub fn decode(b: &[u8]) -> Option<ClipFiles> {
        let mut r = Reader::new(b);
        let (id, files, total, n) = (r.u32()?, r.u32()?, r.u64()?, r.u16()?);
        let mut tops = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let dir = r.u8()? != 0;
            tops.push((r.str16()?, dir));
        }
        Some(ClipFiles {
            id,
            tops,
            files: (files != u32::MAX).then_some(files),
            total: (total != u64::MAX).then_some(total),
            image: false,
        })
    }

    /// From a Clipboard payload: format 1 (files) or 2 (a picture), then the rest.
    pub fn decode_msg(b: &[u8]) -> Option<ClipFiles> {
        let (&format, rest) = b.split_first()?;
        let mut c = match format {
            CLIP_FILES | CLIP_IMAGE => ClipFiles::decode(rest)?,
            _ => return None,
        };
        c.image = format == CLIP_IMAGE;
        // A picture is exactly one file.
        (!c.image || (c.tops.len() == 1 && !c.tops[0].1)).then_some(c)
    }

    /// "「a.txt」", "「照片」", "「a.txt」等 3 项"
    pub fn label(&self) -> String {
        let first = self.tops.first().map(|t| t.0.as_str()).unwrap_or("");
        match self.tops.len() {
            0 | 1 => format!("「{first}」"),
            n => format!("「{first}」等 {n} 项"),
        }
    }
}

/// True when `sc` pressed now (with the scancodes in `held` down, as sent to the host) is the
/// host's paste shortcut: V with only Ctrl (Windows) / only Command (Mac) held.
pub fn is_paste_combo(held: &[u16], sc: u16, host_os: u8) -> bool {
    const V: u16 = 0x2F;
    const CTRL: [u16; 2] = [0x1D, 0xE01D];
    const CMD: [u16; 2] = [0xE05B, 0xE05C];
    const OTHERS: [u16; 4] = [0x2A, 0x36, 0x38, 0xE038]; // Shift, Alt / Option
    if sc != V {
        return false;
    }
    let (want, not): (&[u16], &[u16]) = if host_os == OS_WINDOWS { (&CTRL, &CMD) } else { (&CMD, &CTRL) };
    held.iter().any(|k| want.contains(k)) && !held.iter().any(|k| not.contains(k) || OTHERS.contains(k))
}

// ---- the transfer bar --------------------------------------------------------------

/// What the viewers' transfer bar shows: the batch under way in each direction. Fed with the
/// link's events (on the UI thread); `rows` gives the text and progress to draw.
#[derive(Default)]
pub struct Transfers {
    active: Vec<Active>,
}

struct Active {
    dir: Dir,
    id: u32,
    purpose: Purpose,
    label: String,
    done: u64,
    total: u64,
    rate: f64,
    queued: u32,
    preparing: bool,
    cancelling: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub dir: Dir,
    /// "↑ 发送「照片」（37 个文件）"
    pub title: String,
    /// "1.2 GB / 3.4 GB  ·  12.3 MB/s  ·  剩余 1 分 20 秒"
    pub detail: String,
    /// 0..=1; None while the files are being listed (an indeterminate bar).
    pub fraction: Option<f32>,
    /// Cancel was pressed already (draw the button disabled).
    pub cancelling: bool,
}

impl Transfers {
    /// Takes in an event; true when the rows changed.
    pub fn apply(&mut self, e: &FileEvent) -> bool {
        match e {
            FileEvent::Preparing { dir, id, label, queued, purpose } => {
                let a = self.slot(*dir, *id, label);
                a.preparing = true;
                a.queued = *queued;
                a.purpose = *purpose;
                true
            }
            FileEvent::Progress { dir, id, label, done, total, bytes_per_s, queued, purpose } => {
                let a = self.slot(*dir, *id, label);
                a.preparing = false;
                a.purpose = *purpose;
                (a.done, a.total, a.rate, a.queued) = (*done, *total, *bytes_per_s, *queued);
                true
            }
            FileEvent::Done { dir, id, .. } | FileEvent::Failed { dir, id, .. } | FileEvent::Cancelled { dir, id, .. } => {
                let n = self.active.len();
                self.active.retain(|a| !(a.dir == *dir && a.id == *id));
                self.active.len() != n
            }
            FileEvent::Closed(_) => self.clear(),
            FileEvent::Notice(_) | FileEvent::Paste(_) => false,
        }
    }

    /// The row for (`dir`, `id`), replacing an older batch's in that direction.
    fn slot(&mut self, dir: Dir, id: u32, label: &str) -> &mut Active {
        match self.active.iter().position(|a| a.dir == dir) {
            Some(k) if self.active[k].id == id => {}
            Some(k) => self.active[k] = Active::new(dir, id),
            None => {
                self.active.push(Active::new(dir, id));
                self.active.sort_by_key(|a| a.dir == Dir::Recv);
            }
        }
        let k = self.active.iter().position(|a| a.dir == dir).unwrap();
        let a = &mut self.active[k];
        if a.label != label {
            a.label = label.to_string();
        }
        a
    }

    /// The person pressed cancel on `dir`'s row: drawn as cancelling until the batch stops.
    pub fn set_cancelling(&mut self, dir: Dir) -> bool {
        let mut changed = false;
        for a in self.active.iter_mut().filter(|a| a.dir == dir && !a.cancelling) {
            a.cancelling = true;
            changed = true;
        }
        changed
    }

    pub fn is_active(&self) -> bool {
        !self.active.is_empty()
    }

    /// Directions with a batch under way.
    pub fn dirs(&self) -> Vec<Dir> {
        self.active.iter().map(|a| a.dir).collect()
    }

    pub fn clear(&mut self) -> bool {
        let had = !self.active.is_empty();
        self.active.clear();
        had
    }

    pub fn rows(&self) -> Vec<Row> {
        self.active.iter().map(Active::row).collect()
    }

    /// For the Mac viewer: [{dir: "send"|"recv", title, detail, fraction (or null), cancelling}].
    pub fn to_json(&self) -> Value {
        let rows: Vec<Value> = self
            .rows()
            .into_iter()
            .map(|r| {
                json!({
                    "dir": if r.dir == Dir::Send { "send" } else { "recv" },
                    "title": r.title,
                    "detail": r.detail,
                    "fraction": r.fraction,
                    "cancelling": r.cancelling,
                })
            })
            .collect();
        Value::Array(rows)
    }
}

impl Active {
    fn new(dir: Dir, id: u32) -> Self {
        let purpose = Purpose::Save;
        Active { dir, id, purpose, label: String::new(), done: 0, total: 0, rate: 0.0, queued: 0, preparing: false, cancelling: false }
    }

    fn row(&self) -> Row {
        let arrow = if self.dir == Dir::Send { "↑" } else { "↓" };
        let title = format!("{arrow} {}{}", verb(self.dir, self.purpose), self.label);
        let mut parts = Vec::new();
        if self.cancelling {
            parts.push("正在取消…".to_string());
        } else if self.preparing {
            parts.push("正在统计文件…".to_string());
        } else {
            parts.push(format!("{} / {}", size(self.done), size(self.total)));
            if self.rate >= 1.0 {
                parts.push(format!("{}/s", size(self.rate as u64)));
                if self.done < self.total {
                    parts.push(remaining((self.total - self.done) as f64 / self.rate));
                }
            }
        }
        if self.queued > 0 {
            parts.push(format!("另有 {} 批排队", self.queued));
        }
        let fraction = (!self.preparing).then(|| (percent(self.done, self.total) / 100.0) as f32);
        Row { dir: self.dir, title, detail: parts.join("  ·  "), fraction, cancelling: self.cancelling }
    }
}

// ---- names ------------------------------------------------------------------------

/// Path components that are safe to create under the destination: no "..", no roots or drive
/// letters, no characters Windows can't store, no reserved device names.
pub fn sanitize(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in path.split(['/', '\\']) {
        if c.is_empty() || c == "." {
            continue;
        }
        if c == ".." {
            return Vec::new();
        }
        let mut s: String = c
            .chars()
            .map(|ch| match ch {
                '\0'..='\x1f' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
                _ => ch,
            })
            .collect();
        while s.ends_with('.') || s.ends_with(' ') {
            s.pop();
        }
        if s == ".." {
            return Vec::new();
        }
        if s.is_empty() {
            s.push('_');
        }
        let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            s.insert(0, '_');
        }
        if s.len() > 240 {
            let mut n = 240;
            while !s.is_char_boundary(n) {
                n -= 1;
            }
            s.truncate(n);
        }
        out.push(s);
    }
    out
}

/// `dir/name`, or `dir/stem (n).ext` with the first n that is free.
pub fn unique(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !exists(&p) {
        return p;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..10_000 {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !exists(&p) {
            return p;
        }
    }
    dir.join(format!("{stem} ({}){ext}", crate::net::now_us()))
}

fn exists(p: &Path) -> bool {
    let mut part = p.as_os_str().to_owned();
    part.push(PART);
    fs::symlink_metadata(p).is_ok() || fs::symlink_metadata(PathBuf::from(part)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc::{channel, Receiver, Sender};

    #[test]
    fn sanitizes_paths() {
        assert_eq!(sanitize("a/b/c.txt"), ["a", "b", "c.txt"]);
        assert_eq!(sanitize("../etc/passwd"), Vec::<String>::new());
        assert_eq!(sanitize("a/../../b"), Vec::<String>::new());
        assert_eq!(sanitize("/abs//x"), ["abs", "x"]);
        assert_eq!(sanitize("C:\\Windows\\x"), ["C_", "Windows", "x"]);
        assert_eq!(sanitize("what?.txt "), ["what_.txt"]);
        assert_eq!(sanitize("con.txt"), ["_con.txt"]);
        assert_eq!(sanitize("COM1"), ["_COM1"]);
        assert_eq!(sanitize("COMPUTER"), ["COMPUTER"]);
        assert_eq!(sanitize("..."), ["_"]);
        assert_eq!(sanitize(".. "), ["_"]);
        assert_eq!(sanitize("a/../b"), Vec::<String>::new());
        assert_eq!(sanitize("中文目录/测试 (1) [a&b] #2.txt"), ["中文目录", "测试 (1) [a&b] #2.txt"]);
    }

    pub(super) fn tmpdir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Relaxed);
        let d = std::env::temp_dir().join(format!("uulan-files-{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Names in `d` (to check nothing was left behind).
    fn listing(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn chosen_folder_is_used_only_when_it_works() {
        let d = tmpdir("chosen");
        let cfg = |p: &Path| crate::config::Config { save_dir: p.to_str().unwrap().into(), ..Default::default() };
        assert_eq!(chosen_dir(&Default::default()), None);
        assert_eq!(chosen_dir(&cfg(Path::new("relative/folder"))), None);
        // Gone since: made again. The try leaves nothing behind.
        let dir = d.join("收到的文件");
        assert_eq!(chosen_dir(&cfg(&dir)), Some(dir.clone()));
        assert_eq!(listing(&dir), Vec::<String>::new());
        // Can't be a folder (here: a file is in the way), like a drive that is unplugged.
        fs::write(d.join("file"), b"x").unwrap();
        assert_eq!(chosen_dir(&cfg(&d.join("file/sub"))), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unique_names() {
        let d = tmpdir("unique");
        assert_eq!(unique(&d, "a.txt"), d.join("a.txt"));
        fs::write(d.join("a.txt"), b"x").unwrap();
        assert_eq!(unique(&d, "a.txt"), d.join("a (1).txt"));
        fs::write(d.join("a (1).txt.uulanpart"), b"x").unwrap();
        assert_eq!(unique(&d, "a.txt"), d.join("a (2).txt"));
        fs::create_dir(d.join("dir")).unwrap();
        assert_eq!(unique(&d, "dir"), d.join("dir (1)"));
        assert_eq!(unique(&d, ".hidden"), d.join(".hidden"));
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn rate_over_recent_seconds() {
        let t = 5_000_000;
        let mut m = Meter::new(t);
        assert_eq!(m.rate(t, 0), 0.0);
        assert_eq!(m.rate(t + 1_000_000, 100), 100.0);
        assert_eq!(m.rate(t + 2_000_000, 200), 100.0);
        // Fast for 4 s: the first slow second drops out of the window.
        let mut done = 200;
        for s in 3..=6 {
            done += 1000;
            m.rate(t + s * 1_000_000, done);
        }
        assert_eq!(m.rate(t + 7_000_000, done + 1000), 1000.0);
        // Stalled: the rate falls towards 0.
        assert!(m.rate(t + 12_000_000, done + 1000) < 400.0);
    }

    #[test]
    fn remaining_time() {
        assert_eq!(remaining(0.2), "剩余 1 秒");
        assert_eq!(remaining(8.0), "剩余 8 秒");
        assert_eq!(remaining(120.0), "剩余 2 分");
        assert_eq!(remaining(125.0), "剩余 2 分 5 秒");
        assert_eq!(remaining(25.0 * 60.0 + 10.0), "剩余约 25 分");
        assert_eq!(remaining(4800.0), "剩余约 1 小时 20 分");
    }

    #[test]
    fn free_space_and_space_check() {
        let d = tmpdir("space");
        let free = free_space(&d.join("not/there/yet")).expect("free space");
        assert!(free > 0);
        assert_eq!(space_problem(&d, 1), None);
        let why = space_problem(&d, u64::MAX / 2).unwrap();
        assert!(why.starts_with("磁盘空间不足：需要"), "{why}");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn readable_errors() {
        assert_eq!(io_why(&io::Error::from(io::ErrorKind::PermissionDenied)), "没有权限");
        assert_eq!(io_why(&io::Error::from(io::ErrorKind::StorageFull)), "磁盘空间不足");
        #[cfg(unix)]
        assert_eq!(io_why(&io::Error::from_raw_os_error(libc::ENOSPC)), "磁盘空间不足");
    }

    #[test]
    fn transfer_rows() {
        let mut t = Transfers::default();
        let label = "「照片」（3 个文件）".to_string();
        let purpose = Purpose::Save;
        assert!(t.apply(&FileEvent::Preparing { dir: Dir::Send, id: 1, label: "「照片」".into(), queued: 1, purpose }));
        let r = &t.rows()[0];
        assert_eq!((r.title.as_str(), r.detail.as_str(), r.fraction), ("↑ 发送「照片」", "正在统计文件…  ·  另有 1 批排队", None));
        let mb = 1024 * 1024;
        let p = FileEvent::Progress { dir: Dir::Send, id: 1, label: label.clone(), done: 25 * mb, total: 100 * mb, bytes_per_s: 10.0 * mb as f64, queued: 0, purpose };
        t.apply(&p);
        let r = &t.rows()[0];
        assert_eq!(r.title, "↑ 发送「照片」（3 个文件）");
        assert_eq!(r.detail, "25.0 MB / 100.0 MB  ·  10.0 MB/s  ·  剩余 8 秒");
        assert_eq!(r.fraction, Some(0.25));
        // Receiving shows below sending, whatever came first.
        t.apply(&FileEvent::Progress { dir: Dir::Recv, id: 7, label: "「a.txt」".into(), done: 0, total: 5, bytes_per_s: 0.0, queued: 0, purpose });
        assert_eq!(t.dirs(), [Dir::Send, Dir::Recv]);
        assert_eq!(t.rows()[1].detail, "0 B / 5 B");
        assert!(t.set_cancelling(Dir::Send));
        t.apply(&p); // a progress event already on its way does not undo it
        assert_eq!(t.rows()[0].detail, "正在取消…");
        // The end of another batch id changes nothing; the end of this one removes the row.
        assert!(!t.apply(&FileEvent::Cancelled { dir: Dir::Send, id: 2, label: label.clone(), by_peer: false }));
        assert!(t.apply(&FileEvent::Cancelled { dir: Dir::Send, id: 1, label, by_peer: false }));
        assert_eq!(t.dirs(), [Dir::Recv]);
        assert_eq!(t.to_json()[0]["dir"], "recv");
        assert!(t.apply(&FileEvent::Closed("gone".into())));
        assert!(!t.is_active());
        // A paste shows as such.
        t.apply(&FileEvent::Progress { dir: Dir::Send, id: 3, label: "「a.txt」".into(), done: 0, total: 5, bytes_per_s: 0.0, queued: 0, purpose: Purpose::Paste });
        assert_eq!(t.rows()[0].title, "↑ 粘贴「a.txt」");
    }

    #[test]
    fn messages() {
        let l = "「a.txt」".to_string();
        let m = |e: FileEvent| e.message().unwrap();
        assert_eq!(m(FileEvent::Cancelled { dir: Dir::Send, id: 1, label: l.clone(), by_peer: false }), "已取消发送「a.txt」");
        assert_eq!(m(FileEvent::Cancelled { dir: Dir::Recv, id: 1, label: l.clone(), by_peer: true }), "对方取消了发送「a.txt」");
        assert_eq!(m(FileEvent::Failed { dir: Dir::Send, id: 1, label: l.clone(), why: "连接已断开".into() }), "发送「a.txt」失败：连接已断开");
        let done = FileEvent::Done { dir: Dir::Send, id: 1, label: l.clone(), total: 2048, items: Vec::new(), skipped: 2, purpose: Purpose::Save, secs: 2.0 };
        assert_eq!(m(done.clone()), "已发送「a.txt」（2.0 KB），2 个文件无法读取，已跳过");
        assert_eq!(done.log_line().unwrap(), "files: 已发送「a.txt」（2.0 KB），2 个文件无法读取，已跳过，用时 2.0 秒，平均 1.0 KB/s");
        let paste = FileEvent::Done { dir: Dir::Send, id: 1, label: l.clone(), total: 5, items: Vec::new(), skipped: 0, purpose: Purpose::Paste, secs: 0.0 };
        assert_eq!(m(paste), "已粘贴「a.txt」到对方电脑（5 B）");
        let start = FileEvent::Progress { dir: Dir::Recv, id: 1, label: l.clone(), done: 0, total: 5, bytes_per_s: 0.0, queued: 0, purpose: Purpose::Save };
        assert_eq!(start.log_line().unwrap(), "files: 正在接收「a.txt」（5 B）…");
        let mid = FileEvent::Progress { dir: Dir::Recv, id: 1, label: l, done: 1, total: 5, bytes_per_s: 0.0, queued: 0, purpose: Purpose::Save };
        assert_eq!(mid.log_line(), None);
    }

    pub(super) type Events = Receiver<FileEvent>;

    pub(super) fn sink(tx: Sender<FileEvent>) -> EventFn {
        let tx = Mutex::new(tx);
        Arc::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        })
    }

    /// A viewer and a host link over loopback.
    fn pair(host_dest: DestFn, viewer_dest: DestFn) -> (FileLink, Events, FileLink, Events) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (htx, hrx) = channel();
        let host = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (ty, body) = read_msg(&mut s).unwrap();
            assert_eq!(ty, FILE_HELLO);
            assert_eq!(FileLink::hello_token(&body), Some(42));
            FileLink::accept(s, host_dest, sink(htx)).unwrap()
        });
        let (vtx, vrx) = channel();
        let viewer = FileLink::connect(addr, 42, viewer_dest, sink(vtx)).unwrap();
        (viewer, vrx, host.join().unwrap(), hrx)
    }

    /// Saved batches into `d`, staged ones into `d/.stage`.
    pub(super) fn to(d: &Path) -> DestFn {
        let d = d.to_path_buf();
        Arc::new(move |p| if p == Purpose::Save { d.clone() } else { d.join(".stage") })
    }

    /// The first event that ends a batch in `dir` (failing the test on a timeout).
    pub(super) fn end_of(rx: &Events, dir: Dir) -> FileEvent {
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
                e @ (FileEvent::Done { .. } | FileEvent::Failed { .. } | FileEvent::Cancelled { .. }) => {
                    let d = match &e {
                        FileEvent::Done { dir, .. } | FileEvent::Failed { dir, .. } | FileEvent::Cancelled { dir, .. } => *dir,
                        _ => unreachable!(),
                    };
                    if d == dir {
                        return e;
                    }
                }
                _ => {}
            }
        }
    }

    /// A destination that holds the receiver at the start of a batch until the test lets go
    /// (meanwhile the sender fills the socket and blocks): says on `started`, waits on `go`.
    fn gated(d: &Path) -> (DestFn, Receiver<()>, Sender<()>) {
        let (stx, srx) = channel();
        let (gtx, grx) = channel::<()>();
        let (stx, grx, d) = (Mutex::new(stx), Mutex::new(grx), d.to_path_buf());
        let dest: DestFn = Arc::new(move |_| {
            let _ = stx.lock().unwrap().send(());
            let _ = grx.lock().unwrap().recv_timeout(Duration::from_secs(10));
            d.clone()
        });
        (dest, srx, gtx)
    }

    /// Waits until the sending side has the receiver's FILE_CANCEL. Read on before that, and on a
    /// busy machine the whole batch may have gone by the time it is heard. Nobody reads meanwhile,
    /// so the sender is stuck on a full socket, or has stopped already.
    fn heard_cancel(sender: &FileLink) {
        let end = Instant::now() + Duration::from_secs(5);
        while sender.0.peer_stop.lock().unwrap().is_none() && sender.0.sending.load(Relaxed) != 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// 64 MiB (sparse): far more than the loopback socket buffers hold.
    fn big_file(dir: &Path) -> PathBuf {
        let p = dir.join("big.bin");
        File::create(&p).unwrap().set_len(64 << 20).unwrap();
        p
    }

    /// A folder tree goes one way, a file the other.
    #[test]
    fn round_trip() {
        let src = tmpdir("src");
        fs::create_dir_all(src.join("tree/sub/empty")).unwrap();
        fs::write(src.join("tree/a.bin"), vec![7u8; FILE_CHUNK * 2 + 123]).unwrap();
        fs::write(src.join("tree/sub/b.txt"), b"hello").unwrap();
        fs::write(src.join("single.txt"), b"one").unwrap();
        let (to_host, to_viewer) = (tmpdir("host"), tmpdir("viewer"));
        fs::write(to_host.join("single.txt"), b"already here").unwrap();
        let (viewer, vrx, host, hrx) = pair(to(&to_host), to(&to_viewer));

        assert!(viewer.send(vec![src.join("tree"), src.join("single.txt")]));
        assert!(host.send(vec![src.join("single.txt")]));
        // Both of a side's batches finish in either order: collect until each is in.
        let wait = |rx: &Events| {
            let (mut sent, mut got) = (false, None);
            while !sent || got.is_none() {
                match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
                    FileEvent::Done { dir: Dir::Send, .. } => sent = true,
                    FileEvent::Done { dir: Dir::Recv, items, .. } => got = Some(items),
                    FileEvent::Failed { why, .. } => panic!("{why}"),
                    _ => {}
                }
            }
            got.unwrap()
        };
        let got = wait(&hrx);
        assert_eq!(got, vec![to_host.join("tree"), to_host.join("single (1).txt")]);
        assert_eq!(fs::read(to_host.join("tree/a.bin")).unwrap().len(), FILE_CHUNK * 2 + 123);
        assert_eq!(fs::read(to_host.join("tree/sub/b.txt")).unwrap(), b"hello");
        assert!(to_host.join("tree/sub/empty").is_dir());
        assert_eq!(fs::read(to_host.join("single (1).txt")).unwrap(), b"one");
        assert_eq!(fs::read(to_host.join("single.txt")).unwrap(), b"already here");
        assert_eq!(wait(&vrx), vec![to_viewer.join("single.txt")]);

        viewer.close();
        loop {
            if let FileEvent::Closed(_) = hrx.recv_timeout(Duration::from_secs(5)).unwrap() {
                break;
            }
        }
        assert!(host.is_closed());
        assert!(!viewer.send(vec![src.join("single.txt")]));
        for d in [src, to_host, to_viewer] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The sender's person cancels mid-file: both sides say so, the receiver keeps nothing, and
    /// the batch queued behind it never goes.
    #[test]
    fn sender_cancels() {
        let (src, to_host) = (tmpdir("src"), tmpdir("host"));
        let big = big_file(&src);
        fs::write(src.join("next.txt"), b"queued").unwrap();
        let (dest, started, go) = gated(&to_host);
        let (viewer, vrx, _host, hrx) = pair(dest, to(&src));
        assert!(viewer.send(vec![big]));
        assert!(viewer.send(vec![src.join("next.txt")]));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(viewer.cancel(Dir::Send));
        go.send(()).unwrap();
        assert!(matches!(end_of(&vrx, Dir::Send), FileEvent::Cancelled { by_peer: false, id: 1, .. }));
        assert!(matches!(end_of(&hrx, Dir::Recv), FileEvent::Cancelled { by_peer: true, id: 1, .. }));
        assert!(vrx.recv_timeout(Duration::from_millis(300)).is_err(), "the queued batch went");
        assert_eq!(listing(&to_host), Vec::<String>::new());
        assert!(!viewer.cancel(Dir::Send));
        // The link still works afterwards.
        assert!(viewer.send(vec![src.join("next.txt")]));
        go.send(()).unwrap();
        assert!(matches!(end_of(&hrx, Dir::Recv), FileEvent::Done { .. }));
        assert_eq!(listing(&to_host), ["next.txt"]);
        for d in [src, to_host] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The receiver's person cancels: the sender stops, the receiver keeps nothing.
    #[test]
    fn receiver_cancels() {
        let (src, to_host) = (tmpdir("src"), tmpdir("host"));
        fs::create_dir_all(src.join("tree")).unwrap();
        fs::write(src.join("tree/first.txt"), b"first").unwrap();
        File::create(src.join("tree/z-big.bin")).unwrap().set_len(64 << 20).unwrap();
        let (dest, started, go) = gated(&to_host);
        let (viewer, vrx, host, hrx) = pair(dest, to(&src));
        assert!(viewer.send(vec![src.join("tree")]));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(host.cancel(Dir::Recv));
        heard_cancel(&viewer);
        go.send(()).unwrap();
        assert!(matches!(end_of(&hrx, Dir::Recv), FileEvent::Cancelled { by_peer: false, .. }));
        assert!(matches!(end_of(&vrx, Dir::Send), FileEvent::Cancelled { by_peer: true, .. }));
        assert_eq!(listing(&to_host), Vec::<String>::new());
        drop(viewer);
        for d in [src, to_host] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The connection goes mid-batch: the half-received folder is taken away.
    #[test]
    fn lost_connection_leaves_nothing() {
        let (src, to_host) = (tmpdir("src"), tmpdir("host"));
        fs::create_dir_all(src.join("tree/sub")).unwrap();
        fs::write(src.join("tree/sub/a.txt"), b"a").unwrap();
        File::create(src.join("tree/z-big.bin")).unwrap().set_len(64 << 20).unwrap();
        let (dest, started, go) = gated(&to_host);
        let (viewer, _vrx, _host, hrx) = pair(dest, to(&src));
        assert!(viewer.send(vec![src.join("tree")]));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        viewer.close();
        go.send(()).unwrap();
        match end_of(&hrx, Dir::Recv) {
            FileEvent::Failed { why, .. } => assert_eq!(why, "连接已断开"),
            e => panic!("{e:?}"),
        }
        assert_eq!(listing(&to_host), Vec::<String>::new());
        for d in [src, to_host] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// A raw peer speaking the wire format to a host link (old and new message shapes).
    fn raw_peer(dest: &Path) -> (TcpStream, FileLink, Events) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut raw = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let (tx, rx) = channel();
        let link = FileLink::accept(s, to(dest), sink(tx)).unwrap();
        assert_eq!(read_msg(&mut raw).unwrap(), (FILE_HELLO, vec![0]));
        raw.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        (raw, link, rx)
    }

    fn batch(raw: &mut TcpStream, id: u32, total: u64) {
        let mut w = Writer::default();
        w.u32(id).u32(1).u64(total).str8("「a.txt」");
        write_msg(raw, FILE_BATCH, &w.0).unwrap();
    }

    fn begin(raw: &mut TcpStream, size: u64, path: &str) {
        let mut w = Writer::default();
        w.u8(0).u64(size).u16(path.len() as u16).bytes(path.as_bytes());
        write_msg(raw, FILE_BEGIN, &w.0).unwrap();
    }

    /// A file shorter than announced fails the batch; the sender hears why (FILE_CANCEL with a
    /// reason) and nothing is kept.
    #[test]
    fn short_file_fails() {
        let d = tmpdir("short");
        let (mut raw, _link, rx) = raw_peer(&d);
        batch(&mut raw, 5, 10);
        begin(&mut raw, 10, "a.txt");
        write_msg(&mut raw, FILE_DATA, b"12345").unwrap();
        write_msg(&mut raw, FILE_END, &[]).unwrap();
        let (ty, body) = read_msg(&mut raw).unwrap();
        assert_eq!(ty, FILE_CANCEL);
        let mut r = Reader::new(&body);
        assert_eq!((r.u32(), r.u8()), (Some(5), Some(FILE_CANCEL_ERROR)));
        let why = r.str16().unwrap();
        assert!(why.contains("没有收完整"), "{why}");
        match end_of(&rx, Dir::Recv) {
            FileEvent::Failed { why: w, .. } => assert_eq!(w, why),
            e => panic!("{e:?}"),
        }
        // The old-style end that follows changes nothing.
        let mut w = Writer::default();
        w.u32(5).u8(FILE_END_FAILED);
        write_msg(&mut raw, FILE_BATCH_END, &w.0).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(listing(&d), Vec::<String>::new());
        let _ = fs::remove_dir_all(d);
    }

    /// Old and new FILE_BATCH_END shapes: status 1 with and without a reason, status 2.
    #[test]
    fn sender_side_endings() {
        let d = tmpdir("endings");
        let (mut raw, _link, rx) = raw_peer(&d);
        let ending = |raw: &mut TcpStream, id: u32, status: u8, why: Option<&str>| {
            batch(raw, id, 3);
            begin(raw, 3, "a.txt");
            write_msg(raw, FILE_DATA, b"ab").unwrap();
            let mut w = Writer::default();
            w.u32(id).u8(status);
            if let Some(why) = why {
                w.str16(why);
            }
            write_msg(raw, FILE_BATCH_END, &w.0).unwrap();
        };
        ending(&mut raw, 1, FILE_END_FAILED, None);
        assert!(matches!(end_of(&rx, Dir::Recv), FileEvent::Failed { why, .. } if why == "对方中止了发送"));
        ending(&mut raw, 2, FILE_END_FAILED, Some("读取「a.txt」出错：没有权限"));
        assert!(matches!(end_of(&rx, Dir::Recv), FileEvent::Failed { why, .. } if why == "对方电脑上读取「a.txt」出错：没有权限"));
        ending(&mut raw, 3, FILE_END_CANCELLED, None);
        assert!(matches!(end_of(&rx, Dir::Recv), FileEvent::Cancelled { by_peer: true, .. }));
        assert_eq!(listing(&d), Vec::<String>::new());
        let _ = fs::remove_dir_all(d);
    }

    /// An old receiver's FILE_CANCEL (batch id only) stops our batch with a general reason.
    #[test]
    fn old_style_cancel() {
        let (src, d) = (tmpdir("src"), tmpdir("oldcancel"));
        let big = big_file(&src);
        let (mut raw, link, rx) = raw_peer(&d);
        assert!(link.send(vec![big]));
        let (ty, body) = read_msg(&mut raw).unwrap();
        assert_eq!(ty, FILE_BATCH);
        let id = Reader::new(&body).u32().unwrap();
        write_msg(&mut raw, FILE_CANCEL, &id.to_le_bytes()).unwrap();
        heard_cancel(&link);
        // Keep reading so the sender is never stuck on a full socket.
        let reader = std::thread::spawn(move || loop {
            match read_msg(&mut raw) {
                Ok((FILE_BATCH_END, b)) => break b.get(4).copied(),
                Ok(_) => {}
                Err(_) => break None,
            }
        });
        assert!(matches!(end_of(&rx, Dir::Send), FileEvent::Failed { why, .. } if why == "对方停止了接收"));
        assert_eq!(reader.join().unwrap(), Some(FILE_END_FAILED));
        for d in [src, d] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The next Paste event (failing on a timeout or a failure).
    fn paste_of(rx: &Events) -> Vec<PathBuf> {
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
                FileEvent::Paste(items) => return items,
                FileEvent::Failed { why, .. } => panic!("{why}"),
                _ => {}
            }
        }
    }

    /// A paste goes into a fresh staged folder under its own name and is pasted there; the same
    /// copy pasted again is not sent again; once the host lost it, it is sent again by itself;
    /// the staged files go with the link.
    #[test]
    fn paste_and_paste_again() {
        let (src, host_dir) = (tmpdir("src"), tmpdir("host"));
        fs::write(src.join("a.txt"), b"paste me").unwrap();
        fs::write(host_dir.join("a.txt"), b"already in Downloads").unwrap();
        let (viewer, vrx, _host, hrx) = pair(to(&host_dir), to(&src));
        assert_eq!(viewer.paste(vec![src.join("a.txt")], 7), PasteStart::Sending);
        let items = paste_of(&hrx);
        assert_eq!(items.len(), 1);
        assert!(items[0].starts_with(host_dir.join(".stage")), "{items:?}");
        assert_eq!(items[0].file_name().unwrap(), "a.txt");
        assert_eq!(fs::read(&items[0]).unwrap(), b"paste me");
        assert!(matches!(end_of(&vrx, Dir::Send), FileEvent::Done { purpose: Purpose::Paste, .. }));

        // The same copy again: pasted from what the host has.
        assert_eq!(viewer.paste(vec![src.join("a.txt")], 7), PasteStart::Again);
        assert_eq!(paste_of(&hrx), items);

        // The host lost it: the viewer sends it again, unasked.
        fs::remove_dir_all(items[0].parent().unwrap()).unwrap();
        assert_eq!(viewer.paste(vec![src.join("a.txt")], 7), PasteStart::Again);
        let again = paste_of(&hrx);
        assert_ne!(again, items);
        assert_eq!(fs::read(&again[0]).unwrap(), b"paste me");

        // A new copy is sent.
        assert_eq!(viewer.paste(vec![src.join("a.txt")], 8), PasteStart::Sending);
        paste_of(&hrx);
        assert_eq!(fs::read(host_dir.join("a.txt")).unwrap(), b"already in Downloads");

        viewer.close();
        loop {
            if let FileEvent::Closed(_) = hrx.recv_timeout(Duration::from_secs(5)).unwrap() {
                break;
            }
        }
        assert_eq!(listing(&host_dir.join(".stage")), Vec::<String>::new());
        for d in [src, host_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// Paste pressed again while the same copy is still on its way: nothing more is sent.
    #[test]
    fn paste_busy() {
        let (src, host_dir) = (tmpdir("src"), tmpdir("host"));
        let big = big_file(&src);
        let (dest, started, go) = gated(&host_dir);
        let (viewer, _vrx, _host, hrx) = pair(dest, to(&src));
        assert_eq!(viewer.paste(vec![big.clone()], 1), PasteStart::Sending);
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(viewer.paste(vec![big], 1), PasteStart::Busy);
        go.send(()).unwrap();
        paste_of(&hrx);
        for d in [src, host_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    fn copied_tree(src: &Path) -> Vec<PathBuf> {
        fs::create_dir_all(src.join("tree/sub")).unwrap();
        fs::write(src.join("tree/a.bin"), (0..FILE_CHUNK * 2 + 5).map(|i| i as u8).collect::<Vec<u8>>()).unwrap();
        fs::write(src.join("tree/sub/b.txt"), b"hello").unwrap();
        fs::write(src.join("one.txt"), b"one").unwrap();
        vec![src.join("tree"), src.join("one.txt")]
    }

    fn read_all(s: &mut ClipStream) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 100_000];
        loop {
            match s.read(&mut buf)? {
                0 => return Ok(out),
                n => out.extend_from_slice(&buf[..n]),
            }
        }
    }

    /// Files copied on the host: announced, listed, read one by one as streams (from an offset,
    /// let go half way, a stale clip).
    #[test]
    fn clip_list_and_stream() {
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        let (viewer, _vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        let shelf = Arc::new(Shelf::default());
        host.set_shelf(shelf.clone());
        let clip = shelf.offer(copied_tree(&src));
        assert_eq!(clip.tops, [("tree".to_string(), true), ("one.txt".to_string(), false)]);
        assert_eq!((clip.files, clip.total), (Some(3), Some((FILE_CHUNK * 2 + 5 + 5 + 3) as u64)));
        assert_eq!(ClipFiles::decode(&clip.encode()[1..]), Some(clip.clone()));
        assert_eq!(clip.label(), "「tree」等 2 项");

        let list = viewer.list_clip(clip.id, Duration::from_secs(10)).unwrap();
        let rels: Vec<&str> = list.iter().map(|e| e.rel.as_str()).collect();
        assert_eq!(rels, ["tree", "tree/a.bin", "tree/sub", "tree/sub/b.txt", "one.txt"]);
        assert!(list[0].dir && !list[1].dir && list[1].modified_ms > 0);
        let want = fs::read(src.join("tree/a.bin")).unwrap();
        let mut a = viewer.open_clip_file(clip.id, 1, list[1].size);
        assert_eq!(read_all(&mut a).unwrap(), want);
        // From an offset.
        let mut a = viewer.open_clip_file(clip.id, 1, list[1].size);
        a.seek(FILE_CHUNK as u64 + 7);
        assert_eq!(read_all(&mut a).unwrap(), want[FILE_CHUNK + 7..]);
        // Let go after a little: the next file still comes.
        let mut a = viewer.open_clip_file(clip.id, 1, list[1].size);
        let mut buf = [0u8; 10];
        assert!(a.read(&mut buf).unwrap() > 0);
        drop(a);
        let mut b = viewer.open_clip_file(clip.id, 3, 5);
        assert_eq!(read_all(&mut b).unwrap(), b"hello");
        // A folder can't be read; nor what is gone.
        let mut d = viewer.open_clip_file(clip.id, 0, 0);
        assert!(read_all(&mut d).unwrap_err().to_string().contains("不在复制的内容里"));
        fs::remove_file(src.join("one.txt")).unwrap();
        let mut gone = viewer.open_clip_file(clip.id, 4, 3);
        assert!(read_all(&mut gone).unwrap_err().to_string().contains("对方电脑上无法读取"));
        // A clip the host no longer keeps.
        for _ in 0..SHELF_KEEP {
            shelf.offer(vec![src.join("tree/sub/b.txt")]);
        }
        assert_eq!(viewer.list_clip(clip.id, Duration::from_secs(10)).unwrap_err(), CLIP_GONE);
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The Mac way: all of a clip sent into a fresh staged folder.
    #[test]
    fn clip_fetch() {
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        let (viewer, vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        let shelf = Arc::new(Shelf::default());
        host.set_shelf(shelf.clone());
        let clip = shelf.offer(copied_tree(&src));
        let items = viewer.fetch_clip(clip.id).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items[0].starts_with(viewer_dir.join(".stage")));
        assert_eq!(fs::read(items[0].join("sub/b.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(&items[1]).unwrap(), b"one");
        assert!(matches!(end_of(&vrx, Dir::Recv), FileEvent::Done { purpose: Purpose::Fetch(_), .. }));
        assert_eq!(listing(&viewer_dir), [".stage"]);
        // Without a shelf (an old host would not answer at all).
        let (viewer2, _v, _h, _hh) = pair(to(&src), to(&viewer_dir));
        let r = viewer2.fetch_clip(clip.id).recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(r.unwrap_err(), "对方电脑不支持复制粘贴文件");
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn clip_image_fetch_is_quiet() {
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        let (viewer, vrx, host, hrx) = pair(to(&src), to(&viewer_dir));
        let shelf = Arc::new(Shelf::default());
        host.set_shelf(shelf.clone());
        let png: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        let clip = shelf.offer_image(&png).unwrap();
        assert!(clip.image && clip.tops == [(CLIP_IMAGE_NAME.to_string(), false)]);
        let kept = shelf.clips.lock().unwrap()[0].paths[0].clone();
        assert!(kept.exists());
        let items = viewer.fetch_clip(clip.id).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(fs::read(&items[0]).unwrap(), png);
        // Neither side shows anything for it.
        std::thread::sleep(Duration::from_millis(200));
        assert!(vrx.try_recv().is_err(), "viewer events for a copied picture");
        assert!(hrx.try_recv().is_err(), "host events for a copied picture");
        // Too big: not offered.
        assert!(shelf.offer_image(&vec![0; MAX_CLIP_IMAGE as usize + 1]).is_none());
        // The kept PNG goes with its clip.
        shelf.clear();
        assert!(!kept.exists() && !kept.parent().unwrap().exists());
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn copied_pictures_leave_nothing_behind() {
        let temp = tmpdir("clips");
        // Dropping a clip takes the process's folder along with the last picture in it.
        let kept = |id: &str| {
            let path = temp.join(format!("{CLIP_IMAGE_DIR}1")).join(id).join(CLIP_IMAGE_NAME);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"png").unwrap();
            Clip { id: 1, paths: vec![path], listing: None, ours: true }
        };
        let (a, b) = (kept("1"), kept("2"));
        drop_image(&a);
        assert!(b.paths[0].exists());
        drop_image(&b);
        assert_eq!(listing(&temp), [""; 0]);
        // A picture goes when newer copies push it out, copied files as well; those stay.
        let file = temp.join("a.txt");
        fs::write(&file, b"mine").unwrap();
        let shelf = Shelf::default();
        shelf.offer_image(b"png").unwrap();
        let picture = shelf.clips.lock().unwrap()[0].paths[0].clone();
        assert!(picture.exists());
        for _ in 0..SHELF_KEEP + 1 {
            shelf.offer(vec![file.clone()]);
        }
        assert!(!picture.exists() && file.exists());
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn pictures_of_ended_processes_are_cleaned() {
        let temp = tmpdir("clean-clips");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap()).arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap();
        let ended = child.id();
        child.wait().unwrap();
        drop(child);
        let dir = |name: String| {
            let d = temp.join(name);
            fs::create_dir_all(d.join("7")).unwrap();
            fs::write(d.join("7").join(CLIP_IMAGE_NAME), b"png").unwrap();
            d
        };
        let old = dir(format!("{CLIP_IMAGE_DIR}{ended}"));
        let others = [
            dir(format!("{CLIP_IMAGE_DIR}{}", std::process::id())),
            dir(format!("{CLIP_IMAGE_DIR}notes")),
            dir(format!("my-{CLIP_IMAGE_DIR}{ended}")),
            dir("uulan-files".into()),
        ];
        clean_clip_images_in(&temp);
        assert!(!old.exists());
        for d in others {
            assert!(d.join("7").join(CLIP_IMAGE_NAME).exists(), "{}", d.display());
        }
        clean_clip_images_in(&temp.join("not there"));
        let _ = fs::remove_dir_all(temp);
    }

    /// The Windows system host: what the user copied is read as the user (`Browse::access`), a
    /// copied picture, kept in a file of the host's own, is not.
    #[test]
    fn copied_files_are_read_as_the_user() {
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        fs::write(src.join("a.txt"), b"copied").unwrap();
        let (viewer, _vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        let (asked, signed_in) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(true)));
        let (a, s) = (asked.clone(), signed_in.clone());
        host.set_browse(Arc::new(Browse {
            places: Box::new(Vec::new),
            access: Box::new(move || {
                a.fetch_add(1, Relaxed);
                if s.load(Relaxed) { Ok(Box::new(())) } else { Err("对方电脑还没有用户登录".into()) }
            }),
        }));
        let shelf = Arc::new(Shelf::default());
        host.set_shelf(shelf.clone());
        let files = shelf.offer(vec![src.join("a.txt")]);
        let picture = shelf.offer_image(b"png").unwrap();
        let fetch = |c: u32| viewer.fetch_clip(c).recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(fs::read(&fetch(files.id).unwrap()[0]).unwrap(), b"copied");
        assert_eq!(asked.load(Relaxed), 1);
        signed_in.store(false, Relaxed);
        assert_eq!(fetch(files.id).unwrap_err(), "对方电脑还没有用户登录");
        assert_eq!(asked.load(Relaxed), 2);
        assert_eq!(fs::read(&fetch(picture.id).unwrap()[0]).unwrap(), b"png");
        assert_eq!(asked.load(Relaxed), 2);
        shelf.clear();
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn paste_shortcut() {
        let (ctrl, cmd, shift, v) = (0x1D, 0xE05B, 0x2A, 0x2F);
        assert!(is_paste_combo(&[ctrl], v, OS_WINDOWS));
        assert!(is_paste_combo(&[0xE01D, v], v, OS_WINDOWS));
        assert!(!is_paste_combo(&[ctrl, shift], v, OS_WINDOWS));
        assert!(!is_paste_combo(&[cmd], v, OS_WINDOWS));
        assert!(!is_paste_combo(&[], v, OS_WINDOWS));
        assert!(!is_paste_combo(&[ctrl], 0x2E, OS_WINDOWS));
        assert!(is_paste_combo(&[cmd], v, OS_MAC));
        assert!(!is_paste_combo(&[ctrl], v, OS_MAC));
        assert!(!is_paste_combo(&[cmd, 0x38], v, OS_MAC));
    }

    /// The first Notice (failing the test on a timeout).
    fn notice(rx: &Events) -> String {
        loop {
            if let FileEvent::Notice(t) = rx.recv_timeout(Duration::from_secs(10)).expect("notice") {
                return t;
            }
        }
    }

    #[test]
    fn browse_and_download() {
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        copied_tree(&src);
        fs::write(src.join(".hidden"), b"h").unwrap();
        fs::create_dir_all(src.join("tree/item10")).unwrap();
        fs::create_dir_all(src.join("tree/item9")).unwrap();
        let (viewer, vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        let top = src.clone();
        host.set_browse(Arc::new(Browse::plain(move || place("源", &top, EntryKind::Place).into_iter().collect())));
        let t = Duration::from_secs(10);

        let l = viewer.list_dir("", false, t).unwrap();
        assert_eq!((l.dir.as_str(), l.parent.as_deref()), ("", None));
        assert_eq!(l.entries.len(), 1);
        assert_eq!((l.entries[0].name.as_str(), l.entries[0].kind), ("源", EntryKind::Place));
        assert_eq!(l.entries[0].path, src.to_string_lossy());

        let l = viewer.list_dir(&l.entries[0].path, false, t).unwrap();
        let names: Vec<&str> = l.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["tree", "one.txt"]); // folders first, no hidden files
        assert_eq!(l.parent.as_deref(), Some(src.parent().unwrap().to_string_lossy().as_ref()));
        assert_eq!((l.entries[1].kind, l.entries[1].size), (EntryKind::File, 3));
        assert!(l.entries[1].modified_ms > 0);
        let l2 = viewer.list_dir(&l.dir, true, t).unwrap();
        assert_eq!(l2.entries.len(), 3);
        let tree = viewer.list_dir(&l.entries[0].path, false, t).unwrap();
        let names: Vec<&str> = tree.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["item9", "item10", "sub", "a.bin"]);

        assert!(viewer.download(vec![l.entries[0].path.clone(), l.entries[1].path.clone()]));
        match end_of(&vrx, Dir::Recv) {
            FileEvent::Done { purpose: Purpose::Save, items, .. } => assert_eq!(items, [viewer_dir.join("tree"), viewer_dir.join("one.txt")]),
            e => panic!("{e:?}"),
        }
        assert_eq!(fs::read(viewer_dir.join("tree/sub/b.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(viewer_dir.join("one.txt")).unwrap(), b"one");
        assert!(viewer.0.wants.lock().unwrap().is_empty());
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn browse_refused() {
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        let t = Duration::from_secs(10);
        // A host that does not let the viewer browse.
        let (viewer, _vrx, _host, _hrx) = pair(to(&src), to(&viewer_dir));
        assert_eq!(viewer.list_dir("", false, t).unwrap_err(), "对方电脑不支持浏览文件");

        let (viewer, vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        host.set_browse(Arc::new(Browse::plain(Vec::new)));
        let gone = src.join("gone");
        assert!(viewer.list_dir(&gone.to_string_lossy(), false, t).unwrap_err().contains("不存在"));
        viewer.download(vec![gone.to_string_lossy().into_owned()]);
        let n = notice(&vrx);
        assert!(n.starts_with("无法下载「gone」：「gone」"), "{n}");
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        viewer.download(vec![root.into()]);
        assert!(notice(&vrx).contains("不能下载整个"));
        assert!(viewer.0.wants.lock().unwrap().is_empty());

        // The system host with nobody signed in.
        let (viewer, _vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        host.set_browse(Arc::new(Browse { places: Box::new(Vec::new), access: Box::new(|| Err("对方电脑还没有用户登录".into())) }));
        assert_eq!(viewer.list_dir("", false, t).unwrap_err(), "对方电脑还没有用户登录");
        assert_eq!(listing(&viewer_dir), Vec::<String>::new());
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The Windows system host: folders are read as the signed-in user (`access`), but the top
    /// level is listed as SYSTEM (looking the user up fails while reading as them).
    #[test]
    fn browse_top_level_outside_access() {
        use std::cell::Cell;
        thread_local! { static AS_USER: Cell<bool> = const { Cell::new(false) }; }
        struct AsUser;
        impl Drop for AsUser {
            fn drop(&mut self) {
                AS_USER.with(|a| a.set(false));
            }
        }
        let (src, viewer_dir) = (tmpdir("src"), tmpdir("viewer"));
        fs::create_dir_all(src.join("docs")).unwrap();
        fs::write(src.join("docs/a.txt"), b"a").unwrap();
        let t = Duration::from_secs(10);
        let (viewer, _vrx, host, _hrx) = pair(to(&src), to(&viewer_dir));
        let top = src.clone();
        host.set_browse(Arc::new(Browse {
            places: Box::new(move || match AS_USER.with(|a| a.get()) {
                true => Vec::new(),
                false => place("文档", &top.join("docs"), EntryKind::Place).into_iter().collect(),
            }),
            access: Box::new(|| {
                AS_USER.with(|a| a.set(true));
                Ok(Box::new(AsUser))
            }),
        }));
        let list = viewer.list_dir("", false, t).unwrap();
        assert_eq!(list.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["文档"]);
        let docs = viewer.list_dir(&list.entries[0].path, false, t).unwrap();
        assert_eq!(docs.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        for d in [src, viewer_dir] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn natural_order() {
        use std::cmp::Ordering::*;
        assert_eq!(natural_cmp("a2", "a10"), Less);
        assert_eq!(natural_cmp("A", "b"), Less);
        assert_eq!(natural_cmp("b", "A"), Greater);
        assert_eq!(natural_cmp("x007", "x7"), Less); // equal values: the plain order decides
        assert_eq!(natural_cmp("文档", "文档 2"), Less);
        assert_eq!(natural_cmp("same", "same"), Equal);
    }

    /// Both sides set a Shelf on the same FileLink and concurrently list, stream (purpose 3),
    /// and fetch (purpose 2) each other's copied files without blocking or req-id collision.
    #[test]
    fn bidir_clip_concurrent() {
        let (v_src, h_src, v_dst, h_dst) = (tmpdir("vsrc"), tmpdir("hsrc"), tmpdir("vdst"), tmpdir("hdst"));
        fs::create_dir_all(v_src.join("vdir/sub")).unwrap();
        let v_big: Vec<u8> = (0..FILE_CHUNK * 3 + 77).map(|i| (i % 251) as u8).collect();
        fs::write(v_src.join("vdir/v.bin"), &v_big).unwrap();
        fs::write(v_src.join("vdir/sub/v.txt"), b"from-viewer").unwrap();

        fs::create_dir_all(h_src.join("hdir")).unwrap();
        let h_big: Vec<u8> = (0..FILE_CHUNK * 3 + 99).map(|i| ((i * 3) % 251) as u8).collect();
        fs::write(h_src.join("hdir/h.bin"), &h_big).unwrap();
        fs::write(h_src.join("h.txt"), b"from-host").unwrap();

        let (viewer, _vrx, host, _hrx) = pair(to(&h_dst), to(&v_dst));
        let v_shelf = Arc::new(Shelf::default());
        let h_shelf = Arc::new(Shelf::default());
        viewer.set_shelf(v_shelf.clone());
        host.set_shelf(h_shelf.clone());

        let v_clip = v_shelf.offer(vec![v_src.join("vdir")]);
        let h_clip = h_shelf.offer(vec![h_src.join("hdir"), h_src.join("h.txt")]);
        assert_eq!(ClipFiles::decode(&v_clip.encode()[1..]), Some(v_clip.clone()));
        assert_eq!(ClipFiles::decode(&ClipFiles::empty().encode()[1..]), Some(ClipFiles::empty()));

        let t = Duration::from_secs(10);
        let v2 = viewer.clone();
        let h2 = host.clone();
        let hc_id = h_clip.id;
        let vc_id = v_clip.id;
        let v_big_expected = v_big.clone();
        let h_big_expected = h_big.clone();

        let t_viewer = std::thread::spawn(move || {
            let list = v2.list_clip(hc_id, t).unwrap();
            let idx = list.iter().position(|e| e.rel == "hdir/h.bin").unwrap() as u32;
            let mut s = v2.open_clip_file(hc_id, idx, list[idx as usize].size);
            assert_eq!(read_all(&mut s).unwrap(), h_big_expected);
            let fetched = v2.fetch_clip(hc_id).recv_timeout(t).unwrap().unwrap();
            assert_eq!(fetched.len(), 2);
            assert_eq!(fs::read(fetched[0].join("h.bin")).unwrap(), h_big_expected);
            assert_eq!(fs::read(&fetched[1]).unwrap(), b"from-host");
        });

        let t_host = std::thread::spawn(move || {
            let list = h2.list_clip(vc_id, t).unwrap();
            let idx = list.iter().position(|e| e.rel == "vdir/v.bin").unwrap() as u32;
            let mut s = h2.open_clip_file(vc_id, idx, list[idx as usize].size);
            assert_eq!(read_all(&mut s).unwrap(), v_big_expected);
            let fetched = h2.fetch_clip(vc_id).recv_timeout(t).unwrap().unwrap();
            assert_eq!(fetched.len(), 1);
            assert_eq!(fs::read(fetched[0].join("sub/v.txt")).unwrap(), b"from-viewer");
        });

        t_viewer.join().unwrap();
        t_host.join().unwrap();

        viewer.close();
        for d in [v_src, h_src, v_dst, h_dst] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// Multi-window ClipStream (> STREAM_WINDOW) and >4GB file metadata + high-offset seek/read.
    #[test]
    fn bidir_large_file_stream_windows() {
        let (src, dst) = (tmpdir("largesrc"), tmpdir("largedst"));
        // 17 MiB > STREAM_WINDOW (8 MiB): exercises 3 consecutive FILE_GET windows.
        let win_len = (STREAM_WINDOW as usize) * 2 + (1 << 20) + 13;
        let multi: Vec<u8> = (0..win_len).map(|i| (i.wrapping_mul(17) >> 3) as u8).collect();
        let multi_path = src.join("multi.bin");
        fs::write(&multi_path, &multi).unwrap();

        // >4GB sparse file (4 GiB + 8192 bytes) with payload at the tail past 4 GiB.
        let big4g_path = src.join("over4gb.bin");
        let tail_offset = (4u64 << 30) + 1000;
        let total_4g = (4u64 << 30) + 8192;
        {
            let mut f = File::create(&big4g_path).unwrap();
            f.set_len(total_4g).unwrap();
            f.seek(SeekFrom::Start(tail_offset)).unwrap();
            f.write_all(b"past-4gb-marker").unwrap();
        }

        let (viewer, _vrx, host, _hrx) = pair(to(&dst), to(&src));
        let shelf = Arc::new(Shelf::default());
        viewer.set_shelf(shelf.clone());
        let clip = shelf.offer(vec![multi_path, big4g_path]);
        assert_eq!(clip.files, Some(2));
        assert_eq!(clip.total, Some(win_len as u64 + total_4g));
        let decoded = ClipFiles::decode(&clip.encode()[1..]).unwrap();
        assert_eq!(decoded.total, Some(win_len as u64 + total_4g));

        let list = host.list_clip(clip.id, Duration::from_secs(10)).unwrap();
        assert_eq!(list[0].size, win_len as u64);
        assert_eq!(list[1].size, total_4g);

        let mut s_multi = host.open_clip_file(clip.id, 0, list[0].size);
        assert_eq!(read_all(&mut s_multi).unwrap(), multi);
        // Second read after EOF immediately returns 0.
        let mut z = [0u8; 8];
        assert_eq!(s_multi.read(&mut z).unwrap(), 0);

        // Seek past 4 GiB and read tail marker.
        let mut s_4g = host.open_clip_file(clip.id, 1, list[1].size);
        s_4g.seek(tail_offset);
        let mut marker = [0u8; 15];
        let mut got = 0;
        while got < marker.len() {
            let n = s_4g.read(&mut marker[got..]).unwrap();
            assert!(n > 0);
            got += n;
        }
        assert_eq!(&marker, b"past-4gb-marker");

        viewer.close();
        for d in [src, dst] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// 0-byte files, empty/nested directories, Chinese & special names, and repeated pastes.
    #[test]
    fn bidir_boundary_cases() {
        let (src, dst) = (tmpdir("bsrc"), tmpdir("bdst"));
        fs::create_dir_all(src.join("中文目录/子目录/空目录")).unwrap();
        fs::create_dir_all(src.join("纯空文件夹")).unwrap();
        fs::write(src.join("中文目录/零字节.txt"), b"").unwrap();
        fs::write(src.join("中文目录/子目录/测试 (1) [a&b] #2.txt"), "你好世界".as_bytes()).unwrap();
        fs::write(src.join("zero.empty"), b"").unwrap();

        let (viewer, _vrx, host, _hrx) = pair(to(&dst), to(&src));
        let shelf = Arc::new(Shelf::default());
        viewer.set_shelf(shelf.clone());
        let clip = shelf.offer(vec![
            src.join("中文目录"),
            src.join("纯空文件夹"),
            src.join("zero.empty"),
        ]);
        assert_eq!(clip.tops.len(), 3);
        assert_eq!(clip.files, Some(3));

        let list = host.list_clip(clip.id, Duration::from_secs(10)).unwrap();
        let zero_idx = list.iter().position(|e| e.rel == "zero.empty").unwrap() as u32;
        let mut s_zero = host.open_clip_file(clip.id, zero_idx, 0);
        assert_eq!(read_all(&mut s_zero).unwrap(), b"");

        // Repeat paste of the same clip twice.
        let first = host.fetch_clip(clip.id).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        let second = host.fetch_clip(clip.id).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_ne!(first[0], second[0]);
        for items in [&first, &second] {
            assert_eq!(items.len(), 3);
            assert!(items[0].join("子目录/空目录").is_dir());
            assert!(items[1].is_dir());
            assert_eq!(fs::read(items[0].join("零字节.txt")).unwrap(), b"");
            assert_eq!(fs::read(items[0].join("子目录/测试 (1) [a&b] #2.txt")).unwrap(), "你好世界".as_bytes());
            assert_eq!(fs::read(&items[2]).unwrap(), b"");
        }

        // Clearing shelf expires the clip cleanly.
        shelf.clear();
        assert_eq!(host.list_clip(clip.id, Duration::from_secs(10)).unwrap_err(), CLIP_GONE);

        viewer.close();
        for d in [src, dst] {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// Cancelling a fetch mid-transfer, non-blocking paused stream, and cleanup on close.
    #[test]
    fn bidir_cancel_and_disconnect() {
        let (src, dst) = (tmpdir("csrc"), tmpdir("cdst"));
        let big = big_file(&src);
        let small = src.join("small.txt");
        fs::write(&small, b"ok").unwrap();

        let (dest, started, go) = gated(&dst);
        let (viewer, _vrx, host, hrx) = pair(dest, to(&src));
        let shelf = Arc::new(Shelf::default());
        viewer.set_shelf(shelf.clone());
        let clip = shelf.offer(vec![big, small]);

        // Cancel fetch_clip on receiver mid-transfer.
        let rx = host.fetch_clip(clip.id);
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(host.cancel(Dir::Recv));
        go.send(()).unwrap();
        let err = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap_err();
        assert_eq!(err, "已取消");
        assert!(matches!(end_of(&hrx, Dir::Recv), FileEvent::Cancelled { by_peer: false, .. }));

        // Paused ClipStream (read 10 bytes and hold without draining 8 MiB) must not block list_clip.
        let mut s = host.open_clip_file(clip.id, 0, 64 << 20);
        let mut head = [0u8; 10];
        assert!(s.read(&mut head).unwrap() > 0);
        let list2 = host.list_clip(clip.id, Duration::from_secs(5)).unwrap();
        assert_eq!(list2.len(), 2);
        drop(s);

        // Close link: staged folder is cleaned up and new clip calls fail immediately.
        viewer.close();
        loop {
            if let FileEvent::Closed(_) = hrx.recv_timeout(Duration::from_secs(5)).unwrap() {
                break;
            }
        }
        assert_eq!(listing(&dst), Vec::<String>::new());
        assert_eq!(host.list_clip(clip.id, Duration::from_secs(2)).unwrap_err(), "连接已断开");
        assert_eq!(host.fetch_clip(clip.id).recv_timeout(Duration::from_secs(2)).unwrap().unwrap_err(), "连接已断开");

        for d in [src, dst] {
            let _ = fs::remove_dir_all(d);
        }
    }
}
