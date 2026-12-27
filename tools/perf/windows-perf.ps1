# Windows PowerShell 5.1. Run from a local Windows 11 VM with generated fixtures.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('Bench','Wheel','Drag','Idle','Blank')][string]$Mode='Bench',
    [string]$Fixture='testdata\local\big.log',
    [ValidateRange(1,100)][int]$Rounds=5,
    [string]$Baseline,
    [switch]$LegacyNoPrefetch,
    [string]$OutputRoot='target\perf'
)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
. "$PSScriptRoot\report.ps1"
if ($Mode -eq 'Drag' -and $Baseline) { throw 'Manual drag gestures are not comparable' }
$exePath=(Get-Item -LiteralPath $Exe).FullName
$file=Get-Item -LiteralPath $Fixture
$directory=(New-Item -ItemType Directory -Path (Join-Path $OutputRoot ([guid]::NewGuid()))).FullName
$hash=(Get-FileHash -LiteralPath $exePath).Hash
$inputHash=(Get-FileHash -LiteralPath $file.FullName).Hash
$cache='Warm-up by EXE and fixture hashing'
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
    $code=$null
    $gesture=$null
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
                $gesture=@{StartUtc=[DateTime]::UtcNow.ToString('o')}
                foreach ($sample in 1..100) {
                    if ([WheelProbe]::GetForegroundWindow() -ne $p.MainWindowHandle) { throw 'Lost focus' }
                    Start-Sleep -Milliseconds 100
                }
                $gesture.EndUtc=[DateTime]::UtcNow.ToString('o')
            }
            if (!$p.CloseMainWindow()) { throw 'Window did not accept close' }
        }
        if (!$p.WaitForExit(40000)) { throw 'Viewer timed out' }
        $p.WaitForExit()
        if ($null -eq $p.ExitCode) { throw 'Missing process exit code' }
        $code=$p.ExitCode
        $result=Read-FrameTrace (Get-Content -LiteralPath $log) $Mode $code -LegacyNoPrefetch:$LegacyNoPrefetch
        $result.Cache=$cache
        $result.DragPrompt=$gesture
        $result.Round=$round
        $result.ProcessId=$p.Id
        $result.Idle=$cost
        $result
    } catch {
        if ($p.HasExited) { $code=$p.ExitCode }
        $failure=[ordered]@{Mode=$Mode; Round=$round; ExitCode=$code; Log=$log; Reason=$_.Exception.Message}
        $failure | ConvertTo-Json | Set-Content -LiteralPath "$directory\failure.json" -Encoding UTF8
        throw ($failure | ConvertTo-Json -Compress)
    } finally {
        if (!$p.HasExited) {
            $null=$p.CloseMainWindow()
            if (!$p.WaitForExit(5000)) { $p.Kill() }
        }
        $p.Dispose()
    }
}
$reports=@($reports)
$summary=[ordered]@{Schema=2; Mode=$Mode; ExeSHA256=$hash; FixtureSHA256=$inputHash; Bytes=$file.Length
    Hardware=$hardware; Runs=$reports; FullAcceptance='Not assessed'}
$summary | ConvertTo-Json -Depth 8 | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'report.json')
if ($Baseline) { try {
    $old=Get-Content -LiteralPath $Baseline -Raw | ConvertFrom-Json
    if ($old.Schema -ne $summary.Schema -or $old.Mode -ne $Mode -or $old.FixtureSHA256 -ne $inputHash -or
        $old.Runs.Count -ne $Rounds -or ($old.Hardware|ConvertTo-Json -Depth 6) -ne ($hardware|ConvertTo-Json -Depth 6)) {
        throw 'Incompatible baseline'
    }
    $summary.BaselineSHA256=$old.ExeSHA256
    for ($i=0;$i -lt $Rounds;$i++) {
        $r=$reports[$i]; $b=$old.Runs[$i]
        foreach ($field in 'Width','Height','Scale','MilliHz','Cache') {
            if ($r[$field] -ne $b.$field) { throw "Incompatible baseline field: $field" }
        }
        $r.DrawStartDeltaMs=$r.FirstDrawMs-$b.FirstDrawMs
        if ($r.Contains('Work')) {
            $r.WorkP99DeltaMs=$r.Work.P99-$b.Work.P99
            $r.ReadP99DeltaMs=$r.Read.P99-$b.Read.P99
            $r.DrawP99DeltaMs=$r.Draw.P99-$b.Draw.P99
        }
    }
    $summary | ConvertTo-Json -Depth 8 | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'comparison.json')
} catch {
    $_.Exception.Message | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'comparison-error.txt')
    throw
} }
Write-Output $directory
