# host-windows — ud-host

Windows tarafı: Samsung tableti USB'den algılar, `adb forward` kurar, Android uygulamasını başlatır.
Her bağlantıda Intel UHD üzerinde 120 Hz bir sanal ekran açar ve HEVC görüntüyle Opus sesi
`docs/PROTOCOL.md`'ye göre gönderir.

```
crates/ud-protocol   Kablo protokolü (başlık, CONTROL JSON, Annex-B yardımcıları) + testler
crates/ud-host       Uygulama
  src/usb_watch.rs   VID_04E8 takılma/çıkarılma (CM_Register_Notification)
  src/adb.rs         adb forward tcp:27183 + am start com.halil.usbdisplay/.MainActivity
  src/driver_ctl.rs  Legacy UD IddCx sürücüsüne IOCTL; VirtualMonitor (RAII): drop = ekran kaldırılır
  src/vdd.rs         İmzalı VirtualDrivers VDD: vdd_settings.xml mod ekleme + RELOAD_DRIVER (pipe)
  src/display.rs     Ekranı topolojide bulma (VDD, "UD Virtual", ikincil, birincil), mod ayarı
  src/gpu.rs         Adaptörler, RTX güç durumu (D0/D3), PDH 3D yükü → QSV/NVENC kararı
  src/capture.rs     DXGI Desktop Duplication (Intel) + imleç + GPU'da BGRA→NV12 (BT.709)
  src/video.rs       Kodlama döngüsü, IDR istekleri, VPS/SPS/PPS garantisi, kuyruk taşmasında kare atlama
  src/audio.rs       WASAPI loopback → Opus 48 kHz stereo, 10 ms
  src/session.rs     Handshake (hello → sanal ekran → config → akış), ping/pong, kopma
  csrc/ud_ffmpeg.c   İnce FFmpeg köprüsü (hevc_qsv zero-copy, hevc_nvenc, hevc_amf, libx264, libopus)
```

## Güç ve GPU kuralı

| Durum | Kodlayıcı | Not |
|---|---|---|
| RTX 4060 D3 (uyku) veya yok | `hevc_qsv` | RTX'e hiçbir sorgu gitmez; güç durumu PnP yöneticisinin önbelleğinden okunur |
| RTX D0, 3D yükü < %20 | `hevc_qsv` | |
| RTX D0, 3D yükü ≥ %20 (oyun vb.) | `hevc_nvenc` | Yük %5'in altına inince QSV'ye döner (3 sn'de bir kontrol, yeni IDR ile) |

- Yakalama cihazı **her zaman** sanal ekranın bağlı olduğu adaptörde oluşturulur. Sürücü bunu
  Intel'e sabitler. Ekran yine de NVIDIA'ya düşerse `ud-host` yakalamayı reddeder, D3D11 device
  açmaz.
- QSV yolu zero-copy çalışır: NV12 doku, aynı Intel D3D11 cihazındaki QSV havuzuna GPU'da
  kopyalanır.
- NVENC yolunda NV12 kare sistem belleğine okunur. iGPU belleği zaten sistem RAM'i olduğu için
  bu ucuzdur. NVENC kendi CUDA bağlamını yalnızca RTX zaten uyanıkken açar.

## Derleme

Gereksinimler: Rust (MSVC), Visual Studio Build Tools (C derleyicisi), FFmpeg shared dev paketi.

```powershell
.\scripts\setup-deps.ps1          # FFmpeg (BtbN, gpl-shared: hevc_qsv + hevc_nvenc + libopus) → third_party\ffmpeg
cargo build --release
cargo test
```

`.cargo/config.toml`, `FFMPEG_DIR` değişkenini `third_party/ffmpeg`'e yönlendirir. Ortamda
`FFMPEG_DIR` zaten tanımlıysa o kullanılır. Build betiği FFmpeg DLL'lerini `target\<profil>\`
altına kopyalar. Dağıtırken `ud-host.exe` ile `third_party\ffmpeg\bin\*.dll` dosyalarını aynı
klasöre koyun.

## Çalıştırma

```powershell
.\target\release\ud-host.exe              # sürücü kurulu olmalı (driver-idd/README.md)
.\target\release\ud-host.exe --self-test  # sürücü/tablet olmadan: politika + yakalama + QSV + Opus testi
.\target\release\ud-host.exe --help
```

| Seçenek | Açıklama |
|---|---|
| `--encoder auto\|qsv\|nvenc\|amf\|x264` | Varsayılan `auto` (ya da `UD_ENCODER`): `hevc_qsv → hevc_nvenc → hevc_amf → libx264` donanım testi, çalışan ilki. libx264 (H.264) yalnızca istemci `h264` bildirirse |
| `--display auto\|vdd\|idd\|secondary\|mirror` | Yakalanan ekran. `auto`: VDD → legacy UD IDD → ikincil ekran → birincil ekran aynası |
| `--mirror` / `--no-mirror-fallback` | Doğrudan ayna / sanal-ikincil ekran yoksa hata ver |
| `--max-bitrate <kbps>` | Üst sınır, varsayılan 80000. Otomatik değer ≈ 0,08 bit/piksel (2560x1600@120 ≈ 39 Mbps) |
| `--no-audio` | Ses gönderme |
| `--adb <yol>` | adb.exe. Verilmezse sırayla `%ADB%`, PATH, `ANDROID_HOME`, `%LOCALAPPDATA%\Android\Sdk`, exe klasörü denenir |
| `--no-launch` | Android uygulamasını otomatik başlatma |
| `-v` | Ayrıntılı log (`RUST_LOG` de geçerli) |

Otomasyon:
- Uygulama açılınca ya da USB'ye bir Samsung cihaz (`VID_04E8`) takılınca: `adb forward` ve
  `am start` çalışır.
- Bağlantı yokken `adb forward` 5 sn'de bir yenilenir. Uygulama ise yalnızca açılışta ve USB
  takılınca başlatılır; tablette kullanıcının kapattığı uygulama tekrar tekrar açılmaz.
- Bağlantı koparsa (EOF, 5 sn ping yok, USB çıkarıldı) sanal ekran hemen kaldırılır. Host
  çökerse sürücü watchdog'u ekranı 5 sn içinde kaldırır.

Oturum açılışında arka planda başlatmak için: Görev Zamanlayıcı → "Oturum açıldığında" →
`ud-host.exe`.
