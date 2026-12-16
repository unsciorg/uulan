//! HEVC region updates (HEVC 局部更新, UHR2): the host sends only the parts of the screen that
//! changed, and the viewer keeps the whole picture (its canvas) and pastes them in.
//!
//! The host compares each capture with the one before (the original NV12, never the lossy HEVC
//! reference pictures) in 32 px blocks, then refines the changed ones to 8 or 16 px. Blocks that
//! moved (a scroll, a dragged window) are copied on the viewer's canvas (`moves`); the rest are
//! packed into an atlas picture of one of seven sizes, each with its own HEVC stream (`copies`).
//! A caret or a few glyphs go uncompressed in the packet (LZ4, `Inline`); too many changes go as
//! a full-size HEVC picture of which only the changed blocks are pasted (`Masked`).
//!
//! Wire format of a region packet (a video frame with `VIDEO_F_REGION`), little endian:
//! `"UHR2"`, base frame id u32, canvas w u16, h u16, moves u16, copies u16, route u8,
//! flags u8 (bit 0: the atlas picture is an IDR, bits 1-3: atlas tier 1..=7), then
//! moves + copies × (src x u16, src y u16, dst x, y, w, h u16), then the payload: one HEVC access
//! unit (atlas, masked) or the LZ4 block (inline). The frame id is always base + 1.
//! (UHR1, one atlas size and a 16 px grid, is the contributor's first version: still parsed.)
use crate::proto::{Reader, Writer};
use std::collections::HashMap;
use std::ops::Range;
#[cfg(target_vendor = "apple")]
use std::sync::Mutex;

/// Hello stream-capability bits (see `net::hello`): region updates, and in seven atlas sizes.
pub const CAP_REGIONS: u32 = 8;
pub const CAP_TIERS: u32 = 16;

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

/// Legacy UHR1 atlas and both versions' inline row stride.
/// No upscaling for tiny streams. Very small canvases just use full HEVC.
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
    /// None = UHR1. UHR2 uses zero for non-atlas packets, 1..=7 for HEVC.
    pub tier: Option<u8>,
    pub moves: Vec<Move>,
    pub copies: Vec<Move>,
}

impl Plan {
    fn plain(route: Route) -> Self {
        Self {
            route,
            tier: None,
            moves: vec![],
            copies: vec![],
        }
    }

    pub fn dimensions(&self, w: u16, h: u16) -> Option<(u16, u16)> {
        match self.tier {
            None => Some(atlas_size(w, h)),
            Some(0) => None,
            Some(n) => TIERS.get(n as usize - 1).copied(),
        }
    }

    /// The packet's header. The encoder's side sets bit 0 of byte 17 for an IDR atlas picture
    /// and appends exactly one Annex B access unit. An atlas IDR doesn't reset the canvas.
    pub fn header(&self, base: u32, w: u16, h: u16) -> Vec<u8> {
        let mut out = Writer::with_capacity(18 + (self.moves.len() + self.copies.len()) * 12);
        out.bytes(if self.tier.is_some() {
            b"UHR2"
        } else {
            b"UHR1"
        })
        .u32(base)
        .u16(w)
        .u16(h)
        .u16(self.moves.len() as u16)
        .u16(self.copies.len() as u16)
        .u8(self.route as u8)
        .u8(self.tier.unwrap_or(0) << 1);
        for m in self.moves.iter().chain(&self.copies) {
            out.u16(m.src_x).u16(m.src_y);
            m.dst.write(&mut out);
        }
        out.0
    }
}

pub struct Update<'a> {
    pub plan: Plan,
    pub base: u32,
    pub intra: bool,
    pub data: &'a [u8],
}

impl<'a> Update<'a> {
    pub fn decode(bytes: &'a [u8], size: (u32, u32), id: u32) -> Option<Self> {
        Self::parse(bytes, size, id, false)
    }

    /// Local planning/packing boundary. A wire packet must always use decode().
    pub fn atlas_header(bytes: &'a [u8], w: u16, h: u16, base: u32) -> Option<Plan> {
        let update = Self::parse(bytes, (w as u32, h as u32), base.wrapping_add(1), true)?;
        Some(update.plan)
    }

    fn parse(bytes: &'a [u8], size: (u32, u32), id: u32, header_only: bool) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let tiered = match r.bytes(4)? {
            b"UHR1" => false,
            b"UHR2" => true,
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
        let flags = r.u8()?;
        let intra = flags & 1 != 0;
        let tier = flags >> 1;
        if (intra && !matches!(route, Route::Atlas | Route::Masked))
            || ((tier != 0) != (tiered && route == Route::Atlas))
        {
            return None;
        }
        let mut plan = Plan::plain(route);
        plan.tier = tiered.then_some(tier);
        let (aw, ah) = if route == Route::Atlas {
            let dims = plan.dimensions(w, h)?;
            if tiered && dims.0 as u32 * dims.1 as u32 >= w as u32 * h as u32 {
                return None;
            }
            dims
        } else {
            atlas_size(w, h)
        };
        let grid = if tiered { 8 } else { 16 };
        let cols = w.div_ceil(grid) as usize;
        let mut used = vec![false; cols * h.div_ceil(grid) as usize];
        for i in 0..nm + nc {
            let (x, y) = (r.u16()?, r.u16()?);
            let dst = Rect::read(&mut r)?;
            let src = Rect { x, y, ..dst };
            let atlas = i >= nm && matches!(route, Route::Atlas | Route::Inline);
            let (sw, sh) = if atlas {
                (aw, if route == Route::Inline { 32 } else { ah })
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
        let data = r.rest();
        if header_only {
            if !data.is_empty() || route != Route::Atlas || intra {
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
        })
    }
}

fn valid_size(w: u16, h: u16) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && w % 2 == 0 && h % 2 == 0
}

/// Independent strides are common for IOSurfaces, even with equal visible dimensions.
#[derive(Clone, Copy)]
pub struct Nv12<'a> {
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

impl<'a> Nv12<'a> {
    pub fn new(y: &'a [u8], ys: usize, uv: &'a [u8], uvs: usize, w: u16, h: u16) -> Option<Self> {
        let (width, height) = (w as usize, h as usize);
        if !valid_size(w, h)
            || y.len() < span(width, height, ys)?
            || uv.len() < span(width, height / 2, uvs)?
        {
            return None;
        }
        Some(Self {
            y,
            uv,
            ys,
            uvs,
            width,
            height,
        })
    }

    #[inline]
    fn matches(self, prev: Self, dst: Rect, sx: usize, sy: usize) -> bool {
        let (x, y, w, h) = (
            dst.x as usize,
            dst.y as usize,
            dst.w as usize,
            dst.h as usize,
        );
        // For odd displacements only reuse pixels with invariant chroma across
        // the shifted sample boundary. Otherwise send new chroma in the atlas.
        if sx + w + (sx & 1) > self.width || sy + h + (sy & 1) > self.height {
            return false;
        }
        let equal = |a: &[u8], b: &[u8]| {
            if w == BLOCK {
                a[..BLOCK] == b[..BLOCK]
            } else {
                a[..w] == b[..w]
            }
        };
        for row in 0..h {
            if !equal(
                &self.y[(y + row) * self.ys + x..],
                &prev.y[(sy + row) * prev.ys + sx..],
            ) {
                return false;
            }
        }
        for row in 0..h / 2 {
            let cur = &self.uv[(y / 2 + row) * self.uvs + x..];
            let start = (sy / 2 + row) * prev.uvs + (sx & !1);
            if !equal(cur, &prev.uv[start..]) {
                return false;
            }
            if sx & 1 != 0 && !equal(cur, &prev.uv[start + 2..]) {
                return false;
            }
            if sy & 1 != 0 {
                let next = &prev.uv[start + prev.uvs..];
                if !equal(cur, next) || (sx & 1 != 0 && !equal(cur, &next[2..])) {
                    return false;
                }
            }
        }
        true
    }
}

/// Parts [`split`] makes: more take longer to start than they save (the pictures are read from
/// memory at its speed, and the encoder right after wants the cores too).
const PARTS: usize = 6;

/// `f` for the ranges `0..n` splits into, the results in order. On a Mac (the only host that
/// analyzes pictures) on the system's thread pool: a capture waits for this before it is encoded.
fn split<T: Send>(n: usize, f: impl Fn(Range<usize>) -> T + Sync) -> Vec<T> {
    let parts = PARTS.min(n).max(1);
    let part = |i: usize| f(i * n / parts..(i + 1) * n / parts);
    #[cfg(target_vendor = "apple")]
    if parts > 1 {
        let out: Vec<Mutex<Option<T>>> = (0..parts).map(|_| Mutex::new(None)).collect();
        apply(parts, &|i: usize| *out[i].lock().unwrap() = Some(part(i)));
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

/// The 32 px blocks that changed, in raster order. Compared a row of the picture at a time, as it
/// lies in memory.
fn changed(prev: Nv12, cur: Nv12) -> Vec<Rect> {
    let (w, h) = (cur.width, cur.height);
    let mark = |a: &[u8], b: &[u8], differ: &mut [bool]| {
        if a != b {
            for ((a, b), d) in a.chunks(BLOCK).zip(b.chunks(BLOCK)).zip(differ) {
                *d |= a != b;
            }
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
                    &mut differ,
                );
            }
            for row in y / 2..end / 2 {
                mark(
                    &cur.uv[row * cur.uvs..][..w],
                    &prev.uv[row * prev.uvs..][..w],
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
fn motion(prev: Nv12, cur: Nv12, dirty: &[Rect]) -> Vec<(i32, i32)> {
    if dirty.len() < 48 {
        return Vec::new();
    }
    let hash = |image: Nv12, x: usize, y: usize| {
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
        let same = cur.y[a..a + 16] == prev.y[b..b + 16]
            && cur.y[a + cur.ys..a + cur.ys + 16] == prev.y[b + prev.ys..b + prev.ys + 16]
            && cur.y[a + 7 * cur.ys..a + 7 * cur.ys + 16] == prev.y[b + 7 * prev.ys..b + 7 * prev.ys + 16];
        same.then_some(d)
    };
    let norm = |(dx, dy): (i32, i32)| (dx.unsigned_abs() + dy.unsigned_abs()) as usize;
    // Every sample of `cur` in the changes `dirty`, in order.
    let each = |dirty: &[Rect], f: &mut dyn FnMut(usize, usize)| {
        for r in dirty {
            let (x0, y0) = (r.x as usize, r.y as usize);
            for y in ((y0.div_ceil(11) * 11)..(y0 + r.h as usize).min(cur.height.saturating_sub(11))).step_by(11) {
                for x in ((x0.div_ceil(11) * 11)..(x0 + r.w as usize).min(cur.width.saturating_sub(15))).step_by(11) {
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
                for x in (0..prev.width.saturating_sub(15)).step_by(13) {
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
    let mut near = HashMap::<(i32, i32), usize>::new();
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
            *near.entry(d).or_default() += 1;
        }
    }
    BUFFERS.set((table, index));
    let top = |votes: HashMap<(i32, i32), usize>| {
        let mut v: Vec<_> = votes.into_iter().filter(|&(_, n)| n >= 2).collect();
        v.sort_unstable_by_key(|&(d, n)| (std::cmp::Reverse(n), norm(d), d));
        v.into_iter().take(4).map(|(d, _)| d)
    };
    let mut candidates: Vec<(i32, i32)> = top(far).collect();
    for d in top(near) {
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
                    x >= 0 && y >= 0 && cur.matches(prev, **r, x as usize, y as usize)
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

// Keep vertical strips spatially contiguous in the HEVC input. A raster list of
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

pub fn analyze(prev: Nv12, cur: Nv12) -> Option<Plan> {
    plan_regions(prev, cur, false)
}

pub fn analyze_tiered(prev: Nv12, cur: Nv12) -> Option<Plan> {
    plan_regions(prev, cur, true)
}

fn plan_regions(prev: Nv12, cur: Nv12, tiered: bool) -> Option<Plan> {
    if (prev.width, prev.height) != (cur.width, cur.height) {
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
    let vectors = motion(prev, cur, &dirty);
    let shifted = |dst: Rect| {
        vectors.iter().find_map(|&(dx, dy)| {
            let (x, y) = (dst.x as i32 + dx, dst.y as i32 + dy);
            (x >= 0 && y >= 0 && cur.matches(prev, dst, x as usize, y as usize)).then_some(Move {
                src_x: x as u16,
                src_y: y as u16,
                dst,
            })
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
    if dirty.is_empty() {
        return Some(bounded(plan));
    }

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
        let mut extra = Vec::new();
        // Visit in raster order so both lists can be merged without sorting.
        let bands: Vec<&[Rect]> = dirty.chunk_by(|a, b| a.y == b.y).collect();
        for (moved, left) in split(bands.len(), |part| {
            let (mut moved, mut left) = (Vec::new(), Vec::new());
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
                            if cur.matches(prev, dst, x as usize, y as usize) {
                                continue;
                            }
                            match shifted(dst) {
                                Some(m) => merge(&mut moved, m),
                                None => left.push(dst),
                            }
                        }
                    }
                }
            }
            (moved, left)
        }) {
            extra.extend(moved);
            fringe.extend(left);
        }
        vertical(&mut extra);
        let original = plan.moves.len();
        plan.moves.extend(extra);
        let refined = layout(&fringe, fine, w, h, plan);
        if !tiered || refined.copies.len() + refined.moves.len() <= 768 {
            return Some(bounded(refined));
        }
        plan = refined;
        plan.moves.truncate(original);
        plan.copies.clear();
    }
    Some(bounded(layout(&dirty, BLOCK, w, h, plan)))
}

/// An atlas picture's plan (UHR2) sending `blocks` again as they are now: 8 px blocks of the
/// canvas, in raster order, that the viewer got blurred and that have stopped changing (the
/// host's refinement). Not an atlas route if they don't fit one.
pub fn refinement(blocks: &[Rect], w: u16, h: u16) -> Plan {
    let mut plan = Plan::plain(Route::Moves);
    plan.tier = Some(0);
    bounded(layout(blocks, 8, w as usize, h as usize, plan))
}

fn bounded(plan: Plan) -> Plan {
    if plan.copies.len() + plan.moves.len() > MAX_RUNS {
        Plan::plain(Route::Full)
    } else {
        plan
    }
}

fn layout(dirty: &[Rect], block: usize, w: usize, h: usize, mut plan: Plan) -> Plan {
    if dirty.is_empty() {
        return plan;
    }
    if dirty.len() == w.div_ceil(block) * h.div_ceil(block) {
        return Plan::plain(Route::Full);
    }
    let fits = |(aw, ah): (u16, u16)| {
        let pixels = aw as usize * ah as usize;
        pixels < w * h && dirty.len() <= pixels / (block * block)
    };
    let tiered = plan.tier.is_some();
    let size = if tiered {
        let choice = TIERS.iter().position(|&s| fits(s));
        plan.tier = Some(choice.map_or(0, |i| i as u8 + 1));
        choice.map(|i| TIERS[i])
    } else {
        let legacy = atlas_size(w as u16, h as u16);
        fits(legacy).then_some(legacy)
    };
    plan.route = if size.is_some() {
        Route::Atlas
    } else {
        Route::Masked
    };
    if let Some((aw, ah)) = size {
        let grid = if tiered { 8 } else { 16 };
        if dirty.len() > aw as usize / block {
            if let Some(copies) = rectangles(dirty, aw, ah, grid) {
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

/// Scatter the changed input blocks into a single tightly budgeted HEVC picture.
/// Neutral padding avoids exposing stale IOSurface contents, including on an IDR.
pub fn pack(
    plan: &Plan,
    image: Nv12,
    y: &mut [u8],
    ys: usize,
    uv: &mut [u8],
    uvs: usize,
) -> Option<()> {
    let (aw, ah) = plan.dimensions(image.width as u16, image.height as u16)?;
    if plan.route != Route::Atlas
        || y.len() < span(aw as usize, ah as usize, ys)?
        || uv.len() < span(aw as usize, ah as usize / 2, uvs)?
    {
        return None;
    }
    y.fill(16);
    uv.fill(128);
    for m in &plan.copies {
        let r = m.dst;
        if !r.valid(image.width as u16, image.height as u16)
            || !(Rect {
                x: m.src_x,
                y: m.src_y,
                ..r
            })
            .valid(aw, ah)
        {
            return None;
        }
        let w = r.w as usize;
        for row in 0..r.h as usize {
            let from = (r.y as usize + row) * image.ys + r.x as usize;
            let to = (m.src_y as usize + row) * ys + m.src_x as usize;
            y[to..to + w].copy_from_slice(&image.y[from..from + w]);
        }
        for row in 0..r.h as usize / 2 {
            let from = (r.y as usize / 2 + row) * image.uvs + r.x as usize;
            let to = (m.src_y as usize / 2 + row) * uvs + m.src_x as usize;
            uv[to..to + w].copy_from_slice(&image.uv[from..from + w]);
        }
    }
    Some(())
}

/// A caret or a few text glyphs need no hardware encode. Try exactly one atlas
/// row, bounded to 4 KiB on the wire. Never queue a series of raw rectangles.
pub fn inline(plan: &Plan, image: Nv12, base: u32) -> Option<Vec<u8>> {
    if plan.route != Route::Atlas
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
    let stride = atlas_size(w, h).0 as usize;
    let mut row = vec![128; stride * 48];
    row[..stride * 32].fill(16);
    for m in &plan.copies {
        let d = m.dst;
        if !d.valid(w, h) || m.src_x as usize + d.w as usize > stride {
            return None;
        }
        for (plane, pitch, offset, div) in [
            (image.y, image.ys, 0, 1),
            (image.uv, image.uvs, stride * 32, 2),
        ] {
            for i in 0..d.h as usize / div {
                let start = (d.y as usize / div + i) * pitch + d.x as usize;
                let dst = offset + (m.src_y as usize / div + i) * stride + m.src_x as usize;
                row[dst..dst + d.w as usize].copy_from_slice(&plane[start..start + d.w as usize]);
            }
        }
    }
    let compressed = lz4_flex::block::compress(&row);
    if header.len() + compressed.len() > 4096 {
        return None;
    }
    header[16] = Route::Inline as u8;
    header[17] = 0;
    header.extend_from_slice(&compressed);
    Some(header)
}

pub fn unpack_inline(bytes: &[u8], w: u16, h: u16) -> Option<Vec<u8>> {
    if bytes.len() > 4096 {
        return None;
    }
    let mut row = vec![0; atlas_size(w, h).0 as usize * 48];
    let n = lz4_flex::block::decompress_into(bytes, &mut row).ok()?;
    (n == row.len()).then_some(row)
}

#[cfg(test)]
mod tests;
