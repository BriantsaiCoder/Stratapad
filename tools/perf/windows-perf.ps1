# Windows PowerShell 5.1. Run from a local Windows 11 VM with generated fixtures.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('Bench','Wheel','Drag','Idle','Blank')][string]$Mode='Bench',
    [string]$Fixture='testdata\local\big.log',
    [ValidateRange(1,100)][int]$Rounds=5,
    [string]$Baseline,
    [string]$OutputRoot='target\perf'
)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
. "$PSScriptRoot\report.ps1"
$exePath=(Get-Item -LiteralPath $Exe).FullName
$file=Get-Item -LiteralPath $Fixture
$directory=(New-Item -ItemType Directory -Path (Join-Path $OutputRoot ([guid]::NewGuid()))).FullName
$hash=(Get-FileHash -LiteralPath $exePath).Hash
$inputHash=(Get-FileHash -LiteralPath $file.FullName).Hash
$os=Get-CimInstance Win32_OperatingSystem
$hardware=[ordered]@{
    OS=$os.Version; Arch=$env:PROCESSOR_ARCHITECTURE; CPU=[Environment]::ProcessorCount
    RAMKiB=$os.TotalVisibleMemorySize
    GPU=@(Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion)
    Disk=@(Get-CimInstance Win32_DiskDrive | Select-Object Model)
}
if ($Mode -in 'Wheel','Drag') {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class WheelProbe {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hwnd, ref long point);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
    public static void Scroll(IntPtr hwnd) {
        long pt = (180L << 32) | 200L;
        if (hwnd == IntPtr.Zero || GetForegroundWindow() != hwnd || !ClientToScreen(hwnd, ref pt) ||
            !PostMessageW(hwnd, 0x20a, new IntPtr(-120 << 16), new IntPtr((int)((pt >> 16 & 0xffff0000L) | (pt & 0xffff)))))
            throw new InvalidOperationException("Keep the test viewer in front.");
    }
}
'@
}
Write-Host "Results: $directory"
$reports = foreach ($round in 1..$Rounds) {
    $log=Join-Path $directory "$round.log"
    $options=@{FilePath=$exePath; RedirectStandardError=$log; PassThru=$true}
    if ($Mode -ne 'Blank') {
        $options.ArgumentList = $(if ($Mode -eq 'Bench') { '--bench ' } else { '' }) + '"' + $file.FullName + '"'
    }
    $p=Start-Process @options
    $cost=$null
    try {
        # Keep the native handle alive through WaitForExit on Windows PowerShell 5.1.
        $null=$p.Handle
        if ($Mode -ne 'Bench') {
            Start-Sleep -Seconds $(if ($Mode -eq 'Idle') { 12 } else { 4 })
            $p.Refresh()
            if ($p.HasExited -or !$p.MainWindowHandle.ToInt64()) { throw 'Missing test window' }
            if ($Mode -in 'Wheel','Drag') {
                $focus=[Diagnostics.Stopwatch]::StartNew()
                while ([WheelProbe]::GetForegroundWindow() -ne $p.MainWindowHandle) {
                    if ($p.HasExited -or $focus.Elapsed.TotalSeconds -ge 45) { throw 'Test window not focused' }
                    Start-Sleep -Milliseconds 100
                }
                Start-Sleep -Milliseconds 1500
            }
            if ($Mode -eq 'Idle') {
                $cpu=$p.TotalProcessorTime
                $clock=[Diagnostics.Stopwatch]::StartNew()
                Start-Sleep -Seconds 10
                $p.Refresh()
                $cost=@{PrivateBytes=$p.PrivateMemorySize64; CPUPercent=100*($p.TotalProcessorTime-$cpu).TotalMilliseconds/$clock.Elapsed.TotalMilliseconds}
            } elseif ($Mode -eq 'Wheel') {
                $clock=[Diagnostics.Stopwatch]::StartNew()
                foreach ($i in 0..119) {
                    $remaining=$i*1000/60-$clock.Elapsed.TotalMilliseconds
                    if ($remaining -gt 0) { Start-Sleep -Milliseconds ([int]$remaining) }
                    [WheelProbe]::Scroll($p.MainWindowHandle)
                }
                Start-Sleep -Milliseconds 700
            } elseif ($Mode -eq 'Drag') {
                Write-Host 'Drag the vertical scrollbar for 10 seconds.'
                foreach ($sample in 1..100) {
                    if ([WheelProbe]::GetForegroundWindow() -ne $p.MainWindowHandle) { throw 'Lost focus' }
                    Start-Sleep -Milliseconds 100
                }
            }
            if (!$p.CloseMainWindow()) { throw 'Window did not accept close' }
        }
        if (!$p.WaitForExit(40000)) { throw 'Viewer timed out' }
        $p.WaitForExit()
        if ($null -eq $p.ExitCode) { throw 'Missing process exit code' }
        $result=Read-FrameTrace (Get-Content -LiteralPath $log) $Mode $p.ExitCode
        $result.Round=$round
        $result.ProcessId=$p.Id
        $result.Idle=$cost
        $result
    } finally {
        if (!$p.HasExited) {
            $null=$p.CloseMainWindow()
            if (!$p.WaitForExit(5000)) { $p.Kill() }
        }
        $p.Dispose()
    }
}
$reports=@($reports)
$summary=[ordered]@{Schema=1; Mode=$Mode; ExeSHA256=$hash; FixtureSHA256=$inputHash; Bytes=$file.Length
    Hardware=$hardware; Runs=$reports; FullAcceptance='Not assessed'}
if ($Baseline) {
    $old=Get-Content -LiteralPath $Baseline -Raw | ConvertFrom-Json
    if ($old.Schema -ne 1 -or $old.Mode -ne $Mode -or $old.FixtureSHA256 -ne $inputHash -or
        $old.Runs.Count -ne $Rounds -or ($old.Hardware|ConvertTo-Json -Depth 6) -ne ($hardware|ConvertTo-Json -Depth 6)) {
        throw 'Incompatible baseline'
    }
    $summary.BaselineSHA256=$old.ExeSHA256
    for ($i=0;$i -lt $Rounds;$i++) {
        $r=$reports[$i]; $b=$old.Runs[$i]
        foreach ($field in 'Width','Height','Scale','MilliHz') {
            if ($r[$field] -ne $b.$field) { throw 'Different viewport or refresh rate' }
        }
        $r.DrawStartDeltaMs=$r.FirstDrawMs-$b.FirstDrawMs
        if ($r.Contains('Work')) {
            $r.WorkP99DeltaMs=$r.Work.P99-$b.Work.P99
            $r.ReadP99DeltaMs=$r.Read.P99-$b.Read.P99
            $r.DrawP99DeltaMs=$r.Draw.P99-$b.Draw.P99
        }
    }
}
$summary | ConvertTo-Json -Depth 8 | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'report.json')
Write-Output $directory
