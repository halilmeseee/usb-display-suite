//! Video thread: capture → (QSV | NVENC | AMF | x264) → VIDEO packets.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError};
use std::sync::Arc;

use anyhow::{Context, Result};
use ud_protocol::{annexb, flags, packet_type};

use crate::capture::Capturer;
use crate::clock;
use crate::ffenc::{Backend, VideoEncoder};
use crate::gpu::{EncoderChoice, EncoderPolicy};
use crate::pacer::FramePacer;
use crate::session::{Mode, OutPacket, Shared};

/// Encoder reopens in a row before the session gives up.
const MAX_ENCODER_RESETS: u32 = 3;
/// Latest-frame-wins: with this many VIDEO packets still waiting for the writer, new P-frames
/// are dropped and an IDR is requested instead of letting latency pile up during heavy motion.
/// The writer then discards everything older than that IDR (session::drop_stale_video).
const MAX_VIDEO_BACKLOG: usize = 3;
/// Minimum gap between backlog-triggered IDRs.
const BACKLOG_IDR_COOLDOWN: std::time::Duration = std::time::Duration::from_millis(500);

pub struct VideoReady {
    pub width: u32,
    pub height: u32,
    pub backend: Backend,
}

fn open_encoder(backend: Backend, cap: &Capturer, mode: &Mode) -> Result<VideoEncoder> {
    let device = (backend == Backend::Qsv).then(|| cap.device());
    VideoEncoder::open(backend, device, cap.width, cap.height, mode.fps, mode.bitrate_kbps)
}

/// Backends to try, in order. A fixed choice (`--encoder` / `UD_ENCODER`) is tried alone;
/// `auto` tries the policy's pick first, then the rest of `Backend::PROBE_ORDER`.
pub(crate) fn candidates(choice: EncoderChoice, preferred: Backend) -> Vec<Backend> {
    match choice {
        EncoderChoice::Fixed(b) => vec![b],
        EncoderChoice::Auto => {
            std::iter::once(preferred).chain(Backend::PROBE_ORDER.into_iter().filter(|&b| b != preferred)).collect()
        }
    }
}

/// Opens the first backend in `order` that works on this machine: a real `avcodec_open2` on the
/// capture size is the hardware test (a missing GPU/driver/runtime DLL fails here).
/// Backends whose codec the client did not advertise (`codecs`, e.g. `h264` for libx264) are skipped.
pub(crate) fn open_first(order: &[Backend], cap: &Capturer, mode: &Mode, codecs: &[&str]) -> Result<VideoEncoder> {
    let mut tried = Vec::new();
    for &b in order {
        if !codecs.contains(&b.codec()) {
            log::debug!("{}: istemci {} desteklemiyor, atlandı", b.ffmpeg_name(), b.codec());
            continue;
        }
        if !b.available() {
            log::debug!("{}: bu FFmpeg derlemesinde yok", b.ffmpeg_name());
            tried.push(format!("{} (derlemede yok)", b.ffmpeg_name()));
            continue;
        }
        match open_encoder(b, cap, mode) {
            Ok(e) => {
                if tried.is_empty() {
                    log::info!("Kodlayıcı seçildi: {}", b.ffmpeg_name());
                } else {
                    log::info!("Kodlayıcı seçildi: {} (başarısız: {})", b.ffmpeg_name(), tried.join(", "));
                }
                return Ok(e);
            }
            Err(e) => {
                log::warn!("{} donanım testi başarısız: {e:#}", b.ffmpeg_name());
                tried.push(b.ffmpeg_name().to_string());
            }
        }
    }
    anyhow::bail!("çalışan video kodlayıcı yok (denenen: {})", if tried.is_empty() { "-".into() } else { tried.join(", ") })
}

#[allow(clippy::too_many_arguments)] // thread entry: session state handed over once
pub fn run(
    gdi_name: String,
    mode: Mode,
    choice: EncoderChoice,
    codecs: Vec<&'static str>,
    shared: Arc<Shared>,
    tx: SyncSender<OutPacket>,
    ready: Sender<Result<VideoReady>>,
    start: Receiver<()>,
) {
    let setup = || -> Result<(Capturer, VideoEncoder, EncoderPolicy)> {
        let cap = Capturer::new(&gdi_name, mode.fps)?;
        let mut policy = EncoderPolicy::new(choice, cap.vendor);
        let preferred = policy.decide();
        let enc = open_first(&candidates(choice, preferred), &cap, &mode, &codecs)?;
        if enc.backend() != preferred || !matches!(enc.backend(), Backend::Qsv | Backend::Nvenc) {
            // The policy's pick does not work here: stop the QSV/NVENC runtime switching.
            policy.disable_switching();
        }
        Ok((cap, enc, policy))
    };
    let (mut cap, mut enc, mut policy) = match setup() {
        Ok(v) => {
            let _ = ready.send(Ok(VideoReady { width: v.0.width, height: v.0.height, backend: v.1.backend() }));
            v
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    log::info!(
        "Video: {}x{}@{} {} kbps, kodlayıcı {}",
        cap.width,
        cap.height,
        mode.fps,
        mode.bitrate_kbps,
        enc.backend().ffmpeg_name()
    );
    if start.recv().is_err() {
        return; // session aborted before streaming
    }
    if let Err(e) = stream(&mut cap, &mut enc, &mut policy, &mode, &shared, &tx) {
        log::error!("video: {e:#}");
    }
    shared.abort();
}

fn stream(
    cap: &mut Capturer,
    enc: &mut VideoEncoder,
    policy: &mut EncoderPolicy,
    mode: &Mode,
    shared: &Shared,
    tx: &SyncSender<OutPacket>,
) -> Result<()> {
    let mut last_ts = 0u64;
    let mut param_sets: Option<Vec<u8>> = None;
    // After a dropped packet, P-frames reference missing data: skip until the next IDR.
    let mut wait_for_idr = false;
    // Consecutive encoder failures; each one reopens the encoder.
    let mut encoder_failures = 0u32;
    let mut last_backlog_idr: Option<std::time::Instant> = None;
    let mut stats = (std::time::Instant::now(), 0u32, 0usize); // (since, frames, bytes)
    let mut gui_stats = (std::time::Instant::now(), 0u32, 0usize); // same, 1 s window for the GUI
    // Encode no faster than the mode's refresh rate (tablet panel); see pacer.rs.
    let mut pacer = FramePacer::new(mode.fps);
    log::info!("Kare hızı sınırı: {} fps (aralık {} µs)", mode.fps, pacer.interval().as_micros());

    while !shared.stop.load(Ordering::Relaxed) {
        if policy.is_auto() && policy.due() {
            let want = policy.decide();
            if want != enc.backend() {
                match open_encoder(want, cap, mode) {
                    Ok(new) => {
                        param_sets = None; // the new encoder's VPS/SPS/PPS differ
                        log::info!("Kodlayıcı değişti: {} → {}", enc.backend().ffmpeg_name(), new.backend().ffmpeg_name());
                        *enc = new; // a fresh encoder starts with an IDR
                    }
                    Err(e) => {
                        log::warn!("kodlayıcı değiştirilemedi: {e:#}; otomatik geçiş kapatıldı");
                        policy.disable_switching();
                    }
                }
            }
        }

        if gui_stats.0.elapsed().as_secs() >= 1 {
            let secs = gui_stats.0.elapsed().as_secs_f64();
            crate::status::emit(crate::status::json!({
                "ev": "fps",
                "fps": (gui_stats.1 as f64 / secs).round(),
                "mbps": (gui_stats.2 as f64 * 8.0 / secs / 1e5).round() / 10.0,
            }));
            gui_stats = (std::time::Instant::now(), 0, 0);
        }
        if stats.0.elapsed().as_secs() >= 5 {
            let secs = stats.0.elapsed().as_secs_f64();
            log::info!("Video: {:.0} fps, {:.1} Mbit/s", stats.1 as f64 / secs, stats.2 as f64 * 8.0 / secs / 1e6);
            stats = (std::time::Instant::now(), 0, 0);
        }
        pacer.wait();
        let force = shared.force_keyframe.swap(false, Ordering::AcqRel);
        let acquired = cap.acquire(8)?;
        if cap.take_reset() {
            // Duplication was re-created (Win+Shift+S, UAC...): the next frame goes out as an IDR,
            // and the writer drops every queued frame older than it (drop_stale_video).
            shared.force_keyframe.store(true, Ordering::Release);
        }
        let ts = match acquired {
            Some(ts) => ts,
            // Static screen but a keyframe was requested: re-encode the last image.
            None if force && cap.has_image() => clock::now_us(),
            None => {
                if force {
                    shared.force_keyframe.store(true, Ordering::Release);
                }
                continue;
            }
        };
        let ts = ts.max(last_ts + 1);
        last_ts = ts;
        pacer.frame_taken(std::time::Instant::now());

        if enc.backend().uses_sw_frames() {
            let planes = enc.begin_sw_frame()?;
            cap.read_nv12(planes)?;
        } else {
            let (tex, sub) = enc.begin_hw_frame()?;
            cap.copy_nv12_to(&tex, sub);
        }
        if let Err(e) = enc.submit(ts, force) {
            // A rejected frame (e.g. QSV dropping an IDR that overflows its HRD buffer) must not
            // end the session: that detaches the virtual monitor and resets the display layout.
            // A fresh encoder starts with an IDR, which is what the client is waiting for anyway.
            encoder_failures += 1;
            if encoder_failures > MAX_ENCODER_RESETS {
                return Err(e).context("encode (kodlayıcı tekrar tekrar başarısız)");
            }
            log::warn!("encode: {e:#}; kodlayıcı yeniden açılıyor ({encoder_failures}/{MAX_ENCODER_RESETS})");
            // Same codec only: the client was already configured for it (config.video.codec).
            // A fixed --encoder never falls over to another backend.
            let (old, codec) = (enc.backend(), enc.backend().codec());
            let order: Vec<Backend> = match policy.choice() {
                EncoderChoice::Fixed(b) => vec![b],
                EncoderChoice::Auto => std::iter::once(old)
                    .chain(Backend::PROBE_ORDER.into_iter().filter(|b| *b != old && b.codec() == codec))
                    .collect(),
            };
            *enc = open_first(&order, cap, mode, &[codec]).context("kodlayıcı yeniden açılamadı")?;
            if enc.backend() != old {
                param_sets = None;
                policy.disable_switching(); // do not switch back to the backend that just failed
            }
            wait_for_idr = true;
            shared.force_keyframe.store(true, Ordering::Release);
            continue;
        }
        encoder_failures = 0;

        loop {
            // Pooled buffer: the writer returns it after the socket write (no per-frame malloc).
            let mut data = shared.pool.get();
            let Some((pts, encoder_key)) = enc.receive_into(&mut data)? else {
                shared.pool.put(data);
                break;
            };
            let codec = enc.backend().codec();
            let key = encoder_key || annexb::contains_idr(codec, &data);
            if key {
                // PROTOCOL §3.1: every keyframe carries VPS+SPS+PPS (H.264: SPS+PPS) in-band.
                match annexb::parameter_sets(codec, &data) {
                    Some(ps) => param_sets = Some(ps),
                    None => {
                        if let Some(ps) = &param_sets {
                            let mut v = shared.pool.get();
                            v.extend_from_slice(ps);
                            v.extend_from_slice(&data);
                            shared.pool.put(std::mem::replace(&mut data, v));
                        } else {
                            log::warn!("IDR paketinde parametre kümeleri (VPS/SPS/PPS) yok");
                        }
                    }
                }
                wait_for_idr = false;
            } else if wait_for_idr {
                shared.pool.put(data);
                continue;
            }
            // Cooldown: back-to-back IDRs on a slow link would only make the backlog worse.
            if !key
                && shared.video_queued.load(Ordering::Acquire) >= MAX_VIDEO_BACKLOG
                && last_backlog_idr.is_none_or(|t| t.elapsed() >= BACKLOG_IDR_COOLDOWN)
            {
                last_backlog_idr = Some(std::time::Instant::now());
                log::debug!("video birikmesi (≥{MAX_VIDEO_BACKLOG} kare); P-kare atlandı, IDR isteniyor");
                wait_for_idr = true;
                shared.force_keyframe.store(true, Ordering::Release);
                shared.pool.put(data);
                continue;
            }
            stats.1 += 1;
            stats.2 += data.len();
            gui_stats.1 += 1;
            gui_stats.2 += data.len();
            let packet = OutPacket {
                packet_type: packet_type::VIDEO,
                flags: if key { flags::KEYFRAME } else { 0 },
                timestamp_us: pts.max(0) as u64,
                payload: data,
            };
            // Count before sending so the writer's decrement can never underflow.
            shared.video_queued.fetch_add(1, Ordering::AcqRel);
            match tx.try_send(packet) {
                Ok(()) => {}
                Err(TrySendError::Full(p)) => {
                    shared.video_queued.fetch_sub(1, Ordering::AcqRel);
                    shared.pool.put(p.payload);
                    log::debug!("gönderim kuyruğu dolu; kare atlandı, IDR isteniyor");
                    wait_for_idr = true;
                    shared.force_keyframe.store(true, Ordering::Release);
                }
                Err(TrySendError::Disconnected(_)) => return Ok(()),
            }
        }
    }
    Ok(())
}
