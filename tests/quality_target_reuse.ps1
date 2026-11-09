$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$repoRoot = Split-Path -Parent $PSScriptRoot
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $repoRoot "scripts/quality-check.ps1"), [ref]$tokens, [ref]$parseErrors
)
if ($parseErrors.Count) { throw "Quality script does not parse: $parseErrors" }
foreach ($name in @("Get-CargoTargetBytes", "Assert-CargoTargetBudget", "Read-CargoTargetMarker", "Assert-CargoTargetMarkerOwner", "Assert-CargoTargetRunMarker", "Remove-OwnedCargoTarget", "Initialize-OwnedCargoTarget")) {
    $definition = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
    if ($null -eq $definition) { throw "Missing quality function: $name" }
    Invoke-Expression $definition.Extent.Text
}
$script:CargoTargetMarkerName = ".fsq-claw-cargo-target-owner.json"

$budgetChecks = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq "Assert-CargoTargetBudget" }, $true))
$stepCalls = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq "Invoke-Step" }, $true))
if ($budgetChecks.Count -ne 2 -or $stepCalls.Count -ne 1 -or
    $budgetChecks[0].Extent.StartOffset -ge $stepCalls[0].Extent.StartOffset -or
    $budgetChecks[1].Extent.StartOffset -le $stepCalls[0].Extent.StartOffset) {
    throw "Cargo target must be checked before and after the quality steps"
}
$cleanupBlocks = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.TryStatementAst] -and
    $null -ne $node.Finally -and $node.Finally.Extent.Text -match "Remove-OwnedCargoTarget" }, $true))
if ($cleanupBlocks.Count -ne 1) { throw "Missing Cargo target cleanup block" }
$cleanupText = $cleanupBlocks[0].Finally.Extent.Text
$cleanupFinally = [scriptblock]::Create($cleanupText.Substring(1, $cleanupText.Length - 2))

function Assert-Rejected([scriptblock]$Action, [string]$MessagePattern = "") {
    $failure = $null
    try { & $Action | Out-Null } catch { $failure = $_.Exception.Message }
    if ($null -eq $failure) { throw "Unsafe cache operation was accepted" }
    if ($MessagePattern -and $failure -notmatch $MessagePattern) { throw "Unexpected rejection: $failure" }
}

function Remove-FixtureLink([string]$Link, [string]$Destination, [string]$Fixture) {
    if (-not (Test-Path -LiteralPath $Link)) { return }
    $prefix = [IO.Path]::GetFullPath($Fixture).TrimEnd([IO.Path]::DirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    $resolvedLink = [IO.Path]::GetFullPath($Link)
    $resolvedDestination = [IO.Path]::GetFullPath($Destination)
    $linkItem = Get-Item -LiteralPath $resolvedLink -Force -ErrorAction Stop
    $linkTarget = [string]$linkItem.LinkTarget
    if (-not $resolvedLink.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -or
        -not $resolvedDestination.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -or
        -not ($linkItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        -not [IO.Path]::IsPathFullyQualified($linkTarget) -or
        -not [string]::Equals([IO.Path]::GetFullPath($linkTarget), $resolvedDestination, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing unsafe fixture link cleanup"
    }
    Remove-Item -LiteralPath $resolvedLink -Force -ErrorAction Stop
}

$temporaryRoot = [IO.Path]::GetFullPath((Join-Path $repoRoot ".tmp"))
New-Item -ItemType Directory -Path $temporaryRoot -Force | Out-Null
if ((Get-Item -LiteralPath $temporaryRoot).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked temporary root refused" }
$fixtureRoot = Join-Path $temporaryRoot ("quality-target-reuse-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $fixtureRoot | Out-Null
$target = Join-Path $fixtureRoot "cache"
$link = Join-Path $target "linked-directory"
$linkDestination = Join-Path $fixtureRoot "link-destination"
try {
    $arguments = @{ TargetPath = $target; RepositoryRoot = $fixtureRoot; TaskId = "cache-reuse-test"; InitialHead = ("a" * 40); CargoLockHash = ("b" * 64) }
    $first = Initialize-OwnedCargoTarget @arguments
    $sentinel = Join-Path $target "cached-dependency"
    [IO.File]::WriteAllText($sentinel, "preserve compiled dependencies")
    $markerBefore = (Get-FileHash -LiteralPath $first.MarkerPath).Hash
    $createdBefore = (Read-CargoTargetMarker $target).createdUtc
    $arguments.InitialHead = "c" * 40
    $arguments.CargoLockHash = "d" * 64
    Assert-Rejected { Initialize-OwnedCargoTarget @arguments }
    if ((Get-FileHash -LiteralPath $first.MarkerPath).Hash -cne $markerBefore) { throw "Rejected handoff changed marker" }
    $reused = Initialize-OwnedCargoTarget @arguments -Reuse
    $marker = Read-CargoTargetMarker $target
    if ($marker.initialHead -cne $arguments.InitialHead -or $marker.cargoLockSha256 -cne $arguments.CargoLockHash -or $marker.createdUtc -cne $createdBefore) { throw "Cache marker did not preserve ownership and refresh inputs" }
    if ($reused.PreviousMarker.cargoLockSha256 -cne ("b" * 64) -or [IO.File]::ReadAllText($sentinel) -cne "preserve compiled dependencies") { throw "Cache or previous-input evidence was lost" }
    $updatedHash = (Get-FileHash -LiteralPath $first.MarkerPath).Hash
    $arguments.RepositoryRoot = $repoRoot
    Assert-Rejected { Initialize-OwnedCargoTarget @arguments -Reuse }
    $arguments.RepositoryRoot = $fixtureRoot
    $arguments.TaskId = "other-task"
    Assert-Rejected { Initialize-OwnedCargoTarget @arguments -Reuse }
    $arguments.TaskId = "cache-reuse-test"
    Assert-Rejected { Initialize-OwnedCargoTarget @arguments -Reuse -Cleanup }
    $arguments.InitialHead = "invalid"
    Assert-Rejected { Initialize-OwnedCargoTarget @arguments -Reuse }
    if ((Get-FileHash -LiteralPath $first.MarkerPath).Hash -cne $updatedHash -or -not (Test-Path -LiteralPath $sentinel)) { throw "Rejected handoff modified the cache" }
    $arguments.TargetPath = Join-Path $fixtureRoot "unowned"
    New-Item -ItemType Directory -Path $arguments.TargetPath | Out-Null
    Assert-Rejected { Initialize-OwnedCargoTarget @arguments -Reuse }

    $nested = Join-Path $target "nested"
    New-Item -ItemType Directory -Path $nested | Out-Null
    [IO.File]::WriteAllBytes((Join-Path $nested "artifact"), [byte[]](1, 2, 3, 4, 5))
    $initialBytes = Get-CargoTargetBytes -TargetPath $target
    $expectedBytes = (Get-Item -LiteralPath $first.MarkerPath -Force).Length + (Get-Item -LiteralPath $sentinel).Length + 5
    if ($initialBytes -ne $expectedBytes) { throw "Cargo target logical bytes were measured incorrectly" }
    Assert-CargoTargetBudget -Bytes $initialBytes -BudgetBytes $initialBytes
    Assert-Rejected { Assert-CargoTargetBudget -Bytes $initialBytes -BudgetBytes ($initialBytes - 1) }
    [IO.File]::WriteAllBytes((Join-Path $nested "growth"), [byte[]](1))
    $finalBytes = Get-CargoTargetBytes -TargetPath $target
    if ($finalBytes -ne ($initialBytes + 1)) { throw "Cargo target growth was not measured" }
    Assert-Rejected { Assert-CargoTargetBudget -Bytes $finalBytes -BudgetBytes $initialBytes }
    Assert-Rejected { Get-CargoTargetBytes -TargetPath (Join-Path $fixtureRoot "missing") }
    Assert-Rejected { Get-CargoTargetBytes -TargetPath $sentinel }

    New-Item -ItemType Directory -Path $linkDestination | Out-Null
    $linkType = if ($IsWindows) { "Junction" } else { "SymbolicLink" }
    New-Item -ItemType $linkType -Path $link -Target $linkDestination | Out-Null
    Assert-Rejected { Get-CargoTargetBytes -TargetPath $target } "contains a reparse point"
    Assert-Rejected { Get-CargoTargetBytes -TargetPath $link } "non-reparse directory"
    Remove-FixtureLink -Link $link -Destination $linkDestination -Fixture $fixtureRoot

    $script:EvidenceTempPaths = @()
    $previousCargoTargetDir = $env:CARGO_TARGET_DIR
    $CleanupCargoTarget = $true
    $cargoTargetDir = $target
    $repositoryRoot = $fixtureRoot
    $cargoTargetOwnership = $reused
    $script:CargoTargetTaskId = "cache-reuse-test"
    $cargoTargetBudgetCheckFailed = $true
    & $cleanupFinally
    if (-not (Test-Path -LiteralPath $sentinel)) { throw "Failed size check removed the cache" }
    $cargoTargetBudgetCheckFailed = $false
    $script:CargoTargetTaskId = "wrong-owner"
    Assert-Rejected { & $cleanupFinally }
    if (-not (Test-Path -LiteralPath $sentinel)) { throw "Rejected cleanup removed the cache" }
    $script:CargoTargetTaskId = "cache-reuse-test"
    & $cleanupFinally
    if (Test-Path -LiteralPath $target) { throw "Explicit cleanup did not remove the owned fixture" }
    Write-Output "Cargo cache reuse and size contracts passed."
}
finally {
    $resolvedFixture = [IO.Path]::GetFullPath($fixtureRoot)
    if (-not $resolvedFixture.StartsWith($temporaryRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        (Get-Item -LiteralPath $resolvedFixture).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing unsafe fixture cleanup" }
    Remove-FixtureLink -Link $link -Destination $linkDestination -Fixture $resolvedFixture
    Remove-Item -LiteralPath $resolvedFixture -Recurse -Force
}
