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
$cases = @(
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
    foreach ($case in $cases) {
        $childPath = Join-Path $fixtureRoot ($case.Name + ".ps1")
        $childLines = @($case.Lines | ForEach-Object { "Write-Output '" + $_.Replace("'", "''") + "'" }) + "exit $($case.Exit)"
        $command = @("pwsh", "-NoProfile", "-File", $childPath)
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
