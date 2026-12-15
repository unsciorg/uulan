//! HEVC region updates on the Windows viewer (crates/core/src/regions.rs): an NV12 canvas the
//! pictures are composed on, kept apart from the decoders' reference pictures. A plain picture
//! replaces the canvas; a region packet moves blocks within it and pastes changed blocks from an
//! atlas picture (its own decoder per atlas size, the three most recently used, as the host
//! keeps), a few blocks sent inline, or a full-size picture of which only the listed blocks count.
//! Composed in YUV, as the host's encoder saw the screen, and converted to RGB only by the
//! renderer, whole, like any plain picture: converting the atlas first blends each block's colour
//! with the unrelated block next to it there, a coloured line along the edges of pasted blocks.
use super::decoder::{Backend, Decoded, Decoder, Keep};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use uulan_core::regions::{self, Move, Route};
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

struct Surface {
    size: (u32, u32),
    front: ID3D11Texture2D,
    back: ID3D11Texture2D,
}

pub struct Canvas {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    surface: Option<Surface>,
    shifter: Option<Shifter>,
    id: Option<u32>,
}

impl Canvas {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            Ok(Self {
                device: device.clone(),
                ctx: device.GetImmediateContext()?,
                surface: None,
                shifter: None,
                id: None,
            })
        }
    }

    pub fn invalidate(&mut self) {
        self.id = None;
    }

    fn picture(&self) -> Decoded {
        Decoded {
            texture: self.surface.as_ref().unwrap().front.clone(),
            index: 0,
            sample_time: None,
            _keep: Keep::Surface,
        }
    }

    fn ensure_surface(&mut self, size: (u32, u32)) -> Result<()> {
        if self.surface.as_ref().is_some_and(|s| s.size == size) {
            return Ok(());
        }
        unsafe {
            // Render target and shader resource: moves by an odd number of pixels (Shifter).
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let (mut front, mut back) = (None, None);
            self.device
                .CreateTexture2D(&desc, None, Some(&mut front))
                .context("canvas front texture")?;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut back))
                .context("canvas back texture")?;
            self.surface = Some(Surface {
                size,
                front: front.unwrap(),
                back: back.unwrap(),
            });
            if let Some(shifter) = &mut self.shifter {
                shifter.views.clear();
            }
            self.id = None;
        }
        Ok(())
    }

    /// A plain picture replaces the canvas.
    pub fn video(&mut self, decoded: &Decoded, size: (u32, u32), id: u32) -> Result<Decoded> {
        self.ensure_surface(size)?;
        unsafe {
            let sub = subresource(decoded, size)?;
            let all = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: size.0,
                bottom: size.1,
                back: 1,
            };
            let front = &self.surface.as_ref().unwrap().front;
            self.ctx
                .CopySubresourceRegion(front, 0, 0, 0, 0, &decoded.texture, sub, Some(&all));
        }
        self.id = Some(id);
        Ok(self.picture())
    }

    fn compose_regions(
        &mut self,
        plan: &regions::Plan,
        patch: Option<&Decoded>,
        id: u32,
    ) -> Result<Decoded> {
        let s = self.surface.as_ref().context("missing region canvas")?;
        if patch.is_none() != plan.copies.is_empty() {
            bail!("invalid HEVC region sources");
        }
        let (front, back) = (s.front.clone(), s.back.clone());
        let size = s.size;
        let patch = match patch {
            Some(d) => {
                let extent = plan.copies.iter().fold((0, 0), |(w, h), m| {
                    (
                        w.max(m.src_x as u32 + m.dst.w as u32),
                        h.max(m.src_y as u32 + m.dst.h as u32),
                    )
                });
                Some((d, unsafe { subresource(d, extent)? }))
            }
            None => None,
        };
        // Only moves require a snapshot. When applying new pixels alone we can
        // update the visible surface in place, ordered after the last present.
        unsafe {
            let target = if plan.moves.is_empty() {
                &front
            } else {
                self.ctx.CopyResource(&back, &front);
                &back
            };
            // NV12 boxes are copied at even coordinates only; every block's place is even.
            let (even, odd): (Vec<&Move>, Vec<&Move>) = plan
                .moves
                .iter()
                .partition(|m| (m.src_x | m.src_y) & 1 == 0);
            for m in even {
                copy(&self.ctx, target, m, &front, 0);
            }
            if !odd.is_empty() {
                if self.shifter.is_none() {
                    self.shifter = Some(Shifter::new(&self.device)?);
                }
                let shifter = self.shifter.as_mut().unwrap();
                shifter.shift(&self.device, &self.ctx, target, &front, size, &odd)?;
            }
            if let Some((d, sub)) = patch {
                for m in &plan.copies {
                    copy(&self.ctx, target, m, &d.texture, sub);
                }
            }
        }
        if !plan.moves.is_empty() {
            let s = self.surface.as_mut().unwrap();
            std::mem::swap(&mut s.front, &mut s.back);
        }
        self.id = Some(id);
        Ok(self.picture())
    }
}

/// The subresource of `d` to copy from: an NV12 picture covering `extent`.
unsafe fn subresource(d: &Decoded, extent: (u32, u32)) -> Result<u32> {
    let mut td = D3D11_TEXTURE2D_DESC::default();
    d.texture.GetDesc(&mut td);
    if td.Format != DXGI_FORMAT_NV12 {
        bail!("HEVC region pictures are NV12, this one is {:?}", td.Format);
    }
    if td.Width < extent.0 || td.Height < extent.1 {
        bail!("decoded surface is too small");
    }
    Ok(d.index * td.MipLevels)
}

unsafe fn copy(
    ctx: &ID3D11DeviceContext,
    target: &ID3D11Texture2D,
    m: &Move,
    source: &ID3D11Texture2D,
    sub: u32,
) {
    let r = D3D11_BOX {
        left: m.src_x as u32,
        top: m.src_y as u32,
        front: 0,
        right: m.src_x as u32 + m.dst.w as u32,
        bottom: m.src_y as u32 + m.dst.h as u32,
        back: 1,
    };
    ctx.CopySubresourceRegion(
        target,
        0,
        m.dst.x as u32,
        m.dst.y as u32,
        0,
        source,
        sub,
        Some(&r),
    );
}

const SHIFT: &str = r#"
Texture2D<float4> plane : register(t0);
cbuffer Shift : register(b0) { int4 offset; };
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
}
float4 ps(float4 at : SV_Position) : SV_Target {
    return plane.Load(int3(int2(at.xy) + offset.xy, 0));
}
"#;

/// Moves by an odd number of pixels, plane by plane in a shader: the luma by its offset, the
/// chroma from the even sample pair, which the host only moves if both of its pairs agree.
struct Shifter {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    rasterizer: ID3D11RasterizerState,
    params: ID3D11Buffer,
    /// Per canvas texture: its luma and chroma planes to read and to draw on.
    views: HashMap<usize, ([ID3D11ShaderResourceView; 2], [ID3D11RenderTargetView; 2])>,
}

impl Shifter {
    fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let (mut vs, mut ps, mut rasterizer, mut params) = (None, None, None, None);
            device
                .CreateVertexShader(&compile(s!("vs"), s!("vs_4_0"))?, None, Some(&mut vs))
                .context("region move vertex shader")?;
            device
                .CreatePixelShader(&compile(s!("ps"), s!("ps_4_0"))?, None, Some(&mut ps))
                .context("region move pixel shader")?;
            let desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ScissorEnable: true.into(),
                ..Default::default()
            };
            device
                .CreateRasterizerState(&desc, Some(&mut rasterizer))
                .context("region move rasterizer")?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            device
                .CreateBuffer(&desc, None, Some(&mut params))
                .context("region move constants")?;
            Ok(Self {
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                rasterizer: rasterizer.unwrap(),
                params: params.unwrap(),
                views: HashMap::new(),
            })
        }
    }

    unsafe fn views(
        &mut self,
        device: &ID3D11Device,
        texture: &ID3D11Texture2D,
    ) -> Result<&([ID3D11ShaderResourceView; 2], [ID3D11RenderTargetView; 2])> {
        let key = texture.as_raw() as usize;
        if !self.views.contains_key(&key) {
            let plane = |format| -> Result<(ID3D11ShaderResourceView, ID3D11RenderTargetView)> {
                let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV {
                            MostDetailedMip: 0,
                            MipLevels: 1,
                        },
                    },
                };
                let (mut read, mut write) = (None, None);
                device
                    .CreateShaderResourceView(texture, Some(&desc), Some(&mut read))
                    .context("canvas plane view")?;
                let desc = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
                    },
                };
                device
                    .CreateRenderTargetView(texture, Some(&desc), Some(&mut write))
                    .context("canvas plane target")?;
                Ok((read.unwrap(), write.unwrap()))
            };
            let (luma, chroma) = (plane(DXGI_FORMAT_R8_UNORM)?, plane(DXGI_FORMAT_R8G8_UNORM)?);
            self.views
                .insert(key, ([luma.0, chroma.0], [luma.1, chroma.1]));
        }
        Ok(&self.views[&key])
    }

    unsafe fn shift(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        target: &ID3D11Texture2D,
        source: &ID3D11Texture2D,
        size: (u32, u32),
        moves: &[&Move],
    ) -> Result<()> {
        let read = self.views(device, source)?.0.clone();
        let write = self.views(device, target)?.1.clone();
        ctx.IASetInputLayout(None);
        ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(&self.vs, None);
        ctx.PSSetShader(&self.ps, None);
        ctx.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
        ctx.RSSetState(&self.rasterizer);
        ctx.OMSetBlendState(None, None, 0xffff_ffff);
        ctx.OMSetDepthStencilState(None, 0);
        for plane in 0..2 {
            let scale = plane as i32 + 1;
            ctx.OMSetRenderTargets(Some(&[Some(write[plane].clone())]), None);
            ctx.PSSetShaderResources(0, Some(&[Some(read[plane].clone())]));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: (size.0 as i32 / scale) as f32,
                Height: (size.1 as i32 / scale) as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            for m in moves {
                let d = m.dst;
                let (sx, sy) = (m.src_x as i32, m.src_y as i32);
                let (dx, dy) = (d.x as i32, d.y as i32);
                let offset = if plane == 0 {
                    [sx - dx, sy - dy, 0, 0]
                } else {
                    [((sx & !1) - dx) / 2, ((sy & !1) - dy) / 2, 0, 0]
                };
                ctx.UpdateSubresource(&self.params, 0, None, offset.as_ptr().cast(), 0, 0);
                ctx.RSSetScissorRects(Some(&[RECT {
                    left: dx / scale,
                    top: dy / scale,
                    right: (dx + d.w as i32) / scale,
                    bottom: (dy + d.h as i32) / scale,
                }]));
                ctx.Draw(3, 0);
            }
        }
        // Unbound again: the canvas goes on to the copies and the renderer's video processor.
        ctx.OMSetRenderTargets(None, None);
        ctx.PSSetShaderResources(0, Some(&[None]));
        Ok(())
    }
}

unsafe fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut errors) = (None, None);
    let r = D3DCompile(
        SHIFT.as_ptr().cast(),
        SHIFT.len(),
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
        return Err(anyhow!(
            "compiling the region move shader: {e} {}",
            msg.unwrap_or_default()
        ));
    }
    Ok(bytes(&code.context("no shader code")?))
}

// Both peers retain the three most recently submitted atlas dimensions.
// Independent HEVC reference pictures must never cross a tier switch.
struct AtlasTrack {
    size: (u32, u32),
    decoder: Decoder,
    ready: bool,
}

pub struct Regions {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    tracks: Vec<AtlasTrack>,
    fps: u32,
    upload: Option<ID3D11Texture2D>,
    size: (u32, u32),
}

impl Regions {
    pub fn new(device: &ID3D11Device, size: (u32, u32), fps: u32) -> Result<Self> {
        unsafe {
            Ok(Self {
                device: device.clone(),
                ctx: device.GetImmediateContext()?,
                tracks: Vec::new(),
                fps,
                upload: None,
                size,
            })
        }
    }

    pub fn invalidate(&mut self) {
        for track in &mut self.tracks {
            track.decoder.flush();
            track.ready = false;
        }
    }

    fn atlas(&mut self, size: (u32, u32), intra: bool) -> Result<&mut AtlasTrack> {
        if let Some(i) = self.tracks.iter().position(|t| t.size == size) {
            if !intra && !self.tracks[i].ready {
                bail!("missing atlas keyframe");
            }
            self.tracks[i..].rotate_left(1);
        } else {
            if !intra {
                bail!("missing first keyframe for atlas size");
            }
            if self.tracks.len() >= 3 {
                self.tracks.remove(0);
            }
            let decoder = Decoder::open(
                &self.device,
                true,
                size.0,
                size.1,
                self.fps,
                Backend::D3d11va,
            )?;
            self.tracks.push(AtlasTrack {
                size,
                decoder,
                ready: false,
            });
        }
        Ok(self.tracks.last_mut().unwrap())
    }

    fn upload_inline(&mut self, data: &[u8]) -> Result<Decoded> {
        let (w, h) = (self.size.0 as u16, self.size.1 as u16);
        let row = regions::unpack_inline(data, w, h).context("invalid inline NV12 block")?;
        let stride = regions::atlas_size(w, h).0 as u32;
        unsafe {
            if self.upload.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: stride,
                    Height: 32,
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
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut self.upload))
                    .context("inline NV12 input")?;
            }
            let texture = self.upload.as_ref().unwrap();
            self.ctx
                .UpdateSubresource(texture, 0, None, row.as_ptr().cast(), stride, 0);
            Ok(Decoded {
                texture: texture.clone(),
                index: 0,
                sample_time: None,
                _keep: Keep::Surface,
            })
        }
    }

    pub fn apply(
        &mut self,
        canvas: &mut Canvas,
        full: &mut Decoder,
        bytes: &[u8],
        id: u32,
    ) -> Result<Decoded> {
        let update =
            regions::Update::decode(bytes, self.size, id).context("invalid HEVC region update")?;
        if canvas.id != Some(update.base)
            || canvas.surface.as_ref().map(|s| s.size) != Some(self.size)
        {
            bail!("HEVC region reference is unavailable");
        }
        let patch = match update.plan.route {
            Route::Moves => None,
            Route::Inline => Some(self.upload_inline(update.data)?),
            Route::Atlas => {
                let (w, h) = update
                    .plan
                    .dimensions(self.size.0 as u16, self.size.1 as u16)
                    .context("invalid atlas size")?;
                let track = self.atlas((w as u32, h as u32), update.intra)?;
                let d = track
                    .decoder
                    .decode(update.data, id)?
                    .context("missing HEVC atlas picture")?;
                track.ready = true;
                Some(d)
            }
            Route::Masked => Some(
                full.decode(update.data, id)?
                    .context("missing masked HEVC picture")?,
            ),
            _ => bail!("invalid HEVC region route"),
        };
        canvas.compose_regions(&update.plan, patch.as_ref(), id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    /// The canvas as NV12 bytes: `w`×`h` luma, then `w`×`h/2` chroma (U, V pairs).
    unsafe fn read_pixels(desktop: &Canvas) -> Result<Vec<u8>> {
        let source = &desktop.surface.as_ref().unwrap().front;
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
        let mut pixels = Vec::with_capacity(w * h * 3 / 2);
        for row in 0..h + h / 2 {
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
            let mut canvas = Canvas::new(&device)?;
            canvas.video(&upload(&device, w, h, &screen)?, size, 1)?;
            assert_eq!(read_pixels(&canvas)?, screen);
            let mut regions = Regions::new(&device, size, 60)?;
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
            };
            let picture = regions::Nv12::new(
                &changed[..w * h],
                w,
                &changed[w * h..],
                w,
                w as u16,
                h as u16,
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

    // Generates two independent HEVC GOPs without a screen capture or a Mac.
    #[test]
    #[ignore = "needs D3D11VA and UULAN_TEST_FFMPEG with libx265"]
    fn gpu_hevc_regions_preserve_canvas_and_recover() -> Result<()> {
        use super::super::decode_test::access_units;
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
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-x265-params",
                "log-level=error:bframes=0:pools=1:aud=1",
                "-f",
                "hevc",
                "pipe:1",
            ])
            .output()?;
            if !out.status.success() {
                bail!("{}", String::from_utf8_lossy(&out.stderr));
            }
            Ok(out.stdout)
        };
        let main = generate("black", "1280x720")?;
        let small = generate("white", "320x192")?;
        let tiny = generate("red", "256x192")?;
        let tiny = access_units(&tiny);
        let (main, small) = (access_units(&main), access_units(&small));
        assert_eq!((main.len(), small.len()), (2, 2));
        // The canvas is NV12: luma at y * 1280 + x, the V of a pixel at 1280 * 720 + y / 2 * 1280
        // + (x & !1) + 1.
        let luma = |p: &[u8], x: usize| p[x];
        let v = |p: &[u8], x: usize| p[1280 * 720 + (x & !1) + 1];
        unsafe {
            let device = device()?;
            let size = (1280, 720);
            let mut canvas = Canvas::new(&device)?;
            let mut regions = Regions::new(&device, size, 60)?;
            let mut full = Decoder::open(&device, true, 1280, 720, 60, Backend::D3d11va)?;
            let first = full.decode(main[0], 1)?.unwrap();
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
            };
            regions.apply(&mut canvas, &mut full, &send(4, masked, false, main[1]), 5)?;
            let result = read_pixels(&canvas)?;
            assert!(luma(&result, 0) < 30 && luma(&result, 96) > 230);
            let y = vec![145; 1280 * 720];
            let uv = vec![128; 1280 * 360];
            let src = regions::Nv12::new(&y, 1280, &uv, 1280, 1280, 720).unwrap();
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
            regions.invalidate();
            assert!(regions
                .apply(
                    &mut canvas,
                    &mut full,
                    &send(12, tier(304), false, tiny[1]),
                    13
                )
                .is_err());
        }
        Ok(())
    }
}
