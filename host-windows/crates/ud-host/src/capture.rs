//! DXGI Desktop Duplication of the virtual monitor on the Intel iGPU, plus
//! cursor compositing and BGRA → NV12 (BT.709 limited) on the GPU.

use std::mem::ManuallyDrop;

use anyhow::{bail, Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};

use crate::clock;
use crate::cursor::CursorRenderer;
use crate::ffenc::Nv12Planes;
use crate::display;
use crate::gpu::{wide_to_string, VENDOR_NVIDIA};

pub struct Capturer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    video_ctx: ID3D11VideoContext,
    output: IDXGIOutput1,
    dup: Option<IDXGIOutputDuplication>,
    pub width: u32,
    pub height: u32,
    /// Last desktop image (without cursor).
    desktop: ID3D11Texture2D,
    /// desktop + cursor; video-processor input.
    composed: ID3D11Texture2D,
    composed_rtv: ID3D11RenderTargetView,
    nv12: ID3D11Texture2D,
    staging: Option<ID3D11Texture2D>,
    vp: ID3D11VideoProcessor,
    vp_in: ID3D11VideoProcessorInputView,
    vp_out: ID3D11VideoProcessorOutputView,
    cursor: CursorRenderer,
    has_image: bool,
    pub adapter_name: String,
    /// PCI vendor id of that adapter (encoder choice, see gpu_select).
    pub vendor: u32,
    /// Adapter the D3D11 device lives on; duplication only works for outputs of this adapter.
    adapter_luid: (u32, i32),
    /// GDI source currently captured; changes when the topology moves the virtual monitor.
    gdi_name: String,
    /// Finder that re-locates a virtual monitor (UD IDD / VDD) after a topology change;
    /// `None` for a fixed secondary / mirrored screen (same GDI name is reused).
    locate: Option<fn() -> Result<Option<display::VirtualDisplay>>>,
    /// Set when duplication was lost and re-created: the video thread then sends an IDR at once
    /// so the client resynchronises the moment capture resumes (see [`Self::take_reset`]).
    reset: bool,
    /// Last desktop/pointer update or (re)open; drives the stall watchdog.
    last_update: std::time::Instant,
}

/// No update for this long re-creates the duplication. A static desktop simply gets one fresh
/// frame; a duplication that silently stopped delivering (seen after secure / overlay desktops)
/// starts working again.
const STALL_REOPEN: std::time::Duration = std::time::Duration::from_secs(2);
/// Pause between failed re-open attempts (the output can be unavailable for a moment).
const REOPEN_RETRY: std::time::Duration = std::time::Duration::from_millis(10);

/// The finder whose monitor currently sits on `gdi_name`.
fn locator_for(gdi_name: &str) -> Option<fn() -> Result<Option<display::VirtualDisplay>>> {
    let finders: [fn() -> Result<Option<display::VirtualDisplay>>; 2] =
        [display::find_virtual_display, display::find_vdd_display];
    // A cloned virtual monitor shares its source with another screen (e.g. a mirrored primary): that
    // capture is about the shared source, not the virtual monitor, so it is not tracked.
    finders
        .into_iter()
        .find(|f| f().ok().flatten().is_some_and(|v| !v.cloned && v.gdi_name.eq_ignore_ascii_case(gdi_name)))
}

fn tex2d(device: &ID3D11Device, w: u32, h: u32, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT, bind: u32, usage: D3D11_USAGE, cpu: u32) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
    Ok(t.unwrap())
}

/// Finds the DXGI output with the given GDI name and its adapter.
fn find_output(gdi_name: &str) -> Result<(IDXGIAdapter1, IDXGIOutput1, String, u32)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let ad = adapter.GetDesc1()?;
            let mut j = 0;
            while let Ok(output) = adapter.EnumOutputs(j) {
                j += 1;
                let od = output.GetDesc()?;
                if wide_to_string(&od.DeviceName).eq_ignore_ascii_case(gdi_name) {
                    return Ok((adapter.clone(), output.cast()?, wide_to_string(&ad.Description), ad.VendorId));
                }
            }
        }
    }
    bail!("{gdi_name} hiçbir DXGI adaptörünün çıkışı değil")
}

impl Capturer {
    pub fn new(gdi_name: &str, fps: u32) -> Result<Self> {
        let (adapter, output, adapter_name, vendor) = find_output(gdi_name)?;
        let adapter_luid = unsafe {
            let l = adapter.GetDesc1()?.AdapterLuid;
            (l.LowPart, l.HighPart)
        };
        if vendor == VENDOR_NVIDIA {
            // Power rule: our own IDD always renders on the iGPU. A VDD / secondary / mirrored screen that
            // lives on the dGPU means that GPU already drives an active output, so it is awake anyway.
            log::warn!("{gdi_name} {adapter_name} üzerinde; yakalama dGPU'da yapılacak (RTX uyanık kalır)");
        }
        unsafe {
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("D3D11CreateDevice")?;
            let device: ID3D11Device = device.unwrap();
            let ctx: ID3D11DeviceContext = ctx.unwrap();
            // FFmpeg/QSV uses the same device from its own threads.
            if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dup = output.DuplicateOutput(&device).context("DuplicateOutput")?;
            let mode = dup.GetDesc().ModeDesc;
            let (w, h) = (mode.Width, mode.Height);

            let rt_srv = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            let desktop = tex2d(&device, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, rt_srv, D3D11_USAGE_DEFAULT, 0)?;
            let composed = tex2d(&device, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, rt_srv, D3D11_USAGE_DEFAULT, 0)?;
            let nv12 = tex2d(&device, w, h, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0 as u32, D3D11_USAGE_DEFAULT, 0)?;
            let mut composed_rtv = None;
            device.CreateRenderTargetView(&composed, None, Some(&mut composed_rtv))?;

            // Video processor: BGRA (full range RGB) → NV12 (BT.709, 16-235).
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_ctx: ID3D11VideoContext = ctx.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: w,
                InputHeight: h,
                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let vp_enum = video_device.CreateVideoProcessorEnumerator(&content)?;
            let vp = video_device.CreateVideoProcessor(&vp_enum, 0)?;

            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut vp_in = None;
            video_device.CreateVideoProcessorInputView(&composed, &vp_enum, &in_desc, Some(&mut vp_in))?;
            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut vp_out = None;
            video_device.CreateVideoProcessorOutputView(&nv12, &vp_enum, &out_desc, Some(&mut vp_out))?;

            // D3D11_VIDEO_PROCESSOR_COLOR_SPACE bitfield:
            // bit0 Usage, bit1 RGB_Range (0 = full), bit2 YCbCr_Matrix (1 = BT.709), bits4-5 Nominal_Range (1 = 16-235)
            let input_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let output_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            video_ctx.VideoProcessorSetStreamColorSpace(&vp, 0, &input_cs);
            video_ctx.VideoProcessorSetOutputColorSpace(&vp, &output_cs);
            video_ctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            video_ctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);

            let cursor = CursorRenderer::new(&device)?;

            log::info!("Yakalama: {gdi_name} {w}x{h} — adaptör: {adapter_name}");
            Ok(Self {
                device,
                ctx,
                video_ctx,
                output,
                dup: Some(dup),
                width: w,
                height: h,
                desktop,
                composed,
                composed_rtv: composed_rtv.unwrap(),
                nv12,
                staging: None,
                vp,
                vp_in: vp_in.unwrap(),
                vp_out: vp_out.unwrap(),
                cursor,
                has_image: false,
                adapter_name,
                vendor,
                adapter_luid,
                gdi_name: gdi_name.to_string(),
                locate: locator_for(gdi_name),
                reset: false,
                last_update: std::time::Instant::now(),
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn has_image(&self) -> bool {
        self.has_image
    }

    /// `true` once after the duplication was lost and re-created (keyframe needed).
    pub fn take_reset(&mut self) -> bool {
        std::mem::take(&mut self.reset)
    }

    /// Waits up to `timeout_ms` for a desktop or pointer update. On update the
    /// NV12 texture is refreshed and the capture timestamp (µs) is returned.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Option<u64>> {
        let dup = match &self.dup {
            Some(d) => d.clone(),
            None => {
                self.reopen()?;
                return Ok(None);
            }
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        unsafe {
            match dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if self.last_update.elapsed() >= STALL_REOPEN {
                        log::debug!("Desktop Duplication {STALL_REOPEN:?} sessiz; yeniden açılıyor");
                        drop(dup);
                        self.dup = None;
                        self.reopen()?;
                    }
                    return Ok(None);
                }
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    // Win+Shift+S overlay, UAC, mode change...: re-create right away (no wait for
                    // the next call) and ask for an IDR so the tablet recovers instantly.
                    log::info!("Desktop Duplication erişimi kaybedildi (ekran alıntısı / UAC / mod değişimi); yeniden açılıyor");
                    drop(dup);
                    self.dup = None;
                    self.reset = true;
                    self.reopen()?;
                    return Ok(None);
                }
                Err(e) => return Err(e).context("AcquireNextFrame"),
            }

            let mut changed = false;
            if info.LastPresentTime != 0 || info.LastMouseUpdateTime != 0 {
                self.last_update = std::time::Instant::now();
            }
            if info.LastPresentTime != 0 {
                if let Some(res) = &resource {
                    let tex: ID3D11Texture2D = res.cast()?;
                    self.ctx.CopyResource(&self.desktop, &tex);
                    self.has_image = true;
                    changed = true;
                }
            }
            if info.LastMouseUpdateTime != 0 {
                let pos = info.PointerPosition;
                let visible = pos.Visible.as_bool();
                if visible != self.cursor.visible || pos.Position.x != self.cursor.x || pos.Position.y != self.cursor.y {
                    changed = true;
                }
                self.cursor.visible = visible;
                self.cursor.x = pos.Position.x;
                self.cursor.y = pos.Position.y;
                if info.PointerShapeBufferSize > 0 {
                    let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
                    let mut needed = 0u32;
                    let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                    if dup
                        .GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr() as *mut _, &mut needed, &mut shape)
                        .is_ok()
                    {
                        if let Err(e) = self.cursor.set_shape(&self.device, &shape, &buf) {
                            log::debug!("imleç şekli: {e:#}");
                        }
                        changed = true;
                    }
                }
            }
            drop(resource);
            let _ = dup.ReleaseFrame();

            if !changed || !self.has_image {
                return Ok(None);
            }
            self.compose_and_convert()?;

            let ts = if info.LastPresentTime != 0 {
                clock::qpc_to_us(info.LastPresentTime)
            } else if info.LastMouseUpdateTime != 0 {
                clock::qpc_to_us(info.LastMouseUpdateTime)
            } else {
                clock::now_us()
            };
            Ok(Some(ts))
        }
    }

    fn reopen(&mut self) -> Result<()> {
        let retry_later = || {
            std::thread::sleep(REOPEN_RETRY);
            Ok(())
        };
        // Look the virtual monitor up again instead of reusing the old output: a topology change
        // can move it to another source (Clone → Extend gives it a source of its own, and the old
        // GDI name then belongs to the laptop panel). Mid-change it may be briefly inactive.
        let v = match self.locate {
            Some(find) => match find()? {
                Some(v) => v,
                None => return retry_later(),
            },
            None => display::VirtualDisplay { gdi_name: self.gdi_name.clone(), cloned: false },
        };
        let Ok((adapter, output, _, _)) = find_output(&v.gdi_name) else {
            return retry_later();
        };
        unsafe {
            let l = adapter.GetDesc1()?.AdapterLuid;
            if (l.LowPart, l.HighPart) != self.adapter_luid {
                bail!("sanal ekran başka bir GPU'ya geçti ({}); oturum yeniden başlatılmalı", v.gdi_name);
            }
            let Ok(d) = output.DuplicateOutput(&self.device) else {
                return retry_later();
            };
            let mode = d.GetDesc().ModeDesc;
            if mode.Width != self.width || mode.Height != self.height {
                bail!(
                    "sanal ekran çözünürlüğü değişti ({}x{} → {}x{}); oturum yeniden başlatılmalı",
                    self.width,
                    self.height,
                    mode.Width,
                    mode.Height
                );
            }
            if v.gdi_name != self.gdi_name {
                log::info!("Sanal ekran {} → {} kaynağına taşındı; yakalama oradan sürüyor", self.gdi_name, v.gdi_name);
                self.gdi_name = v.gdi_name;
            }
            self.output = output;
            self.dup = Some(d);
            self.last_update = std::time::Instant::now();
        }
        Ok(())
    }

    fn compose_and_convert(&mut self) -> Result<()> {
        unsafe {
            self.ctx.CopyResource(&self.composed, &self.desktop);
            self.cursor.draw(&self.ctx, &self.composed_rtv, self.width, self.height);
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(self.vp_in.clone())),
                ..Default::default()
            };
            let streams = [stream];
            let r = self.video_ctx.VideoProcessorBlt(&self.vp, &self.vp_out, 0, &streams);
            let [mut stream] = streams;
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r.context("VideoProcessorBlt")
        }
    }

    /// QSV path: GPU copy of the NV12 frame into the encoder's surface.
    pub fn copy_nv12_to(&self, dst: &ID3D11Texture2D, subresource: u32) {
        unsafe {
            let src_box = D3D11_BOX { left: 0, top: 0, front: 0, right: self.width, bottom: self.height, back: 1 };
            self.ctx.CopySubresourceRegion(dst, subresource, 0, 0, 0, &self.nv12, 0, Some(&src_box));
        }
    }

    /// NVENC path: read the NV12 frame back to system memory (iGPU memory is
    /// system RAM, so this is a cheap copy) for the encoder on the other GPU.
    pub fn read_nv12(&mut self, planes: Nv12Planes<'_>) -> Result<()> {
        if self.staging.is_none() {
            self.staging = Some(tex2d(
                &self.device,
                self.width,
                self.height,
                DXGI_FORMAT_NV12,
                0,
                D3D11_USAGE_STAGING,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?);
        }
        let staging = self.staging.as_ref().unwrap();
        let (w, h) = (self.width as usize, self.height as usize);
        unsafe {
            self.ctx.CopyResource(staging, &self.nv12);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            for row in 0..h {
                let src = std::slice::from_raw_parts(base.add(row * pitch), w);
                planes.y[row * planes.y_stride..row * planes.y_stride + w].copy_from_slice(src);
            }
            let uv_base = base.add(pitch * h);
            for row in 0..h / 2 {
                let src = std::slice::from_raw_parts(uv_base.add(row * pitch), w);
                planes.uv[row * planes.uv_stride..row * planes.uv_stride + w].copy_from_slice(src);
            }
            self.ctx.Unmap(staging, 0);
        }
        Ok(())
    }
}
