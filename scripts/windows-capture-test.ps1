# Records the virtual display on a Windows host. Run by scripts/pass-test-2.sh.
#
#   windows-capture-test.ps1 FOLDER SECONDS
#
# FOLDER holds remote-host.exe and gets video.h265, video.csv and report.txt. This
# has to run as administrator. The recording itself runs in the desktop session of
# the user at the console, who must be signed in, unlocked and an administrator.

param([string]$Folder, [int]$Seconds)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$name = 'flow-pass-test-2'

function Get-Display {
    Get-PnpDevice -Class Display -PresentOnly | Where-Object { $_.HardwareID -contains 'Root\MttVDD' }
}
function Show-Screens($when) {
    foreach ($c in Get-CimInstance Win32_VideoController | Sort-Object Name) {
        "screen $when $($c.Name): $($c.CurrentHorizontalResolution)x$($c.CurrentVerticalResolution)"
    }
}

Add-Type -TypeDefinition 'using System.Runtime.InteropServices; public class Console2 { [DllImport("kernel32.dll")] public static extern uint WTSGetActiveConsoleSessionId(); }'
$session = [int][Console2]::WTSGetActiveConsoleSessionId()
if (Get-Process LogonUI -ErrorAction SilentlyContinue | Where-Object SessionId -eq $session) { throw 'the console is locked' }
$explorer = Get-CimInstance Win32_Process -Filter "Name='explorer.exe' AND SessionId=$session" | Select-Object -First 1
if (!$explorer) { throw 'nobody is signed in at the console' }
$owner = Invoke-CimMethod -InputObject $explorer -MethodName GetOwner
$user = "$($owner.Domain)\$($owner.User)"
$display = Get-Display
if (!$display) { throw 'Virtual Display Driver is not installed' }
if ("$($display.Problem)" -ne 'CM_PROB_DISABLED') { throw 'the virtual display is already on' }
"NVIDIA driver: $(nvidia-smi --query-gpu=driver_version --format=csv,noheader)"
Show-Screens 'before'

# If everything else fails, this switches the virtual display off again.
$undo = New-ScheduledTaskAction -Execute "$env:windir\System32\pnputil.exe" -Argument "/disable-device $($display.InstanceId)"
$when = New-ScheduledTaskTrigger -Once -At (Get-Date).AddSeconds($Seconds + 300)
$system = New-ScheduledTaskPrincipal -UserId SYSTEM -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries -Priority 4
Register-ScheduledTask "$name-undo" -Force -Action $undo -Trigger $when -Principal $system -Settings $settings | Out-Null
try {
    $command = "/v:on /c $Folder\remote-host.exe capture --mode 1920x1080@60 --test-picture --seconds $Seconds --output $Folder\video.h265 2> $Folder\report.txt & echo exit !errorlevel!>> $Folder\report.txt"
    $run = New-ScheduledTaskAction -Execute "$env:windir\System32\cmd.exe" -Argument $command
    $person = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
    Register-ScheduledTask $name -Force -Action $run -Principal $person -Settings $settings | Out-Null
    Start-ScheduledTask $name
    $end = (Get-Date).AddSeconds($Seconds + 60)
    do {
        Start-Sleep 1
        $done = (Test-Path "$Folder\report.txt") -and (Select-String '^exit' "$Folder\report.txt" -Quiet)
    } until ($done -or (Get-Date) -gt $end)
    if (!$done) { 'the recording did not end in time' }
    Start-Sleep 1
} finally {
    # Ends only the copy that was started here. Its helper restores the screens.
    Get-Process remote-host -ErrorAction SilentlyContinue | Where-Object Path -eq "$Folder\remote-host.exe" |
        Stop-Process -Force -ErrorAction SilentlyContinue
    if ("$((Get-Display).Problem)" -ne 'CM_PROB_DISABLED') {
        'the virtual display was still on'
        pnputil /disable-device $display.InstanceId | Out-Null
        Start-Sleep 2
    }
    Unregister-ScheduledTask $name -Confirm:$false -ErrorAction SilentlyContinue
    if ("$((Get-Display).Problem)" -eq 'CM_PROB_DISABLED') { Unregister-ScheduledTask "$name-undo" -Confirm:$false }
}
Show-Screens 'after'
