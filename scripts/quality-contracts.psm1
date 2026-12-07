# Shared test evidence parsing; importing this module runs no gates.

function Add-BoundedLogRecord {
    param(
        [Parameter(Mandatory = $true)][System.IO.FileStream]$Stream,
        [AllowNull()][string]$Text,
        [Parameter(Mandatory = $true)][int]$MaxBytes,
        [Parameter(Mandatory = $true)][ref]$BytesWritten,
        [Parameter(Mandatory = $true)][ref]$Truncated
    )

    if ($Truncated.Value) { return }
    $encoding = [System.Text.UTF8Encoding]::new($false)
    $markerText = "[truncated] step log exceeded $MaxBytes bytes$([Environment]::NewLine)"
    $markerBytes = $encoding.GetBytes($markerText)
    $recordBytes = $encoding.GetBytes(([string]$Text) + [Environment]::NewLine)
    $available = [int64]$MaxBytes - [int64]$BytesWritten.Value
    $payloadBudget = $available - $markerBytes.Length

    if ($recordBytes.Length -le $payloadBudget) {
        $Stream.Write($recordBytes, 0, $recordBytes.Length)
        $BytesWritten.Value = [int64]$BytesWritten.Value + $recordBytes.Length
        $Stream.Flush()
        return
    }

    if ($payloadBudget -gt 0) {
        $prefixLength = [Math]::Min([int]$payloadBudget, $recordBytes.Length)
        $Stream.Write($recordBytes, 0, $prefixLength)
        $BytesWritten.Value = [int64]$BytesWritten.Value + $prefixLength
    }
    $remaining = [int64]$MaxBytes - [int64]$BytesWritten.Value
    if ($remaining -ge $markerBytes.Length) {
        $Stream.Write($markerBytes, 0, $markerBytes.Length)
        $BytesWritten.Value = [int64]$BytesWritten.Value + $markerBytes.Length
    }
    $Truncated.Value = $true
    $Stream.Flush()
}

# Explicit opt-in observation; raw Cargo events stay in the original bounded log.
# This summary never proves a complete Cargo cache closure or authorizes deletion.
function New-CargoArtifactObservation {
    param([Parameter(Mandatory = $true)][string[]]$Command)
    if ($env:CLAW_VERIFY_OBSERVE_CARGO -cne '1') { return $null }
    $cargo = -1
    $program = [IO.Path]::GetFileNameWithoutExtension($Command[0])
    if ($program -eq 'cargo') { $cargo = 0 }
    elseif ($program -eq 'rustup' -and $Command.Count -ge 5 -and
        $Command[1] -eq 'run' -and $Command[3] -eq 'cargo') { $cargo = 3 }
    if ($cargo -lt 0 -or $Command.Count -le ($cargo + 1) -or
        $Command[$cargo + 1] -notin @('check','test','build','clippy')) { return $null }
    $actual = [Collections.Generic.List[string]]::new()
    $actual.AddRange([string[]]$Command)
    $separator = $actual.IndexOf('--')
    if ($separator -lt 0) { $separator = $actual.Count }
    $reasons = [Collections.Generic.List[string]]::new()
    $observing = $true
    for ($index = $cargo + 2; $index -lt $separator; $index++) {
        if ($actual[$index] -eq '--message-format' -or $actual[$index].StartsWith('--message-format=')) {
            $observing = $false
            $reasons.Add('existing-message-format-not-rewritten')
            break
        }
    }
    if ($observing) { $actual.Insert($separator, '--message-format=json-render-diagnostics') }
    [pscustomobject]@{
        OriginalCommand = [string[]]$Command
        ActualCommand = $actual.ToArray()
        Observing = $observing
        Reasons = $reasons
        Counts = @{ 'compiler-artifact'=0; 'build-script-executed'=0; 'compiler-message'=0; 'build-finished'=0 }
        FreshArtifacts = 0
        BuildSucceeded = $false
        LineCount = 0
    }
}

function Update-CargoArtifactObservation {
    param([AllowNull()]$Observation, [AllowEmptyString()][string]$Line)
    if ($null -eq $Observation -or -not $Observation.Observing) { return }
    $Observation.LineCount++
    if (-not $Line.TrimStart().StartsWith('{')) { return }
    try {
        $event = ConvertFrom-Json -InputObject $Line -ErrorAction Stop
        if ($null -eq $event -or $null -eq $event.PSObject.Properties['reason']) { return }
        $reason = [string]$event.reason
        if (-not $Observation.Counts.ContainsKey($reason)) { throw 'unknown-event' }
        if ($Observation.Counts['build-finished'] -gt 0) { throw 'event-after-build-finished' }
        if ($reason -eq 'compiler-artifact') {
            if ($null -eq $event.PSObject.Properties['fresh'] -or $event.fresh -isnot [bool] -or
                $null -eq $event.PSObject.Properties['filenames'] -or
                $null -eq $event.PSObject.Properties['package_id'] -or
                $null -eq $event.PSObject.Properties['target']) { throw 'invalid-artifact' }
            if ($event.fresh) { $Observation.FreshArtifacts++ }
        }
        elseif ($reason -eq 'build-script-executed') {
            if ($null -eq $event.PSObject.Properties['out_dir'] -or
                $null -eq $event.PSObject.Properties['package_id']) { throw 'invalid-build-script' }
        }
        elseif ($reason -eq 'build-finished') {
            if ($null -eq $event.PSObject.Properties['success'] -or $event.success -isnot [bool]) { throw 'invalid-build-finished' }
            $Observation.BuildSucceeded = $event.success
        }
        $Observation.Counts[$reason]++
    }
    catch {
        # Observing untrusted merged output must not alter child execution or gate status.
        if ($Observation.Reasons.Count -lt 8) { $Observation.Reasons.Add('unrecognized-or-malformed-event') }
    }
}

function Complete-CargoArtifactObservation {
    param([AllowNull()]$Observation, [AllowNull()]$ChildExitCode, [bool]$LogTruncated)
    if ($null -eq $Observation) { return $null }
    $reasons = [Collections.Generic.List[string]]::new()
    $reasons.AddRange([string[]]$Observation.Reasons.ToArray())
    if ($LogTruncated) { $reasons.Add('raw-log-truncated') }
    if ($null -eq $ChildExitCode -or $ChildExitCode -ne 0) { $reasons.Add('child-not-successful') }
    if ($Observation.Counts['build-finished'] -ne 1 -or -not $Observation.BuildSucceeded) { $reasons.Add('missing-successful-build-finished') }
    if ($Observation.Counts['compiler-artifact'] -eq 0) { $reasons.Add('no-artifact-observed') }
    [pscustomobject]@{
        Status = if ($reasons.Count) { 'Incomplete' } else { 'Observed' }
        Scope = 'single-command-merged-output'
        ClosureComplete = $false
        CanAuthorizeGc = $false
        OriginalCommand = $Observation.OriginalCommand
        ActualCommand = $Observation.ActualCommand
        ChildExitCode = $ChildExitCode
        Reasons = $reasons.ToArray()
        EventCounts = $Observation.Counts
        FreshArtifacts = $Observation.FreshArtifacts
        LineCount = $Observation.LineCount
        Payload = 'parent LogPath and LogSha256; no duplicate event log'
    }
}

function Update-TestExecutionEvidence {
    param(
        [AllowEmptyString()][string]$Line,
        [ValidateSet("Cargo", "Unittest", "Vitest")][string]$Format = "Cargo",
        [Parameter(Mandatory = $true)][ref]$RunningTests,
        [Parameter(Mandatory = $true)][ref]$ExecutedTests
    )

    $normalized = [regex]::Replace($Line, '\x1B\[[0-?]*[ -/]*[@-~]', '').Trim()
    if ($Format -eq "Unittest") {
        if ($normalized -match '^Ran\s+([0-9]+)\s+tests?\s+in\s+[0-9.]+s$') {
            $RunningTests.Value += [int64]$Matches[1]
        } elseif ($normalized -match '^(?:OK|FAILED)(?:\s+\(([^)]*)\))?$') {
            $skipped = [int64]0
            if ($Matches[1] -match '(?:^|,\s*)skipped=([0-9]+)(?:,|$)') { $skipped = [int64]$Matches[1] }
            $ExecutedTests.Value += [Math]::Max([int64]0, $RunningTests.Value - $skipped)
        }
        return
    }
    if ($Format -eq "Vitest") {
        if ($normalized -match '^Tests\s+((?:[0-9]+\s+(?:passed|failed|skipped|todo)\s+\|\s+)*[0-9]+\s+(?:passed|failed|skipped|todo))\s+\(([0-9]+)\)$') {
            $total = [int64]$Matches[2]
            $reported = [int64]0
            $executed = [int64]0
            foreach ($count in [regex]::Matches($Matches[1], '([0-9]+)\s+(passed|failed|skipped|todo)')) {
                $reported += [int64]$count.Groups[1].Value
                if ($count.Groups[2].Value -in @("passed", "failed")) { $executed += [int64]$count.Groups[1].Value }
            }
            if ($reported -eq $total) {
                $RunningTests.Value += $total
                $ExecutedTests.Value += $executed
            }
        }
        return
    }
    # Same-run Cargo attribution must ignore summaries printed by other frameworks.
    if ($normalized -match '^running\s+([0-9]+)\s+tests?$') {
        $RunningTests.Value += [int64]$Matches[1]
        return
    }
    if ($normalized -match '^test result:\s+(?:ok|FAILED)\.\s+([0-9]+)\s+passed;\s+([0-9]+)\s+failed;') {
        $ExecutedTests.Value += [int64]$Matches[1] + [int64]$Matches[2]
    }
}

function Get-TestSectionEvidence {
    # Re-derives, from a gate's captured log, whether a specific cargo test
    # section (one "Running <kind> (<bin>)" block) actually executed tests -
    # and, when a filter stem is given, whether result lines for the filtered
    # tests executed. Direct Cargo gates and same-run attribution share this
    # proof. Test subprocesses must capture their output so interleaved child
    # lines cannot be mistaken for named parent results.
    param(
        [Parameter(Mandatory = $true)][string]$LogPath,
        [Parameter(Mandatory = $true)][string]$SectionKind,
        [Parameter(Mandatory = $true)][string]$SectionBin,
        [AllowNull()][string]$Filter,
        [string[]]$RequiredTests = @()
    )

    if (-not (Test-Path -LiteralPath $LogPath -PathType Leaf)) {
        return $null
    }
    $wantedKind = $SectionKind.Replace('\', '/')
    $wantedBin = $SectionBin.Replace('-', '_')
    $sectionLines = $null
    $sectionHeader = $null
    $afterNextSectionHeader = $false
    $reader = [IO.File]::OpenText($LogPath)
    try {
    while ($null -ne ($rawLine = $reader.ReadLine())) {
        $line = [regex]::Replace($rawLine, '\x1B\[[0-?]*[ -/]*[@-~]', '')
        if ($line -match '^\s*Doc-tests\s+' -and $null -ne $sectionLines) { break }
        if ($line -match '^\s*Running\s+(?<kind>\S.*?)\s+\((?<bin>[^)]+)\)\s*$') {
            $currentKind = $Matches["kind"].Replace('\', '/')
            $artifact = ($Matches["bin"].Replace('\', '/') -split '/')[-1]
            $artifactName = [regex]::Match($artifact, '^(?<name>.+)-[^-]+$')
            if ($null -eq $sectionLines -and
                $currentKind -eq $wantedKind -and
                $artifactName.Success -and
                $artifactName.Groups['name'].Value.Replace('-', '_') -ceq $wantedBin) {
                $sectionLines = New-Object System.Collections.Generic.List[string]
                $sectionHeader = $line.Trim()
            }
            else {
                # PowerShell can merge the next target's stderr header before
                # the prior target's stdout summary. Accept only the text up
                # to the next harness start; a repeated artifact header follows
                # the same rule and cannot lend its own test result backwards.
                if ($null -ne $sectionLines) { $afterNextSectionHeader = $true }
            }
            continue
        }
        if ($null -ne $sectionLines) {
            if ($afterNextSectionHeader -and $line -match '^\s*running\s+[0-9]+\s+tests?$') { break }
            $sectionLines.Add($line)
        }
    }
    }
    finally { $reader.Dispose() }
    if ($null -eq $sectionLines) {
        return $null
    }

    $runningTests = [int64]0
    $executedTests = [int64]0
    $announced = $false
    $pendingRuns = [System.Collections.Generic.Stack[int64]]::new()
    $parentResults = [System.Collections.Generic.List[string]]::new()
    $pendingParent = $null
    $splitResultAmbiguous = $false
    $complete = $true
    foreach ($line in $sectionLines) {
        $normalized = $line.Trim()
        # A child result or ignored case cannot prove that the selected parent test executed.
        if ($pendingRuns.Count -eq 1 -and $normalized -match '^test\s+\S+\s+\.\.\.\s+(?:ok|FAILED)\s*$') {
            $parentResults.Add($normalized)
            $pendingParent = $null
        } elseif ($pendingRuns.Count -eq 1) {
            # --nocapture can split one parent result around diagnostic output.
            $prefix = [regex]::Match($normalized, '^test\s+(\S+)\s+\.\.\.(?:\s+(.*))?$')
            if ($prefix.Success) {
                if ($pendingParent) { $splitResultAmbiguous = $true }
                $pendingParent = $null
                if (-not $splitResultAmbiguous -and $prefix.Groups[2].Value -notmatch '^(?:ignored(?:\s|,|$)|bench:)') {
                    $pendingParent = $prefix.Groups[1].Value
                }
            } elseif ($pendingParent -and $normalized -match '^(?:ok|FAILED)$') {
                $parentResults.Add("test $pendingParent ... $normalized")
                $pendingParent = $null
            }
        }
        if ($normalized -match '^running\s+([0-9]+)\s+tests?$') {
            $pendingParent = $null
            if (-not $announced) {
                $runningTests = [int64]$Matches[1]
                $announced = $true
            } elseif ($pendingRuns.Count -eq 0) { $complete = $false; break }
            $pendingRuns.Push([int64]$Matches[1])
        }
        # A child tally cannot close an enclosing run, even when their counts match.
        if ($announced -and $normalized -match '^test result:\s+(?:ok|FAILED)\.\s+([0-9]+)\s+passed;\s+([0-9]+)\s+failed;\s+([0-9]+)\s+ignored;\s+(?:([0-9]+)\s+measured;)?') {
            $pendingParent = $null
            $total = [int64]$Matches[1] + [int64]$Matches[2] + [int64]$Matches[3] + [int64]$Matches[4]
            if ($pendingRuns.Count -gt 0 -and $total -eq $runningTests -and $pendingRuns.Peek() -ne $total) {
                # An intentionally killed child has no tally; a distinct parent tally still closes the section.
                $pendingRuns.Clear()
            } elseif ($pendingRuns.Count -eq 0 -or $total -ne $pendingRuns.Pop()) { $complete = $false; break }
            if ($pendingRuns.Count -eq 0) {
                $executedTests = [int64]$Matches[1] + [int64]$Matches[2]
            }
        }
    }
    if (-not $complete -or $pendingRuns.Count -gt 0) { $executedTests = 0 }
    $filterMatches = $null
    if (-not [string]::IsNullOrWhiteSpace($Filter)) {
        $filterPattern = '^test\s+\S*' + [regex]::Escape($Filter) + '\S*\s'
        $filterMatches = @($parentResults | Where-Object { $_ -match $filterPattern }).Count
    }
    return [pscustomobject]@{
        SectionHeader = $sectionHeader
        RunningTests = $runningTests
        ExecutedTests = $executedTests
        FilterMatches = $filterMatches
        MissingTests = @($RequiredTests | Where-Object {
            $pattern = '^test\s+' + [regex]::Escape($_) + '\s+\.\.\.\s+ok\s*$'
            -not @($parentResults | Where-Object { $_ -match $pattern }).Count
        })
    }
}

function Get-RuntimeContractDefinitions {
    param(
        [ValidateSet('execution','skills','media','storage','all')][string]$Group = 'all',
        [ValidateSet('windows','nonWindows')][string]$Platform = $(if ($IsWindows) { 'windows' } else { 'nonWindows' })
    )

    $manifestPath = Join-Path $PSScriptRoot 'runtime-contracts.json'
    try {
        $manifest = [IO.File]::ReadAllText($manifestPath) | ConvertFrom-Json -AsHashtable -ErrorAction Stop
    } catch {
        throw "Runtime contract manifest is unavailable or invalid: $manifestPath ($($_.Exception.Message))"
    }
    if ($manifest.schemaVersion -ne 1 -or @($manifest.contracts).Count -eq 0 -or
        @($manifest.platforms | Where-Object { $_ -notin @('windows','nonWindows') }).Count -or
        @('windows','nonWindows' | Where-Object { $manifest.platforms -notcontains $_ }).Count) {
        throw "Runtime contract manifest has an unsupported schema or platform set: $manifestPath"
    }

    $allNames = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $definitions = [System.Collections.Generic.List[object]]::new()
    foreach ($entry in $manifest.contracts) {
        $name = [string]$entry.name
        if ([string]::IsNullOrWhiteSpace($name) -or -not $allNames.Add($name)) {
            throw "Runtime contract manifest has an empty or duplicate name: '$name'"
        }
        foreach ($field in @('group','package','stage','category','sectionKind','sectionBin')) {
            if ([string]::IsNullOrWhiteSpace([string]$entry[$field])) {
                throw "Runtime contract '$name' is missing '$field'"
            }
        }
        if ($entry.group -notin @('execution','skills','media','storage') -or
            $entry.stage -notin @('hardware','recovery') -or
            $entry.category -notin @('HardwareContract','Recovery') -or
            @($entry.command).Count -lt 2 -or $entry.command[0] -ne 'cargo' -or $entry.command[1] -ne 'test' -or
            @($entry.command | Where-Object { [string]::IsNullOrWhiteSpace([string]$_) }).Count -or
            $entry.sectionKind -notmatch '^(?:unittests src/(?:lib|main)\.rs|tests/.+\.rs)$') {
            throw "Runtime contract '$name' has invalid execution metadata"
        }
        $platforms = if ($entry.ContainsKey('platforms')) { @($entry.platforms) } else { @() }
        if ($platforms.Count -and @($platforms | Where-Object { $_ -notin @('windows','nonWindows') }).Count) {
            throw "Runtime contract '$name' has an unknown platform"
        }
        if ($platforms.Count -and $platforms -notcontains $Platform) { continue }

        $requiredTests = [System.Collections.Generic.List[string]]::new()
        foreach ($test in @($entry.requiredTests)) {
            if ([string]::IsNullOrWhiteSpace([string]$test) -or $requiredTests.Contains([string]$test)) {
                throw "Runtime contract '$name' has an empty or duplicate required test"
            }
            $requiredTests.Add([string]$test)
        }
        $override = if ($entry.ContainsKey('platformOverrides') -and $entry.platformOverrides.ContainsKey($Platform)) {
            $entry.platformOverrides[$Platform]
        } else { @{} }
        $appendTests = if ($override.ContainsKey('appendRequiredTests')) { @($override.appendRequiredTests) } else { @() }
        foreach ($test in $appendTests) {
            if ([string]::IsNullOrWhiteSpace([string]$test) -or $requiredTests.Contains([string]$test)) {
                throw "Runtime contract '$name' has an invalid platform-specific required test"
            }
            $requiredTests.Add([string]$test)
        }
        $excludeTests = if ($override.ContainsKey('excludeRequiredTests')) { @($override.excludeRequiredTests) } else { @() }
        foreach ($test in $excludeTests) {
            if (-not $requiredTests.Remove([string]$test)) {
                throw "Runtime contract '$name' excludes an unregistered required test"
            }
        }
        if ($Group -ne 'all' -and $entry.group -ne $Group) { continue }
        $definitions.Add([pscustomobject]@{
            Name = $name
            Group = [string]$entry.group
            Package = [string]$entry.package
            Command = [string[]]@($entry.command)
            Stage = [string]$entry.stage
            Category = [string]$entry.category
            SectionKind = [string]$entry.sectionKind
            SectionBin = [string]$entry.sectionBin
            RequiredTests = [string[]]$requiredTests.ToArray()
        })
    }
    return $definitions.ToArray()
}
function Get-RuntimeContractBatches {
    param([Parameter(Mandatory = $true)][object[]]$Contracts)
    foreach ($batch in @($Contracts | Group-Object {
        $selectorLength = if ($_.SectionKind -eq 'unittests src/lib.rs') { 1 } else { 2 }
        @($_.Command[0..($_.Command.Count-$selectorLength-1)]) | ConvertTo-Json -Compress
    })) {
        $first = $batch.Group[0]
        $selectorLength = if ($first.SectionKind -eq 'unittests src/lib.rs') { 1 } else { 2 }
        $command = @($first.Command[0..($first.Command.Count-$selectorLength-1)])
        foreach ($contract in $batch.Group) {
            if ($contract.SectionKind -eq 'unittests src/lib.rs') {
                if ($command -notcontains '--lib') { $command += '--lib' }
            } elseif ($contract.SectionKind -eq 'unittests src/main.rs') {
                $command += @('--bin',$contract.SectionBin)
            } else { $command += @('--test',$contract.SectionBin) }
        }
        if (-not @($batch.Group | Where-Object { $_.SectionKind -ne 'unittests src/lib.rs' -or -not $_.RequiredTests.Count }).Count) {
            $command += @('--','--exact') + @($batch.Group.RequiredTests | Sort-Object -Unique)
        }
        [pscustomobject]@{ Package=$first.Package; Command=$command; Sections=@($batch.Group) }
    }
}

function Invoke-ContractTest {
    param(
        [Parameter(Mandatory = $true)][string[]]$Command,
        [Parameter(Mandatory = $true)][ValidateSet('Cargo','Unittest','Vitest')][string]$Format,
        [string]$SectionKind,
        [string]$SectionBin,
        [string[]]$RequiredTests = @(),
        [object[]]$Sections = @(),
        [Parameter(Mandatory = $true)][string]$LogPath
    )
    if ([string]::IsNullOrEmpty($SectionKind) -ne [string]::IsNullOrEmpty($SectionBin) -or
        ($Format -ne 'Cargo' -and ($SectionKind -or $RequiredTests.Count -or $Sections.Count)) -or
        ($RequiredTests.Count -and -not $SectionKind) -or ($SectionKind -and $Sections.Count)) {
        throw 'Section evidence requires a Cargo section kind and binary'
    }
    $running = [int64]0
    $executed = [int64]0
    $bytes = [int64]0
    $truncated = $false
    $stream = [IO.FileStream]::new($LogPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    $observation = New-CargoArtifactObservation -Command $Command
    [string[]]$actualCommand = if ($null -eq $observation) { $Command } else { $observation.ActualCommand }
    $exe = $actualCommand[0]
    $commandArgs = @($actualCommand | Select-Object -Skip 1)
    $global:LASTEXITCODE = $null
    $started = [DateTimeOffset]::UtcNow
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        & $exe @commandArgs 2>&1 | ForEach-Object {
            $line = [string]$_
            Update-CargoArtifactObservation -Observation $observation -Line $line
            Update-TestExecutionEvidence -Line $line -Format $Format -RunningTests ([ref]$running) -ExecutedTests ([ref]$executed)
            Add-BoundedLogRecord -Stream $stream -Text $line -MaxBytes 4MB -BytesWritten ([ref]$bytes) -Truncated ([ref]$truncated)
            # Publish section boundaries for live diagnosis without a disk sync per record.
            if ($line -match '^\s*(?:\x1B\[[0-?]*[ -/]*[@-~]\s*)*(?:Running\b|Doc-tests\b|test result:|Ran\b|Tests\b|OK\b|FAILED\b)') {
                $stream.Flush()
            }
            Write-Host $line
        }
        $exitCode = $LASTEXITCODE
    }
    finally {
        $timer.Stop()
        $completed = [DateTimeOffset]::UtcNow
        $stream.Dispose()
    }
    $requiredSections = if ($SectionKind) {
        @([pscustomobject]@{ SectionKind=$SectionKind; SectionBin=$SectionBin; RequiredTests=$RequiredTests })
    } else { @($Sections) }
    $passed = $null -ne $exitCode -and $exitCode -eq 0 -and -not $truncated -and $running -gt 0 -and $executed -gt 0
    $evidence = @()
    foreach ($required in $requiredSections) {
        $section = Get-TestSectionEvidence -LogPath $LogPath -SectionKind $required.SectionKind -SectionBin $required.SectionBin -RequiredTests $required.RequiredTests
        $evidence += $section
        $passed = $passed -and $null -ne $section -and $section.RunningTests -gt 0 -and
            $section.ExecutedTests -gt 0 -and $section.MissingTests.Count -eq 0
    }
    if ($requiredSections.Count) {
        $running = [int64]0
        $executed = [int64]0
        $counted = @{}
        foreach ($section in $evidence) {
            if ($null -ne $section -and -not $counted.ContainsKey($section.SectionHeader)) {
                $counted[$section.SectionHeader] = $true
                $running += $section.RunningTests
                $executed += $section.ExecutedTests
            }
        }
    }
    $failureFixture = $null
    if ($Format -eq 'Cargo' -and $IsLinux -and $null -ne $exitCode -and $exitCode -ne 0) {
        # Capture after the test process settles, while its --rm container still exists.
        try {
            $capture = @(& python3 -B (Join-Path $PSScriptRoot 'capture-test-failure.py') `
                --log $LogPath --output (Split-Path -Parent $LogPath) 2>&1)
            if ($LASTEXITCODE -ne 0) { throw ($capture -join [Environment]::NewLine) }
            $failureFixture = ($capture -join [Environment]::NewLine) | ConvertFrom-Json
        }
        catch {
            $failureFixture = [pscustomobject]@{ state='Failed'; reason=$_.Exception.Message }
            Write-Host "Failed fixture capture: $($failureFixture.reason)"
        }
        $global:LASTEXITCODE = $exitCode
    }
    [pscustomobject]@{
        Passed = $passed
        ExitCode = $exitCode
        DurationMs = $timer.ElapsedMilliseconds
        StartedUtc = $started.ToString('o')
        CompletedUtc = $completed.ToString('o')
        RunningTests = $running
        ExecutedTests = $executed
        Sections = $evidence
        LogPath = $LogPath
        LogSha256 = (Get-FileHash -LiteralPath $LogPath -Algorithm SHA256).Hash.ToLowerInvariant()
        LogTruncated = $truncated
        FailureFixture = $failureFixture
        CargoObservation = Complete-CargoArtifactObservation -Observation $observation -ChildExitCode $exitCode -LogTruncated $truncated
    }
}

function Get-ContractInput {
    param([Parameter(Mandatory = $true)][string]$Root)
    $head = & git -C $Root rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read contract HEAD' }
    $dirty = @(& git -C $Root status --porcelain=v1)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read contract Git state' }
    $diffs = @()
    foreach ($arguments in @(@('diff','--binary'),@('diff','--cached','--binary'))) {
        $diff = @(& git -C $Root @arguments 2>$null) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw 'Cannot hash contract diff' }
        $diffs += [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($diff))).ToLowerInvariant()
    }
    $untracked = @(& git -C $Root ls-files --others --exclude-standard)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read untracked contract inputs' }
    [ordered]@{
        head = $head
        dirty = $dirty
        diffHashes = $diffs
        untracked = @($untracked | Sort-Object | ForEach-Object {
            [pscustomobject]@{ Path=$_; Hash=(Get-FileHash -LiteralPath (Join-Path $Root $_) -Algorithm SHA256).Hash }
        })
        locks = @(Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $Root 'Cargo.lock'),(Join-Path $Root 'crates/claw-gui/package-lock.json') | Select-Object Path,Hash)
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

function Get-CargoTargetBytes {
    param([Parameter(Mandatory = $true)][string]$TargetPath)

    $root = Get-Item -LiteralPath $TargetPath -Force -ErrorAction Stop
    if (-not $root.PSIsContainer -or
        (($root.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
        throw "Cargo target must be a non-reparse directory: $TargetPath"
    }
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($TargetPath)
    $total = [int64]0
    while ($pending.Count -gt 0) {
        foreach ($item in [IO.DirectoryInfo]::new($pending.Pop()).EnumerateFileSystemInfos()) {
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Cargo target contains a reparse point: $($item.FullName)"
            }
            if ($item -is [IO.DirectoryInfo]) {
                $pending.Push($item.FullName)
                continue
            }
            $length = [int64]$item.Length
            if ($length -gt ([int64]::MaxValue - $total)) {
                throw "Cargo target size overflow: $TargetPath"
            }
            $total += $length
        }
    }
    return $total
}

function Assert-CargoTargetBudget {
    param([int64]$Bytes, [int64]$BudgetBytes)

    if ($Bytes -gt $BudgetBytes) {
        throw "Cargo target uses $Bytes logical bytes, exceeding the $BudgetBytes-byte budget."
    }
}


function Resolve-VerificationCacheRoot {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [string]$RequestedPath = $env:CLAW_VERIFY_CACHE_ROOT)
    $candidate = if ([string]::IsNullOrWhiteSpace($RequestedPath)) {
        [IO.Path]::GetFullPath($RepositoryRoot).TrimEnd([char[]]@('\', '/')) + '-build-cache'
    } else { $RequestedPath }
    if (-not [IO.Path]::IsPathFullyQualified($candidate) -or $candidate -match '[\r\n]') {
        throw "CLAW_VERIFY_CACHE_ROOT must be an absolute, single-line path: $candidate"
    }
    Resolve-ExternalCargoTarget -RepositoryRoot $RepositoryRoot -RequestedPath $candidate
}

function ConvertTo-VerificationOwnerPath {
    param([Parameter(Mandatory = $true)][string]$Path)
    $normalized = [IO.Path]::GetFullPath($Path).TrimEnd([char[]]@('\', '/')).Replace('\', '/')
    if ($IsWindows -or $PSVersionTable.PSEdition -eq 'Desktop') { $normalized = $normalized.ToLowerInvariant() }
    return $normalized
}

function Initialize-VerificationCache {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot)
    $resolved = Resolve-VerificationCacheRoot -RepositoryRoot $RepositoryRoot -RequestedPath $CacheRoot
    if (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-migrating')) {
        throw 'Verification cache migration is incomplete. Resume the registered migration before building.'
    }
    if ((Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-migration.jsonl')) -and
        -not (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-volume'))) {
        throw 'Native cache registration is missing; do not start an empty bind cache.'
    }
    foreach ($legacy in @('container-cargo', 'container-target')) {
        if (Test-Path -LiteralPath (Join-Path $RepositoryRoot ".tmp/$legacy")) {
            throw "Legacy verification cache still exists: .tmp/$legacy. Move the owned cache before starting a new build."
        }
    }
    if (-not (Test-Path -LiteralPath $resolved)) { [IO.Directory]::CreateDirectory($resolved) | Out-Null }
    $marker = Join-Path $resolved '.fsq-claw-verification-cache-owner'
    # Plain UTF-8 lines keep the ownership contract readable by bash and std-only xtask.
    $expected = "fsq-claw-verification-cache-v1`n$(ConvertTo-VerificationOwnerPath $RepositoryRoot)`n$(ConvertTo-VerificationOwnerPath $resolved)`n"
    if (Test-Path -LiteralPath $marker) {
        $item = Get-Item -LiteralPath $marker -Force -ErrorAction Stop
        if ($item.PSIsContainer -or $item.Attributes -band [IO.FileAttributes]::ReparsePoint -or
            $item.Length -gt 64KB -or [IO.File]::ReadAllText($marker) -cne $expected) {
            throw "Verification cache ownership does not match this repository/path: $resolved"
        }
    } else {
        if (@(Get-ChildItem -LiteralPath $resolved -Force -ErrorAction Stop).Count) {
            throw "Verification cache has contents but no ownership marker: $resolved"
        }
        $stream = [IO.File]::Open($marker, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try { $bytes = [Text.UTF8Encoding]::new($false).GetBytes($expected); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush($true) }
        finally { $stream.Dispose() }
    }
    if (Get-VerificationCacheVolume -RepositoryRoot $RepositoryRoot -CacheRoot $resolved) { return $resolved }
    foreach ($directory in @('cargo', 'target')) {
        $path = Join-Path $resolved $directory
        $null = Resolve-ExternalCargoTarget -RepositoryRoot $RepositoryRoot -RequestedPath $path
        [IO.Directory]::CreateDirectory($path) | Out-Null
    }
    return $resolved
}

function Assert-VerificationCacheBudget {
    param([Parameter(Mandatory = $true)][string]$CacheRoot)
    $bytes = Get-CargoTargetBytes -TargetPath $CacheRoot
    if ($env:CLAW_VERIFY -eq '1' -and $env:CLAW_VERIFY_CACHE_CONTROL -and $env:CLAW_VERIFY_CACHE_ROOT -and
        [IO.Path]::GetFullPath($CacheRoot) -ceq [IO.Path]::GetFullPath($env:CLAW_VERIFY_CACHE_ROOT)) {
        $control = [IO.Path]::GetFullPath($env:CLAW_VERIFY_CACHE_CONTROL)
        if ($control -ceq [IO.Path]::GetFullPath($CacheRoot)) { throw 'Native cache and control root must be distinct' }
        $controlBytes = Get-CargoTargetBytes -TargetPath $control
        if ($controlBytes -gt ([int64]::MaxValue - $bytes)) { throw 'Joint verification cache size overflow' }
        $bytes += $controlBytes
        $registration = [IO.File]::ReadAllLines((Join-Path $control '.fsq-claw-verification-cache-volume'))
        if ($registration.Count -ne 4 -or $registration[0] -cne 'fsq-claw-verification-volume-v1' -or
            $registration[3] -cnotmatch '^[a-z0-9][a-z0-9_.-]{0,127}$') { throw 'Invalid native cache registration' }
        $owner = "fsq-claw-verification-cache-v1`n$($registration[1])`n$($registration[2])`n"
        foreach ($root in @($control, $CacheRoot)) {
            if ([IO.File]::ReadAllText((Join-Path $root '.fsq-claw-verification-cache-owner')) -cne $owner) {
                throw 'Native cache owner differs from its control root'
            }
        }
        if ((Test-Path -LiteralPath (Join-Path $control '.fsq-claw-verification-cache-migrating')) -or
            (Test-Path -LiteralPath (Join-Path $control 'cargo')) -or
            (Test-Path -LiteralPath (Join-Path $control 'target'))) { throw 'Native cache migration is incomplete' }
    }
    Assert-CargoTargetBudget -Bytes $bytes -BudgetBytes (8GB)
    return $bytes
}

function Get-VerificationCacheVolume {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot)
    $marker = Join-Path $CacheRoot '.fsq-claw-verification-cache-volume'
    if (-not (Test-Path -LiteralPath $marker)) { return $null }
    $item = Get-Item -LiteralPath $marker -Force -ErrorAction Stop
    if ($item.PSIsContainer -or $item.Attributes -band [IO.FileAttributes]::ReparsePoint -or $item.Length -gt 64KB) {
        throw 'Invalid native verification cache descriptor'
    }
    $lines = [IO.File]::ReadAllLines($marker)
    if ($lines.Count -ne 4 -or $lines[0] -cne 'fsq-claw-verification-volume-v1' -or
        $lines[1] -cne (ConvertTo-VerificationOwnerPath $RepositoryRoot) -or
        $lines[2] -cne (ConvertTo-VerificationOwnerPath $CacheRoot) -or
        $lines[3] -cnotmatch '^[a-z0-9][a-z0-9_.-]{0,127}$') {
        throw 'Native verification cache descriptor does not match the repository/path/volume'
    }
    foreach ($part in @('cargo', 'target')) {
        if (Test-Path -LiteralPath (Join-Path $CacheRoot $part)) { throw 'Legacy cache data remains after native volume registration' }
    }
    return $lines[3]
}

function Get-VerificationCacheMounts {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot,
          [string]$DockerCommand = 'docker')
    $volume = Get-VerificationCacheVolume -RepositoryRoot $RepositoryRoot -CacheRoot $CacheRoot
    $hostRoot = $CacheRoot.Replace('\', '/')
    if (-not $volume) {
        return @('-v', "${hostRoot}:/verify-cache:ro", '-v', "${hostRoot}/cargo:/cargo", '-v', "${hostRoot}/target:/target")
    }
    $format = '{{printf "%s\n%s\n%s\n%s\n" .Driver (index .Labels "io.fsq.claw.verify-cache.schema") (index .Labels "io.fsq.claw.verify-cache.repository") (index .Labels "io.fsq.claw.verify-cache.root")}}'
    $actual = @(& $DockerCommand volume inspect --format $format $volume 2>$null)
    $expected = @('local', '1', (ConvertTo-VerificationOwnerPath $RepositoryRoot), (ConvertTo-VerificationOwnerPath $CacheRoot))
    if ($LASTEXITCODE -ne 0 -or ($actual -join "`n").TrimEnd("`n", "`r") -cne ($expected -join "`n")) {
        throw "Native verification volume is missing or has a different owner: $volume"
    }
    return @('--mount', "type=volume,source=$volume,target=/verify-cache,readonly,volume-nocopy",
             '--mount', "type=volume,source=$volume,target=/cargo,volume-subpath=cargo,volume-nocopy",
             '--mount', "type=volume,source=$volume,target=/target,volume-subpath=target,volume-nocopy",
             '-v', "${hostRoot}:/verify-cache-control:ro", '-e', 'CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control')
}

Export-ModuleMember -Function New-CargoArtifactObservation,Update-CargoArtifactObservation,Complete-CargoArtifactObservation,Add-BoundedLogRecord,Update-TestExecutionEvidence,Get-TestSectionEvidence,Get-RuntimeContractDefinitions,Get-RuntimeContractBatches,Invoke-ContractTest,Get-ContractInput,Resolve-ExternalCargoTarget,Get-CargoTargetBytes,Assert-CargoTargetBudget,Resolve-VerificationCacheRoot,ConvertTo-VerificationOwnerPath,Initialize-VerificationCache,Assert-VerificationCacheBudget,Get-VerificationCacheVolume,Get-VerificationCacheMounts
