//! Sequence parameter sets for a browser's decoder. The page needs the decoder's own Y, Cb and Cr
//! bytes: region updates are pasted from pictures that aren't what they look like (an atlas of
//! unrelated blocks, full chroma packed into a 4:2:0 picture). A browser only gives RGB, which can
//! be turned back exactly if it was made without anything else on the way. So the stream says:
//!
//! - its colours have sRGB's transfer (else Chrome converts them to sRGB on the way);
//! - its samples are full range, if `full_range`: Safari's decoder stretches them otherwise, and
//!   resamples the chroma while at it; Chrome's squeezes them if they are. Which of the two a browser
//!   gets is tried out when the page starts (page/video.js). They aren't: the shaders know;
//! - pictures come out in the order they went in (H.264: else a decoder holds the first ones back).
//!
//! The pictures themselves aren't touched, and the parameter sets keep their ids.

/// A key frame's access unit for the browser's decoder, and the codec's name for WebCodecs
/// ("hev1.1.6.L153.B0"). None: no parameter set in it that can be read.
pub fn prepare(au: &[u8], hevc: bool, full_range: bool) -> Option<(Vec<u8>, String)> {
    let mut out = Vec::with_capacity(au.len() + 32);
    let mut codec = None;
    for nal in nals(au, hevc) {
        let sps = match nal.first() {
            Some(b) if hevc => b >> 1 & 63 == 33,
            Some(b) => b & 31 == 7,
            None => false,
        };
        out.extend_from_slice(&[0, 0, 0, 1]);
        match sps.then(|| if hevc { hevc_sps(nal, full_range) } else { h264_sps(nal, full_range) }).flatten() {
            Some((nal, name)) => {
                out.extend(nal);
                codec.get_or_insert(name);
            }
            None => out.extend_from_slice(nal),
        }
    }
    codec.map(|c| (out, c))
}

/// The NAL units of an Annex B access unit, without start codes.
fn nals(b: &[u8], hevc: bool) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
            // Only the parameter sets before the first slice matter: the rest is one piece.
            let vcl = b.get(i).is_some_and(|h| if hevc { h >> 1 & 63 < 32 } else { matches!(h & 31, 1..=5) });
            if vcl {
                break;
            }
        } else {
            i += 1;
        }
    }
    (0..starts.len())
        .map(|k| {
            let end = starts.get(k + 1).map_or(b.len(), |&e| if b[e - 1] == 0 { e - 1 } else { e });
            &b[starts[k] + 3..end]
        })
        .collect()
}

/// Reads an RBSP and writes it again, all but what is changed on the way.
struct Copy {
    bits: Vec<bool>,
    at: usize,
    out: Vec<bool>,
    full_range: bool,
}

impl Copy {
    /// `nal` after its `header` bytes. The trailing stop bit and zeros are dropped.
    fn new(nal: &[u8], header: usize, full_range: bool) -> Option<Copy> {
        let mut bits = Vec::with_capacity(nal.len() * 8);
        let mut zeros = 0;
        for &b in nal.get(header..)? {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            bits.extend((0..8).rev().map(|s| b >> s & 1 != 0));
        }
        let stop = bits.iter().rposition(|&b| b)?;
        bits.truncate(stop);
        Some(Copy { bits, at: 0, out: Vec::new(), full_range })
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        let v = self.bits.get(self.at..self.at + n)?.iter().fold(0u32, |v, &b| v << 1 | b as u32);
        self.at += n;
        Some(v)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1) as u32 + self.read(zeros)?)
    }

    fn put(&mut self, v: u32, n: usize) {
        self.out.extend((0..n).rev().map(|s| v >> s & 1 != 0));
    }

    fn put_ue(&mut self, v: u32) {
        let v = v as u64 + 1;
        let n = 64 - v.leading_zeros() as usize;
        self.put(0, n - 1);
        self.out.extend((0..n).rev().map(|s| v >> s & 1 != 0));
    }

    fn u(&mut self, n: usize) -> Option<u32> {
        let v = self.read(n)?;
        self.put(v, n);
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.u(1)? != 0)
    }

    fn ue(&mut self) -> Option<u32> {
        let v = self.read_ue()?;
        self.put_ue(v);
        Some(v)
    }

    fn ues(&mut self, n: usize) -> Option<()> {
        (0..n).try_for_each(|_| self.ue().map(drop))
    }

    /// The beginning of both codecs' VUI, up to and with the colours.
    fn vui_head(&mut self) -> Option<()> {
        if self.flag()? && self.u(8)? == 255 {
            self.u(32)?;
        }
        if self.flag()? {
            self.u(1)?;
        }
        // What was said about the signal; then ours.
        if self.read(1)? != 0 {
            self.read(4)?;
            if self.read(1)? != 0 {
                self.read(24)?;
            }
        }
        self.signal();
        Some(())
    }

    /// video_signal_type: unspecified format, the range, BT.709 primaries, sRGB transfer,
    /// BT.709 matrix.
    fn signal(&mut self) {
        self.put(1, 1);
        self.put(5, 3);
        self.put(self.full_range as u32, 1);
        self.put(1, 1);
        self.put(1, 8);
        self.put(13, 8);
        self.put(1, 8);
    }

    /// The rest as it is, then the NAL unit.
    fn finish(mut self, header: &[u8]) -> Vec<u8> {
        self.out.extend_from_slice(&self.bits[self.at..]);
        self.out.push(true);
        let mut nal = header.to_vec();
        let mut zeros = 0;
        for byte in self.out.chunks(8) {
            let b = byte.iter().enumerate().fold(0u8, |v, (i, &bit)| v | (bit as u8) << (7 - i));
            if zeros >= 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            nal.push(b);
        }
        nal
    }
}

fn h264_sps(nal: &[u8], full_range: bool) -> Option<(Vec<u8>, String)> {
    let mut c = Copy::new(nal, 1, full_range)?;
    let (profile, compat, level) = (c.u(8)?, c.u(8)?, c.u(8)?);
    c.ue()?;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = c.ue()?;
        if chroma == 3 {
            c.u(1)?;
        }
        c.ues(2)?;
        c.u(1)?;
        if c.flag()? {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if c.flag()? {
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            let v = c.ue()? as i32;
                            let delta = if v & 1 != 0 { (v + 1) / 2 } else { -(v / 2) };
                            next = (last + delta + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    c.ue()?;
    match c.ue()? {
        0 => c.ues(1)?,
        1 => {
            c.u(1)?;
            c.ues(2)?;
            let n = c.ue()?;
            c.ues(n.min(256) as usize)?;
        }
        _ => {}
    }
    let references = c.ue()?;
    c.u(1)?;
    c.ues(2)?;
    if !c.flag()? {
        c.u(1)?;
    }
    c.u(1)?;
    if c.flag()? {
        c.ues(4)?;
    }
    let vui = c.read(1)? != 0;
    c.put(1, 1);
    if vui {
        c.vui_head()?;
        if c.flag()? {
            c.ues(2)?;
        }
        if c.flag()? {
            c.u(32)?;
            c.u(32)?;
            c.u(1)?;
        }
        let mut hrd = false;
        for _ in 0..2 {
            if c.flag()? {
                hrd = true;
                let n = c.ue()?;
                c.u(8)?;
                for _ in 0..=n.min(31) {
                    c.ues(2)?;
                    c.u(1)?;
                }
                c.u(20)?;
            }
        }
        if hrd {
            c.u(1)?;
        }
        c.u(1)?;
    } else {
        c.put(0, 2);
        c.signal();
        // No chroma places, timing, HRD parameters, picture structure.
        c.put(0, 5);
    }
    // bitstream_restriction: no pictures reordered.
    c.put(1, 1);
    c.put(1, 1);
    for v in [0, 0, 15, 15, 0, references.max(1)] {
        c.put_ue(v);
    }
    c.at = c.bits.len();
    Some((c.finish(&nal[..1]), format!("avc1.{profile:02X}{compat:02X}{level:02X}")))
}

fn hevc_sps(nal: &[u8], full_range: bool) -> Option<(Vec<u8>, String)> {
    let mut c = Copy::new(nal, 2, full_range)?;
    c.u(4)?;
    let layers = c.u(3)? as usize;
    c.u(1)?;
    let codec = profile_tier_level(&mut c, layers)?;
    c.ue()?;
    if c.ue()? == 3 {
        c.u(1)?;
    }
    c.ues(2)?;
    if c.flag()? {
        c.ues(4)?;
    }
    c.ues(2)?;
    let poc_bits = c.ue()? as usize + 4;
    let all = c.flag()?;
    for _ in if all { 0 } else { layers }..=layers {
        c.ue()?;
        c.read_ue()?;
        c.put_ue(0); // sps_max_num_reorder_pics
        c.ue()?;
    }
    c.ues(6)?;
    if c.flag()? && c.flag()? {
        scaling_lists(&mut c)?;
    }
    c.u(2)?;
    if c.flag()? {
        c.u(8)?;
        c.ues(2)?;
        c.u(1)?;
    }
    let n = c.ue()?.min(64) as usize;
    let mut sets: Vec<Vec<i32>> = Vec::with_capacity(n);
    for i in 0..n {
        let set = reference_set(&mut c, i.checked_sub(1).map(|p| sets[p].clone()))?;
        sets.push(set);
    }
    if c.flag()? {
        for _ in 0..c.ue()?.min(32) {
            c.u(poc_bits)?;
            c.u(1)?;
        }
    }
    c.u(2)?;
    let vui = c.read(1)? != 0;
    c.put(1, 1);
    if vui {
        c.vui_head()?;
    } else {
        c.put(0, 2);
        c.signal();
        // No chroma places, neutral chroma, fields (2), display window, timing, restrictions.
        c.put(0, 7);
    }
    Some((c.finish(&nal[..2]), codec))
}

fn profile_tier_level(c: &mut Copy, layers: usize) -> Option<String> {
    let (space, tier, profile) = (c.u(2)?, c.u(1)?, c.u(5)?);
    let compat = c.u(32)?;
    let constraints: Vec<u32> = (0..6).map(|_| c.u(8)).collect::<Option<_>>()?;
    let level = c.u(8)?;
    let present: Vec<(bool, bool)> = (0..layers).map(|_| Some((c.flag()?, c.flag()?))).collect::<Option<_>>()?;
    if layers > 0 {
        c.u(2 * (8 - layers))?;
    }
    for (profile, level) in present {
        for _ in 0..if profile { 11 } else { 0 } {
            c.u(8)?;
        }
        if level {
            c.u(8)?;
        }
    }
    let space = ["", "A", "B", "C"][space as usize];
    let mut s = format!("hev1.{space}{profile}.{:X}.{}{level}", compat.reverse_bits(), if tier != 0 { 'H' } else { 'L' });
    let used = constraints.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    for b in &constraints[..used] {
        s += &format!(".{b:X}");
    }
    Some(s)
}

fn scaling_lists(c: &mut Copy) -> Option<()> {
    for size in 0..4 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            if !c.flag()? {
                c.ue()?;
            } else {
                c.ues(if size > 1 { 1 } else { 0 } + 64.min(1 << (4 + (size << 1))))?;
            }
        }
    }
    Some(())
}

/// st_ref_pic_set: its pictures' distances (`before`: the set before it, for one told as changes to
/// that), past ones nearest first, then the ones to come.
fn reference_set(c: &mut Copy, before: Option<Vec<i32>>) -> Option<Vec<i32>> {
    if let Some(before) = before {
        if c.flag()? {
            let sign = c.u(1)?;
            let delta = (c.ue()? as i32 + 1) * if sign != 0 { -1 } else { 1 };
            let mut set = Vec::new();
            for i in 0..=before.len() {
                if c.flag()? || c.flag()? {
                    set.push(before.get(i).copied().unwrap_or(0) + delta);
                }
            }
            set.retain(|&d| d != 0);
            set.sort_by_key(|&d| (d > 0, d.abs()));
            return Some(set);
        }
    }
    let (past, future) = (c.ue()?, c.ue()?);
    if past + future > 16 {
        return None;
    }
    let mut set = Vec::new();
    for (n, sign) in [(past, -1), (future, 1)] {
        let mut at = 0;
        for _ in 0..n {
            at += sign * (c.ue()? as i32 + 1);
            c.u(1)?;
            set.push(at);
        }
    }
    Some(set)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn au(nals: &[&str]) -> Vec<u8> {
        nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], &hex(n)].concat()).collect()
    }

    /// The beginnings of real key frames (VideoToolbox; x264): their parameter sets, a slice.
    pub fn hevc() -> Vec<u8> {
        au(&[
            "40010c01ffff016000000300b0000003000003009c170240",
            "420101016000000300b0000003000003009ca0050201816205ee45914bff2e7f13fa9a8101008040",
            "4401c072f05324",
            "2801af06a305422c9472ccc6ac84c4dfd3cd3349",
        ])
    }

    fn h264() -> [Vec<u8>; 2] {
        [
            au(&["27640029ac5680a031a6a040402040", "28ee3cb0", "25b82000d7ffecffc255ff028ef5babfd5147e25"]),
            au(&["6764001facb605018d3502020140000003004000001e23c60cb8", "68eac04b2c8b", "65888408fffeee82be0535f185fc23945ac7383d"]),
        ]
    }

    #[test]
    fn says_what_the_browser_has_to_do() {
        let [vt, x264] = h264();
        for (au, h, name) in [(hevc(), true, "hev1.1.6.L156.B0"), (vt, false, "avc1.640029"), (x264, false, "avc1.64001F")] {
            let (full, codec) = prepare(&au, h, true).unwrap();
            assert_eq!(codec, name);
            let (limited, _) = prepare(&au, h, false).unwrap();
            let different: u32 = full.iter().zip(&limited).map(|(a, b)| (a ^ b).count_ones()).sum();
            assert_eq!((full.len(), different), (limited.len(), 1), "{name}: only the range");
            // Nothing is left to change, and it can be read again.
            assert_eq!(prepare(&full, h, true).unwrap().0, full, "{name}");
            assert_eq!(prepare(&full, h, false).unwrap().0, limited, "{name}");
            // The slice is the same.
            assert_eq!(full[full.len() - 20..], au[au.len() - 20..]);
        }
    }

    #[test]
    fn needs_parameter_sets() {
        assert_eq!(prepare(&au(&["2801af06a305"]), true, false), None);
        assert_eq!(prepare(&au(&["4201"]), true, false), None);
        assert_eq!(prepare(&au(&["276400"]), false, false), None);
        assert_eq!(prepare(b"", false, false), None);
    }
}
