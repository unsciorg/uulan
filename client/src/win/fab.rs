//! The picture of the floating button (overlay.rs): a white rounded square with a soft shadow,
//! smooth at any scale, which GDI's shapes and window regions are not. Mac: ViewerChrome.swift.

use uulan_core::overlay::{FAB_BODY as BODY, FAB_LIP as LIP, FAB_MARGIN as MARGIN, FAB_SIZE as SIZE};

/// Logical px.
const RADIUS: f32 = 11.0;
const SHADOW: f32 = 0.34;
const RIM: f32 = 0.18;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    Idle,
    Hover,
    Press,
    /// Its menu is open.
    Menu,
}

/// Where the screen's edge is, seen from the button: the unit vector to it.
pub type Toward = (f32, f32);

fn mix(edge0: f32, edge1: f32, v: f32) -> f32 {
    let t = ((v - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Distance to a rounded box around 0 (negative inside).
fn round_box(x: f32, y: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let (qx, qy) = (x.abs() - hw + r, y.abs() - hh + r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// The two sliders of 控制中心: distance to the nearest stroke's middle line.
fn sliders(x: f32, y: f32) -> f32 {
    let one = |y: f32, knob: f32| {
        const R: f32 = 2.5;
        let ring = ((x - knob).hypot(y) - R).abs();
        // The line stops at the knob.
        let left = (x - x.clamp(-7.5, knob - R)).hypot(y);
        let right = (x - x.clamp(knob + R, 7.5)).hypot(y);
        ring.min(left).min(right)
    };
    one(y + 3.9, 2.6).min(one(y - 3.9, -2.6))
}

/// The part (`cx`, `cy`, `w`×`h`) of the button's window at `scale`, premultiplied BGRA.
/// `out`: 1 all of it shows (with its icon), 0 it is tucked away: what is left is a clean lip with
/// a grip, not half an icon.
pub fn paint(scale: f32, (cx, cy, w, h): (i32, i32, i32, i32), look: Look, out: f32, toward: Toward) -> Vec<u32> {
    let mut px = vec![0u32; (w.max(0) * h.max(0)) as usize];
    let (body, ink) = match look {
        Look::Idle => (255.0, [32.0, 33.0, 36.0]),
        Look::Hover => (244.0, [20.0, 20.0, 22.0]),
        Look::Press => (230.0, [20.0, 20.0, 22.0]),
        Look::Menu => (255.0, [0.0, 103.0, 192.0]),
    };
    let icon = mix(0.35, 0.95, out);
    let grip = mix(0.45, 0.0, out);
    // The grip lies in the middle of the lip, along the edge.
    let g = (toward.0 * (LIP - BODY) / 2.0, toward.1 * (LIP - BODY) / 2.0);
    let (gw, gh) = if toward.1 != 0.0 { (7.0, 1.25) } else { (1.25, 7.0) };
    // One device pixel in logical px: the width of every soft edge.
    let aa = 1.0 / scale;
    let cover = |d: f32| (0.5 - d / aa).clamp(0.0, 1.0);
    for y in 0..h {
        for x in 0..w {
            let (lx, ly) = (((x + cx) as f32 + 0.5) / scale - SIZE / 2.0, ((y + cy) as f32 + 0.5) / scale - SIZE / 2.0);
            let half = BODY / 2.0;
            let d = round_box(lx, ly, half, half, RADIUS);
            // Dark parts below the button: the shadow, falling a little, and a fine rim.
            let ds = round_box(lx, ly - 1.0, half, half, RADIUS);
            let fall = (1.0 - (ds / (MARGIN - 1.0)).clamp(0.0, 1.0)).powi(2);
            let rim = cover(d - aa) * RIM;
            let mut a = (SHADOW * fall).max(0.0);
            a += (1.0 - a) * rim;
            let mut c = [0.0f32; 3];
            let mut over = |rgb: [f32; 3], alpha: f32| {
                for (c, v) in c.iter_mut().zip(rgb) {
                    *c = v / 255.0 * alpha + *c * (1.0 - alpha);
                }
                a = alpha + a * (1.0 - alpha);
            };
            let inside = cover(d);
            if inside > 0.0 {
                over([body; 3], inside * 0.97);
                if icon > 0.0 {
                    over(ink, inside * icon * cover(sliders(lx, ly) - 0.75));
                }
                if grip > 0.0 {
                    over([150.0, 153.0, 160.0], inside * grip * cover(round_box(lx - g.0, ly - g.1, gw, gh, 1.25)));
                }
            }
            // The gap to the edge takes the mouse, too (clicks go through where alpha is 0): a
            // pointer pushed against the edge is on the button.
            let on = lx * toward.0 + ly * toward.1;
            let across = if toward.1 != 0.0 { lx.abs() } else { ly.abs() };
            if on > 0.0 && across <= half {
                a = a.max(1.0 / 255.0);
            }
            let b = |v: f32| (v * 255.0).round() as u32;
            px[(y * w + x) as usize] = b(a) << 24 | b(c[0].min(a)) << 16 | b(c[1].min(a)) << 8 | b(c[2].min(a));
        }
    }
    px
}
