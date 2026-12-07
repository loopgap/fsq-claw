param(
    [Parameter(Mandatory)][string]$Root,
    [Parameter(Mandatory)][string]$EvidenceDirectory,
    [Parameter(Mandatory)][string]$Prefix
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$Root = [IO.Path]::GetFullPath($Root).TrimEnd([IO.Path]::DirectorySeparatorChar)
function Resolve-Input([string]$Value) {
    $path = [IO.Path]::GetFullPath($(if ([IO.Path]::IsPathRooted($Value)) { $Value } else { Join-Path $Root $Value }))
    if (-not $path.StartsWith($Root + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Proof input is outside the repository'
    }
    return $path
}
function Read-Json([string]$Path) { Get-Content -LiteralPath $Path -Raw -Encoding utf8 | ConvertFrom-Json }
function Get-Sha([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
if ($Prefix -notmatch '^[a-z0-9][a-z0-9-]{0,100}$') { throw 'Invalid receipt prefix' }
$directory = Resolve-Input $EvidenceDirectory
$outerPath = Join-Path $directory ($Prefix + '-result.json')
$outer = Read-Json $outerPath
$contract = Read-Json (Join-Path $directory ($Prefix + '-contract.json'))
$beforePath = Join-Path $directory ($Prefix + '-source-before.json')
$before = Read-Json $beforePath
$stdout = Join-Path $directory ($Prefix + '.stdout')
$stderr = Join-Path $directory ($Prefix + '.stderr')
if (-not $outer.sourceStable -or $outer.stopReason -or -not $outer.post.withinBudget -or
    -not $outer.registeredCommandActuallyStarted -or $outer.result -notin @('Pass', 'Fail') -or
    ($outer.result -eq 'Pass') -ne ($outer.exitCode -eq 0) -or
    $contract.captureMode -cne 'merged-at-process' -or
    @($outer.registration.command).Count -lt 2 -or
    $outer.registration.command[0] -cne 'cargo' -or $outer.registration.command[1] -cne 'test') {
    throw 'Direct Cargo proof requires stable terminal execution and a real merged process log'
}
if ((Get-Sha $beforePath) -cne $contract.sourceBeforeSha256 -or
    (Get-Sha $beforePath) -cne (Get-Sha (Join-Path $directory ($Prefix + '-source-after.json'))) -or
    (Get-Sha $stdout) -cne $outer.stdoutSha256 -or (Get-Sha $stderr) -cne $outer.stderrSha256 -or
    (Get-Item -LiteralPath $stderr).Length -ne 0) { throw 'Direct Cargo proof input hash changed' }
$parserName = 'scripts/quality-contracts.psm1'
$registryName = 'scripts/quality-gates.json'
$plannerName = 'scripts/quality-plan.py'
$helperName = 'scripts/mainline-test-evidence.ps1'
foreach ($name in @($parserName, $helperName, 'scripts/mainline-run.py')) {
    if ((Get-Sha (Resolve-Input $name)) -cne $before.sources.$name) { throw "Proof source changed: $name" }
}
Import-Module (Resolve-Input $parserName) -Force -DisableNameChecking
$running = [int64]0
$executed = [int64]0
$summaries = [Collections.Generic.List[string]]::new()
foreach ($line in [IO.File]::ReadLines($stdout)) {
    Update-TestExecutionEvidence -Line $line -Format Cargo -RunningTests ([ref]$running) -ExecutedTests ([ref]$executed)
    if ($line.Trim() -match '^test result:\s+(?:ok|FAILED)\.\s+\d+\s+passed;\s+\d+\s+failed;') { $summaries.Add($line.Trim()) }
}
$outerSha = Get-Sha $outerPath
$logName = [IO.Path]::GetRelativePath($Root, $stdout).Replace('\', '/')
$proof = [ordered]@{
    schemaVersion = 1
    name = $outer.registration.name
    command = @($outer.registration.command)
    parser = 'scripts/quality-contracts.psm1:Update-TestExecutionEvidence'
    parserSha256 = $before.sources.$parserName
    helperSha256 = $before.sources.$helperName
    outerResultSha256 = $outerSha
    stdoutSha256 = $outer.stdoutSha256
    stderrSha256 = $outer.stderrSha256
    captureMode = 'merged-at-process'
    logPath = $logName
    logSha256 = $outer.stdoutSha256
    runningTests = $running
    executedTests = $executed
    completeParentSummaries = $summaries.Count
    testSummaries = @($summaries)
    passed = ($outer.result -eq 'Pass' -and $outer.exitCode -eq 0 -and $running -gt 0 -and $executed -gt 0 -and $summaries.Count -gt 0)
    scope = 'Original Cargo global nonzero-execution parser on a terminal merged FD log. Global tallies may include child summaries; workspace attribution uses the original section parser. No product command rerun.'
}
if ($outer.registration.name -ceq 'test-workspace') {
    foreach ($name in @($registryName, $plannerName)) {
        if ((Get-Sha (Resolve-Input $name)) -cne $before.sources.$name) {
            throw "Proof source changed: $name"
        }
    }
    $catalog = Read-Json (Resolve-Input $registryName)
    if ($catalog.schemaVersion -ne 1 -or -not @($catalog.steps).Count) { throw 'Invalid quality catalog' }
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $rows = @(foreach ($entry in $catalog.steps) {
        if (-not $entry.PSObject.Properties['attribution']) { continue }
        $spec = $entry.attribution
        if ($spec.SourceGate -cne 'test-workspace') { continue }
        if ([string]::IsNullOrWhiteSpace($entry.name) -or -not $names.Add($entry.name)) {
            throw 'Workspace attribution names must be nonempty and unique'
        }
        $section = Get-TestSectionEvidence -LogPath $stdout -SectionKind $spec.SectionKind `
            -SectionBin $spec.SectionBin -Filter $spec.Filter -RequiredTests $spec.RequiredTests
        [ordered]@{ name = $entry.name; spec = $spec; section = $section }
    })
    if (-not $rows.Count) { throw 'Quality catalog has no workspace attribution' }
    $proof.workspaceAttribution = [ordered]@{
        sourceGate = 'test-workspace'; registrySource = $registryName
        registrySha256 = $before.sources.$registryName
        plannerSource = $plannerName; plannerSha256 = $before.sources.$plannerName
        runIdentity = $outerSha
        logPath = $logName; logSha256 = $outer.stdoutSha256; rows = $rows
    }
}
$proof | ConvertTo-Json -Depth 20 -Compress
