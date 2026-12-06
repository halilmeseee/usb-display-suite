#Requires -RunAsAdministrator
<#
.SYNOPSIS
  Installs (or updates) the UsbDisplayIdd test-signed driver and creates the
  Root\UsbDisplayIdd device.

.PARAMETER Configuration
  Release (default) or Debug - which build output to install.

  Prerequisites:
    * Test signing enabled:  bcdedit /set testsigning on   (then reboot)
    * Driver built (UsbDisplayIdd.sln, x64) with the WDK NuGet package - see driver-idd\README.md.
#>
param([ValidateSet('Release', 'Debug')][string]$Configuration = 'Release')
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root "UsbDisplayIdd\x64\$Configuration"
$pkg = Join-Path $out 'UsbDisplayIdd'
$inf = Join-Path $pkg 'UsbDisplayIdd.inf'
if (-not (Test-Path $inf)) { throw "Driver package not found: $pkg (build UsbDisplayIdd.sln x64 $Configuration first)" }

if (-not (bcdedit /enum '{current}' | Select-String -Quiet 'testsigning\s+Yes')) {
    throw "Test signing is off. Run 'bcdedit /set testsigning on' as admin and reboot."
}

# Trust the WDK test certificate used to sign the package.
$cer = Get-ChildItem $out -Filter *.cer -ErrorAction SilentlyContinue | Select-Object -First 1
if ($cer) {
    foreach ($store in 'Root', 'TrustedPublisher') {
        Import-Certificate -FilePath $cer.FullName -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
    }
    Write-Host "Test certificate trusted: $($cer.Name)"
} else {
    Write-Warning "No .cer found in $out; assuming the signing certificate is already trusted."
}

# devcon.exe: from the restored WDK NuGet package (driver-idd\packages), else from an installed WDK.
$devconRoots = @(
    (Join-Path $root 'packages'),
    'C:\Program Files (x86)\Windows Kits\10\Tools'
) | Where-Object { Test-Path $_ }
$devcon = $devconRoots | ForEach-Object {
    Get-ChildItem $_ -Recurse -Filter devcon.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName | Select-Object -Last 1
} | Select-Object -First 1
if (-not $devcon) { throw 'devcon.exe not found. Run "nuget restore driver-idd\UsbDisplayIdd.sln" (WDK NuGet package ships it).' }

$existing = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains 'Root\UsbDisplayIdd' }
if ($existing) {
    Write-Host 'Updating existing UsbDisplayIdd device...'
    & $devcon.FullName update $inf 'Root\UsbDisplayIdd'
} else {
    Write-Host 'Installing UsbDisplayIdd device...'
    & $devcon.FullName install $inf 'Root\UsbDisplayIdd'
}
if ($LASTEXITCODE -ne 0) { throw "devcon failed ($LASTEXITCODE)" }
Write-Host 'Done. The adapter is idle until ud-host attaches a monitor.'
