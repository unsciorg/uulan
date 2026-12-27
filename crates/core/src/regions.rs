//! Region updates (局部更新, UHR2): the host sends only the parts of the screen that
//! changed, and the viewer keeps the whole picture (its canvas) and pastes them in.
//!
//! The host compares each capture with the one before (the original pixels, never the encoder's lossy
//! reference pictures) in 32 px blocks, then refines the changed ones to 8 or 16 px. Blocks that
//! moved (a scroll, a dragged window) are copied on the viewer's canvas (`moves`), also where the
//! system's dithering came out another way at the new place ([`analyze_near`]); the rest are
//! packed into an atlas picture of one of seven sizes, each with its own video stream (`copies`).
//! A caret or a few glyphs go uncompressed in the packet (LZ4, `Inline`); too many changes go as
//! a full-size picture of which only the changed blocks are pasted (`Masked`).
//!
//! The codec (H.264 or HEVC, the session's) is the encoders' and decoders' business: here a picture is
//! an Annex B access unit of some stream, one in and one out.
//!
//! 4:4:4 (`CAP_444`) is a matter of the two ends only: how the host puts pixels into a picture
//! ([`put`]), and how the viewer pastes them. Every picture in between is the NV12 one it is in 4:2:0,
//! from the same encoders to the same decoders, so routes, atlas sizes and rate control know nothing
//! of it. Such an atlas (or inline row) has one of two layouts (`Plan::packed_444`): full chroma
//! while there is room for it, twice as tall (the luma plane has Y in its upper half and Cr in its
//! lower, the chroma plane a byte of Cb per pixel), or plain 4:2:0. Whole pictures are 4:2:0. What went
//! without its full chroma is sent again with it like any other blurred block (the host's refinement).
//!
//! Every picture sent is BT.709 in studio range, of sRGB values. macOS captures 4:4:4 in BT.601 only:
//! [`put`] converts it on the way ([`BiPlanar::bt601`]).
//!
//! Wire format of a region packet (a video frame with `VIDEO_F_REGION`), little endian:
//! `"UHR2"`, base frame id u32, canvas w u16, h u16, moves u16, copies u16, route u8,
//! flags u8 (bit 0: the atlas picture is an IDR, bits 1-3: atlas tier 1..=7, bit 4: the atlas or
//! inline row is packed 4:4:4; the places in it are in its upper half), then
//! moves + copies × (src x u16, src y u16, dst x, y, w, h u16), then the payload: one access
//! unit (atlas, masked) or the LZ4 block (inline). The frame id is always base + 1.
//! UHR3 adds a second, smaller atlas to a single atomic update. After the flags: number of
//! copies from the first atlas (u16), second flags (u8), zero (u8), first AU length (u32).
//! All moves and both copy lists precede the two AUs. No additional frame id is consumed.
//! (UHR1, one atlas size and a 16 px grid, is the contributor's first version: still parsed.)
use crate::proto::{Reader, Writer};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Hello stream-capability bits (see `net::hello`): region updates, and in seven atlas sizes.
pub const CAP_REGIONS: u32 = 8;
pub const CAP_TIERS: u32 = 16;
/// Two independent atlas streams in a single frame. Requires both bits above.
pub const CAP_DUAL_ATLAS: u32 = 32;
/// A 4:4:4 canvas, and atlases with full chroma (`Plan::packed_444`). Requires the first two bits.
/// (Bits 6 to 8 were other layouts, never released.)
pub const CAP_444: u32 = 1 << 9;
/// In the Hello only, with HEVC chosen automatically: a host that can't send region updates of that
/// may send them in H.264 (an Intel Mac).
pub const CAP_H264_TOO: u32 = 1 << 10;
/// In the Hello only, and without the others too: the viewer shows the picture larger than it is
/// sent (a phone) and wants the pointer's shapes in full detail (`net::Event::CursorShape`).
pub const CAP_SHARP_POINTER: u32 = 1 << 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub fn valid(self, width: u16, height: u16) -> bool {
        self.w > 0 && self.h > 0 && self.x as u32 + self.w as u32 <= width as u32 && self.y as u32 + self.h as u32 <= height as u32
    }

    fn write(self, w: &mut Writer) {
        w.u16(self.x).u16(self.y).u16(self.w).u16(self.h);
    }

    fn read(r: &mut Reader<'_>) -> Option<Self> {
        Some(Self { x: r.u16()?, y: r.u16()?, w: r.u16()?, h: r.u16()? })
    }
}

/// `dst` on the canvas comes from (`src_x`, `src_y`): of the canvas before (a move) or of the
/// atlas picture (a copy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub src_x: u16,
    pub src_y: u16,
    pub dst: Rect,
}
const BLOCK: usize = 32;
// Stable wire IDs, smallest first. Every dimension is a multiple of 32.
// Never allocate from untrusted bitstream dimensions.
const TIERS: [(u16, u16); 7] = [
    (256, 192),
    (512, 384),
    (768, 512),
    (1024, 768),
    (1536, 1024),
    (2048, 1536),
    (2560, 2048),
];
const MAX_RUNS: usize = 8192;

/// The atlas sizes a `w`×`h` canvas is likely to need, smallest first: up to half its area (more
/// than that changed seldom goes as an atlas picture).
pub fn atlas_sizes(tiered: bool, w: u16, h: u16) -> Vec<(u16, u16)> {
    if !tiered {
        return vec![atlas_size(w, h)];
    }
    let area = |(w, h): (u16, u16)| w as u32 * h as u32;
    TIERS.into_iter().enumerate().filter(|&(i, s)| i == 0 || area(s) * 2 <= area((w, h))).map(|(_, s)| s).collect()
}

/// Legacy UHR1 atlas and both versions' inline row stride.
/// No upscaling for tiny streams. Very small canvases just use whole pictures.
pub fn atlas_size(w: u16, h: u16) -> (u16, u16) {
    let area = w as u32 * h as u32;
    match area {
        0..=1_048_576 => (320, 192),
        1_048_577..=2_304_000 => (512, 384),
        2_304_001..=4_608_000 => (768, 512),
        4_608_001..=9_216_000 => (1024, 768),
        _ => (1536, 1024),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Route {
    Full = 0,
    Still = 1,
    Moves = 2,
    Atlas = 3,
    Masked = 4,
    Inline = 5,
}

pub struct Plan {
    pub route: Route,
    /// None = UHR1. UHR2 uses zero for non-atlas packets, 1..=7 for atlases.
    pub tier: Option<u8>,
    pub moves: Vec<Move>,
    pub copies: Vec<Move>,
    /// Some of the moves are not exact ([`analyze_near`]).
    pub near: bool,
    /// The atlas picture (or inline row) has full chroma: see the module's docs.
    pub packed_444: bool,
}

impl Plan {
    fn plain(route: Route) -> Self {
        Self {
            route,
            tier: None,
            moves: vec![],
            copies: vec![],
            near: false,
            packed_444: false,
        }
    }

    /// A whole picture of a `w`×`h` canvas, as an update of all of it.
    pub fn all(w: u16, h: u16) -> Self {
        let dst = Rect { x: 0, y: 0, w, h };
        Self { tier: Some(0), copies: vec![Move { src_x: 0, src_y: 0, dst }], ..Self::plain(Route::Masked) }
    }

    /// The atlas picture's size.
    pub fn dimensions(&self, w: u16, h: u16) -> Option<(u16, u16)> {
        match self.tier {
            None => Some(atlas_size(w, h)),
            Some(0) => None,
            Some(n) => TIERS.get(n as usize - 1).copied(),
        }
    }

    fn flags(&self) -> u8 {
        self.tier.unwrap_or(0) << 1 | (self.packed_444 as u8) << 4
    }

    /// The packet's header. The encoder's side sets bit 0 of byte 17 for an IDR atlas picture
    /// and appends exactly one Annex B access unit. An atlas IDR doesn't reset the canvas.
    pub fn header(&self, base: u32, w: u16, h: u16) -> Vec<u8> {
        self.write_header(base, w, h, None)
    }

    /// Both copy lists share one move list and one base. Fill in IDR bits and AU size on completion.
    pub fn paired_header(&self, other: &Plan, base: u32, w: u16, h: u16) -> Vec<u8> {
        self.write_header(base, w, h, Some(other))
    }

    fn write_header(&self, base: u32, w: u16, h: u16, other: Option<&Plan>) -> Vec<u8> {
        let extra = other.map_or(&[][..], |p| p.copies.as_slice());
        let nc = self.copies.len() + extra.len();
        let mut out = Writer::with_capacity(26 + (self.moves.len() + nc) * 12);
        out.bytes(if other.is_some() {
            b"UHR3"
        } else if self.tier.is_some() {
            b"UHR2"
        } else {
            b"UHR1"
        })
        .u32(base)
        .u16(w)
        .u16(h)
        .u16(self.moves.len() as u16)
        .u16(nc as u16)
        .u8(self.route as u8)
        .u8(self.flags());
        if let Some(p) = other {
            out.u16(self.copies.len() as u16)
                .u8(p.flags())
                .u8(0)
                .u32(0);
        }
        for m in self.moves.iter().chain(&self.copies).chain(extra) {
            out.u16(m.src_x).u16(m.src_y);
            m.dst.write(&mut out);
        }
        out.0
    }
}

/// The part of a `size` picture the copies' places are in.
fn room((w, h): (u16, u16), packed_444: bool) -> (u16, u16) {
    (w, if packed_444 { h / 2 } else { h })
}

/// Each side of a paired update must start with an Annex B NAL: its header (two bytes in HEVC, one
/// in H.264) and something in it.
pub fn has_nal_header(au: &[u8]) -> bool {
    au.strip_prefix(&[0, 0, 0, 1])
        .or_else(|| au.strip_prefix(&[0, 0, 1]))
        .is_some_and(|nal| nal.len() >= 2)
}

/// `packet` carries a picture of the whole canvas' size: it takes as long to decode as a plain one.
pub fn masked(packet: &[u8]) -> bool {
    packet.get(16) == Some(&(Route::Masked as u8))
}

pub struct SecondAtlas<'a> {
    /// Boundary between the two lists in plan.copies.
    pub first_copies: usize,
    pub tier: u8,
    pub size: (u16, u16),
    pub intra: bool,
    pub data: &'a [u8],
}

pub struct Update<'a> {
    pub plan: Plan,
    pub base: u32,
    pub intra: bool,
    pub data: &'a [u8],
    pub second: Option<SecondAtlas<'a>>,
}

impl<'a> Update<'a> {
    pub fn decode(bytes: &'a [u8], size: (u32, u32), id: u32) -> Option<Self> {
        Self::parse(bytes, size, id, false)
    }

    /// Local planning/packing boundary. A wire packet must always use decode().
    pub fn atlas_header(bytes: &'a [u8], w: u16, h: u16, base: u32) -> Option<Plan> {
        Self::atlas_part(bytes, w, h, base, false)
    }

    pub fn atlas_part(bytes: &'a [u8], w: u16, h: u16, base: u32, second: bool) -> Option<Plan> {
        let mut update = Self::parse(bytes, (w as u32, h as u32), base.wrapping_add(1), true)?;
        if second {
            let extra = update.second?;
            update.plan.tier = Some(extra.tier);
            update.plan.copies.drain(..extra.first_copies);
            update.plan.moves.clear();
        } else if let Some(extra) = update.second {
            update.plan.copies.truncate(extra.first_copies);
        }
        Some(update.plan)
    }

    fn parse(bytes: &'a [u8], size: (u32, u32), id: u32, header_only: bool) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let (tiered, dual) = match r.bytes(4)? {
            b"UHR1" => (false, false),
            b"UHR2" => (true, false),
            b"UHR3" => (true, true),
            _ => return None,
        };
        let base = r.u32()?;
        let (w, h) = (r.u16()?, r.u16()?);
        if (w as u32, h as u32) != size || !valid_size(w, h) || base.wrapping_add(1) != id {
            return None;
        }
        let (nm, nc) = (r.u16()? as usize, r.u16()? as usize);
        if nm + nc == 0 || nm + nc > MAX_RUNS || 18 + (nm + nc) * 12 > bytes.len() {
            return None;
        }
        let route = match r.u8()? {
            2 if nc == 0 => Route::Moves,
            3 if nc != 0 => Route::Atlas,
            4 if nc != 0 => Route::Masked,
            5 if nc != 0 && bytes.len() <= 4096 => Route::Inline,
            _ => return None,
        };
        // IDR, tier, packed 4:4:4.
        let flags = |f: u8| (f < 32).then_some((f & 1 != 0, f >> 1 & 7, f & 16 != 0));
        let (intra, tier, packed_444) = flags(r.u8()?)?;
        if (intra && !matches!(route, Route::Atlas | Route::Masked))
            || ((tier != 0) != (tiered && route == Route::Atlas))
            || (packed_444 && !(tiered && matches!(route, Route::Atlas | Route::Inline)))
        {
            return None;
        }
        let mut plan = Plan::plain(route);
        plan.tier = tiered.then_some(tier);
        plan.packed_444 = packed_444;
        let (aw, ah) = if route == Route::Atlas {
            let dims = plan.dimensions(w, h)?;
            if tiered && dims.0 as u32 * dims.1 as u32 >= w as u32 * h as u32 {
                return None;
            }
            dims
        } else {
            atlas_size(w, h)
        };
        let mut first_len = 0;
        let mut second = if dual {
            let first_copies = r.u16()? as usize;
            let (intra, t, packed) = flags(r.u8()?)?;
            if route != Route::Atlas
                || first_copies == 0
                || first_copies >= nc
                || t == 0
                || t >= tier
                || packed != packed_444
                || r.u8()? != 0
            {
                return None;
            }
            let size = TIERS[t as usize - 1];
            if aw as u32 * ah as u32 + size.0 as u32 * size.1 as u32 >= w as u32 * h as u32 {
                return None;
            }
            first_len = r.u32()? as usize;
            Some(SecondAtlas {
                first_copies,
                tier: t,
                size,
                intra,
                data: &[],
            })
        } else {
            None
        };
        let grid = if tiered { 8 } else { 16 };
        let cols = w.div_ceil(grid) as usize;
        let mut used = vec![false; cols * h.div_ceil(grid) as usize];
        for i in 0..nm + nc {
            let (x, y) = (r.u16()?, r.u16()?);
            let dst = Rect::read(&mut r)?;
            let src = Rect { x, y, ..dst };
            let atlas = i >= nm && matches!(route, Route::Atlas | Route::Inline);
            let (sw, sh) = if let Some(extra) = second.as_ref().filter(|s| i >= nm + s.first_copies)
            {
                room(extra.size, packed_444)
            } else if atlas {
                if route == Route::Inline { (aw, 32) } else { room((aw, ah), packed_444) }
            } else {
                (w, h)
            };
            if !dst.valid(w, h)
                || !src.valid(sw, sh)
                || dst.x % grid != 0
                || dst.y % grid != 0
                || (dst.w % grid != 0 && dst.x + dst.w != w)
                || (dst.h % grid != 0 && dst.y + dst.h != h)
                || (atlas && (x % grid != 0 || y % grid != 0))
                || (i >= nm && route == Route::Masked && dst != src)
            {
                return None;
            }
            for row in dst.y / grid..(dst.y + dst.h).div_ceil(grid) {
                for col in dst.x / grid..(dst.x + dst.w).div_ceil(grid) {
                    if std::mem::replace(&mut used[row as usize * cols + col as usize], true) {
                        return None;
                    }
                }
            }
            let m = Move {
                src_x: x,
                src_y: y,
                dst,
            };
            if i < nm {
                plan.moves.push(m)
            } else {
                plan.copies.push(m)
            }
        }
        let mut data = r.rest();
        if header_only {
            if !data.is_empty()
                || route != Route::Atlas
                || intra
                || first_len != 0
                || second.as_ref().is_some_and(|s| s.intra)
            {
                return None;
            }
        } else if let Some(extra) = &mut second {
            (data, extra.data) = data.split_at_checked(first_len)?;
            if !has_nal_header(data) || !has_nal_header(extra.data) {
                return None;
            }
        } else if (nc == 0) != data.is_empty()
            || nc > 0
                && route != Route::Inline
                && !(data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]))
        {
            return None;
        }
        Some(Self {
            plan,
            base,
            intra,
            data,
            second,
        })
    }
}

fn valid_size(w: u16, h: u16) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && w % 2 == 0 && h % 2 == 0
}

/// Independent strides are common for IOSurfaces, even with equal visible dimensions.
/// How a block compares with the place it came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    Exact,
    /// But for dithering ([`Noise`]).
    Near,
}

/// How the samples of a block differ from those it came from: the sum of the differences without
/// their signs, and with them (of the even samples and of the odd ones: Cb and Cr).
///
/// macOS dithers what it puts together for the display, by the place on the screen: a window's
/// pixels come out another way wherever it is moved (about one in 15 by 1, few by 2 or 3), and
/// hardly a block would be found to have moved. Nobody sees that; but a fade adds up over
/// many moves, so each difference is small, not all of the block differs, and as much of it up as
/// down.
struct Noise {
    most: u8,
    sum: u32,
    signed: [i32; 2],
}

/// The most one sample differs by.
const NOISE_MOST: u8 = 3;
/// The chroma of a single pixel (4:2:0 has the mean of four): a strong colour's R, G or B is next to
/// nothing, where a step on the display is several in the picture.
const NOISE_MOST_444: u8 = 6;

impl Noise {
    fn new(most: u8) -> Self {
        Self { most, sum: 0, signed: [0; 2] }
    }

    /// A row's. False: more than dithering.
    #[inline(always)]
    fn add(&mut self, a: &[u8], b: &[u8]) -> bool {
        debug_assert!(a.len() <= BLOCK); // (For 16 bits.)
        let (mut most, mut sum, mut signed) = (0, 0u16, [0i16; 2]);
        for (a, b) in a.chunks_exact(2).zip(b.chunks_exact(2)) {
            for i in 0..2 {
                let d = a[i].abs_diff(b[i]);
                most = most.max(d);
                sum += d as u16;
                // (Wrong only for what `most` refuses.)
                signed[i] += a[i].wrapping_sub(b[i]) as i8 as i16;
            }
        }
        self.sum += sum as u32;
        self.signed[0] += signed[0] as i32;
        self.signed[1] += signed[1] as i32;
        most <= self.most
    }

    /// Whether that of `n` samples is dithering.
    fn dithering(&self, n: usize) -> bool {
        let n = n as u32;
        self.sum * 8 <= n * 5 && self.signed.iter().all(|d| d.unsigned_abs() <= n / 32 + 8)
    }
}

/// A captured picture: 8-bit luma, and interleaved CbCr for every 2×2 pixels (NV12) or every one (444v).
#[derive(Clone, Copy)]
pub struct BiPlanar<'a> {
    chroma_444: bool,
    bt601: bool,
    y: &'a [u8],
    uv: &'a [u8],
    ys: usize,
    uvs: usize,
    width: usize,
    height: usize,
}

pub fn span(w: usize, rows: usize, stride: usize) -> Option<usize> {
    if stride < w || w == 0 {
        return None;
    }
    let size = stride.checked_mul(rows.checked_sub(1)?)?.checked_add(w)?;
    (size <= isize::MAX as usize).then_some(size)
}

impl<'a> BiPlanar<'a> {
    pub fn new(y: &'a [u8], ys: usize, uv: &'a [u8], uvs: usize, w: u16, h: u16, chroma_444: bool) -> Option<Self> {
        let (width, height) = (w as usize, h as usize);
        let (bytes, rows) = Self::chroma_size(width, height, chroma_444);
        if !valid_size(w, h)
            || y.len() < span(width, height, ys)?
            || uv.len() < span(bytes, rows, uvs)?
        {
            return None;
        }
        Some(Self {
            chroma_444,
            bt601: false,
            y,
            uv,
            ys,
            uvs,
            width,
            height,
        })
    }

    /// Whether this 4:4:4 picture was made with BT.601's matrix, not BT.709's as every picture sent
    /// (and any other captured) is. Pictures are compared as they are, and converted when packed.
    pub fn bt601(self, yes: bool) -> Self {
        Self { bt601: yes && self.chroma_444, ..self }
    }

    /// The bytes of a row of the chroma plane, and its rows.
    pub fn chroma_size(width: usize, height: usize, chroma_444: bool) -> (usize, usize) {
        if chroma_444 { (2 * width, height) } else { (width, height / 2) }
    }

    /// Whether `dst` came from (`sx`, `sy`) of `prev`: exactly, or (`near`) but for dithering.
    #[inline]
    fn matches(self, prev: Self, dst: Rect, sx: usize, sy: usize, near: bool) -> Option<Match> {
        let (x, y, w, h) = (
            dst.x as usize,
            dst.y as usize,
            dst.w as usize,
            dst.h as usize,
        );
        // For odd displacements only reuse pixels with invariant chroma across
        // the shifted sample boundary. Otherwise send new chroma in the atlas.
        let shared = !self.chroma_444 as usize;
        if sx + w + (sx & shared) > self.width || sy + h + (sy & shared) > self.height {
            return None;
        }
        let most = if self.chroma_444 { NOISE_MOST_444 } else { NOISE_MOST };
        let (mut luma, mut chroma) = (Noise::new(NOISE_MOST), Noise::new(most));
        let equal = |a: &[u8], b: &[u8], noise: &mut Noise| {
            // (What was dithered hardly has two equal rows.)
            match (a.first_chunk::<BLOCK>(), b.first_chunk::<BLOCK>()) {
                (Some(a), Some(b)) if w == BLOCK => if near { noise.add(a, b) } else { a == b },
                _ => if near { noise.add(&a[..w], &b[..w]) } else { a[..w] == b[..w] },
            }
        };
        for row in 0..h {
            if !equal(
                &self.y[(y + row) * self.ys + x..],
                &prev.y[(sy + row) * prev.ys + sx..],
                &mut luma,
            ) {
                return None;
            }
        }
        if !luma.dithering(w * h) {
            return None;
        }
        let (bytes, rows) = Self::chroma_size(w, h, self.chroma_444);
        for row in 0..rows {
            if self.chroma_444 {
                // As wide as two rows of luma.
                let cur = &self.uv[(y + row) * self.uvs + 2 * x..];
                let from = &prev.uv[(sy + row) * prev.uvs + 2 * sx..];
                if !equal(cur, from, &mut chroma) || !equal(&cur[w..], &from[w..], &mut chroma) {
                    return None;
                }
                continue;
            }
            let cur = &self.uv[(y / 2 + row) * self.uvs + x..];
            let start = (sy / 2 + row) * prev.uvs + (sx & !1);
            // (The sample next to the one taken counts for the limit on each pixel only.)
            let mut other = Noise::new(NOISE_MOST);
            if !equal(cur, &prev.uv[start..], &mut chroma) {
                return None;
            }
            if sx & 1 != 0 && !equal(cur, &prev.uv[start + 2..], &mut other) {
                return None;
            }
            if sy & 1 != 0 {
                let next = &prev.uv[start + prev.uvs..];
                if !equal(cur, next, &mut other) || (sx & 1 != 0 && !equal(cur, &next[2..], &mut other)) {
                    return None;
                }
            }
        }
        chroma.dithering(bytes * rows).then_some(match luma.sum + chroma.sum {
            0 => Match::Exact,
            _ => Match::Near,
        })
    }
}

/// Parts [`split`] makes: more take longer to start than they save (the pictures are read from
/// memory at its speed, and the encoder right after wants the cores too).
const PARTS: usize = 6;

/// `f` for the ranges `0..n` splits into, the results in order. On a Mac (the only host that
/// analyzes pictures) on the threads of the burst it is part of ([`crate::work`]), or else the
/// system's thread pool: a capture waits for this before it is encoded.
fn split<T: Send>(n: usize, f: impl Fn(Range<usize>) -> T + Sync) -> Vec<T> {
    let parts = PARTS.min(n).max(1);
    let part = |i: usize| f(i * n / parts..(i + 1) * n / parts);
    #[cfg(target_vendor = "apple")]
    if parts > 1 {
        let out: Vec<Mutex<Option<T>>> = (0..parts).map(|_| Mutex::new(None)).collect();
        let one = |i: usize| *out[i].lock().unwrap() = Some(part(i));
        if !crate::work::share(parts, &one) {
            apply(parts, &one);
        }
        return out
            .into_iter()
            .map(|v| v.into_inner().unwrap().unwrap())
            .collect();
    }
    (0..parts).map(part).collect()
}

/// libdispatch's parallel loop: `f(0)` to `f(n - 1)`, here and on the pool's threads.
#[cfg(target_vendor = "apple")]
fn apply<F: Fn(usize) + Sync>(n: usize, f: &F) {
    use std::ffi::c_void;
    extern "C" {
        fn dispatch_apply_f(
            n: usize,
            queue: *const c_void,
            context: *const c_void,
            work: extern "C" fn(*const c_void, usize),
        );
    }
    extern "C" fn one<F: Fn(usize) + Sync>(f: *const c_void, i: usize) {
        // SAFETY: the `f` below, which outlives the loop.
        unsafe { (*(f as *const F))(i) }
    }
    // SAFETY: no queue is DISPATCH_APPLY_AUTO; it returns once every call has.
    unsafe {
        dispatch_apply_f(
            n,
            std::ptr::null(),
            f as *const F as *const c_void,
            one::<F>,
        )
    }
}

/// Where 8 pixels get lighter (1) or darker (2) to the right by more than dithering does: a byte each.
#[inline(always)]
fn edges(p: &[u8; 9]) -> u64 {
    const LOW: u64 = 0x7f7f7f7f7f7f7f7f;
    // Half the values, so that each byte has room for a borrow.
    let a = u64::from_le_bytes(p[..8].try_into().unwrap()) >> 1 & LOW;
    let b = u64::from_le_bytes(p[1..].try_into().unwrap()) >> 1 & LOW;
    // The high bit of a byte: larger by 2 or more.
    let larger = |a: u64, b: u64| {
        let d = (a | !LOW) - b;
        d & ((d & LOW) + 0x7e7e7e7e7e7e7e7e) & !LOW
    };
    larger(b, a) >> 7 | larger(a, b) >> 6
}

/// The 32 px blocks that changed, in raster order. Compared a row of the picture at a time, as it
/// lies in memory, without the blocks already known to differ: most of the time is reading the
/// pictures.
fn changed(prev: BiPlanar, cur: BiPlanar) -> Vec<Rect> {
    let (w, h) = (cur.width, cur.height);
    // `block` bytes of a row are a block's.
    let mark = |a: &[u8], b: &[u8], block: usize, differ: &mut [bool]| {
        let mut i = 0;
        while i < differ.len() {
            if differ[i] {
                i += 1;
                continue;
            }
            let end = differ[i..].iter().position(|&d| d).map_or(differ.len(), |n| i + n);
            let bytes = i * block..(end * block).min(a.len());
            let (a, b) = (&a[bytes.clone()], &b[bytes]);
            if a != b {
                for ((a, b), d) in a.chunks(block).zip(b.chunks(block)).zip(&mut differ[i..end]) {
                    *d = a != b;
                }
            }
            i = end;
        }
    };
    split(h.div_ceil(BLOCK), |bands| {
        let mut out = Vec::new();
        let mut differ = vec![false; w.div_ceil(BLOCK)];
        for y in bands.map(|band| band * BLOCK) {
            let end = (y + BLOCK).min(h);
            differ.fill(false);
            for row in y..end {
                mark(
                    &cur.y[row * cur.ys..][..w],
                    &prev.y[row * prev.ys..][..w],
                    BLOCK,
                    &mut differ,
                );
            }
            let chroma = |rows| BiPlanar::chroma_size(w, rows, cur.chroma_444);
            let (bytes, below) = chroma(end);
            for row in chroma(y).1..below {
                mark(
                    &cur.uv[row * cur.uvs..][..bytes],
                    &prev.uv[row * prev.uvs..][..bytes],
                    bytes / w * BLOCK,
                    &mut differ,
                );
            }
            for x in differ
                .iter()
                .enumerate()
                .filter(|(_, &d)| d)
                .map(|(i, _)| i * BLOCK)
            {
                out.push(Rect {
                    x: x as u16,
                    y: y as u16,
                    w: (w - x).min(BLOCK) as u16,
                    h: (end - y) as u16,
                });
            }
        }
        out
    })
    .concat()
}

/// More changed blocks than this (and not found moved) are sent whole if a [`WHOLE_SHARE`]th of them
/// is new and that makes half as many pieces: cut down to the 8 px that are new, what a dragged
/// window uncovers is hundreds of strips, each encoded next to others it has nothing to do with.
/// They cost more than the pixels they save, and where they meet on the screen shows as a grid.
const WHOLE_MIN: usize = 64;
const WHOLE_SHARE: usize = 4;

/// The most move vectors tried per picture (the one moving the most blocks first).
const VECTORS: usize = 3;
/// Samples that look for the nearest place with their content, per picture.
const NEAR_SAMPLES: usize = 1024;

// Coprime sampling steps cover all dx/dy phases in a 143x143 textured region.
// Collisions can only cost compression. Every proposed copy is checked byte for byte.
//
// Each sample of `cur` votes for the last place in `prev` with the same content. Repeated content
// (text, code, tables, patterns) has it in many places, the last rarely the one it came from, and
// the votes scatter: then some samples (at most NEAR_SAMPLES, spread over the changes) also vote
// for the nearest place with it, a few sample rows around. For the samples whose source was
// sampled (one in 169, the steps being 11 and 13) that is the true vector, nearer than any
// repetition. The vectors voted most are ranked by how many of (a sample of) the changed blocks
// they move.
//
// `near`: a sample's content is where it gets lighter or darker, which dithering leaves alone.
fn motion(prev: BiPlanar, cur: BiPlanar, dirty: &[Rect], near: bool) -> Vec<(i32, i32)> {
    if dirty.len() < 48 {
        return Vec::new();
    }
    let hash = |image: BiPlanar, x: usize, y: usize| {
        if near {
            let at = |dy: usize, dx: usize| {
                let start = (y + dy) * image.ys + x + dx;
                edges(image.y[start..start + 9].try_into().unwrap())
            };
            // 2 bits of each byte, side by side.
            let s = at(0, 0) | at(3, 8) << 2 | at(7, 0) << 4 | at(11, 8) << 6;
            return (s != 0).then(|| ((s ^ s >> 29).wrapping_mul(0x9e3779b97f4a7c15) >> 48) as usize);
        }
        // One short horizontal run is highly ambiguous on text and can land
        // entirely in line spacing. Mix four rows spanning adjacent glyphs.
        let at = |dy: usize, dx: usize| {
            let start = (y + dy) * image.ys + x + dx;
            u64::from_le_bytes(image.y[start..start + 8].try_into().unwrap())
        };
        let a = at(0, 0);
        let b = at(3, 8);
        let c = at(7, 0);
        let d = at(11, 8);
        if a == b && a == c && a == d && a == a.rotate_left(8) {
            return None;
        }
        let s = a.rotate_left(7) ^ b.rotate_left(23) ^ c.rotate_left(37) ^ d.rotate_left(53);
        Some((s.wrapping_mul(0x9e3779b97f4a7c15) >> 48) as usize)
    };
    // A sample's content at `p` in `prev`: its vector, if it really is (16 pixels of three rows).
    let vector = |x: usize, y: usize, p: u32| {
        let (px, py) = ((p & 65535) as usize, (p >> 16) as usize);
        let d = (px as i32 - x as i32, py as i32 - y as i32);
        if d == (0, 0) || d.0.abs() > 768 || d.1.abs() > 768 {
            return None;
        }
        let a = y * cur.ys + x;
        let b = py * prev.ys + px;
        let same = |row: usize| {
            let (a, b) = (&cur.y[a + row * cur.ys..][..16], &prev.y[b + row * prev.ys..][..16]);
            a == b || near && Noise::new(NOISE_MOST).add(a, b)
        };
        (same(0) && same(1) && same(7)).then_some(d)
    };
    let norm = |(dx, dy): (i32, i32)| (dx.unsigned_abs() + dy.unsigned_abs()) as usize;
    // Every sample of `cur` in the changes `dirty`, in order.
    let each = |dirty: &[Rect], f: &mut dyn FnMut(usize, usize)| {
        for r in dirty {
            let (x0, y0) = (r.x as usize, r.y as usize);
            for y in ((y0.div_ceil(11) * 11)..(y0 + r.h as usize).min(cur.height.saturating_sub(11))).step_by(11) {
                for x in ((x0.div_ceil(11) * 11)..(x0 + r.w as usize).min(cur.width.saturating_sub(16))).step_by(11) {
                    f(x, y);
                }
            }
        }
    };
    // The buffers stay with the thread (an encoder's): fresh ones each picture fault pages in.
    thread_local! {
        static BUFFERS: std::cell::RefCell<(Vec<u32>, Vec<u32>)> = Default::default();
    }
    let (mut table, mut index) = BUFFERS.take();
    // The samples of `prev` in raster order: content, place (y << 16 | x).
    let known: Vec<Vec<(usize, u32)>> =
        split(prev.height.saturating_sub(11).div_ceil(13), |rows| {
            let mut out = Vec::with_capacity(rows.len() * prev.width.div_ceil(13));
            for y in rows.map(|row| row * 13) {
                for x in (0..prev.width.saturating_sub(16)).step_by(13) {
                    if let Some(k) = hash(prev, x, y) {
                        out.push((k, ((y as u32) << 16) | x as u32));
                    }
                }
            }
            out
        });
    // The last one with each content.
    table.clear();
    table.resize(65536, u32::MAX);
    for &(k, p) in known.iter().flatten() {
        table[k] = p;
    }
    let mut far = HashMap::<(i32, i32), usize>::new();
    let mut samples = 0;
    for (votes, n) in split(dirty.len(), |part| {
        let mut votes = HashMap::<(i32, i32), usize>::new();
        let mut n = 0;
        each(&dirty[part], &mut |x, y| {
            n += 1;
            let Some(k) = hash(cur, x, y) else { return };
            if let Some(d) = (table[k] != u32::MAX)
                .then(|| vector(x, y, table[k]))
                .flatten()
            {
                *votes.entry(d).or_default() += 1;
            }
        });
        (votes, n)
    }) {
        samples += n;
        for (d, n) in votes {
            *far.entry(d).or_default() += n;
        }
    }
    let found: usize = far.values().sum();
    let scattered = found >= 32 && far.values().max().is_some_and(|&n| n * 2 < found);
    let mut nearby = HashMap::<(i32, i32), usize>::new();
    if scattered {
        // The samples to look for, and the places with the content of any of them, by content (in
        // the order first looked for), each content's in raster order: the i-th's are
        // places[start[i]..start[i + 1]].
        let every = (samples / NEAR_SAMPLES).max(1);
        let mut n = 0;
        let mut some = Vec::new();
        index.clear();
        index.resize(65536, u32::MAX);
        let mut contents = 0;
        each(dirty, &mut |x, y| {
            n += 1;
            if n % every != 0 {
                return;
            }
            let Some(k) = hash(cur, x, y) else { return };
            if index[k] == u32::MAX {
                index[k] = contents;
                contents += 1;
            }
            some.push((x, y, index[k] as usize));
        });
        let hits = split(known.len(), |part| {
            let known = known[part].iter().flatten();
            known
                .filter_map(|&(k, p)| (index[k] != u32::MAX).then_some((index[k] as usize, p)))
                .collect::<Vec<_>>()
        })
        .concat();
        let mut start = vec![0; contents as usize + 2];
        for &(i, _) in &hits {
            start[i + 2] += 1;
        }
        for i in 2..start.len() {
            start[i] += start[i - 1];
        }
        let mut places = vec![0; hits.len()];
        for (i, p) in hits {
            places[start[i + 1]] = p;
            start[i + 1] += 1;
        }
        // The nearest place in `list` with the content at (x, y): sample rows nearest first, in
        // each the places nearest first, at most 6 rows up and down and 8 places compared.
        let nearest = |x: usize, y: usize, list: &[u32]| {
            let mut best: Option<(i32, i32)> = None;
            let mut tried = 0;
            let row = |r: usize| {
                let y0 = ((r * 13) as u32) << 16;
                let lo = list.partition_point(|&p| p < y0);
                &list[lo..lo + list[lo..].partition_point(|&p| p < y0 + (1 << 16))]
            };
            let first = y / 13;
            for o in 0..6 {
                for r in [first.checked_sub(o), Some(first + o + 1)].into_iter().flatten() {
                    let dy = (r * 13).abs_diff(y);
                    if best.is_some_and(|b| dy >= norm(b)) {
                        continue;
                    }
                    let places = row(r);
                    let i = places.partition_point(|&p| ((p & 65535) as usize) < x);
                    let (mut left, mut right) = (i, i);
                    while tried < 8 {
                        let l = left.checked_sub(1).map(|j| (places[j], x - (places[j] & 65535) as usize));
                        let r = places.get(right).map(|&p| (p, (p & 65535) as usize - x));
                        let (p, dx) = match (l, r) {
                            (Some(l), Some(r)) if l.1 <= r.1 => {
                                left -= 1;
                                l
                            }
                            (_, Some(r)) => {
                                right += 1;
                                r
                            }
                            (Some(l), None) => {
                                left -= 1;
                                l
                            }
                            (None, None) => break,
                        };
                        if best.is_some_and(|b| dx + dy >= norm(b)) {
                            break;
                        }
                        tried += 1;
                        if let Some(d) = vector(x, y, p) {
                            best = Some(d);
                        }
                    }
                }
            }
            best
        };
        for d in split(some.len(), |part| {
            let find =
                |&(x, y, i): &(usize, usize, usize)| nearest(x, y, &places[start[i]..start[i + 1]]);
            some[part].iter().filter_map(find).collect::<Vec<_>>()
        })
        .concat()
        {
            *nearby.entry(d).or_default() += 1;
        }
    }
    BUFFERS.set((table, index));
    let top = |votes: HashMap<(i32, i32), usize>| {
        let mut v: Vec<_> = votes.into_iter().filter(|&(_, n)| n >= 2).collect();
        v.sort_unstable_by_key(|&(d, n)| (std::cmp::Reverse(n), norm(d), d));
        v.into_iter().take(4).map(|(d, _)| d)
    };
    let mut candidates: Vec<(i32, i32)> = top(far).collect();
    for d in top(nearby) {
        if !candidates.contains(&d) {
            candidates.push(d);
        }
    }
    if candidates.len() <= 1 {
        return candidates;
    }
    // Ranked by the blocks they move, of up to 256 changed ones.
    let step = (dirty.len() / 256).max(1);
    let mut ranked = split(candidates.len(), |part| {
        let moved = |&d: &(i32, i32)| {
            let moved = dirty
                .iter()
                .step_by(step)
                .filter(|r| {
                    let (x, y) = (r.x as i32 + d.0, r.y as i32 + d.1);
                    x >= 0 && y >= 0 && cur.matches(prev, **r, x as usize, y as usize, near).is_some()
                })
                .count();
            (d, moved)
        };
        candidates[part].iter().map(moved).collect::<Vec<_>>()
    })
    .concat();
    ranked.retain(|&(_, moved)| moved > 0);
    ranked.sort_unstable_by_key(|&(d, moved)| (std::cmp::Reverse(moved), norm(d), d));
    let most = ranked.first().map_or(0, |&(_, m)| m);
    ranked.into_iter().take(VECTORS).filter(|&(_, m)| m * 8 >= most).map(|(d, _)| d).collect()
}

// Build horizontal runs, then fuse vertically adjacent runs where source pitch agrees.
fn merge(list: &mut Vec<Move>, m: Move) {
    if let Some(last) = list.last_mut() {
        if last.dst.y == m.dst.y
            && last.dst.h == m.dst.h
            && last.src_y == m.src_y
            && last.dst.x + last.dst.w == m.dst.x
            && last.src_x + last.dst.w == m.src_x
        {
            last.dst.w += m.dst.w;
            return;
        }
    }
    list.push(m);
}

fn vertical(list: &mut Vec<Move>) {
    let mut row = [usize::MAX; 1024];
    let mut n = 0;
    for i in 0..list.len() {
        let m = list[i];
        let index = &mut row[m.dst.x as usize / 8];
        if *index != usize::MAX {
            let last = &mut list[*index];
            if last.dst.w == m.dst.w
                && last.src_x == m.src_x
                && last.dst.y + last.dst.h == m.dst.y
                && last.src_y + last.dst.h == m.src_y
            {
                last.dst.h += m.dst.h;
                continue;
            }
        }
        list[n] = m;
        *index = n;
        n += 1;
    }
    list.truncate(n);
}

// Keep vertical strips spatially contiguous in the encoder's input. A raster list of
// single blocks would interleave unrelated left and right edges on every row.
fn rectangles(dirty: &[Rect], aw: u16, ah: u16, grid: u16) -> Option<Vec<Move>> {
    let mut runs = Vec::new();
    for &dst in dirty {
        merge(
            &mut runs,
            Move {
                src_x: dst.x,
                src_y: dst.y,
                dst,
            },
        );
    }
    vertical(&mut runs);
    let mut pieces = Vec::new();
    let tw = aw / 2;
    let th = ah / 2;
    for m in runs {
        let r = m.dst;
        for y in (r.y..r.y + r.h).step_by(th as usize) {
            for x in (r.x..r.x + r.w).step_by(tw as usize) {
                pieces.push(Rect {
                    x,
                    y,
                    w: (r.x + r.w - x).min(tw),
                    h: (r.y + r.h - y).min(th),
                });
            }
        }
    }
    if pieces.len() > 256 {
        return None;
    }
    pieces.sort_unstable_by_key(|r| (std::cmp::Reverse(r.h), std::cmp::Reverse(r.w), r.x, r.y));
    let mut top = vec![0u16; (aw / grid) as usize];
    let mut output = Vec::with_capacity(pieces.len());
    for dst in pieces {
        let n = dst.w.div_ceil(grid) as usize;
        let mut best = (ah, 0);
        for (x, strip) in top.windows(n).enumerate() {
            let y = *strip.iter().max()?;
            if y < best.0 {
                best = (y, x);
            }
            if y == 0 {
                break;
            }
        }
        let (y, x) = best;
        if y + dst.h > ah {
            return None;
        }
        top[x..x + n].fill((y + dst.h).next_multiple_of(grid));
        output.push(Move {
            src_x: x as u16 * grid,
            src_y: y,
            dst,
        });
    }
    Some(output)
}

/// The most pieces [`place`] makes of the rectangles of one picture.
const MAX_PIECES: usize = 768;

/// `blocks`, in raster order, as the rectangles they make up.
fn joined(blocks: impl Iterator<Item = Rect>) -> Vec<Rect> {
    let mut runs = Vec::new();
    for dst in blocks {
        merge(&mut runs, Move { src_x: dst.x, src_y: dst.y, dst });
    }
    vertical(&mut runs);
    runs.into_iter().map(|m| m.dst).collect()
}

/// A place in the atlases of the sizes `slots` for every rectangle, largest first, cut only where it
/// fits none whole: neighbours on the screen stay neighbours for the encoder, which predicts them
/// from each other and smooths over where they meet. The atlas (by index) and the copy from it.
fn place(pending: Vec<Rect>, slots: &[(u16, u16)]) -> Option<Vec<(usize, Move)>> {
    place_in(pending, slots.iter().enumerate().map(|(i, &(w, h))| (i, Rect { x: 0, y: 0, w, h })).collect())
}

/// [`place`] in the `free` places of the atlases (by index): disjoint, each in one atlas.
fn place_in(mut pending: Vec<Rect>, mut free: Vec<(usize, Rect)>) -> Option<Vec<(usize, Move)>> {
    // Take a top-left rectangle out of a source or a free slot. Keep the full width below it.
    // Only canvas right/bottom edges may have a partial 8 px block.
    fn remainder(r: Rect, cut: Rect, mut push: impl FnMut(Rect)) {
        if r.w > cut.w {
            push(Rect { x: r.x + cut.w, w: r.w - cut.w, h: cut.h.min(r.h), ..r });
        }
        if r.h > cut.h {
            push(Rect { y: r.y + cut.h, h: r.h - cut.h, ..r });
        }
    }
    if pending.len() > MAX_PIECES {
        return None;
    }
    let area = |r: &Rect| r.w as u32 * r.h as u32;
    pending.sort_by_key(area);
    let mut out = Vec::with_capacity(pending.len());
    while let Some(r) = pending.pop() {
        // The smallest free place it fits whole, or the one that takes the most of it.
        let covers = |s: &Rect| s.w.min(r.w) as u32 * s.h.min(r.h) as u32;
        let best = free.iter().enumerate().min_by_key(|(_, (_, s))| match covers(s) {
            all if all == area(&r) => (0, area(s)),
            part => (1, u32::MAX - part),
        });
        let (part, space) = free.swap_remove(best?.0);
        let dst = Rect { w: r.w.min(space.w), h: r.h.min(space.h), ..r };
        out.push((part, Move { src_x: space.x, src_y: space.y, dst }));
        if out.len() + pending.len() > MAX_PIECES {
            return None;
        }
        remainder(r, dst, |rest| {
            let at = pending.partition_point(|p| area(p) <= area(&rest));
            pending.insert(at, rest);
        });
        let used = Rect { w: dst.w.next_multiple_of(8), h: dst.h.next_multiple_of(8), ..dst };
        remainder(space, used, |rest| free.push((part, rest)));
    }
    Some(out)
}

pub fn analyze(prev: BiPlanar, cur: BiPlanar) -> Option<Plan> {
    plan_regions(prev, cur, false, false)
}

pub fn analyze_tiered(prev: BiPlanar, cur: BiPlanar) -> Option<Plan> {
    plan_regions(prev, cur, true, false)
}

/// [`analyze_tiered`], but what moved may differ by the system's dithering (`Plan::near`): the
/// viewer gets the pixels as they were, for the caller to send again some time.
pub fn analyze_near(prev: BiPlanar, cur: BiPlanar) -> Option<Plan> {
    plan_regions(prev, cur, true, true)
}

fn plan_regions(prev: BiPlanar, cur: BiPlanar, tiered: bool, near: bool) -> Option<Plan> {
    if (prev.width, prev.height, prev.chroma_444) != (cur.width, cur.height, cur.chroma_444) {
        return None;
    }
    let (w, h) = (cur.width, cur.height);
    let mut dirty = changed(prev, cur);
    if dirty.is_empty() {
        return Some(Plan::plain(Route::Still));
    }
    let mut plan = Plan::plain(Route::Moves);
    plan.tier = tiered.then_some(0);
    let legacy = atlas_size(w as u16, h as u16);
    let vectors = motion(prev, cur, &dirty, near);
    let inexact = AtomicBool::new(false);
    let shifted = |dst: Rect| {
        vectors.iter().find_map(|&(dx, dy)| {
            let (x, y) = (dst.x as i32 + dx, dst.y as i32 + dy);
            if x < 0 || y < 0 {
                return None;
            }
            if cur.matches(prev, dst, x as usize, y as usize, near)? == Match::Near {
                inexact.store(true, Ordering::Relaxed);
            }
            Some(Move { src_x: x as u16, src_y: y as u16, dst })
        })
    };
    if !vectors.is_empty() {
        let found = split(dirty.len(), |part| {
            dirty[part]
                .iter()
                .map(|&dst| shifted(dst))
                .collect::<Vec<_>>()
        })
        .concat();
        let mut found = found.into_iter();
        dirty.retain(|_| match found.next().flatten() {
            Some(m) => {
                merge(&mut plan.moves, m);
                false
            }
            None => true,
        });
        vertical(&mut plan.moves);
    }
    plan.near = inexact.load(Ordering::Relaxed);
    if dirty.is_empty() {
        return Some(bounded(plan));
    }

    // Full chroma takes twice the pixels: while that is a small part of what a whole picture would
    // take the encoder.
    let full_chroma = if cur.chroma_444 && tiered { w * h / FULL_CHROMA_SHARE } else { 0 };

    // Scan the screen once at 32px. Refine only the unaccounted fringe,
    // including stationary edits. Keep a coarse plan if fine-grained masks
    // fragment into thousands of GPU copy commands.
    let fine = if tiered {
        match dirty.len() {
            0..=1024 => 8,
            1025..=4096 => 16,
            _ => BLOCK,
        }
    } else if !plan.moves.is_empty()
        && dirty.len() <= 2 * legacy.0 as usize * legacy.1 as usize / (BLOCK * BLOCK)
    {
        16
    } else {
        BLOCK
    };
    if fine < BLOCK {
        let mut fringe = Vec::new();
        let mut moved = Vec::new();
        // Visit in raster order so both lists can be merged without sorting.
        let bands: Vec<&[Rect]> = dirty.chunk_by(|a, b| a.y == b.y).collect();
        for (some, left) in split(bands.len(), |part| {
            let (mut some, mut left) = (Vec::new(), Vec::new());
            for band in &bands[part] {
                for y in (band[0].y..band[0].y + band[0].h).step_by(fine) {
                    for r in *band {
                        for x in (r.x..r.x + r.w).step_by(fine) {
                            let dst = Rect {
                                x,
                                y,
                                w: (r.x + r.w - x).min(fine as u16),
                                h: (r.y + r.h - y).min(fine as u16),
                            };
                            if cur.matches(prev, dst, x as usize, y as usize, false).is_some() {
                                continue;
                            }
                            match shifted(dst) {
                                Some(m) => some.push(m),
                                None => left.push(dst),
                            }
                        }
                    }
                }
            }
            (some, left)
        }) {
            moved.extend(some);
            fringe.extend(left);
        }
        let area = |list: &[Rect]| list.iter().map(|r| r.w as usize * r.h as usize).sum::<usize>();
        let pieces = |list: &[Rect]| joined(list.iter().copied()).len();
        let mut grid = fine;
        if tiered && dirty.len() > WHOLE_MIN && area(&fringe) * WHOLE_SHARE >= area(&dirty) {
            // Whole blocks, but for those all moved or unchanged.
            let cols = w.div_ceil(BLOCK);
            let block = |r: &Rect| r.y as usize / BLOCK * cols + r.x as usize / BLOCK;
            let mut new = vec![false; cols * h.div_ceil(BLOCK)];
            for r in &fringe {
                new[block(r)] = true;
            }
            let whole: Vec<Rect> = dirty.iter().copied().filter(|r| new[block(r)]).collect();
            if pieces(&whole) * 2 <= pieces(&fringe) {
                moved.retain(|m| !new[block(&m.dst)]);
                fringe = whole;
                grid = BLOCK;
            }
        }
        let mut extra = Vec::new();
        for m in moved {
            merge(&mut extra, m);
        }
        vertical(&mut extra);
        let original = plan.moves.len();
        plan.moves.extend(extra);
        plan.near = inexact.load(Ordering::Relaxed);
        let refined = layout(&fringe, grid, w, h, plan, full_chroma);
        if !tiered || refined.copies.len() + refined.moves.len() <= 768 {
            return Some(bounded(refined));
        }
        plan = refined;
        plan.moves.truncate(original);
        plan.copies.clear();
    }
    Some(bounded(layout(&dirty, BLOCK, w, h, plan, full_chroma)))
}

/// Changes go in atlases with full chroma if those take at most this part of the canvas' pixels
/// (the blocks fill half an atlas at most).
const FULL_CHROMA_SHARE: usize = 4;

/// An atlas picture's plan (UHR2) sending `blocks` again as they are now: 8 px blocks of the
/// canvas, in raster order, that the viewer got blurred and that have stopped changing (the
/// host's refinement). Not an atlas route if they don't fit one ([`refinement_blocks`]).
pub fn refinement(blocks: &[Rect], w: u16, h: u16, chroma_444: bool) -> Plan {
    let mut plan = Plan::plain(Route::Moves);
    plan.tier = Some(0);
    let canvas = w as usize * h as usize;
    let plan = layout(blocks, 8, w as usize, h as usize, plan, if chroma_444 { canvas - 1 } else { 0 });
    bounded(plan)
}

/// So many blocks fit any [`refinement`] of a `w`×`h` canvas.
pub fn refinement_blocks(w: u16, h: u16, chroma_444: bool) -> usize {
    let area = |&(w, h): &(u16, u16)| w as usize * h as usize;
    let most = TIERS.iter().map(area).filter(|&a| a < w as usize * h as usize).max().unwrap_or(0);
    most / if chroma_444 { 128 } else { 64 }
}

fn bounded(plan: Plan) -> Plan {
    if plan.copies.len() + plan.moves.len() > MAX_RUNS {
        Plan::plain(Route::Full)
    } else {
        plan
    }
}

/// The copies of `plan`, in the smallest atlas they fit: one with full chroma of at most `full_chroma`
/// pixels, or else one without.
fn layout(dirty: &[Rect], block: usize, w: usize, h: usize, mut plan: Plan, full_chroma: usize) -> Plan {
    if dirty.is_empty() {
        return plan;
    }
    if dirty.len() == w.div_ceil(block) * h.div_ceil(block) {
        return Plan::plain(Route::Full);
    }
    let fits = |(aw, ah): (u16, u16), packed: bool| {
        let pixels = aw as usize * ah as usize;
        pixels < w * h
            && (!packed || pixels <= full_chroma)
            && dirty.len() <= pixels / (block * block) >> packed as u32
    };
    let tiered = plan.tier.is_some();
    let size = if tiered {
        let choice = [true, false]
            .into_iter()
            .find_map(|packed| Some((packed, TIERS.iter().position(|&s| fits(s, packed))?)));
        plan.tier = Some(choice.map_or(0, |(_, i)| i as u8 + 1));
        plan.packed_444 = choice.is_some_and(|(packed, _)| packed);
        choice.map(|(packed, i)| room(TIERS[i], packed))
    } else {
        let legacy = atlas_size(w as u16, h as u16);
        fits(legacy, false).then_some(legacy)
    };
    plan.route = if size.is_some() {
        Route::Atlas
    } else {
        Route::Masked
    };
    if let Some((aw, ah)) = size {
        if dirty.len() > aw as usize / block {
            let copies = match tiered {
                true => place(joined(dirty.iter().copied()), &[(aw, ah)])
                    .map(|placed| placed.into_iter().map(|(_, copy)| copy).collect()),
                false => rectangles(dirty, aw, ah, 16),
            };
            if let Some(copies) = copies {
                if copies.len() + plan.moves.len() <= MAX_RUNS {
                    plan.copies = copies;
                    return plan;
                }
            }
        }
    }
    for (slot, &dst) in dirty.iter().enumerate() {
        let (src_x, src_y) = if let Some((aw, _)) = size {
            (
                (slot * block % aw as usize) as u16,
                (slot * block / aw as usize * block) as u16,
            )
        } else {
            (dst.x, dst.y)
        };
        merge(&mut plan.copies, Move { src_x, src_y, dst });
    }
    vertical(&mut plan.copies);
    plan
}

/// Try two independent tiers when a single picture wastes at least 1/8 of its area.
/// Reuse the final dirty rectangles so neither motion estimation nor the pixel scan runs twice.
pub fn paired_atlases(plan: &Plan, w: u16, h: u16) -> Option<[Plan; 2]> {
    if plan.tier.is_none() || !matches!(plan.route, Route::Atlas | Route::Masked) {
        return None;
    }
    let area = |(w, h): (u16, u16)| w as usize * h as usize;
    let packed_444 = plan.packed_444;
    let single = area(plan.dimensions(w, h).unwrap_or((w, h)));
    // On small updates the cost of an extra encoder and decoder dominates the padding.
    if single < area(TIERS[3]) {
        return None;
    }
    let needed: usize = plan
        .copies
        .iter()
        .map(|m| m.dst.w.div_ceil(8) as usize * m.dst.h.div_ceil(8) as usize * 64)
        .sum::<usize>()
        << packed_444 as u32;
    let mut best = None;
    for (i, &large) in TIERS.iter().enumerate() {
        if area(large) >= needed {
            break;
        }
        for (j, &small) in TIERS[..i].iter().enumerate() {
            let total = area(large) + area(small);
            if total >= needed
                && total * 8 <= single * 7
                && best.is_none_or(|(cost, _, _)| total < cost)
            {
                best = Some((total, i, j));
            }
        }
    }
    let (_, i, j) = best?;
    let atlas = |tier: usize| Plan {
        route: Route::Atlas,
        tier: Some(tier as u8 + 1),
        moves: vec![],
        copies: vec![],
        near: false,
        packed_444,
    };
    let mut pair = [atlas(i), atlas(j)];
    // Undo the single atlas's wrapping. No pixels are read here.
    let mut dirty: Vec<_> = plan.copies.iter().map(|m| m.dst).collect();
    dirty.sort_unstable_by_key(|r| (r.y, r.x));
    for (part, copy) in place(joined(dirty.into_iter()), &[room(TIERS[i], packed_444), room(TIERS[j], packed_444)])? {
        pair[part].copies.push(copy);
    }
    let count = pair[0].copies.len() + pair[1].copies.len();
    if pair[1].copies.is_empty() || count + plan.moves.len() > MAX_RUNS {
        return None;
    }
    pair[0].moves.clone_from(&plan.moves);
    Some(pair)
}

/// [`stick`] keeps a place only for this many 8 px cells in one piece (of one copy before and one
/// rectangle now) at least: fewer go with the rest, or the atlas fills up with shards, each a copy
/// for the viewer (the bytes saved are in the large pieces).
const STICK_LEAST: usize = 32;
/// ... and gives up where its copies would be more than this many times as many as fresh ones (64
/// more at least): the next picture starts from the fresh ones.
const STICK_PIECES: usize = 3;

/// Puts the copies of `parts` (one atlas picture, or the two of a paired update) where the same
/// places of the canvas were in the picture before of each one's size (`last`: its copies), as far
/// as they still are in one, and the rest around them ([`place`]). Each atlas size is a stream of
/// its own: what is where it was is predicted from the picture before, and what changes every
/// picture but little (translucent material over scrolling text, an animation, a video in a window)
/// costs what changed, not a picture of its own. False (the parts as they were): little of them was
/// in the pictures before, or the rest doesn't fit around it.
pub fn stick(parts: &mut [&mut Plan], last: &[&[Move]], w: u16, h: u16) -> bool {
    const CELL: usize = 8;
    // (UHR1 keeps to a 16 px grid.)
    if parts.len() != last.len() || parts.iter().any(|p| p.route != Route::Atlas || p.tier.is_none()) {
        return false;
    }
    let Some(rooms) = parts.iter().map(|p| Some(room(p.dimensions(w, h)?, p.packed_444))).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let (w, h) = (w as usize, h as usize);
    let (cols, rows) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let cells = |r: Rect| {
        let (x0, y0) = (r.x as usize / CELL, r.y as usize / CELL);
        let (x1, y1) = ((r.x as usize + r.w as usize).div_ceil(CELL).min(cols), (r.y as usize + r.h as usize).div_ceil(CELL).min(rows));
        (y0..y1).flat_map(move |y| (x0..x1).map(move |x| (x, y)))
    };
    let cell = |x: usize, y: usize| Rect { x: (x * CELL) as u16, y: (y * CELL) as u16, w: CELL.min(w - x * CELL) as u16, h: CELL.min(h - y * CELL) as u16 };
    let slot = |part: usize, ax: usize, ay: usize| ay / CELL * (rooms[part].0 as usize / CELL) + ax / CELL;
    // The canvas' 8 px cells to send: the rectangle each is in, or neither.
    const NONE: u32 = u32::MAX;
    const KEPT: u32 = u32::MAX - 1;
    let fresh: usize = parts.iter().map(|p| p.copies.len()).sum();
    let mut dst: Vec<Rect> = parts.iter().flat_map(|p| p.copies.iter().map(|m| m.dst)).collect();
    if dst.iter().any(|r| r.x as usize % CELL != 0 || r.y as usize % CELL != 0 || !r.valid(w as u16, h as u16)) {
        return false;
    }
    dst.sort_unstable_by_key(|r| (r.y, r.x));
    let mut want = vec![NONE; cols * rows];
    let now = joined(dst.into_iter());
    for (i, &r) in now.iter().enumerate() {
        for (x, y) in cells(r) {
            want[y * cols + x] = i as u32;
        }
    }
    // Where they were, if that place is in this picture, one copy before at a time: the cells of each
    // rectangle now it has enough of keep their place there (`at`: part and atlas cell).
    let mut used: Vec<Vec<bool>> = rooms.iter().map(|&(aw, ah)| vec![false; aw as usize / CELL * (ah as usize / CELL)]).collect();
    let mut at = vec![NONE; cols * rows];
    let (mut stuck, mut count) = (0, Vec::<(u32, usize)>::new());
    for (part, before) in last.iter().enumerate() {
        let (aw, ah) = (rooms[part].0 as usize, rooms[part].1 as usize);
        for m in before.iter() {
            if [m.dst.x, m.dst.y, m.src_x, m.src_y].iter().any(|&v| v as usize % CELL != 0) {
                continue;
            }
            // (Each place of a copy is in no other of its picture: only the other part took any.)
            let free = |want: &[u32], x: usize, y: usize| {
                let (ax, ay) = (x * CELL + m.src_x as usize - m.dst.x as usize, y * CELL + m.src_y as usize - m.dst.y as usize);
                let i = y * cols + x;
                (want[i] < KEPT && ax + CELL <= aw && ay + CELL <= ah).then_some((i, slot(part, ax, ay)))
            };
            count.clear();
            for (x, y) in cells(m.dst) {
                if let Some((i, _)) = free(&want, x, y) {
                    match count.iter_mut().find(|c| c.0 == want[i]) {
                        Some(c) => c.1 += 1,
                        None => count.push((want[i], 1)),
                    }
                }
            }
            if count.iter().all(|c| c.1 < STICK_LEAST) {
                continue;
            }
            for (x, y) in cells(m.dst) {
                let Some((i, a)) = free(&want, x, y) else { continue };
                if count.iter().any(|c| c.0 == want[i] && c.1 >= STICK_LEAST) {
                    (want[i], at[i], used[part][a]) = (KEPT, (part << 24 | a) as u32, true);
                    stuck += 1;
                }
            }
        }
    }
    if stuck == 0 {
        return false;
    }
    // The rest, around them.
    // (Cell by cell along each rectangle now: none is in two.)
    let rest = now.iter().flat_map(|&r| cells(r)).filter(|&(x, y)| want[y * cols + x] < KEPT);
    let rest = joined(rest.map(|(x, y)| cell(x, y)));
    let mut free = Vec::new();
    for (part, used) in used.iter().enumerate() {
        let acols = rooms[part].0 as usize / CELL;
        let open = (0..used.len()).filter(|&a| !used[a]);
        let open = open.map(|a| Rect { x: (a % acols * CELL) as u16, y: (a / acols * CELL) as u16, w: CELL as u16, h: CELL as u16 });
        free.extend(joined(open).into_iter().map(|r| (part, r)));
    }
    let Some(placed) = (if rest.is_empty() { Some(Vec::new()) } else { place_in(rest, free) }) else { return false };
    let mut copies: Vec<Vec<Move>> = vec![Vec::new(); parts.len()];
    for (x, y) in now.iter().flat_map(|&r| cells(r)) {
        let a = at[y * cols + x];
        if a == NONE {
            continue;
        }
        let (part, a) = (a as usize >> 24, a as usize & 0xff_ffff);
        let acols = rooms[part].0 as usize / CELL;
        let (ax, ay) = (a % acols * CELL, a / acols * CELL);
        merge(&mut copies[part], Move { src_x: ax as u16, src_y: ay as u16, dst: cell(x, y) });
    }
    for list in &mut copies {
        vertical(list);
    }
    for (part, m) in placed {
        copies[part].push(m);
    }
    let total: usize = copies.iter().map(Vec::len).sum();
    let moves: usize = parts.iter().map(|p| p.moves.len()).sum();
    // (Each of a pair is a picture to encode: none goes without copies.)
    if total > (fresh * STICK_PIECES).max(fresh + 64) || total + moves > MAX_RUNS || copies.iter().any(Vec::is_empty) {
        return false;
    }
    for (p, list) in parts.iter_mut().zip(copies) {
        p.copies = list;
    }
    true
}

/// The planes of an NV12 picture to be encoded, and their strides.
pub struct Planes<'a> {
    pub y: &'a mut [u8],
    pub ys: usize,
    pub uv: &'a mut [u8],
    pub uvs: usize,
}

/// A pixel's luma from BT.601 to BT.709, both in studio range. In 16 bits: the compiler does many
/// pixels at once. At most 1 off the exact value, as [`chroma_709`]; greys stay what they are.
#[inline(always)]
fn luma_709(y: u8, cb: u8, cr: u8) -> u8 {
    let (cb, cr) = (cb as i16 - 128, cr as i16 - 128);
    (y as i16 - ((59 * cb + 106 * cr + 256) >> 9)).clamp(0, 255) as u8
}

/// Its Cb and Cr.
#[inline(always)]
fn chroma_709(cb: u8, cr: u8) -> (u8, u8) {
    let (b, r) = (cb as i16 - 128, cr as i16 - 128);
    let more = |v: u8, by: i16| (v as i16 + ((by + 512) >> 10)).clamp(0, 255) as u8;
    (more(cb, 19 * b + 117 * r), more(cr, 77 * b + 26 * r))
}

/// The pixels `m.dst` of `image` at (`m.src_x`, `m.src_y`) of the picture `out`, in BT.709: as 4:2:0, or
/// with full chroma if `cr` is where the Cr half of the luma plane starts (a row). The only place where
/// the two formats differ for the host.
fn put(image: BiPlanar, m: &Move, out: &mut Planes, cr: Option<usize>) {
    let (w, h) = (m.dst.w as usize, m.dst.h as usize);
    let (x, y) = (m.dst.x as usize, m.dst.y as usize);
    let (to_x, to_y) = (m.src_x as usize, m.src_y as usize);
    let (bytes, rows) = BiPlanar::chroma_size(w, h, image.chroma_444);
    let chroma = |row: usize| {
        let (x, y) = BiPlanar::chroma_size(x, y, image.chroma_444);
        &image.uv[(y + row) * image.uvs + x..][..bytes]
    };
    let colour = |cb: u8, cr: u8| if image.bt601 { chroma_709(cb, cr) } else { (cb, cr) };
    for row in 0..h {
        let to = &mut out.y[(to_y + row) * out.ys + to_x..][..w];
        let from = &image.y[(y + row) * image.ys + x..][..w];
        if image.bt601 {
            for ((to, y), pair) in to.iter_mut().zip(from).zip(chroma(row).chunks_exact(2)) {
                *to = luma_709(*y, pair[0], pair[1]);
            }
        } else {
            to.copy_from_slice(from);
        }
    }
    match cr {
        Some(cr) => {
            for row in 0..rows {
                let (cb, cr) = (
                    &mut out.uv[(to_y + row) * out.uvs + to_x..][..w],
                    &mut out.y[(cr + to_y + row) * out.ys + to_x..][..w],
                );
                for ((pair, cb), cr) in chroma(row).chunks_exact(2).zip(cb).zip(cr) {
                    (*cb, *cr) = colour(pair[0], pair[1]);
                }
            }
        }
        None => {
            for row in 0..h / 2 {
                let to = &mut out.uv[(to_y / 2 + row) * out.uvs + to_x..][..w];
                if !image.chroma_444 {
                    to.copy_from_slice(chroma(row));
                    continue;
                }
                let (a, b) = (chroma(2 * row), chroma(2 * row + 1));
                for ((to, a), b) in to.chunks_exact_mut(2).zip(a.chunks_exact(4)).zip(b.chunks_exact(4)) {
                    let mean = |i: usize| ((a[i] as u16 + a[i + 2] as u16 + b[i] as u16 + b[i + 2] as u16 + 2) / 4) as u8;
                    (to[0], to[1]) = colour(mean(0), mean(1));
                }
            }
        }
    }
}

/// Every copy of `plan` in the `size` picture `out`. Neutral padding avoids exposing stale IOSurface
/// contents, including on an IDR.
fn scatter(plan: &Plan, image: BiPlanar, (aw, ah): (u16, u16), out: &mut Planes) -> Option<()> {
    if plan.packed_444 && !image.chroma_444
        || out.y.len() < span(aw as usize, ah as usize, out.ys)?
        || out.uv.len() < span(aw as usize, ah as usize / 2, out.uvs)?
    {
        return None;
    }
    let (aw, rows) = room((aw, ah), plan.packed_444);
    let cr = plan.packed_444.then_some(rows as usize);
    let (luma, rest) = out.y.split_at_mut(cr.map_or(out.y.len(), |row| row * out.ys));
    luma.fill(16);
    rest.fill(128);
    out.uv.fill(128);
    for m in &plan.copies {
        let src = Rect { x: m.src_x, y: m.src_y, ..m.dst };
        if !m.dst.valid(image.width as u16, image.height as u16) || !src.valid(aw, rows) {
            return None;
        }
        put(image, m, out, cr);
    }
    Some(())
}

/// Scatter the changed input blocks into a single tightly budgeted picture.
pub fn pack(plan: &Plan, image: BiPlanar, mut out: Planes) -> Option<()> {
    let size = plan.dimensions(image.width as u16, image.height as u16)?;
    (plan.route == Route::Atlas).then_some(())?;
    scatter(plan, image, size, &mut out)
}

/// The whole of a 4:4:4 picture as 4:2:0 (in BT.709), for the full-size encoder.
pub fn halve(image: BiPlanar, out: Planes) -> Option<()> {
    let (w, h) = (image.width, image.height);
    if out.y.len() < span(w, h, out.ys)? || out.uv.len() < span(w, h / 2, out.uvs)? {
        return None;
    }
    let (ys, uvs) = (out.ys, out.uvs);
    let bands = out.y.chunks_mut(BLOCK * ys).zip(out.uv.chunks_mut(BLOCK / 2 * uvs)).take(h.div_ceil(BLOCK));
    let bands: Vec<_> = bands.map(|b| Mutex::new(Some(b))).collect();
    split(bands.len(), |part| {
        for i in part {
            let (y, uv) = bands[i].lock().unwrap().take().unwrap();
            let top = i * BLOCK;
            let dst = Rect { x: 0, y: top as u16, w: w as u16, h: BLOCK.min(h - top) as u16 };
            put(image, &Move { src_x: 0, src_y: 0, dst }, &mut Planes { y, ys, uv, uvs }, None);
        }
    });
    Some(())
}

/// An inline row as an NV12 picture: `w` × this.
fn inline_rows(packed_444: bool) -> u16 {
    if packed_444 { 64 } else { 32 }
}

/// A caret or a few text glyphs need no hardware encode. Try exactly one atlas
/// row, bounded to 4 KiB on the wire. Never queue a series of raw rectangles. These are exact: not
/// for blocks whose chroma the atlas would halve.
pub fn inline(plan: &Plan, image: BiPlanar, base: u32) -> Option<Vec<u8>> {
    if plan.route != Route::Atlas
        || plan.packed_444 != image.chroma_444
        || plan
            .copies
            .iter()
            .any(|m| m.src_y as u32 + m.dst.h as u32 > 32)
    {
        return None;
    }
    let (w, h) = (image.width as u16, image.height as u16);
    let mut header = plan.header(base, w, h);
    if header.len() >= 4096 {
        return None;
    }
    let size = (atlas_size(w, h).0, inline_rows(plan.packed_444));
    let (stride, rows) = (size.0 as usize, size.1 as usize);
    let mut row = vec![0; stride * rows * 3 / 2];
    let (y, uv) = row.split_at_mut(stride * rows);
    scatter(plan, image, size, &mut Planes { y, ys: stride, uv, uvs: stride })?;
    let compressed = lz4_flex::block::compress(&row);
    if header.len() + compressed.len() > 4096 {
        return None;
    }
    header[16] = Route::Inline as u8;
    header[17] &= 16;
    header.extend_from_slice(&compressed);
    Some(header)
}

/// An inline packet's NV12 picture, and its size.
pub fn unpack_inline(bytes: &[u8], w: u16, h: u16, packed_444: bool) -> Option<(Vec<u8>, (u16, u16))> {
    if bytes.len() > 4096 {
        return None;
    }
    let size = (atlas_size(w, h).0, inline_rows(packed_444));
    let mut row = vec![0; size.0 as usize * size.1 as usize * 3 / 2];
    let n = lz4_flex::block::decompress_into(bytes, &mut row).ok()?;
    (n == row.len()).then_some((row, size))
}

#[cfg(test)]
mod tests;
