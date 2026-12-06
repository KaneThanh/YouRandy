param(
    [int]$RootProcessId,
    [ValidateSet('Steady','Transition')][string]$Mode = 'Steady',
    [string]$OutputCsv,
    [int]$Seconds = 0,
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
function Get-MachineCpuPercent([long]$Ticks, [double]$ElapsedMs, [int]$Processors) {
    100 * $Ticks / (10000 * $ElapsedMs * $Processors)
}
if (-not ('TreeSample' -as [type])) { Add-Type -Path (Join-Path $PSScriptRoot 'TreeSample.cs') }
if ($SelfTest) {
    $tree = [TreeSample]::new(1,10,4)
    $a = [ProcessReading]::new(1,0,10,100,50)
    $b = [ProcessReading]::new(2,1,20,200,20)
    $observer = [ProcessReading]::new(4,1,21,1000,500)
    $s = $tree.Sum(@($a,$b,$observer))
    if ($s[0] -ne 300 -or $s[2] -ne 2) { throw 'Tree aggregation failed' }
    $a.CpuTicks += 10
    $b.CpuTicks += 15
    $s = $tree.Sum(@($a,$b))
    if ($s[1] -ne 25) { throw 'CPU delta failed' }
    if ((Get-MachineCpuPercent 10000000 1000 4) -ne 25) { throw 'CPU normalization failed' }
    $s = $tree.Sum(@([ProcessReading]::new(1,0,25,900,100),$b))
    if ($s[0] -ne 200 -or $s[2] -ne 1) { throw 'PID reuse failed' }
    if (-not ([TreeSample]::Snapshot() | Where-Object Pid -eq $PID)) { throw 'Kernel snapshot failed' }
    'Process-tree sampler self-test passed'
    return
}
if (!$RootProcessId -or !$OutputCsv) { throw 'Supply -RootProcessId and -OutputCsv' }
$root = [TreeSample]::Snapshot() | Where-Object Pid -eq $RootProcessId
if (!$root) { throw 'Root process has exited' }
$tree = [TreeSample]::new($root.Pid,$root.Born,$PID)
$interval = if ($Mode -eq 'Steady') { 1000 } else { 50 }
if ($Seconds -le 0) { $Seconds = if ($Mode -eq 'Steady') { 600 } else { 30 } }
$clock = [Diagnostics.Stopwatch]::StartNew()
$memory = [Collections.Generic.List[long]]::new()
$previous = 0.0
$totalTicks = 0L
$writer = [IO.StreamWriter]::new($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputCsv))
try {
    $writer.WriteLine('utc,elapsed_ms,processes,private_bytes,cpu_ticks_delta')
    do {
        $s = $tree.Capture()
        $elapsed = $clock.Elapsed.TotalMilliseconds
        if ($s[2] -eq 0) { break }
        if ($memory.Count -eq 0) { $first = $elapsed }
        $previous = $elapsed
        $memory.Add($s[0])
        $totalTicks += $s[1]
        $writer.WriteLine(('{0:o},{1},{2},{3},{4}' -f [DateTime]::UtcNow,[long]$elapsed,$s[2],$s[0],$s[1]))
        if ($elapsed -ge $Seconds * 1000) { break }
        Start-Sleep -Milliseconds ([Math]::Max(1,$interval-[int]($clock.Elapsed.TotalMilliseconds-$elapsed)))
    } while ($true)
} finally { $writer.Dispose() }
if ($memory.Count -gt 1) {
    $memory.Sort()
    [pscustomobject]@{Samples=$memory.Count; P95MiB=$memory[[int][Math]::Ceiling(.95*$memory.Count)-1]/1MB;
        PeakMiB=$memory[$memory.Count-1]/1MB; MeanMachineCpuPercent=Get-MachineCpuPercent $totalTicks ($previous-$first) ([Environment]::ProcessorCount)}
}
