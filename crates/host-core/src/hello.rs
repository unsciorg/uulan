//! The handshake, written once: the viewer's Hello, what the host grants, and the HelloAck.

use uulan_core::proto::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub version: u16,
    /// Requested stream size (0x0 = the display's own).
    pub req: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    pub flags: u8,
    pub display_id: u32,
    pub password: Vec<u8>,
    /// Trailer: the viewer window's video area (an in-place reconnect starts at that size).
    pub viewport: Option<(u32, u32)>,
    /// Trailer: the screen the viewer shows the session on (pixels, scale in percent).
    pub screen: Option<(u16, u16, u16)>,
    /// Trailer: stream extensions the viewer can take (`regions::CAP_REGIONS`, `CAP_TIERS`).
    /// The HelloAck then ends with the ones granted.
    pub stream: Option<u32>,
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
        Ok(Hello {
            version,
            req: (w as u32, h as u32),
            fps: fps as u32,
            kbps,
            hevc: codec == 1,
            flags,
            display_id,
            password,
            viewport,
            screen,
            stream,
        })
    }

    /// The stream extensions granted: region updates to an HEVC 4:2:0 viewer of a host that
    /// can send them (`caps`: the host's CAP_* bits).
    pub fn grant_stream(&self, caps: u32) -> u32 {
        use uulan_core::regions::{CAP_REGIONS, CAP_TIERS};
        let asked = self.stream.unwrap_or(0);
        if asked & CAP_REGIONS != 0 && self.hevc && self.flags & F_CHROMA_444 == 0 && caps & CAP_HEVC_REGIONS != 0 {
            asked & (CAP_REGIONS | CAP_TIERS)
        } else {
            0
        }
    }

    /// For tests and tools: the bytes a viewer sends.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(64);
        w.u16(self.version)
            .u16(self.req.0 as u16)
            .u16(self.req.1 as u16)
            .u16(self.fps as u16)
            .u32(self.kbps)
            .u8(self.hevc as u8)
            .u8(self.flags)
            .u32(self.display_id)
            .u16(self.password.len() as u16)
            .bytes(&self.password);
        let vp = self.viewport.unwrap_or((0, 0));
        w.u16(vp.0 as u16).u16(vp.1 as u16);
        if let Some((sw, sh, sc)) = self.screen {
            w.u16(sw).u16(sh).u16(sc);
        } else if self.stream.is_some() {
            w.u16(0).u16(0).u16(0);
        }
        if let Some(s) = self.stream {
            w.u32(s);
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
            flags: F_AUDIO | F_CLIPBOARD,
            display_id: 7,
            password: b"pw".to_vec(),
            viewport: Some((1280, 720)),
            screen: Some((2560, 1440, 200)),
            stream: None,
        };
        assert_eq!(Hello::parse(&h.encode()), Ok(h.clone()));
        // The stream trailer, with and without a screen.
        use uulan_core::regions::{CAP_REGIONS, CAP_TIERS};
        for screen in [None, Some((2560, 1440, 200))] {
            let s = Hello { screen, stream: Some(CAP_REGIONS | CAP_TIERS), ..h.clone() };
            assert_eq!(Hello::parse(&s.encode()), Ok(s.clone()));
            assert_eq!(s.grant_stream(CAP_HEVC_REGIONS | CAP_SMALL_PACKETS), CAP_REGIONS | CAP_TIERS);
            // Not from a host without it, not for H.264 or 4:4:4.
            assert_eq!(s.grant_stream(CAP_SMALL_PACKETS), 0);
            assert_eq!(Hello { hevc: false, ..s.clone() }.grant_stream(CAP_HEVC_REGIONS), 0);
            assert_eq!(Hello { flags: F_CHROMA_444, ..s.clone() }.grant_stream(CAP_HEVC_REGIONS), 0);
        }
        assert_eq!(h.grant_stream(CAP_HEVC_REGIONS), 0);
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
