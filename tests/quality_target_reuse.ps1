$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$repoRoot = Split-Path -Parent $PSScriptRoot
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $repoRoot "scripts/quality-check.ps1"), [ref]$tokens, [ref]$parseErrors
)
if ($parseErrors.Count) { throw "Quality script does not parse: $parseErrors" }
foreach ($name in @("Read-CargoTargetMarker", "Assert-CargoTargetMarkerOwner", "Assert-CargoTargetRunMarker", "Remove-OwnedCargoTarget", "Initialize-OwnedCargoTarget", "Get-StepLogPath")) {
    $definition = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
    if ($null -eq $definition) { throw "Missing quality function: $name" }
    Invoke-Expression $definition.Extent.Text
}
$script:CargoTargetMarkerName = ".fsq-claw-cargo-target-owner.json"
Import-Module (Join-Path $repoRoot 'scripts/quality-contracts.psm1') -Force

$budgetChecks = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq "Assert-CargoTargetBudget" }, $true))
$stepCalls = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq "Invoke-Step" }, $true))
if ($budgetChecks.Count -ne 2 -or $stepCalls.Count -ne 1 -or
    $budgetChecks[0].Extent.StartOffset -ge $stepCalls[0].Extent.StartOffset -or
    $budgetChecks[1].Extent.StartOffset -le $stepCalls[0].Extent.StartOffset) {
    throw "Cargo target must be checked before and after the quality steps"
}
$finalBudgetStart = @($ast.FindAll({ param($node)
    $node -is [Management.Automation.Language.AssignmentStatementAst] -and
    $node.Left.Extent.Text -eq '$cargoTargetBudgetCheckFailed' -and
    $node.Extent.StartOffset -gt $stepCalls[0].Extent.StartOffset
}, $true))[0].Extent.StartOffset
$reportStart = @($ast.FindAll({ param($node)
    $node -is [Management.Automation.Language.AssignmentStatementAst] -and
    $node.Left.Extent.Text -eq '$generatedUtc' -and
    $node.Extent.StartOffset -gt $finalBudgetStart
}, $true))[0].Extent.StartOffset
$finalBudgetBlock = [scriptblock]::Create($ast.Extent.Text.Substring($finalBudgetStart, $reportStart - $finalBudgetStart))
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
if ((Get-Item -LiteralPath $temporaryRoot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked temporary root refused" }
$fixtureRoot = Join-Path $temporaryRoot ("quality-target-reuse-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $fixtureRoot | Out-Null
$target = Join-Path $fixtureRoot "cache"
$link = Join-Path $target "linked-directory"
$linkDestination = Join-Path $fixtureRoot "link-destination"
try {
    $cacheRepository = Join-Path $fixtureRoot 'repository'
    [IO.Directory]::CreateDirectory($cacheRepository) | Out-Null
    $verificationCache = Join-Path $fixtureRoot 'verification-cache'
    $defaultCache = Resolve-VerificationCacheRoot -RepositoryRoot $cacheRepository -RequestedPath ''
    if ($defaultCache -cne ($cacheRepository + '-build-cache')) { throw 'Default verification cache is not the repository sibling' }
    foreach ($invalid in @('relative-cache', $cacheRepository, (Join-Path $cacheRepository 'cache'), ($verificationCache + "`ninvalid"))) {
        Assert-Rejected { Resolve-VerificationCacheRoot -RepositoryRoot $cacheRepository -RequestedPath $invalid }
    }
    $null = Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $verificationCache
    $ownerMarker = Join-Path $verificationCache '.fsq-claw-verification-cache-owner'
    $ownerBefore = [IO.File]::ReadAllText($ownerMarker)
    $null = Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $verificationCache
    if ([IO.File]::ReadAllText($ownerMarker) -cne $ownerBefore) { throw 'Reusing verification cache changed its owner' }
    [IO.File]::WriteAllBytes((Join-Path $verificationCache 'cargo/download'), [byte[]](1))
    [IO.File]::WriteAllBytes((Join-Path $verificationCache 'target/compiled'), [byte[]](2, 3))
    if ((Assert-VerificationCacheBudget $verificationCache) -ne ((Get-Item -LiteralPath $ownerMarker -Force).Length + 3)) { throw 'Joint cache accounting lost a class or counted one twice' }
    Assert-Rejected { Initialize-VerificationCache -RepositoryRoot (Join-Path $fixtureRoot 'other-repository') -CacheRoot $verificationCache }
    if ([IO.File]::ReadAllText($ownerMarker) -cne $ownerBefore) { throw 'Rejected owner handoff changed the marker' }
    $unownedCache = Join-Path $fixtureRoot 'unowned-verification-cache'
    [IO.Directory]::CreateDirectory($unownedCache) | Out-Null
    [IO.File]::WriteAllText((Join-Path $unownedCache 'sentinel'), 'preserve')
    Assert-Rejected { Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $unownedCache }
    $legacyCache = Join-Path $cacheRepository '.tmp/container-target'
    [IO.Directory]::CreateDirectory($legacyCache) | Out-Null
    Assert-Rejected { Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $verificationCache } 'Legacy verification cache'
    Remove-Item -LiteralPath $legacyCache
    $migrationMarker = Join-Path $verificationCache '.fsq-claw-verification-cache-migrating'
    [IO.File]::WriteAllText($migrationMarker, '{}')
    Assert-Rejected { Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $verificationCache } 'migration is incomplete'
    Remove-Item -LiteralPath $migrationMarker -Force

    $nativeControl = Join-Path $fixtureRoot 'native-control'
    $null = Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $nativeControl
    Remove-Item -LiteralPath (Join-Path $nativeControl 'cargo'), (Join-Path $nativeControl 'target')
    $nativeDescriptor = Join-Path $nativeControl '.fsq-claw-verification-cache-volume'
    $nativeRepoOwner = ConvertTo-VerificationOwnerPath $cacheRepository
    $nativeRootOwner = ConvertTo-VerificationOwnerPath $nativeControl
    [IO.File]::WriteAllText($nativeDescriptor, "fsq-claw-verification-volume-v1`n$nativeRepoOwner`n$nativeRootOwner`nfixture-native-cache`n")
    $nativeOwnerBefore = [IO.File]::ReadAllText((Join-Path $nativeControl '.fsq-claw-verification-cache-owner'))
    $null = Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $nativeControl
    if ((Test-Path -LiteralPath (Join-Path $nativeControl 'cargo')) -or (Test-Path -LiteralPath (Join-Path $nativeControl 'target'))) {
        throw 'Native cache registration silently recreated the old bind cache'
    }
    $nativeDocker = Join-Path $fixtureRoot 'native-docker.ps1'
    [IO.File]::WriteAllText($nativeDocker, @'
if ($args[0] -cne 'volume' -or $args[1] -cne 'inspect') { throw 'Unexpected Docker mutation' }
$global:cacheProbeCalls++
$global:LASTEXITCODE = $global:cacheProbeExit
$global:cacheProbeLines
'@)
    $global:cacheProbeCalls = 0
    $global:cacheProbeExit = 0
    $global:cacheProbeLines = @('local', '1', $nativeRepoOwner, $nativeRootOwner)
    try {
        $nativeMounts = @(Get-VerificationCacheMounts -RepositoryRoot $cacheRepository -CacheRoot $nativeControl -DockerCommand $nativeDocker)
        foreach ($mount in @('type=volume,source=fixture-native-cache,target=/verify-cache,readonly,volume-nocopy',
                             'type=volume,source=fixture-native-cache,target=/cargo,volume-subpath=cargo,volume-nocopy',
                             'type=volume,source=fixture-native-cache,target=/target,volume-subpath=target,volume-nocopy',
                             'CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control')) {
            if ($nativeMounts -cnotcontains $mount) { throw "Native cache mount missing: $mount" }
        }
        $global:cacheProbeExit = 1
        Assert-Rejected { Get-VerificationCacheMounts -RepositoryRoot $cacheRepository -CacheRoot $nativeControl -DockerCommand $nativeDocker } 'missing or has a different owner'
        $global:cacheProbeExit = 0
        $global:cacheProbeLines[2] = 'foreign-repository'
        Assert-Rejected { Get-VerificationCacheMounts -RepositoryRoot $cacheRepository -CacheRoot $nativeControl -DockerCommand $nativeDocker } 'missing or has a different owner'
        Assert-Rejected { Initialize-VerificationCache -RepositoryRoot (Join-Path $fixtureRoot 'foreign-repository') -CacheRoot $nativeControl } 'ownership does not match'
        if ([IO.File]::ReadAllText((Join-Path $nativeControl '.fsq-claw-verification-cache-owner')) -cne $nativeOwnerBefore -or
            (Test-Path -LiteralPath (Join-Path $nativeControl 'target'))) { throw 'Rejected native cache changed its source' }
    } finally {
        Remove-Variable cacheProbeCalls, cacheProbeExit, cacheProbeLines -Scope Global -ErrorAction SilentlyContinue
    }
    $registrationBefore = [IO.File]::ReadAllText($nativeDescriptor)
    $nativeJournal = Join-Path $nativeControl '.fsq-claw-verification-cache-migration.jsonl'
    [IO.File]::WriteAllText($nativeJournal, '')
    Remove-Item -LiteralPath $nativeDescriptor -Force
    Assert-Rejected { Initialize-VerificationCache -RepositoryRoot $cacheRepository -CacheRoot $nativeControl } 'registration is missing'
    if ((Test-Path -LiteralPath (Join-Path $nativeControl 'cargo')) -or (Test-Path -LiteralPath (Join-Path $nativeControl 'target'))) {
        throw 'Missing registration started a duplicate bind cache'
    }
    [IO.File]::WriteAllText($nativeDescriptor, $registrationBefore)
    Remove-Item -LiteralPath $nativeJournal -Force

    $nativeData = Join-Path $fixtureRoot 'native-data'
    [IO.Directory]::CreateDirectory($nativeData) | Out-Null
    [IO.File]::WriteAllText((Join-Path $nativeData '.fsq-claw-verification-cache-owner'), $nativeOwnerBefore)
    [IO.File]::WriteAllBytes((Join-Path $nativeData 'artifact'), [byte[]](1, 2, 3))
    $savedNativeVerify, $savedNativeRoot, $savedNativeControl = $env:CLAW_VERIFY, $env:CLAW_VERIFY_CACHE_ROOT, $env:CLAW_VERIFY_CACHE_CONTROL
    try {
        $env:CLAW_VERIFY = '1'
        $env:CLAW_VERIFY_CACHE_ROOT = $nativeData
        $env:CLAW_VERIFY_CACHE_CONTROL = $nativeControl
        $expectedNativeBytes = (Get-CargoTargetBytes $nativeData) + (Get-CargoTargetBytes $nativeControl)
        if ((Assert-VerificationCacheBudget $nativeData) -ne $expectedNativeBytes) { throw 'Native and control cache bytes were not counted exactly once' }
        [IO.File]::WriteAllText((Join-Path $nativeData '.fsq-claw-verification-cache-owner'), 'foreign-owner')
        Assert-Rejected { Assert-VerificationCacheBudget $nativeData } 'owner differs'
    } finally {
        $env:CLAW_VERIFY, $env:CLAW_VERIFY_CACHE_ROOT, $env:CLAW_VERIFY_CACHE_CONTROL = $savedNativeVerify, $savedNativeRoot, $savedNativeControl
    }

    $bashCommand = if ($IsWindows) {
        Join-Path (Split-Path -Parent (Split-Path -Parent (Get-Command git).Source)) 'bin/bash.exe'
    } else { (Get-Command bash).Source }
    if (-not (Test-Path -LiteralPath $bashCommand)) { throw 'bash is required for the L0 cache contract' }
    $gateDirectory = Join-Path $cacheRepository 'scripts'
    [IO.Directory]::CreateDirectory($gateDirectory) | Out-Null
    Copy-Item -LiteralPath (Join-Path $repoRoot 'scripts/gate.sh') -Destination $gateDirectory
    Copy-Item -LiteralPath (Join-Path $repoRoot 'scripts/quality-check.ps1') -Destination $gateDirectory
    Copy-Item -LiteralPath (Join-Path $repoRoot 'Cargo.lock') -Destination $cacheRepository
    $gateScript = Join-Path $gateDirectory 'gate.sh'
    $capturedArguments = Join-Path $fixtureRoot 'docker-argv.txt'
    $savedCacheRoot = $env:CLAW_VERIFY_CACHE_ROOT
    $savedVerify = $env:CLAW_VERIFY
    $savedCapture = $env:CLAW_VERIFY_ARGV_LOG
    try {
        $env:CLAW_VERIFY_CACHE_ROOT = $verificationCache
        $env:CLAW_VERIFY = ''
        $env:CLAW_VERIFY_ARGV_LOG = $capturedArguments
        $bashFixture = 'docker() { if [ "$1" = version ]; then return 0; fi; printf "%s\n" "$@" > "$CLAW_VERIFY_ARGV_LOG"; }; export -f docker; bash "$1" -Image fixture-alternate -Stage hygiene -PlanOnly'
        & $bashCommand --noprofile --norc -c $bashFixture -- $gateScript
        if ($LASTEXITCODE -ne 0) { throw 'L0 gate rejected the cache initialized by PowerShell' }
        $l0Arguments = @([IO.File]::ReadAllLines($capturedArguments))
        $l0Cache = ConvertTo-VerificationOwnerPath $verificationCache
        foreach ($argument in @("${l0Cache}:/verify-cache:ro", "${l0Cache}/cargo:/cargo", "${l0Cache}/target:/target", 'CLAW_VERIFY_CACHE_ROOT=/verify-cache', 'CLAW_VERIFY_IMAGE=fixture-alternate')) {
            if ($l0Arguments -cnotcontains $argument) { throw "L0 cache/image contract drifted: $argument" }
        }
        $invalidL0 = Join-Path $cacheRepository 'refused-cache'
        $env:CLAW_VERIFY_CACHE_ROOT = $invalidL0
        Remove-Item -LiteralPath $capturedArguments
        & $bashCommand --noprofile --norc -c $bashFixture -- $gateScript
        if ($LASTEXITCODE -ne 2 -or (Test-Path -LiteralPath $capturedArguments) -or (Test-Path -LiteralPath $invalidL0)) { throw 'L0 used or created an in-repository cache' }
        $env:CLAW_VERIFY_CACHE_ROOT = $nativeControl
        $env:CLAW_VERIFY_TEST_VOLUME_OWNER = "local`n1`n$nativeRepoOwner`n$nativeRootOwner"
        $nativeBashFixture = 'docker() { if [ "$1" = version ]; then return 0; fi; if [ "$1" = volume ] && [ "$2" = inspect ]; then printf "%s\n" "$CLAW_VERIFY_TEST_VOLUME_OWNER"; return 0; fi; printf "%s\n" "$@" > "$CLAW_VERIFY_ARGV_LOG"; }; export -f docker; bash "$1" -PlanOnly'
        & $bashCommand --noprofile --norc -c $nativeBashFixture -- $gateScript
        if ($LASTEXITCODE -ne 0) { throw 'L0 rejected the registered native cache' }
        $nativeL0Arguments = @([IO.File]::ReadAllLines($capturedArguments))
        foreach ($mount in @('type=volume,source=fixture-native-cache,target=/cargo,volume-subpath=cargo,volume-nocopy',
                             'type=volume,source=fixture-native-cache,target=/target,volume-subpath=target,volume-nocopy',
                             'CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control')) {
            if ($nativeL0Arguments -cnotcontains $mount) { throw "L0 native cache contract drifted: $mount" }
        }
        Remove-Item -LiteralPath $capturedArguments
        $env:CLAW_VERIFY_TEST_VOLUME_OWNER = 'foreign-owner'
        & $bashCommand --noprofile --norc -c $nativeBashFixture -- $gateScript
        if ($LASTEXITCODE -ne 2 -or (Test-Path -LiteralPath $capturedArguments)) { throw 'L0 ran with a foreign native volume owner' }
        [IO.File]::WriteAllText($nativeJournal, '')
        Remove-Item -LiteralPath $nativeDescriptor -Force
        & $bashCommand --noprofile --norc -c $nativeBashFixture -- $gateScript
        if ($LASTEXITCODE -ne 2 -or (Test-Path -LiteralPath $capturedArguments) -or
            (Test-Path -LiteralPath (Join-Path $nativeControl 'target'))) { throw 'L0 replaced missing registration with an empty bind cache' }
    } finally {
        $env:CLAW_VERIFY_CACHE_ROOT = $savedCacheRoot
        $env:CLAW_VERIFY = $savedVerify
        $env:CLAW_VERIFY_ARGV_LOG = $savedCapture
        Remove-Item Env:CLAW_VERIFY_TEST_VOLUME_OWNER -ErrorAction SilentlyContinue
    }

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

    $savedVerify = $env:CLAW_VERIFY
    $savedCacheRoot = $env:CLAW_VERIFY_CACHE_ROOT
    try {
        $env:CLAW_VERIFY = ''
        $script:MaxCargoTargetBytes = $initialBytes
        $cargoTargetDir = $target
        $repositoryRoot = $cacheRepository
        $selectedStages = @('hygiene')
        $script:QualityRunId = 'first-final-budget'
        $LogDir = Join-Path $fixtureRoot 'final-budget-logs'
        [IO.Directory]::CreateDirectory($LogDir) | Out-Null
        $results = [Collections.Generic.List[object]]::new()
        $previousResult = [pscustomobject]@{ Name='completed-product-check'; Status='Pass' }
        $results.Add($previousResult)
        . $finalBudgetBlock
        if (-not $cargoTargetBudgetCheckFailed -or $finalCargoTargetBytes -ne $finalBytes -or
            $results.Count -ne 2 -or $results[0] -ne $previousResult -or
            $results[1].Status -ne 'Fail' -or -not $results[1].Required -or
            $results[1].Category -ne 'Maintainability' -or $results[1].ExitCode -ne 1 -or
            $results[1].Note -notmatch [regex]::Escape("$finalBytes logical bytes") -or
            $results[1].LogSha256 -cne (Get-FileHash -LiteralPath $results[1].LogPath -Algorithm SHA256).Hash.ToLowerInvariant() -or
            $results[1].LogBytes -ne (Get-Item -LiteralPath $results[1].LogPath).Length -or
            [IO.File]::ReadAllText($sentinel) -cne 'preserve compiled dependencies') {
            throw 'Final growth must retain earlier results, a required failure and the original cache'
        }
        $firstBudgetFailure = $results[1]
        $script:MaxCargoTargetBytes = $finalBytes
        $results = [Collections.Generic.List[object]]::new()
        . $finalBudgetBlock
        if ($cargoTargetBudgetCheckFailed -or $results.Count -ne 0) {
            throw 'An exact-boundary final cache must not produce a failed result'
        }
        $env:CLAW_VERIFY = '1'
        $env:CLAW_VERIFY_CACHE_ROOT = $verificationCache
        $originalCacheAssert = (Get-Command Assert-VerificationCacheBudget).ScriptBlock
        try {
            Set-Item Function:Assert-VerificationCacheBudget -Value {
                param([string]$CacheRoot)
                throw "Joint cache budget refusal: $CacheRoot"
            }
            $script:QualityRunId = 'second-final-budget'
            . $finalBudgetBlock
            if (-not $cargoTargetBudgetCheckFailed -or $results.Count -ne 1 -or
                $results[0].Status -ne 'Fail' -or -not $results[0].Required -or
                $results[0].Note -notmatch 'Joint cache budget refusal') {
                throw 'Joint cache refusal must remain an explicit required failure'
            }
            $secondBudgetFailure = $results[0]
            if ($secondBudgetFailure.LogPath -ceq $firstBudgetFailure.LogPath -or
                (Split-Path -Leaf (Split-Path -Parent $firstBudgetFailure.LogPath)) -cne 'first-final-budget' -or
                (Split-Path -Leaf (Split-Path -Parent $secondBudgetFailure.LogPath)) -cne 'second-final-budget' -or
                -not (Test-Path -LiteralPath $firstBudgetFailure.LogPath -PathType Leaf) -or
                -not (Test-Path -LiteralPath $secondBudgetFailure.LogPath -PathType Leaf) -or
                $firstBudgetFailure.LogSha256 -cne (Get-FileHash -LiteralPath $firstBudgetFailure.LogPath -Algorithm SHA256).Hash.ToLowerInvariant() -or
                $firstBudgetFailure.LogBytes -ne (Get-Item -LiteralPath $firstBudgetFailure.LogPath).Length -or
                $secondBudgetFailure.LogSha256 -cne (Get-FileHash -LiteralPath $secondBudgetFailure.LogPath -Algorithm SHA256).Hash.ToLowerInvariant() -or
                $secondBudgetFailure.LogBytes -ne (Get-Item -LiteralPath $secondBudgetFailure.LogPath).Length) {
                throw 'Final budget failures from separate runs must retain distinct logs and unchanged evidence'
            }
        } finally {
            Set-Item Function:Assert-VerificationCacheBudget -Value $originalCacheAssert
        }
    } finally {
        $env:CLAW_VERIFY = $savedVerify
        $env:CLAW_VERIFY_CACHE_ROOT = $savedCacheRoot
    }
    Assert-Rejected { Get-CargoTargetBytes -TargetPath (Join-Path $fixtureRoot "missing") }
    Assert-Rejected { Get-CargoTargetBytes -TargetPath $sentinel }

    New-Item -ItemType Directory -Path $linkDestination | Out-Null
    $linkType = if ($IsWindows) { "Junction" } else { "SymbolicLink" }
    New-Item -ItemType $linkType -Path $link -Target $linkDestination | Out-Null
    Assert-Rejected { Get-CargoTargetBytes -TargetPath $target } "contains a reparse point"
    Assert-Rejected { Get-CargoTargetBytes -TargetPath $link } "non-reparse directory"
    Assert-Rejected { . $finalBudgetBlock } "contains a reparse point"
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
