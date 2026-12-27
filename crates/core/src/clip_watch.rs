//! What to do when this computer's clipboard changed, written once for every platform: the
//! platform reports what was copied (`Copy`) and does what it is told (`Do`). It keeps whether
//! files were announced last (to withdraw them) and the picture synced last, so a picture that
//! 微信输入法 turned into a file is put back rather than synced again (crate::wetype).
//!
//! The platform looks at its clipboard in its own order: files first; a picture before text where
//! the copying app said so (macOS) or after it (Windows); and writes what the other side copied
//! through `remote_*` so that is not news either.

use crate::wetype::{picture_file, LastPicture, Look, Seen};
use std::path::PathBuf;

/// Larger texts are not synced: a message is at most 1 MiB.
pub const MAX_TEXT: usize = 900 * 1024;
pub use crate::files::MAX_CLIP_IMAGE;

/// What is on the clipboard now.
#[derive(Debug)]
pub enum Copy {
    Files(Vec<PathBuf>),
    /// A picture, as PNG.
    Picture(Vec<u8>),
    Text(String),
    /// Something else, or nothing.
    Other,
}

#[derive(Debug, PartialEq)]
pub enum Do {
    Nothing,
    Text(String),
    Files(Vec<PathBuf>),
    /// Announce the picture (PNG).
    Picture(Vec<u8>),
    /// 微信输入法 made the picture just synced a file: put it back on the clipboard as this PNG.
    PutBack(Vec<u8>),
    /// What was announced before is no longer copied.
    Withdraw,
}

impl Do {
    /// For the log.
    pub fn label(&self) -> String {
        match self {
            Do::Nothing => "nothing".into(),
            Do::Text(t) => format!("text ({} bytes)", t.len()),
            Do::Files(f) => format!("{} files", f.len()),
            Do::Picture(p) => format!("picture ({} bytes)", p.len()),
            Do::PutBack(p) => format!("微信输入法 made the picture a file: put back ({} bytes)", p.len()),
            Do::Withdraw => "withdraw the files".into(),
        }
    }
}

/// How pictures are read: the `image` crate with the `pictures` feature, else bytes only.
pub trait Pictures {
    /// What a picture file looks like (`Look::new`): with its values as they are, and as sRGB when
    /// it has a colour profile. Another program may have kept either.
    fn looks(&self, file: &[u8]) -> Vec<Look>;
    /// A picture file as PNG.
    fn png(&self, file: &[u8]) -> Option<Vec<u8>>;
}

/// Without a decoder: only a PNG file, and only the same bytes, are recognised.
pub struct BytesOnly;

impl Pictures for BytesOnly {
    fn looks(&self, _: &[u8]) -> Vec<Look> {
        Vec::new()
    }
    fn png(&self, file: &[u8]) -> Option<Vec<u8>> {
        is_png(file).then(|| file.to_vec())
    }
}

fn is_png(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG")
}

#[cfg(feature = "pictures")]
pub struct Decoder;

#[cfg(feature = "pictures")]
impl Pictures for Decoder {
    fn looks(&self, file: &[u8]) -> Vec<Look> {
        let plain = image::load_from_memory(file).ok().map(|i| i.into_rgba8());
        let plain = plain.and_then(|i| Look::new(i.width(), i.height(), i.as_raw()));
        let srgb = crate::srgb::pixels(file).and_then(|p| Look::new(p.w, p.h, &p.rgba));
        plain.into_iter().chain(srgb).collect()
    }
    fn png(&self, file: &[u8]) -> Option<Vec<u8>> {
        use image::{ImageDecoder, ImageEncoder};
        if is_png(file) {
            return Some(file.to_vec());
        }
        let mut dec = image::ImageReader::new(std::io::Cursor::new(file)).with_guessed_format().ok()?.into_decoder().ok()?;
        // What its colours mean goes along (a CMYK picture is RGB by now).
        let profile = dec.icc_profile().ok().flatten().filter(|p| p.get(16..20) != Some(b"CMYK"));
        let img = image::DynamicImage::from_decoder(dec).ok()?;
        let mut out = Vec::new();
        let mut enc = image::codecs::png::PngEncoder::new(&mut out);
        if let Some(p) = profile {
            enc.set_icc_profile(p).ok()?;
        }
        img.write_with_encoder(enc).ok()?;
        Some(out)
    }
}

/// The decoder this build has.
pub fn pictures() -> Box<dyn Pictures + Send> {
    #[cfg(feature = "pictures")]
    return Box::new(Decoder);
    #[cfg(not(feature = "pictures"))]
    Box::new(BytesOnly)
}

pub struct ClipWatch {
    /// Files and pictures copied here are announced (the other side supports it).
    files: bool,
    announced: bool,
    last: LastPicture,
    pictures: Box<dyn Pictures + Send>,
}

impl ClipWatch {
    pub fn new(files: bool) -> ClipWatch {
        ClipWatch::with(files, pictures())
    }

    pub fn with(files: bool, pictures: Box<dyn Pictures + Send>) -> ClipWatch {
        ClipWatch { files, announced: false, last: LastPicture::default(), pictures }
    }

    pub fn files(&self) -> bool {
        self.files
    }

    /// Files or a picture copied here were announced last (not yet withdrawn).
    pub fn announced(&self) -> bool {
        self.announced
    }

    /// Files are announced from now on (or not): known once connected.
    pub fn set_files(&mut self, on: bool) {
        self.files = on;
        if !on {
            self.announced = false;
        }
    }

    /// The clipboard changed here (not by us).
    pub fn changed(&mut self, copy: Copy) -> Do {
        match copy {
            Copy::Files(paths) if !paths.is_empty() => {
                if let Some(d) = self.wetype(&paths) {
                    return d;
                }
                self.last.other_copied();
                if self.files {
                    self.announced = true;
                    return Do::Files(paths);
                }
                self.withdraw()
            }
            Copy::Picture(png) if self.files && !png.is_empty() && png.len() as u64 <= MAX_CLIP_IMAGE => self.picture(png),
            Copy::Text(t) if !t.is_empty() && t.len() <= MAX_TEXT => {
                self.last.other_copied();
                self.announced = false;
                Do::Text(t)
            }
            _ => {
                self.last.other_copied();
                self.withdraw()
            }
        }
    }

    fn picture(&mut self, png: Vec<u8>) -> Do {
        self.last.copied(&png);
        // Announced like files: the other side drops what it offered before.
        self.announced = true;
        Do::Picture(png)
    }

    fn withdraw(&mut self) -> Do {
        match std::mem::take(&mut self.announced) {
            true => Do::Withdraw,
            false => Do::Nothing,
        }
    }

    /// The copied files are a picture 微信输入法 put there: what to do instead of announcing them.
    fn wetype(&mut self, paths: &[PathBuf]) -> Option<Do> {
        let p = picture_file(paths)?;
        let small = std::fs::metadata(p).is_ok_and(|m| m.len() > 0 && m.len() <= MAX_CLIP_IMAGE);
        let file = small.then(|| std::fs::read(p).ok()).flatten()?;
        let pics = &self.pictures;
        match self.last.seen(&file, |b| pics.looks(b)) {
            Seen::Again(Some(png)) => Some(Do::PutBack(png)),
            Seen::Again(None) => Some(Do::Nothing),
            Seen::New if self.files => {
                let png = self.pictures.png(&file).filter(|p| p.len() as u64 <= MAX_CLIP_IMAGE)?;
                Some(self.picture(png))
            }
            Seen::New => None,
        }
    }

    /// Text copied on the other side was put on the clipboard here.
    pub fn remote_text(&mut self) {
        self.last.other_copied();
        self.announced = false;
    }

    /// Files copied on the other side were offered here.
    pub fn remote_files(&mut self) {
        self.last.other_copied();
        self.announced = false;
    }

    /// The picture copied on the other side was put on the clipboard here.
    pub fn remote_picture(&mut self, png: &[u8]) {
        self.last.copied(png);
        self.announced = false;
    }

    /// The session is over (or starts again).
    pub fn reset(&mut self) {
        self.announced = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(n: u8) -> Vec<u8> {
        let mut v = b"\x89PNG....".to_vec();
        v.push(n);
        v
    }

    #[test]
    fn text_files_pictures_and_withdraw() {
        let mut w = ClipWatch::with(true, Box::new(BytesOnly));
        assert_eq!(w.changed(Copy::Text("hi".into())), Do::Text("hi".into()));
        assert_eq!(w.changed(Copy::Other), Do::Nothing, "nothing announced");
        let f = vec![PathBuf::from("/tmp/a.txt")];
        assert_eq!(w.changed(Copy::Files(f.clone())), Do::Files(f));
        assert_eq!(w.changed(Copy::Other), Do::Withdraw);
        assert_eq!(w.changed(Copy::Other), Do::Nothing);
        assert_eq!(w.changed(Copy::Picture(png(1))), Do::Picture(png(1)));
        assert_eq!(w.changed(Copy::Text("x".repeat(MAX_TEXT + 1))), Do::Withdraw, "too long: as if nothing");
        assert_eq!(w.changed(Copy::Text(String::new())), Do::Nothing);
        w.changed(Copy::Picture(png(1)));
        w.remote_text();
        assert_eq!(w.changed(Copy::Other), Do::Nothing, "the other side's copy replaced it");
    }

    #[test]
    fn without_files_nothing_but_text() {
        let mut w = ClipWatch::with(false, Box::new(BytesOnly));
        assert_eq!(w.changed(Copy::Files(vec![PathBuf::from("/tmp/a")])), Do::Nothing);
        assert_eq!(w.changed(Copy::Picture(png(1))), Do::Nothing);
        assert_eq!(w.changed(Copy::Text("t".into())), Do::Text("t".into()));
    }

    #[test]
    fn wetype_picture_put_back() {
        let dir = std::env::temp_dir().join(format!("uulan-clipwatch-{}", std::process::id())).join("WeType/dsclp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("1.png");
        let mut w = ClipWatch::with(true, Box::new(BytesOnly));
        w.remote_picture(&png(7));
        std::fs::write(&file, png(7)).unwrap();
        assert_eq!(w.changed(Copy::Files(vec![file.clone()])), Do::PutBack(png(7)), "synced from there: put back");
        std::fs::write(&file, png(8)).unwrap();
        assert_eq!(w.changed(Copy::Files(vec![file.clone()])), Do::Picture(png(8)), "another one: synced as a picture");
        let mut off = ClipWatch::with(false, Box::new(BytesOnly));
        assert_eq!(off.changed(Copy::Files(vec![file.clone()])), Do::Nothing);
        std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[cfg(feature = "pictures")]
    #[test]
    fn decoder_sees_a_new_encoding() {
        let mut img = image::RgbaImage::new(40, 30);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(x * 6) as u8, (y * 8) as u8, 90, 255]);
        }
        let enc = |f| {
            let mut c = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img.clone()).to_rgb8().write_to(&mut c, f).unwrap();
            c.into_inner()
        };
        let (png, bmp) = (enc(image::ImageFormat::Png), enc(image::ImageFormat::Bmp));
        let d = Decoder;
        assert!(d.looks(&png)[0].same(&d.looks(&bmp)[0]));
        assert!(is_png(&d.png(&bmp).unwrap()));
    }
}
