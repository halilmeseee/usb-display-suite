<#
.SYNOPSIS
  Builds the two release files:
    dist\UsbDisplay-Setup.exe     GUI installer (ud-host, FFmpeg DLLs, signed VDD driver, APK)
    dist\UsbDisplay-Android.apk   release-signed APK

.DESCRIPTION
  1. ud-host (cargo build --release); FFmpeg is fetched by host-windows\scripts\setup-deps.ps1.
  2. Release APK, signed by scripts\build-apk.ps1 (UD_KEYSTORE*, else a local keystore in
     %USERPROFILE%\.usb-display-suite, never in the repo).
  3. Virtual Display Driver: the pinned, field-tested signed release zip, verified by SHA256.
     Its vdd_settings.xml gets the high-resolution presets instead of the 800x600 default.
  4. installer\UsbDisplaySetup.cs is compiled twice with the .NET Framework 4 csc.exe that ships
     with Windows: UsbDisplay-Uninstall.exe (goes into the payload) and UsbDisplay-Setup.exe
     (same code + payload.zip as an embedded resource). No Inno Setup / WiX needed.
     gui\UsbDisplay.cs becomes UsbDisplay.exe, the desktop control panel the shortcuts start.

.PARAMETER SkipBuild
  Reuse host-windows\target\release and the last release APK.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\package-release.ps1
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    # Virtual Display Driver 24.12.24 (release 25.5.2): the version field-tested with ud-host.
    [string]$VddUrl = 'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/25.5.2/Signed-Driver-v24.12.24-x64.zip',
    [string]$VddSha256 = 'F93E7CE3D640C83C419B1B72D2C83B2D8E34D83E8B7BA11F3328A40D2DA82FA4',
    [string[]]$VddPresets = @('1920x1080@60', '1920x1080@120', '2560x1600@120', '2800x1752@120')
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$hostDir = Join-Path $repo 'host-windows'
$installerDir = Join-Path $repo 'installer'
$obj = Join-Path $installerDir 'obj'
$payload = Join-Path $obj 'payload'
$dist = Join-Path $repo 'dist'

function Write-Step([string]$Text) { Write-Host "==> $Text" -ForegroundColor Cyan }

if (Test-Path $payload) { Remove-Item $payload -Recurse -Force }
# Only this script's outputs: dist\ may hold a ud-host that is running from an older layout.
foreach ($f in 'UsbDisplay-Setup.exe', 'UsbDisplay-Android.apk') {
    $p = Join-Path $dist $f
    if (Test-Path $p) { Remove-Item $p -Force }
}
New-Item -ItemType Directory -Force (Join-Path $payload 'app'), (Join-Path $payload 'vdd'), $dist | Out-Null
$appDir = Join-Path $payload 'app'
$vddDir = Join-Path $payload 'vdd'

# --- ud-host ---------------------------------------------------------------------------------
$release = Join-Path $hostDir 'target\release'
if (-not $SkipBuild) {
    Write-Step 'cargo build --release (ud-host)'
    if (-not $env:FFMPEG_DIR -and -not (Test-Path (Join-Path $hostDir 'third_party\ffmpeg\lib\avcodec.lib'))) {
        & (Join-Path $hostDir 'scripts\setup-deps.ps1')
    }
    Push-Location $hostDir
    try {
        cargo build --release -p ud-host
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    } finally { Pop-Location }
}
Copy-Item (Join-Path $release 'ud-host.exe') $appDir
# ud-host links avcodec + avutil; avcodec needs swresample. The other FFmpeg DLLs are not loaded.
foreach ($lib in 'avcodec', 'avutil', 'swresample') {
    $dll = Get-ChildItem $release -Filter "$lib-*.dll" | Select-Object -First 1
    if (-not $dll) { throw "$lib-*.dll not found in $release" }
    Copy-Item $dll.FullName $appDir
}
& (Join-Path $appDir 'ud-host.exe') --help | Out-Null
if ($LASTEXITCODE -ne 0) { throw "ud-host.exe does not start from the payload folder ($LASTEXITCODE): missing DLL?" }
foreach ($doc in 'README.md', 'LICENSE') { Copy-Item (Join-Path $repo $doc) $appDir }
# GPL: the FFmpeg DLLs ship with their license and the exact source links (setup-deps.ps1).
$ffDir = if ($env:FFMPEG_DIR) { $env:FFMPEG_DIR } else { Join-Path $hostDir 'third_party\ffmpeg' }
$ffSource = Join-Path $ffDir 'SOURCE.txt'
if (-not (Test-Path $ffSource)) { throw "$ffSource missing: run host-windows\scripts\setup-deps.ps1" }
Copy-Item $ffSource (Join-Path $appDir 'FFmpeg-SOURCE.txt')
Copy-Item (Join-Path $ffDir 'LICENSE.txt') (Join-Path $appDir 'FFmpeg-LICENSE.txt')
$ffVersion = (Select-String -Path (Join-Path $ffDir 'include\libavutil\ffversion.h') -Pattern 'FFMPEG_VERSION "([^"]+)"').Matches[0].Groups[1].Value
$ffSourceUrl = (Select-String -Path $ffSource -Pattern 'https://github.com/FFmpeg/FFmpeg/tree/\S+').Matches[0].Value
$ffBuildUrl = (Select-String -Path $ffSource -Pattern 'https://github.com/BtbN/FFmpeg-Builds/tree/\S+').Matches[0].Value
Write-Host "FFmpeg $ffVersion (GPLv3+), source: $ffSourceUrl"

# --- APK -------------------------------------------------------------------------------------
$apkDir = Join-Path $repo 'client-android\app\build\outputs\apk\release'
if ($SkipBuild) {
    $apk = Get-ChildItem $apkDir -Filter *.apk -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 | ForEach-Object FullName
} else {
    Write-Step 'Release APK'
    $apk = & (Join-Path $PSScriptRoot 'build-apk.ps1') -Variant Release | Select-Object -Last 1
}
if (-not $apk -or -not (Test-Path $apk)) { throw 'No release APK found. Build it or drop -SkipBuild.' }
if ($apk -match 'unsigned') { throw "$apk is unsigned." }
Copy-Item $apk (Join-Path $dist 'UsbDisplay-Android.apk')
Copy-Item $apk (Join-Path $appDir 'UsbDisplay-Android.apk')

# --- Virtual Display Driver (pinned, SHA256-verified) ----------------------------------------
Write-Step 'Virtual Display Driver'
$cache = Join-Path $obj 'cache'
New-Item -ItemType Directory -Force $cache | Out-Null
$vddZip = Join-Path $cache (Split-Path $VddUrl -Leaf)
if (-not (Test-Path $vddZip)) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -Uri $VddUrl -OutFile $vddZip -UseBasicParsing
}
$hash = (Get-FileHash $vddZip -Algorithm SHA256).Hash
if ($hash -ne $VddSha256) {
    Remove-Item $vddZip -Force
    throw "VDD zip SHA256 mismatch: $hash (expected $VddSha256)"
}
$vddExtract = Join-Path $obj 'vdd-extract'
if (Test-Path $vddExtract) { Remove-Item $vddExtract -Recurse -Force }
Expand-Archive $vddZip $vddExtract
foreach ($f in Get-ChildItem $vddExtract -Recurse -File) { Copy-Item $f.FullName $vddDir }
foreach ($f in 'MttVDD.inf', 'MttVDD.dll', 'mttvdd.cat', 'vdd_settings.xml') {
    if (-not (Test-Path (Join-Path $vddDir $f))) { throw "$f missing from $VddUrl" }
}
foreach ($f in 'MttVDD.dll', 'mttvdd.cat') {
    $sig = Get-AuthenticodeSignature (Join-Path $vddDir $f)
    if ($sig.Status -ne 'Valid') { throw "$f signature: $($sig.Status)" }
}
# Fresh installs start with only the presets, so Windows never picks 800x600.
$settings = Join-Path $vddDir 'vdd_settings.xml'
$xml = [IO.File]::ReadAllText($settings)
$block = ($VddPresets | ForEach-Object {
    if ($_ -notmatch '^(\d+)x(\d+)@(\d+)$') { throw "Bad preset $_" }
    "        <resolution>`r`n            <width>$($Matches[1])</width>`r`n            <height>$($Matches[2])</height>`r`n            <refresh_rate>$($Matches[3])</refresh_rate>`r`n        </resolution>"
}) -join "`r`n"
$new = [regex]::Replace($xml, '(?s)<resolutions>.*?</resolutions>', "<resolutions>`r`n$block`r`n    </resolutions>")
if ($new -eq $xml) { throw 'vdd_settings.xml has no <resolutions> section' }
[IO.File]::WriteAllText($settings, $new, (New-Object Text.UTF8Encoding($false)))

# --- Installer -------------------------------------------------------------------------------
Write-Step 'Installer (csc, .NET Framework 4)'
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path $csc)) { throw ".NET Framework 4 compiler not found: $csc" }
$version = (Select-String -Path (Join-Path $hostDir 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$url = 'https://github.com/' + ((git -C $repo remote get-url origin) -replace '^.*github\.com[:/]', '' -replace '\.git$', '')
$buildInfo = Join-Path $obj 'BuildInfo.cs'
@"
namespace UsbDisplaySetup {
    static class BuildInfo {
        public const string Version = "$version";
        public const string Url = "$url";
        public const string FfmpegVersion = "$ffVersion";
        public const string FfmpegSourceUrl = "$ffSourceUrl";
        public const string FfmpegBuildUrl = "$ffBuildUrl";
    }
}
"@ | Set-Content -Path $buildInfo -Encoding UTF8
# Shared sources (common): VddController (SetupAPI), ProcessRunner.
$commonSources = @(Get-ChildItem (Join-Path $repo 'common') -Filter *.cs | ForEach-Object FullName)
$icon = Join-Path $repo 'assets\icon\usb-display.ico'
$sources = @((Join-Path $installerDir 'UsbDisplaySetup.cs')) + $commonSources + @($buildInfo)
$common = @('/nologo', '/target:winexe', '/platform:x64', '/optimize+', '/warnaserror+',
    "/win32manifest:$(Join-Path $installerDir 'app.manifest')",
    "/win32icon:$icon",
    '/r:System.dll', '/r:System.Core.dll', '/r:System.Drawing.dll', '/r:System.Windows.Forms.dll',
    '/r:System.IO.Compression.dll', '/r:System.IO.Compression.FileSystem.dll')

& $csc @common "/out:$(Join-Path $appDir 'UsbDisplay-Uninstall.exe')" @sources
if ($LASTEXITCODE -ne 0) { throw "csc (uninstaller) failed ($LASTEXITCODE)" }

# Desktop control panel (gui\UsbDisplay.cs): what the shortcuts start; runs ud-host hidden.
$guiDir = Join-Path $repo 'gui'
$guiInfo = Join-Path $obj 'GuiBuildInfo.cs'
@"
namespace UsbDisplay {
    static class BuildInfo {
        public const string Version = "$version";
        public const string Url = "$url";
        public const string FfmpegVersion = "$ffVersion";
        public const string FfmpegSourceUrl = "$ffSourceUrl";
    }
}
"@ | Set-Content -Path $guiInfo -Encoding UTF8
$guiSources = @(Get-ChildItem $guiDir -Filter *.cs | ForEach-Object FullName) + $commonSources + @($guiInfo)
& $csc '/nologo' '/target:winexe' '/platform:x64' '/optimize+' '/warnaserror+' `
    "/win32manifest:$(Join-Path $guiDir 'app.manifest')" "/win32icon:$icon" `
    '/r:System.dll' '/r:System.Core.dll' '/r:System.Drawing.dll' '/r:System.Windows.Forms.dll' '/r:System.Web.Extensions.dll' `
    "/out:$(Join-Path $appDir 'UsbDisplay.exe')" $guiSources
if ($LASTEXITCODE -ne 0) { throw "csc (UsbDisplay.exe) failed ($LASTEXITCODE)" }

# Zip with forward-slash entry names (Windows PowerShell's Compress-Archive writes backslashes).
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$payloadZip = Join-Path $obj 'payload.zip'
if (Test-Path $payloadZip) { Remove-Item $payloadZip -Force }
$zip = [IO.Compression.ZipFile]::Open($payloadZip, 'Create')
try {
    foreach ($f in Get-ChildItem $payload -Recurse -File) {
        $name = $f.FullName.Substring($payload.Length + 1).Replace('\', '/')
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $f.FullName, $name, 'Optimal')
    }
} finally { $zip.Dispose() }

$setup = Join-Path $dist 'UsbDisplay-Setup.exe'
& $csc @common "/out:$setup" "/resource:$payloadZip,payload.zip" @sources
if ($LASTEXITCODE -ne 0) { throw "csc (setup) failed ($LASTEXITCODE)" }

Write-Step 'Release'
Get-ChildItem $dist -File | ForEach-Object {
    '{0,12:N0} KB  {1}  SHA256 {2}' -f ($_.Length / 1KB), $_.Name, (Get-FileHash $_.FullName).Hash
}
