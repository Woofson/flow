# Removes Remote Client of this user, and Remote Host of this computer. Without options it asks.
# Keys and settings stay, for another installation.
param([switch]$Client, [switch]$HostToo, [switch]$Elevated)
$ErrorActionPreference = 'Stop'
$folder = Join-Path $env:LOCALAPPDATA 'Programs\Remote Client'
$hostProgram = Join-Path $env:ProgramFiles 'Remote Host\remote-host.exe'

function Remove-Client {
    $program = Join-Path $folder 'remote-client.exe'
    if (Get-Process remote-client -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $program }) {
        throw 'Remote Client is open. Close it first.'
    }
    if (Test-Path $program) { & $program remove-from-menu | Out-Null }
    $start = Join-Path ([Environment]::GetFolderPath('Startup')) 'Remote Client.lnk'
    if (Test-Path $start) { Remove-Item $start }
    Set-Location $env:TEMP
    if (Test-Path $folder) { Remove-Item $folder -Recurse -Force }
    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Remote Client'
    if (Test-Path $key) { Remove-Item $key }
    Write-Host 'Remote Client was removed. Its key and settings are still there.' -ForegroundColor Green
}

function Remove-Host {
    # Not the installed one: it could not delete itself.
    & (Join-Path $PSScriptRoot 'remote-host.exe') uninstall | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Remote Host was not removed.' }
    Get-NetFirewallRule -Name 'RemoteHost-LocalNetwork' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
}

try {
    if ($Elevated) { Remove-Host; Start-Sleep 3; exit 0 }
    if (-not ($Client -or $HostToo)) {
        if (Test-Path $folder) { $Client = (Read-Host 'Remove Remote Client? [y/N]') -match '^(y|yes|j|ja)$' }
        if (Test-Path $hostProgram) { $HostToo = (Read-Host 'Remove Remote Host? [y/N]') -match '^(y|yes|j|ja)$' }
    }
    if ($Client) { Remove-Client }
    if ($HostToo) {
        $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
        if ($me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { Remove-Host }
        else {
            $options = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Elevated"
            $run = Start-Process powershell.exe $options -Verb RunAs -Wait -PassThru
            if ($run.ExitCode -ne 0) { throw 'Remote Host was not removed.' }
        }
        Write-Host 'Remote Host was removed.' -ForegroundColor Green
    }
    exit 0
} catch {
    Write-Host $_.Exception.Message -ForegroundColor Red
    if ($Elevated) { Read-Host 'Press Enter to close' | Out-Null }
    exit 1
}
