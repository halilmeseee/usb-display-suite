<#
.SYNOPSIS
  Downloads the pinned FFmpeg shared build (headers + import libs + DLLs, with hevc_qsv /
  hevc_nvenc / hevc_amf / libx264 / libopus) into host-windows/third_party/ffmpeg.

.DESCRIPTION
  Source: BtbN/FFmpeg-Builds, one fixed autobuild release (reproducible, SHA256-checked).
  The build is GPL (it contains libx264). The script also writes third_party/ffmpeg/SOURCE.txt
  with the exact FFmpeg version and the links to its corresponding source; the release package
  ships that file next to the DLLs (GPL compliance). .cargo/config.toml points FFMPEG_DIR here.

.PARAMETER Force
  Download again even if FFmpeg is already present.
#>
param(
    [switch]$Force,
    [string]$Tag = 'autobuild-2026-12-05-12-43',
    [string]$Asset = 'ffmpeg-n9.1-10-g918444b930-win64-gpl-shared-9.1.zip',
    [string]$Sha256 = '83ec4c92ed53b5d9557078e0345089c48897469a9136a858031f1a65c6156d56',
    # FFmpeg version string of that build and the FFmpeg commit it was built from.
    [string]$Version = 'n9.1-10-g918444b930-20261205',
    [string]$Commit = '918444b930d1a89176b21e131d013d26c53748c9'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root 'third_party\ffmpeg'
$releaseUrl = "https://github.com/BtbN/FFmpeg-Builds/releases/tag/$Tag"

function Write-SourceInfo {
    $header = Join-Path $dest 'include\libavutil\ffversion.h'
    $actual = if (Test-Path $header) {
        (Select-String -Path $header -Pattern 'FFMPEG_VERSION "([^"]+)"').Matches[0].Groups[1].Value
    }
    if ($actual -ne $Version) {
        Write-Warning "third_party\ffmpeg is FFmpeg '$actual', not the pinned '$Version'. Run with -Force."
        return
    }
    @"
FFmpeg shared libraries bundled with USB Display Suite
======================================================

Version:  FFmpeg $Version
License:  GNU General Public License v3 or later (this build includes libx264); see LICENSE.txt
Binaries: $releaseUrl
          ($Asset)

Corresponding source code
-------------------------
FFmpeg source at the exact commit of this build:
  https://github.com/FFmpeg/FFmpeg/tree/$Commit
  https://github.com/FFmpeg/FFmpeg/archive/$Commit.tar.gz
Build scripts, with the pinned versions of every library they compile in (x264, opus, ...):
  https://github.com/BtbN/FFmpeg-Builds/tree/$Tag
"@ | Set-Content -Path (Join-Path $dest 'SOURCE.txt') -Encoding UTF8
}

if ((Test-Path (Join-Path $dest 'lib\avcodec.lib')) -and -not $Force) {
    Write-Host "FFmpeg already present: $dest  (use -Force to re-download)"
    Write-SourceInfo
    exit 0
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("ud-ffmpeg-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    $zip = Join-Path $tmp $Asset
    $url = "https://github.com/BtbN/FFmpeg-Builds/releases/download/$Tag/$Asset"
    Write-Host "Downloading: $url"
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash
    if ($hash -ne $Sha256) { throw "SHA256 mismatch for $Asset`: $hash (expected $Sha256)" }
    Expand-Archive -Path $zip -DestinationPath $tmp -Force
    $inner = Get-ChildItem $tmp -Directory | Select-Object -First 1
    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
    New-Item -ItemType Directory -Force (Split-Path $dest) | Out-Null
    Move-Item $inner.FullName $dest
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
Write-SourceInfo
Write-Host "FFmpeg installed: $dest"
