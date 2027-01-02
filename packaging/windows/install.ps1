# Installs Remote Client for this user, and Remote Host for this computer.
# Without options it asks. Only the host needs an administrator, for whom Windows asks.
param(
    [switch]$Client,        # install the client
    [switch]$Autostart,     # the client opens when the user signs in
    [switch]$NoAutostart,   # it does not; without either of them, this stays as it is
    [switch]$HostToo,       # install the host, which always starts with Windows
    [switch]$Firewall,      # let computers of the local network reach the host
    [switch]$NoFirewall,    # take that away again; without either of them, it stays as it is
    [switch]$Elevated       # used by this script itself
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$hostProgram = Join-Path $env:ProgramFiles 'Remote Host\remote-host.exe'
$rule = 'RemoteHost-LocalNetwork'
$start = Join-Path ([Environment]::GetFolderPath('Startup')) 'Remote Client.lnk'
# What the part with the rights of an administrator answers if only the firewall failed.
$onlyFirewallFailed = 2

function Ask($question, $usual) {
    $keys = if ($usual) { 'Y/n' } else { 'y/N' }
    while ($true) {
        $answer = (Read-Host "$question [$keys]").Trim()
        if ($answer -eq '') { return $usual }
        if ($answer -match '^(y|yes|j|ja)$') { return $true }
        if ($answer -match '^(n|no|nei)$') { return $false }
    }
}

function Install-Client {
    $folder = Join-Path $env:LOCALAPPDATA 'Programs\Remote Client'
    $program = Join-Path $folder 'remote-client.exe'
    if (Get-Process remote-client -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $program }) {
        throw 'Remote Client is open. Close it, and install again.'
    }
    New-Item -ItemType Directory -Force $folder | Out-Null
    foreach ($name in 'remote-client.exe', 'avcodec-63.dll', 'avutil-61.dll', 'uninstall.ps1', 'LICENSE.txt', 'FFmpeg-LICENSE.txt') {
        Copy-Item (Join-Path $here $name) $folder -Force
        Unblock-File (Join-Path $folder $name)
    }
    # The first pre-release had it.
    Remove-Item (Join-Path $folder 'swresample-7.dll') -ErrorAction SilentlyContinue
    & $program add-to-menu | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Remote Client could not be added to the Start menu.' }
    $entry = Join-Path ([Environment]::GetFolderPath('Programs')) 'Remote Client.lnk'
    $opens = $Autostart -or ((Test-Path $start) -and -not $NoAutostart)
    if ($opens) { Copy-Item $entry $start -Force }
    elseif (Test-Path $start) { Remove-Item $start }

    # For "Installed apps" in the settings of Windows.
    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Remote Client'
    New-Item $key -Force | Out-Null
    $remove = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$folder\uninstall.ps1`" -Client -FromSettings"
    $size = (Get-ChildItem $folder | Measure-Object Length -Sum).Sum / 1KB
    $values = @{ DisplayName = 'Remote Client'; Publisher = 'Bolt J Woofson'; DisplayVersion = 'pre-release'
        DisplayIcon = "$env:APPDATA\remote-flow\client.ico"; InstallLocation = $folder; UninstallString = $remove }
    foreach ($name in $values.Keys) { Set-ItemProperty $key $name $values[$name] }
    foreach ($name in 'NoModify', 'NoRepair') { Set-ItemProperty $key $name 1 -Type DWord }
    Set-ItemProperty $key EstimatedSize ([int]$size) -Type DWord
    Write-Host 'Remote Client is installed. It is in the Start menu.' -ForegroundColor Green
    if ($opens) { Write-Host 'It opens when you sign in.' }
}

# With the rights of an administrator. Returns whether the firewall is as it should be.
function Install-Host {
    $program = Join-Path $here 'remote-host.exe'
    # It copies itself, and the mark of a download would go along.
    Unblock-File $program
    & $program install --update | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Remote Host was not installed.' }
    try {
        if ($Firewall -or $NoFirewall) {
            Get-NetFirewallRule -Name $rule -ErrorAction SilentlyContinue | Remove-NetFirewallRule
        }
        if ($Firewall) {
            # An update keeps the port, which may be another one.
            $line = (Get-CimInstance Win32_Service -Filter "Name='RemoteHost'").PathName
            $port = if ($line -match '--listen"?\s+"?[^\s"]*:(\d+)') { $Matches[1] } else { '47600' }
            # Not on public networks, where everybody else is in the local network too.
            New-NetFirewallRule -Name $rule -DisplayName 'Remote Host (local network)' -Direction Inbound `
                -Action Allow -Program $hostProgram -Protocol UDP -LocalPort $port -RemoteAddress LocalSubnet `
                -Profile Private, Domain | Out-Null
            Write-Host 'Computers of private local networks can reach the host.'
        }
        return $true
    } catch {
        Write-Host "The firewall of Windows was not changed: $($_.Exception.Message)" -ForegroundColor Red
        return $false
    }
}

function Test-Administrator {
    $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

try {
    if ($Elevated) {
        if (Install-Host) { Start-Sleep 3; exit 0 }
        Read-Host 'Press Enter to close' | Out-Null
        exit $onlyFirewallFailed
    }
    foreach ($name in 'remote-client.exe', 'remote-host.exe', 'avcodec-63.dll', 'avutil-61.dll') {
        if (-not (Test-Path (Join-Path $here $name))) { throw 'Files are missing. Extract the whole zip file first.' }
    }
    Write-Host "`nRemote, pre-release`n"
    $nvidia = @(Get-CimInstance Win32_VideoController | Where-Object { $_.PNPDeviceID -like 'PCI\VEN_10DE*' })
    if (-not ($Client -or $HostToo)) {
        $Client = Ask 'Install Remote Client, to use other computers from this one?' $true
        if ($Client) {
            $Autostart = Ask 'Open Remote Client each time you sign in?' (Test-Path $start)
            $NoAutostart = -not $Autostart
        }
        if ($nvidia) {
            $HostToo = Ask 'Install Remote Host, so that others can use this computer? It starts with Windows.' $true
            if ($HostToo) {
                # After the first time, as it was.
                $open = -not (Test-Path $hostProgram) -or [bool](Get-NetFirewallRule -Name $rule -ErrorAction SilentlyContinue)
                $Firewall = Ask 'Let computers of your local network through the firewall of Windows to it?' $open
                $NoFirewall = -not $Firewall
            }
        }
    }
    if (-not $nvidia) {
        Write-Host 'Remote Host needs an NVIDIA graphics card so far, and this computer has none. It is left out.' -ForegroundColor Yellow
        if ($HostToo -and -not $Client) { exit 1 }
        $HostToo = $false
    }
    if ($Client) { Install-Client }
    if ($HostToo) {
        if (Test-Administrator) { $firewallIsFine = Install-Host }
        else {
            $options = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Elevated"
            if ($Firewall) { $options += ' -Firewall' }
            if ($NoFirewall) { $options += ' -NoFirewall' }
            $run = Start-Process powershell.exe $options -Verb RunAs -Wait -PassThru
            if ($run.ExitCode -notin 0, $onlyFirewallFailed) { throw 'Remote Host was not installed.' }
            $firewallIsFine = $run.ExitCode -eq 0
        }
        Write-Host 'Remote Host is installed, and starts with Windows. Its icon is next to the clock.' -ForegroundColor Green
        if (-not $firewallIsFine) {
            Write-Host 'Only the firewall of Windows could not be changed. Look there who can reach the host.' -ForegroundColor Yellow
        } elseif ($Firewall -and (Get-NetConnectionProfile -ErrorAction SilentlyContinue | Where-Object NetworkCategory -eq 'Public')) {
            Write-Host ('Windows treats a network of this computer as public, and nobody can reach the host from there. ' +
                'If it is your own, choose "Private network" for it in the settings of Windows, "Network & internet".') -ForegroundColor Yellow
        }
        if (-not (Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object FriendlyName -like '*Virtual Display Driver*')) {
            Write-Host 'The host also needs the Virtual Display Driver, which is not installed here. See README.txt.' -ForegroundColor Yellow
        }
    }
    exit 0
} catch {
    Write-Host $_.Exception.Message -ForegroundColor Red
    if ($Elevated) { Read-Host 'Press Enter to close' | Out-Null }
    exit 1
}
