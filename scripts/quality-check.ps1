# Evidence-producing Claw quality gate.
#
# A release is VERIFIED only when every hard gate runs and passes against a
# clean commit. Partial stages remain useful locally, but cannot attest a
# release because omitted gates are recorded as NotRun.

param(
    [ValidateSet("quick", "core", "workspace", "recovery", "security", "profiles", "hardware", "gui", "governance", "hygiene", "all")]
    [string]$Stage = "all",

    [switch]$ListStages,
    [switch]$InContainer,
    [string]$Image,
    [switch]$PlanOnly,
    [switch]$AdvisoryFormat,
    [switch]$StrictGitState,
    [switch]$SkipAudit,
    [switch]$Report,
    [string]$ReportDir = ".sisyphus\evidence",
    [switch]$QuietAdvisory,
    [switch]$QuietAudit,
    [string]$CargoTargetDir = "",
    [switch]$CleanupCargoTarget,
    [switch]$ReuseCargoTarget,
    [string]$LogDir = ".tmp\quality",
    [int]$LogTailLines = 80,
    [ValidateRange(1, 200)]
    [int]$InventoryUntrackedFileLimit = 25
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}


Import-Module (Join-Path $PSScriptRoot 'quality-contracts.psm1') -Force

$CategoryWeights = [ordered]@{
    Software        = 20
    Recovery        = 20
    Security        = 20
    PortabilitySize = 15
    HardwareContract = 15
    Maintainability = 10
}

$script:MaxStepLogBytes = 4MB
$script:QualityEvidenceSchemaVersion = 2
$script:ManagedEvidenceRelativeRoot = ".sisyphus\evidence"
$script:ManagedLogRelativeRoot = ".tmp\quality"
# Both uv gates and the toolchain probe use the selected exact interpreter pin.
# CI and local pins are distinct and recorded in evidence; their results are
# not interchangeable.
$script:EmbodiedPythonVersionCi = "3.15.2"
$script:EmbodiedPythonVersionLocal = "3.15.0b1"
$script:EmbodiedPythonVersion = if ($env:CI -eq "true") { $script:EmbodiedPythonVersionCi } else { $script:EmbodiedPythonVersionLocal }

# Same-run test attribution: the gates below re-execute test binaries that
# `test-workspace` (cargo test --locked --workspace --no-fail-fast, default
# features, same registered Cargo cache) already ran earlier in the SAME run —
# the run loop processes steps in definition order and Get-StageOrder "all"
# puts the workspace stage first. Instead of executing the same binary a
# second time, the row references the source gate's execution from this run:
# it inherits the source log/hash/exit code, verifies from that log that the
# exact section (and, where the gate used a filter, the filtered test lines)
# actually executed, and records in its Note that it is a reference row, not
# an independent run. Fallback: if the source gate did not run in this run
# (partial stage), or its log cannot prove the section executed, the
# gate executes its own command as before - attribution never fabricates a
# pass and never silently widens what was verified.
# A failed source gate propagates its failure without executing it again.
#   SectionKind : cargo's "Running <kind>" token, matched slash-normalized
#                 (cargo prints src\lib.rs on Windows, src/lib.rs on Linux)
#   SectionBin  : exact Cargo target name before its artifact hash; hyphens
#                 and underscores are normalized by the shared parser
#   Filter      : the gate's cargo test-name filter, if any; matched with the
#                 same substring semantics cargo applies to test names
$script:AttributionSources = [ordered]@{
    "runtime-services-recovery-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "tests/runtime_services.rs"
        SectionBin = "runtime_services"
        Filter = $null
        RequiredTests = @()
    }
    "graph-recovery-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "unittests src/lib.rs"
        SectionBin = "claw_runtime"
        Filter = "graph::tests"
        RequiredTests = @()
    }
    "state-backup-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "unittests src/lib.rs"
        SectionBin = "claw_runtime"
        Filter = "backup::tests"
        RequiredTests = @()
    }
    "config-preimage-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "unittests src/lib.rs"
        SectionBin = "claw_config"
        Filter = "preimage"
        RequiredTests = @()
    }
    "file-preimage-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "unittests src/lib.rs"
        SectionBin = "claw_tools"
        Filter = "overwrite_retains_exact_preimage_backup"
        RequiredTests = @()
    }
    "security-boundary-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "tests/anti_regression_test.rs"
        SectionBin = "anti_regression_test"
        Filter = "security"
        RequiredTests = @()
    }
    "sandbox-boundary-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "unittests src/lib.rs"
        SectionBin = "claw_sandbox"
        Filter = $null
        RequiredTests = @()
    }
    "audit-chain-contract" = @{
        SourceGate = "test-workspace"
        SectionKind = "unittests src/lib.rs"
        SectionBin = "claw_tools"
        Filter = "audit"
        RequiredTests = @()
    }
}
# Only artifacts this script publishes are eligible for evidence retention.
foreach ($contract in @(Get-RuntimeContractDefinitions)) {
    $script:AttributionSources[$contract.Name] = @{
        SourceGate = if ($Stage -eq 'all') { 'runtime-all-contracts' } else { "runtime-$($contract.Group)-contracts" }
        SectionKind = $contract.SectionKind
        SectionBin = $contract.SectionBin
        Filter = $null
        RequiredTests = $contract.RequiredTests
    }
}
# `aborted-` records are the exception-path receipts (see Write-AbortedRunRecord);
# they are named so a consumer globbing `quality-check-*.json` cannot mistake an
# aborted run for a completed report.
$script:EvidenceArtifactNamePattern = '^(?:quality-check-|aborted-)(?<runId>\d{8}-\d{9}-[0-9a-fA-F]{32})\.(?:md|json)$'

# An aborted run used to leave nothing at all: the temporary evidence files are
# removed in `finally`, so a run killed by an assertion (Cargo target marker,
# evidence capacity, path chain) was indistinguishable from a run that never
# happened. This writes one small receipt next to the normal evidence so the
# abort is visible without pretending the run produced a report. It is written
# with the same single-shot write used for the markdown report, and any failure
# to write it is reported rather than replacing the original error.
function Write-AbortedRunRecord {
    param(
        [Parameter(Mandatory = $true)][string]$ReportDir,
        [Parameter(Mandatory = $true)][string]$RunId,
        [Parameter(Mandatory = $true)][string]$Stage,
        [Parameter(Mandatory = $true)][DateTimeOffset]$StartedUtc,
        [Parameter(Mandatory = $true)][string]$Reason,
        [AllowNull()]$Gates
    )

    $record = [ordered]@{
        schemaVersion = $script:QualityEvidenceSchemaVersion
        completed     = $false
        aborted       = $true
        runId         = $RunId
        runStartedUtc = $StartedUtc.ToString("o")
        abortedUtc    = [DateTimeOffset]::UtcNow.ToString("o")
        stage         = $Stage
        status        = "ABORTED"
        reason        = $Reason
        gates         = @($Gates)
    }
    $path = Join-Path $ReportDir ("aborted-{0}.json" -f $RunId)
    try {
        [System.IO.File]::WriteAllText(
            $path,
            ($record | ConvertTo-Json -Depth 6),
            [System.Text.UTF8Encoding]::new($false)
        )
    } catch {
        Write-Warning ("Unable to record the aborted quality run at '{0}': {1}" -f $path, $_.Exception.Message)
        return
    }
    Write-Host ("Aborted run recorded: {0}" -f $path) -ForegroundColor Yellow
}

function New-Step {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][string]$Stage,
        [Parameter(Mandatory = $true)][string]$Category,
        [Parameter(Mandatory = $true)][string[]]$Command,
        [bool]$Required = $true,
        [string]$Note = "",
        [bool]$RequireTestExecution = $false,
        [ValidateSet("Cargo", "Unittest", "Vitest")][string]$TestFramework = "Cargo",
        [ValidateSet("Any", "Linux")][string]$RequiredPlatform = "Any"
    )

    $releaseRequired = $Required -and $Stage -ne "quick" -and $Stage -ne "core"
    [pscustomobject]@{
        Name     = $Name
        Stage    = $Stage
        Category = $Category
        Command  = $Command
        Required = $releaseRequired
        Note     = $Note
        RequireTestExecution = $RequireTestExecution
        TestFramework = $TestFramework
        RequiredPlatform = $RequiredPlatform
    }
}

function Get-StrictClippyCommand {
    $base = @("cargo", "clippy", "--locked", "--workspace", "--all-targets", "--", "-D", "warnings")
    $isWindowsHost = ($PSVersionTable.PSEdition -eq "Desktop") -or
        ($PSVersionTable.Platform -eq "Win32NT") -or $IsWindows

    if ((Get-Command rustup -ErrorAction SilentlyContinue) -and $isWindowsHost) {
        $toolchains = & rustup toolchain list 2>$null
        if ($toolchains -match "(?:^|\s)1\.99\.1-x86_64-pc-windows-gnu(?:\s|\(|$)") {
            return @(
                "rustup", "run", "1.99.1-x86_64-pc-windows-gnu",
                "cargo", "clippy", "--locked", "--workspace", "--all-targets", "--", "-D", "warnings"
            )
        }
    }

    return $base
}

function Get-CargoFmtCommand {
    $base = @("cargo", "fmt", "--all", "--", "--check")
    $isWindowsHost = ($PSVersionTable.PSEdition -eq "Desktop") -or
        ($PSVersionTable.Platform -eq "Win32NT") -or $IsWindows

    if ((Get-Command rustup -ErrorAction SilentlyContinue) -and $isWindowsHost) {
        $toolchains = & rustup toolchain list 2>$null
        if ($toolchains -match "(?:^|\s)1\.99\.1-x86_64-pc-windows-gnu(?:\s|\(|$)") {
            return @(
                "rustup", "run", "1.99.1-x86_64-pc-windows-gnu",
                "cargo", "fmt", "--all", "--", "--check"
            )
        }
    }

    return $base
}

function Get-NpmCommand {
    $isWindowsHost = ($PSVersionTable.PSEdition -eq "Desktop") -or
        ($PSVersionTable.Platform -eq "Win32NT") -or $IsWindows
    if ($isWindowsHost) {
        $npmCmd = Get-Command npm.cmd -ErrorAction SilentlyContinue
        if ($npmCmd) {
            return $npmCmd.Source
        }
    }

    return "npm"
}

function Get-DependencyBoundaryCommand {
    param(
        [Parameter(Mandatory = $true)][string]$Profile,
        [Parameter(Mandatory = $true)][string]$ForbiddenPattern
    )

    $command = @"
& {
    `$tree = & cargo tree --locked -p claw --no-default-features --features '$Profile' -e features,no-dev 2>&1
    `$tree | ForEach-Object { Write-Output `$_ }
    if (`$LASTEXITCODE -ne 0) { exit `$LASTEXITCODE }
    if (`$tree | Select-String -Pattern '$ForbiddenPattern') {
        Write-Error '$Profile contains a forbidden dependency or feature'
        exit 1
    }
}
"@
    return @("pwsh", "-NoProfile", "-Command", $command)
}

function Get-StepDefinitions {
    $fmtRequired = -not [bool]$AdvisoryFormat
    $fmtNote = if ($fmtRequired) {
        "required format gate"
    } else {
        "format was explicitly downgraded; release status will be UNVERIFIED"
    }

    $workspaceInventoryCommand = @("pwsh", "-NoProfile", "-File", "scripts/check-workspace-inventory.ps1")
    if ($StrictGitState) {
        $workspaceInventoryCommand += @(
            "-StrictGitState",
            "-ListUntrackedFiles",
            "-MaxUntrackedFiles",
            "$InventoryUntrackedFileLimit"
        )
    }

    $npm = Get-NpmCommand

    $rustAuditCommand = @("cargo", "audit", "--no-fetch")
    if ($env:CLAW_VERIFY -eq "1") {
        $rustAuditCommand += @("--db", "/opt/fsq-verification/advisory-db")
    }

    return @(
        New-Step "check-runtime" "quick" "Software" @(
            "cargo", "check", "--locked", "-p", "claw-runtime", "--all-targets"
        )
        New-Step "check-tui" "quick" "Software" @(
            "cargo", "check", "--locked", "-p", "claw-tui", "--all-targets"
        )

        New-Step "test-runtime" "core" "Software" @("cargo", "test", "--locked", "-p", "claw-runtime") -RequireTestExecution $true
        New-Step "test-tui" "core" "Software" @("cargo", "test", "--locked", "-p", "claw-tui") -RequireTestExecution $true
        New-Step "test-providers" "core" "Software" @("cargo", "test", "--locked", "-p", "claw-providers") -RequireTestExecution $true
        New-Step "test-root" "core" "Software" @("cargo", "test", "--locked", "-p", "claw") -RequireTestExecution $true

        # Native workspace tests embed the frontend through tauri::generate_context!.
        New-Step "gui-install" "gui" "Software" @(
            $npm, "--prefix", "crates/claw-gui", "ci", "--ignore-scripts"
        )
        New-Step "gui-build" "gui" "Software" @(
            $npm, "--prefix", "crates/claw-gui", "run", "build"
        )

        New-Step "check-workspace" "workspace" "Software" @(
            "cargo", "check", "--locked", "--workspace", "--all-targets"
        )
        New-Step "clippy-workspace-strict" "workspace" "Maintainability" (Get-StrictClippyCommand)
        New-Step "test-workspace" "workspace" "Software" @("cargo", "test", "--locked", "--workspace", "--no-fail-fast") -RequireTestExecution $true
        New-Step "python-embodied-lock" "workspace" "Software" @(
            "uv", "lock", "--locked", "--offline", "--no-python-downloads", "--project", "tools/embodied", "--python", $script:EmbodiedPythonVersion
        )
        New-Step "python-embodied-test" "workspace" "Software" @(
            "uv", "run", "--no-project", "--offline", "--no-python-downloads", "--python", $script:EmbodiedPythonVersion,
            "python", "-B", "-m", "unittest", "discover", "-s", "tools/embodied/tests"
        ) -RequireTestExecution $true -TestFramework Unittest

        New-Step "graph-recovery-contract" "recovery" "Recovery" @(
            "cargo", "test", "--locked", "-p", "claw-runtime", "--lib", "graph::tests"
        ) -RequireTestExecution $true
        New-Step "state-backup-contract" "recovery" "Recovery" @(
            "cargo", "test", "--locked", "-p", "claw-runtime", "--lib", "backup::tests"
        ) -RequireTestExecution $true
        New-Step "runtime-services-recovery-contract" "recovery" "Recovery" @(
            "cargo", "test", "--locked", "-p", "claw-runtime", "--test", "runtime_services"
        ) -RequireTestExecution $true
        New-Step "config-preimage-contract" "recovery" "Recovery" @(
            "cargo", "test", "--locked", "-p", "claw-config", "--lib", "preimage"
        ) -RequireTestExecution $true
        New-Step "file-preimage-contract" "recovery" "Recovery" @(
            "cargo", "test", "--locked", "-p", "claw-tools", "--lib", "overwrite_retains_exact_preimage_backup"
        ) -RequireTestExecution $true

        New-Step "security-boundary-contract" "security" "Security" @(
            "cargo", "test", "--locked", "-p", "claw", "--test", "anti_regression_test", "security"
        ) -RequireTestExecution $true
        New-Step "sandbox-boundary-contract" "security" "Security" @(
            "cargo", "test", "--locked", "-p", "claw-sandbox", "--lib"
        ) -RequireTestExecution $true
        New-Step "audit-chain-contract" "security" "Security" @(
            "cargo", "test", "--locked", "-p", "claw-tools", "--lib", "audit"
        ) -RequireTestExecution $true

        New-Step "check-minimal-profile" "profiles" "PortabilitySize" @(
            "cargo", "check", "--locked", "-p", "claw", "--all-targets",
            "--no-default-features", "--features", "minimal"
        )
        New-Step "test-minimal-profile" "profiles" "PortabilitySize" @(
            "cargo", "test", "--locked", "-p", "claw", "--bins", "--tests",
            "--no-default-features", "--features", "minimal"
        ) -RequireTestExecution $true
        New-Step "check-linux-embedded-profile" "profiles" "PortabilitySize" @(
            "cargo", "check", "--locked", "-p", "claw", "--all-targets",
            "--profile", "embedded-release", "--no-default-features", "--features", "linux-embedded"
        )
        New-Step "test-linux-embedded-profile" "profiles" "PortabilitySize" @(
            "cargo", "test", "--locked", "-p", "claw", "--bins", "--tests",
            "--no-default-features", "--features", "linux-embedded"
        ) -RequireTestExecution $true
        New-Step "minimal-dependency-boundary" "profiles" "PortabilitySize" (
            Get-DependencyBoundaryCommand "minimal" (
                'claw-providers|claw-tui|claw-telegram|claw-channels|claw-sandbox|' +
                'claw-device-bridge|claw-platform|reqwest v|keyring v|claw-tools feature "shell"'
            )
        )
        New-Step "embedded-dependency-boundary" "profiles" "PortabilitySize" (
            Get-DependencyBoundaryCommand "linux-embedded" (
                'claw-providers|claw-tui|claw-telegram|claw-channels|claw-sandbox|' +
                'reqwest v|keyring v|claw-tools feature "shell"'
            )
        )

        # One command/feature/platform definition shared with the required Linux CI job.
        $runtimeGroups = if ($Stage -eq 'all') { @('all') } else { @('execution','skills','media','storage') }
        foreach ($group in $runtimeGroups) {
            $stage = if ($group -in @('media','storage')) { 'recovery' } else { 'hardware' }
            $category = if ($group -in @('media','storage')) { 'Recovery' } else { 'HardwareContract' }
            New-Step "runtime-$group-contracts" $stage $category @(
                "pwsh", "-NoProfile", "-File", "scripts/check-test-execution.ps1", "-Group", $group
            ) -Required $IsLinux -RequireTestExecution $true -RequiredPlatform Linux
        }
        foreach ($contract in @(Get-RuntimeContractDefinitions)) {
            New-Step $contract.Name $contract.Stage $contract.Category @(
                "pwsh", "-NoProfile", "-File", "scripts/check-test-execution.ps1", "-Name", $contract.Name
            ) -Required $IsLinux -RequireTestExecution $true -TestFramework Cargo -RequiredPlatform Linux -Note "required on Linux; other hosts record explicit NotRun"
        }
        # Deploy-script contracts share one definition (scripts/check-deploy-
        # contracts.ps1) with the CI hardware-contracts job: bash -n on the four
        # scripts/deploy/*.sh scripts, shellcheck at warning severity when a
        # shellcheck binary exists (registered honestly when it does not), and
        # the test-health-probe.sh regression self-test. Advisory here (microduck
        # precedent above) so a host without bash records a NotRun row instead of
        # poisoning the hardware stage; the run loop below turns that case into
        # NotRun explicitly, and CI runs the same definition as a required step.
        New-Step "deploy-script-contracts" "hardware" "HardwareContract" @(
            "pwsh", "-NoProfile", "-File", "scripts/check-deploy-contracts.ps1"
        ) $false "shared with CI hardware-contracts job; bash missing -> advisory NotRun"
        New-Step "microduck-build-cache-contracts" "hardware" "HardwareContract" @(
            "python3", "-B", "integrations/microduck/test_build_cache.py"
        ) -Required $IsLinux -RequiredPlatform Linux -Note "compiler/cache path contracts; no Rust compilation or physical device"

        New-Step "gui-typecheck" "gui" "Software" @(
            $npm, "--prefix", "crates/claw-gui", "run", "typecheck"
        )
        New-Step "gui-lint" "gui" "Software" @(
            $npm, "--prefix", "crates/claw-gui", "run", "lint"
        )
        New-Step "gui-test" "gui" "Software" @(
            $npm, "--prefix", "crates/claw-gui", "test", "--", "--run"
        ) -RequireTestExecution $true -TestFramework Vitest
        New-Step "gui-audit" "gui" "Security" @(
            "pwsh", "-NoProfile", "-File", "scripts/gui-audit.ps1"
        ) $true "Full development audit is checked against the tracked, expiring advisory exceptions."
        New-Step "gui-audit-production" "gui" "Security" @(
            "pwsh", "-NoProfile", "-File", "scripts/gui-audit.ps1", "-Production"
        )
        New-Step "ui-ux-score" "gui" "Software" @(
            "pwsh", "-NoProfile", "-File", "scripts/check-ui-ux.ps1", "-Root", "."
        )
        New-Step "ui-ux-scorecard-contract" "gui" "Software" @(
            "pwsh", "-NoProfile", "-File", "tests/quality_ui_ux.ps1"
        )

        New-Step "governance-contract" "governance" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "scripts/check-governance.ps1", "-StrictGitState"
        )

        New-Step "diff-whitespace" "hygiene" "Maintainability" @("git", "diff", "--check")
        New-Step "diff-staged-whitespace" "hygiene" "Maintainability" @("git", "diff", "--cached", "--check")
        New-Step "cargo-target-reuse-contract" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "tests/quality_target_reuse.ps1"
        )
        New-Step "runtime-test-evidence-contract" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "tests/quality_runtime_contracts.ps1"
        )
        New-Step "test-execution-contract" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "tests/quality_test_execution.ps1"
        )
        New-Step "deploy-entrypoints-contract" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "tests/quality_deploy_entrypoints.ps1"
        )
        New-Step "root-hygiene" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "scripts/check-root-hygiene.ps1"
        )
        # 容器化门禁镜像钉值校验（本地门禁宿主是唯一执行点）：本地基座镜像 ID
        # 必须等于 docker/verify.Dockerfile 的 IMAGE-ID-PIN，且 verify 镜像层链
        # 以基座层为严格前缀——基座被重建或 tag 被重指在此 fail-closed 变红。
        # docker 命令或 daemon 不可用的宿主在 run loop 中显式 NotRun（与
        # deploy-script-contracts 的 bash 分支同款纪律），NotRun 不是通过。
        # CI 不接入：hosted runner 没有本地基座镜像，接入必红。
        New-Step "verify-image-pin" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-File", "tests/quality_verify_image.ps1"
        ) $true "CI runners have no local base image; the local gate host is the enforcement point"
        New-Step "workspace-inventory" "hygiene" "Maintainability" $workspaceInventoryCommand
        New-Step "fmt-check" "hygiene" "Maintainability" (Get-CargoFmtCommand) $fmtRequired $fmtNote
        # `pwsh -Command` does not inherit the exit code of the last native
        # command inside the script block, so this step used to report Pass no
        # matter what `cargo doc` did and the RUSTDOCFLAGS gate never fired.
        # The trailing `exit $LASTEXITCODE` is required, not decorative.
        New-Step "rustdoc-workspace" "hygiene" "Maintainability" @(
            "pwsh", "-NoProfile", "-Command",
            '& { $env:RUSTDOCFLAGS = ''-D warnings''; cargo doc --locked --workspace --no-deps; exit $LASTEXITCODE }'
        )
        New-Step "rust-audit-offline" "hygiene" "Security" $rustAuditCommand $true "cargo-audit reads Cargo.lock directly and has no --locked option"
    )
}

function Get-StageOrder {
    param([string]$RequestedStage)

    switch ($RequestedStage) {
        "quick" { return @("quick") }
        "core" { return @("quick", "core") }
        "workspace" { return @("workspace") }
        "recovery" { return @("recovery") }
        "security" { return @("security") }
        "profiles" { return @("profiles") }
        "hardware" { return @("hardware") }
        "gui" { return @("gui") }
        "governance" { return @("governance") }
        "hygiene" { return @("hygiene") }
        "all" { return @("workspace", "recovery", "security", "profiles", "hardware", "gui", "governance", "hygiene") }
    }
}

function Format-Command {
    param([string[]]$Command)

    return ($Command | ForEach-Object {
        if ($_ -match "\s") { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
    }) -join " "
}

function Normalize-QualityPath {
    param([Parameter(Mandatory = $true)][string]$Path)

    try {
        $resolved = [System.IO.Path]::GetFullPath($Path)
    }
    catch {
        throw "Unable to resolve quality path '$Path': $($_.Exception.Message)"
    }
    $pathRoot = [System.IO.Path]::GetPathRoot($resolved)
    if ($resolved.Length -gt $pathRoot.Length) {
        return $resolved.TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
    }
    return $resolved
}

function Test-QualityPathWithin {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Root
    )

    $normalizedPath = Normalize-QualityPath $Path
    $normalizedRoot = Normalize-QualityPath $Root
    $prefix = if ($normalizedRoot.EndsWith([System.IO.Path]::DirectorySeparatorChar) -or
        $normalizedRoot.EndsWith([System.IO.Path]::AltDirectorySeparatorChar)) {
        $normalizedRoot
    }
    else {
        $normalizedRoot + [System.IO.Path]::DirectorySeparatorChar
    }
    return $normalizedPath.Equals($normalizedRoot, [System.StringComparison]::OrdinalIgnoreCase) -or
        $normalizedPath.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

function Assert-QualityPathChain {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$RepositoryRoot
    )

    $normalizedPath = Normalize-QualityPath $Path
    $normalizedRoot = Normalize-QualityPath $RepositoryRoot
    if (-not (Test-QualityPathWithin -Path $normalizedPath -Root $normalizedRoot)) {
        throw "Quality path must remain inside the canonical repository root: $normalizedPath"
    }

    $current = [System.IO.DirectoryInfo]::new($normalizedPath)
    $reachedRoot = $false
    while ($null -ne $current) {
        $currentPath = Normalize-QualityPath $current.FullName
        if (Test-Path -LiteralPath $currentPath) {
            # -Force：容器化门禁下（Docker Desktop bind mount）嵌套挂载的父目录
            # （如 /repo/.sisyphus）带 Hidden 属性；不带 -Force 的 Get-Item 会把
            # 它误判为不存在。这里校验的是存在性/目录性/非重解析点，隐藏属性
            # 不改变校验语义。宿主侧无隐藏仓库路径，行为不变。
            $item = Get-Item -LiteralPath $currentPath -Force -ErrorAction Stop
            if (-not $item.PSIsContainer) {
                throw "Quality path component is not a directory: $currentPath"
            }
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Quality path must not traverse a reparse point: $currentPath"
            }
        }
        if ([System.String]::Equals($currentPath, $normalizedRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
            $reachedRoot = $true
            break
        }
        $parent = $current.Parent
        if ($null -eq $parent -or
            [System.String]::Equals($parent.FullName, $current.FullName, [System.StringComparison]::OrdinalIgnoreCase)) {
            break
        }
        $current = $parent
    }
    if (-not $reachedRoot) {
        throw "Quality path chain did not reach the canonical repository root: $normalizedPath"
    }
}

function Resolve-ManagedQualityPath {
    param(
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [Parameter(Mandatory = $true)][string]$RequestedPath,
        [Parameter(Mandatory = $true)][string]$ManagedRelativeRoot,
        [Parameter(Mandatory = $true)][string]$Label
    )

    $canonicalRepositoryRoot = Normalize-QualityPath $RepositoryRoot
    $managedRoot = Normalize-QualityPath (Join-Path $canonicalRepositoryRoot $ManagedRelativeRoot)
    $candidate = if ([string]::IsNullOrWhiteSpace($RequestedPath)) {
        $managedRoot
    }
    elseif ([System.IO.Path]::IsPathRooted($RequestedPath)) {
        $RequestedPath
    }
    else {
        Join-Path $canonicalRepositoryRoot $RequestedPath
    }
    $resolved = Normalize-QualityPath $candidate
    if (-not (Test-QualityPathWithin -Path $resolved -Root $managedRoot)) {
        throw "$Label must remain inside the managed repository path '$managedRoot': $resolved"
    }
    Assert-QualityPathChain -Path $resolved -RepositoryRoot $canonicalRepositoryRoot
    if (Test-Path -LiteralPath $resolved) {
        # -Force：容器化门禁下点开头目录（.tmp/.sisyphus）在 Linux 视图里带
        # Hidden 属性，不带 -Force 会被误判为不存在；目录性校验语义不变。
        $item = Get-Item -LiteralPath $resolved -Force -ErrorAction Stop
        if (-not $item.PSIsContainer) {
            throw "$Label must resolve to a directory: $resolved"
        }
    }
    return [pscustomobject]@{
        RequestedPath = $RequestedPath
        Path          = $resolved
        ManagedRoot   = $managedRoot
    }
}

function Get-StepLogPath {
    param($Step)

    if ([string]::IsNullOrWhiteSpace($script:QualityRunId)) {
        throw "quality run identifier is not initialized"
    }
    $runLogDir = Join-Path $LogDir $script:QualityRunId
    New-Item -ItemType Directory -Force -Path $runLogDir | Out-Null
    $safeName = ("{0}-{1}" -f $Step.Stage, $Step.Name) -replace "[^A-Za-z0-9_.-]", "_"
    return Join-Path $runLogDir ("{0}.log" -f $safeName)
}

function Prune-QualityArtifacts {
    param([Parameter(Mandatory = $true)][string]$Root, [Parameter(Mandatory = $true)][string]$CurrentRunId)
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) { return }
    try {
        $rootItem = Get-Item -LiteralPath $Root -ErrorAction Stop
        if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "quality artifact root is a reparse point: $Root"
        }
        $rootFull = [System.IO.Path]::GetFullPath($rootItem.FullName).TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
        # Only directories emitted by this script are eligible for retention.
        # Leave operator-created or otherwise unknown content untouched even
        # when it happens to live below .tmp\quality.
        $runIdPattern = '^\d{8}-\d{9}-[0-9a-fA-F]{32}$'
        $dirs = @(Get-ChildItem -LiteralPath $rootFull -Directory -Force -ErrorAction Stop |
            Where-Object { $_.Name -match $runIdPattern } |
            Sort-Object LastWriteTimeUtc -Descending)
    } catch {
        throw "Unable to safely enumerate quality artifacts under '$Root': $($_.Exception.Message)"
    }
    $cutoff = [DateTime]::UtcNow.AddDays(-14)
    $keep = @{}
    for ($index = 0; $index -lt [Math]::Min(20, $dirs.Count); $index++) {
        $keep[$dirs[$index].FullName] = $true
    }
    foreach ($dir in $dirs) {
        if ($dir.LastWriteTimeUtc -ge $cutoff) { $keep[$dir.FullName] = $true }
    }
    foreach ($dir in $dirs) {
        if ($dir.Name -eq $CurrentRunId -or $keep.ContainsKey($dir.FullName)) { continue }
        if (($dir.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to delete reparse-point quality artifact directory: $($dir.FullName)"
        }
        try {
            $resolved = [System.IO.Path]::GetFullPath($dir.FullName)
        } catch {
            throw "Unable to resolve quality artifact directory '$($dir.FullName)': $($_.Exception.Message)"
        }
        $prefix = $rootFull + [System.IO.Path]::DirectorySeparatorChar
        if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to delete quality artifact outside '$rootFull': $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction Stop
    }
}

# `.sisyphus\evidence` also accumulated unbounded: every run published a flat
# `quality-check-<runId>.{md,json}` pair and nothing ever reclaimed them, so the
# only reclamation path was the 64 MiB preflight throw in Assert-EvidenceCapacity
# -- which runs before any gate and therefore made the whole run unable to start.
# Retention mirrors Prune-QualityArtifacts (newest 20 runs union newest 14 days)
# but is restricted to artifacts this script itself publishes. Operator-created
# evidence next to them (ledger directories, hand-written reports) is never
# matched and never deleted.
function Prune-EvidenceArtifacts {
    param([Parameter(Mandatory = $true)][string]$Root, [Parameter(Mandatory = $true)][string]$CurrentRunId)
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) { return }
    try {
        $rootItem = Get-Item -LiteralPath $Root -ErrorAction Stop
        if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "evidence root is a reparse point: $Root"
        }
        $rootFull = [System.IO.Path]::GetFullPath($rootItem.FullName).TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
        # Top level only: this script never writes evidence into subdirectories,
        # so a recursive scan would only widen the deletion surface.
        $files = @(Get-ChildItem -LiteralPath $rootFull -File -Force -ErrorAction Stop |
            Where-Object { $_.Name -match $script:EvidenceArtifactNamePattern })
    } catch {
        throw "Unable to safely enumerate quality evidence under '$Root': $($_.Exception.Message)"
    }

    $cutoff = [DateTime]::UtcNow.AddDays(-14)
    $runs = @{}
    foreach ($file in $files) {
        $runId = [regex]::Match($file.Name, $script:EvidenceArtifactNamePattern).Groups["runId"].Value
        $existing = $runs[$runId]
        if ($null -eq $existing -or $file.LastWriteTimeUtc -gt $existing) {
            $runs[$runId] = $file.LastWriteTimeUtc
        }
    }
    $keep = @{}
    $ordered = @($runs.GetEnumerator() | Sort-Object -Property Value -Descending)
    for ($index = 0; $index -lt [Math]::Min(20, $ordered.Count); $index++) {
        $keep[$ordered[$index].Key] = $true
    }
    foreach ($entry in $ordered) {
        if ($entry.Value -ge $cutoff) { $keep[$entry.Key] = $true }
    }

    foreach ($file in $files) {
        $runId = [regex]::Match($file.Name, $script:EvidenceArtifactNamePattern).Groups["runId"].Value
        if ($runId -eq $CurrentRunId -or $keep.ContainsKey($runId)) { continue }
        if (($file.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to delete reparse-point quality evidence file: $($file.FullName)"
        }
        try {
            $resolved = [System.IO.Path]::GetFullPath($file.FullName)
        } catch {
            throw "Unable to resolve quality evidence file '$($file.FullName)': $($_.Exception.Message)"
        }
        $prefix = $rootFull + [System.IO.Path]::DirectorySeparatorChar
        if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to delete quality evidence outside '$rootFull': $resolved"
        }
        Remove-Item -LiteralPath $resolved -Force -ErrorAction Stop
    }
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
        throw "Unable to measure evidence directory '$Root': $($_.Exception.Message)"
    }
    if ([double]$bytes -ge (64MB)) {
        throw "Evidence directory is at or above the 64 MiB safety limit; archive it manually before a full quality gate."
    }
}

function Invoke-Probe {
    param([Parameter(Mandatory = $true)][string[]]$Command)

    $exe = $Command[0]
    $probeArgs = if ($Command.Count -gt 1) {
        ,@($Command[1..($Command.Count - 1)])
    } else {
        @()
    }
    try {
        # Clear the inherited value first: $LASTEXITCODE persists across
        # statements, so leaving it in place can report the previous command's
        # status for this one. If it is still null afterwards the command never
        # produced a native exit code (not a native command, or it never
        # started), which is not success -- report the shell's "not found"
        # sentinel so toolchainComplete goes false instead of silently true.
        $global:LASTEXITCODE = $null
        $output = & $exe @probeArgs 2>&1 | Out-String
        $exitCode = if ($null -eq $LASTEXITCODE) { 127 } else { $LASTEXITCODE }
        return [pscustomobject]@{
            Command  = Format-Command $Command
            ExitCode = $exitCode
            Output   = $output.Trim()
        }
    } catch {
        return [pscustomobject]@{
            Command  = Format-Command $Command
            ExitCode = $null
            Output   = $_.Exception.Message
        }
    }
}

function Get-LockEvidence {
    param([Parameter(Mandatory = $true)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return [pscustomobject]@{
            Path   = $Path
            Status = "Missing"
            Sha256 = $null
        }
    }

    try {
        return [pscustomobject]@{
            Path   = $Path
            Status = "Present"
            Sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
        }
    } catch {
        return [pscustomobject]@{
            Path   = $Path
            Status = "Error"
            Sha256 = $null
        }
    }
}

$script:CargoTargetTaskId = "fsq-claw-action-software"
$script:CargoTargetMarkerName = ".fsq-claw-cargo-target-owner.json"
$script:MaxCargoTargetBytes = 8GB

function Read-CargoTargetMarker {
    param([Parameter(Mandatory = $true)][string]$TargetPath)

    $markerPath = Join-Path $TargetPath $script:CargoTargetMarkerName
    if (-not (Test-Path -LiteralPath $markerPath -PathType Leaf)) {
        throw "Cargo target directory has no ownership marker; refusing to use an existing directory: $TargetPath"
    }
    # -Force：所有权标记以点开头，Linux 视图（容器化门禁）带 Hidden 属性，
    # 不带 -Force 的 Get-Item 会误判为不存在；属性校验语义不变。
    $markerItem = Get-Item -LiteralPath $markerPath -Force -ErrorAction Stop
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
        throw "Cargo target inputs changed. Use -ReuseCargoTarget to retain this repository's owned cache, or -CleanupCargoTarget to rebuild it: $TargetPath"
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
        [switch]$Cleanup,
        [switch]$Reuse
    )

    if ($Cleanup -and $Reuse) { throw "Choose either -ReuseCargoTarget or -CleanupCargoTarget, not both." }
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
            $previousMarker = $null
            if ($Reuse) {
                Assert-CargoTargetRunMarker -Marker $existingMarker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId -InitialHead ([string]$existingMarker.initialHead) -CargoLockHash ([string]$existingMarker.cargoLockSha256)
                if ([string]$existingMarker.initialHead -cne $InitialHead -or [string]$existingMarker.cargoLockSha256 -cne $CargoLockHash) {
                    $markerPath = Join-Path $TargetPath $script:CargoTargetMarkerName
                    $beforeHash = (Get-FileHash -LiteralPath $markerPath -Algorithm SHA256).Hash
                    $previousMarker = $existingMarker | ConvertTo-Json -Depth 4 | ConvertFrom-Json
                    $existingMarker.initialHead = $InitialHead
                    $existingMarker.cargoLockSha256 = $CargoLockHash
                    Assert-CargoTargetRunMarker -Marker $existingMarker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId -InitialHead $InitialHead -CargoLockHash $CargoLockHash
                    $temporaryMarkerPath = Join-Path $TargetPath (".{0}.{1}.tmp" -f $script:CargoTargetMarkerName, [Guid]::NewGuid().ToString("N"))
                    try {
                        [System.IO.File]::WriteAllText($temporaryMarkerPath, ($existingMarker | ConvertTo-Json -Depth 4), [System.Text.UTF8Encoding]::new($false))
                        if ((Get-FileHash -LiteralPath $markerPath -Algorithm SHA256).Hash -cne $beforeHash) { throw "Cargo target marker changed during cache handoff." }
                        [System.IO.File]::Move($temporaryMarkerPath, $markerPath, $true)
                    }
                    finally {
                        if (Test-Path -LiteralPath $temporaryMarkerPath) { Remove-Item -LiteralPath $temporaryMarkerPath -Force }
                    }
                }
            }
            Assert-CargoTargetRunMarker -Marker $existingMarker -TargetPath $TargetPath -RepositoryRoot $RepositoryRoot -TaskId $TaskId -InitialHead $InitialHead -CargoLockHash $CargoLockHash
            return [pscustomobject]@{ Path = $TargetPath; MarkerPath = (Join-Path $TargetPath $script:CargoTargetMarkerName); PreviousMarker = $previousMarker }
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
    return [pscustomobject]@{ Path = $TargetPath; MarkerPath = $markerPath; PreviousMarker = $null }
}

function Get-RepositorySnapshot {
    $rootProbe = Invoke-Probe @("git", "rev-parse", "--show-toplevel")
    $canonicalRoot = $null
    if ($rootProbe.ExitCode -eq 0 -and $rootProbe.Output) {
        try {
            $candidateRoot = [System.IO.Path]::GetFullPath($rootProbe.Output.Trim())
            if (Test-Path -LiteralPath $candidateRoot -PathType Container) {
                $canonicalRoot = $candidateRoot
            }
        } catch {
            $canonicalRoot = $null
        }
    }
    $commitProbe = Invoke-Probe @("git", "rev-parse", "HEAD")
    $dirtyProbe = Invoke-Probe @("git", "status", "--porcelain=v1", "--untracked-files=normal")
    $commit = if ($commitProbe.ExitCode -eq 0 -and $commitProbe.Output) {
        $commitProbe.Output.Trim()
    } else {
        $null
    }
    $dirtyKnown = $dirtyProbe.ExitCode -eq 0
    $dirtyLines = if ($dirtyKnown -and $dirtyProbe.Output) {
        @($dirtyProbe.Output -split "\r?\n")
    } else {
        @()
    }

    [pscustomobject]@{
        Root            = $canonicalRoot
        RootProbe       = $rootProbe
        Commit          = $commit
        Dirty           = if ($dirtyKnown) { $dirtyLines.Count -gt 0 } else { $null }
        DirtyEntryCount = if ($dirtyKnown) { $dirtyLines.Count } else { $null }
        CommitProbe     = $commitProbe
        DirtyProbe      = [pscustomobject]@{
            Command  = $dirtyProbe.Command
            ExitCode = $dirtyProbe.ExitCode
        }
        Lockfiles       = @(
            Get-LockEvidence "Cargo.lock"
            Get-LockEvidence "crates/claw-gui/package-lock.json"
        )
    }
}

function Get-ToolVersionCommand {
    param(
        [Parameter(Mandatory = $true)][string[]]$GateCommand,
        [Parameter(Mandatory = $true)][ValidateSet("fmt", "clippy")][string]$Subcommand
    )

    $prefix = if ($GateCommand.Count -ge 3 -and
        $GateCommand[0] -eq "rustup" -and $GateCommand[1] -eq "run") {
        @("rustup", "run", $GateCommand[2])
    } else {
        @()
    }
    return @($prefix + @("cargo", $Subcommand, "--version"))
}

function Test-RepositorySnapshotStable {
    param(
        [AllowNull()]$Initial,
        [AllowNull()]$Current
    )

    if ($null -eq $Initial -or $null -eq $Current) {
        return $false
    }
    if ([string]::IsNullOrWhiteSpace($Initial.Root) -or
        [string]::IsNullOrWhiteSpace($Current.Root) -or
        -not [System.String]::Equals($Initial.Root, $Current.Root, [System.StringComparison]::OrdinalIgnoreCase) -or
        [string]::IsNullOrWhiteSpace($Initial.Commit) -or
        [string]::IsNullOrWhiteSpace($Current.Commit) -or
        $Initial.Commit -ne $Current.Commit -or
        $null -eq $Initial.Dirty -or $null -eq $Current.Dirty -or
        $Initial.Dirty -ne $Current.Dirty) {
        return $false
    }

    foreach ($initialLock in @($Initial.Lockfiles)) {
        $currentLock = @($Current.Lockfiles | Where-Object { $_.Path -eq $initialLock.Path })[0]
        if ($initialLock.Status -ne "Present" -or $null -eq $currentLock -or
            $currentLock.Status -ne "Present" -or
            $initialLock.Sha256 -ne $currentLock.Sha256) {
            return $false
        }
    }
    return $true
}

function New-NotRunResult {
    param($Step, [string]$Reason)

    [pscustomobject]@{
        Stage        = $Step.Stage
        Category     = $Step.Category
        Name         = $Step.Name
        Command      = Format-Command $Step.Command
        Required     = $Step.Required
        Status       = "NotRun"
        ExitCode     = $null
        DurationMs   = $null
        StartedUtc   = $null
        CompletedUtc = $null
        LogPath      = $null
        LogSha256    = $null
        LogBytes     = 0
        LogTruncated = $false
        postRepository = $null
        Note         = $Reason
    }
}







function New-AttributionGateResult {
    # Builds a same-run attribution row for a gate listed in
    # $script:AttributionSources, or returns $null to tell the run loop to
    # execute the gate's own command. Reference rows never run a command: they
    # inherit the source gate's exit code, log path/hash/bytes and duration,
    # and their Note states the producing gate, the shared runId, and the
    # log-derived proof that this contract's tests executed there. The three
    # hard guarantees:
    #   1. same-run binding - the source row is looked up only among results
    #      recorded in this run, and the Note names it plus the runId, so no
    #      row can reference another run's evidence;
    #   2. failure propagation - a failed source gate fails every row that
    #      references it explicitly (no silent pass over a failed shared run);
    #   3. executed-count inheritance - the reference is refused unless the
    #      source log proves the section (and filtered tests, where declared)
    #      executed, re-counted with the same rules RequireTestExecution uses.
    param(
        [Parameter(Mandatory = $true)]$Step,
        [Parameter(Mandatory = $true)][hashtable]$Spec,
        [Parameter(Mandatory = $true)][System.Collections.Generic.List[object]]$Results,
        [Parameter(Mandatory = $true)][string]$RunId
    )

    $source = @($Results | Where-Object { $_.Name -eq $Spec.SourceGate })[0]
    if ($null -eq $source -or ($source.Status -ne "Pass" -and $source.Status -ne "Fail")) {
        return $null
    }

    if ($source.LogTruncated) { return $null }

    $attributionPrefix = ("attributed to {0} in the same run (runId {1})" -f $Spec.SourceGate, $RunId)

    # Guarantee 2: a failed source run fails the referencing contract row.
    if ($source.Status -eq "Fail") {
        Write-Host ""
        Write-Host ("[{0}] {1}" -f $Step.Stage, $Step.Name) -ForegroundColor Cyan
        Write-Host ("attribution: source gate '{0}' failed in this run; contract follows it (own command not re-executed)" -f $Spec.SourceGate) -ForegroundColor DarkGray
        return [pscustomobject]@{
            Stage        = $Step.Stage
            Category     = $Step.Category
            Name         = $Step.Name
            Command      = (Format-Command $Step.Command)
            Required     = $Step.Required
            Status       = "Fail"
            ExitCode     = $source.ExitCode
            DurationMs   = $source.DurationMs
            StartedUtc   = $source.StartedUtc
            CompletedUtc = $source.CompletedUtc
            LogPath      = $source.LogPath
            LogSha256    = $source.LogSha256
            LogBytes     = $source.LogBytes
            LogTruncated = $source.LogTruncated
            postRepository = (Get-AttributionPostRepository)
            Note         = ("{0}: source gate failed, contract fails with it (own command not re-executed)" -f $attributionPrefix)
        }
    }

    # Guarantee 3: prove the contract's tests executed inside the source log.
    $evidence = Get-TestSectionEvidence -LogPath $source.LogPath `
        -SectionKind $Spec.SectionKind -SectionBin $Spec.SectionBin -Filter $Spec.Filter -RequiredTests $Spec.RequiredTests
    if ($null -eq $evidence) {
        return $null
    }
    $sectionExecuted = $evidence.RunningTests -gt 0 -and $evidence.ExecutedTests -gt 0
    $filterExecuted = $true
    if ($null -ne $evidence.FilterMatches) {
        $filterExecuted = $evidence.FilterMatches -gt 0
    }
    if (-not $sectionExecuted -or -not $filterExecuted -or $evidence.MissingTests.Count) {
        return $null
    }

    $proof = ("section '{0}' verified in source log: running={1}, passed_or_failed={2}" -f
        $Spec.SectionKind, $evidence.RunningTests, $evidence.ExecutedTests)
    if ($null -ne $evidence.FilterMatches) {
        $proof += ("; filter '{0}' matched {1} test result line(s)" -f $Spec.Filter, $evidence.FilterMatches)
    }
    Write-Host ""
    Write-Host ("[{0}] {1}" -f $Step.Stage, $Step.Name) -ForegroundColor Cyan
    Write-Host ("attribution: {0}" -f $proof) -ForegroundColor DarkGray
    return [pscustomobject]@{
        Stage        = $Step.Stage
        Category     = $Step.Category
        Name         = $Step.Name
        Command      = (Format-Command $Step.Command)
        Required     = $Step.Required
        Status       = "Pass"
        ExitCode     = $source.ExitCode
        DurationMs   = $source.DurationMs
        StartedUtc   = $source.StartedUtc
        CompletedUtc = $source.CompletedUtc
        LogPath      = $source.LogPath
        LogSha256    = $source.LogSha256
        LogBytes     = $source.LogBytes
        LogTruncated = $source.LogTruncated
        postRepository = (Get-AttributionPostRepository)
        Note         = ("{0}: own command not re-executed; {1}" -f $attributionPrefix, $proof)
    }
}

function Get-AttributionPostRepository {
    # Attribution rows execute nothing, so they take a fresh repository
    # snapshot when the row is recorded (the same per-gate probe Invoke-Step
    # performs after a real command) rather than reusing the source gate's.
    $postRepositoryState = Get-RepositorySnapshot
    $postRepositoryStable = if ($null -ne $script:InitialRepositoryState) {
        Test-RepositorySnapshotStable $script:InitialRepositoryState $postRepositoryState
    } else {
        $false
    }
    return [ordered]@{
        root            = $postRepositoryState.Root
        commit          = $postRepositoryState.Commit
        dirty           = $postRepositoryState.Dirty
        dirtyEntryCount = $postRepositoryState.DirtyEntryCount
        lockfiles       = @($postRepositoryState.Lockfiles)
        stable          = $postRepositoryStable
    }
}

function Invoke-Step {
    param($Step)

    if ($Step.RequiredPlatform -eq 'Linux' -and -not $IsLinux) {
        return New-NotRunResult $Step 'This contract requires native Linux or the unified Linux container'
    }

    $display = Format-Command $Step.Command
    Write-Host ""
    Write-Host ("[{0}] {1}" -f $Step.Stage, $Step.Name) -ForegroundColor Cyan
    Write-Host $display -ForegroundColor DarkGray
    if ($Step.Note) {
        Write-Host $Step.Note -ForegroundColor DarkGray
    }

    $observation = New-CargoArtifactObservation -Command $Step.Command
    [string[]]$actualCommand = if ($null -eq $observation) { $Step.Command } else { $observation.ActualCommand }
    $exe = $actualCommand[0]
    $stepArgs = if ($actualCommand.Count -gt 1) {
        ,@($actualCommand[1..($actualCommand.Count - 1)])
    } else {
        @()
    }
    $logPath = Get-StepLogPath $Step
    $started = [DateTimeOffset]::UtcNow
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $exitCode = $null
    $childExitCode = $null
    $errorNote = $null
    $logStream = $null
    $logBytes = [int64]0
    $logTruncated = $false
    $runningTestCount = [int64]0
    $executedTestCount = [int64]0
    $quiet = ($QuietAdvisory -and -not $Step.Required) -or
        ($QuietAudit -and ($Step.Name -eq "rust-audit-offline" -or
            $Step.Name -eq "gui-audit" -or $Step.Name -eq "gui-audit-production")) -or
        $Step.Name -like "*-dependency-boundary"

    try {
        $logStream = [System.IO.FileStream]::new(
            $logPath,
            [System.IO.FileMode]::Create,
            [System.IO.FileAccess]::Write,
            [System.IO.FileShare]::Read
        )
        $global:LASTEXITCODE = $null
        & $exe @stepArgs 2>&1 |
            ForEach-Object {
                $line = [string]$_
                Update-CargoArtifactObservation -Observation $observation -Line $line
                Add-BoundedLogRecord -Stream $logStream -Text $line -MaxBytes $script:MaxStepLogBytes `
                    -BytesWritten ([ref]$logBytes) -Truncated ([ref]$logTruncated)
                Update-TestExecutionEvidence -Line $line -Format $Step.TestFramework -RunningTests ([ref]$runningTestCount) `
                    -ExecutedTests ([ref]$executedTestCount)
                if (-not $quiet) { Write-Host $line }
            }
        $exitCode = if ($null -eq $LASTEXITCODE) { 0 } else { $LASTEXITCODE }
        $childExitCode = $exitCode
        if ($Step.RequireTestExecution -and $exitCode -eq 0 -and
            ($runningTestCount -le 0 -or $executedTestCount -le 0)) {
            $errorNote = "required test gate did not report an executed $($Step.TestFramework) test (running=$runningTestCount, executed=$executedTestCount)"
            Add-BoundedLogRecord -Stream $logStream -Text $errorNote -MaxBytes $script:MaxStepLogBytes `
                -BytesWritten ([ref]$logBytes) -Truncated ([ref]$logTruncated)
            $exitCode = 1
        }
    } catch {
        $errorNote = $_.Exception.Message
        if ($null -ne $logStream) {
            Add-BoundedLogRecord -Stream $logStream -Text $errorNote -MaxBytes $script:MaxStepLogBytes `
                -BytesWritten ([ref]$logBytes) -Truncated ([ref]$logTruncated)
        }
    } finally {
        $timer.Stop()
        if ($null -ne $logStream) {
            $logStream.Flush()
            $logStream.Dispose()
        }
    }

    $status = if ($null -ne $exitCode -and $exitCode -eq 0) { "Pass" } else { "Fail" }
    if ($status -eq "Fail") {
        $exitText = if ($null -eq $exitCode) { "process did not start" } else { "exit code $exitCode" }
        Write-Host ("Gate '{0}' failed: {1}." -f $Step.Name, $exitText) -ForegroundColor Red
        if ($quiet -and (Test-Path -LiteralPath $logPath)) {
            Get-Content -LiteralPath $logPath -Tail $LogTailLines | ForEach-Object { Write-Host $_ }
        }
    }

    $completed = [DateTimeOffset]::UtcNow
    $logHash = (Get-FileHash -LiteralPath $logPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $logNote = if ($logTruncated) {
        "step log truncated at $script:MaxStepLogBytes bytes"
    } else {
        $null
    }
    $resultNote = if ($errorNote -and $logNote) {
        "$errorNote; $logNote"
    } elseif ($errorNote) {
        $errorNote
    } elseif ($logNote -and $Step.Note) {
        "$($Step.Note); $logNote"
    } elseif ($logNote) {
        $logNote
    } else {
        $Step.Note
    }
    $postRepositoryState = Get-RepositorySnapshot
    $postRepositoryStable = if ($null -ne $script:InitialRepositoryState) {
        Test-RepositorySnapshotStable $script:InitialRepositoryState $postRepositoryState
    } else {
        $false
    }
    [pscustomobject]@{
        Stage        = $Step.Stage
        Category     = $Step.Category
        Name         = $Step.Name
        Command      = $display
        Required     = $Step.Required
        Status       = $status
        ExitCode     = $exitCode
        DurationMs   = $timer.ElapsedMilliseconds
        StartedUtc   = $started.ToString("o")
        CompletedUtc = $completed.ToString("o")
        LogPath      = $logPath
        LogSha256    = $logHash
        LogBytes     = $logBytes
        LogTruncated = $logTruncated
        CargoObservation = Complete-CargoArtifactObservation -Observation $observation -ChildExitCode $childExitCode -LogTruncated $logTruncated
        postRepository = [ordered]@{
            root            = $postRepositoryState.Root
            commit          = $postRepositoryState.Commit
            dirty           = $postRepositoryState.Dirty
            dirtyEntryCount = $postRepositoryState.DirtyEntryCount
            lockfiles       = @($postRepositoryState.Lockfiles)
            stable          = $postRepositoryStable
        }
        Note         = $resultNote
    }
}

function Show-Stages {
    $descriptions = [ordered]@{
        quick     = "Fast runtime and TUI compile checks."
        core      = "Quick checks plus core package tests."
        workspace = "Whole-workspace check, strict clippy, Rust tests, and locked Python tests. Run the gateway tests on Linux for Unix socket coverage."
        recovery  = "Idempotency, uncertain-effect, checkpoint, backup, and configuration recovery contracts."
        security  = "Path, SSRF, policy, audit-chain, and sandbox boundary contracts."
        profiles  = "Minimal and linux-embedded profile checks."
        hardware  = "Simulated device, watchdog, lease, robot policy contracts, and deploy script contracts."
        gui       = "Locked install, typecheck, lint, tests, build, and dependency audit."
        hygiene   = "Whitespace, inventory, formatting, and Rust dependency audit."
        all       = "Every hard gate; the only stage eligible for VERIFIED status."
    }

    foreach ($entry in $descriptions.GetEnumerator()) {
        Write-Output ("{0}: {1}" -f $entry.Key, $entry.Value)
    }
}

function ConvertTo-MarkdownCell {
    param($Value)

    if ($null -eq $Value) { return "" }
    return (($Value.ToString() -replace "\r?\n", " ") -replace "\|", "\|")
}

function Initialize-ContainerCargoTargetMount {
    # 容器化 cargo target 外置宿主源目录的准备：目录缺失
    # 时创建；目录为空且无所有权标记时，播种与 quality-check.ps1
    # Initialize-OwnedCargoTarget 相同 schema（v1）的所有权标记——字段取容器
    # 内视图（repositoryRoot=/repo、targetPath=/target），HEAD 与 Cargo.lock
    # 哈希取自宿主同一棵树（容器内脚本随后会按同一棵树自校验）。目录已有
    # 标记或已有内容时一律不动：标记交由容器内 fail-closed 校验裁决，非空
    # 无标记目录按脚本现有纪律拒绝，本函数绝不代为认领。
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot)

    $targetDir = Join-Path $CacheRoot "target"
    if (-not (Test-Path -LiteralPath $targetDir -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $targetDir | Out-Null
    }
    $markerPath = Join-Path $targetDir $script:CargoTargetMarkerName
    if (Test-Path -LiteralPath $markerPath) {
        return
    }
    $existingChildren = @(Get-ChildItem -LiteralPath $targetDir -Force -ErrorAction SilentlyContinue)
    if ($existingChildren.Count -gt 0) {
        return
    }
    $headProbe = Invoke-Probe @("git", "-C", $RepositoryRoot, "rev-parse", "HEAD")
    $lockEvidence = Get-LockEvidence (Join-Path $RepositoryRoot "Cargo.lock")
    if ($headProbe.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($headProbe.Output) -or
        $lockEvidence.Status -ne "Present" -or [string]::IsNullOrWhiteSpace($lockEvidence.Sha256)) {
        throw "Unable to seed the container cargo-target ownership marker: git HEAD or Cargo.lock evidence is unavailable"
    }
    $initialHead = $headProbe.Output.Trim()
    if ($initialHead -notmatch '^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$') {
        throw "Seeded container cargo-target marker would carry an invalid HEAD: $initialHead"
    }
    $marker = [ordered]@{
        schemaVersion = 1
        repositoryRoot = "/repo"
        taskId = $script:CargoTargetTaskId
        targetPath = "/target"
        initialHead = $initialHead
        cargoLockSha256 = $lockEvidence.Sha256
        createdUtc = [DateTimeOffset]::UtcNow.ToString("o")
    }
    [System.IO.File]::WriteAllText($markerPath, ($marker | ConvertTo-Json -Depth 4), [System.Text.UTF8Encoding]::new($false))
}

# 容器化门禁镜像引用单源：scripts/quality-check.ps1 -InContainer 的默认镜像、
# scripts/gate.sh 的默认镜像（运行时读本行）、tests/quality_verify_image.ps1
# 的钉值校验对象共用这一登记。镜像由 docker/verify.Dockerfile 构建（构建命令
# 见该文件头注释）；基座镜像 ID 钉值登记在该 Dockerfile 的 IMAGE-ID-PIN 注释
# 行，由 tests/quality_verify_image.ps1 fail-closed 强制；挂载/环境/网络/身份
# 契约见 docs/QUALITY_GATES.md「容器化门禁」。
$script:VerifyImageRef = "fsq-claw-verify:20261119"

function Invoke-ContainerizedQualityRun {
    # 宿主侧容器化包装：把本次 -Stage 请求整体包成一次 docker run。宿主侧只
    # 做 docker 可用性探测与参数拼装，不做任何门禁判定；容器内执行的是同一份
    # 本脚本（pwsh -NoProfile -File /repo/scripts/quality-check.ps1），证据经
    # 挂载落盘为宿主同一份文件，退出码 0/1/2 原样透传。
    # docker 命令缺失、daemon 不可达或 docker run 自身失败（退出码 125/126/127
    # 等，容器内门禁没有产出判定）时输出显式 NotRun 判定行并退出 2，绝不静默
    # 回退宿主执行。
    # 契约（docs/QUALITY_GATES.md「容器化门禁」）：挂载 /repo(:ro)、
    # /repo/.tmp(:rw，门禁日志与 test-health-probe 自证夹具都在仓库 .tmp 下)、
    # /repo/.sisyphus/evidence(:rw)、/cargo(:rw，CARGO_HOME) 与 /target(:rw，
    # CARGO_TARGET_DIR——Linux 产物独立目录，绝不复用宿主 target)；GUI 生成目录
    # GUI 生成目录挂载 .tmp/container-gui，保持源码只读并隔离平台依赖；env
    # LANG=C.UTF-8 TZ=UTC CLAW_VERIFY=1；--network none；非 Windows 宿主追加
    # --user 身份映射并把 HOME 指到容器内可写目录。防递归：包装命令注入
    # CLAW_VERIFY=1，本脚本检测到该值时不再进入本包装。
    param([Parameter(Mandatory = $true)][string]$ImageRef)

    $repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
    $repoRootUnix = $repoRoot.Replace("\", "/")

    $dockerCommand = Get-Command docker -ErrorAction SilentlyContinue
    if ($null -eq $dockerCommand) {
        Write-Host "[NotRun] docker 命令不可用：容器化门禁未执行，不回退宿主执行" -ForegroundColor Yellow
        return 2
    }
    $null = & $dockerCommand.Source version 2>&1
    if ($null -eq $LASTEXITCODE -or $LASTEXITCODE -ne 0) {
        Write-Host "[NotRun] docker daemon 不可达：容器化门禁未执行，不回退宿主执行" -ForegroundColor Yellow
        return 2
    }

    # 挂载源目录先于容器启动准备就绪：容器内写日志/证据都落在这些目录。
    # cargo home（/cargo）只需宿主侧目录存在；cargo target（/target）的宿主
    # 源目录由 Initialize-ContainerCargoTargetMount 准备——容器内
    # Initialize-OwnedCargoTarget 拒绝使用"存在但无所有权标记"的目录，而
    # bind mount 的宿主源目录在 docker run 时就已物化，必须先持有合法标记。
    $cacheRoot = Resolve-VerificationCacheRoot -RepositoryRoot $repoRoot
    $null = Initialize-VerificationCache -RepositoryRoot $repoRoot -CacheRoot $cacheRoot
    $null = Assert-VerificationCacheBudget -CacheRoot $cacheRoot
    foreach ($relative in @(".tmp", ".sisyphus/evidence", ".tmp/container-gui/node_modules",
            ".tmp/container-gui/dist", ".tmp/container-gui/gen")) {
        $mountSource = Join-Path $repoRoot $relative
        if (-not (Test-Path -LiteralPath $mountSource -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $mountSource | Out-Null
        }
    }
    if (-not (Get-VerificationCacheVolume -RepositoryRoot $repoRoot -CacheRoot $cacheRoot)) {
        Initialize-ContainerCargoTargetMount -RepositoryRoot $repoRoot -CacheRoot $cacheRoot
    }
    $cacheMounts = Get-VerificationCacheMounts -RepositoryRoot $repoRoot -CacheRoot $cacheRoot -DockerCommand $dockerCommand.Source

    $dockerArgs = [System.Collections.Generic.List[string]]::new()
    # -w /repo：镜像没有设定 WORKDIR，容器进程默认从 / 启动；脚本主体的
    # git rev-parse 探针和仓库根解析都要求从仓库内启动（宿主侧等价于从
    # 仓库目录调用）。docs/QUALITY_GATES.md「容器化门禁」运行契约的一部分。
    $dockerArgs.AddRange([string[]]@("run", "--rm", "--network", "none", "-w", "/repo"))
    $dockerArgs.AddRange([string[]]@(
        "-v", "${repoRootUnix}:/repo:ro",
        "-v", "${repoRootUnix}/.tmp:/repo/.tmp",
        "-v", "${repoRootUnix}/.sisyphus/evidence:/repo/.sisyphus/evidence",
        "-v", "${repoRootUnix}/.tmp/container-gui/node_modules:/repo/crates/claw-gui/node_modules",
        "-v", "${repoRootUnix}/.tmp/container-gui/dist:/repo/crates/claw-gui/dist",
        "-v", "${repoRootUnix}/.tmp/container-gui/gen:/repo/crates/claw-gui/src-tauri/gen"
    ))
    $dockerArgs.AddRange([string[]]$cacheMounts)
    $dockerArgs.AddRange([string[]]@(
        "-e", "LANG=C.UTF-8",
        "-e", "TZ=UTC",
        "-e", "CLAW_VERIFY=1",
        "-e", "CLAW_VERIFY_IMAGE=$ImageRef",
        "-e", "CLAW_VERIFY_CACHE_ROOT=/verify-cache",
        "-e", "CARGO_HOME=/cargo",
        "-e", "CARGO_TARGET_DIR=/target"
    ))
    if ($env:CLAW_VERIFY_OBSERVE_CARGO -ceq '1') {
        $dockerArgs.AddRange([string[]]@('-e', 'CLAW_VERIFY_OBSERVE_CARGO=1'))
    }
    $isWindowsHost = ($PSVersionTable.PSEdition -eq "Desktop") -or
        ($PSVersionTable.Platform -eq "Win32NT") -or $IsWindows
    if (-not $isWindowsHost) {
        # 身份契约：Linux 宿主以调用者身份进容器，容器内产物不落成宿主不可读写
        # 的 root 文件；HOME 指到容器内可写目录，避免只读 /root 让工具降级。
        $dockerArgs.AddRange([string[]]@("--user", "$(id -u):$(id -g)", "-e", "HOME=/tmp"))
    }
    $dockerArgs.Add($ImageRef)
    $dockerArgs.AddRange([string[]]@(
        "pwsh", "-NoProfile", "-File", "/repo/scripts/quality-check.ps1",
        "-Stage", $Stage,
        "-CargoTargetDir", "/target"
    ))
    # 参数透传：只透传影响运行语义的开关与标量；报告/日志/装载目录按容器挂载
    # 契约强制（容器内托管根解析为 /repo/.sisyphus/evidence 与 /repo/.tmp/quality），
    # 调用者传入的宿主路径不进容器，防止指向只读 /repo 内部或宿主独有位置。
    foreach ($switchName in @("AdvisoryFormat", "StrictGitState", "SkipAudit", "QuietAdvisory", "QuietAudit", "PlanOnly", "ListStages", "CleanupCargoTarget", "ReuseCargoTarget")) {
        if ([bool](Get-Variable -Name $switchName -ValueOnly -ErrorAction SilentlyContinue)) {
            $dockerArgs.Add("-$switchName")
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($LogTailLines)) {
        $dockerArgs.AddRange([string[]]@("-LogTailLines", "$LogTailLines"))
    }
    if (-not [string]::IsNullOrWhiteSpace($InventoryUntrackedFileLimit)) {
        $dockerArgs.AddRange([string[]]@("-InventoryUntrackedFileLimit", "$InventoryUntrackedFileLimit"))
    }

    Write-Host ("[Container] image: {0}; network: none; mounts: /repo(:ro), /repo/.tmp, /repo/.sisyphus/evidence, /cargo, /target" -f $ImageRef) -ForegroundColor DarkGray
    $dockerArgArray = $dockerArgs.ToArray()
    # 容器输出是 UTF-8；宿主 pwsh 默认按控制台代码页（Windows 为 GBK）解码
    # 子进程输出，会把容器内判定行的中文变成 mojibake。与
    # check-deploy-contracts.ps1 的同款处理一致：显式按 UTF-8 解码子进程输出，
    # 解码失败（极端宿主）则保留环境控制并告警，不静默。
    try {
        [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    } catch {
        Write-Warning ("Unable to force UTF-8 child-output decoding: {0}" -f $_.Exception.Message)
    }
    # 本函数经 `exit (函数调用)` / 赋值调用：native 命令若直接写入函数输出流，
    # 容器输出会被收集进返回值而不是打到宿主控制台（实跑复现过：PlanOnly 行
    # 全部消失、退出码仍为 0）。显式 Out-Host 保证容器输出始终上屏。
    & $dockerCommand.Source @dockerArgArray 2>&1 | Out-Host
    $containerExit = $LASTEXITCODE
    $null = Assert-VerificationCacheBudget -CacheRoot $cacheRoot
    $global:LASTEXITCODE = $containerExit
    $runExitCode = $LASTEXITCODE
    if ($null -eq $runExitCode) {
        $runExitCode = 127
    }
    if ($runExitCode -in @(0, 1, 2)) {
        return $runExitCode
    }
    Write-Host ("[NotRun] docker run 自身失败（退出码 {0}）：容器内门禁未产出判定，按执行能力缺失处理" -f $runExitCode) -ForegroundColor Yellow
    return 2
}

if ($InContainer) {
    if ($env:CLAW_VERIFY -eq "1") {
        # 防递归契约：本进程已在容器内（包装命令注入了 CLAW_VERIFY=1），不再包
        # 一层 docker run，直接继续执行本脚本主体。
        Write-Host "[Container] CLAW_VERIFY=1：已在容器内，跳过宿主侧 docker run 包装" -ForegroundColor DarkGray
    }
    else {
        $verifyImageRef = if ([string]::IsNullOrWhiteSpace($Image)) { $script:VerifyImageRef } else { $Image }
        $containerExitCode = Invoke-ContainerizedQualityRun -ImageRef $verifyImageRef
        exit $containerExitCode
    }
}
if ($ListStages) {
    Show-Stages
    exit 0
}

$allSteps = @(Get-StepDefinitions)
$selectedStages = @(Get-StageOrder $Stage)

if ($PlanOnly) {
    foreach ($step in $allSteps | Where-Object { $selectedStages -contains $_.Stage }) {
        $required = if ($step.Required) { "required" } else { "advisory" }
        $attributionMarker = ""
        if ($script:AttributionSources.Contains($step.Name)) {
            $attributionMarker = (" [same-run attribution to {0}]" -f $script:AttributionSources[$step.Name].SourceGate)
        }
        Write-Output ("{0}/{1}/{2}: {3}{4}" -f $step.Stage, $step.Category, $required, (Format-Command $step.Command), $attributionMarker)
    }
    exit 0
}

$runStartedUtc = [DateTimeOffset]::UtcNow
$script:QualityRunId = "{0}-{1}" -f $runStartedUtc.ToString("yyyyMMdd-HHmmssfff"),
    [Guid]::NewGuid().ToString("N")

# Normalize all gate paths and Git probes to the repository root. Evidence
# directories are ignored today, but this ordering prevents that policy from
# hiding a dirty tree and makes invocation from a subdirectory deterministic.
$workingRoot = [System.IO.Path]::GetFullPath((Get-Location).Path)
$rootProbe = Invoke-Probe @("git", "rev-parse", "--show-toplevel")
$repositoryRoot = $null
if ($rootProbe.ExitCode -eq 0 -and $rootProbe.Output) {
    try {
        $candidateRoot = [System.IO.Path]::GetFullPath($rootProbe.Output.Trim())
        if (Test-Path -LiteralPath $candidateRoot -PathType Container) {
            $repositoryRoot = $candidateRoot
            Set-Location -LiteralPath $repositoryRoot
        }
    } catch {
        $repositoryRoot = $null
    }
}
if ([string]::IsNullOrWhiteSpace($repositoryRoot)) {
    throw "Unable to resolve the repository root before preparing the external Cargo target."
}
$requestedReportDir = $ReportDir
$requestedLogDir = $LogDir
$reportPathInfo = Resolve-ManagedQualityPath `
    -RepositoryRoot $repositoryRoot `
    -RequestedPath $requestedReportDir `
    -ManagedRelativeRoot $script:ManagedEvidenceRelativeRoot `
    -Label "ReportDir"
$logPathInfo = Resolve-ManagedQualityPath `
    -RepositoryRoot $repositoryRoot `
    -RequestedPath $requestedLogDir `
    -ManagedRelativeRoot $script:ManagedLogRelativeRoot `
    -Label "LogDir"
$ReportDir = $reportPathInfo.Path
$LogDir = $logPathInfo.Path
$cargoTargetDir = Resolve-ExternalCargoTarget -RepositoryRoot $repositoryRoot -RequestedPath $CargoTargetDir

# Run retention and evidence capacity checks only after paths are anchored at
# the repository root. This keeps invocations from subdirectories deterministic.
Prune-QualityArtifacts -Root $LogDir -CurrentRunId $script:QualityRunId
Prune-EvidenceArtifacts -Root $ReportDir -CurrentRunId $script:QualityRunId
Assert-EvidenceCapacity -Root $ReportDir

$initialRepository = Get-RepositorySnapshot
$script:InitialRepositoryState = $initialRepository
$commitProbe = $initialRepository.CommitProbe
$dirtyProbe = $initialRepository.DirtyProbe
$commit = $initialRepository.Commit
$dirty = $initialRepository.Dirty
$dirtyEntryCount = $initialRepository.DirtyEntryCount
$initialCargoLockEvidence = @($initialRepository.Lockfiles | Where-Object { $_.Path -eq "Cargo.lock" })[0]
if ($null -eq $initialCargoLockEvidence -or $initialCargoLockEvidence.Status -ne "Present" -or
    [string]::IsNullOrWhiteSpace($initialCargoLockEvidence.Sha256)) {
    throw "Cargo.lock must be present and hashable before preparing the external Cargo target."
}
$cargoTargetOwnership = Initialize-OwnedCargoTarget `
    -TargetPath $cargoTargetDir `
    -RepositoryRoot $repositoryRoot `
    -TaskId $script:CargoTargetTaskId `
    -InitialHead $commit `
    -CargoLockHash $initialCargoLockEvidence.Sha256 `
    -Cleanup:$CleanupCargoTarget `
    -Reuse:$ReuseCargoTarget
$cargoTargetMarkerPath = Normalize-QualityPath $cargoTargetOwnership.MarkerPath
$cargoTargetMarker = Read-CargoTargetMarker -TargetPath $cargoTargetDir
Assert-CargoTargetRunMarker `
    -Marker $cargoTargetMarker `
    -TargetPath $cargoTargetDir `
    -RepositoryRoot $repositoryRoot `
    -TaskId $script:CargoTargetTaskId `
    -InitialHead $commit `
    -CargoLockHash $initialCargoLockEvidence.Sha256
$cargoTargetMarkerSha256 = (Get-FileHash -LiteralPath $cargoTargetMarkerPath -Algorithm SHA256).Hash.ToLowerInvariant()
$previousCargoTargetDir = $env:CARGO_TARGET_DIR
$env:CARGO_TARGET_DIR = $cargoTargetDir
$script:QualityExitCode = 1
$initialCargoTargetBytes = $null
$finalCargoTargetBytes = $null
$cargoTargetBudgetCheckFailed = $true
try {

$null = Resolve-ExternalCargoTarget -RepositoryRoot $repositoryRoot -RequestedPath $cargoTargetDir
$initialCargoTargetBytes = Get-CargoTargetBytes -TargetPath $cargoTargetDir
Assert-CargoTargetBudget -Bytes $initialCargoTargetBytes -BudgetBytes $script:MaxCargoTargetBytes
    if ($env:CLAW_VERIFY -eq '1' -and $env:CLAW_VERIFY_CACHE_ROOT) {
        $null = Assert-VerificationCacheBudget -CacheRoot $env:CLAW_VERIFY_CACHE_ROOT
    }
$cargoTargetBudgetCheckFailed = $false

$npm = Get-NpmCommand
$fmtStep = @($allSteps | Where-Object { $_.Name -eq "fmt-check" })[0]
$clippyStep = @($allSteps | Where-Object { $_.Name -eq "clippy-workspace-strict" })[0]
$fmtVersionCommand = if ($null -ne $fmtStep) {
    Get-ToolVersionCommand $fmtStep.Command "fmt"
} else {
    @("cargo", "fmt", "--version")
}
$clippyVersionCommand = if ($null -ne $clippyStep) {
    Get-ToolVersionCommand $clippyStep.Command "clippy"
} else {
    @("cargo", "clippy", "--version")
}
$toolchain = [ordered]@{
    # The gate scripts depend on pwsh 7 (ConvertFrom-Json -Depth, among others),
    # so a 5.1 host would fail mid-run while still reporting a healthy runtime.
    powershell = [pscustomobject]@{
        Command  = "pwsh runtime"
        ExitCode = if ($PSVersionTable.PSVersion.Major -lt 7) { 1 } else { 0 }
        Output   = $PSVersionTable.PSVersion.ToString()
    }
    rustc     = Invoke-Probe @("rustc", "--version", "--verbose")
    cargo     = Invoke-Probe @("cargo", "--version")
    rustfmt   = Invoke-Probe $fmtVersionCommand
    clippy    = Invoke-Probe $clippyVersionCommand
    cargoAudit = Invoke-Probe @("cargo", "audit", "--version")
    node      = Invoke-Probe @("node", "--version")
    npm       = Invoke-Probe @($npm, "--version")
    pythonEmbodied = Invoke-Probe @(
        "uv", "run", "--no-project", "--offline", "--no-python-downloads",
        "--python", $script:EmbodiedPythonVersion, "python", "--version"
    )
}
$requiredRustVersion = '1.99.1'
$rustcVersionOutput = [string]$toolchain.rustc.Output
$cargoVersionOutput = [string]$toolchain.cargo.Output
$rustfmtVersionOutput = [string]$toolchain.rustfmt.Output
$clippyVersionOutput = [string]$toolchain.clippy.Output
$rustcVersionLine = if ([string]::IsNullOrWhiteSpace($rustcVersionOutput)) {
    ""
} else {
    ($rustcVersionOutput -split "\r?\n")[0].Trim()
}
$rustcCommit = (($rustcVersionOutput -split "\r?\n" | Where-Object { $_ -match '^commit-hash:\s*' } | Select-Object -First 1) -replace '^commit-hash:\s*', '').Trim()
$rustfmtCommit = if ($rustfmtVersionOutput -match '\(([0-9a-fA-F]{8,})\s') { $Matches[1] } else { '' }
$clippyCommit = if ($clippyVersionOutput -match '\(([0-9a-fA-F]{8,})\s') { $Matches[1] } else { '' }
$rustcCommitPrefix = if ($rustcCommit.Length -ge 8) { $rustcCommit.Substring(0, 8) } else { $rustcCommit }
$rustVersionMatches = $toolchain.rustc.ExitCode -eq 0 -and
    $toolchain.cargo.ExitCode -eq 0 -and
    $toolchain.rustfmt.ExitCode -eq 0 -and
    $toolchain.clippy.ExitCode -eq 0 -and
    $rustcVersionLine -match "^rustc\s+$([regex]::Escape($requiredRustVersion))(?:\s|$)" -and
    $cargoVersionOutput -match "^cargo\s+$([regex]::Escape($requiredRustVersion))(?:\s|$)" -and
    $rustcCommitPrefix.Length -ge 8 -and
    $rustfmtCommit.StartsWith($rustcCommitPrefix, [System.StringComparison]::OrdinalIgnoreCase) -and
    $clippyCommit.StartsWith($rustcCommitPrefix, [System.StringComparison]::OrdinalIgnoreCase)
$rustVersionReason = if ($rustVersionMatches) {
    $null
} else {
    "required Rust version $requiredRustVersion or matching rustfmt/clippy toolchain commit was not reported (rustc first line: '$rustcVersionLine'; cargo: '$cargoVersionOutput'; rustc commit: '$rustcCommit'; rustfmt: '$rustfmtVersionOutput'; clippy: '$clippyVersionOutput')"
}
# Same probe semantics as the Rust version gate above: resolve the exact
# interpreter the uv gates will use (offline, no downloads), compare the
# reported version against $script:EmbodiedPythonVersion, and register the
# actual state on mismatch. CI runs the identical command in
# .github/workflows/quality.yml (gateway-and-embodied job) and fails the step
# on the same mismatch, so neither entrance can silently pass on version drift.
$requiredPythonVersion = $script:EmbodiedPythonVersion
$pythonVersionOutput = [string]$toolchain.pythonEmbodied.Output
$pythonVersionLine = if ([string]::IsNullOrWhiteSpace($pythonVersionOutput)) {
    ""
} else {
    ($pythonVersionOutput -split "\r?\n")[0].Trim()
}
$pythonVersionMatches = $toolchain.pythonEmbodied.ExitCode -eq 0 -and
    $pythonVersionLine -match "^Python\s+$([regex]::Escape($requiredPythonVersion))$"
$pythonVersionReason = if ($pythonVersionMatches) {
    $null
} else {
    "required embodied Python version $requiredPythonVersion was not reported (probe: uv run --no-project --offline --no-python-downloads --python $requiredPythonVersion python --version; exit code: $($toolchain.pythonEmbodied.ExitCode); first line: '$pythonVersionLine')"
}
$lockfiles = @($initialRepository.Lockfiles)

$results = New-Object System.Collections.Generic.List[object]
foreach ($step in $allSteps) {
    if ($selectedStages -notcontains $step.Stage) {
        $results.Add((New-NotRunResult $step "stage '$($step.Stage)' was not selected"))
        continue
    }
    if ($SkipAudit -and ($step.Name -eq "rust-audit-offline" -or
            $step.Name -eq "gui-audit" -or $step.Name -eq "gui-audit-production")) {
        $results.Add((New-NotRunResult $step "audit was explicitly skipped"))
        continue
    }
    if ($step.Name -eq "rust-audit-offline" -and $toolchain["cargoAudit"].ExitCode -ne 0) {
        $results.Add((New-NotRunResult $step "cargo-audit is unavailable; security evidence was not executed"))
        continue
    }
    # Same unavailable-tool registration as cargo-audit above: a host without
    # bash cannot execute any deploy-script contract, so the step is recorded
    # NotRun (advisory, disclosed) rather than invented as a pass.
    if ($step.Name -eq "deploy-script-contracts" -and
        $null -eq (Get-Command bash -ErrorAction SilentlyContinue)) {
        $results.Add((New-NotRunResult $step "bash is unavailable; deploy script contracts (bash -n, shellcheck, health-probe self-test) were not executed"))
        continue
    }
    # Same unavailable-tool registration as the bash branch above: a host
    # without a usable docker (command missing, or daemon unreachable) cannot
    # execute the container image pin verification, so the step is recorded
    # NotRun rather than invented as a pass. Inside the containerized run
    # (CLAW_VERIFY=1) there is no docker CLI either, so nested runs disclose
    # the same NotRun instead of pretending the pin was re-verified.
    if ($step.Name -eq "verify-image-pin") {
        $dockerProbeCommand = Get-Command docker -ErrorAction SilentlyContinue
        $dockerDaemonReachable = $false
        if ($null -ne $dockerProbeCommand) {
            $null = & $dockerProbeCommand.Source version 2>&1
            $dockerDaemonReachable = ($null -ne $LASTEXITCODE -and $LASTEXITCODE -eq 0)
        }
        if (-not $dockerDaemonReachable) {
            $results.Add((New-NotRunResult $step "docker command or daemon is unavailable; container image pin verification was not executed"))
            continue
        }
    }
    # Same-run attribution: gates whose test binaries test-workspace already
    # executed in this run reference that execution instead of re-running it.
    # New-AttributionGateResult returns a complete reference row (pass/fail,
    # inherited log evidence, proof from the source log) or $null, in which
    # case the gate executes its own command exactly as before - so partial
    # stages and unprovable sections keep independent execution; failed
    # source gates propagate failure. Nothing here reorders execution.
    if ($script:AttributionSources.Contains($step.Name)) {
        $attributedRow = New-AttributionGateResult -Step $step `
            -Spec $script:AttributionSources[$step.Name] `
            -Results $results -RunId $script:QualityRunId
        if ($null -ne $attributedRow) {
            $results.Add($attributedRow)
            continue
        }
    }
    $results.Add((Invoke-Step $step))
}

$cargoTargetBudgetCheckFailed = $true
$null = Resolve-ExternalCargoTarget -RepositoryRoot $repositoryRoot -RequestedPath $cargoTargetDir
$finalCargoTargetBytes = Get-CargoTargetBytes -TargetPath $cargoTargetDir
try {
    Assert-CargoTargetBudget -Bytes $finalCargoTargetBytes -BudgetBytes $script:MaxCargoTargetBytes
    if ($env:CLAW_VERIFY -eq '1' -and $env:CLAW_VERIFY_CACHE_ROOT) {
        $null = Assert-VerificationCacheBudget -CacheRoot $env:CLAW_VERIFY_CACHE_ROOT
    }
    $cargoTargetBudgetCheckFailed = $false
} catch {
    # Preserve completed gate results; a failed final measurement still blocks
    # qualification and cleanup of the cache that produced the evidence.
    $budgetFailure = $_.Exception.Message
    $budgetStage = $selectedStages[-1]
    $budgetLogPath = Get-StepLogPath -Step ([pscustomobject]@{ Stage = $budgetStage; Name = 'cargo-target-budget' })
    [IO.File]::WriteAllText($budgetLogPath, $budgetFailure + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))
    $results.Add([pscustomobject]@{
        Stage = $budgetStage
        Category = 'Maintainability'
        Name = 'cargo-target-budget'
        Command = 'Assert-CargoTargetBudget; Assert-VerificationCacheBudget (final validation)'
        Required = $true
        Status = 'Fail'
        ExitCode = 1
        DurationMs = $null
        StartedUtc = $null
        CompletedUtc = [DateTimeOffset]::UtcNow.ToString('o')
        LogPath = $budgetLogPath
        LogSha256 = (Get-FileHash -LiteralPath $budgetLogPath -Algorithm SHA256).Hash.ToLowerInvariant()
        LogBytes = (Get-Item -LiteralPath $budgetLogPath).Length
        LogTruncated = $false
        postRepository = $null
        Note = "Internal validation, no subprocess executed. Final cache check failed: $budgetFailure"
    })
}

# Reserve same-directory temporary evidence paths before the closing repository
# probe. This keeps a caller-supplied, non-ignored managed ReportDir visible to
# the Git snapshot without ever creating an empty final report.
$generatedUtc = [DateTimeOffset]::UtcNow
$reportId = $script:QualityRunId
New-Item -ItemType Directory -Force -Path $ReportDir | Out-Null
$markdownPath = Join-Path $ReportDir ("quality-check-{0}.md" -f $reportId)
$jsonPath = Join-Path $ReportDir ("quality-check-{0}.json" -f $reportId)
Assert-QualityPathChain -Path $ReportDir -RepositoryRoot $repositoryRoot
$temporaryEvidenceSuffix = [Guid]::NewGuid().ToString("N")
$markdownTempPath = Join-Path $ReportDir (".quality-check-{0}.{1}.md.tmp" -f $reportId, $temporaryEvidenceSuffix)
$jsonTempPath = Join-Path $ReportDir (".quality-check-{0}.{1}.json.tmp" -f $reportId, $temporaryEvidenceSuffix)
$script:EvidenceTempPaths = @($markdownTempPath, $jsonTempPath)
$script:PublishedEvidencePaths = @()
[System.IO.File]::WriteAllText($markdownTempPath, "", [System.Text.UTF8Encoding]::new($false))
[System.IO.File]::WriteAllText($jsonTempPath, "", [System.Text.UTF8Encoding]::new($false))

# Bind the result to the same repository state captured before the gates. A
# gate that changes HEAD, the worktree, or either lockfile cannot attest the
# inputs it started with, even when every command itself returned success.
$finalRepository = Get-RepositorySnapshot
$finalCommitProbe = $finalRepository.CommitProbe
$finalDirtyProbe = $finalRepository.DirtyProbe
$finalCommit = $finalRepository.Commit
$finalDirty = $finalRepository.Dirty
$finalDirtyEntryCount = $finalRepository.DirtyEntryCount
$finalLockfiles = @($finalRepository.Lockfiles)
$finalCargoTargetMarker = Read-CargoTargetMarker -TargetPath $cargoTargetDir
Assert-CargoTargetRunMarker `
    -Marker $finalCargoTargetMarker `
    -TargetPath $cargoTargetDir `
    -RepositoryRoot $repositoryRoot `
    -TaskId $script:CargoTargetTaskId `
    -InitialHead $commit `
    -CargoLockHash $initialCargoLockEvidence.Sha256
$finalCargoTargetMarkerSha256 = (Get-FileHash -LiteralPath $cargoTargetMarkerPath -Algorithm SHA256).Hash.ToLowerInvariant()
$cargoTargetMarkerStable = $cargoTargetMarkerSha256 -eq $finalCargoTargetMarkerSha256
if (-not $cargoTargetMarkerStable) {
    throw "Cargo target ownership marker changed during the quality run: $cargoTargetMarkerPath"
}
$lockfileComparisons = @(
    foreach ($initialLock in $lockfiles) {
        $finalLock = @($finalLockfiles | Where-Object { $_.Path -eq $initialLock.Path })[0]
        $stable = $initialLock.Status -eq "Present" -and $null -ne $finalLock -and
            $finalLock.Status -eq "Present" -and $initialLock.Sha256 -eq $finalLock.Sha256
        [pscustomobject]@{
            Path          = $initialLock.Path
            InitialStatus = $initialLock.Status
            InitialSha256 = $initialLock.Sha256
            FinalStatus   = if ($null -ne $finalLock) { $finalLock.Status } else { "Missing" }
            FinalSha256   = if ($null -ne $finalLock) { $finalLock.Sha256 } else { $null }
            Stable        = $stable
        }
    }
)
$commitStable = $null -ne $commit -and $null -ne $finalCommit -and $commit -eq $finalCommit
$cleanStateStable = -not [string]::IsNullOrWhiteSpace($initialRepository.Root) -and
    -not [string]::IsNullOrWhiteSpace($finalRepository.Root) -and
    $dirty -eq $false -and $finalDirty -eq $false
$lockEvidenceComplete = @($lockfileComparisons | Where-Object { -not $_.Stable }).Count -eq 0
$gateStateResults = @($results | Where-Object { $null -ne $_.postRepository })
$gateStatesStable = @($gateStateResults | Where-Object { -not $_.postRepository.stable }).Count -eq 0
$rootIdentityStable = $rootProbe.ExitCode -eq 0 -and
    $finalRepository.RootProbe.ExitCode -eq 0 -and
    -not [string]::IsNullOrWhiteSpace($initialRepository.Root) -and
    -not [string]::IsNullOrWhiteSpace($finalRepository.Root) -and
    [System.String]::Equals($initialRepository.Root, $repositoryRoot, [System.StringComparison]::OrdinalIgnoreCase) -and
    [System.String]::Equals($finalRepository.Root, $repositoryRoot, [System.StringComparison]::OrdinalIgnoreCase)
$repositoryStable = -not [string]::IsNullOrWhiteSpace($initialRepository.Root) -and
    -not [string]::IsNullOrWhiteSpace($finalRepository.Root) -and
    $rootIdentityStable -and
    [System.String]::Equals($initialRepository.Root, $finalRepository.Root, [System.StringComparison]::OrdinalIgnoreCase) -and
    $commitStable -and $cleanStateStable -and $lockEvidenceComplete -and $gateStatesStable

$categoryResults = foreach ($entry in $CategoryWeights.GetEnumerator()) {
    $categoryGates = @($results | Where-Object { $_.Category -eq $entry.Key -and $_.Required })
    $hasNotRun = @($categoryGates | Where-Object { $_.Status -eq "NotRun" }).Count -gt 0
    $hasFailure = @($categoryGates | Where-Object { $_.Status -eq "Fail" }).Count -gt 0
    $status = if ($hasNotRun) { "Unverified" } elseif ($hasFailure) { "Fail" } else { "Pass" }
    [pscustomobject]@{
        Name         = $entry.Key
        Weight       = $entry.Value
        Status       = $status
        EarnedPoints = if ($status -eq "Pass") { $entry.Value } else { 0 }
    }
}

$hasNotRun = @($results | Where-Object { $_.Required -and $_.Status -eq "NotRun" }).Count -gt 0
$hasFailure = @($results | Where-Object { $_.Required -and $_.Status -eq "Fail" }).Count -gt 0
$requiredGateCount = @($results | Where-Object { $_.Required }).Count
$evidencedGateCount = @($results | Where-Object {
    $_.Required -and ($_.Status -eq "Pass" -or $_.Status -eq "Fail")
}).Count
$evidenceCoverage = if ($repositoryStable -and $requiredGateCount -gt 0) {
    [Math]::Round(100 * $evidencedGateCount / $requiredGateCount, 2)
} else {
    0
}
$toolchainComplete = @($toolchain.Values | Where-Object { $_.ExitCode -ne 0 }).Count -eq 0
$policyOverride = [bool]$AdvisoryFormat -or [bool]$SkipAudit
$evidenceIncomplete = $hasNotRun -or -not $repositoryStable -or
    -not $toolchainComplete -or -not $rustVersionMatches -or
    -not $pythonVersionMatches -or $policyOverride
$score = if ($evidenceIncomplete) {
    $null
} else {
    ($categoryResults | Measure-Object -Property EarnedPoints -Sum).Sum
}
$status = if ($evidenceIncomplete) {
    "UNVERIFIED"
} elseif ($hasFailure -or $score -ne 100) {
    "FAILED"
} else {
    "VERIFIED"
}
$localGateVerified = $status -eq "VERIFIED" -and $score -eq 100
$releaseEligible = $false
$completedUtc = [DateTimeOffset]::UtcNow

$evidence = [ordered]@{
    schemaVersion   = $script:QualityEvidenceSchemaVersion
    completed       = $true
    runId           = $script:QualityRunId
    runStartedUtc   = $runStartedUtc.ToString("o")
    generatedUtc    = $generatedUtc.ToString("o")
    completedUtc    = $completedUtc.ToString("o")
    stage           = $Stage
    status          = $status
    score           = $score
    attestationScope = "local"
    localGateVerified = $localGateVerified
    evidenceCoverage = $evidenceCoverage
    evidencedGates  = $evidencedGateCount
    applicableGates = $requiredGateCount
    releaseEligible = $releaseEligible
    embeddedReleaseEligible = $false
    hilEvidence     = "NotRun"
    releaseRule     = "Local evidence is necessary but not release evidence; matching CI hard gates and artifacts are also required"
    paths           = [ordered]@{
        reportDir                 = $ReportDir
        reportMarkdownPath        = $markdownPath
        reportJsonPath            = $jsonPath
        logDir                    = $LogDir
        cargoTargetDir            = $cargoTargetDir
        cargoTargetMarkerPath     = $cargoTargetMarkerPath
        cargoTargetMarkerSha256   = $cargoTargetMarkerSha256
    }
    provenance     = [ordered]@{
        report        = [ordered]@{
            requestedPath = $requestedReportDir
            resolvedPath  = $ReportDir
            managedRoot   = $reportPathInfo.ManagedRoot
            markdownPath  = $markdownPath
            jsonPath      = $jsonPath
        }
        log           = [ordered]@{
            requestedPath = $requestedLogDir
            resolvedPath  = $LogDir
            managedRoot   = $logPathInfo.ManagedRoot
        }
        cargoTarget   = [ordered]@{
            resolvedPath         = $cargoTargetDir
            markerPath           = $cargoTargetMarkerPath
            markerSha256         = $cargoTargetMarkerSha256
            finalMarkerSha256    = $finalCargoTargetMarkerSha256
            markerStable         = $cargoTargetMarkerStable
            marker               = $cargoTargetMarker
            previousMarker       = $cargoTargetOwnership.PreviousMarker
            initialBytes         = $initialCargoTargetBytes
            finalBytes           = $finalCargoTargetBytes
            budgetBytes          = $script:MaxCargoTargetBytes
        }
    }
    repository      = [ordered]@{
        root            = $repositoryRoot
        invocationRoot  = $workingRoot
        rootProbe       = $rootProbe
        rootIdentityStable = $rootIdentityStable
        commit          = $commit
        dirty           = $dirty
        dirtyEntryCount = $dirtyEntryCount
        finalCommit     = $finalCommit
        finalDirty      = $finalDirty
        finalDirtyEntryCount = $finalDirtyEntryCount
        commitStable    = $commitStable
        cleanStateStable = $cleanStateStable
        lockfilesStable = $lockEvidenceComplete
        gateStatesStable = $gateStatesStable
        stable          = $repositoryStable
        commitProbe     = $commitProbe
        dirtyProbe      = [pscustomobject]@{
            Command  = $dirtyProbe.Command
            ExitCode = $dirtyProbe.ExitCode
        }
        finalCommitProbe = $finalCommitProbe
        finalDirtyProbe = [pscustomobject]@{
            Command  = $finalDirtyProbe.Command
            ExitCode = $finalDirtyProbe.ExitCode
        }
    }
    options         = [ordered]@{
        advisoryFormat = [bool]$AdvisoryFormat
        strictGitState = [bool]$StrictGitState
        skipAudit      = [bool]$SkipAudit
        # 执行位置登记（最小侵入，不改变 schemaVersion）：容器化门禁运行时，
        # 宿主侧包装命令注入 CLAW_VERIFY=1 与 CLAW_VERIFY_IMAGE，证据据此区分
        # 容器/宿主执行并登记镜像引用；宿主直跑时两值为 $false/$null。
        inContainer    = ($env:CLAW_VERIFY -eq "1")
        containerImage = if ([string]::IsNullOrWhiteSpace($env:CLAW_VERIFY_IMAGE)) { $null } else { $env:CLAW_VERIFY_IMAGE }
    }
    requiredRustVersion = $requiredRustVersion
    rustVersionMatches = $rustVersionMatches
    rustVersionReason = $rustVersionReason
    requiredPythonVersion = $requiredPythonVersion
    pythonVersionMatches = $pythonVersionMatches
    pythonVersionReason = $pythonVersionReason
    toolchain       = $toolchain
    lockfiles       = $lockfiles
    finalLockfiles  = $finalLockfiles
    lockfileComparisons = $lockfileComparisons
    categories      = @($categoryResults)
    gates           = $results.ToArray()
}
$jsonText = $evidence | ConvertTo-Json -Depth 10
[System.IO.File]::WriteAllText($jsonTempPath, $jsonText, [System.Text.UTF8Encoding]::new($false))

$scoreText = if ($null -eq $score) { "UNVERIFIED" } else { "$score/100" }
$executionLocation = if ($env:CLAW_VERIFY -eq "1") {
    "container (CLAW_VERIFY=1, image: $env:CLAW_VERIFY_IMAGE)"
} else {
    "host"
}
$markdown = New-Object System.Collections.Generic.List[string]
$markdown.Add("# Claw Quality Gate Evidence")
$markdown.Add("")
$markdown.Add("- Run ID: $script:QualityRunId")
$markdown.Add("- Schema version: $script:QualityEvidenceSchemaVersion")
$markdown.Add("- Started (UTC): $($runStartedUtc.ToString('o'))")
$markdown.Add("- Generated (UTC): $($generatedUtc.ToString('o'))")
$markdown.Add("- Commit (initial/final): $(if ($commit) { $commit } else { 'UNAVAILABLE' }) / $(if ($finalCommit) { $finalCommit } else { 'UNAVAILABLE' })")
$markdown.Add("- Dirty tree (initial/final): $(if ($null -eq $dirty) { 'UNKNOWN' } else { $dirty }) / $(if ($null -eq $finalDirty) { 'UNKNOWN' } else { $finalDirty })")
$markdown.Add("- Repository root: $(if ($repositoryRoot) { $repositoryRoot } else { 'UNAVAILABLE' })")
$markdown.Add("- Repository root identity stable: **$rootIdentityStable**")
$markdown.Add("- Repository state stable: **$repositoryStable** (gate snapshots stable: **$gateStatesStable**)")
$markdown.Add("- Stage: $Stage")
$markdown.Add("- Execution location: $executionLocation")
$markdown.Add("- Status: **$status**")
$markdown.Add("- Completed: **True**")
$markdown.Add("- Resolved report directory: $(ConvertTo-MarkdownCell $ReportDir)")
$markdown.Add("- Resolved log directory: $(ConvertTo-MarkdownCell $LogDir)")
$markdown.Add("- Resolved Cargo target: $(ConvertTo-MarkdownCell $cargoTargetDir)")
$markdown.Add("- Cargo target marker SHA-256: $cargoTargetMarkerSha256")
$markdown.Add("- Cargo target logical bytes (initial/final/budget): $initialCargoTargetBytes / $finalCargoTargetBytes / $script:MaxCargoTargetBytes")
$markdown.Add(("- Required Rust version: " + [char]96 + $requiredRustVersion + [char]96))
$markdown.Add("- Rust version probes match required version: **$rustVersionMatches**")
if ($rustVersionReason) {
    $markdown.Add("- Unverified reason: $(ConvertTo-MarkdownCell $rustVersionReason)")
}
$markdown.Add(("- Required embodied Python version: " + [char]96 + $requiredPythonVersion + [char]96))
$markdown.Add("- Embodied Python version probe matches required version: **$pythonVersionMatches**")
if ($pythonVersionReason) {
    $markdown.Add("- Unverified reason (python): $(ConvertTo-MarkdownCell $pythonVersionReason)")
}
$markdown.Add("- Score: **$scoreText**")
$markdown.Add("- Evidence coverage: **$evidenceCoverage%** ($evidencedGateCount/$requiredGateCount hard gates)")
$markdown.Add("- Local gate verified: **$localGateVerified**")
$markdown.Add("- Release eligible: **False** (local attestation scope)")
$markdown.Add("- Embedded release eligible: **False** (matching-artifact HIL evidence is NotRun)")
$markdown.Add("")
$markdown.Add("A score below 100 is never a release threshold. NotRun, skipped gates, policy downgrades, missing evidence, or a dirty tree make the result UNVERIFIED.")
$markdown.Add("")
$markdown.Add("## Lockfiles")
$markdown.Add("")
$markdown.Add("| Path | Initial status | Initial SHA-256 | Final status | Final SHA-256 | Stable |")
$markdown.Add("|---|---|---|---|---|---|")
foreach ($lock in $lockfileComparisons) {
    $markdown.Add("| $(ConvertTo-MarkdownCell $lock.Path) | $($lock.InitialStatus) | $($lock.InitialSha256) | $($lock.FinalStatus) | $($lock.FinalSha256) | $($lock.Stable) |")
}
$markdown.Add("")
$markdown.Add("## Toolchain")
$markdown.Add("")
$markdown.Add("| Tool | Command | Exit | Version |")
$markdown.Add("|---|---|---:|---|")
foreach ($entry in $toolchain.GetEnumerator()) {
    $markdown.Add("| $($entry.Key) | $(ConvertTo-MarkdownCell $entry.Value.Command) | $($entry.Value.ExitCode) | $(ConvertTo-MarkdownCell $entry.Value.Output) |")
}
$markdown.Add("")
$markdown.Add("## Fixed categories")
$markdown.Add("")
$markdown.Add("| Category | Weight | Status | Earned |")
$markdown.Add("|---|---:|---|---:|")
foreach ($category in $categoryResults) {
    $markdown.Add("| $($category.Name) | $($category.Weight) | $($category.Status) | $($category.EarnedPoints) |")
}
$markdown.Add("")
$markdown.Add("## Hard gates")
$markdown.Add("")
$markdown.Add("| Stage | Category | Gate | Status | Command | Exit | Duration (ms) | Log | Log SHA-256 | Log bytes | Truncated | Note |")
$markdown.Add("|---|---|---|---|---|---:|---:|---|---|---:|---|---|")
foreach ($result in $results) {
    $markdown.Add("| $($result.Stage) | $($result.Category) | $($result.Name) | $($result.Status) | $(ConvertTo-MarkdownCell $result.Command) | $($result.ExitCode) | $($result.DurationMs) | $(ConvertTo-MarkdownCell $result.LogPath) | $($result.LogSha256) | $($result.LogBytes) | $($result.LogTruncated) | $(ConvertTo-MarkdownCell $result.Note) |")
}
$markdown.Add("")
$markdown.Add("## Per-gate repository snapshots")
$markdown.Add("")
$markdown.Add("| Stage | Gate | Root | Commit | Dirty | Lockfiles | Stable |")
$markdown.Add("|---|---|---|---|---|---|---|")
foreach ($result in $results | Where-Object { $null -ne $_.postRepository }) {
    $snapshot = $result.postRepository
    $lockSummary = @($snapshot.lockfiles | ForEach-Object { "{0}:{1}:{2}" -f $_.Path, $_.Status, $_.Sha256 }) -join "; "
    $markdown.Add("| $($result.Stage) | $($result.Name) | $(ConvertTo-MarkdownCell $snapshot.root) | $($snapshot.commit) | $($snapshot.dirty) | $(ConvertTo-MarkdownCell $lockSummary) | $($snapshot.stable) |")
}
$markdownText = ([string]::Join([Environment]::NewLine, [string[]]$markdown)) + [Environment]::NewLine
[System.IO.File]::WriteAllText($markdownTempPath, $markdownText, [System.Text.UTF8Encoding]::new($false))

# The temp files are included in the capacity probe. A failure here or during
# either same-directory rename cleans every newly-created path and therefore
# cannot leave a partial report that looks complete to a later consumer.
Assert-QualityPathChain -Path $ReportDir -RepositoryRoot $repositoryRoot
Assert-EvidenceCapacity -Root $ReportDir
if ((Test-Path -LiteralPath $markdownPath) -or (Test-Path -LiteralPath $jsonPath)) {
    throw "Quality evidence final path already exists for run $reportId"
}
try {
    [System.IO.File]::Move($markdownTempPath, $markdownPath)
    $script:PublishedEvidencePaths += $markdownPath
    [System.IO.File]::Move($jsonTempPath, $jsonPath)
    $script:PublishedEvidencePaths += $jsonPath
    $script:EvidenceTempPaths = @()
}
catch {
    foreach ($publishedPath in @($script:PublishedEvidencePaths)) {
        if (Test-Path -LiteralPath $publishedPath) {
            Remove-Item -LiteralPath $publishedPath -Force -ErrorAction SilentlyContinue
        }
    }
    throw "Unable to atomically publish complete quality evidence: $($_.Exception.Message)"
}

Write-Host ""
Write-Host "Quality gate summary" -ForegroundColor Cyan
$results | Format-Table Stage, Category, Name, Status, ExitCode, DurationMs -AutoSize
Write-Host ("Status: {0}; score: {1}; local gate verified: {2}" -f $status, $scoreText, $localGateVerified)
Write-Host "Markdown evidence: $markdownPath"
Write-Host "JSON evidence: $jsonPath"

$selectedFailure = @($results | Where-Object {
    $selectedStages -contains $_.Stage -and $_.Status -eq "Fail" -and
    ($_.Required -or $_.Stage -eq "quick" -or $_.Stage -eq "core")
}).Count -gt 0
# NotRun is not a pass. Under a partial stage every unselected stage's required
# gates are recorded NotRun, and `-Stage all` already refuses to exit 0 unless
# localGateVerified; without this arm a partial run exited 0 while its own
# status field said UNVERIFIED, so any caller checking only $LASTEXITCODE read
# UNVERIFIED as green. Advisory steps stay excluded because $hasNotRun already
# requires Required, and every quick/core step is Required=false by construction.
if ($selectedFailure -or $hasNotRun -or ($Stage -eq "all" -and -not $localGateVerified)) {
    $script:QualityExitCode = 1
    if (-not $selectedFailure -and $hasNotRun) {
        Write-Host ("Exit code 1: {0} required gate(s) were NotRun, so this run is UNVERIFIED and cannot be read as a pass." -f
            @($results | Where-Object { $_.Required -and $_.Status -eq "NotRun" }).Count) -ForegroundColor Red
    }
}
else {
    $script:QualityExitCode = 0
}
}
catch {
    # Record the abort before `finally` removes the unpublished temporary files,
    # so an aborted run is distinguishable from a run that never started. Only
    # the gate names that already have a recorded status are listed; this is a
    # receipt of where the run stopped, not a report.
    # An abort can happen before $results exists, so an empty pipeline would
    # otherwise serialize as a single all-null gate entry.
    $partialGates = @()
    if ($null -ne $results) {
        $partialGates = @($results | ForEach-Object {
            [ordered]@{
                Stage    = $_.Stage
                Name     = $_.Name
                Required = $_.Required
                Status   = $_.Status
                ExitCode = $_.ExitCode
            }
        })
    }
    # The report directory is created further down, so an abort before that point
    # would otherwise lose the receipt to a missing-directory error.
    New-Item -ItemType Directory -Force -Path $ReportDir -ErrorAction SilentlyContinue | Out-Null
    $abortReason = $_.Exception.Message
    if ($null -ne $initialCargoTargetBytes -or $null -ne $finalCargoTargetBytes) {
        $abortReason += " (Cargo target logical bytes: initial=$initialCargoTargetBytes, final=$finalCargoTargetBytes, budget=$script:MaxCargoTargetBytes)"
    }
    Write-AbortedRunRecord -ReportDir $ReportDir -RunId $script:QualityRunId -Stage $Stage `
        -StartedUtc $runStartedUtc -Reason $abortReason -Gates $partialGates
    $script:QualityExitCode = 1
    throw
}
finally {
    # Skip null entries explicitly: an abort before the temp paths are created
    # leaves the EvidenceTempPaths variable undefined, and wrapping that in an array
    # yields one element that is null. Test-Path on a null path throws, which replaced
    # the original exception with an unrelated null-path error and hid the real failure.
    foreach ($temporaryPath in @($script:EvidenceTempPaths | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })) {
        if (Test-Path -LiteralPath $temporaryPath) {
            Remove-Item -LiteralPath $temporaryPath -Force -ErrorAction SilentlyContinue
        }
    }
    if ($null -eq $previousCargoTargetDir) {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    }
    else {
        $env:CARGO_TARGET_DIR = $previousCargoTargetDir
    }
    if ($CleanupCargoTarget -and $null -ne $cargoTargetOwnership -and -not $cargoTargetBudgetCheckFailed) {
        Remove-OwnedCargoTarget -TargetPath $cargoTargetDir -RepositoryRoot $repositoryRoot -TaskId $script:CargoTargetTaskId
    }
}

if ($script:QualityExitCode -ne 0) { exit 1 }
exit 0
