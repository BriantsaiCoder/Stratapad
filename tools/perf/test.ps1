$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
. "$PSScriptRoot\report.ps1"
function Assert-Rejected([string[]]$Bad) {
    try { $null=Read-FrameTrace $Bad Bench 0 } catch { return }
    throw 'Invalid input accepted'
}
$fixture = @('trace2 1 2048 1316 60000 2 0 0')
$fixture += foreach ($i in 0..300) {
    $t=$i*16666667L
    'frame '+(1+3*$i)+' '+(@($t,$t,$t,$t,$t,$t,$t,($t+1000000)) -join ' ')
}
$fixture += 'trace_end','frames=300 first_row=901 ge16ms=300 work_ge16ms=0','long_intervals=0 estimated_missed_cycles=0'
$r=Read-FrameTrace $fixture Bench 0
$legacy = @('trace1 1 2048 1316 60000 2 0')+$fixture[1..($fixture.Count-1)]
Assert-Rejected $legacy
if (!(Read-FrameTrace $legacy Bench 0 -LegacyNoPrefetch).LegacyNoPrefetch) { throw 'Missing legacy marker' }
if (!$r.CallbackBudgetMet -or $r.Frames -ne 300 -or $r.Draw.P99 -ne 1 -or $r.Work.Max -ne 1) { throw 'Good baseline rejected' }
Assert-Rejected $fixture[0..302]
Assert-Rejected ($fixture -replace 'frame 4 ', 'frame 5 ')
Assert-Rejected ($fixture -replace '60000 2 0','60000 2 1')
Assert-Rejected ($fixture -replace '^frames=300','frames=299')
Assert-Rejected ($fixture -replace ' ge16ms=300',' ge16ms=0')
try { $null=Read-FrameTrace @() Bench 124; throw 'Accepted deadline' }
catch { if ($_.Exception.Message -ne 'Viewer deadline exceeded') { throw } }
Assert-Rejected ($fixture -replace '^frame 901 .*','frame 901 2 1 0 0 0 0 0 0')
$edge = @('trace2 1 2048 1316 60000 2 0 0','frame 1 0 0 0 0 0 0 0 1',
    'frame 4 1 8000001 8000001 14000001 14000001 14000001 14000001 16000001','trace_end')
$r=Read-FrameTrace $edge Drag 0
if ($r.CallbackBudgetMet -or $r.SlowRows.Count -ne 1 -or $r.OverBudget.Count -ne 1 -or $r.Draw.P99 -ne 2 -or $r.OverPages[0] -ne 4) { throw 'Boundary error' }
if ($r.Intervals -or $r.OpenToMovementMs -ne 16 -or $r.Gesture -ne 'Unverified' -or $r.FirstMovementRow -ne 4) { throw 'Warm-up or gesture error' }
$wheel = @($edge[0..2]) + @('frame 361 20000001 20000001 20000001 20000001 20000001 20000001 20000001 41000001','trace_end')
$r=Read-FrameTrace $wheel Wheel 0
if ($r.Intervals -ne 1 -or $r.LongIntervals -ne 1 -or $r.Gap.Max -ne 25 -or $r.InputsWithoutSeparateDraw -ne 118) { throw 'Wheel intervals' }
$warm = @($wheel[0..1]) + 'frame 1 1 1 1 1 1 1 1 2' + $wheel[2..4]
$r=Read-FrameTrace $warm Wheel 0
if ($r.OpeningRedraws -ne 1 -or $r.Frames -ne 2 -or $r.FirstContentMs -ne 0.000001 -or $r.OpenToMovementMs -ne 16) { throw 'Opening redraw' }
$new=@('trace2 1 2048 1316 60000 2 0 1')+$fixture[1..($fixture.Count-1)]
Assert-Rejected $new
$r=Read-FrameTrace (@('prefetch 10 16000000 cancelled')+$new) Bench 0
if ($null -ne $r.CallbackBudgetMet -or $r.CancelledPrefetch -ne 1 -or $r.UnpairedPrefetch -ne 1 -or $r.PrefetchTotalMs -ne 16) { throw 'Unpaired cost' }
$r=Read-FrameTrace (@('prefetch 16666667 15000000 ready')+$new) Bench 0
if ($r.CallbackBudgetMet -or $r.WithPrefetch.Max -ne 16 -or $r.SlowWithPrefetch[0] -ne 4 -or
    $r.PrefetchTotalMs -ne 15 -or $r.UnpairedPrefetch -ne 0) { throw 'Prefetch pairing' }
# Text painted in the background counts toward the page that requested it.
$paint=foreach ($i in 0..300) { $t=$i*16666667L; "paint $t $t $t $($t+3000000) 3 $($i+1)" }
$layer=$paint+'redraw 5000001 14000001'+'trace3 1 2048 1316 60000 2 0 0 301 1 0 0'+$fixture[1..($fixture.Count-1)]+'paint p50/p95/p99/max_ms=3/3/3/3'
$r=Read-FrameTrace (@('ERROR stage="error" text surface lost, rebuilding: removed')+$layer) Bench 0
if ($r.TextRebuilds -ne 1) { throw 'Unreported rebuild' }
$r=Read-FrameTrace $layer Bench 0
if ($r.TextSurface -ne 'WARP' -or $r.Work.Max -ne 4 -or $r.Text.P99 -ne 3 -or $r.FirstContentMs -ne 3 -or
    $r.RequestToDraw.Max -ne 3 -or $r.CallbackBudgetMet -or $r.SlowUi.Count -ne 1) { throw 'Background text' }
Assert-Rejected $layer[1..($layer.Count-1)]
Assert-Rejected ($layer -replace '^paint 0 .*','paint 0 5 4 3 1 1')
# Refresh numbers decide display gaps. A page without one stays unobserved.
$seen=foreach ($i in 0..300) { if ($i -ne 5) { "displayed $($i+1) $(100+$i+[int]($i -gt 9)) $($i*16666667L+9000000+16666667L*[int]($i -eq 300)) $([int]($i -eq 300))" } }
$glass=@($seen)+($layer -replace ' 301 1 0 0$',' 301 1 0 300')
$r=Read-FrameTrace $glass Bench 0
if ($r.DisplayedPages -ne 299 -or $r.UnobservedDisplayRows[0] -ne 16 -or $r.DisplayIntervals -ne 299 -or
    $r.DisplayLongIntervals -ne 2 -or $r.DisplayMaxCycles -ne 2 -or $r.DisplayMissedCycles -ne 2 -or [math]::Abs($r.DoneToDisplay.Max-6) -gt .001) { throw 'Display intervals' }
# Bench scrolls right after opening, so the first movement counts from the opening page.
$r=Read-FrameTrace ($glass -replace '^displayed 1 .*','displayed 1 100 9000000 3') Bench 0
if ($r.DisplayStalls.Count -ne 1 -or $r.DisplayStalls[0].Row -ne 4 -or $r.DisplayLongIntervals -ne 3 -or $r.DisplayedPages -ne 299) { throw 'Lost opening stall' }
$r=Read-FrameTrace (($glass -replace '^displayed 1 .*') -ne '' -replace ' 301 1 0 300$',' 301 1 0 299') Bench 0
if ($r.OpeningDisplayed -or $r.DisplayIntervals -ne 298 -or [math]::Abs($r.FirstRequestToDisplayMs-9) -gt .001) { throw 'Unseen opening page' }
# A paused VM also pauses refresh numbers, so the clock can show a stall that they hide.
$stall=$glass -replace '^displayed 21 .*','displayed 21 121 392333340 0'
$r=Read-FrameTrace $stall Bench 0
if ($r.DisplayLongIntervals -ne 3 -or $r.DisplayMaxCycles -ne 4 -or $r.DisplayMissedCycles -ne 5 -or
    $r.OverPages.Count -or $r.DisplayStalls.Count -ne 1 -or $r.DisplayStalls[0].Row -ne 61 -or
    [math]::Abs($r.DisplayStalls[0].Ms-66.667) -gt .001) { throw 'Lost display stall' }
Assert-Rejected $glass[1..($glass.Count-1)]
Assert-Rejected ($glass -replace '^displayed 9 ','displayed 8 ')
$slow=$layer -replace '^paint 16666667 .*','paint 16666667 16666667 16666667 31666667 3 2'
Assert-Rejected $slow
$late=@('paint 0 0 0 9 23 1','paint 20000001 20000001 20000001 41000009 3 2','trace3 1 2048 1316 60000 2 0 0 2 0 0 0')+$wheel[1..4]
$r=Read-FrameTrace $late Wheel 0
if ($r.UnshownRows[0] -ne 4 -or $r.Intervals -or $r.InputsWithoutSeparateDraw -ne 119) { throw 'Replaced page' }
# People pause before scrolling, so the wait after opening is not a stall.
$wait=@('displayed 1 100 9000000 0','displayed 2 130 509000000 0')+$late
$wait[4]=$wait[4] -replace ' 0$',' 2'
$r=Read-FrameTrace $wait Wheel 0
if ($r.DisplayedPages -ne 1 -or $r.DisplayIntervals -or $r.DisplayStalls.Count) { throw 'Counted the wait before scrolling' }
# The opening page counts from the first request whose text was drawn.
$first=@('paint 2 2 2 9 23 1','paint 20000001 20000001 20000001 21000009 3 2','trace3 1 2048 1316 60000 2 0 0 2 0 0 0','frame 1 0 0 0 0 0 0 0 1')
$r=Read-FrameTrace ($first+'frame 1 1 2 2 2 2 2 2 3'+$wheel[2..4]) Wheel 0
if ($r.OpeningRedraws -ne 1 -or $r.FirstContentMs -ne 0.000009 -or $r.Frames -ne 2) { throw 'Replaced opening page' }
$r=Read-FrameTrace (@('trace3 1 2048 1316 60000 2 0 0 0 0 1 0')+$fixture[1..($fixture.Count-1)]) Bench 0
if ($r.TextSurface -ne 'SlintFallback' -or !$r.CallbackBudgetMet) { throw 'Text fallback' }
# UI work on the opening page has the same limits, also when nothing scrolls afterwards.
$heavy=@('trace2 1 2048 1316 60000 2 0 0','frame 1 0 0 0 0 0 9000000 9000000 12000000')
$r=Read-FrameTrace ($heavy+'trace_end') Idle 0
if ($r.OverBudget.Count -ne 2 -or $r.SlowUi.Count -ne 1 -or $r.SlowUi[0].Stage -ne 'OpeningApply') { throw 'Opening work in an idle run' }
$r=Read-FrameTrace ($heavy+'frame 361 20000001 20000001 20000001 20000001 20000001 20000001 20000001 20000002'+
    'frame 364 30000001 30000001 30000001 30000001 30000001 30000001 30000001 30000002'+'trace_end') Drag 0
if ($r.CallbackBudgetMet -or $r.OverBudget.Count -ne 2) { throw 'Opening work before a movement' }
# Pages over the limit fail when they are clearly more frequent than in a computation without the viewer.
foreach ($case in @(1,2400,7,25200,.51706),@(1,6000,4,25200,.65629),@(2,2400,7,25200,.18101),@(3,2400,7,25200,.04952),@(0,6000,4,25200,1),@(3,3,0,3,.05),@(3,3,3,3,1)) {
    $p=Get-FisherP $case[0] $case[1] $case[2] $case[3]
    if ([math]::Abs($p-$case[4]) -gt .00005) { throw "Fisher $case gives $p" }
}
$page=@{DrawNs=@(1000000,3000000); DisplayIntervals=200; DisplayLongIntervals=1; Frames=300; OverPages=@(4); SlowUi=@(); DisplayStalls=@(@{Row=4}); UnpairedPrefetch=0}
$calm=[long[]](@(2000000)*300)
$busy=[long[]]($calm[0..298]+16000000L)
$r=Get-ControlVerdict @($page) @($calm,$calm)
if (!$r.PageLimitMet -or [math]::Abs($r.PageLimitP-1/3) -gt .00005) { throw 'One page over the limit' }
$page.OverPages=@(4,7,10,13)
if ((Get-ControlVerdict @($page) @($calm,$calm)).PageLimitMet -or !(Get-ControlVerdict @($page) @($busy,$busy)).PageLimitMet) { throw 'Control comparison' }
$page.OverPages=@()
$r=Get-ControlVerdict @($page) @($calm,$calm)
if (!$r.PageLimitMet -or $r.DisplayLongPercent -ne .5 -or $r.UiDraw.P99 -ne 3 -or $r.Samples -ne 600 -or $r.SegmentOver.Count -ne 2 -or $r.DisplayStalls -ne 1) { throw 'Control totals' }
$page.SlowUi=@(@{Ms=9})*4
if ((Get-ControlVerdict @($page) @($calm,$calm)).PageLimitMet) { throw 'Lost slow UI work' }
$page.UnpairedPrefetch=1
$r=Get-ControlVerdict @($page) @($busy,$busy)
if ($null -ne $r.PageLimitMet -or $null -ne $r.PageLimitP) { throw 'Unknown page totals' }
$heavy=[long[]](@(4000000)*300)
foreach ($bad in @(,$calm),@($heavy,$heavy)) {
    $rejected=$false
    try { $null=Get-ControlVerdict @($page) $bad } catch { $rejected=$true }
    if (!$rejected) { throw 'Accepted invalid control' }
}
$sent=0..119 | ForEach-Object { 1000000L + 400000L * $_ }
$timing=Get-WheelTiming $sent $sent 24000000
if ($timing.LongIntervals -or $timing.Under5Ms -or $timing.SendTicks.Count -ne 120 -or
    [math]::Abs($timing.Gap.P99-1000/60) -gt 0.00001) { throw 'Wheel tick conversion' }
$sent[1]=1600000
$sent[2]=1700000
$timing=Get-WheelTiming $sent $sent 24000000
if ($timing.LongIntervals -ne 1 -or $timing.Under5Ms -ne 1 -or $timing.Gap.Max -ne 25) {
    throw 'Lost late or catch-up sample'
}
try { $null=Get-WheelTiming $sent[0..118] $sent 24000000; throw 'Accepted incomplete input' }
catch { if ($_.Exception.Message -ne 'Invalid wheel timing') { throw } }
$returned=$sent.Clone()
$returned[119]+=1200000
if ((Get-WheelTiming $sent $returned 24000000).PostMessage.Max -ne 50) { throw 'Lost final post delay' }
$returned[119]=0
try { $null=Get-WheelTiming $sent $returned 24000000; throw 'Accepted failed post' }
catch { if ($_.Exception.Message -ne 'Invalid wheel call') { throw } }
$sent[1]=$sent[0]
try { $null=Get-WheelTiming $sent $sent 24000000; throw 'Accepted duplicate tick' }
catch { if ($_.Exception.Message -ne 'Non-monotonic wheel timing') { throw } }
'Frame trace checks passed'
