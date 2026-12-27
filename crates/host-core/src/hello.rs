//! The handshake, written once: the viewer's Hello, what the host grants, and the HelloAck.

use uulan_core::net::ScreenDevice;
use uulan_core::proto::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub version: u16,
    /// Requested stream size (0x0 = the display's own).
    pub req: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    /// With `hevc`: H.264 does as well, where this host's GPU is faster with it.
    pub hevc_optional: bool,
    pub flags: u8,
    pub display_id: u32,
    pub password: Vec<u8>,
    /// Trailer: the viewer window's video area (an in-place reconnect starts at that size).
    pub viewport: Option<(u32, u32)>,
    /// Trailer: the screen the viewer shows the session on (pixels, scale in percent).
    pub screen: Option<(u16, u16, u16)>,
    /// Trailer: stream extensions the viewer can take (`regions::CAP_REGIONS`, `CAP_TIERS`, `CAP_DUAL_ATLAS`, `CAP_444`,
    /// `CAP_H264_TOO`). The HelloAck then ends with the ones granted.
    pub stream: Option<u32>,
    /// Trailer: the viewer is to be this computer's second screen, not to control it.
    pub second_screen: Option<ScreenDevice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelloError {
    Malformed,
    Version(u16),
}

impl Hello {
    pub fn parse(body: &[u8]) -> Result<Hello, HelloError> {
        let mut r = Reader::new(body);
        let version = r.u16().ok_or(HelloError::Malformed)?;
        if version != VERSION {
            return Err(HelloError::Version(version));
        }
        let (Some(w), Some(h), Some(fps), Some(kbps), Some(codec), Some(flags), Some(display_id), Some(pw_len)) =
            (r.u16(), r.u16(), r.u16(), r.u32(), r.u8(), r.u8(), r.u32(), r.u16())
        else {
            return Err(HelloError::Malformed);
        };
        let password = r.bytes(pw_len as usize).ok_or(HelloError::Malformed)?.to_vec();
        let viewport = match (r.u16(), r.u16()) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        };
        let screen = match (r.u16(), r.u16(), r.u16()) {
            (Some(w), Some(h), Some(s)) if w > 0 && h > 0 => Some((w, h, s)),
            _ => None,
        };
        let stream = r.u32();
        let second_screen = (r.u8() == Some(KIND_SECOND_SCREEN))
            .then(|| ScreenDevice { name: r.str8().unwrap_or_default(), id: r.str8().unwrap_or_default() });
        Ok(Hello {
            version,
            req: (w as u32, h as u32),
            fps: fps as u32,
            kbps,
            hevc: codec == CODEC_HEVC || codec == CODEC_PREFER_HEVC,
            hevc_optional: codec == CODEC_PREFER_HEVC,
            flags,
            display_id,
            password,
            viewport,
            screen,
            stream,
            second_screen,
        })
    }

    /// The stream extensions granted: region updates to a viewer of a host that sends them of this
    /// codec (`caps`: the host's CAP_* bits).
    pub fn grant_stream(&self, caps: u32) -> u32 {
        use uulan_core::regions::{CAP_444, CAP_DUAL_ATLAS, CAP_REGIONS, CAP_TIERS};
        let asked = self.stream.unwrap_or(0);
        // Full chroma comes in tiered atlases: an older viewer can't take them.
        let full = if self.flags & F_CHROMA_444 != 0 { CAP_TIERS | CAP_444 } else { 0 };
        let needed = CAP_REGIONS | full;
        if asked & needed != needed || !sends_regions(caps, self.hevc) {
            return 0;
        }
        let dual = if asked & CAP_TIERS != 0 { CAP_DUAL_ATLAS } else { 0 };
        asked & (needed | CAP_TIERS | dual)
    }

    /// Asked for HEVC, but region updates in H.264 are better than none.
    pub fn h264_regions(&self) -> bool {
        self.stream.unwrap_or(0) & uulan_core::regions::CAP_H264_TOO != 0
    }

    /// The viewer is back, and had the privacy screen on: it goes on as it is.
    pub fn resume_privacy(&self) -> bool {
        self.stream.unwrap_or(0) & HELLO_RESUME_PRIVACY != 0
    }

    /// For tests and tools: the bytes a viewer sends.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(64);
        w.u16(self.version)
            .u16(self.req.0 as u16)
            .u16(self.req.1 as u16)
            .u16(self.fps as u16)
            .u32(self.kbps)
            .u8(match (self.hevc, self.hevc_optional) {
                (true, true) => CODEC_PREFER_HEVC,
                (true, false) => CODEC_HEVC,
                (false, _) => CODEC_H264,
            })
            .u8(self.flags)
            .u32(self.display_id)
            .u16(self.password.len() as u16)
            .bytes(&self.password);
        let vp = self.viewport.unwrap_or((0, 0));
        w.u16(vp.0 as u16).u16(vp.1 as u16);
        if let Some((sw, sh, sc)) = self.screen {
            w.u16(sw).u16(sh).u16(sc);
        } else if self.stream.is_some() || self.second_screen.is_some() {
            w.u16(0).u16(0).u16(0);
        }
        if self.stream.is_some() || self.second_screen.is_some() {
            w.u32(self.stream.unwrap_or(0));
        }
        if let Some(d) = &self.second_screen {
            w.u8(KIND_SECOND_SCREEN).str8(&d.name).str8(&d.id);
        }
        w.0
    }
}

/// The feature flags a host grants for the flags a viewer asked for. `file_link`: the host
/// answers the file connection (copied files, browsing). 4:4:4 is added once the encoder has it.
pub fn grant(flags: u8, file_link: bool) -> u8 {
    let mut g = flags & (F_CURSOR_IN_VIDEO | F_AUDIO | F_CLIPBOARD | F_TELEMETRY);
    if file_link {
        if g & F_CLIPBOARD != 0 {
            g |= flags & F_FILE_CLIP;
            if g & F_FILE_CLIP != 0 {
                g |= flags & F_FILE_CLIP_BIDIR;
            }
        }
        g |= flags & F_FILE_BROWSE;
    }
    g
}

#[derive(Clone, Debug)]
pub struct HelloAck {
    pub token: u32,
    pub udp_port: u16,
    pub size: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    pub granted: u8,
    pub display_id: u32,
    pub displays: Vec<DisplayInfo>,
    pub name: String,
    pub os: u8,
    pub caps: u32,
    /// The stream extensions granted, for a Hello that had the stream trailer.
    pub stream: Option<u32>,
    /// This computer's `uulan_core::device::id()`: the viewer knows it by that, not its address.
    pub device_id: String,
}

impl HelloAck {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(256);
        w.u8(0)
            .u32(self.token)
            .u16(self.udp_port)
            .u16(self.size.0 as u16)
            .u16(self.size.1 as u16)
            .u16(self.fps as u16)
            .u32(self.kbps)
            .u8(self.hevc as u8)
            .u8(self.granted)
            .u32(self.display_id);
        write_displays(&mut w, &self.displays);
        // Trailers: older viewers stop reading before them.
        w.str8(&self.name).u8(self.os).u32(self.caps);
        if let Some(s) = self.stream {
            w.u32(s);
        }
        w.str8(&self.device_id);
        w.0
    }
}

/// A refused HelloAck: the status (1 wrong password, 2 version, 3 failed, 4 needs the system
/// service), then why in words (older viewers read only the status).
pub fn refusal(status: u8, why: &str) -> Vec<u8> {
    let mut b = vec![status];
    b.extend_from_slice(why.as_bytes());
    b
}

/// T_STREAM_TARGETS.
pub fn stream_targets(reason: u8, fps: u32, kbps: u32, revision: u32) -> Vec<u8> {
    let mut t = Writer::with_capacity(12);
    t.u8(STREAM_TARGETS_SCHEMA).u8(reason).u16(fps as u16).u32(kbps).u32(revision);
    t.0
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_round_trip_and_trailers() {
        let h = Hello {
            version: VERSION,
            req: (1920, 1080),
            fps: 60,
            kbps: 50_000,
            hevc: true,
            hevc_optional: false,
            flags: F_AUDIO | F_CLIPBOARD,
            display_id: 7,
            password: b"pw".to_vec(),
            viewport: Some((1280, 720)),
            screen: Some((2560, 1440, 200)),
            stream: None,
            second_screen: None,
        };
        assert_eq!(Hello::parse(&h.encode()), Ok(h.clone()));
        for (hevc, hevc_optional) in [(false, false), (true, true)] {
            let c = Hello { hevc, hevc_optional, ..h.clone() };
            assert_eq!(Hello::parse(&c.encode()), Ok(c));
        }
        // The stream trailer, with and without a screen.
        use uulan_core::regions::{CAP_444, CAP_DUAL_ATLAS, CAP_H264_TOO, CAP_REGIONS, CAP_TIERS};
        for screen in [None, Some((2560, 1440, 200))] {
            let s = Hello { screen, stream: Some(CAP_REGIONS | CAP_TIERS), ..h.clone() };
            assert_eq!(Hello::parse(&s.encode()), Ok(s.clone()));
            assert_eq!(s.grant_stream(CAP_HEVC_REGIONS | CAP_SMALL_PACKETS), CAP_REGIONS | CAP_TIERS);
            let dual = CAP_REGIONS | CAP_TIERS | CAP_DUAL_ATLAS;
            assert_eq!(Hello { stream: Some(dual), ..s.clone() }.grant_stream(CAP_HEVC_REGIONS), dual);
            assert_eq!(Hello { stream: Some(CAP_REGIONS | CAP_DUAL_ATLAS), ..s.clone() }.grant_stream(CAP_HEVC_REGIONS), CAP_REGIONS);
            assert_eq!(Hello { stream: Some(CAP_DUAL_ATLAS), ..s.clone() }.grant_stream(CAP_HEVC_REGIONS), 0);
            // Not from a host without it (for this codec), nor 4:4:4 without full chroma.
            assert_eq!(s.grant_stream(CAP_SMALL_PACKETS), 0);
            let h264 = Hello { hevc: false, ..s.clone() };
            assert_eq!(h264.grant_stream(CAP_HEVC_REGIONS), 0);
            // That H.264 does too is for the host to know, not granted.
            let either = Hello { stream: Some(CAP_REGIONS | CAP_TIERS | CAP_H264_TOO), ..s.clone() };
            assert_eq!((either.h264_regions(), s.h264_regions()), (true, false));
            assert_eq!(either.grant_stream(CAP_HEVC_REGIONS), CAP_REGIONS | CAP_TIERS);
            assert_eq!(h264.grant_stream(CAP_HEVC_REGIONS | CAP_REGIONS_ANY_CODEC), CAP_REGIONS | CAP_TIERS);
            let c = Hello { flags: F_CHROMA_444, ..s.clone() };
            assert_eq!(c.grant_stream(CAP_HEVC_REGIONS), 0);
            assert_eq!(Hello { stream: Some(CAP_REGIONS | CAP_444), ..c.clone() }.grant_stream(CAP_HEVC_REGIONS), 0);
            let full = Hello { stream: Some(dual | CAP_444), ..c.clone() };
            assert_eq!(full.grant_stream(CAP_HEVC_REGIONS), dual | CAP_444);
            assert_eq!(Hello { hevc: false, ..full.clone() }.grant_stream(CAP_REGIONS_ANY_CODEC), dual | CAP_444);
            assert_eq!(full.grant_stream(0), 0);
            assert_eq!(Hello { flags: 0, ..full }.grant_stream(CAP_HEVC_REGIONS), dual);
            let single = Hello { stream: Some(CAP_REGIONS | CAP_TIERS | CAP_444), ..c };
            assert_eq!(single.grant_stream(CAP_HEVC_REGIONS), CAP_REGIONS | CAP_TIERS | CAP_444);
            // Back for its privacy screen: nothing the answer grants.
            let back = Hello { stream: Some(dual | HELLO_RESUME_PRIVACY), ..h.clone() };
            assert!(back.resume_privacy() && !h.resume_privacy());
            assert_eq!(back.grant_stream(CAP_HEVC_REGIONS), dual);
        }
        assert_eq!(h.grant_stream(CAP_HEVC_REGIONS), 0);
        // A second screen, with the trailers before it or their places.
        let device = Some(ScreenDevice { name: "我的 iPad".into(), id: "ab12".into() });
        for (screen, stream) in [(None, 0), (Some((2360, 1640, 200)), CAP_REGIONS)] {
            let s = Hello { screen, stream: Some(stream), second_screen: device.clone(), ..h.clone() };
            assert_eq!(Hello::parse(&s.encode()), Ok(s));
        }
        let mut old = h.encode();
        old.truncate(old.len() - 10); // a viewer without trailers
        let p = Hello::parse(&old).unwrap();
        assert_eq!((p.viewport, p.screen), (None, None));
        let mut v = h.encode();
        v[0] = 9;
        assert_eq!(Hello::parse(&v), Err(HelloError::Version(9)));
        assert_eq!(Hello::parse(&h.encode()[..10]), Err(HelloError::Malformed));
    }

    #[test]
    fn grants() {
        let all = 0xFF;
        assert_eq!(grant(all, true), all & !F_CHROMA_444);
        assert_eq!(grant(all, false), F_CURSOR_IN_VIDEO | F_AUDIO | F_CLIPBOARD | F_TELEMETRY);
        assert_eq!(grant(F_FILE_CLIP | F_FILE_CLIP_BIDIR, true), 0);
    }
}
