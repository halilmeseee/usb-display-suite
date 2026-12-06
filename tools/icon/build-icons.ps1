<#
.SYNOPSIS
  Regenerates the USB Display icons (Windows .ico, preview PNG, Android adaptive foreground).
  The outputs are committed; run this only after changing tools\icon\IconGen.cs.
#>
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$out = Join-Path $env:TEMP 'UsbDisplay-IconGen.exe'
& $csc /nologo /optimize+ /warnaserror+ /r:System.Drawing.dll "/out:$out" (Join-Path $PSScriptRoot 'IconGen.cs')
if ($LASTEXITCODE -ne 0) { throw "csc failed ($LASTEXITCODE)" }
try {
    & $out $repo
    if ($LASTEXITCODE -ne 0) { throw "IconGen failed ($LASTEXITCODE)" }
} finally {
    Remove-Item $out -Force -ErrorAction SilentlyContinue
}
