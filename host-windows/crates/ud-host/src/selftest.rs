//! `ud-host --self-test`: exercises GPU selection, capture → encode and WASAPI → Opus on a
//! monitor of the selected GPU (gpu_select), without the driver or a tablet.

use std::fs::File;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use ud_protocol::{annexb, flags, packet_type};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

use crate::capture::Capturer;
use crate::gpu::{self, wide_to_string, EncoderPolicy};
use crate::gpu_select;
use crate::session::{Mode, Shared};
use crate::{audio, video, Options};

/// First desktop output of the adapter with this vendor id.
fn vendor_output(vendor: u32) -> Result<String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            if adapter.GetDesc1()?.VendorId != vendor {
                continue;
            }
            if let Ok(output) = adapter.EnumOutputs(0) {
                return Ok(wide_to_string(&output.GetDesc()?.DeviceName));
            }
        }
    }
    bail!("seçilen GPU'ya bağlı bir monitör yok (MUX/Advanced Optimus dGPU modunda olabilir)")
}

pub fn run(opts: &Options) -> Result<()> {
    // 1) Power policy (must not wake the dGPU).
    let before = gpu::nvidia_power_state();
    let render = gpu_select::render_adapter()?.context("donanım GPU bulunamadı")?;
    let mut policy = EncoderPolicy::new(opts.encoder, render.info.vendor_id);
    let first = policy.decide();
    thread::sleep(Duration::from_millis(1500));
    let second = policy.decide();
    log::info!("[policy] RTX güç durumu {before:?} → karar {} / {}", first.ffmpeg_name(), second.ffmpeg_name());

    // 2) Raw encoder throughput on the current desktop image.
    let gdi = match vendor_output(render.info.vendor_id) {
        Ok(g) => g,
        Err(e) => {
            log::warn!("{e:#}; birincil ekran kullanılıyor");
            crate::display::primary_gdi_name().context("birincil ekran yok")?
        }
    };
    let fps = 120;
    let mut cap = Capturer::new(&gdi, fps)?;
    log::info!("[capture] {gdi} {}x{} @ {}", cap.width, cap.height, cap.adapter_name);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !cap.has_image() && Instant::now() < deadline {
        cap.acquire(50)?;
    }
    if !cap.has_image() {
        bail!("Desktop Duplication ilk kareyi vermedi");
    }
    let kbps = 40_000;
    let probe_mode = Mode { width: cap.width, height: cap.height, fps, bitrate_kbps: kbps };
    let mut enc = video::open_first(&video::candidates(opts.encoder, second), &cap, &probe_mode, &["hevc", "h264"])?;
    let backend = enc.backend();
    let path = std::env::temp_dir().join(format!("ud-selftest.{}", backend.codec()));
    let mut file = File::create(&path)?;
    let n = 240u64;
    let (mut bytes, mut keys, mut first_ok) = (0usize, 0usize, false);
    let t0 = Instant::now();
    for i in 0..n {
        if enc.backend().uses_sw_frames() {
            let planes = enc.begin_sw_frame()?;
            cap.read_nv12(planes)?;
        } else {
            let (tex, sub) = enc.begin_hw_frame()?;
            cap.copy_nv12_to(&tex, sub);
        }
        enc.submit(i * 1_000_000 / fps as u64, i == 120)?;
        while let Some(p) = enc.receive()? {
            if bytes == 0 {
                first_ok = p.keyframe && annexb::parameter_sets(backend.codec(), &p.data).is_some();
            }
            keys += p.keyframe as usize;
            bytes += p.data.len();
            file.write_all(&p.data)?;
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    log::info!(
        "[encode] {}: {n} kare {secs:.2} s → {:.0} fps, ort. {:.1} KB/kare, {keys} keyframe, ilk paket IDR+VPS/SPS/PPS: {first_ok}",
        enc.backend().ffmpeg_name(),
        n as f64 / secs,
        bytes as f64 / n as f64 / 1024.0
    );
    log::info!("[encode] çıktı: {} (ffplay ile açılabilir)", path.display());
    drop(enc);
    drop(cap);

    // 3) The real video thread for 2 s (event-driven capture + forced IDR).
    let shared = Arc::new(Shared::new(None));
    let (tx, rx) = mpsc::sync_channel(256);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (start_tx, start_rx) = mpsc::channel();
    let mode = Mode { width: 0, height: 0, fps, bitrate_kbps: kbps };
    let vt = {
        let (shared, tx, gdi, choice) = (shared.clone(), tx.clone(), gdi.clone(), opts.encoder);
        thread::spawn(move || video::run(gdi, mode, choice, vec!["hevc", "h264"], shared, tx, ready_tx, start_rx))
    };
    let info = ready_rx.recv_timeout(Duration::from_secs(10)).context("video hazır değil")??;
    let _ = start_tx.send(());
    thread::sleep(Duration::from_millis(500));
    shared.force_keyframe.store(true, Ordering::Release);

    // 4) Audio thread in parallel.
    let (aready_tx, aready_rx) = mpsc::channel();
    let (astart_tx, astart_rx) = mpsc::channel();
    let at = {
        let (shared, tx) = (shared.clone(), tx.clone());
        thread::spawn(move || audio::run(shared, tx, aready_tx, astart_rx))
    };
    let audio_cfg = aready_rx.recv_timeout(Duration::from_secs(5)).ok().flatten();
    let _ = astart_tx.send(());
    thread::sleep(Duration::from_millis(1500));
    shared.abort();
    drop(tx);
    let _ = vt.join();
    let _ = at.join();

    let (mut v, mut vk, mut a) = (0, 0, 0);
    while let Ok(p) = rx.try_recv() {
        match p.packet_type {
            packet_type::VIDEO => {
                v += 1;
                if p.flags & flags::KEYFRAME != 0 {
                    vk += 1;
                    if annexb::parameter_sets(info.backend.codec(), &p.payload).is_none() {
                        log::warn!("[stream] keyframe paketinde VPS/SPS/PPS eksik!");
                    }
                }
            }
            packet_type::AUDIO => a += 1,
            _ => {}
        }
    }
    log::info!(
        "[stream] {} {}x{}: {v} video paketi ({vk} keyframe), {a} Opus paketi (ses yapılandırması: {:?})",
        info.backend.ffmpeg_name(),
        info.width,
        info.height,
        audio_cfg.map(|c| format!("{} Hz {} kanal {} ms", c.sample_rate, c.channels, c.frame_ms))
    );
    if a == 0 {
        log::info!("[stream] Opus paketi yok: test sırasında sistem sesi çalmıyorsa normaldir");
    }
    match audio::volume_report() {
        Ok(r) => log::info!("[volume] {r}"),
        Err(e) => log::warn!("[volume] {e:#}"),
    }
    match crate::input::self_test(&gdi) {
        Ok(r) => log::info!("[input] {r}"),
        Err(e) => log::warn!("[input] {e:#}"),
    }
    log::info!("[policy] test sonrası RTX güç durumu: {:?}", gpu::nvidia_power_state());
    Ok(())
}
