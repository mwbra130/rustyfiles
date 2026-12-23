# Run from a clone of the validation-tools branch on Windows.
# Exact app commits are built in detached worktrees; nothing is installed.
[CmdletBinding()]
param(
    [ValidateRange(3,15)][int]$EngineRuns = 3,
    [ValidateRange(3,15)][int]$GuiRuns = 3,
    [switch]$Headless,
    [switch]$WorkspaceTests,
    [string]$ScratchParent = $env:TEMP
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$baseSha = '9f1bef4d87d2af02353a087c95ccd5eeb08dad9a'
$newSha = '9fb0387ae085a80274ee2bbd995381f2117cc40c'
$repo = (git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
if ($LASTEXITCODE -ne 0 -or !$repo) { throw 'Run from a git checkout of the validation-tools branch.' }
$root = Join-Path ([IO.Path]::GetFullPath($ScratchParent)) ("rf-perf-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $root | Out-Null
$results = Join-Path $root 'results'
New-Item -ItemType Directory -Path $results | Out-Null
Write-Host "Validation scratch and evidence: $root"
if ($env:GITHUB_ACTIONS -eq 'true') { "perf_root=$root" | Out-File -FilePath $env:GITHUB_OUTPUT -Append -Encoding utf8 }
$envNames = @('CARGO_TARGET_DIR','RUSTYFILES_CONFIG_DIR','RUSTYFILES_MULTI_INSTANCE','RUSTYFILES_MUTE','LOCALAPPDATA','RF_PERF_SCRATCH','RF_PERF_RESULT','RF_PERF_BASE_EXE','RF_PERF_NEW_EXE','RF_PERF_GUI_RUNS')
$saved = @{}
foreach ($name in $envNames) { $saved[$name] = [Environment]::GetEnvironmentVariable($name,'Process') }
function Check([string]$command, [string[]]$arguments) {
    & $command @arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "$command failed ($LASTEXITCODE): $($arguments -join ' ')" }
}
function Set-Isolation([string]$path) {
    $env:RUSTYFILES_CONFIG_DIR = Join-Path $path 'config'
    $env:RUSTYFILES_MULTI_INSTANCE = '1'
    $env:RUSTYFILES_MUTE = '1'
    $env:LOCALAPPDATA = Join-Path $path 'local'
    New-Item -ItemType Directory -Path $env:RUSTYFILES_CONFIG_DIR,$env:LOCALAPPDATA -Force | Out-Null
}
function Restore-LocalAppData {
    [Environment]::SetEnvironmentVariable('LOCALAPPDATA',$saved['LOCALAPPDATA'],'Process')
}
function Build-Variant([string]$label, [string]$sha) {
    Write-Host "=== Build $label ($sha) ==="
    $src = Join-Path $root $label
    Check git @('-C',$repo,'worktree','add','--detach',$src,$sha)
    $dest = Join-Path $root "$label-bin"
    New-Item -ItemType Directory -Path $dest | Out-Null
    $env:CARGO_TARGET_DIR = Join-Path $root 'shared-target'
    Push-Location $src
    try {
        # The release binary is built from the exact commit, before the test-only module is injected.
        Restore-LocalAppData
        Check cargo @('build','--locked','--release','-p','rf-app','-p','rf-dialog')
        $release = Join-Path $env:CARGO_TARGET_DIR 'release'
        Copy-Item -LiteralPath (Join-Path $release 'rustyfiles.exe') -Destination $dest
        Get-ChildItem -LiteralPath $release -File -Filter '*.dll' | Copy-Item -Destination $dest
        $exe = Join-Path $dest 'rustyfiles.exe'
        Get-FileHash -Algorithm SHA256 -LiteralPath $exe | Select-Object Hash,Path | ConvertTo-Json | Set-Content -Encoding utf8 (Join-Path $results "$label-sha256.json")
        if ($WorkspaceTests) {
            $testRoot = Join-Path $root "$label-workspace-test"
            Set-Isolation $testRoot
            Check cargo @('test','--locked','--workspace')
            Restore-LocalAppData
        }
        # Test-only code in this disposable detached worktree. No production branch file is changed.
        $bench = Join-Path $src 'crates\rf-app\src\bench.rs'
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'perf_validation_harness.rs') -Destination (Join-Path $src 'crates\rf-app\src\perf_validation_harness.rs')
        Add-Content -LiteralPath $bench -Encoding utf8 -Value "`n#[cfg(test)]`n#[path = `"perf_validation_harness.rs`"]`nmod perf_validation_harness;"
        $testLog = Join-Path $results "$label-test-build.jsonl"
        $artifacts = @(& cargo test --locked --release -p rf-app --lib --no-run --message-format=json | Tee-Object -FilePath $testLog)
        if ($LASTEXITCODE -ne 0) { throw "$label test-harness build failed" }
        $testExe = $null
        foreach ($line in $artifacts) {
            try { $obj = $line | ConvertFrom-Json -ErrorAction Stop } catch { continue }
            if ($obj.reason -eq 'compiler-artifact' -and $obj.executable -and $obj.target.kind -contains 'lib' -and $obj.profile.test) {
                $testExe = $obj.executable
            }
        }
        if (!$testExe -or !(Test-Path -LiteralPath $testExe)) { throw "Could not locate $label lib test executable" }
        $testCopy = Join-Path $dest 'perf-test.exe'
        Copy-Item -LiteralPath $testExe -Destination $testCopy
        return [pscustomobject]@{ Label=$label; Exe=$exe; Test=$testCopy }
    } finally { Pop-Location }
}
function Median([double[]]$x) {
    if ($x.Count -eq 0) { return $null }
    $sorted = @($x | Sort-Object)
    $mid = [int][Math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
    return ($sorted[$mid-1] + $sorted[$mid]) / 2
}
function Metric([object[]]$rows, [string]$path) {
    $vals = @()
    foreach ($row in $rows) {
        $value = $row
        foreach ($part in $path.Split('.')) {
            if ($null -eq $value -or $null -eq $value.PSObject.Properties[$part]) { $value = $null; break }
            $value = $value.PSObject.Properties[$part].Value
        }
        if ($null -ne $value) {
            $number = [double]$value
            if (![double]::IsNaN($number) -and ![double]::IsInfinity($number) -and $number -ge 0) { $vals += $number }
        }
    }
    return ,$vals
}
function Comparison([string]$name,[string]$unit,[double[]]$a,[double[]]$b,[int]$count) {
    if ($a.Count -ne $count -or $b.Count -ne $count) {
        return [pscustomobject]@{Metric=$name;Unit=$unit;Baseline=$null;Optimized=$null;Speedup=$null;ChangePct=$null;BaselineSamples=$a.Count;OptimizedSamples=$b.Count;Status='MISSING'}
    }
    $old = Median $a
    $new = Median $b
    $delta = $new - $old
    $ratio = if ($new -gt 0) { [Math]::Round($old/$new,3) } else { $null }
    $pct = if ($old -gt 0) { [Math]::Round(100*$delta/$old,2) } else { $null }
    # This is a review flag, not a statistical guarantee or automatic release approval.
    $floor = if ($unit -eq 'MB') { 4 } else { 2 }
    $status = if ($delta -gt [Math]::Max($floor,0.10*$old)) { 'REGRESSION-REVIEW' } elseif (-$delta -gt [Math]::Max($floor,0.10*$old)) { 'IMPROVED' } else { 'WITHIN-REVIEW-BAND' }
    [pscustomobject]@{Metric=$name;Unit=$unit;Baseline=[Math]::Round($old,3);Optimized=[Math]::Round($new,3);Speedup=$ratio;ChangePct=$pct;BaselineSamples=$a.Count;OptimizedSamples=$b.Count;Status=$status}
}
$variants = @()
try {
    $toolchain = & rustc -Vv
    if ($LASTEXITCODE -ne 0) { throw 'Rust compiler is missing' }
    $toolchain | Set-Content -Encoding utf8 (Join-Path $results 'toolchain.txt')
    # The immutable commit IDs are also written alongside every raw report.
    [pscustomobject]@{Baseline=$baseSha;Optimized=$newSha;EngineRuns=$EngineRuns;GuiRuns=$GuiRuns;Headless=[bool]$Headless} | ConvertTo-Json | Set-Content -Encoding utf8 (Join-Path $results 'manifest.json')
    $variants += Build-Variant 'baseline' $baseSha
    $variants += Build-Variant 'optimized' $newSha
    $rows = @{baseline=@();optimized=@()}
    for ($round=0; $round -lt $EngineRuns; $round++) {
        for ($j=0; $j -lt 2; $j++) {
            $v = $variants[($round+$j)%2]
            $trial = Join-Path $root ("engine-{0}-{1}" -f $round,$v.Label)
            New-Item -ItemType Directory -Path $trial | Out-Null
            Set-Isolation $trial
            $env:RF_PERF_SCRATCH = $env:LOCALAPPDATA
            $env:RF_PERF_RESULT = Join-Path $results ("engine-{0}-{1}.json" -f $round,$v.Label)
            Check $v.Test @('bench::perf_validation_harness::engine_matrix','--exact','--ignored','--nocapture','--test-threads=1')
            if (!(Test-Path -LiteralPath $env:RF_PERF_RESULT)) { throw "Engine report missing for $($v.Label)" }
            $rows[$v.Label] += Get-Content -Raw -LiteralPath $env:RF_PERF_RESULT | ConvertFrom-Json
            Restore-LocalAppData
        }
    }
    $report = @()
    foreach ($op in @('listing','index_build','index_query')) {
        foreach ($m in @('ms','cpu_ms','extra_mb')) {
            $unit = if ($m -eq 'extra_mb') {'MB'} else {'ms'}
            $path = "$op.$m"
            $report += Comparison $path $unit (Metric $rows.baseline $path) (Metric $rows.optimized $path) $EngineRuns
        }
    }
    foreach ($op in @('copy_small','copy_big','unzip','recycle','delete','move_files')) {
        foreach ($m in @('ours_ms','ours_cpu_ms','ours_mb')) {
            $unit = if ($m -eq 'ours_mb') {'MB'} else {'ms'}
            $path = "stock.engines.$op.$m"
            $report += Comparison "$op.$m" $unit (Metric $rows.baseline $path) (Metric $rows.optimized $path) $EngineRuns
        }
    }
    foreach ($m in @('search_ms','search_cpu_ms','search_mb')) {
        $unit = if ($m -eq 'search_mb') {'MB'} else {'ms'}
        $path = "stock.engines.$m"
        $report += Comparison $m $unit (Metric $rows.baseline $path) (Metric $rows.optimized $path) $EngineRuns
    }
    $report | Export-Csv -NoTypeInformation -Encoding utf8 (Join-Path $results 'comparison.csv')
    if (!$Headless) {
        $guiRoot = Join-Path $root 'gui'
        Set-Isolation (Join-Path $root 'gui-process')
        $env:RF_PERF_SCRATCH = $guiRoot
        $env:RF_PERF_RESULT = Join-Path $results 'gui.json'
        $env:RF_PERF_BASE_EXE = $variants[0].Exe
        $env:RF_PERF_NEW_EXE = $variants[1].Exe
        $env:RF_PERF_GUI_RUNS = "$GuiRuns"
        Check $variants[1].Test @('bench::perf_validation_harness::gui_matrix','--exact','--ignored','--nocapture','--test-threads=1')
        $gui = Get-Content -Raw -LiteralPath $env:RF_PERF_RESULT | ConvertFrom-Json
        foreach ($test in @('Start','Files1k','Files10k','Files100k','Images')) {
            $a = @($gui.rows | Where-Object { $_.test -eq $test -and $_.variant -eq 'baseline' -and $_.round -gt 0 -and $_.PSObject.Properties['result'] -and !$_.result.timed_out -and !$_.result.shared } | ForEach-Object {$_.result})
            $b = @($gui.rows | Where-Object { $_.test -eq $test -and $_.variant -eq 'optimized' -and $_.round -gt 0 -and $_.PSObject.Properties['result'] -and !$_.result.timed_out -and !$_.result.shared } | ForEach-Object {$_.result})
            foreach ($m in @('settled_ms','window_ms','cpu_ms','private_ws')) {
                $unit = if ($m -eq 'private_ws') {'MB'} else {'ms'}
                $aa = Metric $a $m; $bb = Metric $b $m
                if ($m -eq 'private_ws') { $aa = @($aa | ForEach-Object {$_ / 1MB}); $bb = @($bb | ForEach-Object {$_ / 1MB}) }
                $report += Comparison "$test.$m" $unit $aa $bb $GuiRuns
            }
        }
        if (!$gui.complete) { Write-Warning 'UI benchmark incomplete (desktop or window timing failed); see gui.json.' }
    } else {
        'GUI measurements skipped by explicit -Headless switch.' | Set-Content -Encoding utf8 (Join-Path $results 'gui-not-run.txt')
    }
    $report | Export-Csv -NoTypeInformation -Encoding utf8 (Join-Path $results 'comparison.csv')
    $report | Format-Table -AutoSize | Out-String | Write-Host
    if (@($report | Where-Object Status -eq 'MISSING').Count -gt 0) { throw 'Incomplete measurements: inspect raw results; no performance approval.' }
    if (@($report | Where-Object Status -eq 'REGRESSION-REVIEW').Count -gt 0) { throw 'Possible regression: inspect and repeat the benchmark before merging.' }
} finally {
    # End ONLY the release copies built inside this run's newly created scratch directory.
    foreach ($v in $variants) {
        Get-CimInstance Win32_Process -Filter "Name = 'rustyfiles.exe'" -ErrorAction SilentlyContinue | Where-Object { $_.ExecutablePath -eq $v.Exe } | ForEach-Object {
            Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
        }
    }
    foreach ($name in $envNames) { [Environment]::SetEnvironmentVariable($name,$saved[$name],'Process') }
    Write-Host "Artifacts and detached worktrees retained at $root"
}