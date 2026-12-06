# driver-idd — UsbDisplayIdd (IddCx, 120 Hz)

UMDF 2 / IddCx sanal ekran sürücüsü. Açılışta hiçbir monitör göstermez. `ud-host` tablete
bağlandığında IOCTL ile tabletin çözünürlüğünde ve yenileme hızında bir monitör ekler,
bağlantı kopunca kaldırır.

| Özellik | Ayrıntı |
|---|---|
| Kontrol arayüzü | `include/ud_ioctl.h`: `IOCTL_UD_ADD_MONITOR`, `IOCTL_UD_REMOVE_MONITOR`, `IOCTL_UD_PING` |
| EDID | İsteğe göre üretilir (`Edid.cpp`): adı `UD Virtual`, tercih edilen DTD = istenen mod (CVT-RB) |
| Mod listesi | İstenen mod (tercih) + aynı çözünürlükte 120/60 Hz + birkaç küçük yedek mod |
| Render adaptörü | Host'un verdiği LUID'e sabitlenir (`IddCxAdapterSetRenderAdapter`) → Intel UHD; RTX 4060 uykuda kalabilir |
| Watchdog | 5 sn boyunca IOCTL gelmezse monitör kaldırılır (host çökse bile ekran açık kalmaz) |
| Erişim | INF, etkileşimli kullanıcıya RW verir; `ud-host` yönetici olmadan çalışır |

## Derleme

WDK kurulumu **gerekmez**: WDK ve Windows SDK NuGet paketlerinden gelir
(`UsbDisplayIdd\packages.config`: `Microsoft.Windows.WDK.x64`, `Microsoft.Windows.SDK.CPP`,
`Microsoft.Windows.SDK.CPP.x64`, hepsi `10.0.28000.3231`). Gereken tek şey Visual Studio 2026 /
Build Tools 2026 (C++ iş yükü, MSVC v145) ve [`nuget.exe`](https://dist.nuget.org/win-x86-commandline/latest/nuget.exe).

```powershell
nuget restore driver-idd\UsbDisplayIdd.sln          # paketler → driver-idd\packages\
& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\18\BuildTools\MSBuild\Current\Bin\amd64\MSBuild.exe" `
    driver-idd\UsbDisplayIdd.sln /p:Configuration=Release /p:Platform=x64
```

**64-bit MSBuild** (`...\Bin\amd64\MSBuild.exe`, Developer PowerShell'deki `msbuild` de olur) şarttır:
WDK, InfVerif/ApiValidator'ı MSBuild sürecinin mimarisine göre seçer ve NuGet paketinde x86
kopyaları yoktur. 32-bit MSBuild ile derleme başta açık bir hatayla durur.

Çıktı `UsbDisplayIdd\x64\Release\UsbDisplayIdd\` (`.dll`, `.inf`, `.cat`) ve test sertifikası
`UsbDisplayIdd\x64\Release\UsbDisplayIdd.cer` olur. Ara dosyalar `UsbDisplayIdd\obj\`'dedir.

### NuGet ile nasıl çalışıyor

NuGet paketleri WDK başlıklarını, kütüphanelerini, araçlarını (stampinf, Inf2Cat, InfVerif,
ApiValidator, devcon) ve MSBuild mantığını içerir, ama `WindowsUserModeDriver10.0` araç seti
tanımını içermez (onu VS'nin "Windows Driver Kit" bileşeni kurar). Bu yüzden proje düz MSVC
araç setini (`v145`) kullanır ve `build\` altındaki üç dosya o araç setinin yaptığını yapar:

| Dosya | vcxproj'taki yeri | Görevi |
|---|---|---|
| `build\WdkNuGet.props` | `Microsoft.Cpp.Default.props`'tan önce | Paket props'ları, `WDKBuildFolder`, `WindowsDriver.Default.props` |
| `build\WdkNuGet.UserMode.props` | `Microsoft.Cpp.props`'tan sonra | UMDF/kullanıcı modu sürücü props'ları, WDK include/lib yolları, WDK `bin\x64` |
| `build\WdkNuGet.targets` | `Microsoft.Cpp.targets`'tan sonra | `WindowsDriver.Common.targets` (StampInf, InfVerif, ApiValidator, Inf2Cat, imzalama) |

WDK sürümünü değiştirmek için `packages.config`'teki üç sürümü ve `build\WdkNuGet.props`'taki
`WdkNuGetVersion`'ı birlikte güncelleyin. Paket, VS 2026'nın (MSBuild 18) aradığı
`Microsoft.DriverKit.Build.Tasks.18.0.dll`'i içermelidir; 10.0.26100.x paketlerinde yalnızca
17.0 (VS 2022) vardır.

> IddCx başlıkları/`IddCxStub.lib`, WDK props'ları tarafından `IndirectDisplayDriver=true` ve
> vcxproj'taki `IDDCX_VERSION_MAJOR/MINOR` (1.9) değerlerinden eklenir. Çalışma zamanındaki alt
> sınır 1.4'tür (Windows 10 2004+).

## Kurulum (test imzalı)

```powershell
# Yönetici PowerShell:
bcdedit /set testsigning on      # bir kez, ardından yeniden başlatın
.\driver-idd\scripts\install.ps1                 # sertifikayı güvenilir yapar + devcon ile Root\UsbDisplayIdd oluşturur
.\driver-idd\scripts\uninstall.ps1               # kaldırma
```

Doğrulama: Aygıt Yöneticisi → *Görüntü bağdaştırıcıları* → **USB Display Suite Virtual Display
(120 Hz)**. Sürücü logları `OutputDebugString` ile yazılır; DebugView'da `[UsbDisplayIdd]` olarak
görünür.

## Akış

```
ud-host                         UsbDisplayIdd                         Windows
  │ ADD_MONITOR(w,h,hz,Intel LUID) │                                     │
  │ ──────────────────────────────▶│ SetRenderAdapter(Intel)             │
  │                                │ MonitorCreate(EDID) + Arrival ─────▶│ mod listesi, swap chain (Intel)
  │ PING (1 sn'de bir)             │                                     │
  │ ──────────────────────────────▶│ watchdog beslenir                   │
  │   (Desktop Duplication ile yakalama — sürücü kareyi kopyalamaz)       │
  │ REMOVE_MONITOR / 5 sn sessizlik │ MonitorDeparture ──────────────────▶│ ekran kaybolur
```
