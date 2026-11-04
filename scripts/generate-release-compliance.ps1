<#!
.SYNOPSIS
    Generate reproducible release SBOM and third-party license materials.

.DESCRIPTION
    This wrapper is intentionally fail-closed.  It never installs tools or
    contacts a registry: the pinned tools must already be available locally.
    Cargo manifests are copied to a deterministic temporary workspace so the
    generators cannot write generated files into the repository tree.
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$StagingDir,

    [string]$Root = (Join-Path $PSScriptRoot ".."),

    [long]$SourceDateEpoch = -1
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
Set-StrictMode -Version 2.0

# Keep these declarations simple and visible to governance checks.  Do not
# widen a release by silently accepting a different generator version.
$ToolVersions = [ordered]@{
    CargoCycloneDx = "0.5.9"
    CycloneDxNpm    = "6.0.0"
    CargoAbout     = "0.9.1"
}
$NpmPackage = "@cyclonedx/cyclonedx-npm@6.0.0"

$OutputNames = @(
    "rust.cdx.json",
    "gui-npm.cdx.json",
    "sbom-index.json",
    "THIRD_PARTY_LICENSES.html",
    "license-manifest.json"
)

$rootPath = $null
$stagingPath = $null
$tempWorkspace = $null
$runException = $null
$createdOutputPaths = New-Object System.Collections.Generic.List[string]

$savedEnvironment = @{
    SOURCE_DATE_EPOCH = [Environment]::GetEnvironmentVariable("SOURCE_DATE_EPOCH", "Process")
    BOM_REPRODUCIBLE   = [Environment]::GetEnvironmentVariable("BOM_REPRODUCIBLE", "Process")
    CARGO_NET_OFFLINE  = [Environment]::GetEnvironmentVariable("CARGO_NET_OFFLINE", "Process")
}

function Resolve-NativeCommand {
    param(
        [Parameter(Mandatory = $true)]
        [string[]]$Names
    )

    foreach ($name in $Names) {
        $candidate = Get-Command -Name $name -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -ne $candidate) {
            return [string]$candidate.Source
        }
    }
    throw "required local command is unavailable: $($Names -join ', ')"
}

function Invoke-NativeChecked {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath,

        [Parameter(Mandatory = $true)]
        [string[]]$Arguments,

        [Parameter(Mandatory = $true)]
        [string]$WorkingDirectory,

        [Parameter(Mandatory = $true)]
        [string]$Description
    )

    $lines = @()
    $exitCode = 0
    Push-Location -LiteralPath $WorkingDirectory
    try {
        # A fixture or locally wrapped command may be a PowerShell script and
        # leave LASTEXITCODE untouched.  Reset it so a successful wrapper is
        # not mistaken for the previous native command's status.
        $global:LASTEXITCODE = 0
        $lines = @(& $FilePath @Arguments 2>&1)
        $exitValue = Get-Variable LASTEXITCODE -ValueOnly -ErrorAction SilentlyContinue
        if ($null -ne $exitValue) {
            $exitCode = [int]$exitValue
        }
    }
    finally {
        Pop-Location
    }

    $text = ($lines | ForEach-Object { [string]$_ }) -join "`n"
    if ($exitCode -ne 0) {
        if ([string]::IsNullOrWhiteSpace($text)) {
            $text = "no diagnostics"
        }
        throw "$Description failed with exit code ${exitCode}: $text"
    }
    return $text
}

function Assert-ToolVersion {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Label,

        [Parameter(Mandatory = $true)]
        [string]$Text,

        [Parameter(Mandatory = $true)]
        [string]$Expected
    )

    $escaped = [regex]::Escape($Expected)
    if ($Text -notmatch "(?<![0-9])$escaped(?![0-9])") {
        throw "$Label version probe did not report required version ${Expected}: $Text"
    }
}

function Get-Sha256Hex {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "cannot hash missing file: $Path"
    }
    return ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash).ToLowerInvariant()
}

function Get-InputSummary {
    param(
        [Parameter(Mandatory = $true)]
        [string]$RootPath,

        [Parameter(Mandatory = $true)]
        [string[]]$RelativePaths
    )

    $summary = [ordered]@{}
    foreach ($relativePath in $RelativePaths) {
        $absolutePath = Join-Path $RootPath $relativePath
        if (-not (Test-Path -LiteralPath $absolutePath -PathType Leaf)) {
            throw "cannot summarize missing release-compliance input: $relativePath"
        }
        $item = Get-Item -LiteralPath $absolutePath -Force
        $summary[$relativePath] = [ordered]@{
            sha256   = Get-Sha256Hex $absolutePath
            sizeBytes = [long]$item.Length
        }
    }
    return $summary
}

function Get-RepositorySnapshot {
    param(
        [Parameter(Mandatory = $true)]
        [string]$GitCommand,

        [Parameter(Mandatory = $true)]
        [string]$RootPath,

        [Parameter(Mandatory = $true)]
        [string]$Description
    )

    $headText = Invoke-NativeChecked $GitCommand @("-C", $RootPath, "rev-parse", "HEAD") $RootPath "$Description HEAD probe"
    $head = $headText.Trim().ToLowerInvariant()
    if ($head -notmatch "^[0-9a-f]{40}$") {
        throw "$Description HEAD probe did not return a full commit hash: $head"
    }

    $statusText = Invoke-NativeChecked $GitCommand @("-C", $RootPath, "status", "--porcelain=v1", "--untracked-files=all") $RootPath "$Description clean-state probe"
    $statusLines = @($statusText -split "`r?`n" | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) })
    return [ordered]@{
        clean       = ($statusLines.Count -eq 0)
        head        = $head
        status      = @($statusLines)
        statusCount = $statusLines.Count
    }
}

function Assert-InputSummaryStable {
    param(
        [Parameter(Mandatory = $true)]
        [System.Collections.IDictionary]$Initial,

        [Parameter(Mandatory = $true)]
        [System.Collections.IDictionary]$Final
    )

    foreach ($relativePath in @($Initial.Keys)) {
        if (-not $Final.Contains($relativePath)) {
            throw "release-compliance input disappeared while generating materials: $relativePath"
        }
        $initialHash = [string]$Initial[$relativePath].sha256
        $finalHash = [string]$Final[$relativePath].sha256
        if ($initialHash -ne $finalHash) {
            throw "release-compliance input drift detected while generating materials: $relativePath"
        }
    }
    foreach ($relativePath in @($Final.Keys)) {
        if (-not $Initial.Contains($relativePath)) {
            throw "unexpected release-compliance input appeared while generating materials: $relativePath"
        }
    }
}

function Get-ToolBinaryHashes {
    param(
        [Parameter(Mandatory = $true)]
        [System.Collections.IDictionary]$Commands
    )

    $hashes = [ordered]@{}
    foreach ($name in @($Commands.Keys)) {
        $hashes[$name] = Get-Sha256Hex ([string]$Commands[$name])
    }
    return $hashes
}

function Assert-ToolBinaryHashesStable {
    param(
        [Parameter(Mandatory = $true)]
        [System.Collections.IDictionary]$Initial,

        [Parameter(Mandatory = $true)]
        [System.Collections.IDictionary]$Final
    )

    foreach ($toolName in @($Initial.Keys)) {
        if (-not $Final.Contains($toolName)) {
            throw "release-compliance tool binary disappeared while generating materials: $toolName"
        }
        if ([string]$Initial[$toolName] -ne [string]$Final[$toolName]) {
            throw "release-compliance tool binary drift detected while generating materials: $toolName"
        }
    }
    foreach ($toolName in @($Final.Keys)) {
        if (-not $Initial.Contains($toolName)) {
            throw "unexpected release-compliance tool binary appeared while generating materials: $toolName"
        }
    }
}

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,

        [Parameter(Mandatory = $true)]
        [string]$Text
    )

    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Text, $encoding)
}

function Ensure-Directory {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    if (Test-Path -LiteralPath $Path) {
        $item = Get-Item -LiteralPath $Path -Force
        if (-not $item.PSIsContainer) {
            throw "path exists but is not a directory: $Path"
        }
        return
    }
    New-Item -ItemType Directory -Path $Path -Force | Out-Null
}

function New-PlaceholderSource {
    param(
        [Parameter(Mandatory = $true)]
        [string]$OriginalSourceDirectory,

        [Parameter(Mandatory = $true)]
        [string]$TemporarySourceDirectory
    )

    if (-not (Test-Path -LiteralPath $OriginalSourceDirectory -PathType Container)) {
        return
    }

    Ensure-Directory $TemporarySourceDirectory
    foreach ($sourceName in @("lib.rs", "main.rs")) {
        $originalSource = Join-Path $OriginalSourceDirectory $sourceName
        if (Test-Path -LiteralPath $originalSource -PathType Leaf) {
            $temporarySource = Join-Path $TemporarySourceDirectory $sourceName
            Write-Utf8NoBom $temporarySource "// Temporary metadata-only source placeholder.`n"
        }
    }
}

try {
    $rootItem = Get-Item -LiteralPath $Root -Force
    if (-not $rootItem.PSIsContainer) {
        throw "repository root is not a directory: $Root"
    }
    $rootPath = $rootItem.FullName

    Ensure-Directory $StagingDir
    $stagingPath = (Resolve-Path -LiteralPath $StagingDir).Path
    if ([string]::Equals($stagingPath.TrimEnd([char[]]@("\", "/")), $rootPath.TrimEnd([char[]]@("\", "/")), [StringComparison]::OrdinalIgnoreCase)) {
        throw "staging directory must not be the repository root"
    }

    foreach ($outputName in $OutputNames) {
        $outputPath = Join-Path $stagingPath $outputName
        if (Test-Path -LiteralPath $outputPath) {
            throw "refusing to overwrite existing staging output: $outputPath"
        }
        [void]$createdOutputPaths.Add($outputPath)
    }

    $requiredInputs = @(
        "Cargo.toml",
        "Cargo.lock",
        "LICENSE",
        "about.toml",
        "crates/claw-gui/package.json",
        "crates/claw-gui/package-lock.json"
    )
    foreach ($relativeInput in $requiredInputs) {
        $inputPath = Join-Path $rootPath $relativeInput
        if (-not (Test-Path -LiteralPath $inputPath -PathType Leaf)) {
            throw "required release-compliance input is missing: $relativeInput"
        }
    }

    $gitCommand = Resolve-NativeCommand @("git")

    $initialRepository = Get-RepositorySnapshot $gitCommand $rootPath "initial git"
    if (-not $initialRepository.clean) {
        $statusText = [string]::Join("; ", @($initialRepository.status))
        throw "release-compliance generation requires a clean repository before generation (status: $statusText)"
    }
    $head = [string]$initialRepository.head

    $inputPathList = New-Object System.Collections.Generic.List[string]
    foreach ($requiredInput in @(
        "Cargo.toml",
        "Cargo.lock",
        "crates/claw-gui/package.json",
        "crates/claw-gui/package-lock.json",
        "about.toml",
        "LICENSE"
    )) {
        [void]$inputPathList.Add($requiredInput)
    }
    $crateManifestFiles = @(Get-ChildItem -LiteralPath (Join-Path $rootPath "crates") -Recurse -Filter "Cargo.toml" -File | Sort-Object FullName)
    if ($crateManifestFiles.Count -eq 0) {
        throw "release-compliance input discovery found no crates/**/Cargo.toml workspace manifests"
    }
    foreach ($manifest in $crateManifestFiles) {
        $relativeManifest = $manifest.FullName.Substring($rootPath.Length).TrimStart([char[]]@("\", "/")).Replace("\", "/")
        if (-not $inputPathList.Contains($relativeManifest)) {
            [void]$inputPathList.Add($relativeManifest)
        }
    }
    $cargoConfigPath = Join-Path $rootPath ".cargo/config.toml"
    if (Test-Path -LiteralPath $cargoConfigPath -PathType Leaf) {
        [void]$inputPathList.Add(".cargo/config.toml")
    }
    $inputPaths = @($inputPathList)
    $initialInputs = Get-InputSummary $rootPath $inputPaths
    $cargoLockHash = [string]$initialInputs["Cargo.lock"].sha256
    $npmLockHash = [string]$initialInputs["crates/claw-gui/package-lock.json"].sha256

    $cargoCommand = Resolve-NativeCommand @("cargo")
    $cargoCycloneDxCommand = Resolve-NativeCommand @("cargo-cyclonedx", "cargo-cyclonedx.exe")
    $cargoAboutCommand = Resolve-NativeCommand @("cargo-about", "cargo-about.exe")
    $nodeCommand = Resolve-NativeCommand @("node", "node.exe")
    $npmCommand = Resolve-NativeCommand @("npm.cmd", "npm", "npx.cmd", "npx")
    $toolCommands = [ordered]@{
        cargo          = $cargoCommand
        cargoCyclonedx = $cargoCycloneDxCommand
        cargoAbout     = $cargoAboutCommand
        node           = $nodeCommand
        npm            = $npmCommand
    }
    $initialToolBinaryHashes = Get-ToolBinaryHashes $toolCommands

    if ($PSBoundParameters.ContainsKey("SourceDateEpoch") -and $SourceDateEpoch -lt 0) {
        throw "SOURCE_DATE_EPOCH must be a non-negative integer"
    }
    if (-not $PSBoundParameters.ContainsKey("SourceDateEpoch") -and $SourceDateEpoch -lt 0) {
        $environmentEpoch = [Environment]::GetEnvironmentVariable("SOURCE_DATE_EPOCH", "Process")
        if ([string]::IsNullOrWhiteSpace($environmentEpoch)) {
            # Existing release orchestration invokes this wrapper without an
            # explicit epoch.  The commit timestamp is deterministic for the
            # bound HEAD and is therefore a safe default; an invalid/missing
            # git timestamp still fails closed.
            $environmentEpoch = (Invoke-NativeChecked $gitCommand @("-C", $rootPath, "show", "-s", "--format=%ct", $head) $rootPath "SOURCE_DATE_EPOCH commit timestamp probe").Trim()
        }
        try {
            $SourceDateEpoch = [long]::Parse($environmentEpoch, [Globalization.CultureInfo]::InvariantCulture)
        }
        catch {
            throw "SOURCE_DATE_EPOCH must be a non-negative integer: $environmentEpoch"
        }
    }
    if ($SourceDateEpoch -lt 0) {
        throw "SOURCE_DATE_EPOCH must be a non-negative integer"
    }

    $cargoCycloneDxVersion = Invoke-NativeChecked $cargoCommand @("cyclonedx", "--version") $rootPath "cargo-cyclonedx version probe"
    Assert-ToolVersion "cargo-cyclonedx" $cargoCycloneDxVersion $ToolVersions.CargoCycloneDx

    $cargoAboutVersion = Invoke-NativeChecked $cargoCommand @("about", "--version") $rootPath "cargo-about version probe"
    Assert-ToolVersion "cargo-about" $cargoAboutVersion $ToolVersions.CargoAbout

    $nodeVersion = (Invoke-NativeChecked $nodeCommand @("--version") $rootPath "Node version probe").Trim()
    if ($nodeVersion -notmatch "^v[0-9]+(?:\.[0-9]+){2}(?:[-+].*)?$") {
        throw "Node version probe did not return a semantic version: $nodeVersion"
    }

    $npmVersion = (Invoke-NativeChecked $npmCommand @("--version") $rootPath "npm version probe").Trim()
    if ($npmVersion -notmatch "^[0-9]+(?:\.[0-9]+){2}(?:[-+].*)?$") {
        throw "npm version probe did not return a semantic version: $npmVersion"
    }

    $npmVersionArgs = @("exec", "--offline", "--package", $NpmPackage, "--", "cyclonedx-npm", "--version")
    $cyclonedxNpmVersion = Invoke-NativeChecked $npmCommand $npmVersionArgs (Join-Path $rootPath "crates/claw-gui") "cyclonedx-npm version probe"
    Assert-ToolVersion "cyclonedx-npm" $cyclonedxNpmVersion $ToolVersions.CycloneDxNpm

    # Keep child tools offline and reproducible, restoring caller state in the
    # finally block even when a generator fails.
    $env:SOURCE_DATE_EPOCH = [string]$SourceDateEpoch
    $env:BOM_REPRODUCIBLE = "1"
    $env:CARGO_NET_OFFLINE = "true"

    $tempWorkspace = Join-Path $rootPath ".tmp/rc-legal-sbom-workspace"
    if (Test-Path -LiteralPath $tempWorkspace) {
        Remove-Item -LiteralPath $tempWorkspace -Recurse -Force
    }
    Ensure-Directory $tempWorkspace

    $temporaryInputs = @("Cargo.toml", "Cargo.lock", "LICENSE", "about.toml")
    if ($inputPaths -contains ".cargo/config.toml") {
        $temporaryInputs += ".cargo/config.toml"
    }
    foreach ($relativeInput in $temporaryInputs) {
        $sourcePath = Join-Path $rootPath $relativeInput
        $temporaryPath = Join-Path $tempWorkspace $relativeInput
        $temporaryParent = Split-Path -Parent $temporaryPath
        Ensure-Directory $temporaryParent
        Copy-Item -LiteralPath $sourcePath -Destination $temporaryPath -Force
    }

    $temporaryRootSource = Join-Path $tempWorkspace "src"
    New-PlaceholderSource (Join-Path $rootPath "src") $temporaryRootSource

    $crateRoot = Join-Path $rootPath "crates"
    $temporaryCrateRoot = Join-Path $tempWorkspace "crates"
    $crateManifests = @(Get-ChildItem -LiteralPath $crateRoot -Recurse -Filter "Cargo.toml" -File)
    foreach ($manifest in $crateManifests) {
        $relativeManifest = $manifest.FullName.Substring($rootPath.Length).TrimStart([char[]]@("\", "/"))
        $temporaryManifest = Join-Path $tempWorkspace $relativeManifest
        $temporaryManifestParent = Split-Path -Parent $temporaryManifest
        Ensure-Directory $temporaryManifestParent
        Copy-Item -LiteralPath $manifest.FullName -Destination $temporaryManifest -Force

        $originalPackageRoot = Split-Path -Parent $manifest.FullName
        $temporaryPackageRoot = Split-Path -Parent $temporaryManifest
        New-PlaceholderSource (Join-Path $originalPackageRoot "src") (Join-Path $temporaryPackageRoot "src")
    }

    $temporaryManifestPath = Join-Path $tempWorkspace "Cargo.toml"
    $cargoCycloneDxArgs = @(
        "cyclonedx",
        "--locked",
        "--manifest-path", $temporaryManifestPath,
        "--format", "json",
        "--all",
        "--all-features",
        "--spec-version", "1.5"
    )
    [void](Invoke-NativeChecked $cargoCommand $cargoCycloneDxArgs $tempWorkspace "Rust CycloneDX generation")

    $rustCandidates = @(Get-ChildItem -LiteralPath $tempWorkspace -Recurse -Filter "claw.cdx.json" -File)
    if ($rustCandidates.Count -ne 1) {
        throw "Rust CycloneDX generation did not produce exactly one claw.cdx.json (found $($rustCandidates.Count))"
    }
    $rustOutputPath = Join-Path $stagingPath "rust.cdx.json"
    Copy-Item -LiteralPath $rustCandidates[0].FullName -Destination $rustOutputPath -Force

    $aboutTemplatePath = Join-Path $tempWorkspace "about.hbs"
    $aboutTemplate = @"
<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Third-party licenses</title>
<style>body{font-family:system-ui,sans-serif;line-height:1.45;margin:2rem}pre{white-space:pre-wrap;border:1px solid #ddd;padding:1rem;overflow:auto}h2{border-bottom:1px solid #ddd;padding-bottom:.25rem}</style>
</head><body><h1>Third-party licenses</h1>
<ul>{{#each overview}}<li><a href="#{{id}}">{{name}}</a> ({{count}})</li>{{/each}}</ul>
{{#each licenses}}<section><h2 id="{{id}}">{{name}} ({{id}})</h2>{{#each used_by}}<p><strong>{{crate.name}}</strong> {{crate.version}}{{#if path}} — {{path}}{{/if}}</p>{{/each}}<pre>{{text}}</pre></section>{{/each}}
</body></html>
"@
    Write-Utf8NoBom $aboutTemplatePath $aboutTemplate

    $licenseHtmlPath = Join-Path $stagingPath "THIRD_PARTY_LICENSES.html"
    $aboutHtmlArgs = @(
        "about", "generate",
        "--workspace",
        "--all-features",
        "--frozen",
        "--fail",
        "--manifest-path", $temporaryManifestPath,
        "--config", (Join-Path $tempWorkspace "about.toml"),
        "--output-file", $licenseHtmlPath,
        $aboutTemplatePath
    )
    [void](Invoke-NativeChecked $cargoCommand $aboutHtmlArgs $tempWorkspace "cargo-about HTML generation")

    $licenseManifestPath = Join-Path $stagingPath "license-manifest.json"
    $aboutJsonArgs = @(
        "about", "generate",
        "--workspace",
        "--all-features",
        "--frozen",
        "--fail",
        "--manifest-path", $temporaryManifestPath,
        "--config", (Join-Path $tempWorkspace "about.toml"),
        "--format", "json",
        "--output-file", $licenseManifestPath
    )
    [void](Invoke-NativeChecked $cargoCommand $aboutJsonArgs $tempWorkspace "cargo-about JSON generation")

    $guiPackageJsonPath = Join-Path $rootPath "crates/claw-gui/package.json"
    $guiOutputPath = Join-Path $stagingPath "gui-npm.cdx.json"
    $npmGenerateArgs = @(
        "exec", "--offline", "--package", $NpmPackage, "--",
        "cyclonedx-npm",
        "--package-lock-only",
        "--output-reproducible",
        "--output-format", "JSON",
        "--output-file", $guiOutputPath,
        $guiPackageJsonPath
    )
    [void](Invoke-NativeChecked $npmCommand $npmGenerateArgs (Join-Path $rootPath "crates/claw-gui") "GUI npm CycloneDX generation")

    foreach ($outputName in @("rust.cdx.json", "gui-npm.cdx.json", "THIRD_PARTY_LICENSES.html", "license-manifest.json")) {
        $outputPath = Join-Path $stagingPath $outputName
        if (-not (Test-Path -LiteralPath $outputPath -PathType Leaf)) {
            throw "release-compliance output is missing: $outputName"
        }
        $outputItem = Get-Item -LiteralPath $outputPath -Force
        if ($outputItem.Length -le 0) {
            throw "release-compliance output is empty: $outputName"
        }
    }

    foreach ($jsonName in @("rust.cdx.json", "gui-npm.cdx.json", "license-manifest.json")) {
        $jsonPath = Join-Path $stagingPath $jsonName
        try {
            $null = (Get-Content -LiteralPath $jsonPath -Raw) | ConvertFrom-Json
        }
        catch {
            throw "release-compliance output is not valid JSON: $jsonName ($($_.Exception.Message))"
        }
    }

    $finalInputs = Get-InputSummary $rootPath $inputPaths
    Assert-InputSummaryStable $initialInputs $finalInputs
    $finalRepository = Get-RepositorySnapshot $gitCommand $rootPath "final git"
    if (-not $finalRepository.clean) {
        $statusText = [string]::Join("; ", @($finalRepository.status))
        throw "release-compliance generation requires a clean repository after generation (status: $statusText)"
    }
    if ([string]$finalRepository.head -ne $head) {
        throw "git HEAD changed while generating release-compliance materials"
    }

    $repositoryStable = $initialRepository.clean -and $finalRepository.clean -and
        ([string]$initialRepository.head -eq [string]$finalRepository.head)
    $finalToolBinaryHashes = Get-ToolBinaryHashes $toolCommands
    Assert-ToolBinaryHashesStable $initialToolBinaryHashes $finalToolBinaryHashes
    $toolBinaryStable = $true

    $toolBinarySummary = [ordered]@{
        initial = $initialToolBinaryHashes
        final   = $finalToolBinaryHashes
        stable  = $toolBinaryStable
    }
    $toolBinaryRecord = [ordered]@{}
    foreach ($toolName in @($initialToolBinaryHashes.Keys)) {
        $toolBinaryRecord[$toolName] = $initialToolBinaryHashes[$toolName]
    }
    # Keep the direct tool-name entries for existing consumers while exposing
    # the before/after attestation for strict release promotion checks.
    $toolBinaryRecord["initial"] = $initialToolBinaryHashes
    $toolBinaryRecord["final"] = $finalToolBinaryHashes
    $toolBinaryRecord["stable"] = $toolBinaryStable

    $artifactRecords = @()
    foreach ($artifactName in @("rust.cdx.json", "gui-npm.cdx.json", "THIRD_PARTY_LICENSES.html", "license-manifest.json")) {
        $artifactPath = Join-Path $stagingPath $artifactName
        $artifactRecords += [ordered]@{
            name   = $artifactName
            sha256 = Get-Sha256Hex $artifactPath
        }
    }
    $indexObject = [ordered]@{
        schemaVersion     = 1
        project            = "fsq-claw"
        head               = $head
        cargoLockSha256    = $cargoLockHash
        npmLockSha256      = $npmLockHash
        sourceDateEpoch    = $SourceDateEpoch
        initialRepository  = $initialRepository
        finalRepository    = $finalRepository
        repositoryStable   = $repositoryStable
        inputs             = [ordered]@{
            initial = $initialInputs
            final   = $finalInputs
            stable  = $true
        }
        tools              = [ordered]@{
            cargoCyclonedx = $ToolVersions.CargoCycloneDx
            cyclonedxNpm    = $ToolVersions.CycloneDxNpm
            cargoAbout      = $ToolVersions.CargoAbout
            nodeVersion     = $nodeVersion
            npmVersion      = $npmVersion
            binarySha256    = $initialToolBinaryHashes
            binarySha256Final = $finalToolBinaryHashes
            binarySha256Stable = $toolBinaryStable
        }
        nodeVersion        = $nodeVersion
        npmVersion         = $npmVersion
        toolBinaries       = $toolBinaryRecord
        toolBinarySummary  = $toolBinarySummary
        artifacts          = $artifactRecords
    }
    $indexPath = Join-Path $stagingPath "sbom-index.json"
    $indexJson = $indexObject | ConvertTo-Json -Depth 10
    Write-Utf8NoBom $indexPath ($indexJson + "`n")

    # Re-read the index to catch serialization or encoding mistakes before the
    # wrapper reports success.
    $null = (Get-Content -LiteralPath $indexPath -Raw) | ConvertFrom-Json
}
catch {
    $runException = $_.Exception
    foreach ($createdPath in $createdOutputPaths) {
        if (Test-Path -LiteralPath $createdPath -PathType Leaf) {
            Remove-Item -LiteralPath $createdPath -Force -ErrorAction SilentlyContinue
        }
    }
}
finally {
    foreach ($environmentName in @("SOURCE_DATE_EPOCH", "BOM_REPRODUCIBLE", "CARGO_NET_OFFLINE")) {
        $savedValue = $savedEnvironment[$environmentName]
        if ($null -eq $savedValue) {
            Remove-Item -LiteralPath ("Env:" + $environmentName) -ErrorAction SilentlyContinue
        }
        else {
            Set-Item -Path ("Env:" + $environmentName) -Value $savedValue
        }
    }
    if ($null -ne $tempWorkspace -and (Test-Path -LiteralPath $tempWorkspace)) {
        Remove-Item -LiteralPath $tempWorkspace -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($null -ne $runException) {
    Write-Error ("release-compliance generation failed: " + $runException.Message)
    exit 1
}

Write-Output ("release-compliance materials generated in " + $stagingPath)
exit 0
