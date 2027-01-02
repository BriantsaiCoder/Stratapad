# All comparisons use nanoseconds. Convert only when presenting results.
function Get-Distribution([long[]]$Values) {
    $v = @($Values | Sort-Object)
    if (!$v.Count) { throw 'No timing samples' }
    [ordered]@{
        P50 = $v[[math]::Ceiling(.50 * $v.Count) - 1] / 1e6
        P95 = $v[[math]::Ceiling(.95 * $v.Count) - 1] / 1e6
        P99 = $v[[math]::Ceiling(.99 * $v.Count) - 1] / 1e6
        Max = $v[-1] / 1e6
    }
}

function Get-WheelTiming([long[]]$Sent, [long[]]$Returned, [long]$Frequency) {
    if ($Sent.Count -ne 120 -or $Returned.Count -ne 120 -or $Frequency -le 0) { throw 'Invalid wheel timing' }
    $durations=for ($i=0; $i -lt $Sent.Count; $i++) {
        if ($Sent[$i] -le 0 -or $Returned[$i] -lt $Sent[$i] -or
            ($i -gt 0 -and $Sent[$i] -lt $Returned[$i-1])) { throw 'Invalid wheel call' }
        ($Returned[$i]-$Sent[$i]) * 1e9 / $Frequency
    }
    $gaps=for ($i=1; $i -lt $Sent.Count; $i++) {
        $ticks=$Sent[$i]-$Sent[$i-1]
        if ($ticks -le 0) { throw 'Non-monotonic wheel timing' }
        $ticks * 1e9 / $Frequency
    }
    [ordered]@{
        Schedule='waitable-60Hz-v1'; Frequency=$Frequency; SendTicks=$Sent; ReturnTicks=$Returned
        PostMessage=Get-Distribution $durations
        Gap=Get-Distribution $gaps
        LongIntervals=@($gaps | Where-Object { $_ -ge 25000000 }).Count
        Under5Ms=@($gaps | Where-Object { $_ -lt 5000000 }).Count
    }
}

# UI work that belongs to no scroll frame: the opening page and draws without a new page.
function Add-UiBudget($Report) {
    $Report.OverBudget = @(
        foreach ($work in $Report.OpeningWork) {
            foreach ($key in 'Prepare','Apply','Draw') {
                if ($work.$key -gt 2) { @{Stage="Opening$key"; Row=1; Ms=$work.$key} }
            }
        }
        foreach ($draw in $Report.OtherRedraws) {
            if ($draw.Ms -gt 2) { @{Stage='OtherRedraw'; AtMs=$draw.AtMs; Ms=$draw.Ms} }
        }
    )
    $Report.SlowUi = @($Report.OverBudget | Where-Object { $_.Ms -ge 8 })
}

# One-sided Fisher exact test: how likely the viewer has at least this many over
# the limit when it is no worse than the control.
function Get-FisherP([int]$Over, [int]$Count, [int]$ControlOver, [int]$ControlCount) {
    $total = $Count + $ControlCount
    $all = $Over + $ControlOver
    # Logarithms of the factorials, which are far too large themselves.
    $log = New-Object double[] ($total + 1)
    for ($i = 1; $i -le $total; $i++) { $log[$i] = $log[$i-1] + [math]::Log($i) }
    $fixed = $log[$all] + $log[$total-$all] + $log[$Count] + $log[$ControlCount] - $log[$total]
    $p = 0.0
    for ($k = $Over; $k -le [math]::Min($all, $Count); $k++) {
        $p += [math]::Exp($fixed - $log[$k] - $log[$all-$k] - $log[$Count-$k] - $log[$ControlCount-$all+$k])
    }
    [math]::Min(1.0, $p)
}

# Pages over a limit against a fixed 2 ms computation that ran around every round.
function Get-ControlVerdict([object[]]$Runs, [object[]]$Segments) {
    if ($Segments.Count -ne $Runs.Count + 1) { throw 'Incomplete control' }
    $samples = @($Segments | ForEach-Object { $_ })
    $spread = Get-Distribution $samples
    # A heavier computation would excuse more pages.
    if ($spread.P50 -gt 3) { throw "Control computation is not 2 ms: median $($spread.P50) ms" }
    $over = @($samples | Where-Object { $_ -ge 16000000 }).Count
    $pages = ($Runs | ForEach-Object { $_.Frames } | Measure-Object -Sum).Sum
    $pagesOver = ($Runs | ForEach-Object { $_.OverPages.Count + $_.SlowUi.Count } | Measure-Object -Sum).Sum
    # Unpaired read-ahead leaves the page totals unknown. Work besides the pages
    # can make more over the limit than there are pages.
    $p = $null
    if (!@($Runs | Where-Object { $_.UnpairedPrefetch }).Count) {
        $p = Get-FisherP ([math]::Min($pagesOver, $pages)) $pages $over $samples.Count
    }
    $intervals = ($Runs | ForEach-Object { [int]$_['DisplayIntervals'] } | Measure-Object -Sum).Sum
    $long = ($Runs | ForEach-Object { [int]$_['DisplayLongIntervals'] } | Measure-Object -Sum).Sum
    [ordered]@{
        Computation=$spread; Samples=$samples.Count; Over=$over; OverPercent=100*$over/$samples.Count
        SegmentOver=@($Segments | ForEach-Object { @($_ | Where-Object { $_ -ge 16000000 }).Count })
        Pages=$pages; PagesOver=$pagesOver; PagesOverPercent=100*$pagesOver/$pages
        UiDraw=Get-Distribution @($Runs | ForEach-Object { $_.DrawNs })
        DisplayIntervals=$intervals; DisplayLongIntervals=$long
        DisplayLongPercent=$(if ($intervals) { 100*$long/$intervals })
        # The control never excuses a stall. Each one needs its own cause.
        DisplayStalls=$(if ($intervals) { ($Runs | ForEach-Object { @($_['DisplayStalls'] | Where-Object { $_ }).Count } | Measure-Object -Sum).Sum })
        PageLimitP=$p; PageLimitMet=$(if ($null -ne $p) { $p -ge .05 })
    }
}

function Read-FrameTrace([string[]]$Lines, [string]$Mode, [int]$ExitCode, [switch]$LegacyNoPrefetch) {
    if ($ExitCode -eq 124) { throw 'Viewer deadline exceeded' }
    if ($ExitCode -and ($ExitCode -ne 1 -or $Mode -ne 'Bench')) { throw "Abnormal exit $ExitCode" }
    $header = @($Lines -cmatch '^trace\d+ ')
    if ($header.Count -ne 1 -or $header[0] -cnotmatch '^trace(?:1|(?=2 (?:\S+ ){6}\d+$)2|(?=3 (?:\S+ ){10}\d+$)3) ([1-9]\d*) (\d+) (\d+) (\d+) (\d+(?:\.\d+)?) 0(?: (\d+))?(?: (\d+) (\d+) ([01]) (\d+))?$' -or
        @($Lines -ceq 'trace_end').Count -ne 1) { throw 'Missing, truncated, overflowed or unstable trace' }
    $report = [ordered]@{
        Mode = $Mode; FirstDrawMs = [long]$Matches[1] / 1e6
        Width = [int]$Matches[2]; Height = [int]$Matches[3]
        MilliHz = [int]$Matches[4]; Scale = [double]$Matches[5]
        Presentation = 'Unverified'; ExitCode = $ExitCode; OpeningWork = @()
    }
    $begin = [array]::IndexOf($Lines,$header[0])
    $report.LegacyNoPrefetch = $header[0].StartsWith('trace1 ')
    if ($report.LegacyNoPrefetch -ne $LegacyNoPrefetch.IsPresent) { throw 'Unexpected trace version' }
    $layered = $header[0].StartsWith('trace3 ')
    $painted = $layered -and $Matches[9] -eq '0'
    # A lost device is rebuilt once per page and must not pass unnoticed.
    $report.TextRebuilds = @($Lines -cmatch 'text surface lost').Count
    $report.TextSurface = $(if ($painted) { 'WARP' } elseif ($layered) { 'SlintFallback' } else { 'Slint' })
    $paints = @($Lines -cmatch '^paint \d')
    $redraws = @($Lines -cmatch '^redraw ')
    if ($layered -and ([int]$Matches[7] -ne $paints.Count -or [int]$Matches[8] -ne $redraws.Count)) { throw 'Incomplete paint trace' }
    # Pages that DXGI frame statistics placed on a display refresh.
    $displays = @($Lines -cmatch '^displayed ')
    if ($layered -and [int]$Matches[10] -ne $displays.Count) { throw 'Incomplete display trace' }
    $costs = @($Lines -cmatch '^prefetch ')
    if ($report.LegacyNoPrefetch -eq $Matches.ContainsKey(6) -or [int]$Matches[6] -ne $costs.Count) {
        throw 'Incomplete prefetch trace'
    }
    $report.CancelledPrefetch=0
    $prefetch = @{}
    foreach ($item in $costs) {
        if ($item -cnotmatch '^prefetch (\d+) (\d+) (ready|cancelled)$') { throw 'Malformed prefetch cost' }
        $prefetch.Add([long]$Matches[1],[long]$Matches[2])
        if ($Matches[3] -eq 'cancelled') { $report.CancelledPrefetch++ }
    }
    # Background text: request, queued, begin and end times, new rows and present count.
    $paint = @{}
    foreach ($item in $paints) {
        if ($item -cnotmatch '^paint \d+( \d+){5}$') { throw 'Malformed paint' }
        [long[]]$v = $item.Split(' ')[1..6]
        if ($v[1] -lt $v[0] -or $v[2] -lt $v[1] -or $v[3] -lt $v[2]) { throw 'Non-monotonic paint' }
        $paint.Add($v[0],$v)
    }
    $display = @{}
    $lastPresent = 0L
    foreach ($item in $displays) {
        if ($item -cnotmatch '^displayed [1-9]\d*( \d+){3}$') { throw 'Malformed display' }
        [long[]]$v = $item.Split(' ')[1..4]
        # The clock belongs to a refresh that can be later than the page's own.
        $v[2] -= [long]($v[3] * 1e12 / $report.MilliHz)
        if ($v[0] -le $lastPresent) { throw 'Out-of-order display' }
        $lastPresent = $v[0]
        $display.Add($v[0],$v)
    }
    # Every UI draw without a new page, so no UI work above 2 ms goes unlisted.
    $report.OtherRedraws = @(foreach ($item in $redraws) {
        if ($item -cnotmatch '^redraw (\d+) (\d+)$' -or [long]$Matches[2] -lt [long]$Matches[1]) { throw 'Malformed redraw' }
        [ordered]@{AtMs=[long]$Matches[1]/1e6; Ms=([long]$Matches[2]-[long]$Matches[1])/1e6}
    })
    $end = [array]::IndexOf($Lines,'trace_end')
    $records = @($Lines -cmatch '^frame ')
    if ($end -ne $begin + 1 + $records.Count -or !$report.Width -or !$report.Height -or !$report.MilliHz -or !$report.Scale) {
        throw 'Invalid trace bounds or monitor information'
    }
    if ($Mode -eq 'Blank') {
        if ($records.Count -or $ExitCode -or $costs.Count -or $paints.Count) { throw 'Invalid blank run' }
        Add-UiBudget $report
        return $report
    }
    if (!$records.Count) { throw 'Missing frames' }
    $frames = [Collections.Generic.List[object]]::new()
    $report.PrefetchAttempts = $prefetch.Count
    if ($prefetch.Count) {
        $report.Prefetch = Get-Distribution @($prefetch.Values)
        $report.PrefetchTotalMs = ($prefetch.Values | Measure-Object -Sum).Sum / 1e6
    }
    $previous = 0L
    $shown = 0L
    $report.UnshownRows = @()
    $lastLine = 0L
    $missed = 0L
    $long = 0
    $report.OpeningRedraws = 0
    foreach ($record in $records) {
        if ($record -cne $Lines[++$begin]) { throw 'Frame outside trace' }
        if ($record -cnotmatch '^frame [1-9]\d*( \d+){8}$') { throw 'Malformed frame' }
        [long[]]$f = $record.Split(' ')[1..9]
        for ($i = 2; $i -le 8; $i++) {
            if ($f[$i] -lt $f[$i-1]) { throw 'Non-monotonic frame' }
        }
        if ($f[8] -le $previous) { throw 'Out-of-order draw' }
        # Pages before the first movement are not scroll frames, but their UI work counts.
        if (!$frames.Count -and $f[0] -eq 1) {
            $report.OpeningWork += [ordered]@{
                Prepare=($f[2]-$f[1])/1e6; Apply=($f[6]-$f[5])/1e6; Draw=($f[8]-$f[7])/1e6
            }
        }
        # A page is out after both its controls and its background text.
        $ink = $paint[$f[2]]
        $done = $f[8]
        if ($ink) { $done = [math]::Max($done,$ink[3]) }
        if ($previous -and $Mode -in 'Wheel','Drag','Idle' -and !$frames.Count -and $f[0] -eq 1) {
            $report.OpeningRedraws++
            $previous = $f[8]
            $shown = $done
            continue
        }
        if ($Mode -eq 'Bench' -and $previous -and $f[0] -ne 1 + 3 * ($frames.Count + 1)) { throw 'Unexpected row' }
        if ($Mode -eq 'Wheel' -and $previous -and ($f[0] -le $lastLine -or ($f[0]-1)%3)) { throw 'Invalid wheel movement' }
        if ($previous -eq 0) {
            if ($f[0] -ne 1) { throw 'Missing opening row' }
            if ($painted -and !$ink) {
                # A newer opening request took over before its text was ready.
                if ($Mode -notin 'Wheel','Drag','Idle') { throw 'Missing opening text' }
                $report.OpeningRedraws++
                continue
            }
            $opening = $done
            $openingDisplay = $(if ($ink) { $display[$ink[5]] })
            $report.FirstContentMs = $opening / 1e6
        } else {
            $gap = $done - $shown
            if ($painted -and !$ink) {
                # Replaced by a newer page before the text thread took it.
                $report.UnshownRows += $f[0]
                $gap = $null
            } elseif ($Mode -ne 'Bench' -and !@($frames | Where-Object Shown).Count) {
                $report.OpenToMovementMs = ($done - $opening) / 1e6
                $gap = $null
            } else {
                $cycles = [math]::Floor($gap * [double]$report.MilliHz / 1e12 + .5)
                if ($cycles -gt 1) { $missed += $cycles - 1; $long++ }
            }
            $cost=[long]$prefetch[$f[2]]
            $prefetch.Remove($f[2])
            $text=$(if ($ink) { $ink[3]-$ink[2] } else { 0L })
            $work=$f[2]-$f[1]+$f[4]-$f[3]+$f[6]-$f[5]+$f[8]-$f[7]+$text
            $frames.Add([pscustomobject]@{
                Row = $f[0]; Prepare = $f[2]-$f[1]; Wake = $f[3]-$f[2]
                Read = $f[4]-$f[3]; Delivery = $f[5]-$f[4]; Apply = $f[6]-$f[5]
                Wait = $f[7]-$f[6]; Draw = $f[8]-$f[7]; Gap = $gap
                Work = $work; WithPrefetch = $work+$cost
                RequestToDraw = $done-$f[1]
                Text = $text; TextQueue = $(if ($ink) { $ink[2]-$ink[1] } else { 0L })
                Shown = !$painted -or $null -ne $ink
                Request = $f[1]; Done = $done; Display = $(if ($ink) { $display[$ink[5]] }); DisplayGap = $null
            })
        }
        $previous = $f[8]
        if (!$painted -or $ink) { $shown = $done }
        $lastLine = $f[0]
    }
    $report.LastRow = $lastLine
    $report.UnpairedPrefetch = $prefetch.Count
    $report.Frames = $frames.Count
    if ($Mode -eq 'Idle') {
        if ($ExitCode -or $lastLine -ne 1 -or $frames.Count) { throw 'Unexpected idle activity' }
        Add-UiBudget $report
        return $report
    }
    if (!$frames.Count -or ($Mode -eq 'Bench' -and $frames.Count -ne 300) -or
        ($Mode -eq 'Wheel' -and ($lastLine -ne 361 -or $frames.Count -lt 2)) -or
        ($Mode -eq 'Drag' -and !@($frames | Where-Object Row -gt 1).Count)) { throw 'Incomplete movement' }
    $report.LongIntervals = $long
    $report.EstimatedMissedCycles = $missed
    $gaps = @($frames.Gap | Where-Object { $null -ne $_ })
    $report.Intervals = $gaps.Count
    if ($gaps.Count) {
        $report.CallbackLongPercent = 100 * $long / $gaps.Count
        $report.Gap = Get-Distribution $gaps
    }
    if ($display.Count) {
        $report.Presentation = 'DXGI frame statistics'
        $visible = @($frames | Where-Object { $null -ne $_.Display })
        $report.DisplayedPages = $visible.Count
        $report.UnobservedDisplayRows = @($frames | Where-Object { $_.Shown -and $null -eq $_.Display } | ForEach-Object Row)
        $report.OpeningDisplayed = $null -ne $openingDisplay
        if ($visible.Count) { $report.FirstRequestToDisplayMs = ($visible[0].Display[2]-$frames[0].Request)/1e6 }
        # Bench scrolls right after opening. Other modes wait for a person or the input sender.
        $last = $(if ($Mode -eq 'Bench') { $openingDisplay })
        # Refresh numbers also pause while the VM is paused. Take the clock when it shows more.
        $cycles = @(foreach ($page in $visible) {
            $from = $last
            $last = $page.Display
            if ($null -eq $from) { continue }
            $gap = $page.DisplayGap = $last[2]-$from[2]
            [math]::Max($last[1]-$from[1], [math]::Floor($gap * [double]$report.MilliHz / 1e12 + .5))
        })
        $report.DisplayStalls = @($visible | Where-Object DisplayGap -ge 50000000 | ForEach-Object { [ordered]@{Row=$_.Row; Ms=$_.DisplayGap/1e6} })
        $report.DisplayIntervals = $cycles.Count
        $report.DisplayLongIntervals = @($cycles | Where-Object { $_ -gt 1 }).Count
        if ($cycles.Count) {
            $report.DisplayLongPercent = 100 * $report.DisplayLongIntervals / $cycles.Count
            $report.DisplayMaxCycles = ($cycles | Measure-Object -Maximum).Maximum
            # Refreshes that passed without a new page, over the same intervals.
            $report.DisplayMissedCycles = ($cycles | ForEach-Object { [math]::Max(0,$_-1) } | Measure-Object -Sum).Sum
            $report.DisplayMissedPercent = 100 * $report.DisplayMissedCycles / $cycles.Count
        }
        if ($visible.Count) { $report.DoneToDisplay = Get-Distribution @($visible | ForEach-Object { $_.Display[2]-$_.Done }) }
    }
    if ($Mode -eq 'Wheel') { $report.InputsWithoutSeparateDraw = 120 - $frames.Count + $report.UnshownRows.Count }
    if ($Mode -in 'Wheel','Drag') {
        $report.FirstMovementRow = $frames[0].Row
        $report.FirstRequestToDrawMs = $frames[0].RequestToDraw / 1e6
    }
    if ($Mode -eq 'Drag') {
        # Row movement alone cannot identify the gesture or isolate its duration.
        $report.Gesture = 'Unverified'
        $report.Scope = 'Whole run movement only'
    }
    Add-UiBudget $report
    foreach ($key in 'Prepare','Wake','Read','Delivery','Apply','Wait','Draw','Work','WithPrefetch','RequestToDraw','Text','TextQueue') {
        $report[$key] = Get-Distribution $frames.$key
        if ($key -in 'Prepare','Apply','Draw') {
            foreach ($frame in $frames) {
                if ($frame.$key -gt 2000000) {
                    $report.OverBudget += @{Stage=$key; Row=$frame.Row; Ms=$frame.$key/1e6}
                }
            }
        }
    }
    $report.DrawNs = [long[]]$frames.Draw
    $report.SlowRows = @($frames | Where-Object Work -ge 16000000 | ForEach-Object Row)
    $report.StallCandidates = @($frames | Where-Object Gap -ge 50000000 | ForEach-Object Row)
    $report.SlowWithPrefetch = @($frames | Where-Object WithPrefetch -ge 16000000 | ForEach-Object Row)
    $report.OverPages = @($frames | Where-Object {
        $_.WithPrefetch -ge 16000000 -or $_.Prepare -ge 8000000 -or $_.Apply -ge 8000000 -or
        $_.Draw -ge 8000000
    } | ForEach-Object Row)
    $report.CallbackBudgetMet = !$report.SlowWithPrefetch.Count -and $report.Draw.P99 -lt 2 -and
        $report.Prepare.Max -lt 8 -and $report.Apply.Max -lt 8 -and $report.Draw.Max -lt 8 -and
        !$report.SlowUi.Count
    if ($report.UnpairedPrefetch) { $report.CallbackBudgetMet = $null }
    if ($Mode -eq 'Bench') {
        if ($report.SlowRows.Count -and $Lines -cnotcontains 'Stratapad: M0 frame processing >= 16 ms') {
            throw 'Missing benchmark failure reason'
        }
        $summary = @($Lines -cmatch '^frames=')
        $report.IntervalsGe16 = @($gaps | Where-Object { $_ -ge 16000000 }).Count
        if ($summary.Count -ne 1 -or $summary[0] -cnotmatch '^frames=300 first_row=901 ge16ms=(\d+) work_ge16ms=(\d+)$' -or
            [int]$Matches[1] -ne $report.IntervalsGe16 -or [int]$Matches[2] -ne $report.SlowRows.Count -or
            $Lines -cnotcontains "long_intervals=$long estimated_missed_cycles=$missed" -or
            $ExitCode -ne [int]($report.SlowRows.Count -gt 0)) { throw 'Benchmark cross-check failed' }
    }
    return $report
}
