//! `uulan --decode-test FILE.h265 [--drop N,N...]`: decodes an HEVC Annex B file
//! (e.g. a `--headless --dump` of a real session) with Media Foundation's decoder and with the
//! built-in D3D11VA decoder, reads every picture back and compares them (hardware HEVC decoding is
//! bit-exact, so they must be identical), and prints the decode times. `--drop` leaves access
//! units out to check that the D3D11VA decoder notices the missing reference and recovers at the
//! next keyframe, like the viewer does after a lost frame.
//!
//! `uulan --decode-test FILE.h264 --size WxH`: an H.264 one with the decoder region updates use,
//! which has to give every access unit's picture at once; prints a checksum of the pictures.

use super::decoder::{Backend, Decoded, Decoder};
use super::hevc;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::time::Instant;
use windows::core::Interface;
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

/// Splits an HEVC Annex B stream into access units (a new one starts at the first AUD / parameter
/// set / prefix SEI / first slice segment after a slice of the current one).
pub(super) fn access_units(data: &[u8]) -> Vec<&[u8]> {
    split(data, |nal| {
        let t = (nal[0] >> 1) & 0x3f;
        let first_slice = t < 32 && nal.get(2).is_some_and(|b| b & 0x80 != 0);
        (t < 32, (32..=35).contains(&t) || t == 39 || first_slice)
    })
}

/// The same of an H.264 stream.
pub(super) fn access_units_h264(data: &[u8]) -> Vec<&[u8]> {
    split(data, |nal| {
        let t = nal[0] & 0x1f;
        let first_slice = (1..=5).contains(&t) && nal.get(1).is_some_and(|b| b & 0x80 != 0);
        ((1..=5).contains(&t), (6..=9).contains(&t) || first_slice)
    })
}

/// `kind`: of a NAL unit, whether it is a slice and whether it may open an access unit.
fn split(data: &[u8], kind: impl Fn(&[u8]) -> (bool, bool)) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let sc = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((sc, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    let (mut au_start, mut seen_vcl) = (0, false);
    for &(sc, p) in &starts {
        let (vcl, opens) = kind(&data[p..]);
        if seen_vcl && opens {
            out.push(&data[au_start..sc]);
            au_start = sc;
            seen_vcl = false;
        }
        seen_vcl |= vcl;
    }
    if au_start < data.len() {
        out.push(&data[au_start..]);
    }
    out
}

fn is_key(au: &[u8]) -> bool {
    hevc::nal_units(au).iter().any(|n| hevc::is_irap(hevc::nal_type(n)))
}

struct Gpu {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    query: ID3D11Query,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Gpu {
    unsafe fn new() -> Result<Self> {
        let (mut device, mut ctx) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .context("D3D11CreateDevice")?;
        let (device, ctx) = (device.unwrap(), ctx.unwrap());
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let mut query = None;
        device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query))?;
        Ok(Gpu { device, ctx, query: query.unwrap(), staging: None })
    }

    /// Waits until the GPU has finished everything submitted so far.
    unsafe fn finish(&self) {
        self.ctx.End(&self.query);
        self.ctx.Flush();
        loop {
            let mut done = BOOL(0);
            let _ = self.ctx.GetData(&self.query, Some(&mut done as *mut _ as *mut _), std::mem::size_of::<BOOL>() as u32, 0);
            if done.as_bool() {
                break;
            }
            std::hint::spin_loop();
        }
    }

    /// The picture's NV12 bytes (w x h luma rows, then w x h/2 chroma rows).
    unsafe fn read(&mut self, d: &Decoded, w: u32, h: u32) -> Result<Vec<u8>> {
        if self.staging.as_ref().map(|s| (s.1, s.2)) != Some((w, h)) {
            let td = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut t = None;
            self.device.CreateTexture2D(&td, None, Some(&mut t)).context("staging texture")?;
            self.staging = Some((t.unwrap(), w, h));
        }
        let st = &self.staging.as_ref().unwrap().0;
        let mut sd = D3D11_TEXTURE2D_DESC::default();
        d.texture.GetDesc(&mut sd);
        let sub = d.index * sd.MipLevels;
        let bx = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
        self.ctx.CopySubresourceRegion(st, 0, 0, 0, 0, &d.texture, sub, Some(&bx));
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m)).context("Map")?;
        let mut out = Vec::with_capacity((w * h * 3 / 2) as usize);
        let base = m.pData as *const u8;
        for y in 0..h {
            out.extend_from_slice(std::slice::from_raw_parts(base.add((y * m.RowPitch) as usize), w as usize));
        }
        let uv = base.add((h * m.RowPitch) as usize);
        for y in 0..h / 2 {
            out.extend_from_slice(std::slice::from_raw_parts(uv.add((y * m.RowPitch) as usize), w as usize));
        }
        self.ctx.Unmap(st, 0);
        Ok(out)
    }
}

#[derive(Default)]
struct Times {
    submit: Vec<f64>,
    done: Vec<f64>,
}

impl Times {
    fn summary(&mut self) -> String {
        fn avg_p95(v: &mut [f64]) -> (f64, f64) {
            if v.is_empty() {
                return (0.0, 0.0);
            }
            v.sort_by(|a, b| a.total_cmp(b));
            (v.iter().sum::<f64>() / v.len() as f64, v[(v.len() * 95 / 100).min(v.len() - 1)])
        }
        let (sa, sp) = avg_p95(&mut self.submit);
        let (da, dp) = avg_p95(&mut self.done);
        format!("decode call {sa:.2} ms (p95 {sp:.2}), until the GPU finished {da:.2} ms (p95 {dp:.2})")
    }
}

fn run_h264(path: &str, data: &[u8], (w, h): (u32, u32)) -> Result<()> {
    let aus = access_units_h264(data);
    let _com = super::ComGuard::init();
    let _mf = super::MfGuard::startup()?;
    unsafe {
        let mut gpu = Gpu::new()?;
        let t0 = Instant::now();
        let mut d = Decoder::prompt(&gpu.device, false, w, h, 60)?;
        println!("{path}: {} access units, {}, opened in {:.1} ms", aus.len(), d.name, t0.elapsed().as_secs_f64() * 1e3);
        let mut t = Times::default();
        let mut sum = 0xcbf2_9ce4_8422_2325u64; // FNV-1a
        for (i, au) in aus.iter().enumerate() {
            let t0 = Instant::now();
            let p = d.picture(au, i as u32).with_context(|| format!("frame {i}"))?;
            let t1 = Instant::now();
            gpu.finish();
            let t2 = Instant::now();
            if i == 0 {
                println!("first picture {:.1} ms", (t2 - t0).as_secs_f64() * 1e3);
            } else {
                t.submit.push((t1 - t0).as_secs_f64() * 1e3);
                t.done.push((t2 - t0).as_secs_f64() * 1e3);
            }
            for b in gpu.read(&p, w, h)? {
                sum = (sum ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        println!("{} pictures, {}; checksum {sum:016x}", aus.len(), t.summary());
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let mut path = None;
    let mut drops: Vec<usize> = Vec::new();
    let mut size = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--drop" => {
                let v = it.next().context("--drop needs N,N...")?;
                drops = v.split(',').map(|s| s.trim().parse()).collect::<Result<_, _>>()?;
            }
            "--size" => {
                let (w, h) = it.next().and_then(|v| v.split_once('x')).context("--size WxH")?;
                size = Some((w.parse()?, h.parse()?));
            }
            p => path = Some(p.to_string()),
        }
    }
    let path = path.context("usage: --decode-test FILE.h265 [--drop N,N...] | FILE.h264 --size WxH")?;
    let data = std::fs::read(&path).with_context(|| format!("reading {path}"))?;
    if let Some(size) = size {
        return run_h264(&path, &data, size);
    }
    let aus = access_units(&data);
    let sps = hevc::nal_units(&data)
        .into_iter()
        .find(|n| hevc::nal_type(n) == hevc::NAL_SPS)
        .ok_or_else(|| anyhow!("no SPS in {path}"))?;
    let sps = hevc::Sps::parse(sps).map_err(|e| anyhow!("{e}"))?;
    let (mut w, mut h) = (sps.width & !1, sps.height & !1);
    println!(
        "{path}: {} access units ({} keyframes), {}x{}, DPB {}, scaling lists {}",
        aus.len(),
        aus.iter().filter(|a| is_key(a)).count(),
        sps.width,
        sps.height,
        sps.max_dec_pic_buffering,
        sps.scaling_list_enabled
    );

    let _com = super::ComGuard::init();
    let _mf = super::MfGuard::startup()?;
    unsafe {
        let mut gpu = Gpu::new()?;
        let mut mf = match Decoder::open(&gpu.device, true, sps.width, sps.height, 60, Backend::Mf) {
            Ok(d) => Some(d),
            Err(e) => {
                println!("Media Foundation HEVC decoder: not available ({e:#}); checking D3D11VA alone");
                None
            }
        };
        let mut va = Decoder::open(&gpu.device, true, sps.width, sps.height, 60, Backend::D3d11va)?;

        let (mut t_mf, mut t_va) = (Times::default(), Times::default());
        let mut pics: [HashMap<i64, Vec<u8>>; 2] = [HashMap::new(), HashMap::new()];
        let (mut same, mut differ, mut va_out) = (0, 0, 0);
        let mut first_diff = None;
        let mut skip_until_key = false;
        let (mut detected, mut resumed) = (Vec::new(), Vec::new());
        for (i, au) in aus.iter().enumerate() {
            let key = is_key(au);
            if drops.contains(&i) {
                println!("frame {i}: dropped{}", if key { " (keyframe)" } else { "" });
                continue;
            }
            if skip_until_key {
                if !key {
                    continue;
                }
                skip_until_key = false;
                resumed.push(i);
            }
            // A new SPS may change the picture size (the host switched displays / re-sized the stream).
            for n in hevc::nal_units(au) {
                if hevc::nal_type(n) == hevc::NAL_SPS {
                    let s = hevc::Sps::parse(n).map_err(|e| anyhow!("{e}"))?;
                    if (s.width & !1, s.height & !1) != (w, h) {
                        println!("frame {i}: picture size {}x{}", s.width, s.height);
                        (w, h) = (s.width & !1, s.height & !1);
                    }
                }
            }
            let id = i as u32;
            // D3D11VA first: after a drop it must fail before MF decodes garbage from the same frame.
            let t0 = Instant::now();
            let r = va.decode(au, id);
            let t1 = Instant::now();
            gpu.finish();
            let t2 = Instant::now();
            match r {
                Ok(Some(d)) => {
                    t_va.submit.push((t1 - t0).as_secs_f64() * 1e3);
                    t_va.done.push((t2 - t0).as_secs_f64() * 1e3);
                    va_out += 1;
                    pics[1].insert(d.sample_time.unwrap_or(-1), gpu.read(&d, w, h)?);
                }
                Ok(None) => {}
                Err(e) => {
                    println!("frame {i}: D3D11VA: {e:#}");
                    if drops.is_empty() {
                        bail!("D3D11VA failed on frame {i} of an intact stream");
                    }
                    detected.push(i);
                    va.flush();
                    if let Some(m) = mf.as_mut() {
                        m.flush();
                    }
                    pics[0].clear();
                    pics[1].clear();
                    skip_until_key = true;
                    continue;
                }
            }
            if let Some(m) = mf.as_mut() {
                let t0 = Instant::now();
                let r = m.decode(au, id).context("MF decode")?;
                let t1 = Instant::now();
                gpu.finish();
                let t2 = Instant::now();
                if let Some(d) = r {
                    t_mf.submit.push((t1 - t0).as_secs_f64() * 1e3);
                    t_mf.done.push((t2 - t0).as_secs_f64() * 1e3);
                    pics[0].insert(d.sample_time.unwrap_or(-1), gpu.read(&d, w, h)?);
                }
            }
            // Compare every picture both decoders produced.
            let ready: Vec<i64> = pics[1].keys().filter(|k| pics[0].contains_key(k)).copied().collect();
            for k in ready {
                let (a, b) = (pics[0].remove(&k).unwrap(), pics[1].remove(&k).unwrap());
                if a == b {
                    same += 1;
                } else {
                    differ += 1;
                    if first_diff.is_none() {
                        let n = a.iter().zip(&b).filter(|(x, y)| x != y).count();
                        let max = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
                        first_diff = Some(format!("frame {}: {n} of {} bytes differ, by up to {max}", k / 10_000, a.len()));
                    }
                }
            }
            if mf.is_none() {
                pics[1].clear();
            }
        }
        println!("D3D11VA: {va_out} pictures, {}", t_va.summary());
        if mf.is_some() {
            println!("MF:      {} pictures, {}", t_mf.done.len(), t_mf.summary());
            println!("compared {} pictures: {same} identical, {differ} different", same + differ);
            if let Some(d) = first_diff {
                println!("first difference: {d}");
            }
        }
        if !drops.is_empty() {
            println!("loss: D3D11VA reported a missing reference at frames {detected:?}, resumed at keyframes {resumed:?}");
        }
        if differ > 0 {
            bail!("D3D11VA output differs from Media Foundation");
        }
    }
    Ok(())
}
