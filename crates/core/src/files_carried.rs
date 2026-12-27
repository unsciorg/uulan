//! The viewer's end of the file connection without a socket or a file system: for a browser,
//! where the page reads the files the person picked and saves what comes in. Same messages, same
//! events and texts as `FileLink`; everything happens in the calls (no threads).

use super::*;
use crate::net::frame_msg;

/// What the page does for the link.
pub trait Page: Send {
    /// Bytes for the file connection.
    fn send(&mut self, bytes: &[u8]);
    /// At most `len` bytes at `at` of file `index` of the batch `id` are wanted: `CarriedFiles::read`
    /// with them, once the connection has room for more.
    fn read(&mut self, id: u32, index: usize, at: u64, len: usize);
    /// What comes in, in order.
    fn save(&mut self, id: u32, step: Save);
}

/// A step of a batch coming in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Save<'a> {
    Begin { purpose: Purpose, label: &'a str, files: u32, total: u64 },
    /// Paths are clean: relative, `/` between the names.
    Folder(&'a str),
    File { path: &'a str, size: u64 },
    Data(&'a [u8]),
    FileEnd,
    /// All of it is there.
    Done,
    /// Nothing of it is to be kept.
    Discard,
}

/// Something to send: a folder's path comes before what is in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub rel: String,
    pub size: u64,
    pub dir: bool,
}

/// An answer the page waits for.
#[derive(Debug)]
pub enum Answer {
    Dir(Result<DirList, String>),
}

enum Source {
    /// The page has the bytes.
    Page(Vec<Item>),
    Memory(Item, Arc<Vec<u8>>),
}

impl Source {
    fn items(&self) -> &[Item] {
        match self {
            Source::Page(v) => v,
            Source::Memory(i, _) => std::slice::from_ref(i),
        }
    }
}

struct Outgoing {
    id: u32,
    source: Source,
    /// The first byte of a stream (FILE_FOR_STREAM; then there is one file).
    from: u64,
    code: u8,
    purpose: Purpose,
    req: Option<u32>,
    label: String,
}

struct Sending {
    o: Outgoing,
    total: u64,
    done: u64,
    index: usize,
    /// Of the file at `index`, once it has begun.
    at: Option<u64>,
    skipped: u32,
    started: u64,
    last: u64,
    meter: Meter,
}

struct Receiving {
    id: u32,
    label: String,
    total: u64,
    done: u64,
    purpose: Purpose,
    /// The open file: its path, size, and what came of it.
    cur: Option<(String, u64, u64)>,
    stopped: bool,
    started: u64,
    last: u64,
    meter: Meter,
}

enum Wanted {
    Dir(Option<DirList>),
    Download(String),
    Fetch,
}

pub struct CarriedFiles {
    page: Box<dyn Page>,
    unread: Vec<u8>,
    /// The host has taken the connection.
    open: bool,
    closed: bool,
    next_id: u32,
    next_req: u32,
    queue: VecDeque<Outgoing>,
    out: Option<Sending>,
    inc: Option<Receiving>,
    wants: HashMap<u32, (Wanted, u64)>,
    /// Requests made before the connection was open.
    early: Vec<Vec<u8>>,
    /// The picture last copied here, for the host to fetch: its clipboard id, the PNG.
    picture: Option<(u32, Arc<Vec<u8>>)>,
    events: Vec<FileEvent>,
    answers: Vec<Answer>,
}

const PROGRESS_US: u64 = PROGRESS_EVERY.as_micros() as u64;
const ANSWER_US: u64 = 15_000_000;
/// Read from the page at once.
const READ: usize = 4 * FILE_CHUNK;
const NO_ANSWER: &str = "对方电脑没有回应";
const GONE: &str = "连接已断开";

impl CarriedFiles {
    /// A new connection to the host's control port carries this, for the session with `token`.
    pub fn new(token: u32, mut page: Box<dyn Page>) -> CarriedFiles {
        page.send(&frame_msg(FILE_HELLO, &token.to_le_bytes()));
        CarriedFiles {
            page,
            unread: Vec::new(),
            open: false,
            closed: false,
            next_id: 1,
            next_req: 1,
            queue: VecDeque::new(),
            out: None,
            inc: None,
            wants: HashMap::new(),
            early: Vec::new(),
            picture: None,
            events: Vec::new(),
            answers: Vec::new(),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn take_events(&mut self) -> Vec<FileEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn take_answers(&mut self) -> Vec<Answer> {
        std::mem::take(&mut self.answers)
    }

    // ---- asked for by the person here ----

    /// Sends what the page read a list of; `purpose` Save or Paste. The batch's id, for `Page::read`.
    pub fn send(&mut self, items: Vec<Item>, purpose: Purpose) -> u32 {
        let entries: Vec<Entry> =
            items.iter().map(|i| Entry { rel: i.rel.clone(), abs: PathBuf::new(), size: i.size, dir: i.dir, modified_ms: 0 }).collect();
        let label = label(&[], Some(&entries));
        let id = self.batch_id();
        if items.is_empty() {
            let why = "没有可发送的文件".into();
            self.events.push(FileEvent::Failed { dir: Dir::Send, id, label, why });
            return id;
        }
        self.enqueue(Outgoing { id, source: Source::Page(items), from: 0, code: purpose.code(), purpose, req: None, label });
        id
    }

    /// The host may fetch this picture (`ClipFiles` with this id and `image`).
    pub fn offer_picture(&mut self, clip: u32, png: Vec<u8>) {
        self.picture = Some((clip, Arc::new(png)));
    }

    /// What is in the host's folder `path` ("" = the top level); comes as an `Answer`.
    pub fn list_dir(&mut self, path: &str, hidden: bool) {
        let mut w = Writer::with_capacity(path.len() + 8);
        let req = self.want(Wanted::Dir(None));
        w.u32(req).u8(if hidden { FILE_DIR_HIDDEN } else { 0 }).str16(path);
        self.request(FILE_DIR, &w.0);
    }

    /// Has the host send `paths` (as `list_dir` gave them).
    pub fn download(&mut self, paths: &[String]) {
        let Some(first) = paths.first() else { return };
        let first = first.trim_end_matches(['/', '\\']);
        let first = first.rsplit(['/', '\\']).next().unwrap_or(first);
        let label = match paths.len() {
            1 => format!("「{first}」"),
            n => format!("「{first}」等 {n} 项"),
        };
        let req = self.want(Wanted::Download(label));
        let mut w = Writer::with_capacity(64);
        w.u32(req).u16(paths.len().min(u16::MAX as usize) as u16);
        for p in paths.iter().take(u16::MAX as usize) {
            w.str16(p);
        }
        self.request(FILE_FETCH, &w.0);
    }

    /// Has the host send what it copied as `clip`: comes as a batch for `Purpose::Fetch`.
    pub fn fetch_clip(&mut self, clip: u32) {
        let req = self.want(Wanted::Fetch);
        let mut w = Writer::with_capacity(20);
        w.u32(req).u32(clip).u32(FILE_GET_ALL).u64(0);
        self.request(FILE_GET, &w.0);
    }

    /// As `FileLink::cancel`.
    pub fn cancel(&mut self, dir: Dir) -> bool {
        match dir {
            Dir::Send => {
                let queued = !self.queue.is_empty();
                self.queue.clear();
                let sending = self.out.is_some();
                self.stop_sending(Stop::Cancelled);
                queued || sending
            }
            Dir::Recv => {
                let Some(b) = self.inc.as_mut().filter(|b| !b.stopped) else { return false };
                b.stopped = true;
                let (id, label) = (b.id, b.label.clone());
                self.page.save(id, Save::Discard);
                let mut w = Writer::with_capacity(8);
                w.u32(id).u8(FILE_CANCEL_USER).str16("");
                self.message(FILE_CANCEL, &w.0);
                self.events.push(FileEvent::Cancelled { dir, id, label, by_peer: false });
                true
            }
        }
    }

    // ---- from the page ----

    /// The bytes asked for with `Page::read`, or why there are none.
    pub fn read(&mut self, id: u32, index: usize, at: u64, bytes: Result<&[u8], String>) {
        let Some(s) = self.out.as_mut().filter(|s| s.o.id == id && s.index == index && s.at == Some(at)) else { return };
        let item = &s.o.source.items()[index];
        let bytes = match bytes {
            Ok([]) => Err(format!("「{}」在发送过程中被修改了", item.rel)),
            Ok(b) => Ok(&b[..b.len().min((item.size - at) as usize)]),
            Err(why) => Err(format!("读取「{}」出错：{why}", item.rel)),
        };
        let bytes = match bytes {
            Ok(b) => b,
            Err(why) => return self.stop_sending(Stop::Error(why)),
        };
        s.at = Some(at + bytes.len() as u64);
        s.done += bytes.len() as u64;
        for part in bytes.chunks(FILE_CHUNK) {
            self.page.send(&frame_msg(FILE_DATA, part));
        }
        self.progress();
        self.go_on();
    }

    /// What came in can't be kept.
    pub fn save_failed(&mut self, id: u32, why: String) {
        let Some(b) = self.inc.as_mut().filter(|b| b.id == id && !b.stopped) else { return };
        b.stopped = true;
        let label = b.label.clone();
        self.page.save(id, Save::Discard);
        let mut c = Writer::with_capacity(8 + why.len());
        c.u32(id).u8(FILE_CANCEL_ERROR).str16(&why);
        self.message(FILE_CANCEL, &c.0);
        self.events.push(FileEvent::Failed { dir: Dir::Recv, id, label, why });
    }

    /// Requests nobody answered. To be called now and then.
    pub fn tick(&mut self) {
        let now = now_us();
        let late: Vec<u32> = self.wants.iter().filter(|(_, (_, at))| now.saturating_sub(*at) > ANSWER_US).map(|(r, _)| *r).collect();
        for r in late {
            self.want_failed(r, NO_ANSWER.into());
        }
    }

    /// The connection is gone.
    pub fn lost(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        self.queue.clear();
        self.stop_sending(Stop::Lost);
        self.end_receiving(Err(GONE.into()));
        let wants: Vec<u32> = self.wants.keys().copied().collect();
        for r in wants {
            // Downloads under way have said so already.
            if !matches!(self.wants.get(&r), Some((Wanted::Download(_), _))) {
                self.want_failed(r, GONE.into());
            }
        }
        self.events.push(FileEvent::Closed("closed".into()));
    }

    // ---- from the host ----

    /// Bytes from the connection, cut anywhere.
    pub fn received(&mut self, bytes: &[u8]) {
        let mut unread = std::mem::take(&mut self.unread);
        unread.extend_from_slice(bytes);
        let mut left = &unread[..];
        while let Some((head, rest)) = left.split_first_chunk::<4>() {
            let len = u32::from_le_bytes(*head) as usize;
            if len == 0 || len > 1 << 21 {
                self.refused("被控端版本较旧，不支持文件传输，请更新它");
                return;
            }
            let Some((msg, rest)) = rest.split_at_checked(len) else { break };
            left = rest;
            self.got(msg[0], &msg[1..]);
            if self.closed {
                return;
            }
        }
        let done = unread.len() - left.len();
        unread.drain(..done);
        self.unread = unread;
    }

    fn refused(&mut self, why: &str) {
        self.events.push(FileEvent::Notice(format!("无法传输文件：{why}")));
        self.lost();
    }

    fn got(&mut self, ty: u8, body: &[u8]) {
        let mut r = Reader::new(body);
        match ty {
            FILE_HELLO if !self.open => match body.first() {
                Some(0) => {
                    self.open = true;
                    for m in std::mem::take(&mut self.early) {
                        self.page.send(&m);
                    }
                    self.go_on();
                }
                Some(2) => self.refused("这个被控端（命令行版）不支持文件传输"),
                _ => self.refused("被控端拒绝了文件连接（会话已结束？）"),
            },
            FILE_BATCH => {
                self.end_receiving(Err("对方没有发完就开始了下一批".into()));
                let (Some(id), Some(files), Some(total), Some(label)) = (r.u32(), r.u32(), r.u64(), r.str8()) else { return };
                let (code, req) = (r.u8().unwrap_or(FILE_FOR_SAVE), r.u32().unwrap_or(0));
                self.wants.remove(&req);
                let purpose = if code == FILE_FOR_FETCH { Purpose::Fetch(req) } else { Purpose::Save };
                let now = now_us();
                self.page.save(id, Save::Begin { purpose, label: &label, files, total });
                self.events.push(FileEvent::Progress { dir: Dir::Recv, id, label: label.clone(), done: 0, total, bytes_per_s: 0.0, queued: 0, purpose });
                self.inc = Some(Receiving { id, label, total, done: 0, purpose, cur: None, stopped: false, started: now, last: now, meter: Meter::new(now) });
            }
            FILE_BEGIN | FILE_DATA | FILE_END => {
                let Some(b) = self.inc.as_mut().filter(|b| !b.stopped) else { return };
                let id = b.id;
                let ok = match ty {
                    FILE_BEGIN => (|| {
                        let (kind, size, path) = (r.u8(), r.u64(), r.str16());
                        let (Some(kind), Some(size), Some(path)) = (kind, size, path) else { return Ok(()) };
                        let clean = sanitize(&path).join("/");
                        if clean.is_empty() {
                            return Err(format!("无效的文件名「{path}」"));
                        }
                        if kind == 1 {
                            self.page.save(id, Save::Folder(&clean));
                        } else {
                            self.page.save(id, Save::File { path: &clean, size });
                            b.cur = Some((path, size, 0));
                        }
                        Ok(())
                    })(),
                    FILE_DATA => {
                        b.done += body.len() as u64;
                        match &mut b.cur {
                            Some((path, size, got)) => {
                                *got += body.len() as u64;
                                if got > size {
                                    Err(format!("「{path}」收到的数据比大小多"))
                                } else {
                                    self.page.save(id, Save::Data(body));
                                    Ok(())
                                }
                            }
                            None => Ok(()),
                        }
                    }
                    _ => match b.cur.take() {
                        Some((path, want, got)) if want != got => Err(format!("「{path}」没有收完整（{} / {}）", size(got), size(want))),
                        Some(_) => {
                            self.page.save(id, Save::FileEnd);
                            Ok(())
                        }
                        None => Ok(()),
                    },
                };
                if let Err(why) = ok {
                    return self.save_failed(id, why);
                }
                let now = now_us();
                let Some(b) = self.inc.as_mut().filter(|b| now.saturating_sub(b.last) >= PROGRESS_US) else { return };
                b.last = now;
                let bytes_per_s = b.meter.rate(now, b.done);
                let (label, done, total, purpose) = (b.label.clone(), b.done, b.total, b.purpose);
                self.events.push(FileEvent::Progress { dir: Dir::Recv, id, label, done, total, bytes_per_s, queued: 0, purpose });
            }
            FILE_BATCH_END => {
                let (Some(id), Some(status)) = (r.u32(), r.u8()) else { return };
                if self.inc.as_ref().is_none_or(|b| b.id != id) {
                    return;
                }
                let why = r.str16().filter(|w| !w.is_empty());
                self.end_receiving(match status {
                    FILE_END_OK if self.inc.as_ref().is_some_and(|b| b.cur.is_some()) => Err("最后一个文件没有收完整".into()),
                    FILE_END_OK => Ok(true),
                    FILE_END_CANCELLED => Ok(false),
                    _ => Err(why.map(|w| format!("对方电脑上{w}")).unwrap_or_else(|| "对方中止了发送".into())),
                });
            }
            FILE_CANCEL => {
                let (Some(id), by) = (r.u32(), r.u8()) else { return };
                let why = r.str16().filter(|w| !w.is_empty());
                let stop = if by == Some(FILE_CANCEL_USER) { Stop::PeerCancelled } else { Stop::PeerFailed(why) };
                if self.out.as_ref().is_some_and(|s| s.o.id == id) {
                    self.stop_sending(stop);
                }
            }
            FILE_NOTICE => self.events.push(FileEvent::Notice(String::from_utf8_lossy(body).into_owned())),
            FILE_LIST => {
                let (Some(req), Some(clip)) = (r.u32(), r.u32()) else { return };
                let mut w = Writer::with_capacity(64);
                match self.picture.as_ref().filter(|(id, _)| *id == clip) {
                    Some((_, png)) => {
                        w.u32(req).u8(1).u32(1).u8(0).u64(png.len() as u64).u64(0).str16(CLIP_IMAGE_NAME);
                        self.message(FILE_LISTING, &w.0);
                    }
                    None => self.cannot(req, CLIP_GONE),
                }
            }
            FILE_GET => {
                let (Some(req), Some(clip), Some(index), Some(offset)) = (r.u32(), r.u32(), r.u32(), r.u64()) else { return };
                let most = r.u64().filter(|&m| m > 0).unwrap_or(u64::MAX);
                let Some(png) = self.picture.as_ref().filter(|(id, _)| *id == clip && matches!(index, 0 | FILE_GET_ALL)).map(|p| p.1.clone()) else {
                    return self.cannot(req, CLIP_GONE);
                };
                let id = self.batch_id();
                let (code, from) = if index == 0 { (FILE_FOR_STREAM, offset.min(png.len() as u64)) } else { (FILE_FOR_FETCH, 0) };
                let size = (png.len() as u64 - from).min(if index == 0 { most } else { u64::MAX });
                let source = Source::Memory(Item { rel: CLIP_IMAGE_NAME.into(), size, dir: false }, png);
                let label = format!("「{CLIP_IMAGE_NAME}」");
                self.enqueue(Outgoing { id, source, from, code, purpose: Purpose::Fetch(req), req: Some(req), label });
            }
            FILE_DIR_LIST => {
                let Some((req, last, part)) = dir_part(body) else { return };
                let Some((Wanted::Dir(got), at)) = self.wants.get_mut(&req) else { return };
                add_part(got, part);
                *at = now_us();
                if last {
                    if let Some((Wanted::Dir(Some(list)), _)) = self.wants.remove(&req) {
                        self.answers.push(Answer::Dir(Ok(list)));
                    }
                }
            }
            FILE_REQ_FAILED => {
                if let (Some(req), Some(why)) = (r.u32(), r.str16()) {
                    self.want_failed(req, why);
                }
            }
            _ => {}
        }
    }

    /// Ok(true): complete; Ok(false): the host's person cancelled it.
    fn end_receiving(&mut self, how: Result<bool, String>) {
        let Some(b) = self.inc.take().filter(|b| !b.stopped) else { return };
        let (dir, id, label) = (Dir::Recv, b.id, b.label);
        self.page.save(id, if how == Ok(true) { Save::Done } else { Save::Discard });
        self.events.push(match how {
            Ok(true) => {
                let secs = now_us().saturating_sub(b.started) as f64 / 1e6;
                FileEvent::Done { dir, id, label, total: b.done, items: Vec::new(), skipped: 0, purpose: b.purpose, secs }
            }
            Ok(false) => FileEvent::Cancelled { dir, id, label, by_peer: true },
            Err(why) => FileEvent::Failed { dir, id, label, why },
        });
    }

    // ---- sending ----

    fn batch_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id - 1
    }

    fn enqueue(&mut self, o: Outgoing) {
        if self.closed {
            let (dir, id, label) = (Dir::Send, o.id, o.label);
            return self.events.push(FileEvent::Failed { dir, id, label, why: GONE.into() });
        }
        self.queue.push_back(o);
        self.go_on();
    }

    /// Sends until bytes of the page's are needed.
    fn go_on(&mut self) {
        if !self.open || self.closed {
            return;
        }
        loop {
            let Some(s) = &mut self.out else {
                let Some(o) = self.queue.pop_front() else { return };
                let total = o.source.items().iter().map(|i| i.size).sum();
                let files = o.source.items().iter().filter(|i| !i.dir).count() as u32;
                self.page.send(&frame_msg(FILE_BATCH, &batch_head(o.id, files, total, &o.label, o.code, o.req)));
                let now = now_us();
                self.out = Some(Sending { o, total, done: 0, index: 0, at: None, skipped: 0, started: now, last: 0, meter: Meter::new(now) });
                self.progress();
                continue;
            };
            let Some(item) = s.o.source.items().get(s.index) else {
                let mut end = Writer::with_capacity(8);
                end.u32(s.o.id).u8(FILE_END_OK);
                self.page.send(&frame_msg(FILE_BATCH_END, &end.0));
                let s = self.out.take().unwrap();
                let secs = now_us().saturating_sub(s.started) as f64 / 1e6;
                let (dir, id, label, purpose) = (Dir::Send, s.o.id, s.o.label, s.o.purpose);
                self.events.push(FileEvent::Done { dir, id, label, total: s.done, items: Vec::new(), skipped: s.skipped, purpose, secs });
                continue;
            };
            let at = match s.at {
                Some(at) => at,
                None => {
                    let mut b = Writer::with_capacity(item.rel.len() + 16);
                    b.u8(item.dir as u8).u64(if item.dir { 0 } else { item.size }).str16(&item.rel);
                    self.page.send(&frame_msg(FILE_BEGIN, &b.0));
                    if item.dir {
                        s.index += 1;
                        continue;
                    }
                    s.at = Some(0);
                    0
                }
            };
            if at == item.size {
                self.page.send(&frame_msg(FILE_END, &[]));
                s.index += 1;
                s.at = None;
                continue;
            }
            match &s.o.source {
                Source::Page(_) => return self.page.read(s.o.id, s.index, at, (item.size - at).min(READ as u64) as usize),
                Source::Memory(item, bytes) => {
                    for part in bytes[s.o.from as usize..][..item.size as usize].chunks(FILE_CHUNK) {
                        self.page.send(&frame_msg(FILE_DATA, part));
                    }
                    s.at = Some(item.size);
                    s.done = item.size;
                }
            }
        }
    }

    fn progress(&mut self) {
        let queued = self.queue.len() as u32;
        let Some(s) = &mut self.out else { return };
        let now = now_us();
        if now.saturating_sub(s.last) < PROGRESS_US && s.last != 0 {
            return;
        }
        s.last = now;
        let bytes_per_s = s.meter.rate(now, s.done);
        let (id, label, done, total, purpose) = (s.o.id, s.o.label.clone(), s.done, s.total, s.o.purpose);
        self.events.push(FileEvent::Progress { dir: Dir::Send, id, label, done, total, bytes_per_s, queued, purpose });
    }

    fn stop_sending(&mut self, stop: Stop) {
        let Some(s) = self.out.take() else { return };
        let (dir, id, label) = (Dir::Send, s.o.id, s.o.label);
        let mut end = Writer::with_capacity(8);
        match &stop {
            Stop::Cancelled => end.u32(id).u8(FILE_END_CANCELLED),
            Stop::Error(why) => end.u32(id).u8(FILE_END_FAILED).str16(why),
            _ => end.u32(id).u8(FILE_END_FAILED),
        };
        if !matches!(stop, Stop::Lost) {
            self.page.send(&frame_msg(FILE_BATCH_END, &end.0));
        }
        self.events.push(match stop {
            Stop::Cancelled => FileEvent::Cancelled { dir, id, label, by_peer: false },
            Stop::PeerCancelled => FileEvent::Cancelled { dir, id, label, by_peer: true },
            Stop::PeerFailed(why) => {
                let why = why.map(|w| format!("对方电脑上{w}")).unwrap_or_else(|| "对方停止了接收".into());
                FileEvent::Failed { dir, id, label, why }
            }
            Stop::Error(why) => FileEvent::Failed { dir, id, label, why },
            Stop::Lost => FileEvent::Failed { dir, id, label, why: GONE.into() },
        });
        self.go_on();
    }

    // ---- requests ----

    fn want(&mut self, w: Wanted) -> u32 {
        let req = self.next_req;
        self.next_req += 1;
        self.wants.insert(req, (w, now_us()));
        req
    }

    fn want_failed(&mut self, req: u32, why: String) {
        match self.wants.remove(&req) {
            Some((Wanted::Dir(_), _)) => self.answers.push(Answer::Dir(Err(why))),
            Some((Wanted::Download(label), _)) => self.events.push(FileEvent::Notice(format!("无法下载{label}：{why}"))),
            Some((Wanted::Fetch, _)) | None => {}
        }
    }

    fn request(&mut self, ty: u8, body: &[u8]) {
        if self.open {
            self.message(ty, body);
        } else {
            self.early.push(frame_msg(ty, body));
        }
    }

    fn message(&mut self, ty: u8, body: &[u8]) {
        if !self.closed {
            self.page.send(&frame_msg(ty, body));
        }
    }

    fn cannot(&mut self, req: u32, why: &str) {
        let mut w = Writer::with_capacity(8 + why.len());
        w.u32(req).str16(why);
        self.message(FILE_REQ_FAILED, &w.0);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{end_of, sink, tmpdir, to, Events};
    use super::*;
    use std::net::TcpListener;

    /// A page whose files are in memory.
    #[derive(Default)]
    struct Memory {
        reads: Vec<(u32, usize, u64, usize)>,
        saved: Vec<(String, Vec<u8>)>,
        begun: Vec<Purpose>,
        done: usize,
        discarded: usize,
    }

    struct Here(TcpStream, Arc<Mutex<Memory>>);

    impl Page for Here {
        fn send(&mut self, bytes: &[u8]) {
            let _ = self.0.write_all(bytes);
        }
        fn read(&mut self, id: u32, index: usize, at: u64, len: usize) {
            self.1.lock().unwrap().reads.push((id, index, at, len));
        }
        fn save(&mut self, _: u32, step: Save) {
            let mut m = self.1.lock().unwrap();
            match step {
                Save::Begin { purpose, .. } => m.begun.push(purpose),
                Save::Folder(p) => m.saved.push((format!("{p}/"), Vec::new())),
                Save::File { path, .. } => m.saved.push((path.into(), Vec::new())),
                Save::Data(b) => m.saved.last_mut().unwrap().1.extend_from_slice(b),
                Save::FileEnd => {}
                Save::Done => m.done += 1,
                Save::Discard => m.discarded += 1,
            }
        }
    }

    struct Both {
        files: CarriedFiles,
        sock: TcpStream,
        memory: Arc<Mutex<Memory>>,
        host: FileLink,
        host_events: Events,
        events: Vec<FileEvent>,
    }

    impl Both {
        fn new(dest: DestFn) -> Both {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let sock = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let memory = Arc::new(Mutex::new(Memory::default()));
            let files = CarriedFiles::new(42, Box::new(Here(sock.try_clone().unwrap(), memory.clone())));
            let (mut s, _) = listener.accept().unwrap();
            let (ty, body) = read_msg(&mut s).unwrap();
            assert_eq!((ty, FileLink::hello_token(&body)), (FILE_HELLO, Some(42)));
            let (tx, host_events) = mpsc::channel();
            let host = FileLink::accept(s, dest, sink(tx)).unwrap();
            Both { files, sock, memory, host, host_events, events: Vec::new() }
        }

        /// Until `done`; `source`: the files being sent.
        fn run(&mut self, source: &[&[u8]], mut done: impl FnMut(&mut Both) -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            let mut buf = [0; 30_000];
            while !done(self) {
                assert!(Instant::now() < end, "timed out: {:?}", self.events);
                match self.sock.read(&mut buf) {
                    Ok(0) => self.files.lost(),
                    Ok(n) => self.files.received(&buf[..n]),
                    Err(_) => {}
                }
                let reads = std::mem::take(&mut self.memory.lock().unwrap().reads);
                for (id, index, at, len) in reads {
                    if let Some(f) = source.get(index) {
                        self.files.read(id, index, at, Ok(&f[at as usize..][..len]));
                    }
                }
                self.events.extend(self.files.take_events());
            }
        }

        fn over(&self) -> bool {
            self.events.iter().any(|e| matches!(e, FileEvent::Done { .. } | FileEvent::Failed { .. } | FileEvent::Cancelled { .. }))
        }
    }

    #[test]
    fn a_page_sends_files() {
        let d = tmpdir("carried-send");
        let mut b = Both::new(to(&d));
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7) as u8).collect();
        let item = |rel: &str, size: usize, dir| Item { rel: rel.into(), size: size as u64, dir };
        let items = vec![item("照片", 0, true), item("照片/a.bin", big.len(), false), item("照片/空", 0, false)];
        b.files.send(items, Purpose::Save);
        b.run(&[&[], &big, &[]], |b| b.over());
        assert!(matches!(&b.events.last(), Some(FileEvent::Done { dir: Dir::Send, total: 3_000_000, .. })), "{:?}", b.events);
        assert!(matches!(end_of(&b.host_events, Dir::Recv), FileEvent::Done { .. }));
        assert_eq!(fs::read(d.join("照片/a.bin")).unwrap(), big);
        assert_eq!(fs::read(d.join("照片/空")).unwrap(), b"");

        // The page can't read one, and one is cancelled: nothing is left there.
        b.events.clear();
        let id = b.files.send(vec![item("b", 10, false)], Purpose::Save);
        b.files.read(id, 0, 0, Err("没有权限".into()));
        b.run(&[], |b| b.over());
        assert!(matches!(&b.events.last(), Some(FileEvent::Failed { why, .. }) if why.contains("没有权限")));
        assert!(matches!(end_of(&b.host_events, Dir::Recv), FileEvent::Failed { .. }));
        b.files.send(vec![item("c", 10, false)], Purpose::Save);
        assert!(b.files.cancel(Dir::Send) && !b.files.cancel(Dir::Send));
        assert!(matches!(end_of(&b.host_events, Dir::Recv), FileEvent::Cancelled { by_peer: true, .. }));
        assert!(!d.join("b").exists() && !d.join("c").exists());
        b.host.close();
        b.events.clear();
        b.run(&[], |b| matches!(b.events.last(), Some(FileEvent::Closed(_))));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_page_receives_files() {
        let d = tmpdir("carried-recv");
        fs::create_dir(d.join("文件夹")).unwrap();
        let big: Vec<u8> = (0..700_000u32).map(|i| (i * 13) as u8).collect();
        fs::write(d.join("文件夹/x.bin"), &big).unwrap();
        fs::write(d.join("y"), b"why").unwrap();
        let mut b = Both::new(to(&d));
        assert!(b.host.send(vec![d.join("文件夹"), d.join("y")]));
        b.run(&[], |b| b.over());
        assert!(matches!(end_of(&b.host_events, Dir::Send), FileEvent::Done { .. }));
        let m = std::mem::take(&mut *b.memory.lock().unwrap());
        assert_eq!((m.done, m.discarded, m.begun), (1, 0, vec![Purpose::Save]));
        assert_eq!(m.saved, [("文件夹/".into(), vec![]), ("文件夹/x.bin".into(), big), ("y".into(), b"why".to_vec())]);

        // What the page can't keep, the host stops sending.
        b.events.clear();
        assert!(b.host.send(vec![d.join("y")]));
        b.run(&[], |b| !b.memory.lock().unwrap().begun.is_empty());
        if !b.over() {
            let id = match b.events.last() {
                Some(FileEvent::Progress { id, .. }) => *id,
                e => panic!("{e:?}"),
            };
            b.files.save_failed(id, "浏览器的空间不够".into());
            b.run(&[], |b| b.over());
            assert_eq!(b.memory.lock().unwrap().discarded, 1);
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_page_browses_and_fetches() {
        let d = tmpdir("carried-browse");
        fs::write(d.join("z.txt"), b"zzz").unwrap();
        let mut b = Both::new(to(&d));
        b.host.set_browse(Arc::new(Browse { places: Box::new(Vec::new), access: Box::new(|| Ok(Box::new(()))) }));
        b.files.list_dir(d.to_str().unwrap(), false);
        let mut got = Vec::new();
        b.run(&[], |b| {
            got.extend(b.files.take_answers());
            !got.is_empty()
        });
        let Answer::Dir(Ok(list)) = &got[0] else { panic!("{got:?}") };
        assert_eq!(list.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["z.txt"]);
        b.files.download(&[list.entries[0].path.clone()]);
        b.run(&[], |b| b.over());
        assert_eq!(b.memory.lock().unwrap().saved, [("z.txt".to_string(), b"zzz".to_vec())]);

        b.files.list_dir("/no/such/folder", false);
        let mut got = Vec::new();
        b.run(&[], |b| {
            got.extend(b.files.take_answers());
            !got.is_empty()
        });
        assert!(matches!(&got[0], Answer::Dir(Err(_))));

        // A picture copied in the page, as the host takes it.
        let png: Vec<u8> = (0..600_000u32).map(|i| (i * 3) as u8).collect();
        b.files.offer_picture(9, png.clone());
        b.events.clear();
        let got = b.host.fetch_clip(9);
        b.run(&[], |b| b.over());
        let paths = got.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(fs::read(&paths[0]).unwrap(), png);
        assert!(b.host.fetch_clip(10).recv_timeout(Duration::from_millis(1)).is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
