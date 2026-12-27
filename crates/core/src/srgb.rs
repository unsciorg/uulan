//! Pictures with colours other than sRGB's. A Mac's screenshots hold the values of its own display,
//! a phone's photos often those of Display P3, with a profile (ICC) beside them that says so. A
//! Windows bitmap has no profile and many programs there ignore a PNG's: on a wide-gamut display a
//! pure red was pasted as (232, 58, 30). So such pictures are turned into sRGB before they get there.

use moxcms::{ColorProfile, DataColorSpace, Layout, Transform8BitExecutor, TransformOptions};
use std::sync::Arc;

/// Larger pictures are left as they are (client/src/win/clipboard.rs takes no larger one either).
const MAX_PIXELS: u64 = 120_000_000;

/// From the colours of a profile to sRGB.
pub struct ToSrgb {
    transform: Arc<Transform8BitExecutor>,
    /// Bytes of a pixel that comes in.
    bytes: usize,
}

impl ToSrgb {
    /// `icc`: the profile of a colour picture, or of a `grey` one. None when there is nothing to do:
    /// it is sRGB's (or as good as), or it can't be used.
    pub fn new(icc: &[u8], grey: bool) -> Option<ToSrgb> {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        let (space, layout, bytes) =
            if grey { (DataColorSpace::Gray, Layout::GrayAlpha, 2) } else { (DataColorSpace::Rgb, Layout::Rgba, 4) };
        if profile.color_space != space {
            return None;
        }
        let transform = profile.create_transform_8bit(layout, &ColorProfile::new_srgb(), Layout::Rgba, TransformOptions::default()).ok()?;
        let to = ToSrgb { transform, bytes };
        if !grey {
            let some = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [128, 128, 128, 255], [40, 80, 200, 255]].concat();
            if to.convert(&some)?.iter().zip(&some).all(|(a, b)| a.abs_diff(*b) <= 1) {
                return None;
            }
        }
        Some(to)
    }

    /// Pixels of R, G, B and A (of a grey picture: grey and A), a byte each, as R, G, B and A.
    pub fn convert(&self, px: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0; px.len() / self.bytes * 4];
        self.transform.transform(px, &mut out).ok()?;
        Some(out)
    }
}

/// A PNG with its colours as sRGB. One without a profile, or with sRGB's: as it came.
pub fn as_srgb(file: Vec<u8>) -> Vec<u8> {
    let Some(p) = pixels(&file) else { return file };
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, p.w, p.h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    // Not `Compression::Fast`: twice the size, and Windows then takes half as long again to read it,
    // on the thread of the window.
    enc.set_deflate_compression(png::DeflateCompression::Level(1));
    enc.set_filter(png::Filter::Up);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    // 144 dpi on a Retina display: Word pastes it as big as it was there.
    enc.set_pixel_dims(p.dpi);
    let done = enc.write_header().and_then(|mut w| {
        w.write_image_data(&p.rgba)?;
        w.finish()
    });
    match done {
        Ok(()) => out,
        Err(_) => file,
    }
}

pub(crate) struct Pixels {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    dpi: Option<png::PixelDimensions>,
}

/// A PNG's pixels as sRGB, if they are in other colours.
pub(crate) fn pixels(file: &[u8]) -> Option<Pixels> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(file));
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut dec = dec.read_info().ok()?;
    let ((w, h), dpi) = (dec.info().size(), dec.info().pixel_dims);
    let grey = dec.output_color_type().0 == png::ColorType::GrayscaleAlpha;
    let to = ToSrgb::new(dec.info().icc_profile.as_deref()?, grey)?;
    if w as u64 * h as u64 > MAX_PIXELS {
        return None;
    }
    let mut px = vec![0; dec.output_buffer_size()?];
    dec.next_frame(&mut px).ok()?;
    Some(Pixels { w, h, rgba: to.convert(&px)?, dpi })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip_watch::{Decoder, Pictures};
    use crate::wetype::{LastPicture, Seen};

    /// sRGB colours, and the values they have on a Display P3 screen (as macOS writes them).
    const SRGB: [[u8; 4]; 6] =
        [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [128, 128, 128, 255], [255, 255, 255, 0], [220, 50, 40, 128]];
    const P3: [[u8; 4]; 6] =
        [[234, 51, 35, 255], [117, 251, 76, 255], [0, 0, 245, 255], [128, 128, 128, 255], [255, 255, 255, 0], [204, 65, 51, 128]];
    const DPI: png::PixelDimensions = png::PixelDimensions { xppu: 5669, yppu: 5669, unit: png::Unit::Meter };

    /// A square of 48 pixels in stripes of `colours`.
    fn picture<const N: usize>(colours: &[[u8; N]], kind: png::ColorType, profile: Option<&ColorProfile>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut info = png::Info::with_size(48, 48);
        info.color_type = kind;
        info.bit_depth = png::BitDepth::Eight;
        info.icc_profile = profile.map(|p| p.encode().unwrap().into());
        info.pixel_dims = Some(DPI);
        let px: Vec<u8> = (0..48 * 48).flat_map(|i| colours[i % 48 * colours.len() / 48]).collect();
        png::Encoder::with_info(&mut out, info).unwrap().write_header().unwrap().write_image_data(&px).unwrap();
        out
    }

    fn screenshot() -> Vec<u8> {
        picture(&P3, png::ColorType::Rgba, Some(&ColorProfile::new_display_p3()))
    }

    fn read(file: &[u8]) -> (png::Info<'static>, Vec<u8>) {
        let mut r = png::Decoder::new(std::io::Cursor::new(file)).read_info().unwrap();
        let mut px = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut px).unwrap();
        (r.info().clone(), px)
    }

    #[test]
    fn a_macs_screenshot_comes_out_as_srgb() {
        let (info, px) = read(&as_srgb(screenshot()));
        assert_eq!((info.size(), info.pixel_dims.map(|d| (d.xppu, d.yppu))), ((48, 48), Some((DPI.xppu, DPI.yppu))));
        assert!(info.icc_profile.is_none() && info.srgb.is_some());
        for (i, want) in SRGB.iter().enumerate() {
            let got = &px[(24 * 48 + i * 8 + 4) * 4..][..4];
            assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(*b) <= 3), "{want:?} came out as {got:?}");
            assert_eq!(got[3], want[3], "as transparent as it was");
        }
        // A grey one with a grey profile: 128 with a gamma of 1.8 is 146 in sRGB.
        let (_, px) = read(&as_srgb(picture(&[[128]], png::ColorType::Grayscale, Some(&ColorProfile::new_gray_with_gamma(1.8)))));
        assert!(px[..3].iter().all(|v| v.abs_diff(146) <= 1) && px[3] == 255, "{:?}", &px[..4]);
    }

    #[test]
    fn other_pictures_stay_as_they_are() {
        let srgb = ColorProfile::new_srgb();
        let mut cut = screenshot();
        cut.truncate(cut.len() / 2);
        for p in [
            picture(&SRGB, png::ColorType::Rgba, None),
            picture(&SRGB, png::ColorType::Rgba, Some(&srgb)),
            // A profile that is for another kind of picture.
            picture(&SRGB, png::ColorType::Rgba, Some(&ColorProfile::new_gray_with_gamma(1.8))),
            cut,
            b"no picture".to_vec(),
        ] {
            assert_eq!(as_srgb(p.clone()), p);
        }
    }

    /// 微信输入法 gives a Mac's own screenshot back with either values, and without the profile.
    #[test]
    fn a_screenshot_is_known_by_either_values() {
        let shot = screenshot();
        for (n, file) in [picture(&P3, png::ColorType::Rgba, None), as_srgb(shot.clone())].iter().enumerate() {
            let mut last = LastPicture::default();
            last.copied(&shot);
            assert!(last.seen(file, |b| Decoder.looks(b)) == Seen::Again(Some(shot.clone())), "file {n}");
        }
    }

    #[test]
    fn a_photo_keeps_its_profile() {
        let profile = ColorProfile::new_display_p3().encode().unwrap();
        let mut jpeg = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new(&mut jpeg);
        image::ImageEncoder::set_icc_profile(&mut enc, profile.clone()).unwrap();
        enc.encode(&[200; 16 * 16 * 3], 16, 16, image::ExtendedColorType::Rgb8).unwrap();
        assert_eq!(read(&Decoder.png(&jpeg).unwrap()).0.icc_profile.as_deref(), Some(&profile[..]));
    }
}
