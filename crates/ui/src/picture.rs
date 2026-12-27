//! The privacy screen's picture as the desktop viewers save it: small enough to go over the
//! session's control connection without holding up the input behind it (it is sent there each
//! time the privacy screen goes on with a new picture). The phones do the same in their own code.

use image::metadata::Orientation;
use image::ImageDecoder;
use std::borrow::Cow;
use std::io::Cursor;
use std::path::Path;
use uulan_core::config;
use uulan_core::srgb::ToSrgb;

/// Longer side of the picture: the host's screens are 4K at most.
const MAX_SIDE: u32 = 3840;
/// A picture up to this size (and MAX_SIDE), in sRGB, is kept as it is, else it becomes a JPEG.
const KEEP_BYTES: usize = 4 << 20;
const JPEG_QUALITY: u8 = 88;

/// Uses the picture at `path` for the privacy screen: checked, scaled down to MAX_SIDE and made a
/// JPEG if it is big, saved where the viewer sends it from. Blocks (a large picture takes a
/// second or so): not on a UI thread. The error is for the user.
pub fn set_privacy_image_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("读不了 {}：{e}", path.display()))?;
    if meta.len() > config::PRIVACY_IMAGE_MAX {
        return Err("图片太大了（超过 64 MB）".into());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("读不了 {}：{e}", path.display()))?;
    if config::picture_kind(&bytes).is_none() {
        return Err("这不是能用的图片：请选 PNG、JPEG、BMP、GIF 或 TIFF".into());
    }
    let small = shrink(&bytes)?;
    config::set_privacy_image_bytes(Some(&small))
}

fn shrink(bytes: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    let unreadable = |e: image::ImageError| format!("读不出这张图片（{e}）：请换一张");
    let mut dec = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("读不出这张图片（{e}）：请换一张"))?
        .into_decoder()
        .map_err(unreadable)?;
    let (w, h) = dec.dimensions();
    // A Windows host shows the values as they are, on an sRGB screen. A phone's photos are often in
    // Display P3 and came out pale.
    let to_srgb = dec.icc_profile().ok().flatten().and_then(|p| ToSrgb::new(&p, false));
    if bytes.len() <= KEEP_BYTES && w.max(h) <= MAX_SIDE && to_srgb.is_none() {
        return Ok(Cow::Borrowed(bytes));
    }
    // How the camera was held: the JPEG made here doesn't say.
    let held = dec.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec).map_err(unreadable)?;
    if w.max(h) > MAX_SIDE {
        img = img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle);
    }
    img.apply_orientation(held);
    // JPEG has no transparency: transparent parts over black, as the hosts show them.
    let mut rgba = img.into_rgba8();
    if let Some(px) = to_srgb.and_then(|t| t.convert(&rgba)) {
        rgba.copy_from_slice(&px);
    }
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (d, s) in rgb.pixels_mut().zip(rgba.pixels()) {
        let a = s[3] as u16;
        *d = image::Rgb([0, 1, 2].map(|i| ((s[i] as u16 * a + 127) / 255) as u8));
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&rgb)
        .map_err(|e| format!("转换图片失败：{e}"))?;
    Ok(Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 200, 128]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn small_pictures_stay_as_they_are() {
        let b = png(64, 32);
        assert!(matches!(shrink(&b).unwrap(), Cow::Borrowed(_)));
    }

    #[test]
    fn large_pictures_become_a_4k_jpeg() {
        let b = png(5000, 1000);
        let out = shrink(&b).unwrap();
        assert_eq!(config::picture_kind(&out), Some("jpeg"));
        let (w, h) = image::ImageReader::new(Cursor::new(&out[..])).with_guessed_format().unwrap().into_dimensions().unwrap();
        assert_eq!((w, h), (3840, 768));
    }

    #[test]
    fn a_photo_in_display_p3_becomes_srgb() {
        // Pure sRGB red over black, as a camera that writes Display P3 has it, held upright (its
        // pictures lie on their left side: orientation 6).
        let img = image::RgbImage::from_fn(64, 48, |x, _| image::Rgb(if x < 32 { [234, 51, 35] } else { [0; 3] }));
        let mut photo = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut photo, 95);
        image::ImageEncoder::set_icc_profile(&mut enc, moxcms::ColorProfile::new_display_p3().encode().unwrap()).unwrap();
        let exif = [&b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0"[..], &[0; 4]].concat();
        image::ImageEncoder::set_exif_metadata(&mut enc, exif).unwrap();
        enc.encode_image(&img).unwrap();
        let out = image::load_from_memory(&shrink(&photo).unwrap()).unwrap().into_rgb8();
        assert_eq!(out.dimensions(), (48, 64));
        for (y, want) in [(16, [255, 0, 0]), (48, [0; 3])] {
            let got = out.get_pixel(24, y).0;
            assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 6), "{y}: {got:?}");
        }
    }

    #[test]
    fn garbage_is_refused() {
        assert!(shrink(b"\x89PNG not really").is_err());
    }
}
