//! Region updates on the Windows viewer (crates/core/src/regions.rs): a canvas the pictures are
//! composed on, kept apart from the decoders' reference pictures. A plain picture replaces the
//! canvas; a region packet moves blocks within it and pastes changed blocks from an atlas picture
//! (its own decoder per atlas size, the three most recently used, as the host keeps), a few blocks
//! sent inline, or a full-size picture of which only the listed blocks count.
//!
//! The canvas has the screen's chroma format, and that is all 4:4:4 changes here: every picture
//! comes as NV12 and every list of blocks means the same.
//! - 4:2:0: NV12. Composed in YUV, as the host's encoder saw the screen, and converted to RGB only
//!   by the renderer, whole, like any plain picture.
//! - 4:4:4: BGRA. Each pixel has its own colour, so blocks move by any number of pixels, and what
//!   is pasted is converted on the way ([`Painter`]), each block by itself.
//! Either way no pasted block's colour is blended with the unrelated block next to it in the atlas:
//! that would draw coloured lines along the edges.
use super::decoder::{Decoded, Decoder, Keep};
use anyhow::{anyhow, bail, Context, Result};
use uulan_core::regions::{self, Move, Rect, Route};
use windows::core::{s, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// A texture the [`Painter`] draws on or reads, and its planes (NV12: luma, chroma) as it sees them.
struct Layer {
    texture: ID3D11Texture2D,
    format: DXGI_FORMAT,
    size: (u32, u32),
    /// Made when first needed: copies do without, and so do GPUs that can't make them.
    planes: Vec<(ID3D11ShaderResourceView, ID3D11RenderTargetView)>,
}

impl Layer {
    fn new(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.context("canvas texture")?;
        Ok(Self { texture: texture.unwrap(), format, size, planes: vec![] })
    }

    fn planes(&mut self, device: &ID3D11Device) -> Result<&[(ID3D11ShaderResourceView, ID3D11RenderTargetView)]> {
        if self.planes.is_empty() {
            let formats: &[_] = match self.format {
                DXGI_FORMAT_NV12 => &[DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM],
                _ => &[self.format],
            };
            let plane = |&format: &DXGI_FORMAT| -> Result<_> {
                let read = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                    },
                };
                let write = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
                };
                let (mut r, mut w) = (None, None);
                unsafe {
                    device.CreateShaderResourceView(&self.texture, Some(&read), Some(&mut r)).context("canvas plane view")?;
                    device.CreateRenderTargetView(&self.texture, Some(&write), Some(&mut w)).context("canvas plane target")?;
                }
                Ok((r.unwrap(), w.unwrap()))
            };
            self.planes = formats.iter().map(plane).collect::<Result<_>>()?;
        }
        Ok(&self.planes)
    }
}

/// The blocks to paste from one decoded (or uploaded) NV12 picture.
struct Patch<'a> {
    picture: &'a Decoded,
    size: (u32, u32),
    copies: &'a [Move],
    /// Full chroma (`Plan::packed_444`); else a pair of samples for 2×2 pixels.
    packed: bool,
    /// The picture is (part of) the screen, not an atlas: what is next to a block belongs there.
    whole: bool,
}

struct Surface {
    size: (u32, u32),
    front: Layer,
    back: Layer,
}

pub struct Canvas {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    chroma_444: bool,
    surface: Option<Surface>,
    painter: Option<Painter>,
    /// A decoded picture where a shader can read it.
    source: Option<Layer>,
    id: Option<u32>,
}

impl Canvas {
    pub fn new(device: &ID3D11Device, chroma_444: bool) -> Result<Self> {
        Ok(Self {
            device: device.clone(),
            ctx: unsafe { device.GetImmediateContext()? },
            chroma_444,
            surface: None,
            painter: Painter::new(device).ok(),
            source: None,
            id: None,
        })
    }

    pub fn invalidate(&mut self) {
        self.id = None;
    }

    fn picture(&self) -> Decoded {
        Decoded {
            texture: self.surface.as_ref().unwrap().front.texture.clone(),
            index: 0,
            sample_time: None,
            _keep: Keep::Surface,
        }
    }

    fn ensure_surface(&mut self, size: (u32, u32)) -> Result<()> {
        if self.surface.as_ref().is_none_or(|s| s.size != size) {
            let format = if self.chroma_444 { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_NV12 };
            let layer = || Layer::new(&self.device, size, format);
            self.surface = Some(Surface { size, front: layer()?, back: layer()? });
            self.id = None;
        }
        Ok(())
    }

    /// A plain picture replaces the canvas.
    pub fn video(&mut self, decoded: &Decoded, size: (u32, u32), id: u32) -> Result<Decoded> {
        self.ensure_surface(size)?;
        let all = Rect { x: 0, y: 0, w: size.0 as u16, h: size.1 as u16 };
        let all = [Move { src_x: 0, src_y: 0, dst: all }];
        self.compose(&[], &[Patch { picture: decoded, size, copies: &all, packed: false, whole: true }], id)
    }

    /// The canvas with `moves` (all read from the canvas before them), then the patches, as picture `id`.
    fn compose(&mut self, moves: &[Move], patches: &[Patch], id: u32) -> Result<Decoded> {
        // Check every decoded surface before issuing even the first canvas write.
        for p in patches {
            check(p)?;
            if p.packed && !self.chroma_444 {
                bail!("full chroma for a 4:2:0 canvas");
            }
        }
        let Surface { front, back, .. } = self.surface.as_mut().context("missing region canvas")?;
        // Only moves require a snapshot. When applying new pixels alone we can
        // update the visible surface in place, ordered after the last present.
        let target = if moves.is_empty() {
            &mut *front
        } else {
            unsafe { self.ctx.CopyResource(&back.texture, &front.texture) };
            // NV12 boxes are copied at even coordinates only; every block's place is even.
            let (copied, odd): (Vec<&Move>, Vec<&Move>) =
                moves.iter().partition(|m| self.chroma_444 || (m.src_x | m.src_y) & 1 == 0);
            for m in copied {
                copy(&self.ctx, &back.texture, m, &front.texture, 0);
            }
            if !odd.is_empty() {
                let painter = Painter::get(&mut self.painter, &self.device)?;
                painter.shift(back, front, &odd)?;
            }
            &mut *back
        };
        for p in patches {
            if !self.chroma_444 {
                for m in p.copies {
                    copy(&self.ctx, &target.texture, m, &p.picture.texture, p.picture.index);
                }
                continue;
            }
            if self.source.as_ref().is_none_or(|s| s.size.0 < p.size.0 || s.size.1 < p.size.1) {
                let have = self.source.as_ref().map_or((0, 0), |s| s.size);
                let size = (p.size.0.max(have.0), p.size.1.max(have.1));
                self.source = Some(Layer::new(&self.device, size, DXGI_FORMAT_NV12)?);
            }
            let source = self.source.as_mut().unwrap();
            let all = Rect { x: 0, y: 0, w: p.size.0 as u16, h: p.size.1 as u16 };
            let all = Move { src_x: 0, src_y: 0, dst: all };
            copy(&self.ctx, &source.texture, &all, &p.picture.texture, p.picture.index);
            let painter = Painter::get(&mut self.painter, &self.device)?;
            painter.paste(target, source, p)?;
        }
        if !moves.is_empty() {
            std::mem::swap(front, back);
        }
        self.id = Some(id);
        Ok(self.picture())
    }
}

/// The picture of `p` is an NV12 one of its size at least.
fn check(p: &Patch) -> Result<()> {
    let mut td = D3D11_TEXTURE2D_DESC::default();
    unsafe { p.picture.texture.GetDesc(&mut td) };
    if td.Format != DXGI_FORMAT_NV12 || td.MipLevels != 1 {
        bail!("region pictures are NV12, this one is {:?}", td.Format);
    }
    if td.Width < p.size.0 || td.Height < p.size.1 {
        bail!("decoded surface is too small");
    }
    Ok(())
}

fn copy(ctx: &ID3D11DeviceContext, to: &ID3D11Texture2D, m: &Move, from: &ID3D11Texture2D, index: u32) {
    let r = D3D11_BOX {
        left: m.src_x as u32,
        top: m.src_y as u32,
        front: 0,
        right: m.src_x as u32 + m.dst.w as u32,
        bottom: m.src_y as u32 + m.dst.h as u32,
        back: 1,
    };
    unsafe { ctx.CopySubresourceRegion(to, 0, m.dst.x as u32, m.dst.y as u32, 0, from, index, Some(&r)) };
}

const SHADERS: &str = r#"
Texture2D<float4> plane : register(t0);
Texture2D<float4> chroma : register(t1);
cbuffer Target : register(b0) { float2 size; int cr; };
struct Block {
    float4 at : SV_Position;
    nointerpolation int2 shift : SHIFT;
    nointerpolation int4 room : ROOM;
};
Block vs(uint corner : SV_VertexID, int4 to : TO, int2 from : FROM, int4 room : ROOM) {
    float2 p = (to.xy + to.zw * int2(corner & 1, corner >> 1)) / size;
    Block b;
    b.at = float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
    b.shift = from - to.xy;
    b.room = room;
    return b;
}
int2 source(Block b) { return int2(b.at.xy) + b.shift; }

// A plane as it is.
float4 same(Block b) : SV_Target { return plane.Load(int3(source(b), 0)); }

// BT.709, studio range, to full-range RGB.
float4 rgb(float y, float2 c) {
    y = (y * 255 - 16) / 219;
    c = (c * 255 - 128) / 224;
    return float4(y + 1.5748 * c.y, y - 0.187324 * c.x - 0.468124 * c.y, y + 1.8556 * c.x, 1);
}

// Plan::packed_444: Y in the upper half of the luma and Cr in the lower one, Cb in the chroma's bytes.
float4 packed(Block b) : SV_Target {
    int2 p = source(b);
    float2 cb = chroma.Load(int3(p.x >> 1, p.y, 0)).rg;
    return rgb(plane.Load(int3(p, 0)).r, float2((p.x & 1) ? cb.g : cb.r, plane.Load(int3(p.x, p.y + cr, 0)).r));
}

// 4:2:0, a sample in the middle of its 2x2 pixels: from the four nearest ones within the room.
float4 halved(Block b) : SV_Target {
    int2 p = source(b);
    int2 near = p >> 1;
    int2 far = clamp(near + (p & 1) * 2 - 1, b.room.xy, b.room.zw);
    float2 c = (chroma.Load(int3(near, 0)).rg * 9 + chroma.Load(int3(far, 0)).rg
        + (chroma.Load(int3(near.x, far.y, 0)).rg + chroma.Load(int3(far.x, near.y, 0)).rg) * 3) / 16;
    return rgb(plane.Load(int3(p, 0)).r, c);
}
"#;

/// A block as the vertex shader takes it: where it goes (x, y, w, h), where it comes from, and the
/// chroma samples it may use (first and last).
#[repr(C)]
#[derive(Clone, Copy)]
struct Quad {
    to: [i16; 4],
    from: [i16; 2],
    room: [i16; 4],
}

/// Draws lists of blocks, each list in one go: what copying can't do. For the NV12 canvas those are
/// the moves by an odd number of pixels, for the BGRA one all that is pasted.
struct Painter {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    same: ID3D11PixelShader,
    packed: ID3D11PixelShader,
    halved: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    rasterizer: ID3D11RasterizerState,
    target: ID3D11Buffer,
    /// The blocks' buffer and how many it has room for.
    quads: Option<(ID3D11Buffer, usize)>,
}

impl Painter {
    fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let code = compile(s!("vs"), s!("vs_4_0"))?;
            let (mut vs, mut layout, mut rasterizer, mut target) = (None, None, None, None);
            device.CreateVertexShader(&code, None, Some(&mut vs)).context("region vertex shader")?;
            let part = |name, format, offset| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: name,
                SemanticIndex: 0,
                Format: format,
                InputSlot: 0,
                AlignedByteOffset: offset,
                InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
                InstanceDataStepRate: 1,
            };
            let parts = [
                part(s!("TO"), DXGI_FORMAT_R16G16B16A16_SINT, 0),
                part(s!("FROM"), DXGI_FORMAT_R16G16_SINT, 8),
                part(s!("ROOM"), DXGI_FORMAT_R16G16B16A16_SINT, 12),
            ];
            device.CreateInputLayout(&parts, &code, Some(&mut layout)).context("region input layout")?;
            let pixel = |name| -> Result<ID3D11PixelShader> {
                let mut ps = None;
                device
                    .CreatePixelShader(&compile(name, s!("ps_4_0"))?, None, Some(&mut ps))
                    .context("region pixel shader")?;
                Ok(ps.unwrap())
            };
            let desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            device.CreateRasterizerState(&desc, Some(&mut rasterizer)).context("region rasterizer")?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            device.CreateBuffer(&desc, None, Some(&mut target)).context("region constants")?;
            Ok(Self {
                device: device.clone(),
                ctx: device.GetImmediateContext()?,
                vs: vs.unwrap(),
                same: pixel(s!("same"))?,
                packed: pixel(s!("packed"))?,
                halved: pixel(s!("halved"))?,
                layout: layout.unwrap(),
                rasterizer: rasterizer.unwrap(),
                target: target.unwrap(),
                quads: None,
            })
        }
    }

    /// The painter, made now if that failed before.
    fn get<'a>(this: &'a mut Option<Self>, device: &ID3D11Device) -> Result<&'a mut Self> {
        if this.is_none() {
            *this = Some(Self::new(device)?);
        }
        Ok(this.as_mut().unwrap())
    }

    /// NV12 moves by an odd number of pixels: the luma by its offset, the chroma from the even
    /// sample pair, which the host only moves if both of its pairs agree.
    fn shift(&mut self, to: &mut Layer, from: &mut Layer, moves: &[&Move]) -> Result<()> {
        let (w, h) = to.size;
        let (to, from) = (to.planes(&self.device)?, from.planes(&self.device)?);
        for (i, (to, from)) in to.iter().zip(from).enumerate() {
            let quads: Vec<Quad> = moves
                .iter()
                .map(|m| Quad {
                    to: [m.dst.x, m.dst.y, m.dst.w, m.dst.h].map(|v| (v >> i) as i16),
                    from: [m.src_x, m.src_y].map(|v| (v >> i) as i16),
                    room: [0; 4],
                })
                .collect();
            let ps = self.same.clone();
            self.draw(&ps, &to.1, (w >> i, h >> i), [Some(from.0.clone()), None], 0, &quads)?;
        }
        Ok(())
    }

    /// The blocks of `p` from `source` (its picture) onto a BGRA canvas.
    fn paste(&mut self, to: &mut Layer, source: &mut Layer, p: &Patch) -> Result<()> {
        let quads: Vec<Quad> = p
            .copies
            .iter()
            .map(|m| {
                let (x, y, w, h) = match p.whole {
                    true => (0, 0, p.size.0 as u16, p.size.1 as u16),
                    false => (m.src_x, m.src_y, m.dst.w, m.dst.h),
                };
                Quad {
                    to: [m.dst.x, m.dst.y, m.dst.w, m.dst.h].map(|v| v as i16),
                    from: [m.src_x as i16, m.src_y as i16],
                    room: [x, y, x + w - 1, y + h - 1].map(|v| (v >> 1) as i16),
                }
            })
            .collect();
        let size = to.size;
        let target = to.planes(&self.device)?[0].1.clone();
        let read = source.planes(&self.device)?;
        let read = [Some(read[0].0.clone()), Some(read[1].0.clone())];
        let ps = if p.packed { self.packed.clone() } else { self.halved.clone() };
        self.draw(&ps, &target, size, read, p.size.1 as i32 / 2, &quads)
    }

    fn draw(
        &mut self,
        ps: &ID3D11PixelShader,
        to: &ID3D11RenderTargetView,
        (w, h): (u32, u32),
        from: [Option<ID3D11ShaderResourceView>; 2],
        cr: i32,
        quads: &[Quad],
    ) -> Result<()> {
        if quads.is_empty() {
            return Ok(());
        }
        unsafe {
            if self.quads.as_ref().is_none_or(|q| q.1 < quads.len()) {
                let room = quads.len().next_power_of_two().max(256);
                let desc = D3D11_BUFFER_DESC {
                    ByteWidth: (room * size_of::<Quad>()) as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                };
                let mut buffer = None;
                self.device.CreateBuffer(&desc, None, Some(&mut buffer)).context("region blocks")?;
                self.quads = Some((buffer.unwrap(), room));
            }
            let (ctx, buffer) = (&self.ctx, &self.quads.as_ref().unwrap().0);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)).context("region blocks")?;
            std::ptr::copy_nonoverlapping(quads.as_ptr(), mapped.pData.cast(), quads.len());
            ctx.Unmap(buffer, 0);
            let target = [(w as f32).to_bits(), (h as f32).to_bits(), cr as u32, 0];
            ctx.UpdateSubresource(&self.target, 0, None, target.as_ptr().cast(), 0, 0);

            ctx.IASetInputLayout(&self.layout);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            let (buffers, stride, offset) = ([Some(buffer.clone())], size_of::<Quad>() as u32, 0);
            ctx.IASetVertexBuffers(0, 1, Some(buffers.as_ptr()), Some(&stride), Some(&offset));
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.target.clone())]));
            ctx.PSSetShader(ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.target.clone())]));
            ctx.PSSetShaderResources(0, Some(&from));
            ctx.RSSetState(&self.rasterizer);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            ctx.OMSetDepthStencilState(None, 0);
            ctx.OMSetRenderTargets(Some(&[Some(to.clone())]), None);
            ctx.DrawInstanced(4, quads.len() as u32, 0, 0);
            // Unbound again: the canvas goes on to the copies and the renderer's video processor.
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None, None]));
        }
        Ok(())
    }
}

unsafe fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut errors) = (None, None);
    let r = D3DCompile(
        SHADERS.as_ptr().cast(),
        SHADERS.len(),
        PCSTR::null(),
        None,
        None,
        entry,
        target,
        0,
        0,
        &mut code,
        Some(&mut errors),
    );
    let bytes = |b: &ID3DBlob| {
        std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
    };
    if let Err(e) = r {
        let msg = errors.map(|b| String::from_utf8_lossy(&bytes(&b)).into_owned());
        return Err(anyhow!("compiling the region shaders: {e} {}", msg.unwrap_or_default()));
    }
    Ok(bytes(&code.context("no shader code")?))
}

// Both peers retain reference chains for the three most recently submitted atlas dimensions.
// Evicted decoder instances stay warm across the seven fixed tiers so returning to an
// earlier tier with an IDR avoids tearing down and reallocating driver decoder pools mid-drag.
const MAX_ACTIVE_ATLAS: usize = 3;
const MAX_CACHED_ATLAS: usize = 8;

struct AtlasTrack {
    size: (u32, u32),
    decoder: Decoder,
    ready: bool,
}

pub struct Regions {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    tracks: Vec<AtlasTrack>,
    hevc: bool,
    fps: u32,
    upload: Option<Layer>,
    size: (u32, u32),
    cold_start: bool,
}

impl Regions {
    pub fn new(device: &ID3D11Device, hevc: bool, size: (u32, u32), fps: u32) -> Result<Self> {
        unsafe {
            Ok(Self {
                device: device.clone(),
                ctx: device.GetImmediateContext()?,
                tracks: Vec::new(),
                hevc,
                fps,
                upload: None,
                size,
                cold_start: false,
            })
        }
    }

    pub fn take_cold_start(&mut self) -> bool {
        std::mem::take(&mut self.cold_start)
    }

    pub fn invalidate(&mut self) {
        for track in &mut self.tracks {
            track.decoder.flush();
            track.ready = false;
        }
    }

    fn trim_reference_lru(&mut self) {
        let len = self.tracks.len();
        if len > MAX_ACTIVE_ATLAS {
            for track in &mut self.tracks[..len - MAX_ACTIVE_ATLAS] {
                if track.ready {
                    track.decoder.flush();
                    track.ready = false;
                }
            }
        }
    }

    fn atlas(&mut self, size: (u32, u32), intra: bool) -> Result<&mut AtlasTrack> {
        if let Some(i) = self.tracks.iter().position(|t| t.size == size) {
            if !intra && !self.tracks[i].ready {
                bail!("missing atlas keyframe");
            }
            if !self.tracks[i].ready {
                self.tracks[i].decoder.flush();
            }
            self.tracks[i..].rotate_left(1);
            self.trim_reference_lru();
        } else {
            if !intra {
                bail!("missing first keyframe for atlas size");
            }
            if self.tracks.len() >= MAX_CACHED_ATLAS {
                self.tracks.remove(0);
            }
            let decoder = Decoder::prompt(&self.device, self.hevc, size.0, size.1, self.fps)?;
            self.tracks.push(AtlasTrack {
                size,
                decoder,
                ready: false,
            });
            self.trim_reference_lru();
            self.cold_start = true;
        }
        Ok(self.tracks.last_mut().unwrap())
    }

    fn decode_atlas(
        &mut self,
        size: (u16, u16),
        intra: bool,
        data: &[u8],
        id: u32,
    ) -> Result<Decoded> {
        let track = self.atlas((size.0 as u32, size.1 as u32), intra)?;
        let picture = track.decoder.picture(data, id).context("atlas picture")?;
        let pool_created = std::mem::take(&mut track.decoder.stream_changed);
        track.ready = true;
        self.cold_start |= pool_created;
        Ok(picture)
    }

    /// The blocks of an inline packet as an NV12 picture, and its size.
    fn upload_inline(&mut self, data: &[u8], packed: bool) -> Result<(Decoded, (u32, u32))> {
        let (w, h) = (self.size.0 as u16, self.size.1 as u16);
        let (pixels, size) = regions::unpack_inline(data, w, h, packed).context("invalid inline NV12 block")?;
        let size = (size.0 as u32, size.1 as u32);
        if self.upload.as_ref().is_none_or(|u| u.size != size) {
            self.upload = Some(Layer::new(&self.device, size, DXGI_FORMAT_NV12)?);
        }
        let texture = self.upload.as_ref().unwrap().texture.clone();
        unsafe { self.ctx.UpdateSubresource(&texture, 0, None, pixels.as_ptr().cast(), size.0, 0) };
        Ok((Decoded { texture, index: 0, sample_time: None, _keep: Keep::Surface }, size))
    }

    pub fn apply(
        &mut self,
        canvas: &mut Canvas,
        full: &mut Decoder,
        bytes: &[u8],
        id: u32,
    ) -> Result<Decoded> {
        let update =
            regions::Update::decode(bytes, self.size, id).context("invalid region update")?;
        if canvas.id != Some(update.base)
            || canvas.surface.as_ref().map(|s| s.size) != Some(self.size)
        {
            bail!("region reference is unavailable");
        }
        let plan = &update.plan;
        let first = match plan.route {
            Route::Moves => None,
            Route::Inline => Some(self.upload_inline(update.data, plan.packed_444)?),
            Route::Atlas => {
                let (w, h) = plan
                    .dimensions(self.size.0 as u16, self.size.1 as u16)
                    .context("invalid atlas size")?;
                let picture = self.decode_atlas((w, h), update.intra, update.data, id)?;
                Some((picture, (w as u32, h as u32)))
            }
            Route::Masked => {
                Some((full.picture(update.data, id).context("masked picture")?, self.size))
            }
            _ => bail!("invalid region route"),
        };
        let second = match &update.second {
            Some(e) => Some((self.decode_atlas(e.size, e.intra, e.data, id)?, (e.size.0 as u32, e.size.1 as u32))),
            None => None,
        };
        let (a, b) = plan.copies.split_at(update.second.as_ref().map_or(plan.copies.len(), |e| e.first_copies));
        let patches: Vec<Patch> = [(&first, a), (&second, b)]
            .into_iter()
            .filter_map(|(source, copies)| {
                let (picture, size) = source.as_ref()?;
                let whole = plan.route == Route::Masked;
                Some(Patch { picture, size: *size, copies, packed: plan.packed_444, whole })
            })
            .collect();
        canvas.compose(&plan.moves, &patches, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::decoder::Backend;
    use uulan_core::regions::Rect;

    fn device() -> Result<ID3D11Device> {
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        device.context("no D3D11 device")
    }

    /// The canvas' bytes: NV12 (`w`×`h` luma, then `w`×`h/2` chroma, U, V pairs) or BGRA.
    unsafe fn read_pixels(desktop: &Canvas) -> Result<Vec<u8>> {
        let source = &desktop.surface.as_ref().unwrap().front.texture;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        source.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        desktop
            .device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .context("test readback texture")?;
        let staging = staging.unwrap();
        desktop.ctx.CopyResource(&staging, source);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        desktop
            .ctx
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .context("test readback map")?;
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let (w, rows) = if desc.Format == DXGI_FORMAT_NV12 { (w, h + h / 2) } else { (4 * w, h) };
        let mut pixels = Vec::with_capacity(w * rows);
        for row in 0..rows {
            pixels.extend_from_slice(std::slice::from_raw_parts(
                (mapped.pData as *const u8).add(row * mapped.RowPitch as usize),
                w,
            ));
        }
        desktop.ctx.Unmap(&staging, 0);
        Ok(pixels)
    }

    /// An NV12 picture (`w`×`h` luma rows, then the chroma rows) as a decoder would give it.
    unsafe fn upload(device: &ID3D11Device, w: usize, h: usize, nv12: &[u8]) -> Result<Decoded> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.unwrap();
        device.GetImmediateContext()?.UpdateSubresource(
            &texture,
            0,
            None,
            nv12.as_ptr().cast(),
            w as u32,
            0,
        );
        Ok(Decoded {
            texture,
            index: 0,
            sample_time: None,
            _keep: Keep::Surface,
        })
    }

    // Converting the atlas to RGB before pasting blended each block's colour with the block next
    // to it there: a coloured line along the edges of the pasted blocks (2026-12-14).
    #[test]
    #[ignore = "needs a GPU with D3D11VA"]
    fn gpu_regions_compose_exactly_the_picture_the_host_saw() -> Result<()> {
        let (w, h) = (1280usize, 720usize);
        let mut screen = vec![0u8; w * h * 3 / 2];
        for y in 0..h {
            for x in 0..w {
                screen[y * w + x] = (16 + (x * 5 + y * 3) % 200) as u8;
            }
        }
        for y in 0..h / 2 {
            for x in (0..w).step_by(2) {
                let at = w * h + y * w + x;
                screen[at] = (64 + (x / 2 * 7 + y) % 128) as u8;
                screen[at + 1] = (64 + (x / 2 + y * 5) % 128) as u8;
            }
        }
        let paint = |picture: &mut [u8], (x0, y0): (usize, usize), [y, u, v]: [u8; 3]| {
            for row in y0..y0 + 16 {
                picture[row * w + x0..row * w + x0 + 16].fill(y);
            }
            for row in y0 / 2..y0 / 2 + 8 {
                for x in (x0..x0 + 16).step_by(2) {
                    picture[w * h + row * w + x] = u;
                    picture[w * h + row * w + x + 1] = v;
                }
            }
        };
        unsafe {
            let device = device()?;
            let size = (w as u32, h as u32);
            let mut canvas = Canvas::new(&device, false)?;
            canvas.video(&upload(&device, w, h, &screen)?, size, 1)?;
            assert_eq!(read_pixels(&canvas)?, screen);
            let mut regions = Regions::new(&device, true, size, 60)?;
            let mut full = Decoder::open(&device, true, size.0, size.1, 60, Backend::D3d11va)?;

            // A flat block next to a red one in the inline row, each pasted far from the other.
            let mut changed = screen.clone();
            paint(&mut changed, (96, 96), [120, 140, 110]);
            paint(&mut changed, (640, 320), [82, 90, 240]);
            let copy = |sx, x, y| Move {
                src_x: sx,
                src_y: 0,
                dst: Rect { x, y, w: 16, h: 16 },
            };
            let plan = regions::Plan {
                tier: Some(1),
                route: Route::Atlas,
                moves: vec![],
                copies: vec![copy(0, 96, 96), copy(16, 640, 320)],
                near: false,
                packed_444: false,
            };
            let picture = regions::BiPlanar::new(
                &changed[..w * h],
                w,
                &changed[w * h..],
                w,
                w as u16,
                h as u16,
                false,
            )
            .unwrap();
            let bytes = regions::inline(&plan, picture, 1).context("inline packet")?;
            regions.apply(&mut canvas, &mut full, &bytes, 2)?;
            assert!(read_pixels(&canvas)? == changed, "pasted blocks differ");

            // Moves by an odd and by an even number of pixels: the luma exactly, the chroma
            // from the even sample pair.
            let shift = |(dx, dy), (sx, sy)| Move {
                src_x: sx,
                src_y: sy,
                dst: Rect {
                    x: dx,
                    y: dy,
                    w: 64,
                    h: 64,
                },
            };
            let moves = [shift((256, 400), (259, 405)), shift((512, 400), (520, 386))];
            let mut moved = changed.clone();
            for m in &moves {
                let (dx, dy, sx, sy) = (
                    m.dst.x as usize,
                    m.dst.y as usize,
                    m.src_x as usize,
                    m.src_y as usize,
                );
                for row in 0..64 {
                    let (to, from) = ((dy + row) * w + dx, (sy + row) * w + sx);
                    moved[to..to + 64].copy_from_slice(&changed[from..from + 64]);
                }
                for row in 0..32 {
                    let to = w * h + (dy / 2 + row) * w + dx;
                    let from = w * h + (sy / 2 + row) * w + (sx & !1);
                    moved[to..to + 64].copy_from_slice(&changed[from..from + 64]);
                }
            }
            let plan = regions::Plan {
                tier: None,
                route: Route::Moves,
                moves: moves.to_vec(),
                copies: vec![],
                near: false,
                packed_444: false,
            };
            regions.apply(
                &mut canvas,
                &mut full,
                &plan.header(2, w as u16, h as u16),
                3,
            )?;
            let got = read_pixels(&canvas)?;
            let wrong = got.iter().zip(&moved).position(|(a, b)| a != b);
            assert!(
                wrong.is_none(),
                "moved pixels differ first at byte {wrong:?}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "needs a GPU"]
    fn gpu_full_chroma_regions_show_every_pixels_colour() -> Result<()> {
        let (w, h) = (1280usize, 720usize);
        // BT.709, studio range, as the host captures.
        let bgra = |[y, u, v]: [u8; 3]| {
            let y = (y as f64 - 16.0) / 219.0;
            let (u, v) = ((u as f64 - 128.0) / 224.0, (v as f64 - 128.0) / 224.0);
            [y + 1.8556 * u, y - 0.187324 * u - 0.468124 * v, y + 1.5748 * v, 1.0].map(|c| (c * 255.0).round() as u8)
        };
        let close = |got: &[u8], want: [u8; 4]| got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1);
        // Every pixel another colour than the ones next to it.
        let colour = |x: usize, y: usize| {
            [(60 + (x * 37 + y * 11) % 120) as u8, (90 + (x * 53 + y * 29) % 76) as u8, (90 + (x * 17 + y * 71) % 76) as u8]
        };
        let (mut luma, mut chroma) = (vec![0u8; w * h], vec![0u8; 2 * w * h]);
        for y in 0..h {
            for x in 0..w {
                let [l, u, v] = colour(x, y);
                luma[y * w + x] = l;
                chroma[2 * (y * w + x)..][..2].copy_from_slice(&[u, v]);
            }
        }
        let screen = regions::BiPlanar::new(&luma, w, &chroma, 2 * w, w as u16, h as u16, true).unwrap();
        let block = |sx, sy, x, y, size| Move { src_x: sx, src_y: sy, dst: Rect { x, y, w: size, h: size } };
        let plan = |route, moves, copies, packed_444| regions::Plan {
            tier: Some(!matches!(route, Route::Moves) as u8),
            route,
            moves,
            copies,
            near: false,
            packed_444,
        };
        unsafe {
            let device = device()?;
            let size = (w as u32, h as u32);
            let mut canvas = Canvas::new(&device, true)?;
            let mut regions = Regions::new(&device, true, size, 60)?;
            let mut full = Decoder::open(&device, true, size.0, size.1, 60, Backend::D3d11va)?;
            let gray = [vec![100u8; w * h], vec![128u8; w * h / 2]].concat();
            canvas.video(&upload(&device, w, h, &gray)?, size, 1)?;
            let mut want: Vec<[u8; 4]> = vec![bgra([100, 128, 128]); w * h];
            let check = |canvas: &Canvas, want: &[[u8; 4]], what: &str| -> Result<()> {
                let got = read_pixels(canvas)?;
                let wrong = got.chunks(4).zip(want).position(|(a, b)| !close(a, *b));
                assert!(wrong.is_none(), "{what}: pixel {:?}", wrong.map(|i| (i % w, i / w, got[4 * i..][..4].to_vec(), want[i])));
                Ok(())
            };
            check(&canvas, &want, "a whole picture")?;

            // Full chroma: each pixel its own, also at the edges of blocks far from each other.
            let copies = vec![block(0, 0, 96, 96, 16), block(16, 0, 640, 320, 16)];
            let bytes = regions::inline(&plan(Route::Atlas, vec![], copies.clone(), true), screen, 1).context("inline packet")?;
            regions.apply(&mut canvas, &mut full, &bytes, 2)?;
            for m in &copies {
                for y in m.dst.y as usize..(m.dst.y + m.dst.h) as usize {
                    for x in m.dst.x as usize..(m.dst.x + m.dst.w) as usize {
                        want[y * w + x] = bgra(colour(x, y));
                    }
                }
            }
            check(&canvas, &want, "full chroma")?;

            // Moved by any number of pixels, all from the canvas as it was before.
            let before = read_pixels(&canvas)?;
            let moves = vec![block(91, 93, 400, 400, 32), block(401, 400, 88, 88, 32)];
            let mut moved = before.clone();
            for m in &moves {
                for y in 0..m.dst.h as usize {
                    let to = 4 * ((m.dst.y as usize + y) * w + m.dst.x as usize);
                    let from = 4 * ((m.src_y as usize + y) * w + m.src_x as usize);
                    moved[to..to + 4 * m.dst.w as usize].copy_from_slice(&before[from..from + 4 * m.dst.w as usize]);
                }
            }
            regions.apply(&mut canvas, &mut full, &plan(Route::Moves, moves, vec![], false).header(2, w as u16, h as u16), 3)?;
            assert!(read_pixels(&canvas)? == moved, "moved pixels differ");

            // Half chroma: blocks of one colour each, side by side in the packet, don't blend.
            let colours = [[120, 140, 110], [82, 90, 240]];
            let mut half = gray;
            for (colour, x0) in colours.iter().zip([200usize, 800]) {
                for y in 200..216 {
                    half[y * w + x0..][..16].fill(colour[0]);
                    for x in (x0..x0 + 16).step_by(2) {
                        half[w * h + y / 2 * w + x..][..2].copy_from_slice(&colour[1..]);
                    }
                }
            }
            let picture = regions::BiPlanar::new(&half[..w * h], w, &half[w * h..], w, w as u16, h as u16, false).unwrap();
            let copies = vec![block(0, 0, 200, 200, 16), block(16, 0, 800, 200, 16)];
            let bytes = regions::inline(&plan(Route::Atlas, vec![], copies, false), picture, 3).context("inline packet")?;
            regions.apply(&mut canvas, &mut full, &bytes, 4)?;
            let mut want: Vec<[u8; 4]> = moved.chunks(4).map(|p| p.try_into().unwrap()).collect();
            for (colour, x0) in colours.iter().zip([200usize, 800]) {
                for y in 200..216 {
                    want[y * w + x0..][..16].fill(bgra(*colour));
                }
            }
            check(&canvas, &want, "half chroma")?;

            // Nor does a 4:2:0 canvas take full chroma.
            let mut nv12 = Canvas::new(&device, false)?;
            nv12.video(&upload(&device, w, h, &half)?, size, 1)?;
            let bytes = regions::inline(&plan(Route::Atlas, vec![], vec![block(0, 0, 96, 96, 16)], true), screen, 1).unwrap();
            assert!(regions.apply(&mut nv12, &mut full, &bytes, 2).is_err());
        }
        Ok(())
    }

    // Generates independent GOPs of each codec without a screen capture or a Mac.
    #[test]
    #[ignore = "needs hardware decoding and UULAN_TEST_FFMPEG with libx264 and libx265"]
    fn gpu_regions_preserve_canvas_and_recover() -> Result<()> {
        let _com = super::super::ComGuard::init();
        let _mf = super::super::MfGuard::startup()?;
        preserve_canvas_and_recover(true).context("HEVC")?;
        preserve_canvas_and_recover(false).context("H.264")
    }

    fn preserve_canvas_and_recover(hevc: bool) -> Result<()> {
        use super::super::decode_test::{access_units, access_units_h264};
        use std::os::windows::process::CommandExt;
        let generate = |color: &str, size: &str| -> Result<Vec<u8>> {
            let out = std::process::Command::new(
                std::env::var_os("UULAN_TEST_FFMPEG").context("UULAN_TEST_FFMPEG")?,
            )
            .creation_flags(0x08000000)
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:s={size}:r=60"),
                "-frames:v",
                "2",
                "-pix_fmt",
                "yuv420p",
                "-preset",
                "ultrafast",
            ])
            .args(if hevc {
                ["-c:v", "libx265", "-x265-params", "log-level=error:bframes=0:pools=1:aud=1", "-f", "hevc"]
            } else {
                ["-c:v", "libx264", "-x264-params", "bframes=0:threads=1:aud=1", "-f", "h264"]
            })
            .arg("pipe:1")
            .output()?;
            if !out.status.success() {
                bail!("{}", String::from_utf8_lossy(&out.stderr));
            }
            Ok(out.stdout)
        };
        let main = generate("black", "1280x720")?;
        let small = generate("white", "320x192")?;
        let tiny = generate("red", "256x192")?;
        let split = if hevc { access_units } else { access_units_h264 };
        let (main, small, tiny) = (split(&main), split(&small), split(&tiny));
        assert_eq!((main.len(), small.len()), (2, 2));
        // The canvas is NV12: luma at y * 1280 + x, the V of a pixel at 1280 * 720 + y / 2 * 1280
        // + (x & !1) + 1.
        let luma = |p: &[u8], x: usize| p[x];
        let v = |p: &[u8], x: usize| p[1280 * 720 + (x & !1) + 1];
        unsafe {
            let device = device()?;
            let size = (1280, 720);
            let mut canvas = Canvas::new(&device, false)?;
            let mut regions = Regions::new(&device, hevc, size, 60)?;
            let mut full = Decoder::prompt(&device, hevc, 1280, 720, 60)?;
            let first = full.picture(main[0], 1)?;
            canvas.video(&first, size, 1)?;
            let black = read_pixels(&canvas)?;
            let square = |sx: u16, x: u16| Move {
                src_x: sx,
                src_y: 0,
                dst: Rect {
                    x,
                    y: 0,
                    w: 32,
                    h: 32,
                },
            };
            let send = |base: u32, plan: regions::Plan, key: bool, data: &[u8]| {
                let mut bytes = plan.header(base, 1280, 720);
                bytes[17] |= key as u8;
                bytes.extend_from_slice(data);
                bytes
            };
            let atlas = |x| regions::Plan {
                tier: None,
                route: Route::Atlas,
                moves: vec![],
                copies: vec![square(0, x)],
                near: false,
                packed_444: false,
            };
            let new = send(1, atlas(64), true, small[0]);
            regions.apply(&mut canvas, &mut full, &new, 2)?;
            let original = read_pixels(&canvas)?;
            assert!(luma(&original, 64) > 230);
            assert_eq!(&original[96..1280], &black[96..1280]);
            assert!(regions.apply(&mut canvas, &mut full, &new, 2).is_err());
            let moves = regions::Plan {
                tier: None,
                route: Route::Moves,
                moves: vec![square(64, 0), square(0, 64)],
                copies: vec![],
                near: false,
                packed_444: false,
            };
            regions.apply(&mut canvas, &mut full, &send(2, moves, false, &[]), 3)?;
            let moved = read_pixels(&canvas)?;
            assert!(luma(&moved, 0) > 230 && luma(&moved, 64) < 30);
            regions.apply(
                &mut canvas,
                &mut full,
                &send(3, atlas(96), false, small[1]),
                4,
            )?;
            let masked = regions::Plan {
                tier: None,
                route: Route::Masked,
                moves: vec![],
                copies: vec![square(0, 0)],
                near: false,
                packed_444: false,
            };
            regions.apply(&mut canvas, &mut full, &send(4, masked, false, main[1]), 5)?;
            let result = read_pixels(&canvas)?;
            assert!(luma(&result, 0) < 30 && luma(&result, 96) > 230);
            let y = vec![145; 1280 * 720];
            let uv = vec![128; 1280 * 360];
            let src = regions::BiPlanar::new(&y, 1280, &uv, 1280, 1280, 720, false).unwrap();
            let inline = regions::inline(&atlas(192), src, 5).unwrap();
            regions.apply(&mut canvas, &mut full, &inline, 6)?;
            let finish = read_pixels(&canvas)?;
            assert_eq!(luma(&finish, 192), 145);
            // Rows of the luma plane, then of the chroma one (32 px = 16 chroma rows).
            for (plane, rows, square) in [(0, 720, 32), (1280 * 720, 360, 16)] {
                for row in 0..rows {
                    for x in 0..1280 {
                        if row < square && ((96..128).contains(&x) || (192..224).contains(&x)) {
                            continue;
                        }
                        let i = plane + row * 1280 + x;
                        // The black square at x=64 was copied from x=0.
                        let source = if row < square && (64..96).contains(&x) {
                            i - 64
                        } else {
                            i
                        };
                        assert_eq!(finish[i], black[source], "plane {plane} x={x} y={row}");
                    }
                }
            }
            regions.invalidate();
            let missing = send(6, atlas(160), false, small[1]);
            assert!(regions.apply(&mut canvas, &mut full, &missing, 7).is_err());
            assert_eq!(read_pixels(&canvas)?, finish);
            canvas.invalidate();
            full.flush();
            let key = full.decode(main[0], 8)?.unwrap();
            canvas.video(&key, size, 8)?;
            assert_eq!(read_pixels(&canvas)?, black);
            regions.apply(
                &mut canvas,
                &mut full,
                &send(8, atlas(128), true, small[0]),
                9,
            )?;
            assert!(luma(&read_pixels(&canvas)?, 128) > 230);
            // Switch DPBs at an 8px offset and return to the first P chain.
            let tier = |x| regions::Plan {
                tier: Some(1),
                ..atlas(x)
            };
            assert!(regions
                .apply(
                    &mut canvas,
                    &mut full,
                    &send(9, tier(168), false, tiny[1]),
                    10
                )
                .is_err());
            regions.apply(
                &mut canvas,
                &mut full,
                &send(9, tier(168), true, tiny[0]),
                10,
            )?;
            regions.apply(
                &mut canvas,
                &mut full,
                &send(10, atlas(224), false, small[1]),
                11,
            )?;
            regions.apply(
                &mut canvas,
                &mut full,
                &send(11, tier(264), false, tiny[1]),
                12,
            )?;
            let result = read_pixels(&canvas)?;
            assert!(v(&result, 168) > 200 && luma(&result, 168) < 120);
            assert!(luma(&result, 224) > 230 && v(&result, 264) > 200);
            // Both pictures must decode before the canvas changes. Moves read the old canvas.
            let white = generate("white", "512x384")?;
            let white = split(&white);
            let primary = regions::Plan {
                tier: Some(2),
                moves: vec![square(168, 480)],
                ..atlas(168)
            };
            let other = tier(368);
            let dual = |base, key, second: &[u8]| {
                let mut header = primary.paired_header(&other, base, 1280, 720);
                header[17] |= 1;
                header[20] |= key as u8;
                header[22..26].copy_from_slice(&(white[0].len() as u32).to_le_bytes());
                header.extend_from_slice(white[0]);
                header.extend_from_slice(second);
                header
            };
            regions.invalidate();
            assert!(regions
                .apply(&mut canvas, &mut full, &dual(12, false, tiny[1]), 13)
                .is_err());
            assert_eq!(canvas.id, Some(12));
            assert_eq!(read_pixels(&canvas)?, result);
            regions.invalidate();
            regions.apply(&mut canvas, &mut full, &dual(12, true, tiny[0]), 13)?;
            let joined = read_pixels(&canvas)?;
            assert!(luma(&joined, 168) > 230 && v(&joined, 368) > 200 && v(&joined, 480) > 200);
            assert_eq!(canvas.id, Some(13));
            regions.invalidate();
            assert!(regions
                .apply(
                    &mut canvas,
                    &mut full,
                    &send(13, tier(304), false, tiny[1]),
                    14
                )
                .is_err());
        }
        Ok(())
    }
}
