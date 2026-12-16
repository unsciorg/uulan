//! Watches the Windows cursor and sends its shape to the viewer, which draws it locally
//! at hardware-cursor latency (Desktop Duplication frames don't contain the cursor). When the
//! viewer asks for the cursor in the video instead, capture.rs draws `render`'s image itself.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) struct Shape {
    pub w: u32,
    pub h: u32,
    pub hot: (u32, u32),
    /// Straight-alpha BGRA, top-down.
    pub bgra: Vec<u8>,
}

/// `scale` holds the f32 bits of stream pixels per desktop pixel. `send(type, payload)`.
pub fn run(stop: &AtomicBool, scale: &AtomicU32, send: impl Fn(u8, Vec<u8>)) {
    let mut last_key = (usize::MAX, 0u32);
    let mut last_id = 0u32;
    let mut sent = HashSet::new();
    while !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(30));
        super::desktop::follow_every(Duration::from_millis(500));
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if unsafe { GetCursorInfo(&mut ci) }.is_err() {
            super::desktop::follow();
            continue;
        }
        let shown = super::mouse::visible(&ci);
        let s = scale.load(Relaxed);
        let key = (shown.map_or(0, |h| h.0 as usize), s);
        if key == last_key {
            continue;
        }
        last_key = key;
        let shape = shown.and_then(|h| unsafe { super::mouse::render(h, f32::from_bits(s)) });
        // Nothing to show (an app hid the pointer): a transparent picture.
        let shape = shape.unwrap_or(Shape { w: 8, h: 8, hot: (0, 0), bgra: vec![0; 8 * 8 * 4] });
        // FNV-1a over pixels + geometry, like the Mac host.
        let mut hash: u32 = 2_166_136_261;
        let mut mix = |b: u8| hash = (hash ^ b as u32).wrapping_mul(16_777_619);
        shape.bgra.iter().for_each(|&b| mix(b));
        for v in [shape.w, shape.h, shape.hot.0, shape.hot.1] {
            mix(v as u8);
            mix((v >> 8) as u8);
        }
        let id = hash.max(1);
        if id == last_id {
            continue;
        }
        last_id = id;
        let mut w = crate::proto::Writer::with_capacity(16 + shape.bgra.len());
        w.u32(id);
        if !sent.insert(id) {
            send(crate::proto::T_CURSOR_SET, w.0);
            continue;
        }
        w.u16(shape.hot.0 as u16).u16(shape.hot.1 as u16).u16(shape.w as u16).u16(shape.h as u16).bytes(&shape.bgra);
        send(crate::proto::T_CURSOR_SHAPE, w.0);
    }
}

unsafe fn bitmap_size(b: HBITMAP) -> Option<(i32, i32)> {
    if b.is_invalid() {
        return None;
    }
    let mut bm = BITMAP::default();
    let n = GetObjectW(b, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
    (n != 0).then_some((bm.bmWidth, bm.bmHeight))
}

/// Draws the cursor on black and on white; the difference gives the alpha, which also
/// handles monochrome and inverting cursors.
pub(super) unsafe fn render(h: HCURSOR, scale: f32) -> Option<Shape> {
    let mut ii = ICONINFO::default();
    GetIconInfo(HICON(h.0), &mut ii).ok()?;
    let size = bitmap_size(ii.hbmColor).or_else(|| bitmap_size(ii.hbmMask).map(|(w, h)| (w, h / 2)));
    if !ii.hbmColor.is_invalid() {
        let _ = DeleteObject(ii.hbmColor);
    }
    if !ii.hbmMask.is_invalid() {
        let _ = DeleteObject(ii.hbmMask);
    }
    let (sw, sh) = size?;
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.05 { scale } else { 1.0 };
    let tw = ((sw as f32 * scale).round() as u32).clamp(8, 128);
    let th = ((sh as f32 * scale).round() as u32).clamp(8, 128);
    let black = draw(h, tw, th, 0x00)?;
    let white = draw(h, tw, th, 0xFF)?;
    let n = (tw * th) as usize;
    let mut out = vec![0u8; n * 4];
    let mut invert = vec![false; n];
    for i in 0..n {
        let (b, w) = (&black[i * 4..i * 4 + 4], &white[i * 4..i * 4 + 4]);
        if b[1] > 128 && w[1] < 128 {
            // Inverting pixel: draw it black (outlined in white below) so it shows everywhere.
            invert[i] = true;
            out[i * 4 + 3] = 255;
            continue;
        }
        let a = 255 - (w[1] as i32 - b[1] as i32).clamp(0, 255);
        if a == 0 {
            continue;
        }
        for c in 0..3 {
            out[i * 4 + c] = ((b[c] as i32 * 255 / a).min(255)) as u8;
        }
        out[i * 4 + 3] = a as u8;
    }
    if invert.iter().any(|&v| v) {
        let (w, hh) = (tw as i32, th as i32);
        for y in 0..hh {
            for x in 0..w {
                let i = (y * w + x) as usize;
                if out[i * 4 + 3] != 0 {
                    continue;
                }
                let near = (-1..=1).any(|dy| {
                    (-1..=1).any(|dx| {
                        let (nx, ny) = (x + dx, y + dy);
                        nx >= 0 && ny >= 0 && nx < w && ny < hh && invert[(ny * w + nx) as usize]
                    })
                });
                if near {
                    out[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
    }
    let hot = (
        (ii.xHotspot as f32 * tw as f32 / sw as f32) as u32,
        (ii.yHotspot as f32 * th as f32 / sh as f32) as u32,
    );
    Some(Shape { w: tw, h: th, hot: (hot.0.min(tw - 1), hot.1.min(th - 1)), bgra: out })
}

unsafe fn draw(h: HCURSOR, w: u32, hh: u32, bg: u8) -> Option<Vec<u8>> {
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(hh as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let out = match CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(dib) if !bits.is_null() => {
            let old = SelectObject(dc, dib);
            let len = (w * hh * 4) as usize;
            std::ptr::write_bytes(bits as *mut u8, bg, len);
            let ok = DrawIconEx(dc, 0, 0, HICON(h.0), w as i32, hh as i32, 0, None, DI_NORMAL).is_ok();
            let _ = GdiFlush();
            let v = ok.then(|| std::slice::from_raw_parts(bits as *const u8, len).to_vec());
            SelectObject(dc, old);
            let _ = DeleteObject(dib);
            v
        }
        _ => None,
    };
    let _ = DeleteDC(dc);
    out
}
