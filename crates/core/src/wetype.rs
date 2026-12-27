//! 微信输入法 (WeType) keeps the clipboards of a person's devices the same too, and turns pictures
//! into files on the way: a picture synced by uulan went back through it to the computer it was
//! copied on, replacing it there with a PNG in WeType's cache folder (gone again a few minutes
//! later), which uulan then synced as a copied file. Nothing marks what it shouldn't take: it
//! ignores `ExcludeClipboardContentFromMonitorProcessing` and the like.
//!
//! So a single picture out of that folder is told from a copied file here. The one just copied or
//! synced: not announced, and the picture is put back on the clipboard. (WeType doesn't sync the
//! same picture twice in a row, so that settles.) Another one, say from the person's phone, is
//! synced as a picture. Every platform asks crate::clip_watch, which uses this.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Its cache folders, below a folder `WeType`: on Windows (AppData\LocalLow\Tencent\WeType) and
/// on a Mac (Library/Caches/WeType).
const FOLDERS: [&str; 2] = ["ClipboardTmp", "dsclp"];
const TYPES: [&str; 7] = ["png", "jpg", "jpeg", "bmp", "gif", "tif", "tiff"];

/// The picture WeType put on the clipboard as a file, if that is what the copied files are.
pub fn picture_file(paths: &[PathBuf]) -> Option<&Path> {
    let [p] = paths else { return None };
    let named = |d: &Path, n: &str| d.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(n));
    let dir = p.parent()?;
    let ours = FOLDERS.iter().any(|f| named(dir, f)) && named(dir.parent()?, "WeType");
    let ext = p.extension()?.to_string_lossy().to_ascii_lowercase();
    (ours && TYPES.contains(&ext.as_str())).then_some(p.as_path())
}

const GRID: usize = 16;

/// What a picture looks like, coarsely: WeType encodes it anew (so the bytes differ), and may
/// drop its transparency or colour profile.
#[derive(Clone, PartialEq, Debug)]
pub struct Look {
    size: (u32, u32),
    cells: Vec<[u8; 3]>,
}

impl Look {
    /// `px`: rows of 4-byte pixels without gaps, `w` × `h`.
    pub fn new(w: u32, h: u32, px: &[u8]) -> Option<Look> {
        let (wu, hu) = (w as usize, h as usize);
        if wu == 0 || hu == 0 || px.len() < wu * hu * 4 {
            return None;
        }
        let mut sum = vec![[0u64; 4]; GRID * GRID];
        for (y, row) in px.chunks_exact(wu * 4).take(hu).enumerate() {
            let cy = y * GRID / hu * GRID;
            for (x, p) in row.chunks_exact(4).enumerate() {
                let s = &mut sum[cy + x * GRID / wu];
                for c in 0..3 {
                    s[c] += p[c] as u64;
                }
                s[3] += 1;
            }
        }
        let cells = sum.iter().map(|s| std::array::from_fn(|c| (s[c] / s[3].max(1)) as u8)).collect();
        Some(Look { size: (w, h), cells })
    }

    pub fn same(&self, o: &Look) -> bool {
        let off = || self.cells.iter().flatten().zip(o.cells.iter().flatten()).map(|(a, b)| a.abs_diff(*b) as usize);
        self.size == o.size && off().sum::<usize>() <= 8 * self.cells.len() * 3 && off().all(|d| d <= 48)
    }
}

/// The last picture that was copied here or came from the other side.
#[derive(Default)]
pub struct LastPicture(Option<Last>);

struct Last {
    png: Vec<u8>,
    at: Instant,
    /// Nothing else was copied since.
    current: bool,
    put_back: u32,
}

#[derive(PartialEq, Debug)]
pub enum Seen {
    /// The picture we have already: nothing to announce; with a PNG, to be put back.
    Again(Option<Vec<u8>>),
    New,
}

/// Should WeType answer every time after all: let it have its way.
const PUT_BACK_MAX: u32 = 3;
/// How late WeType may come with a picture after something else was copied.
const LATE: Duration = Duration::from_secs(30);

impl LastPicture {
    pub fn copied(&mut self, png: &[u8]) {
        self.0 = Some(Last { png: png.to_vec(), at: Instant::now(), current: true, put_back: 0 });
    }

    /// Text or files were copied, here or on the other side.
    pub fn other_copied(&mut self) {
        if let Some(l) = &mut self.0 {
            l.current = false;
        }
    }

    /// WeType put `file` (the contents of picture_file) on the clipboard.
    /// `looks`: what a picture file looks like (crate::clip_watch::Pictures).
    pub fn seen(&mut self, file: &[u8], looks: impl Fn(&[u8]) -> Vec<Look>) -> Seen {
        let Some(l) = &mut self.0 else { return Seen::New };
        if !l.current && l.at.elapsed() > LATE {
            return Seen::New;
        }
        let same = l.png == file || {
            let theirs = looks(file);
            looks(&l.png).iter().any(|a| theirs.iter().any(|b| a.same(b)))
        };
        if !same {
            return Seen::New;
        }
        if !l.current || l.put_back >= PUT_BACK_MAX {
            return Seen::Again(None);
        }
        l.put_back += 1;
        Seen::Again(Some(l.png.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_folders() {
        let f = |p: &str| picture_file(&[PathBuf::from(p)]).is_some();
        assert!(f("/Users/a/Library/Caches/WeType/dsclp/1797086459104.png"));
        assert!(f("/x/Tencent/WeType/ClipboardTmp/1797086417626_d.PNG"));
        assert!(!f("/Users/a/Library/Caches/WeType/dsclp/notes.pdf"));
        assert!(!f("/Users/a/Pictures/dsclp/1.png"));
        assert!(!f("/Users/a/WeType/1.png"));
        let two = ["/c/WeType/dsclp/1.png", "/c/WeType/dsclp/2.png"].map(PathBuf::from);
        assert!(picture_file(&two).is_none() && picture_file(&[]).is_none());
    }

    /// A "picture": its width, height and grey level, 4 × 4 bytes in the order of `Look::new`.
    fn look(b: &[u8]) -> Option<Look> {
        let (w, h) = (b[0] as u32, b[1] as u32);
        let px: Vec<u8> = (0..w * h).flat_map(|i| [b[2], (i % 7) as u8, b[2], b[3]]).collect();
        Look::new(w, h, &px)
    }

    fn looks(b: &[u8]) -> Vec<Look> {
        look(b).into_iter().collect()
    }

    #[test]
    fn same_looks() {
        let l = |b: [u8; 4]| look(&b).unwrap();
        assert!(l([40, 30, 100, 255]).same(&l([40, 30, 103, 0])), "another encoding, no transparency");
        assert!(!l([40, 30, 100, 255]).same(&l([40, 30, 160, 255])));
        assert!(!l([40, 30, 100, 255]).same(&l([41, 30, 100, 255])));
        assert!(l([3, 2, 9, 9]).same(&l([3, 2, 9, 9])), "smaller than the grid");
        assert!(Look::new(0, 5, &[]).is_none() && Look::new(2, 2, &[0; 15]).is_none());
    }

    #[test]
    fn put_back_but_not_for_ever() {
        let (a, a2, b) = ([40, 30, 100, 255], [40, 30, 101, 0], [40, 30, 200, 255]);
        let mut last = LastPicture::default();
        assert_eq!(last.seen(&a, looks), Seen::New);
        last.copied(&a);
        assert_eq!(last.seen(&b, looks), Seen::New, "another picture");
        for _ in 0..PUT_BACK_MAX {
            assert_eq!(last.seen(&a2, looks), Seen::Again(Some(a.to_vec())), "the copied one, not WeType's");
        }
        assert_eq!(last.seen(&a2, looks), Seen::Again(None));
        last.copied(&a);
        last.other_copied();
        assert_eq!(last.seen(&a, looks), Seen::Again(None), "late: neither synced nor put over the newer copy");
    }
}
