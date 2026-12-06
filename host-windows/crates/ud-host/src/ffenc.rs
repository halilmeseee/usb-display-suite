//! Safe wrappers over `csrc/ud_ffmpeg.c`.

use std::ffi::{c_char, c_void, CStr};
use std::ptr::{self, NonNull};

use anyhow::{bail, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

#[repr(C)]
struct UdPacket {
    data: *const u8,
    size: i32,
    pts: i64,
    keyframe: i32,
}

impl UdPacket {
    fn empty() -> Self {
        Self { data: ptr::null(), size: 0, pts: 0, keyframe: 0 }
    }
}

extern "C" {
    fn ud_ff_init(verbose: i32);
    fn ud_ff_version() -> *const c_char;
    fn ud_ff_strerror(code: i32, buf: *mut c_char, len: i32);
    fn ud_venc_available(backend: i32) -> i32;

    fn ud_venc_open(
        backend: i32,
        d3d11_device: *mut c_void,
        w: i32,
        h: i32,
        fps: i32,
        kbps: i32,
        out: *mut *mut c_void,
        err: *mut c_char,
        errlen: i32,
    ) -> i32;
    fn ud_venc_qsv_begin_frame(e: *mut c_void, texture: *mut *mut c_void, subresource: *mut i32) -> i32;
    fn ud_venc_sw_begin_frame(e: *mut c_void, y: *mut *mut u8, ys: *mut i32, uv: *mut *mut u8, uvs: *mut i32) -> i32;
    fn ud_venc_submit(e: *mut c_void, pts_us: i64, force_idr: i32) -> i32;
    fn ud_venc_receive(e: *mut c_void, pkt: *mut UdPacket) -> i32;
    fn ud_venc_close(e: *mut c_void);

    fn ud_aenc_open(
        sample_rate: i32,
        channels: i32,
        bitrate: i32,
        frame_ms: i32,
        out: *mut *mut c_void,
        frame_size: *mut i32,
        err: *mut c_char,
        errlen: i32,
    ) -> i32;
    fn ud_aenc_submit(e: *mut c_void, samples: *const f32, nb_samples: i32, pts: i64) -> i32;
    fn ud_aenc_receive(e: *mut c_void, pkt: *mut UdPacket) -> i32;
    fn ud_aenc_close(e: *mut c_void);
}

pub fn init(verbose: bool) {
    unsafe { ud_ff_init(verbose as i32) }
}

pub fn version() -> String {
    unsafe { CStr::from_ptr(ud_ff_version()).to_string_lossy().into_owned() }
}

fn av_err(code: i32) -> String {
    let mut buf = [0 as c_char; 128];
    unsafe {
        ud_ff_strerror(code, buf.as_mut_ptr(), buf.len() as i32);
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

fn check(code: i32, what: &str) -> Result<i32> {
    if code < 0 {
        bail!("{what}: {} ({code})", av_err(code));
    }
    Ok(code)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Intel Quick Sync, `hevc_qsv` (zero-copy from the capture device)
    Qsv,
    /// NVIDIA NVENC, `hevc_nvenc`
    Nvenc,
    /// AMD AMF, `hevc_amf`
    Amf,
    /// Software H.264, `libx264` (last resort; the client must accept h264)
    X264,
}

impl Backend {
    /// Automatic probe order: fastest hardware HEVC first, software last.
    pub const PROBE_ORDER: [Backend; 4] = [Backend::Qsv, Backend::Nvenc, Backend::Amf, Backend::X264];

    fn raw(self) -> i32 {
        match self {
            Backend::Qsv => 0,
            Backend::Nvenc => 1,
            Backend::Amf => 2,
            Backend::X264 => 3,
        }
    }

    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Backend::Qsv => "hevc_qsv",
            Backend::Nvenc => "hevc_nvenc",
            Backend::Amf => "hevc_amf",
            Backend::X264 => "libx264",
        }
    }

    /// Codec name used in PROTOCOL `config.video.codec`.
    pub fn codec(self) -> &'static str {
        match self {
            Backend::X264 => "h264",
            _ => "hevc",
        }
    }

    /// Input frames live in system memory (`begin_sw_frame`) rather than a D3D11 texture.
    pub fn uses_sw_frames(self) -> bool {
        self != Backend::Qsv
    }

    /// Parses `qsv|nvenc|amf|x264` (also the FFmpeg encoder names).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "qsv" | "hevc_qsv" => Some(Backend::Qsv),
            "nvenc" | "hevc_nvenc" => Some(Backend::Nvenc),
            "amf" | "hevc_amf" => Some(Backend::Amf),
            "x264" | "libx264" | "h264" => Some(Backend::X264),
            _ => None,
        }
    }

    pub fn available(self) -> bool {
        unsafe { ud_venc_available(self.raw()) != 0 }
    }
}

pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

pub struct Nv12Planes<'a> {
    pub y: &'a mut [u8],
    pub y_stride: usize,
    pub uv: &'a mut [u8],
    pub uv_stride: usize,
}

pub struct VideoEncoder {
    raw: NonNull<c_void>,
    backend: Backend,
    height: u32,
}

// The encoder is created and used on the video thread only; moving it is fine.
unsafe impl Send for VideoEncoder {}

impl VideoEncoder {
    /// `device` must be the capture device (Intel iGPU) for QSV; unused for the system-memory backends.
    pub fn open(backend: Backend, device: Option<&ID3D11Device>, width: u32, height: u32, fps: u32, kbps: u32) -> Result<Self> {
        let mut out = ptr::null_mut();
        let mut err = [0 as c_char; 512];
        let dev = device.map_or(ptr::null_mut(), |d| d.as_raw());
        let rc = unsafe {
            ud_venc_open(
                backend.raw(),
                dev,
                width as i32,
                height as i32,
                fps as i32,
                kbps as i32,
                &mut out,
                err.as_mut_ptr(),
                err.len() as i32,
            )
        };
        if rc < 0 {
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            bail!("{} açılamadı: {msg}", backend.ffmpeg_name());
        }
        Ok(Self { raw: NonNull::new(out).expect("non-null encoder"), backend, height })
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// QSV: the D3D11 texture (+ array slice) that backs the next input frame.
    pub fn begin_hw_frame(&mut self) -> Result<(ID3D11Texture2D, u32)> {
        let mut tex = ptr::null_mut();
        let mut sub = 0i32;
        check(unsafe { ud_venc_qsv_begin_frame(self.raw.as_ptr(), &mut tex, &mut sub) }, "QSV frame alloc")?;
        let texture = unsafe { ID3D11Texture2D::from_raw_borrowed(&tex) }
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("QSV frame has no D3D11 texture"))?;
        Ok((texture, sub as u32))
    }

    /// NVENC / AMF / x264: writable system-memory NV12 planes for the next input frame.
    pub fn begin_sw_frame(&mut self) -> Result<Nv12Planes<'_>> {
        let (mut y, mut ys, mut uv, mut uvs) = (ptr::null_mut(), 0i32, ptr::null_mut(), 0i32);
        check(unsafe { ud_venc_sw_begin_frame(self.raw.as_ptr(), &mut y, &mut ys, &mut uv, &mut uvs) }, "NV12 frame")?;
        let h = self.height as usize;
        unsafe {
            Ok(Nv12Planes {
                y: std::slice::from_raw_parts_mut(y, ys as usize * h),
                y_stride: ys as usize,
                uv: std::slice::from_raw_parts_mut(uv, uvs as usize * h.div_ceil(2)),
                uv_stride: uvs as usize,
            })
        }
    }

    pub fn submit(&mut self, pts_us: u64, force_idr: bool) -> Result<()> {
        check(unsafe { ud_venc_submit(self.raw.as_ptr(), pts_us as i64, force_idr as i32) }, "avcodec_send_frame")?;
        Ok(())
    }

    pub fn receive(&mut self) -> Result<Option<EncodedPacket>> {
        let mut data = Vec::new();
        Ok(self.receive_into(&mut data)?.map(|(_, keyframe)| EncodedPacket { data, keyframe }))
    }

    /// Like [`Self::receive`], but copies the packet into `buf` (cleared first; a pooled buffer
    /// keeps its capacity). Returns (pts, keyframe).
    pub fn receive_into(&mut self, buf: &mut Vec<u8>) -> Result<Option<(i64, bool)>> {
        let mut p = UdPacket::empty();
        let rc = check(unsafe { ud_venc_receive(self.raw.as_ptr(), &mut p) }, "avcodec_receive_packet")?;
        if rc == 1 {
            return Ok(None);
        }
        buf.clear();
        buf.extend_from_slice(unsafe { std::slice::from_raw_parts(p.data, p.size as usize) });
        Ok(Some((p.pts, p.keyframe != 0)))
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        unsafe { ud_venc_close(self.raw.as_ptr()) }
    }
}

pub struct OpusEncoder {
    raw: NonNull<c_void>,
    frame_size: usize,
    channels: usize,
}

unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    pub fn open(sample_rate: u32, channels: u32, bitrate: u32, frame_ms: u32) -> Result<Self> {
        let mut out = ptr::null_mut();
        let mut frame_size = 0i32;
        let mut err = [0 as c_char; 512];
        let rc = unsafe {
            ud_aenc_open(
                sample_rate as i32,
                channels as i32,
                bitrate as i32,
                frame_ms as i32,
                &mut out,
                &mut frame_size,
                err.as_mut_ptr(),
                err.len() as i32,
            )
        };
        if rc < 0 {
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            bail!("libopus açılamadı: {msg}");
        }
        Ok(Self { raw: NonNull::new(out).unwrap(), frame_size: frame_size as usize, channels: channels as usize })
    }

    /// Samples per channel per Opus packet (480 for 10 ms at 48 kHz).
    pub fn frame_size(&self) -> usize {
        self.frame_size
    }

    pub fn submit(&mut self, interleaved: &[f32], pts: i64) -> Result<()> {
        assert_eq!(interleaved.len(), self.frame_size * self.channels);
        check(
            unsafe { ud_aenc_submit(self.raw.as_ptr(), interleaved.as_ptr(), self.frame_size as i32, pts) },
            "opus send_frame",
        )?;
        Ok(())
    }

    /// Copies the next Opus packet into `buf` (cleared first). `false` when none is ready.
    pub fn receive_into(&mut self, buf: &mut Vec<u8>) -> Result<bool> {
        let mut p = UdPacket::empty();
        let rc = check(unsafe { ud_aenc_receive(self.raw.as_ptr(), &mut p) }, "opus receive_packet")?;
        if rc == 1 {
            return Ok(false);
        }
        buf.clear();
        buf.extend_from_slice(unsafe { std::slice::from_raw_parts(p.data, p.size as usize) });
        Ok(true)
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe { ud_aenc_close(self.raw.as_ptr()) }
    }
}
