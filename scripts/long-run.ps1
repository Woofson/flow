# The same as scripts/long-run.sh, for Windows.
#
#   powershell -File long-run.ps1 -Folder FOLDER -Seconds SECONDS -Program PROGRAM -Arguments "..."
#
# Has to run in the session of the user who is signed in at the screen, in a console of its
# own: after SECONDS, everything in this console gets a Ctrl+C.

param(
    [Parameter(Mandatory)] [string] $Folder,
    [Parameter(Mandatory)] [int] $Seconds,
    [Parameter(Mandatory)] [string] $Program,
    [string] $Arguments = ''
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $Folder | Out-Null
$log = Join-Path $Folder 'log.txt'
$memory = Join-Path $Folder 'memory.csv'
$run = Start-Process $Program -ArgumentList $Arguments -PassThru -NoNewWindow `
    -RedirectStandardError $log -RedirectStandardOutput (Join-Path $Folder 'out.txt')
# Without this, the exit code is not kept.
$null = $run.Handle
Add-Type -Namespace Flow -Name Console -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern bool SetConsoleCtrlHandler(IntPtr handler, bool add);
[DllImport("kernel32.dll")] public static extern bool GenerateConsoleCtrlEvent(uint what, uint group);
'@
# Only this script ignores Ctrl+C from now on. The program was started before.
$null = [Flow.Console]::SetConsoleCtrlHandler([IntPtr]::Zero, $true)

'seconds,normal_kb,graphics_kb' | Set-Content $memory -Encoding ascii
$clock = [Diagnostics.Stopwatch]::StartNew()
$next = 0
while (!$run.WaitForExit(1000)) {
    $passed = [int]$clock.Elapsed.TotalSeconds
    if ($passed -ge $Seconds) {
        $null = [Flow.Console]::GenerateConsoleCtrlEvent(0, 0)
        if (!$run.WaitForExit(20000)) { $run.Kill(); $run.WaitForExit() }
        break
    }
    if ($passed -lt $next) { continue }
    $next += 10
    $run.Refresh()
    $normal = [long]($run.PrivateMemorySize64 / 1KB)
    $graphics = ''
    try {
        $path = "\GPU Process Memory(pid_$($run.Id)_*)\Dedicated Usage"
        $all = (Get-Counter $path).CounterSamples
        $graphics = [long](($all | Measure-Object CookedValue -Sum).Sum / 1KB)
    } catch { }
    if (!$run.HasExited) { "$passed,$normal,$graphics" | Add-Content $memory -Encoding ascii }
}
"exit $($run.ExitCode)" | Add-Content $log -Encoding ascii
