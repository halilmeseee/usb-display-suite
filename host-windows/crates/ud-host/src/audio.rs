//! Audio thread: WASAPI loopback → Opus 48 kHz stereo → AUDIO packets.
//!
//! Source endpoint selection (see [`select_endpoint`]):
//! 1. `UD_AUDIO_DEVICE` env var (case-insensitive substring of the endpoint name),
//! 2. a virtual "tablet speaker" render endpoint ("USB Display Tablet", VB-Cable "CABLE Input", …):
//!    the user picks it in the Windows sound menu and only that stream goes to the tablet,
//! 3. otherwise the default render endpoint (whole system mix, previous behaviour).

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ud_protocol::{packet_type, AudioConfig};
use windows::core::GUID;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};

use crate::clock;
use crate::ffenc::OpusEncoder;
use crate::session::{OutPacket, Shared};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
pub const FRAME_MS: u32 = 10;
const BITRATE: u32 = 128_000;

const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// 20 ms WASAPI buffer, in 100 ns units.
const BUFFER_HNS: i64 = 200_000;
/// Re-anchor packet timestamps only on a real gap (loopback goes quiet during silence). QPC jitter
/// of a few ms must not move them: every jump looks like A/V skew to the client, which then drops
/// audio (audible crackle).
const REANCHOR_GAP_US: u64 = 40_000;
/// QPC jitter tolerated before an empty-queue forward jump counts as a silence gap.
const REANCHOR_JITTER_US: u64 = 15_000;

/// PKEY_Device_FriendlyName (defined here to avoid the FunctionDiscovery feature).
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
/// Name scripts/install-driver.ps1 gives the virtual output endpoint.
pub const TABLET_ENDPOINT_NAME: &str = "USB Display Tablet";
/// Virtual render endpoints we capture from, in priority order (lower-case substrings).
const VIRTUAL_ENDPOINT_HINTS: &[&str] =
    &["usb display tablet", "usb display", "cable input", "vb-audio", "virtual audio"];
/// Env var that forces a specific render endpoint (substring of its name).
const DEVICE_ENV: &str = "UD_AUDIO_DEVICE";

pub fn config() -> AudioConfig {
    AudioConfig { codec: "opus".into(), sample_rate: SAMPLE_RATE, channels: CHANNELS, frame_ms: FRAME_MS }
}

pub(crate) struct ComGuard;
impl ComGuard {
    pub(crate) fn init() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Channels in the captured buffers (we keep the first two).
    src_channels: usize,
    /// Master volume / mute of the captured endpoint. Loopback delivers the mix *before* the
    /// endpoint volume, so the volume keys and the taskbar slider only reach the tablet if we
    /// apply it ourselves.
    volume: Option<IAudioEndpointVolume>,
}

/// How often the endpoint volume is re-read.
const VOLUME_POLL: Duration = Duration::from_millis(20);

/// Linear amplitude Windows applies for the endpoint's current volume, 0.0 when muted.
/// The dB level matches what the speakers do; the 0..1 "scalar" is an audio-taper slider
/// position (50 % on the slider is about -10 dB, not half amplitude). The scalar is only the
/// fallback when the dB value is unavailable.
fn endpoint_gain(v: &IAudioEndpointVolume) -> Option<f32> {
    unsafe {
        if v.GetMute().ok()?.as_bool() {
            return Some(0.0);
        }
        match v.GetMasterVolumeLevel() {
            Ok(db) => Some(db_to_gain(db)),
            Err(_) => v.GetMasterVolumeLevelScalar().ok().map(|s| s.clamp(0.0, 1.0)),
        }
    }
}

/// `--self-test`: name, volume and mute of the endpoint ud-host would capture.
pub fn volume_report() -> Result<String> {
    std::thread::spawn(|| -> Result<String> {
        let _com = ComGuard::init()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let (device, name, _) = select_endpoint(&enumerator)?;
            let v: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let db = v.GetMasterVolumeLevel()?;
            let scalar = v.GetMasterVolumeLevelScalar()?;
            let mute = v.GetMute()?.as_bool();
            let gain = endpoint_gain(&v).unwrap_or(1.0);
            Ok(format!(
                "\"{name}\": kaydırıcı {:.0} %, {db:.1} dB, sessiz: {mute} → tablete uygulanan kazanç {gain:.3}",
                scalar * 100.0
            ))
        }
    })
    .join()
    .map_err(|_| anyhow::anyhow!("ses düzeyi testi çöktü"))?
}

fn db_to_gain(db: f32) -> f32 {
    if db <= -96.0 { 0.0 } else { 10f32.powf(db / 20.0).min(1.0) }
}

/// Multiplies interleaved stereo samples by a gain ramping linearly from `from` to `to` across
/// the block (no zipper noise when the slider moves). Unity gain is a no-op.
fn apply_gain(samples: &mut [f32], from: f32, to: f32) {
    if from == 1.0 && to == 1.0 {
        return;
    }
    let frames = samples.len() / CHANNELS as usize;
    if from == to || frames == 0 {
        samples.iter_mut().for_each(|s| *s *= to);
        return;
    }
    let step = (to - from) / frames as f32;
    for (i, frame) in samples.as_chunks_mut::<{ CHANNELS as usize }>().0.iter_mut().enumerate() {
        let g = from + step * (i + 1) as f32;
        frame.iter_mut().for_each(|s| *s *= g);
    }
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
        let text = PropVariantToStringAlloc(&value).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        });
        let _ = PropVariantClear(&mut value);
        text
    }
}

/// Index of the first name matching a hint; earlier hints win.
fn pick_by_hints(names: &[String], hints: &[&str]) -> Option<usize> {
    hints.iter().find_map(|h| names.iter().position(|n| n.to_lowercase().contains(h)))
}

/// Picks the render endpoint to loop back from: (device, friendly name, is_virtual).
fn select_endpoint(enumerator: &IMMDeviceEnumerator) -> Result<(IMMDevice, String, bool)> {
    unsafe {
        let collection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut devices = Vec::new();
        let mut names = Vec::new();
        for i in 0..collection.GetCount()? {
            if let Ok(d) = collection.Item(i) {
                names.push(friendly_name(&d).unwrap_or_default());
                devices.push(d);
            }
        }
        if let Ok(wanted) = std::env::var(DEVICE_ENV) {
            let wanted = wanted.trim().to_lowercase();
            match pick_by_hints(&names, &[wanted.as_str()]) {
                Some(i) => return Ok((devices.swap_remove(i), names.swap_remove(i), true)),
                None => log::warn!("{DEVICE_ENV}={wanted:?} ile eşleşen ses çıkışı yok; otomatik seçime dönülüyor"),
            }
        }
        if let Some(i) = pick_by_hints(&names, VIRTUAL_ENDPOINT_HINTS) {
            return Ok((devices.swap_remove(i), names.swap_remove(i), true));
        }
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).context("varsayılan ses çıkışı yok")?;
        let name = friendly_name(&device).unwrap_or_else(|| "varsayılan".into());
        Ok((device, name, false))
    }
}

fn open_loopback() -> Result<Loopback> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (device, name, is_virtual) = select_endpoint(&enumerator)?;
        if is_virtual {
            log::info!("Ses: tablet hoparlörü \"{name}\" yakalanıyor; Windows ses menüsünde bu çıkışı seçin");
        } else {
            log::info!(
                "Ses: sanal tablet hoparlörü yok, sistem karışımı yakalanıyor. Ayrı \"{TABLET_ENDPOINT_NAME}\" \
                 çıkışı için (yönetici): powershell -ExecutionPolicy Bypass -File scripts\\install-driver.ps1 -AudioOnly"
            );
        }

        // 1) Ask WASAPI to convert the mix to 48 kHz float stereo for us.
        let wanted = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * CHANNELS * 4,
                nBlockAlign: (CHANNELS * 4) as u16,
                wBitsPerSample: 32,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
            dwChannelMask: 0x3, // FL | FR
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let converted = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            BUFFER_HNS,
            0,
            &wanted as *const _ as *const WAVEFORMATEX,
            None,
        );
        let (client, src_channels) = match converted {
            Ok(()) => (client, CHANNELS as usize),
            Err(e) => {
                // 2) Fall back to the native mix format if it is already 48 kHz float.
                log::debug!("WASAPI otomatik dönüştürme reddedildi ({e}); karışım biçimi deneniyor");
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let mix = client.GetMixFormat()?;
                let fmt: WAVEFORMATEX = std::ptr::read_unaligned(mix);
                let is_float = fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                    || (fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE && {
                        let ext: WAVEFORMATEXTENSIBLE = std::ptr::read_unaligned(mix as *const WAVEFORMATEXTENSIBLE);
                        let sub = ext.SubFormat;
                        sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
                    });
                let ok = is_float && fmt.wBitsPerSample == 32 && fmt.nSamplesPerSec == SAMPLE_RATE && fmt.nChannels >= 2;
                let channels = fmt.nChannels as usize;
                let r = if ok {
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, BUFFER_HNS, 0, mix, None)
                } else {
                    Ok(())
                };
                CoTaskMemFree(Some(mix as *const _));
                if !ok {
                    bail!(
                        "ses çıkışı {} Hz / {} kanal / {} bit; Windows ses ayarlarından 48000 Hz seçin",
                        { fmt.nSamplesPerSec },
                        { fmt.nChannels },
                        { fmt.wBitsPerSample }
                    );
                }
                r?;
                (client, channels)
            }
        };
        let capture: IAudioCaptureClient = client.GetService()?;
        log::info!("Ses: WASAPI loopback ({name}), {src_channels} kanal → Opus 48 kHz stereo");
        crate::status::emit(crate::status::json!({"ev": "audio", "device": name}));
        let volume = match device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
            Ok(v) => {
                if let Some(g) = endpoint_gain(&v) {
                    log::info!("Ses: Windows ses düzeyi tablete uygulanıyor (şu an {:.0} %)", g * 100.0);
                }
                Some(v)
            }
            Err(e) => {
                log::warn!("Ses: IAudioEndpointVolume yok ({e}); Windows ses düzeyi tableti etkilemez");
                None
            }
        };
        Ok(Loopback { client, capture, src_channels, volume })
    }
}

pub fn run(shared: Arc<Shared>, tx: SyncSender<OutPacket>, ready: Sender<Option<AudioConfig>>, start: Receiver<()>) {
    let _com = match ComGuard::init() {
        Ok(g) => g,
        Err(e) => {
            log::warn!("ses devre dışı: COM: {e:#}");
            let _ = ready.send(None);
            return;
        }
    };
    let setup = || -> Result<(Loopback, OpusEncoder)> {
        let lb = open_loopback()?;
        let enc = OpusEncoder::open(SAMPLE_RATE, CHANNELS, BITRATE, FRAME_MS)?;
        Ok((lb, enc))
    };
    let (lb, mut enc) = match setup() {
        Ok(v) => {
            let _ = ready.send(Some(config()));
            v
        }
        Err(e) => {
            log::warn!("ses devre dışı: {e:#}");
            let _ = ready.send(None);
            return;
        }
    };
    if start.recv().is_err() {
        return;
    }
    if let Err(e) = stream(&lb, &mut enc, &shared, &tx) {
        log::warn!("ses durdu: {e:#}");
    }
    unsafe {
        let _ = lb.client.Stop();
    }
}

fn stream(lb: &Loopback, enc: &mut OpusEncoder, shared: &Shared, tx: &SyncSender<OutPacket>) -> Result<()> {
    let frame = enc.frame_size();
    let chunk = frame * CHANNELS as usize;
    let frame_us = frame as u64 * 1_000_000 / SAMPLE_RATE as u64;
    let mut pending: Vec<f32> = Vec::with_capacity(chunk * 4);
    let mut pending_start_us = 0u64; // capture time of pending[0]
    let mut timestamps: VecDeque<u64> = VecDeque::new();
    let mut samples_in = 0i64;
    let mut gain = lb.volume.as_ref().and_then(endpoint_gain).unwrap_or(1.0);
    let mut target_gain = gain;
    // Last mute state reported to the GUI (Windows volume at 0 or muted).
    let mut muted = false;
    let mut volume_read = std::time::Instant::now();

    unsafe { lb.client.Start()? };
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(3));
        loop {
            let n = unsafe { lb.capture.GetNextPacketSize()? };
            if n == 0 {
                break;
            }
            let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
            unsafe { lb.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))? };
            let ts = clock::hns_to_us(qpc);
            let queued_us = (pending.len() / CHANNELS as usize) as u64 * 1_000_000 / SAMPLE_RATE as u64;
            // Re-anchor on the first buffer and after gaps (loopback goes quiet during silence).
            // Also re-anchor on a smaller forward jump while nothing is queued: a short silence gap
            // (10-40 ms) must not leave the timestamps lagging behind real time.
            let expected = pending_start_us + queued_us;
            let forward_gap = pending.is_empty() && ts > expected + REANCHOR_JITTER_US;
            if (samples_in == 0 && pending.is_empty()) || forward_gap || ts.abs_diff(expected) > REANCHOR_GAP_US {
                pending_start_us = ts.saturating_sub(queued_us);
            }
            if flags & AUDCLNT_BUFFERFLAGS_SILENT != 0 || data.is_null() {
                pending.resize(pending.len() + frames as usize * CHANNELS as usize, 0.0);
            } else {
                let src = unsafe { std::slice::from_raw_parts(data as *const f32, frames as usize * lb.src_channels) };
                for f in src.chunks_exact(lb.src_channels) {
                    pending.extend_from_slice(&f[..2]);
                }
            }
            unsafe { lb.capture.ReleaseBuffer(frames)? };
        }

        if let Some(v) = &lb.volume {
            if volume_read.elapsed() >= VOLUME_POLL {
                target_gain = endpoint_gain(v).unwrap_or(target_gain);
                if (target_gain == 0.0) != muted {
                    muted = target_gain == 0.0;
                    crate::status::emit(crate::status::json!({"ev": "volume", "muted": muted}));
                }
                volume_read = std::time::Instant::now();
            }
        }
        while pending.len() >= chunk {
            apply_gain(&mut pending[..chunk], gain, target_gain);
            gain = target_gain;
            enc.submit(&pending[..chunk], samples_in)?;
            samples_in += frame as i64;
            timestamps.push_back(pending_start_us);
            pending.drain(..chunk);
            pending_start_us += frame_us;
            loop {
                let mut opus = shared.pool.get();
                if !enc.receive_into(&mut opus)? {
                    shared.pool.put(opus);
                    break;
                }
                let ts = timestamps.pop_front().unwrap_or(pending_start_us);
                let pkt = OutPacket { packet_type: packet_type::AUDIO, flags: 0, timestamp_us: ts, payload: opus };
                match tx.try_send(pkt) {
                    Ok(()) => {}
                    // Audio drops are inaudible-ish; never block.
                    Err(TrySendError::Full(p)) => shared.pool.put(p.payload),
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn gain_from_db_and_mute_floor() {
        assert_eq!(db_to_gain(0.0), 1.0);
        assert!((db_to_gain(-6.0206) - 0.5).abs() < 1e-4);
        assert!((db_to_gain(-20.0) - 0.1).abs() < 1e-6);
        assert_eq!(db_to_gain(-100.0), 0.0);
        assert_eq!(db_to_gain(3.0), 1.0, "never amplifies");
    }

    #[test]
    fn gain_ramp_is_smooth_and_reaches_target() {
        let mut s = vec![1.0f32; 480 * 2];
        apply_gain(&mut s, 1.0, 0.0);
        assert_eq!(s[s.len() - 1], 0.0);
        assert_eq!(s[s.len() - 2], 0.0);
        assert!(s.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]), "both channels get the same gain");
        assert!(s.windows(2).all(|w| w[1] <= w[0]), "monotonic fade");
        assert!((s[0] - (1.0 - 1.0 / 480.0)).abs() < 1e-6);

        let mut muted = vec![0.7f32; 8];
        apply_gain(&mut muted, 0.0, 0.0);
        assert!(muted.iter().all(|&x| x == 0.0));

        let mut unity = vec![0.25f32; 8];
        apply_gain(&mut unity, 1.0, 1.0);
        assert!(unity.iter().all(|&x| x == 0.25));
    }

    #[test]
    fn virtual_endpoint_priority() {
        let n = names(&["Speakers (Realtek)", "CABLE Input (VB-Audio Virtual Cable)", "USB Display Tablet"]);
        assert_eq!(pick_by_hints(&n, VIRTUAL_ENDPOINT_HINTS), Some(2));
        let n = names(&["Speakers (Realtek)", "CABLE Input (VB-Audio Virtual Cable)"]);
        assert_eq!(pick_by_hints(&n, VIRTUAL_ENDPOINT_HINTS), Some(1));
        let n = names(&["Speakers (Realtek)", "Headphones"]);
        assert_eq!(pick_by_hints(&n, VIRTUAL_ENDPOINT_HINTS), None);
    }
}
