//! Wire constants. Keep in sync with host/Sources/UulanMac/Proto.swift and PROTOCOL.md.

pub const VERSION: u16 = 2;
pub const MAGIC: u16 = 0x4C53;
pub const MAX_PAYLOAD: usize = 1376;
/// Video bytes per fragment once the viewer asked for small packets (T_SMALL_PACKETS): 1200 bytes
/// of UDP payload, which fits a path with an MTU of 1280.
pub const SMALL_PAYLOAD: usize = 1176;
/// U_VIDEO flags: the frame is a keyframe; its fragments carry SMALL_PAYLOAD bytes each; it is
/// a region packet (`regions`: 局部更新, only once granted in HelloAck).
pub const VIDEO_F_KEY: u8 = 1 << 0;
pub const VIDEO_F_SMALL: u8 = 1 << 1;
pub const VIDEO_F_REGION: u8 = 1 << 2;

// TCP
pub const T_HELLO: u8 = 0x01;
pub const T_HELLO_ACK: u8 = 0x02;
pub const T_KEY: u8 = 0x03;
pub const T_MOUSE_BUTTON: u8 = 0x04;
pub const T_SCROLL: u8 = 0x05;
/// Scroll flags (trailing u8; older viewers leave it out, older hosts ignore it).
/// Continuous scrolling (trackpad, touch, a wheel already smoothed on the viewer): the host
/// passes it on as it is instead of letting a smoothing tool there (Mos) smooth it again.
pub const SCROLL_F_PRECISE: u8 = 1 << 0;
/// With PRECISE: the fingers have left the trackpad, this is what it coasts on with.
pub const SCROLL_F_COASTING: u8 = 1 << 1;

/// What a scroll comes from ([`T_SCROLL`]'s flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollKind {
    /// A mouse wheel: whole notches.
    Wheel,
    /// Fingers on a trackpad or a touch screen, or a wheel already smoothed on the viewer.
    Fingers,
    /// The trackpad coasting on after the fingers.
    Coasting,
}

impl ScrollKind {
    pub fn flags(self) -> u8 {
        match self {
            ScrollKind::Wheel => 0,
            ScrollKind::Fingers => SCROLL_F_PRECISE,
            ScrollKind::Coasting => SCROLL_F_PRECISE | SCROLL_F_COASTING,
        }
    }

    pub fn from_flags(f: u8) -> Self {
        match (f & SCROLL_F_PRECISE != 0, f & SCROLL_F_COASTING != 0) {
            (false, _) => ScrollKind::Wheel,
            (true, false) => ScrollKind::Fingers,
            (true, true) => ScrollKind::Coasting,
        }
    }

    /// Continuous scrolling, not wheel notches.
    pub fn precise(self) -> bool {
        self != ScrollKind::Wheel
    }
}
pub const T_REQUEST_KEYFRAME: u8 = 0x06;
pub const T_CURSOR_SHAPE: u8 = 0x07;
pub const T_CURSOR_SET: u8 = 0x08;
pub const T_RELEASE_ALL: u8 = 0x09;
pub const T_CLIPBOARD: u8 = 0x0A;
/// Host -> client before closing: u8 reason (BYE_*). Client -> host: only BYE_COMING_BACK.
pub const T_BYE: u8 = 0x0B;
/// Host -> client: adaptive stream targets (12 B LE).
pub const T_STREAM_TARGETS: u8 = 0x0C;
/// Client -> host: u8 1 = window visible, 0 = minimized (host drops to a low frame rate).
pub const T_VISIBILITY: u8 = 0x0D;
/// Client -> host: u16 w, u16 h = video area of the window in physical pixels.
pub const T_VIEWPORT: u8 = 0x0E;
/// Host -> client: u16 w, u16 h, u32 first frame id at that size.
pub const T_STREAM_SIZE: u8 = 0x0F;
/// Client -> host: u8 PRIVACY_MODE_*. Host -> client: u8 PRIVACY_* after each change (and when
/// the host turns it off itself). Older hosts only know mode 1 and take 2 as off (they answer
/// PRIVACY_OFF); hosts that can't turn their displays off answer PRIVACY_ON (covered instead).
pub const T_PRIVACY: u8 = 0x20;
pub const PRIVACY_MODE_OFF: u8 = 0;
/// Black windows over the host's displays, left out of the capture.
pub const PRIVACY_MODE_COVER: u8 = 1;
/// The host's displays go dark (熄屏): Windows turns them off and streams a virtual display, the
/// Mac blacks them out.
pub const PRIVACY_MODE_DISPLAYS_OFF: u8 = 2;
pub const PRIVACY_OFF: u8 = 0;
pub const PRIVACY_ON: u8 = 1;
pub const PRIVACY_UNSUPPORTED: u8 = 2;
pub const PRIVACY_DISPLAYS_OFF: u8 = 3;
/// Someone at the host turned it off (Ctrl+Alt+P / ⌃⌥P there). Older viewers just untick it.
pub const PRIVACY_OFF_AT_HOST: u8 = 4;
/// Client -> host: please send the files on your clipboard over the file connection.
pub const T_FILE_PULL: u8 = 0x21;
/// Host -> client: u8 1 = the lock screen, sign-in screen or a UAC prompt is up and this host
/// can't capture it (it isn't the system service), 0 = the desktop is back.
pub const T_SECURE_DESKTOP: u8 = 0x22;
/// Host -> client: u8 1 + UTF-8 exe name = the window in front runs as administrator and Windows
/// drops this host's injected input to it (the host isn't elevated, e.g. not the system service);
/// sent again while the viewer keeps trying. u8 0 = input goes through again. Older viewers ignore it.
pub const T_INPUT_BLOCKED: u8 = 0x23;
/// Host -> client, right before the host ends the session because something went wrong on its
/// side: u8 flags (HOST_ERROR_RETRY: reconnecting may help), then UTF-8 text for the user. Older
/// viewers ignore it and only see the connection close.
pub const T_HOST_ERROR: u8 = 0x24;
pub const HOST_ERROR_RETRY: u8 = 1;
/// Client -> host: picture for the host's privacy screen, sent in chunks over the control TCP
/// stream: u32 total_len (0 = clear, back to black), u32 offset, bytes chunk. Older hosts ignore
/// it.
pub const T_PRIVACY_IMAGE: u8 = 0x25;
/// Max bytes per T_PRIVACY_IMAGE chunk (well under the 1 MiB TCP control message limit).
pub const PRIVACY_IMAGE_CHUNK: usize = 256 * 1024;
/// Host -> client: chroma subsampling changed mid-session (u8 0 = 4:2:0, 1 = 4:4:4), e.g. when the
/// host falls back from 4:4:4 to 4:2:0. Older viewers ignore it.
pub const T_CHROMA: u8 = 0x26;
/// Client -> host: u8 1 = send video in small packets (SMALL_PAYLOAD, VIDEO_F_SMALL) from the next
/// frame on, 0 = full-size ones again. The viewer asks when full-size packets never get through but
/// small ones do (a VPN or tunnel with a small MTU that drops them without a word). Older hosts
/// ignore it.
pub const T_SMALL_PACKETS: u8 = 0x27;
/// 副屏 (`second_screen`; only in a session whose Hello asked for one, of a host with
/// CAP_SECOND_SCREEN). Host -> client: u8 side (`Side::code`; 0: the host has no display of its own),
/// after the HelloAck and after each move. Client -> host: u8 side to move it to, 0 = the person ended
/// it: the host takes the display away at once instead of keeping it for a reconnect.
pub const T_SECOND_SCREEN: u8 = 0x28;
pub const BYE_REPLACED: u8 = 1;
pub const BYE_CLOSED_ON_HOST: u8 = 2;
/// The viewer closes this connection only to make the next one (new settings): its privacy screen
/// stays as it is until then. Older hosts ignore it.
pub const BYE_COMING_BACK: u8 = 3;

/// In the Hello's stream trailer beside `regions::CAP_*`, never in the answer: the viewer had the
/// privacy screen on when its last session here ended and asks for it again: the host goes on with it
/// as it is, instead of showing the displays in between.
pub const HELLO_RESUME_PRIVACY: u32 = 1 << 11;

/// The Hello's codec byte. PREFER_HEVC: H.264 would do, but HEVC is welcome where the host's encoder
/// is as fast with it ("automatic"); hosts from before it take it for H.264, as they were asked then.
pub const CODEC_H264: u8 = 0;
pub const CODEC_HEVC: u8 = 1;
pub const CODEC_PREFER_HEVC: u8 = 2;

// Hello flags / granted flags
pub const F_CURSOR_IN_VIDEO: u8 = 1 << 0;
pub const F_AUDIO: u8 = 1 << 1;
pub const F_CLIPBOARD: u8 = 1 << 2;
pub const F_TELEMETRY: u8 = 1 << 3;
/// Copy-paste of files (FILE_BATCH purposes, FILE_PASTE / FILE_LIST / FILE_GET, Clipboard format 1).
/// Asked for together with F_CLIPBOARD; granted by hosts that support it.
pub const F_FILE_CLIP: u8 = 1 << 4;
/// The viewer may browse the host's files and download what it picks (FILE_DIR / FILE_FETCH).
/// Always asked for; granted by hosts that answer them.
pub const F_FILE_BROWSE: u8 = 1 << 5;
/// Bidirectional virtual file clipboard: both sides announce copied files via T_CLIPBOARD format 1
/// and serve FILE_LIST / FILE_GET symmetrically over the file connection.
/// Asked for together with F_CLIPBOARD | F_FILE_CLIP; ignored by older hosts.
pub const F_FILE_CLIP_BIDIR: u8 = 1 << 6;
/// Optional 4:4:4 chroma subsampling (crisper small text & code over LAN); ignored by older hosts.
pub const F_CHROMA_444: u8 = 1 << 7;

/// Clipboard (0x0A) formats.
pub const CLIP_TEXT: u8 = 0;
/// Bidirectional (H -> C under F_FILE_CLIP; C -> H under F_FILE_CLIP_BIDIR): files on the
/// sender's clipboard (ids for FILE_LIST / FILE_GET), see files::ClipFiles. Empty tops = withdraw.
pub const CLIP_FILES: u8 = 1;
/// Both ways, under F_FILE_CLIP_BIDIR: a picture (a screenshot, "Copy image") on the sender's
/// clipboard, as a PNG kept like copied files: the same payload as CLIP_FILES with one entry,
/// fetched over the file connection right away and put on the receiver's clipboard as a picture.
/// Older peers ignore the format.
pub const CLIP_IMAGE: u8 = 2;

// Telemetry / StreamTargets schema & flag bits
/// 2 = schema 1 + u32 pkts_expected_big, u32 pkts_missing_big (frames > BIG_FRAME_PKTS fragments).
pub const TELEMETRY_SCHEMA: u8 = 2;
pub const BIG_FRAME_PKTS: u16 = 48;
pub const STREAM_TARGETS_SCHEMA: u8 = 1;
pub const TELEM_F_CLOCK_VALID: u8 = 1 << 0;
pub const TELEM_F_VSYNC: u8 = 1 << 1;
pub const TELEM_F_TEARING: u8 = 1 << 2;
/// StreamTargets reason: why the host changed its frame rate / bitrate.
pub const REASON_INIT: u8 = 0;
pub const REASON_ENCODE: u8 = 1;
pub const REASON_DECODE: u8 = 2;
pub const REASON_NETWORK: u8 = 3;
pub const REASON_PROBE: u8 = 4;
pub const REASON_ROLLBACK: u8 = 5;
/// Frame rate while the viewer's window is minimized (T_VISIBILITY 0).
pub const HIDDEN_FPS: u32 = 10;

// File connection: a second TCP connection to the control port whose first message is
// FILE_HELLO (u32 session token) instead of T_HELLO. Same framing; both directions carry
// batches independently. See PROTOCOL.md.
pub const FILE_HELLO: u8 = 0x40;
/// u32 batch id, u32 file count, u64 total bytes, str8 label (the first item's name).
pub const FILE_BATCH: u8 = 0x41;
/// u8 kind (0 file, 1 directory), u64 size, u16 len + UTF-8 relative path ('/'-separated).
pub const FILE_BEGIN: u8 = 0x42;
/// Raw bytes of the open file, at most FILE_CHUNK.
pub const FILE_DATA: u8 = 0x43;
/// The open file is complete.
pub const FILE_END: u8 = 0x44;
/// u32 batch id, u8 status (FILE_END_*), then optionally str16 why (status 1: what went wrong).
pub const FILE_BATCH_END: u8 = 0x45;
/// Receiver -> sender: u32 batch id, stop sending it; then optionally u8 reason (FILE_CANCEL_*)
/// and str16 why (reason 0: what went wrong). Old senders read only the batch id.
pub const FILE_CANCEL: u8 = 0x46;
/// UTF-8 text to show the person on the other side (e.g. "nothing copied").
pub const FILE_NOTICE: u8 = 0x47;
/// Client -> host: u32 req, u32 batch id: paste a FILE_FOR_PASTE batch received before once more.
/// Answered with FILE_REQ_FAILED when the host no longer has it (the client then sends it again).
pub const FILE_PASTE: u8 = 0x48;
/// Bidirectional: u32 req, u32 clip id: list the copied files (FILE_LISTING / FILE_REQ_FAILED).
pub const FILE_LIST: u8 = 0x49;
/// Bidirectional: u32 req, u8 flags (bit0: last part), u32 n, n x (u8 kind, u64 size,
/// u64 modified (ms since 1970, 0 unknown), str16 path). Folders come before their contents.
pub const FILE_LISTING: u8 = 0x4A;
/// Bidirectional: u32 req, u32 clip id, u32 index (into the listing; FILE_GET_ALL = every copied
/// item as one FILE_FOR_FETCH batch), u64 offset, optional trailing u64 max_len (0 or absent =
/// until EOF, for single-file stream reads).
pub const FILE_GET: u8 = 0x4B;
/// Bidirectional: u32 req, str16 why: FILE_PASTE / FILE_LIST / FILE_GET / FILE_DIR / FILE_FETCH
/// can't be served.
pub const FILE_REQ_FAILED: u8 = 0x4C;
pub const FILE_GET_ALL: u32 = u32::MAX;
/// Client -> host: u32 req, u8 flags (FILE_DIR_HIDDEN), str16 path ("" = the top level: places
/// and drives / volumes). Answered with FILE_DIR_LIST or FILE_REQ_FAILED.
pub const FILE_DIR: u8 = 0x4D;
/// Host -> client: u32 req, u8 flags (bit0 last part, bit1 has a parent), str16 dir (as listed,
/// "" top level), str16 parent, u32 n, n x (u8 kind (FILE_ENTRY_*), u64 size, u64 modified (ms
/// since 1970, 0 unknown), str16 name, str16 path). Long listings come in several parts.
pub const FILE_DIR_LIST: u8 = 0x4E;
/// Client -> host: u32 req, u16 n, n x str16 path: send these (files, folders) as one batch into
/// the client's Downloads (FILE_FOR_SAVE + u32 req). FILE_REQ_FAILED if it can't.
pub const FILE_FETCH: u8 = 0x4F;
/// FILE_DIR flags: list hidden files too.
pub const FILE_DIR_HIDDEN: u8 = 1;
/// FILE_DIR_LIST entry kinds: a file, a folder, a drive / volume, a place (home, Desktop, ...).
pub const FILE_ENTRY_FILE: u8 = 0;
pub const FILE_ENTRY_FOLDER: u8 = 1;
pub const FILE_ENTRY_DRIVE: u8 = 2;
pub const FILE_ENTRY_PLACE: u8 = 3;
/// FILE_BATCH trailer, u8 purpose: into Downloads (+ u32 req when FILE_FETCH asked for it) /
/// staged and pasted on the host / the host's copied files asked for with FILE_GET (+ u32 req) /
/// one file of them, streamed (+ u32 req).
pub const FILE_FOR_SAVE: u8 = 0;
pub const FILE_FOR_PASTE: u8 = 1;
pub const FILE_FOR_FETCH: u8 = 2;
pub const FILE_FOR_STREAM: u8 = 3;
pub const FILE_CHUNK: usize = 256 * 1024;
/// FILE_BATCH_END status: complete / failed on the sending side / cancelled by its user.
pub const FILE_END_OK: u8 = 0;
pub const FILE_END_FAILED: u8 = 1;
pub const FILE_END_CANCELLED: u8 = 2;
/// FILE_CANCEL reason: the receiver can't take it (disk full, ...) / its user cancelled.
pub const FILE_CANCEL_ERROR: u8 = 0;
pub const FILE_CANCEL_USER: u8 = 1;

// Optional TCP video connection: a separate TCP connection to the control port whose first message
// is VIDEO_HELLO (u32 session token). Keeps video away from UDP QoS while audio, mouse moves,
// ping/pong and telemetry continue over UDP.
pub const VIDEO_HELLO: u8 = 0x50;
/// Client -> host on the video TCP connection once decoder/renderer & FrameSink are ready.
pub const VIDEO_READY: u8 = 0x51;
/// Host -> client on the video TCP connection: u8 flags(bit0=keyframe), u32 frame_id,
/// u64 capture_us, followed by raw Annex-B access unit bytes.
pub const VIDEO_FRAME: u8 = 0x52;
/// Header after u32 len on VIDEO_FRAME: u8 type + u8 flags + u32 frame_id + u64 capture_us.
pub const TCP_VIDEO_FRAME_HEADER: usize = 14;
/// Maximum TCP video message length (16 MiB, enough for high-bitrate 4K keyframes).
pub const MAX_VIDEO_FRAME: usize = 16 << 20;
/// Starting bitrate cap (kbps) when video runs over TCP (avoids initial WAN bufferbloat).
pub const TCP_VIDEO_START_KBPS: u32 = 30_000;

// UDP
pub const U_VIDEO: u8 = 0x10;
pub const U_HELLO: u8 = 0x11;
pub const U_MOUSE_MOVE: u8 = 0x12;
pub const U_NACK: u8 = 0x13;
pub const U_PING: u8 = 0x14;
pub const U_PONG: u8 = 0x15;
pub const U_HEARTBEAT: u8 = 0x16;
pub const U_MOUSE_REL: u8 = 0x17;
pub const U_AUDIO: u8 = 0x18;
pub const U_TELEMETRY: u8 = 0x19;
/// Client -> host: the sequence numbers (u32 each) of sound packets that didn't arrive. Older hosts
/// ignore it.
pub const U_AUDIO_NACK: u8 = 0x1A;

// LAN discovery (UDP, control port + 2)
pub const D_REQUEST: u8 = 0x30;
pub const D_REPLY: u8 = 0x31;
pub const DEFAULT_PORT: u16 = 47800;

/// Host OS, appended after the host name in HelloAck and after the link trailer in discovery
/// replies (absent = macOS, from hosts that predate it).
pub const OS_MAC: u8 = 0;
pub const OS_WINDOWS: u8 = 1;

// Host capabilities: a u32 after the OS byte in HelloAck. The viewer offers a feature when the
// host has its bit, never by asking which OS the host runs. Hosts that predate the field are
// given `legacy_caps(host_os)`.
/// T_PRIVACY mode COVER: windows over the host's screens.
pub const CAP_PRIVACY_COVER: u32 = 1 << 0;
/// T_PRIVACY mode DISPLAYS_OFF: the host's screens go dark.
pub const CAP_PRIVACY_DISPLAYS_OFF: u32 = 1 << 1;
/// DISPLAYS_OFF with the viewer's screen trailer: a virtual display the viewer's size (超级屏).
pub const CAP_SUPER_SCREEN: u32 = 1 << 2;
/// T_PRIVACY's screen for 超级屏 the size of the viewer's own (hosts before 2026-12-19 take it as
/// none given, which is the same on Windows).
pub const OWN_SCREEN: (u16, u16, u16) = (0, 0, 0);
/// T_PRIVACY_IMAGE: a picture on the cover.
pub const CAP_PRIVACY_IMAGE: u32 = 1 << 3;
/// T_SECURE_DESKTOP: the host says when the lock screen / an elevation prompt is up.
pub const CAP_SECURE_DESKTOP: u32 = 1 << 4;
/// T_SMALL_PACKETS.
pub const CAP_SMALL_PACKETS: u32 = 1 << 5;
/// T_FILE_PULL: fetch what is copied on the host.
pub const CAP_FILE_PULL: u32 = 1 << 6;
/// The host streams a virtual display when it has none of its own.
pub const CAP_VIRTUAL_DISPLAY: u32 = 1 << 7;
/// T_INPUT_BLOCKED: the host says when an elevated window ignores injected input.
pub const CAP_INPUT_BLOCKED: u32 = 1 << 8;
/// T_VIEWPORT: the stream follows the viewer's window size.
pub const CAP_STREAM_RESIZE: u32 = 1 << 9;
/// Region updates (`regions`) of an HEVC stream, granted per session through the Hello's stream trailer.
pub const CAP_HEVC_REGIONS: u32 = 1 << 10;
/// Region updates whatever the stream's codec ([`sends_regions`]). Such a host has
/// [`CAP_HEVC_REGIONS`] too: viewers from before this bit look for that one.
pub const CAP_REGIONS_ANY_CODEC: u32 = 1 << 11;
/// The viewer can be a second screen of this host (Hello's second-screen trailer, T_SECOND_SCREEN).
pub const CAP_SECOND_SCREEN: u32 = 1 << 12;

/// Hello's session trailer, after the stream one: u8 kind (KIND_SECOND_SCREEN), str8 the viewer's
/// name, str8 its device id. Absent: remote control.
pub const KIND_SECOND_SCREEN: u8 = 1;

/// Whether a host with these capabilities sends region updates of an HEVC (or H.264) stream.
pub fn sends_regions(caps: u32, hevc: bool) -> bool {
    caps & (CAP_REGIONS_ANY_CODEC | if hevc { CAP_HEVC_REGIONS } else { 0 }) != 0
}

/// What a host that sends no capability field can do.
pub fn legacy_caps(host_os: u8) -> u32 {
    let common = CAP_PRIVACY_COVER
        | CAP_PRIVACY_DISPLAYS_OFF
        | CAP_PRIVACY_IMAGE
        | CAP_SMALL_PACKETS
        | CAP_FILE_PULL
        | CAP_VIRTUAL_DISPLAY
        | CAP_STREAM_RESIZE;
    if host_os == OS_WINDOWS {
        common | CAP_SUPER_SCREEN | CAP_SECURE_DESKTOP | CAP_INPUT_BLOCKED
    } else {
        common
    }
}

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn with_capacity(n: usize) -> Self {
        Writer(Vec::with_capacity(n))
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    /// u8 length + UTF-8 (truncated to 255 bytes on a char boundary).
    pub fn str8(&mut self, s: &str) -> &mut Self {
        let mut n = s.len().min(255);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.u8(n as u8).bytes(&s.as_bytes()[..n])
    }
    /// u16 length + UTF-8 (truncated to 65535 bytes on a char boundary).
    pub fn str16(&mut self, s: &str) -> &mut Self {
        let mut n = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.u16(n as u16).bytes(&s.as_bytes()[..n])
    }
    pub fn udp_header(&mut self, ty: u8, flags: u8, token: u32) -> &mut Self {
        self.u16(MAGIC).u8(ty).u8(flags).u32(token)
    }
}

pub struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.pos + n > self.b.len() {
            return None;
        }
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Some(s)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    pub fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|s| u16::from_le_bytes([s[0], s[1]]))
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|s| u64::from_le_bytes(s.try_into().unwrap()))
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        self.take(n)
    }
    /// u8 length + UTF-8.
    pub fn str8(&mut self) -> Option<String> {
        let n = self.u8()? as usize;
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    /// u16 length + UTF-8.
    pub fn str16(&mut self) -> Option<String> {
        let n = self.u16()? as usize;
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.b[self.pos..];
        self.pos = self.b.len();
        s
    }
}

/// A display of the host, as advertised in discovery replies and HelloAck.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub width: u16,
    pub height: u16,
    pub main: bool,
    pub name: String,
}

pub fn write_displays(w: &mut Writer, displays: &[DisplayInfo]) {
    w.u8(displays.len().min(255) as u8);
    for d in displays.iter().take(255) {
        w.u32(d.id).u16(d.width).u16(d.height).u8(d.main as u8).str8(&d.name);
    }
}

pub fn read_displays(r: &mut Reader) -> Option<Vec<DisplayInfo>> {
    let n = r.u8()?;
    let mut v = Vec::with_capacity(n as usize);
    for _ in 0..n {
        v.push(DisplayInfo { id: r.u32()?, width: r.u16()?, height: r.u16()?, main: r.u8()? != 0, name: r.str8()? });
    }
    Some(v)
}
