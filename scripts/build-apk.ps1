<#
.SYNOPSIS
  Clean build of the client-android APK; prints the full path of the produced .apk.

.PARAMETER Variant
  Debug (default, installable: signed with the debug key) or Release: signed with the keystore
  in UD_KEYSTORE / UD_KEYSTORE_PASSWORD / UD_KEY_ALIAS / UD_KEY_PASSWORD, or else with a local
  keystore created once in %USERPROFILE%\.usb-display-suite (outside the repo).
.PARAMETER Test
  Also run the JVM unit tests (testDebugUnitTest / testReleaseUnitTest).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-apk.ps1
  adb install -r <printed path>
#>
[CmdletBinding()]
param(
    [ValidateSet('Debug', 'Release')][string]$Variant = 'Debug',
    [switch]$Test
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$project = Join-Path $repo 'client-android'

# --- JDK 17..20 ------------------------------------------------------------------------------
# Gradle 8.2.1 (gradle-wrapper.properties) runs on JDK 17-20 only; recent Android Studio ships a
# JDK 21/25 JBR, which fails with just "25.0.3" as the error. Prefer a JDK 17 when one exists.
function Get-JdkMajor([string]$JdkHome) {
    $release = Join-Path $JdkHome 'release'
    if (-not (Test-Path $release)) { return 0 }
    $line = Select-String -Path $release -Pattern '^JAVA_VERSION="(\d+)' | Select-Object -First 1
    if ($line) { return [int]$line.Matches[0].Groups[1].Value } else { return 0 }
}
$candidates = @($env:JAVA_HOME) +
    @(Get-ChildItem "$env:USERPROFILE\.jdks", "$env:ProgramFiles\Eclipse Adoptium", "$env:ProgramFiles\Microsoft",
        "$env:ProgramFiles\Java" -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending |
        ForEach-Object FullName) +
    @("$env:ProgramFiles\Android\Android Studio\jbr", "$env:LOCALAPPDATA\Programs\Android Studio\jbr")
$jdk = $candidates | Where-Object { $_ -and (Test-Path (Join-Path $_ 'bin\java.exe')) } |
    Where-Object { $m = Get-JdkMajor $_; $m -ge 17 -and $m -le 20 } | Select-Object -First 1
if (-not $jdk) {
    throw 'No JDK 17-20 found (Gradle 8.2.1 limit). Install one: winget install Microsoft.OpenJDK.17'
}
$env:JAVA_HOME = $jdk
Write-Host "JDK $(Get-JdkMajor $jdk): $jdk"

# --- Android SDK: local.properties, else ANDROID_HOME / default location --------------------
$localProps = Join-Path $project 'local.properties'
$hasSdkDir = (Test-Path $localProps) -and (Select-String -Path $localProps -Pattern '^sdk\.dir=' -Quiet)
if (-not $hasSdkDir) {
    $sdk = @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT, "$env:LOCALAPPDATA\Android\Sdk") |
        Where-Object { $_ -and (Test-Path (Join-Path $_ 'platforms')) } | Select-Object -First 1
    if (-not $sdk) { throw 'Android SDK not found. Install it with Android Studio or set ANDROID_HOME.' }
    # local.properties is git-ignored; escape for the Java properties format.
    "sdk.dir=$($sdk -replace '\\', '\\' -replace ':', '\:')" | Set-Content -Path $localProps -Encoding ASCII
    Write-Host "Wrote $localProps"
}

# --- Release signing: UD_KEYSTORE*, else a local keystore outside the repo -------------------
# The local keystore lives in %USERPROFILE%\.usb-display-suite (never in the repo) and is reused,
# so later APKs install over earlier ones. Back it up: losing it means users must reinstall.
if ($Variant -eq 'Release' -and -not $env:UD_KEYSTORE) {
    $keyDir = Join-Path $env:USERPROFILE '.usb-display-suite'
    $keystore = Join-Path $keyDir 'release.jks'
    $passFile = Join-Path $keyDir 'release.pass'
    if (-not (Test-Path $keystore)) {
        New-Item -ItemType Directory -Force $keyDir | Out-Null
        $bytes = New-Object byte[] 24
        [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
        $pass = [Convert]::ToBase64String($bytes) -replace '[+/=]', 'x'
        & (Join-Path $jdk 'bin\keytool.exe') -genkeypair -v -keystore $keystore -storetype PKCS12 `
            -alias usbdisplay -keyalg RSA -keysize 3072 -validity 10000 `
            -storepass $pass -keypass $pass -dname 'CN=USB Display Suite' | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "keytool failed ($LASTEXITCODE)" }
        Set-Content -Path $passFile -Value $pass -Encoding ASCII -NoNewline
        Write-Warning "Created local release keystore $keystore. Back it up with $passFile."
    }
    $env:UD_KEYSTORE = $keystore
    $env:UD_KEYSTORE_PASSWORD = (Get-Content $passFile -Raw).Trim()
    $env:UD_KEY_ALIAS = 'usbdisplay'
    $env:UD_KEY_PASSWORD = $env:UD_KEYSTORE_PASSWORD
}

# --- Build -----------------------------------------------------------------------------------
$tasks = @('clean', "assemble$Variant")
if ($Test) { $tasks += "test${Variant}UnitTest" }
Push-Location $project
try {
    & (Join-Path $project 'gradlew.bat') @tasks --no-daemon --console=plain
    if ($LASTEXITCODE -ne 0) { throw "Gradle failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}

# --- Locate and verify the APK ---------------------------------------------------------------
$outDir = Join-Path $project "app\build\outputs\apk\$($Variant.ToLower())"
$apk = Get-ChildItem $outDir -Filter *.apk -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $apk -or $apk.Length -eq 0) { throw "No APK produced in $outDir" }
Write-Host ("APK ({0:N1} MB): {1}" -f ($apk.Length / 1MB), $apk.FullName) -ForegroundColor Green
$apk.FullName
