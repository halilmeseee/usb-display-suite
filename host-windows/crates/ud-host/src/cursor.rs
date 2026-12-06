//! Draws the mouse pointer onto the captured desktop. Desktop Duplication
//! delivers the pointer separately, so without this the tablet shows no cursor.

use anyhow::{Context, Result};
use windows::core::{s, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

const SHADER: &str = r#"
cbuffer C : register(b0) { float4 rect; };  // x0, y0, x1, y1 in NDC
struct VSO { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VSO vs(uint id : SV_VertexID) {
    float2 t = float2(id & 1, id >> 1);
    VSO o;
    o.pos = float4(lerp(rect.x, rect.z, t.x), lerp(rect.y, rect.w, t.y), 0, 1);
    o.uv = t;
    return o;
}
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float4 ps(VSO i) : SV_Target { return tex.Sample(smp, i.uv); }
"#;

fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let r = D3DCompile(
            SHADER.as_ptr() as *const _,
            SHADER.len(),
            s!("cursor"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(e) = r {
            let msg = errors
                .map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).into_owned())
                .unwrap_or_default();
            anyhow::bail!("D3DCompile: {e} {msg}");
        }
        let code = code.context("D3DCompile returned no code")?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
    }
}

pub struct CursorRenderer {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    shape: Option<(ID3D11ShaderResourceView, u32, u32)>,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
}

impl CursorRenderer {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let vs_code = compile(s!("vs"), s!("vs_4_0"))?;
            let ps_code = compile(s!("ps"), s!("ps_4_0"))?;
            let mut vs = None;
            device.CreateVertexShader(&vs_code, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(&ps_code, None, Some(&mut ps))?;

            let mut cb = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 16,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut cb),
            )?;

            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;

            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_ZERO,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            device.CreateBlendState(&bd, Some(&mut blend))?;

            let mut raster = None;
            device.CreateRasterizerState(
                &D3D11_RASTERIZER_DESC {
                    FillMode: D3D11_FILL_SOLID,
                    CullMode: D3D11_CULL_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                Some(&mut raster),
            )?;

            Ok(Self {
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                cb: cb.unwrap(),
                sampler: sampler.unwrap(),
                blend: blend.unwrap(),
                raster: raster.unwrap(),
                shape: None,
                x: 0,
                y: 0,
                visible: false,
            })
        }
    }

    /// Converts a DXGI pointer shape to straight-alpha BGRA and uploads it.
    pub fn set_shape(&mut self, device: &ID3D11Device, info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, buf: &[u8]) -> Result<()> {
        let (w, pitch) = (info.Width as usize, info.Pitch as usize);
        let mono = info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
        let h = if mono { info.Height as usize / 2 } else { info.Height as usize };
        if w == 0 || h == 0 {
            self.shape = None;
            return Ok(());
        }
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                if mono {
                    // AND mask in the top half, XOR mask in the bottom half (1 bpp).
                    let bit = 0x80 >> (x % 8);
                    let and = buf[y * pitch + x / 8] & bit != 0;
                    let xor = buf[(y + h) * pitch + x / 8] & bit != 0;
                    let (c, a) = match (and, xor) {
                        (false, false) => (0x00, 0xFF), // black
                        (false, true) => (0xFF, 0xFF),  // white
                        (true, false) => (0x00, 0x00),  // transparent
                        (true, true) => (0x00, 0xFF),   // invert → approximated as black
                    };
                    px[o..o + 4].copy_from_slice(&[c, c, c, a]);
                } else {
                    let s = y * pitch + x * 4;
                    let (b, g, r, a) = (buf[s], buf[s + 1], buf[s + 2], buf[s + 3]);
                    if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
                        // a == 0: opaque RGB; a == 0xFF: XOR with screen (approximate: draw if non-black).
                        let alpha = if a == 0 || (r | g | b) != 0 { 0xFF } else { 0x00 };
                        px[o..o + 4].copy_from_slice(&[b, g, r, alpha]);
                    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
                        px[o..o + 4].copy_from_slice(&[b, g, r, a]);
                    }
                }
            }
        }
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as *const _, SysMemPitch: (w * 4) as u32, SysMemSlicePitch: 0 };
            let mut tex = None;
            device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
            let mut srv = None;
            device.CreateShaderResourceView(&tex.unwrap(), None, Some(&mut srv))?;
            self.shape = Some((srv.unwrap(), w as u32, h as u32));
        }
        Ok(())
    }

    pub fn draw(&self, ctx: &ID3D11DeviceContext, rtv: &ID3D11RenderTargetView, target_w: u32, target_h: u32) {
        let Some((srv, w, h)) = &self.shape else { return };
        if !self.visible {
            return;
        }
        let (tw, th) = (target_w as f32, target_h as f32);
        let rect = [
            self.x as f32 / tw * 2.0 - 1.0,
            1.0 - self.y as f32 / th * 2.0,
            (self.x + *w as i32) as f32 / tw * 2.0 - 1.0,
            1.0 - (self.y + *h as i32) as f32 / th * 2.0,
        ];
        unsafe {
            ctx.UpdateSubresource(&self.cb, 0, None, rect.as_ptr() as *const _, 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: tw, Height: th, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.RSSetState(&self.raster);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.OMSetBlendState(&self.blend, Some(&[0.0; 4]), 0xFFFF_FFFF);
            ctx.Draw(4, 0);
            // Unbind so the texture can be used as video-processor input.
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
    }
}
