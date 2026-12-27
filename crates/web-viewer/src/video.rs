//! What the page has to do for each frame: which decoder gets what, and which blocks go where on
//! the canvas. The decoders and the GPU are the page's (page/video.js); what may follow what is
//! decided here, as in the other viewers (client/src/win/regions.rs, ViewerRegions.swift).

use crate::sps;
use uulan_core::net::Frame;
use uulan_core::regions::{self, Move, Route, Update};

/// Both ends keep reference chains for the three atlas sizes used last; decoders of sizes used
/// before stay open (up to eight), so that going back to one is cheap.
const ACTIVE: usize = 3;
const CACHED: usize = 8;

/// A block as the vertex shader takes it: where it goes (x, y, w, h), where it comes from, and the
/// chroma samples it may use (first and last).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub to: [u16; 4],
    pub from: [u16; 2],
    pub room: [u16; 4],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pixels<'a> {
    /// An access unit for the decoder `slot` (0: whole pictures; others: one per atlas size), which
    /// has to be set up for `codec` first if it isn't.
    Coded { slot: u32, key: bool, codec: &'a str, data: &'a [u8] },
    /// NV12 as it is.
    Plain(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Picture<'a> {
    pub size: (u32, u32),
    pub pixels: Pixels<'a>,
}

/// One frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Shot<'a> {
    pub id: u32,
    /// Else a whole picture that replaces the canvas.
    pub region: bool,
    /// The pictures have full chroma (`Plan::packed_444`).
    pub packed: bool,
    /// The stream is 4:4:4: the canvas has to hold full chroma.
    pub full: bool,
    /// The canvas' size.
    pub size: (u32, u32),
    /// First the moves, read from the canvas as it was, then the copies.
    pub blocks: &'a [Block],
    pub moves: usize,
    /// Copies from the first picture; the rest are from the second.
    pub first: usize,
    pub pictures: Vec<Picture<'a>>,
}

struct Track {
    size: (u16, u16),
    slot: u32,
    ready: bool,
    codec: String,
}

pub struct Video {
    hevc: bool,
    /// What `sps::prepare` tells the decoder.
    full_range: bool,
    chroma_444: bool,
    size: (u32, u32),
    /// The frame the canvas shows once everything handed out is drawn. None: a whole picture has to
    /// come first.
    canvas: Option<u32>,
    whole: Track,
    /// The one used last is at the end.
    atlases: Vec<Track>,
    blocks: Vec<Block>,
}

impl Video {
    pub fn new(hevc: bool, chroma_444: bool, full_range: bool, size: (u32, u32)) -> Video {
        let whole = Track { size: (0, 0), slot: 0, ready: false, codec: String::new() };
        Video { hevc, full_range, chroma_444, size, canvas: None, whole, atlases: Vec::new(), blocks: Vec::new() }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The stream's size from the next frame on.
    pub fn resize(&mut self, size: (u32, u32)) {
        self.size = size;
    }

    pub fn set_chroma_444(&mut self, on: bool) {
        self.chroma_444 = on;
    }

    /// A decoder or the painter gave up: nothing can follow what it had.
    pub fn failed(&mut self) {
        self.canvas = None;
        self.whole.ready = false;
        self.atlases.iter_mut().for_each(|t| t.ready = false);
    }

    /// Err: it can't be shown; a keyframe is needed.
    pub fn frame(&mut self, f: &Frame, show: impl FnOnce(&Shot)) -> Result<(), &'static str> {
        let r = if f.region { self.region(f, show) } else { self.plain(f, show) };
        if r.is_err() {
            self.canvas = None;
        }
        r
    }

    fn plain(&mut self, f: &Frame, show: impl FnOnce(&Shot)) -> Result<(), &'static str> {
        if f.key {
            self.atlases.iter_mut().for_each(|t| t.ready = false);
        }
        let unit = unit(&mut self.whole, &f.data, f.key, self.hevc, self.full_range)?;
        self.canvas = Some(f.id);
        let pixels = Pixels::Coded { slot: 0, key: f.key, codec: &self.whole.codec, data: &unit };
        show(&Shot { id: f.id, full: self.chroma_444, size: self.size, pictures: vec![Picture { size: self.size, pixels }], ..Default::default() });
        Ok(())
    }

    fn region(&mut self, f: &Frame, show: impl FnOnce(&Shot)) -> Result<(), &'static str> {
        let (w, h) = (self.size.0 as u16, self.size.1 as u16);
        let u = Update::decode(&f.data, self.size, f.id).ok_or("invalid region update")?;
        if self.canvas != Some(u.base) {
            return Err("region reference is unavailable");
        }
        let first = u.second.as_ref().map_or(u.plan.copies.len(), |s| s.first_copies);
        // The tracks first: a missing one leaves nothing half done.
        let mut units: Vec<(usize, (u32, u32), bool, std::borrow::Cow<[u8]>)> = Vec::new();
        const WHOLE: usize = usize::MAX;
        let mut pictures = Vec::new();
        match u.plan.route {
            Route::Moves => {}
            Route::Full | Route::Still => return Err("not a region route"),
            Route::Inline => {
                let (pixels, (pw, ph)) = regions::unpack_inline(u.data, w, h, u.plan.packed_444).ok_or("invalid inline block")?;
                pictures.push(Picture { size: (pw as u32, ph as u32), pixels: Pixels::Plain(pixels) });
            }
            Route::Atlas => {
                let size = u.plan.dimensions(w, h).ok_or("no atlas size")?;
                let slot = self.atlas(size, u.intra)?;
                let t = self.atlases.iter_mut().find(|t| t.slot == slot).unwrap();
                let data = unit(t, u.data, u.intra, self.hevc, self.full_range)?;
                units.push((slot as usize, (size.0 as u32, size.1 as u32), u.intra, data));
            }
            Route::Masked => {
                let data = unit(&mut self.whole, u.data, u.intra, self.hevc, self.full_range)?;
                units.push((WHOLE, self.size, u.intra, data));
            }
        }
        if let Some(s) = &u.second {
            let slot = self.atlas(s.size, s.intra)?;
            let t = self.atlases.iter_mut().find(|t| t.slot == slot).unwrap();
            let data = unit(t, s.data, s.intra, self.hevc, self.full_range)?;
            units.push((slot as usize, (s.size.0 as u32, s.size.1 as u32), s.intra, data));
        }

        self.blocks.clear();
        let whole = u.plan.route == Route::Masked;
        let block = |m: &Move, whole: bool| {
            let (x, y, bw, bh) = if whole { (0, 0, w, h) } else { (m.src_x, m.src_y, m.dst.w, m.dst.h) };
            Block {
                to: [m.dst.x, m.dst.y, m.dst.w, m.dst.h],
                from: [m.src_x, m.src_y],
                room: [x >> 1, y >> 1, (x + bw - 1) >> 1, (y + bh - 1) >> 1],
            }
        };
        self.blocks.extend(u.plan.moves.iter().map(|m| block(m, false)));
        self.blocks.extend(u.plan.copies.iter().enumerate().map(|(i, m)| block(m, whole && i < first)));

        for (slot, size, key, data) in &units {
            let t = if *slot == WHOLE { &self.whole } else { self.atlases.iter().find(|t| t.slot as usize == *slot).unwrap() };
            pictures.push(Picture { size: *size, pixels: Pixels::Coded { slot: t.slot, key: *key, codec: &t.codec, data } });
        }
        self.canvas = Some(f.id);
        show(&Shot {
            id: f.id,
            region: true,
            packed: u.plan.packed_444,
            full: self.chroma_444,
            size: self.size,
            blocks: &self.blocks,
            moves: u.plan.moves.len(),
            first,
            pictures,
        });
        Ok(())
    }

    /// The decoder of an atlas size, now the one used last.
    fn atlas(&mut self, size: (u16, u16), intra: bool) -> Result<u32, &'static str> {
        let t = match self.atlases.iter().position(|t| t.size == size) {
            Some(i) if intra || self.atlases[i].ready => self.atlases.remove(i),
            _ if !intra => return Err("missing atlas keyframe"),
            _ if self.atlases.len() == CACHED => Track { size, ready: false, codec: String::new(), ..self.atlases.remove(0) },
            _ => Track { size, slot: self.atlases.len() as u32 + 1, ready: false, codec: String::new() },
        };
        let slot = t.slot;
        self.atlases.push(t);
        let old = self.atlases.len().saturating_sub(ACTIVE);
        self.atlases[..old].iter_mut().for_each(|t| t.ready = false);
        Ok(slot)
    }
}

/// The access unit as the decoder of `t` is to get it.
fn unit<'a>(t: &mut Track, au: &'a [u8], key: bool, hevc: bool, full_range: bool) -> Result<std::borrow::Cow<'a, [u8]>, &'static str> {
    if !key {
        return if t.ready { Ok(au.into()) } else { Err("no keyframe yet") };
    }
    t.ready = false;
    let (au, codec) = sps::prepare(au, hevc, full_range).ok_or("a keyframe without parameter sets")?;
    t.codec = codec;
    t.ready = true;
    Ok(au.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sps::tests::hevc;
    use uulan_core::regions::{Plan, Rect};

    const SIZE: (u32, u32) = (1920, 1080);
    const SLICE: &[u8] = &[0, 0, 0, 1, 2, 1, 9, 9];

    fn frame(id: u32, key: bool, region: bool, data: Vec<u8>) -> Frame {
        Frame { id, key, region, data, capture_us: None, first_pkt_us: 0, assembled_us: 0, had_nack: false }
    }

    fn mv(src: (u16, u16), dst: (u16, u16, u16, u16)) -> Move {
        Move { src_x: src.0, src_y: src.1, dst: Rect { x: dst.0, y: dst.1, w: dst.2, h: dst.3 } }
    }

    fn plan(route: Route, tier: u8, moves: Vec<Move>, copies: Vec<Move>) -> Plan {
        Plan { route, tier: Some(tier), moves, copies, near: false, packed_444: false }
    }

    fn packet(p: &Plan, base: u32, intra: bool, data: &[u8]) -> Vec<u8> {
        let mut b = p.header(base, SIZE.0 as u16, SIZE.1 as u16);
        b[17] |= intra as u8;
        b.extend_from_slice(data);
        b
    }

    /// What the page is told: (slot, key, size) of each picture, and the blocks.
    type Told = (Vec<(u32, bool, (u32, u32))>, Vec<Block>, usize, usize);

    fn show(v: &mut Video, f: Frame) -> Result<Told, &'static str> {
        let mut told = None;
        v.frame(&f, |s| {
            assert_eq!((s.id, s.region, s.size), (f.id, f.region, v_size()));
            let pictures = s.pictures.iter().map(|p| match &p.pixels {
                Pixels::Coded { slot, key, codec, data } => {
                    assert_eq!((*codec, data.is_empty()), ("hev1.1.6.L156.B0", false));
                    (*slot, *key, p.size)
                }
                Pixels::Plain(b) => (99, b.len() as u32 == p.size.0 * p.size.1 * 3 / 2, p.size),
            });
            told = Some((pictures.collect(), s.blocks.to_vec(), s.moves, s.first));
        })?;
        Ok(told.unwrap())
    }

    fn v_size() -> (u32, u32) {
        SIZE
    }

    fn video() -> Video {
        let mut v = Video::new(true, false, false, SIZE);
        assert_eq!(show(&mut v, frame(1, true, false, hevc())).unwrap().0, [(0, true, SIZE)]);
        v
    }

    #[test]
    fn plain_pictures() {
        let mut v = Video::new(true, false, false, SIZE);
        assert!(show(&mut v, frame(1, false, false, SLICE.into())).is_err());
        assert!(show(&mut v, frame(2, true, false, hevc())).is_ok());
        assert_eq!(show(&mut v, frame(3, false, false, SLICE.into())).unwrap().0, [(0, false, SIZE)]);
        v.failed();
        assert!(show(&mut v, frame(4, false, false, SLICE.into())).is_err());
    }

    #[test]
    fn moves_and_atlases() {
        let mut v = video();
        let up = plan(Route::Moves, 0, vec![mv((0, 40), (0, 0, 640, 480))], vec![]);
        let (pictures, blocks, moves, _) = show(&mut v, frame(2, false, true, packet(&up, 1, false, &[]))).unwrap();
        assert_eq!((pictures.len(), moves), (0, 1));
        assert_eq!(blocks, [Block { to: [0, 0, 640, 480], from: [0, 40], room: [0, 20, 319, 259] }]);

        // An atlas needs a key frame of its own first; another size is another decoder.
        let one = plan(Route::Atlas, 1, vec![], vec![mv((8, 16), (320, 80, 64, 32))]);
        let two = plan(Route::Atlas, 2, vec![], vec![mv((0, 0), (0, 0, 64, 32))]);
        let (pictures, blocks, ..) = show(&mut v, frame(3, false, true, packet(&one, 2, true, &hevc()))).unwrap();
        assert_eq!(pictures, [(1, true, (256, 192))]);
        assert_eq!(blocks, [Block { to: [320, 80, 64, 32], from: [8, 16], room: [4, 8, 35, 23] }]);
        assert_eq!(show(&mut v, frame(4, false, true, packet(&one, 3, false, SLICE))).unwrap().0, [(1, false, (256, 192))]);
        assert_eq!(show(&mut v, frame(5, false, true, packet(&two, 4, true, &hevc()))).unwrap().0, [(2, true, (512, 384))]);
        assert_eq!(show(&mut v, frame(6, false, true, packet(&one, 5, false, SLICE))).unwrap().0, [(1, false, (256, 192))]);

        // Not on what this canvas shows; then nothing until a whole picture.
        assert!(show(&mut v, frame(8, false, true, packet(&one, 7, false, SLICE))).is_err());
        assert!(show(&mut v, frame(9, false, true, packet(&one, 8, false, SLICE))).is_err());
        assert!(show(&mut v, frame(10, true, false, hevc())).is_ok());
        // The key frame ended the atlases' chains.
        assert!(show(&mut v, frame(11, false, true, packet(&one, 10, false, SLICE))).is_err());
    }

    #[test]
    fn two_atlases_and_a_mask() {
        let mut v = video();
        let (big, small) = (
            plan(Route::Atlas, 2, vec![mv((0, 8), (0, 0, 8, 8))], vec![mv((0, 0), (64, 0, 64, 32))]),
            plan(Route::Atlas, 1, vec![], vec![mv((0, 0), (640, 0, 64, 32))]),
        );
        let key = hevc();
        let mut b = big.paired_header(&small, 1, SIZE.0 as u16, SIZE.1 as u16);
        b[17] |= 1;
        b[20] |= 1;
        b[22..26].copy_from_slice(&(key.len() as u32).to_le_bytes());
        b.extend_from_slice(&key);
        b.extend_from_slice(&key);
        let (pictures, blocks, moves, first) = show(&mut v, frame(2, false, true, b)).unwrap();
        assert_eq!(pictures.iter().map(|p| p.2).collect::<Vec<_>>(), [(512, 384), (256, 192)]);
        assert_ne!(pictures[0].0, pictures[1].0);
        assert_eq!((blocks.len(), moves, first), (3, 1, 1));

        let mask = plan(Route::Masked, 0, vec![], vec![mv((8, 8), (8, 8, 16, 16))]);
        let (pictures, blocks, ..) = show(&mut v, frame(3, false, true, packet(&mask, 2, false, SLICE))).unwrap();
        assert_eq!(pictures, [(0, false, SIZE)]);
        assert_eq!(blocks[0].room, [0, 0, 959, 539]);
    }

    #[test]
    fn old_sizes_go_first() {
        let mut v = video();
        let atlas = |t: u8| plan(Route::Atlas, t, vec![], vec![mv((0, 0), (0, 0, 64, 32))]);
        let mut id = 1;
        let mut go = |v: &mut Video, t: u8, intra: bool| {
            id += 1;
            show(v, frame(id, false, true, packet(&atlas(t), id - 1, intra, if intra { hevc() } else { SLICE.into() }.as_slice())))
        };
        for t in 1..=4 {
            go(&mut v, t, true).unwrap();
        }
        // Three chains are kept: the first is over, its decoder still there.
        go(&mut v, 2, false).unwrap();
        assert_eq!(go(&mut v, 1, true).unwrap().0[0].0, 1);
        assert!(go(&mut v, 3, false).is_err());
    }
}
