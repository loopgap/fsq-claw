$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$repoRoot = Split-Path -Parent $PSScriptRoot
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $repoRoot "scripts/quality-check.ps1"), [ref]$tokens, [ref]$parseErrors
)
if ($parseErrors.Count) { throw "Quality script does not parse: $parseErrors" }
Import-Module (Join-Path $repoRoot 'scripts/quality-contracts.psm1') -Force
foreach ($name in @("New-Step", "Format-Command", "Get-StepLogPath", "New-NotRunResult", "Invoke-Step")) {
    $definition = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
    if ($null -eq $definition) { throw "Missing quality function: $name" }
    . ([scriptblock]::Create($definition.Extent.Text))
}

function Assert-Counts([string]$Format, [string[]]$Lines, [int64]$ExpectedRunning, [int64]$ExpectedExecuted) {
    $running = [int64]0
    $executed = [int64]0
    foreach ($line in $Lines) {
        Update-TestExecutionEvidence -Line $line -Format $Format -RunningTests ([ref]$running) -ExecutedTests ([ref]$executed)
    }
    if ($running -ne $ExpectedRunning -or $executed -ne $ExpectedExecuted) {
        throw "$Format counts differ: running=$running, executed=$executed"
    }
}

Assert-Counts Cargo @("running 3 tests", "test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out") 3 2
Assert-Counts Cargo @("running 2 tests", "test result: ok. 0 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out") 2 0
Assert-Counts Cargo @("running 0 tests", "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out") 0 0
Assert-Counts Unittest @("Ran 3 tests in 0.010s", "OK (skipped=1)") 3 2
Assert-Counts Unittest @("Ran 3 tests in 0.010s", "OK (skipped=3)") 3 0
Assert-Counts Unittest @("Ran 0 tests in 0.000s", "OK") 0 0
Assert-Counts Unittest @("Ran 3 tests in 0.010s", "FAILED (errors=1, skipped=1)") 3 2
Assert-Counts Unittest @("OK") 0 0
Assert-Counts Vitest @("Tests 2 passed | 1 skipped (3)") 3 2
Assert-Counts Vitest @("Tests 3 skipped (3)") 3 0
Assert-Counts Vitest @("Tests 1 todo (1)") 1 0
Assert-Counts Vitest @("Test Files 5 passed (5)") 0 0
Assert-Counts Vitest @("Tests 2 passed (3)") 0 0
Assert-Counts Vitest @("$([char]27)[32mTests$([char]27)[39m 2 passed (2)") 2 2
Assert-Counts Cargo @("Ran 3 tests in 0.010s", "OK", "Tests 2 passed (2)") 0 0
Assert-Counts Unittest @("running 3 tests", "test result: ok. 3 passed; 0 failed;") 0 0

# Read the registrations through PowerShell's parser; do not run the quality script.
foreach ($registration in @(@{ Name="python-embodied-test"; Format="Unittest" }, @{ Name="gui-test"; Format="Vitest" })) {
    $command = $ast.Find({ param($node)
        $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq "New-Step" -and
        $node.CommandElements[1] -is [System.Management.Automation.Language.StringConstantExpressionAst] -and
        $node.CommandElements[1].Value -eq $registration.Name
    }, $true)
    if ($null -eq $command) { throw "Missing test gate: $($registration.Name)" }
    foreach ($parameter in @(@{ Name="RequireTestExecution"; Value=$true }, @{ Name="TestFramework"; Value=$registration.Format })) {
        $element = @($command.CommandElements | Where-Object { $_ -is [System.Management.Automation.Language.CommandParameterAst] -and $_.ParameterName -eq $parameter.Name })
        if ($element.Count -ne 1) { throw "$($registration.Name) must set $($parameter.Name)" }
        $index = [Array]::IndexOf([object[]]$command.CommandElements, $element[0])
        if ($command.CommandElements[$index + 1].SafeGetValue() -ne $parameter.Value) {
            throw "$($registration.Name) has the wrong $($parameter.Name)"
        }
    }
}

function Get-RepositorySnapshot {
    [pscustomobject]@{ Root=$repoRoot; Commit="test fixture"; Dirty=$true; DirtyEntryCount=1; Lockfiles=@() }
}
$temporaryRoot = [IO.Path]::GetFullPath((Join-Path $repoRoot ".tmp"))
New-Item -ItemType Directory -Path $temporaryRoot -Force | Out-Null
if ((Get-Item -LiteralPath $temporaryRoot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked temporary root refused" }
$fixtureRoot = Join-Path $temporaryRoot ("quality-test-execution-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $fixtureRoot | Out-Null
$script:QualityRunId = "fixture"
$script:MaxStepLogBytes = 4MB
$script:InitialRepositoryState = $null
$LogDir = $fixtureRoot
$LogTailLines = 20
$QuietAdvisory = $false
$QuietAudit = $false
# Collector fixtures do not execute Cargo, change gate results, or authorize cache deletion.
$originalObservationFlag = $env:CLAW_VERIFY_OBSERVE_CARGO
try {
    $env:CLAW_VERIFY_OBSERVE_CARGO = '0'
    if ($null -ne (New-CargoArtifactObservation -Command @('cargo','test'))) { throw 'Observation must be opt-in' }
    $singleCommand = @('single-program-fixture')
    $singleObservation = New-CargoArtifactObservation -Command $singleCommand
    [string[]]$singleActualCommand = if ($null -eq $singleObservation) { $singleCommand } else { $singleObservation.ActualCommand }
    $singleProgram = $singleActualCommand[0]
    if ($singleActualCommand.Count -ne 1 -or $singleProgram -cne 'single-program-fixture') { throw 'Default single-program execution was split into characters' }
    $env:CLAW_VERIFY_OBSERVE_CARGO = '1'
    $observationCommand = @('cargo','test','--locked','--','--exact','test with spaces')
    $observation = New-CargoArtifactObservation -Command $observationCommand
    if (($observation.ActualCommand -join '|') -cne 'cargo|test|--locked|--message-format=json-render-diagnostics|--|--exact|test with spaces') { throw 'Observation changed argument boundaries' }
    $rustupObservation = New-CargoArtifactObservation -Command @('rustup','run','stable','cargo','clippy','--','-D','warnings')
    if ($rustupObservation.ActualCommand[5] -cne '--message-format=json-render-diagnostics') { throw 'rustup Cargo was not recognized' }
    if ($null -ne (New-CargoArtifactObservation -Command @('cargo','tree'))) { throw 'Non-compiling command was changed' }
    $existingFormat = New-CargoArtifactObservation -Command @('cargo','test','--message-format=json')
    if ($existingFormat.Observing -or $existingFormat.ActualCommand.Count -ne 3) { throw 'Existing message format was rewritten' }
    $lines = @(
        '{"reason":"compiler-artifact","package_id":"fixture","target":{"name":"fixture"},"filenames":["/target/fixture"],"fresh":true}',
        '{"reason":"compiler-artifact","package_id":"fixture-other-deps","target":{"name":"fixture"},"filenames":["/target/fixture-other"],"fresh":false}',
        '{"reason":"build-script-executed","package_id":"fixture","out_dir":"/target/build/fixture/out"}',
        '{"reason":"build-finished","success":true}',
        'Running unittests src/lib.rs (/target/fixture)',
        'running 1 test',
        'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
    )
    foreach ($line in $lines) {
        $output = @(Update-CargoArtifactObservation -Observation $observation -Line $line)
        if ($output.Count) { throw 'Collector polluted the child output pipeline' }
    }
    $receipt = Complete-CargoArtifactObservation -Observation $observation -ChildExitCode 0 -LogTruncated $false
    if ($receipt.Status -cne 'Observed' -or $receipt.FreshArtifacts -ne 1 -or
        $receipt.EventCounts['compiler-artifact'] -ne 2 -or $receipt.EventCounts['build-script-executed'] -ne 1 -or
        $receipt.ClosureComplete -or $receipt.CanAuthorizeGc) { throw 'Observation summary claimed unsupported evidence' }
    foreach ($case in @(@{ Code=7; Truncated=$false }, @{ Code=0; Truncated=$true })) {
        $receipt = Complete-CargoArtifactObservation -Observation $observation -ChildExitCode $case.Code -LogTruncated $case.Truncated
        if ($receipt.Status -cne 'Incomplete' -or $receipt.ChildExitCode -ne $case.Code) { throw 'Observation masked child failure or truncation' }
    }
    $invalidArtifact = New-CargoArtifactObservation -Command @('cargo','test')
    Update-CargoArtifactObservation -Observation $invalidArtifact -Line '{"reason":"compiler-artifact","fresh":true}'
    if ($invalidArtifact.Reasons.Count -ne 1) { throw 'Invalid artifact fields were not checked before build-finished' }
    foreach ($line in $lines) { Update-CargoArtifactObservation -Observation $invalidArtifact -Line $line }
    if ((Complete-CargoArtifactObservation -Observation $invalidArtifact -ChildExitCode 0 -LogTruncated $false).Status -cne 'Incomplete') { throw 'Invalid artifact was hidden by a later successful build' }
    foreach ($badLine in @('{broken', '{"reason":"unknown"}', '{"reason":"build-finished","success":true}')) {
        $bad = New-CargoArtifactObservation -Command @('cargo','test')
        foreach ($line in $lines) { Update-CargoArtifactObservation -Observation $bad -Line $line }
        Update-CargoArtifactObservation -Observation $bad -Line $badLine
        if ((Complete-CargoArtifactObservation -Observation $bad -ChildExitCode 0 -LogTruncated $false).Status -cne 'Incomplete') { throw 'Malformed, unknown or late event was accepted' }
    }
    $missing = New-CargoArtifactObservation -Command @('cargo','test')
    if ((Complete-CargoArtifactObservation -Observation $missing -ChildExitCode 0 -LogTruncated $false).Status -cne 'Incomplete') { throw 'Missing build events were accepted' }
}
finally { $env:CLAW_VERIFY_OBSERVE_CARGO = $originalObservationFlag }

$cases = @(
    @{ Name='single-program'; Format='Vitest'; Lines=@('Tests 1 passed (1)'); Status='Pass'; Exit=0; SingleProgram=$true },
    @{ Name="python-pass"; Format="Unittest"; Lines=@("Ran 3 tests in 0.010s", "OK (skipped=1)"); Status="Pass"; Exit=0 },
    @{ Name="python-empty"; Format="Unittest"; Lines=@("Ran 0 tests in 0.000s", "OK"); Status="Fail"; Exit=0 },
    @{ Name="python-skipped"; Format="Unittest"; Lines=@("Ran 3 tests in 0.010s", "OK (skipped=3)"); Status="Fail"; Exit=0 },
    @{ Name="vitest-pass"; Format="Vitest"; Lines=@("Tests 2 passed | 1 skipped (3)"); Status="Pass"; Exit=0 },
    @{ Name="vitest-skipped"; Format="Vitest"; Lines=@("Tests 3 skipped (3)"); Status="Fail"; Exit=0 },
    @{ Name="vitest-malformed"; Format="Vitest"; Lines=@("Tests 2 passed (3)"); Status="Fail"; Exit=0 },
    @{ Name="child-failure"; Format="Unittest"; Lines=@("Ran 3 tests in 0.010s", "OK"); Status="Fail"; Exit=1 },
    @{ Name="missing-summary"; Format="Vitest"; Lines=@("Test Files 5 passed (5)"); Status="Fail"; Exit=0 }
    @{ Name="forward-options"; Format="Vitest"; Lines=@("Tests 1 passed (1)"); Status="Pass"; Exit=0; ForwardOptions=$true }
)
try {
    if ([Environment]::OSVersion.Platform -eq [PlatformID]::Unix) {
        $governanceAst = [System.Management.Automation.Language.Parser]::ParseFile(
            (Join-Path $repoRoot 'scripts/check-governance.ps1'), [ref]$tokens, [ref]$parseErrors
        )
        if ($parseErrors.Count) { throw "Governance script does not parse: $parseErrors" }
        foreach ($name in @('Add-Violation', 'Invoke-RgSearch')) {
            $definition = $governanceAst.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
            if ($null -eq $definition) { throw "Missing governance function: $name" }
            . ([scriptblock]::Create($definition.Extent.Text))
        }
        $violations = New-Object System.Collections.Generic.List[string]
        $searchRoot = Join-Path $fixtureRoot 'rg scope [literal]'
        [IO.Directory]::CreateDirectory((Join-Path $searchRoot '__tests__')) | Out-Null
        [IO.File]::WriteAllText((Join-Path $fixtureRoot 'build.rs'), 'build_only')
        foreach ($relativePath in @('first.rs', 'second [file].rs', 'excluded.txt', '__tests__/excluded.rs')) {
            [IO.File]::WriteAllText((Join-Path $searchRoot $relativePath), 'literal7')
        }
        Push-Location -LiteralPath $fixtureRoot
        try {
            $matches = @(Invoke-RgSearch @('-n', '--glob', '*.rs', '--glob', '!**/__tests__/**', '--', 'literal[0-9]', $searchRoot))
            if ($matches.Count -ne 2 -or $violations.Count -ne 0 -or
                @($matches | Where-Object { -not $_.StartsWith($searchRoot + [IO.Path]::DirectorySeparatorChar) }).Count) {
                throw "ripgrep changed literal glob/path arguments: $($matches -join ' | ')"
            }
            $matches = @(Invoke-RgSearch @('-n', '--glob', '*.rs', '--', 'no_match', $searchRoot))
            if ($matches.Count -ne 0 -or $violations.Count -ne 0) { throw 'ripgrep no-match was treated as a scan error' }
            $matches = @(Invoke-RgSearch @('-n', '--', '[', $searchRoot))
            if ($matches.Count -ne 0 -or $violations.Count -ne 1 -or $violations[0] -notmatch 'exit code 2:') {
                throw 'ripgrep scan error was treated as a clean source root'
            }
        }
        finally { Pop-Location }
        Write-Output 'Unix ripgrep argument contracts passed.'
    }
    $progressChild = Join-Path $fixtureRoot 'live-progress.ps1'
    [IO.File]::WriteAllText($progressChild, @'
param([string]$ObservedLog)
$ErrorActionPreference = 'Stop'
$progressLine = 'test progress_case ... ok'
Write-Output $progressLine
$timer = [Diagnostics.Stopwatch]::StartNew()
while ($timer.ElapsedMilliseconds -lt 5000) {
    try {
        $reader = [IO.StreamReader]::new([IO.FileStream]::new($ObservedLog, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite))
        try {
            if ($reader.ReadToEnd().Contains($progressLine)) {
                Write-Output 'Tests 1 passed (1)'
                exit 0
            }
        } finally { $reader.Dispose() }
    } catch [IO.IOException] { }
    Start-Sleep -Milliseconds 10
}
throw 'Ordinary progress was not readable before its summary and process exit.'
'@)
    $progressStep = New-Step 'live-progress' 'hygiene' 'Maintainability' @('pwsh','-NoProfile','-File',$progressChild) -RequireTestExecution $true -TestFramework 'Vitest'
    $progressStep.Command += @('-ObservedLog', (Get-StepLogPath $progressStep))
    $progress = Invoke-Step $progressStep
    if ($progress.Status -ne 'Pass' -or $progress.ExitCode -ne 0 -or $progress.LogTruncated -or
        (Get-FileHash -LiteralPath $progress.LogPath).Hash.ToLowerInvariant() -cne $progress.LogSha256) {
        throw 'Invoke-Step ordinary progress must be readable before its summary and process exit.'
    }
    $boundedPath = Join-Path $fixtureRoot 'bounded-live-progress.log'
    $boundedStream = [IO.FileStream]::new($boundedPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    $boundedReader = $null
    $boundedBytes = [int64]0
    $boundedTruncated = $false
    try {
        $boundedReader = [IO.StreamReader]::new([IO.FileStream]::new($boundedPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite))
        Add-BoundedLogRecord -Stream $boundedStream -Text 'accepted progress' -MaxBytes 256 -BytesWritten ([ref]$boundedBytes) -Truncated ([ref]$boundedTruncated)
        if ($boundedReader.ReadToEnd() -cne ('accepted progress' + [Environment]::NewLine)) { throw 'Accepted record was not published before stream disposal' }
        Add-BoundedLogRecord -Stream $boundedStream -Text ('x' * 512) -MaxBytes 256 -BytesWritten ([ref]$boundedBytes) -Truncated ([ref]$boundedTruncated)
        $boundedReader.DiscardBufferedData()
        $boundedReader.BaseStream.Position = 0
        if (-not $boundedTruncated -or $boundedBytes -ne 256 -or
            -not $boundedReader.ReadToEnd().Contains('[truncated] step log exceeded 256 bytes')) {
            throw 'Bounded truncation marker was not published before stream disposal'
        }
        Add-BoundedLogRecord -Stream $boundedStream -Text 'ignored after truncation' -MaxBytes 256 -BytesWritten ([ref]$boundedBytes) -Truncated ([ref]$boundedTruncated)
        if ($boundedBytes -ne 256 -or (Get-Item -LiteralPath $boundedPath).Length -ne 256) { throw 'Truncated stream exceeded its byte limit' }
    } finally {
        if ($null -ne $boundedReader) { $boundedReader.Dispose() }
        $boundedStream.Dispose()
    }
    $staleExitChild = Join-Path $fixtureRoot 'single-program-stale-exit.ps1'
    [IO.File]::WriteAllText($staleExitChild, "Write-Output 'Tests 1 passed (1)'")
    $staleExitStep = New-Step 'single-program-stale-exit' 'hygiene' 'Maintainability' @($staleExitChild) -RequireTestExecution $true -TestFramework 'Vitest'
    & pwsh -NoProfile -Command 'exit 7'
    if ($LASTEXITCODE -ne 7) { throw 'Native failure fixture did not set its exit code' }
    $staleExitResult = Invoke-Step $staleExitStep
    if ($staleExitResult.Status -ne 'Pass' -or $staleExitResult.ExitCode -ne 0 -or $staleExitResult.LogTruncated -or
        (Get-FileHash -LiteralPath $staleExitResult.LogPath).Hash.ToLowerInvariant() -cne $staleExitResult.LogSha256) {
        throw "Invoke-Step inherited a previous native exit: $($staleExitResult | ConvertTo-Json -Compress)"
    }
    foreach ($case in $cases) {
        $childPath = Join-Path $fixtureRoot ($case.Name + ".ps1")
        $childLines = @($case.Lines | ForEach-Object { "Write-Output '" + $_.Replace("'", "''") + "'" }) + "exit $($case.Exit)"
        $command = @("pwsh", "-NoProfile", "-File", $childPath)
        if ($case.ContainsKey("SingleProgram")) { $command = @($childPath) }
        if ($case.ContainsKey("ForwardOptions")) {
            $childLines = @('if ($args.Count -ne 2 -or $args[0] -cne "--" -or $args[1] -cne "--run") { exit 1 }') + $childLines
            $command += @("--", "--run")
        }
        [IO.File]::WriteAllLines($childPath, $childLines)
        $step = New-Step $case.Name "hygiene" "Maintainability" $command -RequireTestExecution $true -TestFramework $case.Format
        $result = Invoke-Step $step
        if ($result.Status -ne $case.Status -or $result.LogTruncated -or
            (Get-FileHash -LiteralPath $result.LogPath).Hash.ToLowerInvariant() -ne $result.LogSha256) {
            throw "$($case.Name) returned invalid evidence: $($result | ConvertTo-Json -Compress)"
        }
        $ciChildPath = Join-Path $fixtureRoot ($case.Name + "-ci.ps1")
        $wrapperPath = (Join-Path $repoRoot "scripts/check-test-execution.ps1").Replace("'", "''")
        $quotedArgs = @($command | ForEach-Object { "'" + $_.Replace("'", "''") + "'" }) -join ","
        $quotedLogDir = $fixtureRoot.Replace("'", "''")
        [IO.File]::WriteAllLines($ciChildPath, @("& '$wrapperPath' -LogDir '$quotedLogDir' -Format $($case.Format) -Command @($quotedArgs)", 'exit $LASTEXITCODE'))
        $ciOutput = @(& pwsh -NoProfile -File $ciChildPath 2>&1)
        $expectedExit = if ($case.Status -eq "Pass") { 0 } else { 1 }
        if ($LASTEXITCODE -ne $expectedExit) { throw "CI check disagrees for $($case.Name): $($ciOutput -join ' ')" }
    }
    Write-Output "Test execution evidence contracts passed."
}
finally {
    $resolvedFixture = [IO.Path]::GetFullPath($fixtureRoot)
    if (-not $resolvedFixture.StartsWith($temporaryRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        (Get-Item -LiteralPath $resolvedFixture).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing unsafe fixture cleanup" }
    Remove-Item -LiteralPath $resolvedFixture -Recurse -Force
}
