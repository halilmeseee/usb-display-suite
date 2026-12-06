# USB Display Suite

Android tableti USB kablosuyla Windows PC'ye **ikinci ekran + hoparlör** olarak bağlar.
Windows tarafı (`ud-host`) imzalı bir sanal ekranı yakalar, GPU'da HEVC/H.264 olarak kodlar,
sesi Opus ile sıkıştırır ve `adb forward` üzerinden tablete gönderir. Tablet uygulaması
donanım kod çözücüyle düşük gecikmeli oynatır. S-Pen (basınç, eğim, havada imleç, silgi, yan tuş)
ve 10 parmak çoklu dokunma Windows'a yerel kalem / dokunmatik girdisi olarak iletilir. Tabletin
ses seviyesi Windows ana ses seviyesini ve sessiz durumunu izler.

**Secure Boot uyumludur:** test imzası (`bcdedit /set testsigning on`) veya kendinden imzalı
sertifika gerekmez. Kurulan her sürücü üreticisi tarafından imzalıdır.

## Sistem gereksinimleri

| | |
|---|---|
| İşletim sistemi | Windows 10 21H2+ / Windows 11, x64. Secure Boot açık olabilir |
| Sanal ekran | [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (imzalı, MIT). Kurucuya gömülü |
| Ses (isteğe bağlı) | [VB-Audio Virtual Cable](https://vb-audio.com/Cable/): Windows ses menüsünde ayrı bir "tablet hoparlörü". Kurucu indirir. Yoksa tüm sistem sesi gönderilir |
| adb | Android platform-tools. Yoksa kurucu indirir |
| GPU | Intel Quick Sync, NVIDIA NVENC veya AMD AMF'li herhangi bir GPU. Yoksa CPU (x264) |
| Tablet | Android 11+ (API 30), HEVC veya H.264 donanım kod çözücü, USB hata ayıklama açık |

## Desteklenen kodlayıcılar

`ud-host` önce sanal ekranın çizileceği GPU'yu seçer (DXGI: etkin monitör çıkışları, ayrılmış VRAM):

- **Dizüstü** (pil var): birden çok GPU ekran sürüyorsa VRAM'i 2 GB altındaki entegre GPU seçilir,
  harici GPU uykuda kalır. Hibrit Intel + NVIDIA'da RTX zaten uyanık ve yükteyse NVENC'e geçilir.
- **Masaüstü** (pil yok): ana monitörü süren kart. Masaüstü Intel Arc (A380, A750, B580) iGPU ile
  karıştırılmaz.

Seçilen GPU'nun üreticisi `--encoder auto` önceliğini belirler: Intel `hevc_qsv`, NVIDIA `hevc_nvenc`,
AMD `hevc_amf`. GPU adı `vdd_settings.xml` içindeki `<friendlyname>`e yazılır. Sonra her aday gerçek bir
`avcodec_open2` denemesiyle test edilir ve çalışan ilki kullanılır (öncelikli olan başta, ardından):

| Sıra | Kodlayıcı | Donanım |
|---|---|---|
| 1 | `hevc_qsv` | Intel Quick Sync (iGPU), zero-copy D3D11 |
| 2 | `hevc_nvenc` | NVIDIA NVENC |
| 3 | `hevc_amf` | AMD AMF |
| 4 | `libx264` | CPU, H.264. Yalnızca tablet `h264` bildirirse |

Elle seçim: `--encoder auto|qsv|nvenc|amf|x264` veya `UD_ENCODER` ortam değişkeni.

## Kurulum (hazır paket)

1. Tablette **Geliştirici seçenekleri > USB hata ayıklama**'yı açın, tableti USB ile bağlayın.
2. `UsbDisplay-Setup.exe`'ye çift tıklayın. Yönetici izni ister (UAC). Kurulum klasörünü seçin
   (varsayılan `C:\Program Files\UsbDisplay`), kutucukları işaretleyip **Install**'a basın.
   Kurucu arka planda, sürücü arayüzü veya konsol penceresi açmadan şunları yapar:
   - `UsbDisplay.exe` kontrol panelini, `ud-host`'u, FFmpeg DLL'lerini ve APK'yı kopyalar.
     Başlat menüsüne ve isterseniz masaüstüne `UsbDisplay.exe` kısayolu ekler. "Uygulamalar ve
     özellikler"e kaldırma kaydı yazar.
   - Pakete gömülü, imzalı Virtual Display Driver'ı `pnputil` ile kurar ve `Root\MttVDD`
     aygıtını oluşturur. Aygıt **devre dışı** bırakılır: masaüstü düzeni paylaşım başlayana
     kadar değişmez.
   - `C:\VirtualDisplayDriver` klasörüne `BUILTIN\Users` için değiştirme izni verir.
     `vdd_settings.xml` dosyasına `1920x1080@60`, `1920x1080@120`, `2560x1600@120` ve `2800x1752@120` modlarını
     yazar. Böylece `ud-host` yönetici olmadan tabletin modunu ekleyebilir.
   - VB-Cable yoksa resmi siteden indirir, Authenticode imzasını doğrular ve sessizce kurur.
   - adb yoksa Google'ın resmi platform-tools paketini indirir, imzasını doğrular.
   - İşaretliyse APK'yı bağlı ve yetkili tablete `adb install -r` ile yükler.
3. **USB Display** kısayolunu açın (yönetici izni ister: sanal ekranı açıp kapatır) ve
   **Paylaşımı Başlat**'a basın. Tablet takılınca bağlantı kendiliğinden kurulur.

Sessiz kurulum: `UsbDisplay-Setup.exe /S [/D=C:\Yol] [/NOVDD] [/NOAUDIO] [/NOADB] [/NOAPK] [/NODESKTOP]`
(çıkış kodu `3010` = yeniden başlatma gerekli). Kayıt dosyası: `%TEMP%\UsbDisplay-Setup.log`.
Kaldırma: **Ayarlar > Uygulamalar** veya `UsbDisplay-Uninstall.exe /uninstall [/S] [/REMOVEDRIVER]`.
Kaldırıcı, VDD sürücüsünü yalnızca onay verilirse kaldırır. VB-Cable kendi kaldırıcısıyla kalır.

## Kaynaktan derleme

Gereksinimler: Rust (MSVC araç zinciri), Visual Studio Build Tools (C derleyicisi), JDK 17 ve
Android SDK (APK için). Kurucu, Windows'la gelen .NET Framework 4 `csc.exe` ile derlenir.
Inno Setup veya WiX gerekmez.

```powershell
powershell -ExecutionPolicy Bypass -File host-windows\scripts\setup-deps.ps1   # FFmpeg shared build
cd host-windows; cargo build --release; cargo test; cd ..
powershell -ExecutionPolicy Bypass -File scripts\build-apk.ps1 -Test
```

Dağıtım paketi:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-release.ps1
```

Çıktılar:

- `dist\UsbDisplay-Setup.exe`
- `dist\UsbDisplay-Android.apk`

APK, `UD_KEYSTORE`, `UD_KEYSTORE_PASSWORD`, `UD_KEY_ALIAS` ve `UD_KEY_PASSWORD` ile verilen
anahtarla imzalanır. Bunlar verilmezse `%USERPROFILE%\.usb-display-suite\release.jks` yerel
anahtarı bir kez oluşturulup kullanılır. Bu anahtar depoya girmez; yedekleyin. Sanal ekran
sürücüsü, sahada test edilmiş `24.12.24` sürümüne sabitlenmiştir ve SHA256 ile doğrulanır.

## Kullanım

**Kontrol paneli (`UsbDisplay.exe`):** tek pencere, %100-%200 DPI'da taşmasız düzen. Üst çubukta tema
seçici (Sistem, Karanlık, Aydınlık; Sistem modu Windows uygulama temasını canlı izler) ve ⓘ Hakkında.


- **Paylaşımı Başlat:** `Root\MttVDD` sanal ekranını etkinleştirir, `ud-host`'u gizli çalıştırır.
  Pencerede tablet, çözünürlük ve Hz, kodlayıcı, anlık FPS ve ses durumu canlı görünür.
- **Paylaşımı Durdur**, pencereyi kapatmak, oturum kapatma: önce `ud-host` kapanır, sonra sanal
  ekran devre dışı kalır. Windows kendi ekranlarına döner; hayalet monitör kalmaz.
  Uygulama çökerse `ud-host` da kapanır (job object). Açık kalan sanal ekran bir sonraki
  açılışta kapatılır.
- **Ayarlar:**
  - Çözünürlük ve Hz: `2800x1752 @ 120`, `2560x1600 @ 120`, `1920x1080 @ 120`, `1920x1080 @ 60`.
  - Ekran ölçeği: %100 ile %200 arası.
  - Kodlayıcı: Otomatik, Intel QSV, NVIDIA NVENC, AMD AMF, CPU.
  - Ses, dokunmatik ve S-Pen anahtarları.

  Ayarlar `%LOCALAPPDATA%\UsbDisplay\config.json` dosyasında saklanır. Paylaşım sırasında
  değiştirilen ayar `ud-host` yeniden başlatılarak uygulanır. `ud-host` günlüğü aynı klasördeki
  `ud-host.log` dosyasıdır.
- **i** (veya F1): sürüm, lisans ve FFmpeg GPL bildirimi.

Komut satırı:

```powershell
ud-host.exe              # tablet takılınca bağlanır
ud-host.exe --self-test  # tablet olmadan: kodlayıcı + yakalama + ses testi
ud-host.exe --help
```

Ekran seçimi (`--display auto`): VDD sanal ekranı → legacy `UsbDisplayIdd` → etkin ikincil
monitör → birincil ekranın aynası. Ayrıntılar: [`host-windows/README.md`](host-windows/README.md).

## Depo yapısı

```
host-windows/    ud-host (Rust): yakalama, kodlama, ses, oturum, USB algılama
client-android/  Android istemci (Kotlin): MediaCodec çözme, A/V senkron, girdi
docs/            Kablo protokolü (PROTOCOL.md)
driver-idd/      Legacy IddCx sürücüsü (test imzası gerektirir; Secure Boot ile çalışmaz)
installer/       Tek GUI kurucu (C# WinForms, .NET Framework 4)
gui/             UsbDisplay.exe kontrol paneli (C# WinForms, .NET Framework 4)
common/          Kurucu ve kontrol panelinin ortak kodu (VddController, ProcessRunner)
scripts/         APK derleme, paketleme
```

## Bilinen sınırlamalar

- USB takılma algılaması Samsung (`VID_04E8`) cihazlarına göre ayarlı; diğer cihazlarda
  `adb devices` yedeği devreye girer.
- `driver-idd` geliştirme amaçlıdır: Secure Boot açık sistemlerde yüklenmez. Normal kullanım
  için gerekmez.

## Lisans

Kaynak kod [MIT](LICENSE) lisanslıdır. `UsbDisplay-Setup.exe` şunları içerir:

- GPLv3+ lisanslı FFmpeg paylaşımlı kütüphaneleri (`avcodec`, `avutil`, `swresample`; libx264 içerir).
  Sürüm: **FFmpeg n9.1-10-g918444b930-20261205**, derleme:
  [BtbN/FFmpeg-Builds `autobuild-2026-12-05-12-43`](https://github.com/BtbN/FFmpeg-Builds/releases/tag/autobuild-2026-12-05-12-43)
  (`ffmpeg-n9.1-10-g918444b930-win64-gpl-shared-9.1.zip`).
  Kaynak kod: [FFmpeg@918444b930](https://github.com/FFmpeg/FFmpeg/tree/918444b930d1a89176b21e131d013d26c53748c9),
  derleme betikleri: [BtbN/FFmpeg-Builds@autobuild-2026-12-05-12-43](https://github.com/BtbN/FFmpeg-Builds/tree/autobuild-2026-12-05-12-43).
  Kurulum klasöründe `FFmpeg-SOURCE.txt` ve `FFmpeg-LICENSE.txt` bulunur.
- MIT lisanslı, imzalı [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)

Bunlar kendi lisanslarına tabidir. VB-Audio Virtual Cable (bağış yazılımı) ve Android
platform-tools pakete gömülmez. Kurucu bunları kurulum sırasında resmi kaynaklarından indirir.
