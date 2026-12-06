#Requires -RunAsAdministrator
<#
.SYNOPSIS
  One-click install for USB Display Suite: signs and installs the UsbDisplayIdd (IddCx)
  driver and sets up the "USB Display Tablet" speaker in the Windows sound menu.

.DESCRIPTION
  Driver part:
    1. Checks Secure Boot / test signing. A self-signed driver loads only with test signing on,
       and Windows refuses test signing while Secure Boot is on (EV + attestation/WHQL needed).
    2. Creates (or reuses) a self-signed code-signing certificate in LocalMachine\My and trusts it
       in LocalMachine\Root and LocalMachine\TrustedPublisher.
    3. Copies the built package to a staging folder, signs UsbDisplayIdd.dll (signtool),
       regenerates the catalog (inf2cat) and signs the .cat.
    4. pnputil /add-driver <inf> /install; creates the Root\UsbDisplayIdd device if it does not exist.

  Audio part ("USB Display Tablet" output):
    Windows has no built-in way to create a virtual audio endpoint; that needs a kernel audio
    driver. This script reuses VB-Audio Virtual Cable: if it is installed, its "CABLE Input"
    render endpoint is renamed to "USB Display Tablet" and enabled. ud-host captures that endpoint
    automatically, so choosing "USB Display Tablet" in the sound menu sends audio to the tablet.
    -InstallVBCable downloads the VB-Cable driver pack (third-party, donationware) and installs it
    after checking its Authenticode signature.

.PARAMETER Configuration
  Release (default) or Debug build output of driver-idd\UsbDisplayIdd.sln (x64).
.PARAMETER AudioOnly
  Only set up the "USB Display Tablet" audio output.
.PARAMETER SkipAudio
  Only install the display driver.
.PARAMETER InstallVBCable
  Download and install VB-Audio Virtual Cable when no virtual cable is present.
.PARAMETER EnableTestSigning
  Run "bcdedit /set testsigning on" when it is off (reboot needed afterwards).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\install-driver.ps1
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\install-driver.ps1 -AudioOnly -InstallVBCable
#>
[CmdletBinding()]
param(
    [ValidateSet('Release', 'Debug')][string]$Configuration = 'Release',
    [switch]$AudioOnly,
    [switch]$SkipAudio,
    [switch]$InstallVBCable,
    [switch]$EnableTestSigning,
    [string]$CertSubject = 'CN=USB Display Suite Test Signing',
    [string]$TabletEndpointName = 'USB Display Tablet',
    [string]$VBCableUrl = 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip'
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$driverRoot = Join-Path $repo 'driver-idd'

function Write-Step([string]$Text) { Write-Host "==> $Text" -ForegroundColor Cyan }

# ---------------------------------------------------------------------------------------------
# Signing policy checks
# ---------------------------------------------------------------------------------------------
function Get-SecureBootState {
    try { if (Confirm-SecureBootUEFI) { return 'On' } else { return 'Off' } }
    catch [System.PlatformNotSupportedException] { return 'Unsupported' }   # legacy BIOS
    catch { return 'Unknown' }
}

function Assert-DriverSigningPolicy {
    $secureBoot = Get-SecureBootState
    $testSigning = [bool](bcdedit /enum '{current}' | Select-String -Quiet 'testsigning\s+Yes')
    Write-Host "Secure Boot: $secureBoot, test signing: $(if ($testSigning) { 'On' } else { 'Off' })"

    if ($testSigning) { return }
    if ($secureBoot -eq 'On') {
        Write-Warning @"
Secure Boot is ON. Windows blocks self-signed (test-signed) drivers and refuses
'bcdedit /set testsigning on' while Secure Boot is enabled. Without an EV certificate plus
Microsoft attestation/WHQL signing, UsbDisplayIdd will NOT load.
Options: (1) disable Secure Boot in UEFI setup, then run this script with -EnableTestSigning
and reboot; or (2) submit the package for attestation signing (Partner Center, EV cert).
"@
        throw 'Driver install aborted: Secure Boot is on and test signing is off.'
    }
    if ($EnableTestSigning) {
        Write-Step 'Enabling test signing'
        bcdedit /set testsigning on | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "bcdedit failed ($LASTEXITCODE)" }
        Write-Warning 'Test signing enabled. REBOOT, then run this script again.'
        exit 3010
    }
    throw "Test signing is off. Re-run with -EnableTestSigning (or 'bcdedit /set testsigning on') and reboot."
}

# ---------------------------------------------------------------------------------------------
# Tools
# ---------------------------------------------------------------------------------------------
function Find-Tool([string]$Name, [string]$ArchPattern) {
    $roots = @(
        (Join-Path $driverRoot 'packages'),
        "${env:ProgramFiles(x86)}\Windows Kits\10\bin",
        "${env:ProgramFiles(x86)}\Windows Kits\10\Tools"
    ) | Where-Object { Test-Path $_ }
    $hit = $roots | ForEach-Object {
        Get-ChildItem $_ -Recurse -Filter $Name -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match $ArchPattern } | Sort-Object FullName | Select-Object -Last 1
    } | Select-Object -First 1
    if (-not $hit) {
        throw "$Name not found. Run 'nuget restore driver-idd\UsbDisplayIdd.sln' (WDK/SDK NuGet packages ship it)."
    }
    return $hit.FullName
}

function Invoke-Tool([string]$Exe, [string[]]$Arguments, [int[]]$OkCodes = @(0)) {
    & $Exe @Arguments | Out-Host
    if ($OkCodes -notcontains $LASTEXITCODE) { throw "$(Split-Path -Leaf $Exe) failed ($LASTEXITCODE)" }
    return $LASTEXITCODE
}

# ---------------------------------------------------------------------------------------------
# Certificate
# ---------------------------------------------------------------------------------------------
function Get-SigningCertificate {
    $cert = Get-ChildItem Cert:\LocalMachine\My -CodeSigningCert |
        Where-Object { $_.Subject -eq $CertSubject -and $_.NotAfter -gt (Get-Date).AddDays(30) -and $_.HasPrivateKey } |
        Sort-Object NotAfter -Descending | Select-Object -First 1
    if ($cert) {
        Write-Host "Reusing certificate $($cert.Thumbprint) (valid until $($cert.NotAfter.ToString('yyyy-MM-dd')))"
    } else {
        Write-Step "Creating self-signed certificate '$CertSubject'"
        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $CertSubject `
            -CertStoreLocation Cert:\LocalMachine\My -KeyAlgorithm RSA -KeyLength 3072 `
            -HashAlgorithm SHA256 -KeyExportPolicy NonExportable -NotAfter (Get-Date).AddYears(5)
    }
    $cerFile = Join-Path $env:TEMP 'UsbDisplaySuite-TestSigning.cer'
    Export-Certificate -Cert $cert -FilePath $cerFile -Force | Out-Null
    foreach ($store in 'Root', 'TrustedPublisher') {
        if (-not (Test-Path "Cert:\LocalMachine\$store\$($cert.Thumbprint)")) {
            Import-Certificate -FilePath $cerFile -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
            Write-Host "Trusted in LocalMachine\$store"
        }
    }
    Remove-Item $cerFile -Force
    return $cert
}

# ---------------------------------------------------------------------------------------------
# Driver
# ---------------------------------------------------------------------------------------------
function Install-DisplayDriver {
    Assert-DriverSigningPolicy

    $built = Join-Path $driverRoot "UsbDisplayIdd\x64\$Configuration\UsbDisplayIdd"
    foreach ($f in 'UsbDisplayIdd.inf', 'UsbDisplayIdd.dll') {
        if (-not (Test-Path (Join-Path $built $f))) {
            throw "$f not found in $built. Build driver-idd\UsbDisplayIdd.sln (x64 $Configuration) first."
        }
    }

    $signtool = Find-Tool 'signtool.exe' '\\x64\\'
    $inf2cat = Find-Tool 'Inf2Cat.exe' '\\x86\\'
    $cert = Get-SigningCertificate

    Write-Step 'Staging and signing the driver package'
    $stage = Join-Path $env:TEMP 'UsbDisplayIdd-package'
    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
    New-Item -ItemType Directory $stage | Out-Null
    Copy-Item (Join-Path $built 'UsbDisplayIdd.inf'), (Join-Path $built 'UsbDisplayIdd.dll') $stage

    $sign = @('sign', '/fd', 'SHA256', '/sm', '/s', 'My', '/sha1', $cert.Thumbprint)
    Invoke-Tool $signtool ($sign + (Join-Path $stage 'UsbDisplayIdd.dll')) | Out-Null
    Invoke-Tool $inf2cat @("/driver:$stage", '/os:10_X64', '/uselocaltime') | Out-Null
    $cat = Join-Path $stage 'UsbDisplayIdd.cat'
    if (-not (Test-Path $cat)) { throw "inf2cat did not produce $cat" }
    Invoke-Tool $signtool ($sign + $cat) | Out-Null
    Invoke-Tool $signtool @('verify', '/pa', '/c', $cat, (Join-Path $stage 'UsbDisplayIdd.dll')) | Out-Null

    Write-Step 'Installing with pnputil'
    $inf = Join-Path $stage 'UsbDisplayIdd.inf'
    # 3010 = reboot required, 259 = staged but no matching device to update yet.
    $rc = Invoke-Tool 'pnputil.exe' @('/add-driver', $inf, '/install') @(0, 259, 3010)

    $device = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains 'Root\UsbDisplayIdd' }
    if (-not $device) {
        # Root-enumerated device: pnputil cannot create it, devcon (WDK NuGet package) can.
        Write-Step 'Creating the Root\UsbDisplayIdd device'
        $devcon = Find-Tool 'devcon.exe' '\\x64\\'
        Invoke-Tool $devcon @('install', $inf, 'Root\UsbDisplayIdd') @(0, 1) | Out-Null
    }
    $device = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains 'Root\UsbDisplayIdd' }
    if (-not $device) { throw 'Root\UsbDisplayIdd device was not created.' }
    Write-Host "Display driver installed: $($device.FriendlyName) [$($device.Status)]" -ForegroundColor Green
    if ($rc -eq 3010) { Write-Warning 'Windows asks for a reboot to finish the driver update.' }
}

# ---------------------------------------------------------------------------------------------
# Audio: "USB Display Tablet" output
# ---------------------------------------------------------------------------------------------
$MMDevRender = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
$PKEY_DeviceDesc = '{a45c254e-df1c-4efd-8020-67d146a850e0},2'           # endpoint name in the sound menu
$PKEY_InterfaceName = '{b3f8fa53-0004-438e-9003-51a46e139bfc},6'        # driver/interface name

function Get-RenderEndpoints {
    Get-ChildItem $MMDevRender -ErrorAction SilentlyContinue | ForEach-Object {
        $props = Get-ItemProperty (Join-Path $_.PSPath 'Properties') -ErrorAction SilentlyContinue
        $state = (Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue).DeviceState
        [pscustomobject]@{
            Key       = $_.PSPath
            RawState  = [int]$state
            Name      = $props.$PKEY_DeviceDesc
            Interface = $props.$PKEY_InterfaceName
            State     = [int]$state -band 0xF   # 1 active, 2 disabled, 4 not present, 8 unplugged (high bits are flags)
        }
    }
}

function Find-VirtualCable {
    $all = @(Get-RenderEndpoints)
    $hit = $all | Where-Object { $_.Name -eq $TabletEndpointName } | Select-Object -First 1
    if (-not $hit) {
        $hit = $all | Where-Object {
            $_.State -ne 4 -and ("$($_.Name) $($_.Interface)" -match 'CABLE Input|VB-Audio|Virtual Audio|Virtual Cable')
        } | Select-Object -First 1
    }
    return $hit
}

function Install-VBCable {
    Write-Warning 'VB-Audio Virtual Cable is third-party donationware (https://vb-audio.com/Cable/).'
    $work = Join-Path $env:TEMP 'UsbDisplaySuite-VBCable'
    if (Test-Path $work) { Remove-Item $work -Recurse -Force }
    New-Item -ItemType Directory $work | Out-Null
    $zip = Join-Path $work 'vbcable.zip'
    Write-Step "Downloading $VBCableUrl"
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -Uri $VBCableUrl -OutFile $zip -UseBasicParsing
    Expand-Archive $zip -DestinationPath $work -Force
    $setup = Get-ChildItem $work -Recurse -Filter 'VBCABLE_Setup_x64.exe' | Select-Object -First 1
    if (-not $setup) { throw 'VBCABLE_Setup_x64.exe not found in the downloaded pack.' }
    $sig = Get-AuthenticodeSignature $setup.FullName
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'Burel|VB-Audio') {
        throw "VB-Cable installer signature check failed ($($sig.Status), $($sig.SignerCertificate.Subject))."
    }
    Write-Step 'Installing VB-Audio Virtual Cable (silent)'
    $p = Start-Process $setup.FullName -ArgumentList '-i', '-h' -Wait -PassThru
    if ($p.ExitCode -ne 0) { Write-Warning "VB-Cable setup exit code $($p.ExitCode)." }
    Start-Sleep -Seconds 3
}

function Rename-Endpoint($Endpoint) {
    $propsKey = Join-Path $Endpoint.Key 'Properties'
    try {
        Set-ItemProperty -Path $propsKey -Name $PKEY_DeviceDesc -Value $TabletEndpointName
        if ($Endpoint.State -eq 2) { Set-ItemProperty -Path $Endpoint.Key -Name 'DeviceState' -Value (($Endpoint.RawState -band -bnot 0xF) -bor 1) -Type DWord }
    } catch [System.UnauthorizedAccessException], [System.Security.SecurityException] {
        Write-Warning @"
Windows protects this audio endpoint's registry key. Rename it by hand (10 seconds):
  mmsys.cpl > Playback > '$($Endpoint.Name)' > Properties > General > name: $TabletEndpointName
ud-host also captures it under its current name, so audio works either way.
"@
        return $false
    }
    # The audio service caches endpoint names.
    Restart-Service -Name Audiosrv -Force -ErrorAction SilentlyContinue
    return $true
}

function Install-TabletAudio {
    Write-Step "Setting up the '$TabletEndpointName' audio output"
    $cable = Find-VirtualCable
    if (-not $cable) {
        if ($InstallVBCable) {
            Install-VBCable
            $cable = Find-VirtualCable
        }
        if (-not $cable) {
            Write-Warning @"
No virtual audio cable found, so no '$TabletEndpointName' output yet. ud-host keeps streaming the
whole system mix. To get a separate tablet speaker in the sound menu, run:
  powershell -ExecutionPolicy Bypass -File scripts\install-driver.ps1 -AudioOnly -InstallVBCable
"@
            return
        }
    }
    if ($cable.Name -eq $TabletEndpointName -and $cable.State -eq 1) {
        Write-Host "'$TabletEndpointName' already present and active." -ForegroundColor Green
        return
    }
    Write-Host "Using '$($cable.Name)' ($($cable.Interface))"
    if (Rename-Endpoint $cable) {
        Write-Host "'$TabletEndpointName' is now in the Windows sound menu; select it to play on the tablet." -ForegroundColor Green
    }
}

# ---------------------------------------------------------------------------------------------
if ($AudioOnly -and $SkipAudio) { throw '-AudioOnly and -SkipAudio exclude each other.' }
if (-not $AudioOnly) { Install-DisplayDriver }
if (-not $SkipAudio) { Install-TabletAudio }
Write-Host 'Done.'
