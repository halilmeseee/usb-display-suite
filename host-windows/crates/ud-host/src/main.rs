//! ud-host — USB Display Suite Windows host.
//!
//! Watches for a Samsung tablet on USB, sets up `adb forward`, launches the
//! Android app, and for each connection prepares a monitor in the tablet's mode
//! (signed VirtualDrivers VDD, legacy UD IDD, a secondary screen or the mirrored
//! primary) and streams HEVC/H.264 video + Opus audio (docs/PROTOCOL.md).

mod adb;
mod audio;
mod capture;
mod clock;
mod cursor;
mod display;
mod driver_ctl;
mod ffenc;
mod gpu;
mod gpu_select;
mod input;
mod pacer;
mod selftest;
mod session;
mod status;
mod usb_watch;
mod vdd;
mod video;

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::gpu::EncoderChoice;
use crate::session::{MonitorSlot, SessionEnd};

/// How long the virtual monitor survives without a session (USB/ADB hiccup, app restart).
const MONITOR_GRACE: Duration = Duration::from_secs(15);
/// The tablet is on USB but adb does not list it for this long: restart the adb server.
const ADB_STUCK_AFTER: Duration = Duration::from_secs(5);
const ADB_RESTART_INTERVAL: Duration = Duration::from_secs(20);

use crate::usb_watch::UsbEvent;

/// Which monitor is streamed (`--display`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayChoice {
    /// VDD → legacy UD IDD → secondary monitor → mirror (if allowed)
    Auto,
    /// VirtualDrivers Virtual Display Driver (signed; works with Secure Boot)
    Vdd,
    /// Our own `driver-idd` over IOCTL (legacy, needs test signing)
    Idd,
    /// Any active non-primary monitor
    Secondary,
    /// The primary screen (mirror)
    Mirror,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub encoder: EncoderChoice,
    pub display: DisplayChoice,
    /// Mirror the primary screen when no virtual/secondary monitor is found.
    pub mirror_fallback: bool,
    pub max_bitrate_kbps: u32,
    /// `--fps`: upper bound for the refresh rate (virtual monitor mode and frame pacer).
    pub fps: Option<u32>,
    pub audio: bool,
    pub adb_path: Option<PathBuf>,
    pub launch_app: bool,
    pub verbose: bool,
    pub self_test: bool,
    /// `--vdd-preset`: modes to add to vdd_settings.xml; ud-host exits afterwards (installer).
    pub vdd_preset: Vec<(u32, u32, u32)>,
    /// `--resolution WxH`: virtual monitor size instead of the tablet's native one.
    pub resolution: Option<(u32, u32)>,
    /// `--scale <percent>`: Windows display scale (DPI) of the streamed monitor.
    pub scale: Option<u32>,
    /// Inject S-Pen / touch input (`--no-pen`, `--no-touch` turn them off).
    pub pen: bool,
    pub touch: bool,
    /// `--gui`: run under UsbDisplay.exe (status lines on stdout, exit when stdin closes).
    pub gui: bool,
}

const USAGE: &str = "\
ud-host — USB Display Suite Windows host

KULLANIM: ud-host [seçenekler]

  --encoder auto|qsv|nvenc|amf|x264
                             Kodlayıcı (varsayılan: auto, ya da UD_ENCODER ortam değişkeni)
                             auto: hevc_qsv → hevc_nvenc → hevc_amf → libx264 sırasıyla
                             donanım testi; çalışan ilki seçilir. RTX uykudaysa QSV
                             çalıştığı sürece uyandırılmaz.
  --display auto|vdd|idd|secondary|mirror
                             Yakalanacak ekran (varsayılan: auto = VDD → UD IDD (legacy)
                             → ikincil ekran → birincil ekran aynası)
  --mirror                   --display mirror kısaltması
  --no-mirror-fallback       Sanal/ikincil ekran yoksa birincil ekranı yansıtma, hata ver
  --max-bitrate <kbps>       Üst bit hızı (varsayılan: 80000)
  --fps <n>                  Kare hızı üst sınırı (varsayılan: tabletin yenileme hızı, ör. 120);
                             sanal ekran modu ve kare hızı sınırlayıcı buna kilitlenir
  --resolution <GxY>         Sanal ekran çözünürlüğü (varsayılan: tabletin kendi çözünürlüğü),
                             örn. 1920x1080
  --scale <yüzde>            Sanal ekranın Windows ölçeği: 100|125|150|175|200|...
  --no-audio                 Ses gönderme
  --no-pen                   S-Pen girdisini Windows'a iletme
  --no-touch                 Dokunmatik girdiyi Windows'a iletme
  --gui                      UsbDisplay.exe altında çalış: stdout'a durum satırları (@ud {json}),
                             stdin kapanınca çık
  --adb <yol>                adb.exe yolu
  --no-launch                Android uygulamasını otomatik başlatma
  -v, --verbose              Ayrıntılı log
  --self-test                Sürücü/tablet olmadan yakalama, kodlama ve ses hattını dene
  --vdd-preset <GxY@Hz,...>  Modları vdd_settings.xml'e ekle ve çık (kurucu kullanır),
                             örn. 1920x1080@60,2560x1600@120
";

fn parse_args() -> Result<Options> {
    let mut o = Options {
        encoder: EncoderChoice::from_env(),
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
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--encoder" => {
                let v = args.next();
                o.encoder = match v.as_deref().and_then(EncoderChoice::parse) {
                    Some(c) => c,
                    None => bail!("--encoder auto|qsv|nvenc|amf|x264 bekleniyor, verilen: {v:?}"),
                }
            }
            "--display" => {
                o.display = match args.next().as_deref() {
                    Some("auto") => DisplayChoice::Auto,
                    Some("vdd") => DisplayChoice::Vdd,
                    Some("idd") => DisplayChoice::Idd,
                    Some("secondary") => DisplayChoice::Secondary,
                    Some("mirror") => DisplayChoice::Mirror,
                    other => bail!("--display auto|vdd|idd|secondary|mirror bekleniyor, verilen: {other:?}"),
                }
            }
            "--mirror" => o.display = DisplayChoice::Mirror,
            "--no-mirror-fallback" => o.mirror_fallback = false,
            "--max-bitrate" => o.max_bitrate_kbps = args.next().context("--max-bitrate <kbps>")?.parse()?,
            "--fps" => {
                let f: u32 = args.next().context("--fps <n>")?.parse()?;
                if !(24..=240).contains(&f) {
                    bail!("--fps 24..240 aralığında olmalı, verilen: {f}");
                }
                o.fps = Some(f);
            }
            "--resolution" => {
                let v = args.next().context("--resolution <GxY>")?;
                o.resolution = Some(parse_resolution(&v)?);
            }
            "--scale" => {
                let s: u32 = args.next().context("--scale <yüzde>")?.trim_end_matches('%').parse()?;
                if !display::DPI_SCALES.contains(&s) {
                    bail!("--scale {:?} değerlerinden biri olmalı, verilen: {s}", display::DPI_SCALES);
                }
                o.scale = Some(s);
            }
            "--no-audio" => o.audio = false,
            "--no-pen" => o.pen = false,
            "--no-touch" => o.touch = false,
            "--gui" => o.gui = true,
            "--adb" => o.adb_path = Some(args.next().context("--adb <yol>")?.into()),
            "--no-launch" => o.launch_app = false,
            "-v" | "--verbose" => o.verbose = true,
            "--self-test" => o.self_test = true,
            "--vdd-preset" => {
                let v = args.next().context("--vdd-preset <GxY@Hz,...>")?;
                o.vdd_preset = vdd::parse_modes(&v)?;
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            other => bail!("bilinmeyen argüman: {other}\n\n{USAGE}"),
        }
    }
    Ok(o)
}

/// `WxH` (also `WXH`), even sizes within what encoders and the VDD accept.
fn parse_resolution(v: &str) -> Result<(u32, u32)> {
    let (w, h) = v.trim().split_once(['x', 'X']).with_context(|| format!("--resolution GxY bekleniyor, verilen: {v}"))?;
    let (w, h): (u32, u32) = (w.trim().parse()?, h.trim().parse()?);
    if !(640..=7680).contains(&w) || !(480..=4320).contains(&h) {
        bail!("--resolution 640x480..7680x4320 aralığında olmalı, verilen: {v}");
    }
    Ok((w & !1, h & !1))
}

fn main() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(2);
        }
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(if opts.verbose { "debug" } else { "info" }))
        .format_timestamp_millis()
        .init();
    if opts.gui {
        status::enable();
        status::emit(status::json!({"ev": "state", "state": "starting"}));
    }
    if !opts.vdd_preset.is_empty() {
        match vdd::add_presets(&opts.vdd_preset) {
            Ok(n) => log::info!("VDD: {n} değişiklik {} dosyasına yazıldı", vdd::settings_path().display()),
            Err(e) => {
                log::error!("{e:#}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(e) = run(opts) {
        log::error!("{e:#}");
        std::process::exit(1);
    }
}

struct DeviceState {
    present: bool,
    serial_hint: Option<String>,
    /// Launch the app on the next attempt (startup / USB arrival only, so a
    /// user who closes the app on the tablet is not fought every few seconds).
    need_launch: bool,
}

impl DeviceState {
    fn apply(&mut self, ev: UsbEvent) {
        match ev {
            UsbEvent::SamsungArrived { serial } => {
                log::info!("Samsung cihaz takıldı ({})", serial.as_deref().unwrap_or("seri no yok"));
                self.present = true;
                self.need_launch = true;
                if serial.is_some() {
                    self.serial_hint = serial;
                }
            }
            UsbEvent::SamsungRemoved { serial } => {
                log::info!("Samsung cihaz çıkarıldı ({})", serial.as_deref().unwrap_or("seri no yok"));
                self.present = !usb_watch::present_samsung_devices().is_empty();
            }
        }
    }
}

fn run(opts: Options) -> Result<()> {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    ffenc::init(opts.verbose);
    log::info!("ud-host {} — FFmpeg {}", env!("CARGO_PKG_VERSION"), ffenc::version());
    let compiled: Vec<&str> =
        ffenc::Backend::PROBE_ORDER.iter().filter(|b| b.available()).map(|b| b.ffmpeg_name()).collect();
    log::info!("FFmpeg kodlayıcıları: {} (seçim: {:?})", compiled.join(", "), opts.encoder);
    if let gpu::EncoderChoice::Fixed(b) = opts.encoder {
        if !b.available() {
            log::warn!("FFmpeg derlemesinde {} yok", b.ffmpeg_name());
        }
    }
    for a in gpu::enumerate_adapters()? {
        log::info!("GPU: {} (vendor 0x{:04X})", a.name, a.vendor_id);
    }
    if let Some(p) = gpu::nvidia_power_state() {
        log::info!("RTX güç durumu: {p:?}");
    }
    if opts.self_test {
        return selftest::run(&opts);
    }

    // Legacy UD IDD (test-signed): optional in auto mode, required with --display idd.
    let driver = match opts.display {
        DisplayChoice::Auto | DisplayChoice::Idd => match driver_ctl::Driver::open() {
            Ok(d) => {
                log::info!("UD IDD sürücüsü (legacy) bulundu");
                Some(Arc::new(d))
            }
            Err(e) if opts.display == DisplayChoice::Idd => {
                return Err(e.context("driver-idd/README.md'deki adımlarla sürücüyü kurun"));
            }
            Err(e) => {
                log::debug!("UD IDD yok ({e:#}); VDD / ikincil ekran / ayna kullanılacak");
                None
            }
        },
        _ => None,
    };
    if let Some(driver) = &driver {
        let _ = driver.remove_all(); // leftovers from a crashed run
    }
    if opts.gui {
        let driver = driver.clone();
        status::exit_when_stdin_closes(move || {
            if let Some(d) = &driver {
                let _ = d.remove_all();
            }
        });
    }
    {
        let driver = driver.clone();
        ctrlc::set_handler(move || {
            log::info!("Kapanıyor");
            if let Some(d) = &driver {
                let _ = d.remove_all();
            }
            std::process::exit(0);
        })?;
    }

    let adb = adb::Adb::locate(opts.adb_path.clone())?;
    log::info!("adb: {}", adb.path().display());

    let (ev_tx, ev_rx) = mpsc::channel();
    let _watcher = usb_watch::UsbWatcher::start(ev_tx).context("USB izleyici")?;
    let initial = usb_watch::present_samsung_devices();
    let mut dev = DeviceState {
        present: !initial.is_empty(),
        serial_hint: initial.into_iter().flatten().next(),
        need_launch: true, // app start counts as a trigger
    };
    if !dev.present && adb.select_device(None).ok().flatten().is_some() {
        dev.present = true; // non-Samsung VID or a device behind a hub adb still sees
    }

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, ud_protocol::PORT));
    let mut last_forward: Option<Instant> = None;
    let mut waiting_logged = false;
    let mut monitor = MonitorSlot::new();
    let mut adb_missing_since: Option<Instant> = None;
    let mut last_adb_restart: Option<Instant> = None;

    loop {
        monitor.expire(MONITOR_GRACE);
        while let Ok(ev) = ev_rx.try_recv() {
            dev.apply(ev);
        }
        if !dev.present {
            if !waiting_logged {
                status::emit(status::json!({"ev": "state", "state": "waiting"}));
                log::info!("Samsung tablet bekleniyor (USB VID_04E8)...");
                waiting_logged = true;
            }
            // Wake up in time to detach a monitor whose grace period runs out.
            let wait = monitor.time_left(MONITOR_GRACE).map_or(Duration::from_secs(10), |t| t.min(Duration::from_secs(10)));
            match ev_rx.recv_timeout(wait.max(Duration::from_millis(100))) {
                Ok(ev) => dev.apply(ev),
                Err(RecvTimeoutError::Timeout) => {
                    if adb.select_device(None).ok().flatten().is_some() {
                        dev.present = true;
                        dev.need_launch = true;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => bail!("USB izleyici durdu"),
            }
            continue;
        }
        if waiting_logged || last_forward.is_none() {
            status::emit(status::json!({"ev": "state", "state": "tablet"}));
        }
        waiting_logged = false;

        // adb forward (idempotent; refreshed every 5 s while not connected) + app launch.
        if dev.need_launch || last_forward.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            match adb.select_device(dev.serial_hint.as_deref()) {
                Ok(Some(serial)) => {
                    adb_missing_since = None;
                    match adb.forward(&serial) {
                        Ok(()) => log::debug!("adb forward tcp:{0} tcp:{0} ({serial})", ud_protocol::PORT),
                        Err(e) => log::warn!("{e:#}"),
                    }
                    if dev.need_launch && opts.launch_app {
                        match adb.launch_app(&serial) {
                            Ok(()) => log::info!("{} başlatıldı ({serial})", adb::ACTIVITY),
                            Err(e) => log::warn!("{e:#}"),
                        }
                    }
                    dev.need_launch = false;
                    last_forward = Some(Instant::now());
                }
                Ok(None) => {
                    // Booting / not authorized yet / USB re-enumerating: retry shortly, keep need_launch.
                    let since = *adb_missing_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > ADB_STUCK_AFTER
                        && last_adb_restart.is_none_or(|t| t.elapsed() > ADB_RESTART_INTERVAL)
                    {
                        log::warn!("tablet USB'de görünüyor ama adb {:?} boyunca listelemedi; adb sunucusu yeniden başlatılıyor", since.elapsed());
                        if let Err(e) = adb.restart_server() {
                            log::warn!("{e:#}");
                        }
                        last_adb_restart = Some(Instant::now());
                    } else {
                        log::debug!("adb cihazı henüz hazır değil");
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
                Err(e) => {
                    log::warn!("{e:#}");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
        }

        match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            Ok(stream) => {
                match session::run(stream, driver.as_ref(), &opts, &mut monitor) {
                    Ok(SessionEnd::NoHello) => log::debug!("bağlantı açıldı ama hello gelmedi; uygulama henüz dinlemiyor"),
                    Ok(SessionEnd::Closed) => {
                        status::emit(status::json!({"ev": "ended", "reason": "closed"}));
                        status::emit(status::json!({"ev": "state", "state": "tablet"}));
                    }
                    Err(e) => {
                        log::warn!("oturum: {e:#}");
                        status::emit(status::json!({"ev": "error", "message": format!("{e:#}")}));
                        status::emit(status::json!({"ev": "state", "state": "tablet"}));
                    }
                }
                monitor.session_ended();
            }
            Err(e) => log::debug!("bağlantı: {e}"),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::parse_resolution;

    #[test]
    fn resolution_parsing() {
        assert_eq!(parse_resolution("1920x1080").unwrap(), (1920, 1080));
        assert_eq!(parse_resolution(" 2801X1753 ").unwrap(), (2800, 1752), "rounded down to even");
        for bad in ["1920", "x1080", "100x100", "1920x1080x1", "abcxdef"] {
            assert!(parse_resolution(bad).is_err(), "{bad}");
        }
    }
}

