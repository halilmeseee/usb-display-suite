#Requires -RunAsAdministrator
<#
.SYNOPSIS
  Removes the Root\UsbDisplayIdd device and deletes the driver package from the driver store.
  Uses PowerShell cmdlets instead of parsing pnputil text (which is localized).
#>
$ErrorActionPreference = 'Stop'

$devices = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains 'Root\UsbDisplayIdd' }
foreach ($d in $devices) {
    Write-Host "Removing device $($d.InstanceId)"
    pnputil /remove-device $d.InstanceId | Out-Null
}

$packages = Get-WindowsDriver -Online | Where-Object { $_.OriginalFileName -like '*\usbdisplayidd.inf' }
foreach ($p in $packages) {
    Write-Host "Deleting driver package $($p.Driver)"
    pnputil /delete-driver $p.Driver /uninstall /force | Out-Null
}
Write-Host 'UsbDisplayIdd removed.'
