# ROADMAP — Secure Boot uyumlu, herkese açık (Public) dağıtım

Amaç: USB Display Suite'in Secure Boot açıkken (test imzası / `bcdedit /set testsigning on`
gerektirmeden) çalışması ve herhangi bir Windows PC + Android tablet çiftinde kurulup
kullanılabilmesi.

Durum işaretleri: ✅ tamamlandı · 🔄 devam ediyor · ⏳ planlandı

---

## FAZ 1 — WHQL imzalı Virtual Display Driver geçişi (`ud-host`) ✅

- ✅ Özel `UsbDisplayIdd` (`driver-idd`) IOCTL zorunluluğu kaldırıldı; legacy moda alındı
  (`--display idd`, ya da `auto` modda sürücü kuruluysa kullanılır).
- ✅ Açık kaynak, imzalı [VirtualDrivers Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
  (MttVDD) ekranı DisplayConfig hedef adı / aygıt yolu (`MTT…`) ile bulunur, DXGI Desktop
  Duplication ile yakalanır (`host-windows/crates/ud-host/src/vdd.rs`, `display.rs`).
  Ek eşleşme ipucu: `UD_DISPLAY_MATCH` ortam değişkeni.
- ✅ `vdd_settings.xml` (yol sırası: `UD_VDD_SETTINGS` → `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver\VDDPATH`
  → `C:\VirtualDisplayDriver`) içine tabletin çözünürlüğü ve Hz'i yoksa eklenir, sürücü
  `\\.\pipe\MTTVirtualDisplayPipe` üzerinden `RELOAD_DRIVER` ile yeniden yüklenir, ekran
  "Genişlet" topolojisine alınır ve bu moda geçirilir.
- ✅ Sanal ekran yoksa: etkin ikincil monitör (`--display secondary`), o da yoksa birincil
  ekranın aynası (`--display mirror` / varsayılan fallback; kapatmak için `--no-mirror-fallback`).
- ⏳ Gerçek VDD kurulumu üzerinde saha testi (bu geliştirme makinesinde VDD kurulu değil):
  pipe komut kodlaması (UTF-16LE gönderiliyor), XML yazma yetkisi (yönetici gerekebilir),
  VDD monitör eşleşme ipuçları.

## FAZ 2 — Donanım ve cihaz bağımsızlığı (Host + Android) ✅

- ✅ **Otomatik kodlayıcı seçimi:** `hevc_qsv → hevc_nvenc → hevc_amf → libx264` sırasıyla
  gerçek `avcodec_open2` donanım testi; çalışan ilki seçilir ve loglanır. Elle seçim:
  `--encoder auto|qsv|nvenc|amf|x264` veya `UD_ENCODER`. QSV çalışıyorsa uyuyan RTX
  uyandırılmaz (mevcut güç politikası korunur).
- ✅ **H.264 yedeği:** libx264 yalnızca istemci `hello.video.codecs` içinde `h264` bildirirse
  kullanılır; `config.video.codec` buna göre `hevc` / `h264` gönderilir (PROTOCOL.md güncellendi).
- ✅ **Ses cızırtısı:** WASAPI 48000 Hz stereo float'a sabit (AUTOCONVERTPCM); zaman damgaları
  artık her 10 ms'de değil yalnızca >40 ms boşlukta yeniden çapalanıyor (QPC titremesi
  istemcide sahte A/V kayması üretiyordu).
- ✅ **Android jitter tamponu:** `AudioSyncGate` — EWMA (1/8) ile yumuşatılmış kayma; paket
  yalnızca >80 ms sürekli kaymada atılır, ham kayma <40 ms olunca hemen durur; kuyruk sınırı 250 ms.
- ✅ **El sıkışma:** tablet, en büyük yerel çözünürlüğü ve o çözünürlükte desteklenen yenileme
  hızlarını (en yüksek önce) `hello` paketinde gönderir; sabit 120 Hz varsayımı kaldırıldı.

## FAZ 3 — Tek GUI kurucu ve paketleme ✅

- ✅ Betiklerde sabit kullanıcı yolu yok: `$PSScriptRoot`, `$env:USERPROFILE`, `$env:LOCALAPPDATA`.
- ✅ `dist/UsbDisplay-Setup.exe`: tek GUI kurucu (`installer/UsbDisplaySetup.cs`, WinForms,
  .NET Framework 4 `csc`; Inno Setup / WiX gerekmez).
  - Kurulum klasörü seçilebilir. Başlat menüsü ve masaüstü kısayolu oluşturur, kaldırma kaydı ve
    `UsbDisplay-Uninstall.exe` ekler.
  - Gömülü VDD `24.12.24` sürümüne sabitlendi ve SHA256 ile doğrulanıyor. Kurulumu
    `pnputil /add-driver /install` ve SetupAPI ile `Root\MttVDD` aygıtı oluşturarak yapıyor
    (devcon mantığı; VDD Control penceresi açılmaz).
  - `C:\VirtualDisplayDriver` klasörüne `BUILTIN\Users` için Modify izni verir.
    `vdd_settings.xml` ön ayarları: `1920x1080@60`, `2560x1600@120`, `2800x1752@120`.
    Var olan dosyalar için `ud-host --vdd-preset` kullanılır.
  - VB-Cable ve platform-tools resmi adreslerinden indirilir; Authenticode imzası ve imzalayan
    doğrulanır. Kurucu APK'yı `adb install -r` ile yükler; imza uyuşmazlığında kaldırıp yeniden kurar.
  - Sessiz kullanım: `/S /D= /NOVDD /NOAUDIO /NOADB /NOAPK /NODESKTOP`.
- ✅ `dist/UsbDisplay-Android.apk` release imzalıdır. Anahtar `UD_KEYSTORE*` ile verilir; verilmezse
  depo dışındaki `%USERPROFILE%\.usb-display-suite\release.jks` kullanılır.
- ✖ VDD deposundaki `VirtualAudioDriver` kullanılmadı: `.sys` yalnızca SignPath imzalı ve Microsoft
  çekirdek imzası yok (`signtool verify /kp` başarısız). Bu yüzden Secure Boot ile yüklenmez.
- ⏳ `UsbDisplay-Setup.exe` / `ud-host.exe` için Authenticode kod imzalama (SmartScreen).
- ⏳ `ud-host` için tepsi uygulaması (şu an kısayol konsolu simge durumunda açar) ve otomatik başlatma.

## FAZ 4 — Herkese açık depo hazırlığı 🔄

- ✅ Depo ve tüm git geçmişi tarandı: kişisel yol, `.cer` / `.pfx` / `.keystore` yok
  (`.gitignore` imza dosyalarını ve `dist/`'i dışlar).
- ✅ Kök dizinde MIT `LICENSE` (telif: "usb-display-suite contributors") ve kurulum / gereksinim / kodlayıcı belgesi `README.md`.
- ✅ Gerçek VDD saha testi (Secure Boot açık) başarılı.
- ⏳ Gizlilik raporu onayı sonrası `gh repo edit --visibility public`.
- ⏳ CI (`cargo test` + `clippy` + `build-apk.ps1 -Test`), GitHub Releases'e `dist/` yükleme.
- ⏳ Samsung dışı cihazlar için USB VID filtresinin genelleştirilmesi (şu an `VID_04E8` + adb yedeği).
- ✅ S-Pen + çoklu dokunma: Android `MotionInputManager` → INPUT paketi (0x04, PROTOCOL §6) →
  `CreateSyntheticPointerDevice` / `InjectSyntheticPointerInput` (PT_PEN, PT_TOUCH×10).
- ✅ Windows ana ses seviyesi / sessiz senkronu (`IAudioEndpointVolume`, dB → doğrusal kazanç, rampa).
- ✅ Uygulama ikonu (`tools/icon/IconGen.cs`): `ud-host.exe`, kurucu, kısayollar, Android adaptive icon.
- ✅ GPL: sabitlenmiş FFmpeg n9.1-10-g918444b930 (BtbN autobuild-2026-12-05-12-43); pakette
  `FFmpeg-SOURCE.txt` + `FFmpeg-LICENSE.txt`, kurucuda kaynak bağlantısı.
- ✅ Kare başına bellek ayırma kaldırıldı: kodlayıcı paketleri `BufPool` ile geri dönüştürülür,
  okuyucu `read_packet_into` ile tek tampon kullanır.

---

## Doğrulama

```powershell
cd host-windows; cargo test; cargo clippy --all-targets
cargo run -- --self-test                     # otomatik kodlayıcı + yakalama + ses
$env:UD_ENCODER='x264'; cargo run -- --self-test
powershell -ExecutionPolicy Bypass -File scripts\build-apk.ps1 -Test
```
