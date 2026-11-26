# Enforce repository governance and architecture hygiene.

param(
    [string]$Root = ".",
    [switch]$StrictGitState
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$rootPath = (Resolve-Path -LiteralPath $Root).Path
$violations = New-Object System.Collections.Generic.List[string]

function Add-Violation {
    param([string]$Message)
    $violations.Add($Message)
}

function Invoke-RgSearch {
    # Runs one ripgrep scan and returns its matching lines. ripgrep's exit code
    # separates "no match" from "the scan itself failed": 0 = match, 1 = no
    # match, 2 = error. Counting matches alone cannot tell those apart, so a
    # failed scan would silently look like a clean source root and the caller
    # would report a green governance check. Treat anything other than 0 or 1
    # as a violation instead.
    param([string[]]$RgArgs)

    $rgExitCode = $null
    try {
        if ([Environment]::OSVersion.Platform -eq [PlatformID]::Unix) {
            # PowerShell expands Unix wildcard arguments before native invocation.
            $startInfo = New-Object System.Diagnostics.ProcessStartInfo
            $startInfo.FileName = (Get-Command rg -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $startInfo.UseShellExecute = $false
            $startInfo.RedirectStandardOutput = $true
            $startInfo.RedirectStandardError = $true
            foreach ($argument in $RgArgs) { $startInfo.ArgumentList.Add($argument) }
            $process = New-Object System.Diagnostics.Process
            $process.StartInfo = $startInfo
            try {
                $process.Start() | Out-Null
                $stdoutRead = $process.StandardOutput.ReadToEndAsync()
                $stderrRead = $process.StandardError.ReadToEndAsync()
                $process.WaitForExit()
                $out = @($stdoutRead.GetAwaiter().GetResult() -split '\r?\n') +
                    @($stderrRead.GetAwaiter().GetResult() -split '\r?\n')
                $out = @($out | Where-Object { $_.Length -gt 0 })
                $rgExitCode = $process.ExitCode
            } finally {
                $process.Dispose()
            }
        } else {
            $out = @(rg @RgArgs 2>&1)
            $rgExitCode = if ($null -eq $LASTEXITCODE) { 2 } else { $LASTEXITCODE }
        }
    } catch {
        throw "governance: ripgrep could not start: $($_.Exception.Message)"
    }
    if ($rgExitCode -notin @(0, 1)) {
        Add-Violation "ripgrep scan failed with exit code ${rgExitCode}: $($out -join ' ')"
        return @()
    }
    return $out
}

function Test-Contains {
    param(
        [string]$Path,
        [string]$Pattern
    )

    if (-not (Test-Path -LiteralPath (Join-Path $rootPath $Path) -PathType Leaf)) {
        return $false
    }
    return (Get-Content -LiteralPath (Join-Path $rootPath $Path) -Raw) -match $Pattern
}

$requiredFiles = @(
    "AGENTS.md",
    "CLAUDE.md",
    ".github/copilot-instructions.md",
    "CONTRIBUTING.md",
    "docs/DEV.md",
    "docs/CLAW_RUNTIME_ARCHITECTURE.md",
    "docs/QUALITY_GATES.md",
    "docs/UI_UX_SCORECARD.md",
    "docs/STATUS.md",
    "SECURITY.md",
    "LICENSE",
    "about.toml",
    ".github/workflows/release-candidate.yml",
    "crates/claw-gui/src-tauri/capabilities/default.json",
    "scripts/check-release-metadata.ps1",
    "scripts/generate-release-compliance.ps1"
)

foreach ($relativePath in $requiredFiles) {
    if (-not (Test-Path -LiteralPath (Join-Path $rootPath $relativePath) -PathType Leaf)) {
        Add-Violation "required governance file is missing: $relativePath"
    }
}

$governanceImplementation = @(
    "crates/claw-api/src/governance.rs",
    "crates/claw-runtime/src/governance.rs",
    "crates/claw-gui/src-tauri/src/commands/governance.rs"
)
foreach ($relativePath in $governanceImplementation) {
    if (-not (Test-Path -LiteralPath (Join-Path $rootPath $relativePath) -PathType Leaf)) {
        Add-Violation "governance implementation is missing: $relativePath"
    }
}

if (-not (Test-Contains "crates/claw-runtime/src/session.rs" "governance_changes")) {
    Add-Violation "durable governance_changes ledger is missing from SessionManager"
}
# "Defined" is not "wired". Searching facade.rs for the identifier passed as
# soon as the method body existed, so a facade method with zero callers stayed
# green indefinitely -- which is exactly the shape of a registered-but-unwired
# governance path. Record the real production callers and fail closed when the
# method has none at all.
$governanceApplyMethod = "apply_approved_model_change"
$governanceApplyCallers = @()
if (Test-Contains "crates/claw-runtime/src/facade.rs" $governanceApplyMethod) {
    $rgCratesRoot = ((Join-Path $rootPath "crates") -replace '\\', '/')
    $applyMatches = Invoke-RgSearch @("-n", "--glob", '*.rs', "--", $governanceApplyMethod, $rgCratesRoot)
    # Drop the definition itself and any doc/comment mention; what remains is
    # what actually calls the method.
    $governanceApplyCallers = @(
        $applyMatches | Where-Object {
            $_ -notmatch "fn\s+$governanceApplyMethod\b" -and
            $_ -notmatch ':\d+:\s*(//|\*|/\*)'
        }
    )
    if ($governanceApplyCallers.Count -eq 0) {
        Add-Violation "RuntimeFacade::$governanceApplyMethod is defined but has no production caller: the governance apply path is unwired"
    }
}
else {
    Add-Violation "RuntimeFacade does not expose approved model application"
}

# Known gap, reported loudly instead of silently: the only production caller is
# a Tauri command, and the GUI frontend never invokes it, so the governance
# apply chain is registered but unreachable from the UI. This is a documented
# pre-existing gap, not a regression, so it is not a violation -- but it must
# stay greppable so nobody reads the green gate as "the apply path is live".
# This line disappears by itself once a frontend invokes the command.
if ($governanceApplyCallers.Count -gt 0) {
    $guiFrontendRoot = Join-Path $rootPath "crates/claw-gui/src"
    if (Test-Path -LiteralPath $guiFrontendRoot -PathType Container) {
        $rgGuiFrontend = $guiFrontendRoot -replace '\\', '/'
        $guiInvokeMatches = Invoke-RgSearch @("-n", "--glob", '*.ts', "--glob", '*.tsx', "--glob", '!**/__tests__/**', "--glob", '!**/*.test.*', "--", 'apply_model_change', $rgGuiFrontend)
        if ($guiInvokeMatches.Count -eq 0) {
            Write-Host "GOVERNANCE-APPLY-UNREACHABLE: RuntimeFacade::$governanceApplyMethod has production caller(s) [$($governanceApplyCallers -join ' | ')] but no GUI frontend code invokes the Tauri command 'apply_model_change', so the governance apply chain is registered-but-unreachable from the UI. Known gap, not a regression." -ForegroundColor Yellow
        }
    }
}
if (-not (Test-Contains "crates/claw-runtime/src/facade.rs" "GovernanceApprovalRequired")) {
    Add-Violation "RuntimeFacade does not fail closed on high-risk approval"
}

$canonicalDocuments = @(
    "README.md",
    "docs/DEV.md",
    "docs/CLAW_RUNTIME_ARCHITECTURE.md",
    "docs/QUALITY_GATES.md",
    "docs/STATUS.md",
    "SECURITY.md"
)
foreach ($document in $canonicalDocuments) {
    $documentPath = Join-Path $rootPath $document
    if (-not (Test-Path -LiteralPath $documentPath -PathType Leaf)) { continue }
    $documentDirectory = Split-Path -Parent $documentPath
    $content = Get-Content -LiteralPath $documentPath -Raw
    foreach ($link in [regex]::Matches($content, '\]\(([^)]+)\)')) {
        $target = $link.Groups[1].Value.Trim()
        if ($target -match '^(https?://|mailto:|#)') { continue }
        $target = ($target -split '#', 2)[0]
        if ([string]::IsNullOrWhiteSpace($target)) { continue }
        $targetPath = Join-Path $documentDirectory $target
        if (-not (Test-Path -LiteralPath $targetPath)) {
            Add-Violation "broken canonical document link: $document -> $target"
        }
    }
}

$adapterFiles = @("CLAUDE.md", ".github/copilot-instructions.md", "CONTRIBUTING.md")
foreach ($relativePath in $adapterFiles) {
    if ((Test-Path -LiteralPath (Join-Path $rootPath $relativePath) -PathType Leaf) -and
        -not (Test-Contains $relativePath "AGENTS\.md")) {
        Add-Violation "governance adapter does not point to AGENTS.md: $relativePath"
    }
}

$gitignorePath = Join-Path $rootPath ".gitignore"
if (Test-Path -LiteralPath $gitignorePath -PathType Leaf) {
    $gitignore = Get-Content -LiteralPath $gitignorePath -Raw
    if ($gitignore -match '(?m)^\.\*/\s*$') {
        Add-Violation ".gitignore uses a broad hidden-directory ignore rule"
    }
    if ($gitignore -match '(?m)^CLAUDE\.md\s*$') {
        Add-Violation ".gitignore hides the tracked Claude governance entry"
    }
}

$daemonTracked = @(git -C $rootPath ls-files -- .codegraph/daemon.pid 2>$null)
if ($daemonTracked.Count -gt 0) {
    Add-Violation ".codegraph/daemon.pid is generated state and must not be tracked"
}

$sourceRoots = @(
    "crates/claw-gui/src-tauri/src",
    "crates/claw-gui/src",
    "crates/claw-runtime/src",
    "crates/claw-api/src"
)

$stubPatterns = @(
    "implementation would go here",
    "Search results for:",
    "GUI initialized successfully",
    "uptime_seconds:\s*0",
    "compression_ratio:\s*1\.0",
    'format!\("Search results'
)

foreach ($sourceRoot in $sourceRoots) {
    $absoluteRoot = Join-Path $rootPath $sourceRoot
    if (-not (Test-Path -LiteralPath $absoluteRoot -PathType Container)) {
        continue
    }
    # PowerShell 5.1 can pass a backslash-containing absolute Windows path to
    # ripgrep as part of a regex when the pattern contains escaped parentheses.
    # Normalize only the read-only search path; this keeps the command portable
    # without changing the source-root contract.
    $rgAbsoluteRoot = $absoluteRoot -replace '\\', '/'
    foreach ($pattern in $stubPatterns) {
        $matches = Invoke-RgSearch @("-n", "-i", "--glob", '!**/tests/**', "--glob", '!**/__tests__/**', "--", $pattern, $rgAbsoluteRoot)
        if ($matches.Count -gt 0) {
            Add-Violation "production stub pattern '$pattern' found under ${sourceRoot}: $($matches[0])"
        }
    }
}

$guiCommandRoot = Join-Path $rootPath "crates/claw-gui/src-tauri/src/commands"
if (Test-Path -LiteralPath $guiCommandRoot -PathType Container) {
    $bypassMatches = New-Object System.Collections.Generic.List[string]
    foreach ($sourceFile in Get-ChildItem -LiteralPath $guiCommandRoot -Filter *.rs -File -Recurse) {
        $lines = @(Get-Content -LiteralPath $sourceFile.FullName)
        $productionEnd = $lines.Count
        for ($index = 0; $index -lt $lines.Count; $index++) {
            if ($lines[$index] -match '^\s*#\[cfg\(test\)\]') {
                $productionEnd = $index
                break
            }
        }
        for ($index = 0; $index -lt $productionEnd; $index++) {
            if ($lines[$index] -match 'kernel\.dispatch(_confirmed)?\(') {
                $bypassMatches.Add("$($sourceFile.FullName):$($index + 1):$($lines[$index].Trim())")
            }
        }
    }
    if ($bypassMatches.Count -gt 0) {
        Add-Violation "GUI commands bypass GraphRunner: $($bypassMatches[0])"
    }
}

# RunSnapshot field ownership.
#
# Every mutable field of RunSnapshot is `pub` (crates/claw-api/src/runtime.rs),
# so the compiler protects none of them. The live snapshot lives in
# `RunControl.snapshot`; `RunControl` is module-private and is not re-exported,
# so no other file can reach it -- the type system already confines the write
# surface to facade.rs. What it does NOT confine is which function inside that
# file may write. Commit 0057551 gave the fields an explicit ownership model
# (Keep/Set/Clear intents plus `owned_lifecycle_state` as the single arbitration
# point), and that model has no guard: a new write path is just one line that
# compiles. This rule makes the publisher set machine-checked.
#
# Known holes this gate deliberately does NOT close -- do not "fix" any of them
# by widening the whitelist; each needs a different kind of guard:
#   * `RunSnapshot { .. }` literals (facade.rs:1611 and :4091) can set any
#     field. A field-assignment regex cannot and should not stop construction;
#     every new construction point is its own review item.
#   * `prepare_volatile_token` (facade.rs:3521) copies `snapshot.state` into
#     `RuntimeEvent.state` with no arbitration. Harmless today because
#     session.rs keeps Token events out of durable storage, but making tokens
#     durable -- or making any consumer gate on `event.state` -- is an
#     unguarded bypass. That needs a behavioural guard (a test asserting a Token
#     event's state always equals the current snapshot state), which no script
#     rule can express.
#   * A whole-guard replacement (`*guard = ..`) would need its own pattern; the
#     `&mut` alias pattern below is the cheapest way to keep the field-name
#     regex meaningful, because an alias would let a writer name the guard
#     anything and defeat it.
$snapshotOwnerFile = "crates/claw-runtime/src/facade.rs"
# Fields arbitrated by the ownership model (state, pending_action, messages),
# the projections derived from that arbitration (recovery_required,
# ack_required, error, ecc), and the two bookkeeping values every publisher
# stamps in the same breath (sequence drives stale-event rejection, updated_at
# drives task projections). started_at and the identity fields are set by
# construction and are never reassigned.
$snapshotOwnedFields = @(
    "state",
    "sequence",
    "messages",
    "pending_action",
    "error",
    "recovery_required",
    "ack_required",
    "ecc",
    "updated_at"
)
# The complete set of production functions allowed to write the live snapshot.
$snapshotOwnerFunctions = @(
    "acknowledge",
    "acknowledge_managed",
    # The 2026-11-16 P0 fix extracted the acknowledge_managed spawn body into
    # this function verbatim (bounded retry added around it); the snapshot
    # write moved with it, so the publisher set follows the rename.
    "acknowledge_attempt",
    "finish_acknowledged_control",
    "enter_event_recovery",
    "persist_runtime_event",
    "shutdown_control_after_grace",
    "spawn_agent_run",
    "spawn_event_worker"
)

$snapshotOwnerPath = Join-Path $rootPath $snapshotOwnerFile
if (Test-Path -LiteralPath $snapshotOwnerPath -PathType Leaf) {
    $lines = @(Get-Content -LiteralPath $snapshotOwnerPath)
    # The test region starts at the first `#[cfg(test)]` that gates a MODULE.
    # facade.rs also has item-level `#[cfg(test)]` items (a hook struct near the
    # top, a struct field, an install fn), so cutting at the first attribute of
    # any kind would skip ~4000 lines of production code and quietly make this
    # whole gate vacuous.
    $productionEnd = $lines.Count
    for ($index = 0; $index -lt $lines.Count; $index++) {
        if ($lines[$index] -match '^\s*#\[cfg\(test\)\]\s*$') {
            $nextLine = if ($index + 1 -lt $lines.Count) { $lines[$index + 1] } else { "" }
            if ($nextLine -match '^\s*(pub(\([^)]*\))?\s+)?mod\s') {
                $productionEnd = $index
                break
            }
        }
    }
    $unownedWrites = New-Object System.Collections.Generic.List[string]
    $snapshotAliases = New-Object System.Collections.Generic.List[string]
    $enclosingFunction = $null
    for ($index = 0; $index -lt $productionEnd; $index++) {
        $line = $lines[$index]
        # Closures are lexically nested, so the innermost `fn` seen so far is the
        # enclosing function of any write below it.
        if ($line -match '^\s*(pub(\([^)]*\))?\s+)?(const\s+)?(async\s+)?(unsafe\s+)?fn\s+([A-Za-z0-9_]+)') {
            $enclosingFunction = $Matches[6]
        }
        $location = "${snapshotOwnerFile}:$($index + 1)"
        $enclosing = if ([string]::IsNullOrEmpty($enclosingFunction)) { "<no enclosing fn>" } else { $enclosingFunction }
        if ($line -match '&mut\s+[\w.]*\bsnapshot\b') {
            $snapshotAliases.Add("${location}: $enclosing binds a mutable alias of the live snapshot, which would defeat the field-ownership check below")
        }
        foreach ($field in $snapshotOwnedFields) {
            # `snapshot.<field> = ` covers the dominant form; the chained form
            # covers writes made straight through the guard.
            if ($line -match "snapshot\.$field\s*=[^=]" -or
                $line -match "\.snapshot\.lock\(\)\.await\.$field\s*=[^=]") {
                if ($snapshotOwnerFunctions -notcontains $enclosingFunction) {
                    $unownedWrites.Add("${location}: $enclosing is not a RunSnapshot publisher but writes snapshot.${field}: $($line.Trim())")
                }
            }
        }
    }
    if ($unownedWrites.Count -gt 0) {
        Add-Violation "live RunSnapshot written outside a known publisher: $($unownedWrites[0])"
    }
    if ($snapshotAliases.Count -gt 0) {
        Add-Violation "live RunSnapshot aliased through &mut: $($snapshotAliases[0])"
    }
}
else {
    Add-Violation "runtime facade is missing, so RunSnapshot field ownership cannot be checked: $snapshotOwnerFile"
}

# High-risk mutation paths must remain behind the runtime governance boundary.
# The compatibility commands are allowed only because their RuntimeFacade
# methods fail closed and create a durable proposal; presentation code may not
# call controller activation or mutate profiles directly.
$activeSourceRoots = @(
    (Join-Path $rootPath "crates/claw-gui/src-tauri/src"),
    (Join-Path $rootPath "crates/claw-gui/src"),
    (Join-Path $rootPath "crates/claw-tui/src")
)
foreach ($sourceRoot in $activeSourceRoots) {
    if (-not (Test-Path -LiteralPath $sourceRoot -PathType Container)) { continue }
    $rgSourceRoot = $sourceRoot -replace '\\', '/'
    $matches = Invoke-RgSearch @("-n", "--glob", '*.rs', "--glob", '*.tsx', "--glob", '*.ts', "--glob", '!**/tests/**', "--glob", '!**/__tests__/**', "--glob", '!**/facade.rs', "--glob", '!**/controller.rs', "--glob", '!**/commands/config.rs', "--glob", '!**/commands/tools.rs', "--glob", '!**/commands/governance.rs', "--glob", '!**/governance.rs', "--", 'controller\.activate\(|\.set_model\(|\.set_agent_tool_profile\(', $rgSourceRoot)
    if ($matches.Count -gt 0) {
        Add-Violation "presentation layer contains a direct high-risk mutation path: $($matches[0])"
    }
}

$forbiddenAutoApply = @(
    'auto[_ -]?apply.*(prompt|model|permission|plugin|source)',
    'automatically.*(enable|grant|activate).*permission',
    'download.*(plugin|script).*execute'
)
foreach ($pattern in $forbiddenAutoApply) {
    $rgCratesRoot = ((Join-Path $rootPath "crates") -replace '\\', '/')
    $matches = Invoke-RgSearch @("-n", "-i", "--glob", '!docs/archive/**', "--glob", '!**/tests/**', "--glob", '!**/__tests__/**', "--", $pattern, $rgCratesRoot)
    if ($matches.Count -gt 0) {
        Add-Violation "unsafe autonomous mutation pattern '$pattern' found: $($matches[0])"
    }
}

# Keep release-facing package metadata in one fail-closed implementation.  The
# governance gate only owns invocation and exit-code aggregation; it must not
# duplicate version or repository parsing rules.
$releaseMetadataScript = Join-Path $rootPath "scripts/check-release-metadata.ps1"
if (Test-Path -LiteralPath $releaseMetadataScript -PathType Leaf) {
    $releaseMetadataHost = Get-Command pwsh -ErrorAction SilentlyContinue
    if ($null -eq $releaseMetadataHost) {
        $releaseMetadataHost = Get-Command powershell -ErrorAction SilentlyContinue
    }
    if ($null -eq $releaseMetadataHost) {
        Add-Violation "release metadata check cannot run: neither pwsh nor powershell is available"
    }
    else {
        & $releaseMetadataHost.Source -NoProfile -File $releaseMetadataScript -Root $rootPath
        $releaseMetadataExitCode = $LASTEXITCODE
        if ($releaseMetadataExitCode -ne 0) {
            Add-Violation "release metadata check failed (exit code $releaseMetadataExitCode)"
        }
    }
}
else {
    Add-Violation "release metadata check script is missing: scripts/check-release-metadata.ps1"
}

if ($StrictGitState) {
    $inventoryArgs = @(
        "-NoProfile", "-File", (Join-Path $rootPath "scripts/check-workspace-inventory.ps1"),
        "-Root", $rootPath, "-StrictGitState", "-ListUntrackedFiles", "-MaxUntrackedFiles", "200"
    )
    & pwsh @inventoryArgs
    if ($LASTEXITCODE -ne 0) {
        Add-Violation "strict workspace inventory failed"
    }
}

if ($violations.Count -gt 0) {
    Write-Host "Governance check failed:" -ForegroundColor Red
    foreach ($violation in $violations) {
        Write-Host " - $violation" -ForegroundColor Red
    }
    exit 1
}

Write-Host "Governance check passed." -ForegroundColor Green
exit 0
