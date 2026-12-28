# Run separately in an elevated Windows VM console, never elevate the viewer.
[CmdletBinding()]
param([ValidateRange(2,180)][int]$Seconds=30,[string]$OutputRoot='target\perf')
$ErrorActionPreference='Stop'
$logman=Join-Path $env:SystemRoot 'System32\logman.exe'
$id=[guid]::NewGuid().ToString('N')
$dir=(New-Item -ItemType Directory -Path (Join-Path $OutputRoot $id)).FullName
$kernel='NT Kernel Logger'
$display="Stratapad-$id"
$sessions=& $logman query -ets
if ($LASTEXITCODE -or ($sessions -match 'NT Kernel Logger')) { throw 'Cannot reserve kernel logger' }
$started=$false
try {
    & $logman create trace $kernel -p 'Windows Kernel Trace' 0x810 -ct perf -bs 128 -nb 32 192 -f bincirc -max 96 -o "$dir\threads.etl" -ets
    if ($LASTEXITCODE) { throw 'Kernel trace failed to start' }
    $started=$true
    'Microsoft-Windows-Dwm-Core 0x8F','Microsoft-Windows-DxgKrnl 0x08808001','Microsoft-Windows-DXGI' |
        Set-Content -Encoding Ascii -LiteralPath "$dir\providers.txt"
    & $logman create trace $display -pf "$dir\providers.txt" -ct perf -bs 128 -nb 32 192 -f bincirc -max 128 -o "$dir\graphics.etl" -ets
    if ($LASTEXITCODE) { throw 'Display trace failed to start' }
    try {
        Write-Host "Trace active for $Seconds seconds. Start one diagnostic run now."
        Start-Sleep -Seconds $Seconds
    } finally {
        & $logman stop $display -ets
        if ($LASTEXITCODE) { throw "Check session $display" }
    }
} finally {
    if ($started) {
        & $logman stop $kernel -ets
        if ($LASTEXITCODE) { throw "Check session $kernel" }
    }
}
Get-ChildItem -LiteralPath $dir | Select-Object Name,Length
Write-Output $dir
