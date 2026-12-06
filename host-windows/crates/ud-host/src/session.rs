//! One client connection: handshake (PROTOCOL §4), streaming, teardown.

use std::io::{BufWriter, ErrorKind, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use ud_protocol::{
    error_code, packet_type, read_packet, read_packet_into, write_packet, Config, ControlMessage, ErrorMessage, Hello, Pong, ProtocolError,
    VideoConfig, PROTOCOL_VERSION,
};

use crate::driver_ctl::{Driver, VirtualMonitor};
use crate::{audio, clock, display, gpu, gpu_select, input, status, vdd, video, DisplayChoice, Options};

const HELLO_TIMEOUT: Duration = Duration::from_secs(3);
/// Client pings every second (§5.3); 5 s of silence means the link is dead.
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// ~0.25 s of 120 fps video; when full, video frames are dropped (then IDR).
const OUT_QUEUE: usize = 32;

#[derive(Debug, Clone, Copy)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

pub struct OutPacket {
    pub packet_type: u8,
    pub flags: u8,
    pub timestamp_us: u64,
    pub payload: Vec<u8>,
}

impl OutPacket {
    pub fn control(msg: &ControlMessage) -> Self {
        Self { packet_type: packet_type::CONTROL, flags: 0, timestamp_us: clock::now_us(), payload: msg.to_payload() }
    }
}

/// Recycled packet payload buffers. Encoders copy each packet into a buffer from here and the
/// writer hands it back after the socket write, so steady-state streaming does no heap
/// allocation per frame (a fresh 100-300 KB video buffer per frame means new, zeroed pages).
#[derive(Default)]
pub struct BufPool(Mutex<Vec<Vec<u8>>>);

/// Buffers kept for reuse: enough for the writer queue plus the frames in flight.
const POOL_MAX_BUFFERS: usize = 48;
/// Larger buffers (an unusually big keyframe) are freed instead of pinning memory.
const POOL_MAX_CAPACITY: usize = 4 * 1024 * 1024;

impl BufPool {
    /// An empty buffer, recycled when one is available.
    pub fn get(&self) -> Vec<u8> {
        self.0.lock().ok().and_then(|mut p| p.pop()).unwrap_or_default()
    }

    pub fn put(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 || buf.capacity() > POOL_MAX_CAPACITY {
            return;
        }
        buf.clear();
        if let Ok(mut p) = self.0.lock() {
            if p.len() < POOL_MAX_BUFFERS {
                p.push(buf);
            }
        }
    }
}

pub struct Shared {
    pub stop: AtomicBool,
    pub force_keyframe: AtomicBool,
    /// VIDEO packets queued for the writer but not yet written (latest-frame-wins backpressure).
    pub video_queued: AtomicUsize,
    pub pool: BufPool,
    socket: Option<TcpStream>,
}

impl Shared {
    pub fn new(socket: Option<TcpStream>) -> Self {
        Self {
            stop: AtomicBool::new(false),
            force_keyframe: AtomicBool::new(false),
            video_queued: AtomicUsize::new(0),
            pool: BufPool::default(),
            socket,
        }
    }

    /// Ends the session from any thread (also unblocks the reader).
    pub fn abort(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(s) = &self.socket {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// Virtual monitor kept across sessions. A short USB/ADB drop ends the TCP session, but detaching
/// the monitor would make Windows tear down and rebuild the display layout (windows move, the
/// laptop screen flickers, Extend can fall back). So the monitor stays attached for a grace
/// period and the next session with the same mode reuses it.
pub struct MonitorSlot {
    attached: Option<AttachedMonitor>,
    idle_since: Option<Instant>,
}

struct AttachedMonitor {
    _monitor: VirtualMonitor, // dropping it detaches the display
    width: u32,
    height: u32,
    fps: u32,
}

impl MonitorSlot {
    pub fn new() -> Self {
        Self { attached: None, idle_since: None }
    }

    /// A session ended; the grace period starts now.
    pub fn session_ended(&mut self) {
        if self.attached.is_some() && self.idle_since.is_none() {
            self.idle_since = Some(Instant::now());
        }
    }

    /// Time left before an idle monitor is detached (None: nothing to expire).
    pub fn time_left(&self, grace: Duration) -> Option<Duration> {
        self.idle_since.filter(|_| self.attached.is_some()).map(|t| grace.saturating_sub(t.elapsed()))
    }

    /// Detaches the monitor once it has been idle for `grace`.
    pub fn expire(&mut self, grace: Duration) {
        if self.time_left(grace) == Some(Duration::ZERO) {
            log::info!("{grace:?} içinde yeniden bağlanılmadı; sanal ekran kaldırılıyor");
            self.attached = None;
            self.idle_since = None;
        }
    }
}

/// Attaches (or reuses) the virtual monitor for `mode` and returns its GDI source name.
fn prepare_monitor(slot: &mut MonitorSlot, driver: &Arc<Driver>, mode: &Mode) -> Result<String> {
    slot.idle_since = None;
    if let Some(m) = &slot.attached {
        if (m.width, m.height, m.fps) == (mode.width, mode.height, mode.fps) {
            if let Some(v) = display::find_virtual_display()? {
                log::info!("Sanal ekran korunuyor ({}x{}@{}, {}); yeniden takılmadı", m.width, m.height, m.fps, v.gdi_name);
                return Ok(v.gdi_name);
            }
            // Attached but not on the desktop (e.g. "PC screen only" was chosen): bring it back.
            return display::wait_for_extended_display(Duration::from_secs(8));
        }
        log::info!("Mod değişti ({}x{}@{} → {}x{}@{}); sanal ekran yeniden takılıyor", m.width, m.height, m.fps, mode.width, mode.height, mode.fps);
        slot.attached = None;
    }
    // Render on the GPU gpu_select picks (laptop: the iGPU, so the dGPU sleeps).
    let render = gpu_select::render_adapter()?.context("donanım GPU bulunamadı")?.info;
    let monitor = VirtualMonitor::attach(driver, mode.width, mode.height, mode.fps, render.luid)?;
    slot.attached = Some(AttachedMonitor { _monitor: monitor, width: mode.width, height: mode.height, fps: mode.fps });
    let gdi = display::wait_for_extended_display(Duration::from_secs(8))?;
    if let Err(e) = display::set_mode(&gdi, mode.width, mode.height, mode.fps) {
        log::warn!("{e:#}");
    }
    Ok(gdi)
}

/// Picks and prepares the monitor to stream and returns its GDI source name.
///
/// `auto`: signed VirtualDrivers VDD → legacy UD IDD (`driver-idd`, needs test signing) →
/// an active secondary monitor → the primary screen mirrored (if `mirror_fallback`).
fn prepare_display(slot: &mut MonitorSlot, driver: Option<&Arc<Driver>>, opts: &Options, mode: &Mode) -> Result<String> {
    let choice = opts.display;
    if matches!(choice, DisplayChoice::Auto | DisplayChoice::Vdd) {
        if let Some(gdi) = vdd::prepare(mode)? {
            return Ok(gdi);
        }
        if choice == DisplayChoice::Vdd {
            log::warn!("Virtual Display Driver ekranı bulunamadı ({})", vdd::settings_path().display());
        }
    }
    if matches!(choice, DisplayChoice::Auto | DisplayChoice::Idd) {
        match driver {
            Some(d) => return prepare_monitor(slot, d, mode),
            None if choice == DisplayChoice::Idd => log::warn!("UD IDD sürücüsü (legacy) yüklü değil"),
            None => {}
        }
    }
    if matches!(choice, DisplayChoice::Auto | DisplayChoice::Secondary) {
        if let Some(v) = display::find_secondary_display()? {
            log::info!("Sanal ekran yok; etkin ikincil ekran {} yakalanıyor", v.gdi_name);
            return Ok(v.gdi_name);
        }
    }
    // The mirror fallback applies to `auto` only: an explicit --display vdd|idd|secondary fails instead.
    if choice == DisplayChoice::Mirror || (choice == DisplayChoice::Auto && opts.mirror_fallback) {
        let primary = display::primary_gdi_name().context("birincil ekran bulunamadı")?;
        if choice != DisplayChoice::Mirror {
            log::warn!("Sanal/ikincil ekran bulunamadı; birincil ekran {primary} ayna modunda yakalanıyor");
        }
        return Ok(primary);
    }
    bail!(
        "yakalanacak ekran yok: Virtual Display Driver'ı kurun (https://github.com/VirtualDrivers/Virtual-Display-Driver) \
         veya --mirror ile birincil ekranı yansıtın"
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// Connected but no hello: the app is not listening yet (adb forward accepts anyway).
    NoHello,
    Closed,
}

fn send_error_now(stream: &mut TcpStream, code: &str, message: impl Into<String>) {
    let msg = ControlMessage::Error(ErrorMessage { code: code.into(), message: message.into() });
    let _ = write_packet(stream, packet_type::CONTROL, 0, clock::now_us(), &msg.to_payload());
    let _ = stream.flush();
}

fn read_hello(stream: &mut TcpStream) -> Result<Option<Hello>> {
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let pkt = match read_packet(stream) {
        Ok(p) => p,
        Err(ProtocolError::Io(e))
            if matches!(
                e.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::WouldBlock
                    | ErrorKind::TimedOut
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
            ) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e.into()),
    };
    if pkt.header.packet_type != packet_type::CONTROL {
        bail!("ilk paket CONTROL değil (tip 0x{:02X})", pkt.header.packet_type);
    }
    match ControlMessage::from_payload(&pkt.payload)? {
        ControlMessage::Hello(h) => Ok(Some(h)),
        other => bail!("ilk mesaj hello değil: {other:?}"),
    }
}

pub fn choose_mode(hello: &Hello, opts: &Options) -> Mode {
    let (mut w, mut h) = opts.resolution.unwrap_or((hello.display.width, hello.display.height));
    if w < h {
        std::mem::swap(&mut w, &mut h);
    }
    // Encoders want even dimensions; keep within what the driver accepts.
    let w = (w.clamp(640, 7680)) & !1;
    let h = (h.clamp(480, 4320)) & !1;
    let client_fps = hello.display.refresh_rates.iter().copied().find(|r| (24..=240).contains(r)).unwrap_or(60);
    let fps = opts.fps.map_or(client_fps, |f| f.min(client_fps));
    // ~0.08 bit/pixel: 2560x1600@120 ≈ 39 Mbps.
    let auto = (w as u64 * h as u64 * fps as u64 * 8 / 100 / 1000) as u32;
    let mut cap = opts.max_bitrate_kbps;
    if let Some(client_max) = hello.video.max_bitrate_kbps {
        cap = cap.min(client_max);
    }
    Mode { width: w, height: h, fps, bitrate_kbps: auto.clamp(4_000, cap.max(4_000)) }
}

/// Latest-frame-wins: drops VIDEO packets older than the newest keyframe in `batch`.
/// Everything before an IDR is useless to the decoder once the IDR is sent; audio and control stay.
/// Returns how many video packets were dropped.
fn drop_stale_video(batch: &mut Vec<OutPacket>) -> usize {
    let is_video = |p: &OutPacket| p.packet_type == packet_type::VIDEO;
    let Some(last_key) =
        batch.iter().rposition(|p| is_video(p) && p.flags & ud_protocol::flags::KEYFRAME != 0)
    else {
        return 0;
    };
    let mut i = 0;
    let mut dropped = 0;
    batch.retain(|p| {
        let stale = i < last_key && is_video(p);
        i += 1;
        dropped += stale as usize;
        !stale
    });
    dropped
}

fn writer_loop(stream: TcpStream, rx: Receiver<OutPacket>, shared: Arc<Shared>) {
    let mut w = BufWriter::with_capacity(512 * 1024, stream);
    let mut batch: Vec<OutPacket> = Vec::with_capacity(OUT_QUEUE);
    let result = (|| -> std::io::Result<()> {
        while let Ok(first) = rx.recv() {
            batch.push(first);
            loop {
                match rx.try_recv() {
                    Ok(next) => batch.push(next),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            let dropped = drop_stale_video(&mut batch);
            if dropped > 0 {
                shared.video_queued.fetch_sub(dropped, Ordering::AcqRel);
                log::debug!("gönderim: IDR öncesi {dropped} eski video karesi atıldı");
            }
            for p in batch.drain(..) {
                if p.packet_type == packet_type::VIDEO {
                    shared.video_queued.fetch_sub(1, Ordering::AcqRel);
                }
                write_packet(&mut w, p.packet_type, p.flags, p.timestamp_us, &p.payload)?;
                shared.pool.put(p.payload);
            }
            w.flush()?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        if !shared.stop.load(Ordering::Relaxed) {
            log::info!("gönderim hatası: {e}");
        }
    }
    shared.abort();
}

fn reader_loop(stream: &mut TcpStream, tx: &SyncSender<OutPacket>, shared: &Shared, gdi: &str, opts: &Options) -> Result<()> {
    stream.set_read_timeout(Some(IDLE_TIMEOUT))?;
    // Synthetic pen/touch devices are created on the first INPUT packet and removed (pointers
    // lifted) when the session ends.
    let mut injector: Option<input::Injector> = None;
    let mut payload = Vec::with_capacity(512);
    while !shared.stop.load(Ordering::Relaxed) {
        let header = match read_packet_into(stream, &mut payload) {
            Ok(h) => h,
            Err(_) if shared.stop.load(Ordering::Relaxed) => return Ok(()),
            Err(ProtocolError::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                bail!("istemci {IDLE_TIMEOUT:?} boyunca sessiz kaldı (ping yok)")
            }
            Err(ProtocolError::Io(e)) if e.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if header.packet_type == packet_type::INPUT {
            injector.get_or_insert_with(|| input::Injector::new(gdi.to_owned(), opts.pen, opts.touch)).handle(&payload);
            continue;
        }
        if header.packet_type != packet_type::CONTROL {
            continue; // unknown types are skipped (§2.2)
        }
        match ControlMessage::from_payload(&payload) {
            Ok(ControlMessage::Ping(p)) => {
                let pong = ControlMessage::Pong(Pong { seq: p.seq, client_time_us: p.client_time_us, host_time_us: clock::now_us() });
                if tx.send(OutPacket::control(&pong)).is_err() {
                    return Ok(());
                }
            }
            Ok(ControlMessage::RequestKeyframe) => {
                log::debug!("istemci keyframe istedi");
                shared.force_keyframe.store(true, Ordering::Release);
            }
            Ok(ControlMessage::Error(e)) => bail!("istemci hatası: {} {}", e.code, e.message),
            Ok(ControlMessage::Hello(_)) => log::warn!("oturum sırasında gelen hello yok sayıldı"),
            Ok(_) => {}
            Err(e) => log::warn!("bozuk CONTROL mesajı yok sayıldı: {e}"),
        }
    }
    Ok(())
}

pub fn run(mut stream: TcpStream, driver: Option<&Arc<Driver>>, opts: &Options, slot: &mut MonitorSlot) -> Result<SessionEnd> {
    stream.set_nodelay(true)?;
    let Some(hello) = read_hello(&mut stream)? else {
        return Ok(SessionEnd::NoHello);
    };
    log::info!(
        "hello: {} {} — {}x{} {:?} Hz, video {:?}, ses {:?}",
        hello.device.as_ref().map(|d| d.manufacturer.as_str()).unwrap_or("?"),
        hello.device.as_ref().map(|d| d.model.as_str()).unwrap_or("?"),
        hello.display.width,
        hello.display.height,
        hello.display.refresh_rates,
        hello.video.codecs,
        hello.audio.codecs
    );

    if hello.version != PROTOCOL_VERSION {
        send_error_now(&mut stream, error_code::UNSUPPORTED_VERSION, format!("host supports version {PROTOCOL_VERSION} only"));
        bail!("desteklenmeyen protokol sürümü {}", hello.version);
    }
    let client_codec = |name: &str| hello.video.codecs.iter().any(|c| c.eq_ignore_ascii_case(name));
    let codecs: Vec<&'static str> = ["hevc", "h264"].into_iter().filter(|c| client_codec(c)).collect();
    if codecs.is_empty() {
        send_error_now(&mut stream, error_code::UNSUPPORTED_CODEC, "host sends hevc or h264 only");
        bail!("istemci HEVC/H.264 desteklemiyor");
    }
    if let gpu::EncoderChoice::Fixed(b) = opts.encoder {
        if !codecs.contains(&b.codec()) {
            send_error_now(&mut stream, error_code::UNSUPPORTED_CODEC, format!("host encoder {} needs {}", b.ffmpeg_name(), b.codec()));
            bail!("--encoder {} için istemci {} desteklemiyor", b.ffmpeg_name(), b.codec());
        }
    }
    let mode = choose_mode(&hello, opts);
    let want_audio = opts.audio && hello.audio.codecs.iter().any(|c| c.eq_ignore_ascii_case("opus"));

    // 1) Monitor to stream: VDD, legacy IDD (reused if it survived a short disconnect), secondary or mirror.
    let gdi = match prepare_display(slot, driver, opts, &mode) {
        Ok(v) => v,
        Err(e) => {
            send_error_now(&mut stream, error_code::DISPLAY_FAILED, format!("{e:#}"));
            return Err(e);
        }
    };
    // Scale only our own virtual monitor: never a real secondary screen or the mirrored primary.
    if let Some(pct) = opts.scale {
        if display::is_virtual_display(&gdi) {
            match display::set_dpi_scale(&gdi, pct) {
                Ok(()) => log::info!("Ekran ölçeği: {gdi} = %{pct}"),
                Err(e) => log::warn!("ekran ölçeği %{pct} uygulanamadı: {e:#}"),
            }
        } else {
            log::info!("Ekran ölçeği %{pct} atlandı: {gdi} sanal ekran değil");
        }
    }

    // 2) Capture/encoder threads; they report readiness, then wait for "start".
    let shared = Arc::new(Shared::new(Some(stream.try_clone()?)));
    let (tx, rx) = mpsc::sync_channel::<OutPacket>(OUT_QUEUE);

    let (vready_tx, vready_rx) = mpsc::channel();
    let (vstart_tx, vstart_rx) = mpsc::channel();
    let video_thread = {
        let (shared, tx, gdi, choice) = (shared.clone(), tx.clone(), gdi.clone(), opts.encoder);
        thread::Builder::new()
            .name("video".into())
            .spawn(move || video::run(gdi, mode, choice, codecs, shared, tx, vready_tx, vstart_rx))?
    };
    let (aready_tx, aready_rx) = mpsc::channel();
    let (astart_tx, astart_rx) = mpsc::channel();
    let audio_thread = if want_audio {
        let (shared, tx) = (shared.clone(), tx.clone());
        Some(thread::Builder::new().name("audio".into()).spawn(move || audio::run(shared, tx, aready_tx, astart_rx))?)
    } else {
        drop(aready_tx);
        None
    };

    let teardown = |shared: &Shared, threads: Vec<thread::JoinHandle<()>>| {
        shared.abort();
        for t in threads {
            let _ = t.join();
        }
    };

    let video_info = match vready_rx.recv_timeout(SETUP_TIMEOUT) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            send_error_now(&mut stream, error_code::DISPLAY_FAILED, format!("{e:#}"));
            teardown(&shared, [Some(video_thread), audio_thread].into_iter().flatten().collect());
            return Err(e.context("video kurulumu"));
        }
        Err(_) => {
            send_error_now(&mut stream, error_code::INTERNAL, "video setup timed out");
            teardown(&shared, [Some(video_thread), audio_thread].into_iter().flatten().collect());
            return Err(anyhow!("video kurulumu zaman aşımı"));
        }
    };
    let audio_cfg = if want_audio { aready_rx.recv_timeout(SETUP_TIMEOUT).ok().flatten() } else { None };

    // 3) config, then start streaming (config is guaranteed to be the first packet).
    let writer_thread = {
        let (socket, shared) = (stream.try_clone()?, shared.clone());
        thread::Builder::new().name("writer".into()).spawn(move || writer_loop(socket, rx, shared))?
    };
    let config = ControlMessage::Config(Config {
        version: PROTOCOL_VERSION,
        video: VideoConfig {
            codec: video_info.backend.codec().into(),
            width: video_info.width,
            height: video_info.height,
            fps: mode.fps,
            bitrate_kbps: mode.bitrate_kbps,
        },
        audio: audio_cfg.clone(),
    });
    let _ = tx.send(OutPacket::control(&config));
    log::info!(
        "Akış başladı: {}x{}@{} {} kbps ({}), ses: {}",
        video_info.width,
        video_info.height,
        mode.fps,
        mode.bitrate_kbps,
        video_info.backend.ffmpeg_name(),
        if audio_cfg.is_some() { "opus" } else { "yok" }
    );
    let tablet = hello
        .device
        .as_ref()
        .map(|d| format!("{} {}", d.manufacturer, d.model).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Android tablet".into());
    status::emit(status::json!({
        "ev": "session",
        "tablet": tablet,
        "width": video_info.width,
        "height": video_info.height,
        "fps": mode.fps,
        "encoder": video_info.backend.ffmpeg_name(),
        "bitrate_kbps": mode.bitrate_kbps,
        "audio": audio_cfg.is_some(),
    }));
    let _ = vstart_tx.send(());
    let _ = astart_tx.send(());

    // 4) Read control messages until the connection drops.
    let result = reader_loop(&mut stream, &tx, &shared, &gdi, opts);
    drop(tx);
    teardown(&shared, [Some(video_thread), audio_thread, Some(writer_thread)].into_iter().flatten().collect());
    // The virtual monitor stays attached (MonitorSlot); the caller starts its grace period.
    match result {
        Ok(()) => log::info!("Bağlantı kapandı"),
        Err(e) => log::warn!("Bağlantı koptu: {e:#}"),
    }
    Ok(SessionEnd::Closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ud_protocol::{AudioCaps, DisplayInfo, VideoCaps};

    fn hello(w: u32, h: u32, rates: Vec<u32>, max: Option<u32>) -> Hello {
        Hello {
            version: 1,
            device: None,
            display: DisplayInfo { width: w, height: h, refresh_rates: rates, density_dpi: None },
            video: VideoCaps { codecs: vec!["hevc".into()], max_bitrate_kbps: max },
            audio: AudioCaps { codecs: vec!["opus".into()] },
        }
    }

    fn opts() -> Options {
        Options {
            encoder: gpu::EncoderChoice::Auto,
            display: DisplayChoice::Auto,
            mirror_fallback: true,
            max_bitrate_kbps: 80_000,
            fps: None,
            audio: true,
            adb_path: None,
            launch_app: true,
            verbose: false,
            self_test: false,
            vdd_preset: Vec::new(),
            resolution: None,
            scale: None,
            pen: true,
            touch: true,
            gui: false,
        }
    }

    #[test]
    fn picks_client_preferred_rate_and_landscape() {
        let m = choose_mode(&hello(1600, 2560, vec![120, 60], None), &opts());
        assert_eq!((m.width, m.height, m.fps), (2560, 1600, 120));
        assert!((35_000..=45_000).contains(&m.bitrate_kbps), "{}", m.bitrate_kbps);
    }

    #[test]
    fn respects_client_bitrate_cap_and_odd_sizes() {
        let m = choose_mode(&hello(2561, 1601, vec![500, 90], Some(20_000)), &opts());
        assert_eq!((m.width, m.height, m.fps), (2560, 1600, 90));
        assert_eq!(m.bitrate_kbps, 20_000);
    }

    #[test]
    fn resolution_option_overrides_tablet_size() {
        let o = Options { resolution: Some((1920, 1080)), ..opts() };
        let m = choose_mode(&hello(1752, 2800, vec![120], None), &o);
        assert_eq!((m.width, m.height, m.fps), (1920, 1080, 120));
    }

    #[test]
    fn fps_option_caps_but_never_raises_refresh_rate() {
        let o = Options { fps: Some(60), ..opts() };
        assert_eq!(choose_mode(&hello(2560, 1600, vec![120, 60], None), &o).fps, 60);
        let o = Options { fps: Some(144), ..opts() };
        assert_eq!(choose_mode(&hello(2560, 1600, vec![120, 60], None), &o).fps, 120);
    }

    fn pkt(packet_type: u8, flags: u8, ts: u64) -> OutPacket {
        OutPacket { packet_type, flags, timestamp_us: ts, payload: Vec::new() }
    }

    #[test]
    fn stale_video_before_newest_idr_is_dropped() {
        use ud_protocol::flags::KEYFRAME;
        let mut b = vec![
            pkt(packet_type::VIDEO, 0, 1),
            pkt(packet_type::AUDIO, 0, 2),
            pkt(packet_type::VIDEO, KEYFRAME, 3),
            pkt(packet_type::VIDEO, 0, 4),
            pkt(packet_type::VIDEO, KEYFRAME, 5),
            pkt(packet_type::VIDEO, 0, 6),
        ];
        assert_eq!(drop_stale_video(&mut b), 3);
        let ts: Vec<u64> = b.iter().map(|p| p.timestamp_us).collect();
        assert_eq!(ts, vec![2, 5, 6]);
    }

    #[test]
    fn buffer_pool_reuses_capacity_and_bounds_memory() {
        let pool = BufPool::default();
        let mut b = pool.get();
        b.extend_from_slice(&[1u8; 1000]);
        let ptr = b.as_ptr();
        pool.put(b);
        let again = pool.get();
        assert!(again.is_empty(), "recycled buffers come back cleared");
        assert_eq!(again.as_ptr(), ptr, "same allocation reused");
        assert!(again.capacity() >= 1000);

        pool.put(Vec::with_capacity(POOL_MAX_CAPACITY + 1));
        pool.put(Vec::new());
        assert_eq!(pool.get().capacity(), 0, "oversized and empty buffers are not kept");

        for _ in 0..POOL_MAX_BUFFERS + 10 {
            pool.put(Vec::with_capacity(16));
        }
        assert_eq!(pool.0.lock().unwrap().len(), POOL_MAX_BUFFERS);
    }

    #[test]
    fn no_keyframe_keeps_everything() {
        let mut b = vec![pkt(packet_type::VIDEO, 0, 1), pkt(packet_type::VIDEO, 0, 2)];
        assert_eq!(drop_stale_video(&mut b), 0);
        assert_eq!(b.len(), 2);
    }
}
