$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$repoRoot = Split-Path -Parent $PSScriptRoot

function Import-TestedFunction([string]$Path, [string]$Name) {
    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count) { throw "Script does not parse: $Path" }
    $definition = $ast.Find({ param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $Name
    }, $true)
    if ($null -eq $definition) { throw "Missing function: $Name" }
    $source = $definition.Extent.Text.Replace("function $Name", "function script:$Name")
    $source = $source.Replace('$PSScriptRoot', "'" + (Split-Path -Parent $Path).Replace("'", "''") + "'")
    . ([scriptblock]::Create($source))
}

Import-TestedFunction (Join-Path $repoRoot "scripts/check-deploy-contracts.ps1") "Test-XtaskBinaryFresh"
$fixture = Join-Path $repoRoot (".tmp/deploy-entrypoints-" + [guid]::NewGuid().ToString("N"))
$inputs = @("Cargo.toml", "Cargo.lock", "xtask/Cargo.toml", "crates/claw-deploy-core/Cargo.toml",
    "crates/claw-probe-core/Cargo.toml", "xtask/src/main.rs", "crates/claw-deploy-core/src/lib.rs",
    "crates/claw-probe-core/src/lib.rs")
try {
    foreach ($input in $inputs) {
        $path = Join-Path $fixture $input
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
        [IO.File]::WriteAllText($path, "fixture")
    }
    $binary = Join-Path $fixture "xtask.exe"
    [IO.File]::WriteAllText($binary, "fixture")
    $binaryTime = [DateTime]::UtcNow.AddMinutes(1)
    [IO.File]::SetLastWriteTimeUtc($binary, $binaryTime)
    if (-not (Test-XtaskBinaryFresh $binary $fixture)) { throw "Fresh binary rejected" }
    foreach ($input in @("Cargo.toml", "Cargo.lock", "xtask/src/main.rs")) {
        $path = Join-Path $fixture $input
        [IO.File]::SetLastWriteTimeUtc($path, $binaryTime.AddMinutes(1))
        if (Test-XtaskBinaryFresh $binary $fixture) { throw "Stale input accepted: $input" }
        [IO.File]::SetLastWriteTimeUtc($path, $binaryTime.AddMinutes(-1))
    }
    $sourceDir = Join-Path $fixture "crates/claw-probe-core/src"
    Remove-Item -LiteralPath (Join-Path $sourceDir "lib.rs")
    if (Test-XtaskBinaryFresh $binary $fixture) { throw "Empty source tree accepted" }
    Remove-Item -LiteralPath $sourceDir
    if (Test-XtaskBinaryFresh $binary $fixture) { throw "Missing source tree accepted" }
    [IO.File]::WriteAllText($sourceDir, "not a directory")
    if (Test-XtaskBinaryFresh $binary $fixture) { throw "Unreadable source tree accepted" }
    Write-Output "PASS xtask freshness rejects stale manifests, lockfiles and unavailable sources"
} finally {
    if (Test-Path -LiteralPath $fixture) { Remove-Item -LiteralPath $fixture -Recurse -Force }
}

Import-TestedFunction (Join-Path $repoRoot "tests/quality_verify_image.ps1") "Get-DockerfileReferences"
$references = @(Get-DockerfileReferences @("FROM fsq-claw-old:tag AS old", " COPY --from=old /bin/tool /bin/tool", "RUN true"))
if ($references.Count -ne 2 -or $references[0].Ref -ne "fsq-claw-old:tag" -or $references[1].Ref -ne "old") {
    throw "Dockerfile FROM or COPY --from reference was omitted"
}
$qualitySource = [IO.File]::ReadAllText((Join-Path $repoRoot "scripts/quality-check.ps1"))
if ($qualitySource -notmatch '(?m)^\$script:VerifyImageRef = "fsq-claw-verify:20261119"\s*$') {
    throw "Default gate image still requires the retired alias"
}
Write-Output "PASS Dockerfile references and default image contract"

$originalVerify = $env:CLAW_VERIFY
try {
    foreach ($inContainer in @($false, $true)) {
        if ($inContainer) { $env:CLAW_VERIFY = "1" }
        else { Remove-Item Env:CLAW_VERIFY -ErrorAction SilentlyContinue }
        $plan = & pwsh -NoProfile -File (Join-Path $repoRoot "scripts/quality-check.ps1") -Stage hygiene -PlanOnly
        if ($LASTEXITCODE -ne 0) { throw "Quality plan failed" }
        $audit = @($plan | Where-Object { $_ -match '^hygiene/Security/required: cargo audit ' })
        $expected = "hygiene/Security/required: cargo audit --no-fetch"
        if ($inContainer) { $expected += " --db /opt/fsq-verification/advisory-db" }
        if ($audit.Count -ne 1 -or $audit[0] -ne $expected) {
            throw "Offline audit lost its required flags or container database"
        }
    }
} finally {
    if ($null -eq $originalVerify) { Remove-Item Env:CLAW_VERIFY -ErrorAction SilentlyContinue }
    else { $env:CLAW_VERIFY = $originalVerify }
}
Write-Output "PASS offline audit uses the pinned image database only in the container"

Import-TestedFunction (Join-Path $repoRoot "scripts/quality-check.ps1") "Invoke-ContainerizedQualityRun"
Import-Module (Join-Path $repoRoot 'scripts/quality-contracts.psm1') -Force
$dockerFixture = "$fixture-docker.ps1"
$dockerCacheRoot = Join-Path $fixture 'container-cache'
$originalCargoObservation = $env:CLAW_VERIFY_OBSERVE_CARGO
try {
    [IO.File]::WriteAllText($dockerFixture, @'
if ($args[0] -eq "volume") {
    $global:LASTEXITCODE = $global:nativeProbeExit
    $global:nativeProbeLines
    return
}
if ($args[0] -eq "run") { $global:capturedDockerArgs = @($args) }
$global:LASTEXITCODE = 0
'@)
    function script:Get-Command { [pscustomobject]@{ Source = $dockerFixture } }
    function script:Initialize-ContainerCargoTargetMount {}
    function script:Initialize-VerificationCache {}
    function script:Assert-VerificationCacheBudget { 0 }
    function script:Resolve-VerificationCacheRoot { $dockerCacheRoot }
    $Stage = "gui"
    $LogTailLines = ""
    $InventoryUntrackedFileLimit = ""
    foreach ($observationValue in @($null, '0', 'true', '01', '1 ', '1')) {
        if ($null -eq $observationValue) { Remove-Item Env:CLAW_VERIFY_OBSERVE_CARGO -ErrorAction SilentlyContinue }
        else { $env:CLAW_VERIFY_OBSERVE_CARGO = $observationValue }
        if ((Invoke-ContainerizedQualityRun "fixture-image") -ne 0) { throw "Container wrapper failed" }
        foreach ($directory in @("node_modules", "dist", "gen")) {
            $destination = "/repo/crates/claw-gui/$directory"
            if ($directory -eq "gen") { $destination = "/repo/crates/claw-gui/src-tauri/gen" }
            $mount = "$($repoRoot.Replace('\', '/'))/.tmp/container-gui/${directory}:$destination"
            if ($capturedDockerArgs -cnotcontains $mount) { throw "Missing isolated GUI output: $directory" }
        }
        if ($capturedDockerArgs -cnotcontains "$($repoRoot.Replace('\', '/')):/repo:ro" -or
            $capturedDockerArgs -cnotcontains "--rm" -or $capturedDockerArgs -cnotcontains "none") {
            throw "Container lost source isolation, lifecycle or network contract"
        }
        $expectedCache = (Resolve-VerificationCacheRoot -RepositoryRoot $repoRoot).Replace('\', '/')
        foreach ($mount in @("${expectedCache}:/verify-cache:ro", "${expectedCache}/cargo:/cargo", "${expectedCache}/target:/target", 'CLAW_VERIFY_CACHE_ROOT=/verify-cache')) {
            if ($capturedDockerArgs -cnotcontains $mount) { throw "External cache mount contract drifted: $mount" }
        }
        $forwardedObservation = @($capturedDockerArgs | Where-Object { $_.StartsWith('CLAW_VERIFY_OBSERVE_CARGO=') })
        $imagePositions = @(for ($index = 0; $index -lt $capturedDockerArgs.Count; $index++) {
            if ($capturedDockerArgs[$index] -ceq 'fixture-image') { $index }
        })
        if ($imagePositions.Count -ne 1) { throw 'Container image boundary changed' }
        if ($observationValue -ceq '1') {
            $flagIndex = [Array]::IndexOf($capturedDockerArgs, 'CLAW_VERIFY_OBSERVE_CARGO=1')
            if ($forwardedObservation.Count -ne 1 -or $flagIndex -le 0 -or
                $capturedDockerArgs[$flagIndex - 1] -cne '-e' -or $flagIndex -ge $imagePositions[0]) {
                throw 'Explicit Cargo observation was not forwarded before the image'
            }
        }
        elseif ($forwardedObservation.Count) { throw 'Cargo observation was forwarded without exact opt-in' }
    }
    [IO.Directory]::CreateDirectory($dockerCacheRoot) | Out-Null
    $repositoryOwner = ConvertTo-VerificationOwnerPath $repoRoot
    $cacheOwner = ConvertTo-VerificationOwnerPath $dockerCacheRoot
    [IO.File]::WriteAllText((Join-Path $dockerCacheRoot '.fsq-claw-verification-cache-volume'), "fsq-claw-verification-volume-v1`n$repositoryOwner`n$cacheOwner`nfixture-native-cache`n")
    $global:nativeProbeExit = 0
    $global:nativeProbeLines = @('local', '1', $repositoryOwner, $cacheOwner)
    if ((Invoke-ContainerizedQualityRun 'fixture-image') -ne 0) { throw 'Native container wrapper failed' }
    foreach ($mount in @('type=volume,source=fixture-native-cache,target=/verify-cache,readonly,volume-nocopy',
                         'type=volume,source=fixture-native-cache,target=/cargo,volume-subpath=cargo,volume-nocopy',
                         'type=volume,source=fixture-native-cache,target=/target,volume-subpath=target,volume-nocopy',
                         'CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control')) {
        if ($capturedDockerArgs -cnotcontains $mount) { throw "Native L1 mount contract drifted: $mount" }
    }
    Remove-Variable capturedDockerArgs -Scope Global
    $global:nativeProbeExit = 1
    $failure = $null
    try { Invoke-ContainerizedQualityRun 'fixture-image' | Out-Null } catch { $failure = $_.Exception.Message }
    if ($null -eq $failure -or $failure -notmatch 'missing or has a different owner' -or
        (Get-Variable capturedDockerArgs -Scope Global -ErrorAction SilentlyContinue)) { throw 'L1 started a container after native cache inspection failed' }
    Write-Output "PASS GUI output mounts preserve read-only source and isolated Linux dependencies"
} finally {
    if ($null -eq $originalCargoObservation) { Remove-Item Env:CLAW_VERIFY_OBSERVE_CARGO -ErrorAction SilentlyContinue }
    else { $env:CLAW_VERIFY_OBSERVE_CARGO = $originalCargoObservation }
    Remove-Item Function:Get-Command, Function:Initialize-ContainerCargoTargetMount, Function:Initialize-VerificationCache, Function:Assert-VerificationCacheBudget, Function:Resolve-VerificationCacheRoot -ErrorAction SilentlyContinue
    Remove-Variable capturedDockerArgs, nativeProbeExit, nativeProbeLines -Scope Global -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $dockerFixture) { Remove-Item -LiteralPath $dockerFixture }
    if (Test-Path -LiteralPath $fixture) {
        $temporaryRoot = [IO.Path]::GetFullPath((Join-Path $repoRoot '.tmp')).TrimEnd([char[]]@('\', '/'))
        if (-not [IO.Path]::GetFullPath($fixture).StartsWith($temporaryRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
            (Get-Item -LiteralPath $fixture -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unsafe container fixture cleanup' }
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}
