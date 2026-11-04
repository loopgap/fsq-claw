# 真实基准与 admission 压测入口（只调用仓库中声明的 bench/test target）。
[CmdletBinding()]
param(
    [switch]$Api,
    [switch]$Memory,
    [switch]$Concurrency,
    [switch]$RobotSimulation,
    [switch]$All,
    [switch]$Help,
    [ValidateRange(10, 10000)]
    [int]$Iterations = 100,
    [ValidateRange(1, 256)]
    [int]$ConcurrencyLevel = 10,
    [string]$CargoTargetDir = "",
    [switch]$CleanupCargoTarget
)

$ErrorActionPreference = "Stop"
if ($Help) {
    @(
        "Usage: pwsh -NoProfile -File scripts/stress-test.ps1 -Api|-Memory|-Concurrency|-RobotSimulation|-All [options]"
        "  -Iterations <10..10000>       Criterion sample size and admission iteration budget (default: 100)"
        "  -ConcurrencyLevel <1..256>    Admission worker concurrency (default: 10)"
        "  -RobotSimulation              Run the exact canonical robot simulation stress test (software-only)"
        "  -CargoTargetDir <path>        External Cargo target directory (default: %TEMP%\fsq-claw-cargo-target-action-software)"
        "  -CleanupCargoTarget           Remove a matching owned target before and after this run (stale HEAD/lock markers require this explicitly)"
        "  -Help                         Show this help"
    ) | Write-Output
    exit 0
}

function Get-CanonicalRepositoryRoot {
    $raw = @(& git rev-parse --show-toplevel 2>&1)
    $exitCode = if ($null -eq $LASTEXITCODE) { 0 } else { $LASTEXITCODE }
    if ($exitCode -ne 0 -or $raw.Count -eq 0) {
        throw "Unable to resolve the repository root with git rev-parse --show-toplevel."
    }
    try {
        $root = [System.IO.Path]::GetFullPath(([string]($raw -join [Environment]::NewLine)).Trim())
    } catch {
        throw "Git returned an invalid repository root: $($_.Exception.Message)"
    }
    if (-not (Test-Path -LiteralPath $root -PathType Container)) {
        throw "Git repository root does not exist: $root"
    }
    return $root
}

function Get-LockHash {
    param([Parameter(Mandatory = $true)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return "missing" }
    try {
        return (Get-FileHash -LiteralPath $Path -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
    } catch {
        throw "Unable to hash lockfile '$Path': $($_.Exception.Message)"
    }
}

function Get-GitState {
    $headLines = @(& git rev-parse HEAD 2>&1)
    $headExit = if ($null -eq $LASTEXITCODE) { 0 } else { $LASTEXITCODE }
    if ($headExit -ne 0 -or $headLines.Count -eq 0) {
        throw "Unable to read git HEAD for stress evidence."
    }
    $dirtyLines = @(& git status --porcelain=v1 --untracked-files=normal 2>&1)
    $dirtyExit = if ($null -eq $LASTEXITCODE) { 0 } else { $LASTEXITCODE }
    if ($dirtyExit -ne 0) {
        throw "Unable to read git dirty state for stress evidence."
    }
    [pscustomobject]@{
        Head = ([string]($headLines -join [Environment]::NewLine)).Trim()
        DirtyLines = @($dirtyLines | ForEach-Object { $_.ToString() })
    }
}

function Resolve-ExternalCargoTarget {
    param(
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [string]$RequestedPath
    )
    $candidate = if ([string]::IsNullOrWhiteSpace($RequestedPath)) {
        Join-Path ([System.IO.Path]::GetTempPath()) "fsq-claw-cargo-target-action-software"
    }
    else {
        $RequestedPath
    }
    try {
        $resolved = [System.IO.Path]::GetFullPath($candidate)
    }
    catch {
        throw "Invalid Cargo target directory '$candidate': $($_.Exception.Message)"
    }
    $pathRoot = [System.IO.Path]::GetPathRoot($resolved)
    if ($resolved.Length -gt $pathRoot.Length) {
        $resolved = $resolved.TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
    }
    $root = $RepositoryRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar, [System.IO.Path]::AltDirectorySeparatorChar)
    $rootPrefix = $root + [System.IO.Path]::DirectorySeparatorChar
    if ($resolved.Equals($root, [System.StringComparison]::OrdinalIgnoreCase) -or
        $resolved.StartsWith($rootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Cargo target directory must be outside the repository to prevent workspace build-artifact growth: $resolved"
    }
    $current = [System.IO.DirectoryInfo]::new($resolved)
    while ($null -ne $current) {
        if ($current.Exists -and
            (($current.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "Cargo target path must not traverse a reparse point: $($current.FullName)"
        }
        $parent = $current.Parent
        if ($null -eq $parent -or $parent.FullName -eq $current.FullName) { break }
        $current = $parent
    }
    if (Test-Path -LiteralPath $resolved) {
        $item = Get-Item -LiteralPath $resolved -ErrorAction Stop
        if (-not $item.PSIsContainer) {
            throw "Cargo target path is not a directory: $resolved"
        }
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Cargo target directory must not be a reparse point: $resolved"
        }
    }
    return $resolved
}

$script:CargoTargetTaskId = "fsq-claw-action-software"
$script:CargoTargetMarkerName = ".fsq-claw-cargo-target-owner.json"

function Read-CargoTargetMarker {
    param([Parameter(Mandatory = $true)][string]$TargetPath)

    $markerPath = Join-Path $TargetPath $script:CargoTargetMarkerName
    if (-not (Test-Path -LiteralPath $markerPath -PathType Leaf)) {
        throw "Cargo target directory has no ownership marker; refusing to use an existing directory: $TargetPath"
    }
    $markerItem = Get-Item -LiteralPath $markerPath -ErrorAction Stop
    if (($markerItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Cargo target ownership marker must not be a reparse point: $markerPath"
    }
    if ($markerItem.Length -gt 64KB) {
        throw "Cargo target ownership marker is unexpectedly large: $markerPath"
    }
    try {
        $marker = Get-Content -LiteralPath $markerPath -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
    }
    catch {
        throw "Cargo target ownership marker is invalid: $markerPath"
    }
    return $marker
}

function Assert-CargoTargetMarkerOwner {
    param(
        [Parameter(Mandatory = $true)]$Marker,
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [Parameter(Mandatory = $true)][string]$TaskId
    )

    $markerRoot = [string]$Marker.repositoryRoot
    $markerTask = [string]$Marker.taskId
    $markerTarget = [string]$Marker.targetPath
    if ([string]::IsNullOrWhiteSpace($markerRoot) -or
        [string]::IsNullOrWhiteSpace($markerTask) -or
        [string]::IsNullOrWhiteSpace($markerTarget)) {
        throw "Cargo target ownership marker is missing required owner fields: $TargetPath"
    }
    if ([int]$Marker.schemaVersion -ne 1) {
        throw "Cargo target ownership marker has an unsupported schema: $TargetPath"
    }
    try {
        $expectedRoot = [System.IO.Path]::GetFullPath($RepositoryRoot).TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
        $expectedTarget = [System.IO.Path]::GetFullPath($TargetPath).TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
        $markerRoot = [System.IO.Path]::GetFullPath($markerRoot).TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
        $markerTarget = [System.IO.Path]::GetFullPath($markerTarget).TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
    }
    catch {
        throw "Cargo target ownership marker contains an invalid path: $TargetPath"
    }
    if (-not [System.String]::Equals($markerRoot, $expectedRoot, [System.StringComparison]::OrdinalIgnoreCase) -or
        $markerTask -cne $TaskId -or
        -not [System.String]::Equals($markerTarget, $expectedTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Cargo target ownership marker does not match this repository/task: $TargetPath"
    }
}

function Assert-CargoTargetRunMarker {
    param(
        [Parameter(Mandatory = $true)]$Marker,
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [Parameter(Mandatory = $true)][string]$TaskId,
        [Parameter(Mandatory = $true)][string]$InitialHead,
        [Parameter(Mandatory = $true)][string]$CargoLockHash
    )

    Assert-CargoTargetMarkerOwner -Marker $Marker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId
    if ([string]$Marker.initialHead -notmatch '^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$' -or
        [string]$Marker.cargoLockSha256 -notmatch '^[0-9a-fA-F]{64}$') {
        throw "Cargo target ownership marker has invalid HEAD or Cargo.lock evidence: $TargetPath"
    }
    if ([string]$Marker.initialHead -cne $InitialHead -or
        [string]$Marker.cargoLockSha256 -cne $CargoLockHash) {
        throw "Cargo target marker is from a different HEAD or Cargo.lock; rerun with -CleanupCargoTarget to explicitly replace the owned target: $TargetPath"
    }
}

function Remove-OwnedCargoTarget {
    param(
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [Parameter(Mandatory = $true)][string]$TaskId
    )

    if (-not (Test-Path -LiteralPath $TargetPath)) { return }
    $targetItem = Get-Item -LiteralPath $TargetPath -ErrorAction Stop
    if (-not $targetItem.PSIsContainer -or
        (($targetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
        throw "Refusing to remove a non-directory or reparse-point Cargo target: $TargetPath"
    }
    $marker = Read-CargoTargetMarker -TargetPath $TargetPath
    Assert-CargoTargetMarkerOwner -Marker $marker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId
    Remove-Item -LiteralPath $TargetPath -Recurse -Force -ErrorAction Stop
}

function Initialize-OwnedCargoTarget {
    param(
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [Parameter(Mandatory = $true)][string]$TaskId,
        [Parameter(Mandatory = $true)][string]$InitialHead,
        [Parameter(Mandatory = $true)][string]$CargoLockHash,
        [switch]$Cleanup
    )

    $existed = Test-Path -LiteralPath $TargetPath
    if ($existed) {
        $targetItem = Get-Item -LiteralPath $TargetPath -ErrorAction Stop
        if (-not $targetItem.PSIsContainer -or
            (($targetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "Cargo target directory must be a non-reparse directory: $TargetPath"
        }
        $existingMarker = Read-CargoTargetMarker -TargetPath $TargetPath
        Assert-CargoTargetMarkerOwner -Marker $existingMarker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId
        if ($Cleanup) {
            Remove-OwnedCargoTarget -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId
            $existed = $false
        }
        else {
            Assert-CargoTargetRunMarker -Marker $existingMarker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId -InitialHead $InitialHead -CargoLockHash $CargoLockHash
            return [pscustomobject]@{ Path = $TargetPath; MarkerPath = (Join-Path $TargetPath $script:CargoTargetMarkerName) }
        }
    }
    if (-not $existed) {
        New-Item -ItemType Directory -Force -Path $TargetPath | Out-Null
    }
    $targetItem = Get-Item -LiteralPath $TargetPath -ErrorAction Stop
    if (-not $targetItem.PSIsContainer -or
        (($targetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
        throw "Cargo target directory must be a non-reparse directory: $TargetPath"
    }
    $markerPath = Join-Path $TargetPath $script:CargoTargetMarkerName
    if (Test-Path -LiteralPath $markerPath) {
        throw "Cargo target marker appeared during initialization; refusing to overwrite an existing owner: $TargetPath"
    }
    $marker = [ordered]@{
        schemaVersion = 1
        repositoryRoot = $RepositoryRoot
        taskId = $TaskId
        targetPath = $TargetPath
        initialHead = $InitialHead
        cargoLockSha256 = $CargoLockHash
        createdUtc = [DateTimeOffset]::UtcNow.ToString("o")
    }
    $temporaryMarkerPath = Join-Path $TargetPath (".{0}.{1}.tmp" -f $script:CargoTargetMarkerName, [Guid]::NewGuid().ToString("N"))
    try {
        [System.IO.File]::WriteAllText(
            $temporaryMarkerPath,
            ($marker | ConvertTo-Json -Depth 4),
            [System.Text.UTF8Encoding]::new($false)
        )
        [System.IO.File]::Move($temporaryMarkerPath, $markerPath)
    }
    finally {
        if (Test-Path -LiteralPath $temporaryMarkerPath) {
            Remove-Item -LiteralPath $temporaryMarkerPath -Force -ErrorAction SilentlyContinue
        }
    }
    return [pscustomobject]@{ Path = $TargetPath; MarkerPath = $markerPath }
}

function Assert-EvidenceCapacity {
    param([Parameter(Mandatory = $true)][string]$Root)
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) { return }
    try {
        $item = Get-Item -LiteralPath $Root -ErrorAction Stop
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "evidence directory is a reparse point"
        }
        $bytes = (Get-ChildItem -LiteralPath $Root -Recurse -File -Force -ErrorAction Stop |
            Measure-Object -Property Length -Sum).Sum
    } catch {
        throw "Unable to safely measure evidence directory '$Root': $($_.Exception.Message)"
    }
    if ([double]$bytes -ge (64MB)) {
        throw "Evidence directory is at or above the 64 MiB safety limit; archive it manually before running stress evidence."
    }
}

$repoRoot = Get-CanonicalRepositoryRoot
Set-Location -LiteralPath $repoRoot
$cargoTargetDir = Resolve-ExternalCargoTarget -RepositoryRoot $repoRoot -RequestedPath $CargoTargetDir
$evidenceDir = Join-Path $repoRoot ".sisyphus\evidence"
Assert-EvidenceCapacity -Root $evidenceDir
New-Item -ItemType Directory -Force -Path $evidenceDir | Out-Null

$runStartedUtc = [DateTimeOffset]::UtcNow
$runId = "{0}-{1}" -f $runStartedUtc.ToString("yyyyMMdd-HHmmssfff"), [Guid]::NewGuid().ToString("N")
$script:OutputCharLimit = 4MB
$script:RunOutput = [System.Text.StringBuilder]::new(0, $script:OutputCharLimit)
$script:CommandRecords = [System.Collections.Generic.List[object]]::new()
$script:LatencySamplesMs = [System.Collections.Generic.List[double]]::new()
$script:CriterionMediansMs = [System.Collections.Generic.List[double]]::new()
$script:RobotSimulationMetric = $null
$script:MetricCollectionLimit = 10000
$script:LatencySamplesSeen = [long]0
$script:CriterionMediansSeen = [long]0
$script:AdmissionMetricsSeen = [long]0
$script:AdmissionBusyTotal = [long]0
$script:AdmissionPeakConcurrency = 0
$script:AdmissionPeakOutstanding = 0
$script:AdmissionPeakTokenBatch = 0
$script:AdmissionAcceptedTotal = [long]0
$script:RobotSimulationMetricCount = 0
$script:RobotSimulationMalformedCount = 0
$script:CapturedOutputChars = 0
$script:DroppedOutputLines = 0
$script:CurrentCommandSawZeroOutput = $false

function Convert-ToMilliseconds {
    param(
        [double]$Value,
        [string]$Unit
    )
    switch ($Unit.ToLowerInvariant()) {
        "ns" { return $Value / 1e6 }
        "us" { return $Value / 1e3 }
        "µs" { return $Value / 1e3 }
        "ms" { return $Value }
        "s" { return $Value * 1e3 }
        default { return $null }
    }
}

function Add-MetricsFromLine {
    param([AllowEmptyString()][string]$Line)

    # Criterion medians are not request latency samples and must not be
    # relabeled as p95/p99. Keep each metric collection bounded even when a
    # misbehaving test emits an unbounded stream.
    if ($Line -match 'time:\s*\[\s*([0-9.]+)\s*(ns|us|µs|ms|s)\s+([0-9.]+)\s*(ns|us|µs|ms|s)\s+[0-9.]+\s*(ns|us|µs|ms|s)') {
        $median = Convert-ToMilliseconds ([double]$Matches[3]) $Matches[4]
        if ($null -ne $median) {
            $script:CriterionMediansSeen++
            if ($script:CriterionMediansMs.Count -lt $script:MetricCollectionLimit) {
                [void]$script:CriterionMediansMs.Add($median)
            }
        }
    }
    if ($Line -match 'admission_sample_ms\s*(?:=|:)\s*([0-9.]+)') {
        $script:LatencySamplesSeen++
        if ($script:LatencySamplesMs.Count -lt $script:MetricCollectionLimit) {
            [void]$script:LatencySamplesMs.Add([double]$Matches[1])
        }
    }
    if ($Line -match 'admission_metrics\s+peak_concurrency=(\d+)\s+outstanding_peak=(\d+)\s+token_batch_peak=(\d+)\s+busy_count=(\d+)\s+accepted=(\d+)') {
        $script:AdmissionMetricsSeen++
        $script:AdmissionBusyTotal += [long]$Matches[4]
        $script:AdmissionPeakConcurrency = [math]::Max($script:AdmissionPeakConcurrency, [int]$Matches[1])
        $script:AdmissionPeakOutstanding = [math]::Max($script:AdmissionPeakOutstanding, [int]$Matches[2])
        $script:AdmissionPeakTokenBatch = [math]::Max($script:AdmissionPeakTokenBatch, [int]$Matches[3])
        $script:AdmissionAcceptedTotal += [long]$Matches[5]
    }
    if ($Line -match 'robot_simulation_metrics') {
        # Rust's libtest prefixes uncaptured stdout with
        # `test <name> ... `. Parse only the structured suffix so the
        # same contract works both with and without that prefix.
        $metricsLine = $Line.Substring($Line.IndexOf('robot_simulation_metrics'))
        if ($metricsLine -match '^robot_simulation_metrics\s+iterations=(\d+)\s+concurrency=(\d+)\s+commands=(\d+)\s+applied=(\d+)\s+rejected=(\d+)\s+timeouts=(\d+)\s+normal_peak=(\d+)\s+safety_peak=(\d+)\s+physical_calls=(\d+)\s+latency_samples=(\d+)\s+simulation_host_latency_p50_ms=([0-9]+(?:\.[0-9]+)?)\s+simulation_host_latency_p95_ms=([0-9]+(?:\.[0-9]+)?)\s+simulation_host_latency_p99_ms=([0-9]+(?:\.[0-9]+)?)\s+unexpected_errors=(\d+)\s+permit_leaks=(\d+)\s+safety_starvation=(\d+)\s*$') {
            $script:RobotSimulationMetricCount++
            if ($null -eq $script:RobotSimulationMetric) {
                $script:RobotSimulationMetric = [pscustomobject]@{
                    iterations = [int]$Matches[1]
                    concurrency = [int]$Matches[2]
                    commands = [int]$Matches[3]
                    applied = [int]$Matches[4]
                    rejected = [int]$Matches[5]
                    timeouts = [int]$Matches[6]
                    normal_peak = [int]$Matches[7]
                    safety_peak = [int]$Matches[8]
                    physical_calls = [int]$Matches[9]
                    latency_samples = [int]$Matches[10]
                    latency_p50 = [double]$Matches[11]
                    latency_p95 = [double]$Matches[12]
                    latency_p99 = [double]$Matches[13]
                    unexpected_errors = [int]$Matches[14]
                    permit_leaks = [int]$Matches[15]
                    safety_starvation = [int]$Matches[16]
                }
            }
        }
        else {
            $script:RobotSimulationMalformedCount++
        }
    }
}

function Add-BoundedOutput {
    param([AllowEmptyString()][string]$Line)
    $text = [string]$Line
    $lineChars = $text.Length + [Environment]::NewLine.Length
    if ($script:CapturedOutputChars + $lineChars -le $script:OutputCharLimit) {
        [void]$script:RunOutput.AppendLine($text)
        $script:CapturedOutputChars += $lineChars
    }
    else {
        $script:DroppedOutputLines++
    }
}

function Invoke-CheckedCargo {
    param([string[]]$Arguments)
    $command = "cargo $($Arguments -join ' ')"
    Add-BoundedOutput -Line "$ $command"
    $started = [System.Diagnostics.Stopwatch]::StartNew()
    $script:CurrentCommandSawZeroOutput = $false
    & cargo @Arguments 2>&1 | ForEach-Object {
        $line = $_.ToString()
        Add-BoundedOutput -Line $line
        Add-MetricsFromLine -Line $line
        if ($line -match "running 0 tests|0 tests, 0 benchmarks") {
            $script:CurrentCommandSawZeroOutput = $true
        }
    }
    $started.Stop()
    $exitCode = $LASTEXITCODE
    [void]$script:CommandRecords.Add([pscustomobject]@{
            command = $command
            exitCode = $exitCode
            durationMs = [math]::Round($started.Elapsed.TotalMilliseconds, 2)
        })
    if ($exitCode -ne 0) {
        throw "cargo command failed with exit code $exitCode"
    }
    if ($script:CurrentCommandSawZeroOutput) {
        throw "cargo command produced zero tests/benchmarks"
    }
}

function Get-Percentile {
    param(
        [double[]]$Values,
        [double]$Percent
    )
    if ($Values.Count -eq 0) { return $null }
    $sorted = @($Values | Sort-Object)
    $index = [math]::Ceiling(($Percent / 100.0) * $sorted.Count) - 1
    $index = [math]::Max(0, [math]::Min($index, $sorted.Count - 1))
    return [math]::Round([double]$sorted[$index], 3)
}

$runApi = $Api -or $All
$runMemory = $Memory -or $All
$runConcurrency = $Concurrency -or $All
$runRobotSimulation = $RobotSimulation
if (-not ($runApi -or $runMemory -or $runConcurrency -or $runRobotSimulation)) {
    throw "Select -Api, -Memory, -Concurrency, -RobotSimulation, or -All"
}
if ($Iterations -lt 10) { throw "Iterations/sample-size must be at least 10" }

$initialGit = Get-GitState
$initialHead = $initialGit.Head
$initialDirty = @($initialGit.DirtyLines)
$initialCargoLockHash = Get-LockHash -Path (Join-Path $repoRoot "Cargo.lock")
if ($initialCargoLockHash -eq "missing") {
    throw "Cargo.lock must be present before preparing the external Cargo target."
}
$initialGuiLockPath = Join-Path $repoRoot "crates\claw-gui\package-lock.json"
$initialGuiLockHash = Get-LockHash -Path $initialGuiLockPath
$cargoTargetOwnership = Initialize-OwnedCargoTarget `
    -TargetPath $cargoTargetDir `
    -RepositoryRoot $repoRoot `
    -TaskId $script:CargoTargetTaskId `
    -InitialHead $initialHead `
    -CargoLockHash $initialCargoLockHash `
    -Cleanup:$CleanupCargoTarget
$status = "PASS"
$previousCargoTargetDir = $env:CARGO_TARGET_DIR
$env:CARGO_TARGET_DIR = $cargoTargetDir
try {
    if ($initialGuiLockHash -eq "missing") {
        throw "GUI package-lock.json must be present before running stress evidence: $initialGuiLockPath"
    }
    if ($runApi) {
        # Criterion's sample size is the effective iteration budget. Keep the
        # lockfile immutable just like the quality gate does.
        Invoke-CheckedCargo @("bench", "--locked", "--bench", "dispatch_bench", "--", "--sample-size", "$Iterations", "--noplot") | Out-Null
        Invoke-CheckedCargo @("bench", "--locked", "--bench", "agent_bench", "--", "--sample-size", "$Iterations", "--noplot") | Out-Null
    }
    if ($runMemory) {
        Invoke-CheckedCargo @("bench", "--locked", "--bench", "memory_bench", "--", "--sample-size", "$Iterations", "--noplot") | Out-Null
    }
    if ($runConcurrency) {
        # First exercise deterministic saturation/rejection, then run the
        # requested concurrent workload with explicit test-thread parallelism.
        $previousStressMetrics = $env:FSQ_STRESS_METRICS
        $previousAdmissionConcurrency = $env:FSQ_ADMISSION_CONCURRENCY
        $previousAdmissionIterations = $env:FSQ_ADMISSION_ITERATIONS
        $env:FSQ_STRESS_METRICS = "1"
        $env:FSQ_ADMISSION_CONCURRENCY = "$ConcurrencyLevel"
        $env:FSQ_ADMISSION_ITERATIONS = "$Iterations"
        try {
            Invoke-CheckedCargo @("test", "--locked", "-p", "claw-runtime", "--test", "runtime_services", "facade_rejects_at_capacity_without_claim_and_reclaims_slot", "--", "--nocapture") | Out-Null
            Invoke-CheckedCargo @("test", "--locked", "-p", "claw-runtime", "--test", "runtime_services", "facade_completes_and_reclaims_many_concurrent_runs", "--", "--nocapture", "--test-threads=$ConcurrencyLevel") | Out-Null
        }
        finally {
            if ($null -eq $previousStressMetrics) {
                Remove-Item Env:FSQ_STRESS_METRICS -ErrorAction SilentlyContinue
            }
            else {
                $env:FSQ_STRESS_METRICS = $previousStressMetrics
            }
            if ($null -eq $previousAdmissionConcurrency) {
                Remove-Item Env:FSQ_ADMISSION_CONCURRENCY -ErrorAction SilentlyContinue
            }
            else {
                $env:FSQ_ADMISSION_CONCURRENCY = $previousAdmissionConcurrency
            }
            if ($null -eq $previousAdmissionIterations) {
                Remove-Item Env:FSQ_ADMISSION_ITERATIONS -ErrorAction SilentlyContinue
            }
            else {
                $env:FSQ_ADMISSION_ITERATIONS = $previousAdmissionIterations
            }
        }
    }
    if ($runRobotSimulation) {
        # This is an intentionally narrow contract.  Do not fall back to the
        # broad robot test suite: it does not emit the bounded, structured
        # metrics required for software-only stress evidence.
        $previousRobotMetrics = $env:FSQ_ROBOT_SIMULATION_METRICS
        $previousRobotIterations = $env:FSQ_ROBOT_SIMULATION_ITERATIONS
        $previousRobotConcurrency = $env:FSQ_ROBOT_SIMULATION_CONCURRENCY
        $env:FSQ_ROBOT_SIMULATION_METRICS = "1"
        $env:FSQ_ROBOT_SIMULATION_ITERATIONS = "$Iterations"
        $env:FSQ_ROBOT_SIMULATION_CONCURRENCY = "$ConcurrencyLevel"
        try {
            Invoke-CheckedCargo @("test", "--locked", "-p", "claw-runtime", "--features", "robot", "--test", "robot_brain", "robot_simulation_stress", "--", "--exact", "--nocapture", "--test-threads=1") | Out-Null
        }
        finally {
            if ($null -eq $previousRobotMetrics) {
                Remove-Item Env:FSQ_ROBOT_SIMULATION_METRICS -ErrorAction SilentlyContinue
            }
            else {
                $env:FSQ_ROBOT_SIMULATION_METRICS = $previousRobotMetrics
            }
            if ($null -eq $previousRobotIterations) {
                Remove-Item Env:FSQ_ROBOT_SIMULATION_ITERATIONS -ErrorAction SilentlyContinue
            }
            else {
                $env:FSQ_ROBOT_SIMULATION_ITERATIONS = $previousRobotIterations
            }
            if ($null -eq $previousRobotConcurrency) {
                Remove-Item Env:FSQ_ROBOT_SIMULATION_CONCURRENCY -ErrorAction SilentlyContinue
            }
            else {
                $env:FSQ_ROBOT_SIMULATION_CONCURRENCY = $previousRobotConcurrency
            }
        }
    }
}
catch {
    $status = "FAIL"
    Add-BoundedOutput -Line "ERROR: $($_.Exception.Message)"
}
finally {
    if ($null -eq $previousCargoTargetDir) {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    }
    else {
        $env:CARGO_TARGET_DIR = $previousCargoTargetDir
    }
    if ($CleanupCargoTarget -and $null -ne $cargoTargetOwnership) {
        Remove-OwnedCargoTarget -TargetPath $cargoTargetDir -RepositoryRoot $repoRoot -TaskId $script:CargoTargetTaskId
    }
}

$finalGit = Get-GitState
$head = $finalGit.Head
$dirty = @($finalGit.DirtyLines)
$lockHash = Get-LockHash -Path (Join-Path $repoRoot "Cargo.lock")
$guiLockHash = Get-LockHash -Path (Join-Path $repoRoot "crates\claw-gui\package-lock.json")
$dirtyStable = (@($initialDirty) -join "`n") -eq (@($dirty) -join "`n")
$repositoryStable = $initialHead -eq $head -and
    $initialCargoLockHash -eq $lockHash -and
    $initialGuiLockHash -eq $guiLockHash -and
    $initialGuiLockHash -ne "missing" -and
    $guiLockHash -ne "missing" -and
    $dirtyStable
$busyCount = [int][math]::Min($script:AdmissionBusyTotal, [int]::MaxValue)
$peakConcurrency = [int]$script:AdmissionPeakConcurrency
$peakOutstanding = [int]$script:AdmissionPeakOutstanding
$peakTokenBatch = [int]$script:AdmissionPeakTokenBatch
$accepted = [int][math]::Min($script:AdmissionAcceptedTotal, [int]::MaxValue)
$admissionDurationMs = [double](($script:CommandRecords | Where-Object { $_.command -like "cargo test*runtime_services*" } | Measure-Object -Property durationMs -Sum).Sum)
$throughput = if ($admissionDurationMs -gt 0 -and $accepted -gt 0) {
    [math]::Round($accepted / ($admissionDurationMs / 1000.0), 3)
}
else { "not-run" }
$percentileSummary = if ($script:LatencySamplesSeen -lt $Iterations) {
    "unavailable (fewer than requested iteration budget $Iterations admission latency samples)"
}
else {
    "$(Get-Percentile ([double[]]$script:LatencySamplesMs) 50) / $(Get-Percentile ([double[]]$script:LatencySamplesMs) 95) / $(Get-Percentile ([double[]]$script:LatencySamplesMs) 99)"
}
$criterionMedian = if ($script:CriterionMediansSeen -eq 0) {
    "unavailable"
}
else {
    "$(($script:CriterionMediansMs | ForEach-Object { [math]::Round([double]$_, 3) }) -join ', ') ms (one median per benchmark; confidence intervals remain in command output)"
}
$robotSimulationSummary = "unavailable"
if ($script:RobotSimulationMetricCount -eq 1) {
    $metric = $script:RobotSimulationMetric
    $robotSimulationSummary = "commands=$($metric.commands) applied=$($metric.applied) rejected=$($metric.rejected) timeouts=$($metric.timeouts) normal_peak=$($metric.normal_peak) safety_peak=$($metric.safety_peak) physical_calls=$($metric.physical_calls) latency_samples=$($metric.latency_samples) simulation_host_latency_p50_ms=$($metric.latency_p50) simulation_host_latency_p95_ms=$($metric.latency_p95) simulation_host_latency_p99_ms=$($metric.latency_p99) unexpected_errors=$($metric.unexpected_errors) permit_leaks=$($metric.permit_leaks) safety_starvation=$($metric.safety_starvation)"
}

# A stress run is evidence only when it reports actual admission samples. Do
# not turn aggregate test timings into synthetic request percentiles.
if (-not $repositoryStable) {
    $status = "FAIL"
    Add-BoundedOutput -Line "ERROR: repository HEAD, dirty state, or lockfile hash changed during the run"
}
if ($runConcurrency) {
    if ($script:AdmissionMetricsSeen -eq 0) {
        $status = "FAIL"
        Add-BoundedOutput -Line "ERROR: admission stress did not emit admission_metrics"
    }
    if ($script:LatencySamplesSeen -lt $Iterations) {
        $status = "FAIL"
        Add-BoundedOutput -Line "ERROR: admission stress emitted $($script:LatencySamplesSeen) admission samples, fewer than requested iteration budget $Iterations; request percentiles are unavailable"
    }
    if ($peakConcurrency -gt $ConcurrencyLevel) {
        $status = "FAIL"
        Add-BoundedOutput -Line "ERROR: observed peak concurrency $peakConcurrency exceeded requested limit $ConcurrencyLevel"
    }
}
if ($runRobotSimulation) {
    if ($script:RobotSimulationMetricCount -ne 1) {
        $status = "FAIL"
        Add-BoundedOutput -Line "ERROR: robot simulation must emit exactly one robot_simulation_metrics line; observed $($script:RobotSimulationMetricCount)"
    }
    if ($script:RobotSimulationMalformedCount -gt 0) {
        $status = "FAIL"
        Add-BoundedOutput -Line "ERROR: robot simulation emitted $($script:RobotSimulationMalformedCount) malformed robot_simulation_metrics line(s)"
    }
    if ($script:RobotSimulationMetricCount -eq 1) {
        $metric = $script:RobotSimulationMetric
        if ($metric.iterations -ne $Iterations -or $metric.concurrency -ne $ConcurrencyLevel) {
            $status = "FAIL"
            Add-BoundedOutput -Line "ERROR: robot simulation reported iterations=$($metric.iterations), concurrency=$($metric.concurrency); expected iterations=$Iterations, concurrency=$ConcurrencyLevel"
        }
        if ($metric.commands -le 0 -or $metric.latency_samples -lt $Iterations) {
            $status = "FAIL"
            Add-BoundedOutput -Line "ERROR: robot simulation did not report at least $Iterations real latency samples and one command"
        }
        if ($metric.commands -ne ($metric.applied + $metric.rejected + $metric.timeouts)) {
            $status = "FAIL"
            Add-BoundedOutput -Line "ERROR: robot simulation command outcomes do not account for every command"
        }
        if ($metric.normal_peak -gt $ConcurrencyLevel -or $metric.safety_peak -gt 1) {
            $status = "FAIL"
            Add-BoundedOutput -Line "ERROR: robot simulation peak capacity exceeded requested/fixed limit"
        }
        if ($metric.physical_calls -gt $metric.commands -or $metric.unexpected_errors -ne 0 -or $metric.permit_leaks -ne 0 -or $metric.safety_starvation -ne 0) {
            $status = "FAIL"
            Add-BoundedOutput -Line "ERROR: robot simulation reported unexpected errors, permit leak, or safety starvation"
        }
        if ($metric.latency_p50 -lt 0 -or $metric.latency_p50 -gt $metric.latency_p95 -or $metric.latency_p95 -gt $metric.latency_p99) {
            $status = "FAIL"
            Add-BoundedOutput -Line "ERROR: robot simulation latency percentiles are invalid"
        }
    }
}
$commandLines = if ($script:CommandRecords.Count -eq 0) {
    @("- not-run")
}
else {
    @($script:CommandRecords | ForEach-Object {
            "- $($_.command): exit=$($_.exitCode), duration_ms=$($_.durationMs)"
        })
}
$report = @(
    "# 压力测试报告",
    "",
    "---",
    "schemaVersion: 2",
    "completed: true",
    "repositoryStable: $repositoryStable",
    "---",
    "",
    "- run id: $runId",
    "- 时间 (UTC): $($runStartedUtc.ToString('o'))",
    "- initial HEAD: $initialHead",
    "- final HEAD: $head",
    "- initial dirty: $($initialDirty.Count -gt 0)",
    "- initial dirty entries: $($initialDirty.Count)",
    "- final dirty: $($dirty.Count -gt 0)",
    "- final dirty entries: $($dirty.Count)",
    "- repository inputs stable: $repositoryStable",
    "- initial Cargo.lock SHA-256: $initialCargoLockHash",
    "- final Cargo.lock SHA-256: $lockHash",
    "- initial GUI package-lock.json SHA-256: $initialGuiLockHash",
    "- final GUI package-lock.json SHA-256: $guiLockHash",
    "- external Cargo target directory: $cargoTargetDir",
    "- status: $status",
    "- iterations/sample-size: $Iterations",
    "- requested concurrency: $ConcurrencyLevel",
    "- robot simulation requested: $runRobotSimulation",
    "- observed admission samples: $script:LatencySamplesSeen",
    "- observed peak concurrency: $peakConcurrency",
    "- observed outstanding peak: $peakOutstanding",
    "- observed token batch peak bytes: $peakTokenBatch",
    "- observed Busy count: $busyCount",
    "- admission throughput (accepted runs/sec): $throughput",
    "- admission p50/p95/p99 (ms): $percentileSummary",
    "- Criterion median (ms): $criterionMedian",
    "- robot simulation metrics (host-only; not HIL stop timing): $robotSimulationSummary",
    "- captured output chars: $script:CapturedOutputChars (limit: $script:OutputCharLimit)",
    "- dropped output lines: $script:DroppedOutputLines",
    "",
    "## Command exit codes",
    ""
)
$report += $commandLines
$report += ""
$report += "## Commands and output"
$report += '```text'
$report += $script:RunOutput.ToString()
$report += if ($script:DroppedOutputLines -gt 0) {
    "(output truncated after $script:OutputCharLimit characters; dropped lines: $script:DroppedOutputLines)"
} else {
    "(output capture complete; capture limit: $script:OutputCharLimit characters)"
}
$report += '```'
$reportPath = Join-Path $evidenceDir ("stress-test-{0}.md" -f $runId)
$reportTempPath = Join-Path $evidenceDir (".stress-test-{0}.{1}.tmp" -f $runId, [Guid]::NewGuid().ToString("N"))
$reportCommitted = $false
try {
    Assert-EvidenceCapacity -Root $evidenceDir
    if (Test-Path -LiteralPath $reportPath) {
        throw "Refusing to overwrite an existing stress evidence report: $reportPath"
    }
    [System.IO.File]::WriteAllText(
        $reportTempPath,
        ($report -join [Environment]::NewLine),
        [System.Text.UTF8Encoding]::new($false)
    )
    Assert-EvidenceCapacity -Root $evidenceDir
    [System.IO.File]::Move($reportTempPath, $reportPath)
    $reportCommitted = $true
    Assert-EvidenceCapacity -Root $evidenceDir
}
catch {
    $reportWriteError = $_
    if (Test-Path -LiteralPath $reportTempPath) {
        Remove-Item -LiteralPath $reportTempPath -Force -ErrorAction SilentlyContinue
    }
    if ($reportCommitted -and (Test-Path -LiteralPath $reportPath)) {
        Remove-Item -LiteralPath $reportPath -Force -ErrorAction SilentlyContinue
    }
    if ($reportCommitted -and (Test-Path -LiteralPath $reportPath)) {
        throw "Stress report write failed and generated final evidence could not be removed: $reportPath. Original error: $($reportWriteError.Exception.Message)"
    }
    throw $reportWriteError
}
Write-Host "Stress report: $reportPath"
if ($status -ne "PASS") { exit 1 }
