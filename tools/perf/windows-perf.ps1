# Windows PowerShell 5.1. Run from a local Windows 11 VM with generated fixtures.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('Bench','Wheel','Drag','Idle','Blank')][string]$Mode='Bench',
    [string]$Fixture='testdata\local\big.log',
    [ValidateRange(1,100)][int]$Rounds=5,
    [string]$Baseline,
    [switch]$LegacyNoPrefetch,
    [switch]$Cold,
    [switch]$Control,
    [string]$OutputRoot='target\perf'
)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
. "$PSScriptRoot\report.ps1"
if ($Mode -eq 'Drag' -and $Baseline) { throw 'Manual drag gestures are not comparable' }
if ($Control -and $Mode -in 'Blank','Idle') { throw 'Only page runs have a control' }
$exePath=(Get-Item -LiteralPath $Exe).FullName
$file=Get-Item -LiteralPath $Fixture
$directory=(New-Item -ItemType Directory -Path (Join-Path $OutputRoot ([guid]::NewGuid()))).FullName
$hash=(Get-FileHash -LiteralPath $exePath).Hash
$inputHash=(Get-FileHash -LiteralPath $file.FullName).Hash
$cache=$(if ($Cold) { 'Cache drop requested before each round' } else { 'Warm-up by EXE and fixture hashing' })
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
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class WheelProbe {
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern SafeWaitHandle CreateWaitableTimerExW(IntPtr attr, IntPtr name, uint flags, uint access);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool SetWaitableTimer(SafeWaitHandle timer, ref long due, int period, IntPtr callback, IntPtr arg, bool resume);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern uint WaitForSingleObject(SafeWaitHandle timer, uint timeout);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hwnd, ref long point);
    [DllImport("user32.dll", SetLastError=true)] static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
    static Win32Exception Failure(string api, int index) {
        int code = Marshal.GetLastWin32Error();
        return new Win32Exception(code, api + " failed (Win32 " + code + ", sent " + index + ")");
    }
    public static void Run(IntPtr hwnd, long[] sent, long[] returned) {
        // High-resolution, auto-reset timer. Only request SYNCHRONIZE and TIMER_MODIFY_STATE.
        using (var timer = CreateWaitableTimerExW(IntPtr.Zero, IntPtr.Zero, 2, 0x100002)) {
            if (timer.IsInvalid) throw Failure("CreateWaitableTimerExW", 0);
            long hz = Stopwatch.Frequency;
            long start = Stopwatch.GetTimestamp();
            for (int i = 0; i < sent.Length; i++) {
                // Anchor deadlines to the same origin. Keep late and catch-up samples.
                long target = start + i * hz / 60;
                long remaining;
                while ((remaining = target - Stopwatch.GetTimestamp()) > 0) {
                    long due = -Math.Max(1L, remaining * 10000000L / hz);
                    if (!SetWaitableTimer(timer, ref due, 0, IntPtr.Zero, IntPtr.Zero, false))
                        throw Failure("SetWaitableTimer", i);
                    uint status = WaitForSingleObject(timer, 1000);
                    if (status == 258) throw new TimeoutException("Wheel timer timed out after " + i + " messages");
                    if (status != 0) throw Failure("WaitForSingleObject", i);
                }
                long pt = (180L << 32) | 200L;
                if (hwnd == IntPtr.Zero || GetForegroundWindow() != hwnd || !ClientToScreen(hwnd, ref pt))
                    throw new InvalidOperationException("Lost test window after " + i + " messages");
                IntPtr pos = new IntPtr((int)((pt >> 16 & 0xffff0000L) | (pt & 0xffff)));
                sent[i] = Stopwatch.GetTimestamp();
                if (!PostMessageW(hwnd, 0x20a, new IntPtr(-120 << 16), pos)) throw Failure("PostMessageW", i);
                returned[i] = Stopwatch.GetTimestamp();
            }
        }
    }
}
'@
}
$segments=[Collections.Generic.List[object]]::new()
if ($Control) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;
public static class ControlProbe {
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern SafeWaitHandle CreateWaitableTimerExW(IntPtr attr, IntPtr name, uint flags, uint access);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool SetWaitableTimer(SafeWaitHandle timer, ref long due, int period, IntPtr callback, IntPtr arg, bool resume);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern uint WaitForSingleObject(SafeWaitHandle timer, uint timeout);
    static int loops;
    static double sink;
    static long Compute(int count) {
        long start = Stopwatch.GetTimestamp();
        double x = 1;
        for (int i = 0; i < count; i++) x = x * 1.0000001 + 1e-9;
        long ticks = Stopwatch.GetTimestamp() - start;
        sink = x;
        return ticks;
    }
    // Sporadic work runs slower than a tight loop, so calibrate at the pace of the measurement.
    public static void Calibrate() {
        loops = 100000;
        for (int i = 0; i < 3; i++) loops = (int)(loops * 2e6 / Run(2).OrderBy(t => t).ElementAt(120));
    }
    // Two threads, like the UI and text threads, wake 60 times a second. Returns nanoseconds.
    public static long[] Run(int seconds) {
        long hz = Stopwatch.Frequency;
        var threads = Enumerable.Range(0, 2).Select(id => Task.Factory.StartNew(() => {
            var ns = new long[seconds * 60];
            using (var timer = CreateWaitableTimerExW(IntPtr.Zero, IntPtr.Zero, 2, 0x100002)) {
                if (timer.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error(), "Control timer");
                long start = Stopwatch.GetTimestamp();
                for (int i = 0; i < ns.Length; i++) {
                    long remaining;
                    while ((remaining = start + (i + 1) * hz / 60 - Stopwatch.GetTimestamp()) > 0) {
                        long due = -Math.Max(1L, remaining * 10000000L / hz);
                        if (!SetWaitableTimer(timer, ref due, 0, IntPtr.Zero, IntPtr.Zero, false) ||
                            WaitForSingleObject(timer, 1000) != 0)
                            throw new Win32Exception(Marshal.GetLastWin32Error(), "Control wait");
                    }
                    ns[i] = (long)(Compute(loops) * 1e9 / hz);
                }
            }
            return ns;
        }, TaskCreationOptions.LongRunning)).ToArray();
        // GetResult reports the timer error itself instead of an aggregate.
        return threads.SelectMany(t => t.GetAwaiter().GetResult()).ToArray();
    }
}
'@
    [ControlProbe]::Calibrate()
}
Write-Host "Results: $directory"
$reports = foreach ($round in 1..$Rounds) {
    if ($Control) { $segments.Add([ControlProbe]::Run(10)) }
    if ($Cold) {
        # An unbuffered open makes NTFS drop the cached pages of an idle file.
        foreach ($path in $exePath,$file.FullName) {
            [IO.FileStream]::new($path,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::ReadWrite,4096,[Enum]::ToObject([IO.FileOptions],0x20000000)).Dispose()
        }
    }
    $log=Join-Path $directory "$round.log"
    $options=@{FilePath=$exePath; RedirectStandardError=$log; PassThru=$true}
    if ($Mode -ne 'Blank') {
        $options.ArgumentList = $(if ($Mode -eq 'Bench') { '--bench ' } else { '' }) + '"' + $file.FullName + '"'
    }
    $p=Start-Process @options
    $cost=$null
    $code=$null
    $gesture=$null
    $sent=$null
    $failed=$false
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
                $sent=[long[]]::new(120)
                $returned=[long[]]::new(120)
                $hz=[Diagnostics.Stopwatch]::Frequency
                [WheelProbe]::Run($p.MainWindowHandle,$sent,$returned)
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
        if ($null -ne $sent) { $result.Wheel=Get-WheelTiming $sent $returned $hz }
        $result
    } catch {
        $failed=$true
        if ($p.HasExited) { $code=$p.ExitCode }
        $failure=[ordered]@{Mode=$Mode; Round=$round; ExitCode=$code; Log=$log; Reason=$_.Exception.Message}
        try { $failure | ConvertTo-Json | Set-Content -LiteralPath "$directory\failure.json" -Encoding UTF8 }
        catch { Write-Warning "Cannot save failure.json: $($_.Exception.Message)" -WarningAction Continue }
        throw ($failure | ConvertTo-Json -Compress)
    } finally {
        try {
            try {
                if (!$p.HasExited) {
                    $null=$p.CloseMainWindow()
                    if (!$p.WaitForExit(5000)) { $p.Kill() }
                }
            } finally { $p.Dispose() }
        } catch {
            if (!$failed) {
                $failed=$true
                throw
            }
            Write-Warning "Viewer cleanup failed: $($_.Exception.Message)" -WarningAction Continue
        } finally {
            if ($null -ne $sent) {
                try {
                    @{Frequency=$hz; SendTicks=$sent; ReturnTicks=$returned} | ConvertTo-Json |
                        Set-Content -Encoding UTF8 -LiteralPath "$directory\$round.wheel.json"
                } catch {
                    if (!$failed) { throw }
                    Write-Warning "Cannot save wheel timing: $($_.Exception.Message)" -WarningAction Continue
                }
            }
        }
    }
}
$reports=@($reports)
$summary=[ordered]@{Schema=2; Mode=$Mode; ExeSHA256=$hash; FixtureSHA256=$inputHash; Bytes=$file.Length
    Hardware=$hardware; Runs=$reports; FullAcceptance='Not assessed'}
if ($Control) {
    $segments.Add([ControlProbe]::Run(10))
    ConvertTo-Json $segments -Compress | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'control.json')
}
$summary | ConvertTo-Json -Depth 8 | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'report.json')
if ($Control) {
    # Keep the rounds above even when the control itself is rejected.
    $summary.Control=Get-ControlVerdict $reports $segments
    $summary | ConvertTo-Json -Depth 8 | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'report.json')
}
if ($Baseline) { try {
    $old=Get-Content -LiteralPath $Baseline -Raw | ConvertFrom-Json
    if ($old.Schema -ne $summary.Schema -or $old.Mode -ne $Mode -or $old.FixtureSHA256 -ne $inputHash -or
        $old.Runs.Count -ne $Rounds -or ($old.Hardware|ConvertTo-Json -Depth 6) -ne ($hardware|ConvertTo-Json -Depth 6)) {
        throw 'Incompatible baseline'
    }
    $summary.BaselineSHA256=$old.ExeSHA256
    for ($i=0;$i -lt $Rounds;$i++) {
        $r=$reports[$i]; $b=$old.Runs[$i]
        if ($Mode -eq 'Wheel' -and (!$b.PSObject.Properties['Wheel'] -or
            $b.Wheel.Schedule -ne $r.Wheel.Schedule)) { throw 'Incompatible wheel schedule' }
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
