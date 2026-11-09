$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$repoRoot = Split-Path -Parent $PSScriptRoot
$scriptPath = Join-Path $repoRoot "scripts/promote-release-candidate.ps1"
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count -ne 0) { throw "Promotion script does not parse: $parseErrors" }
foreach ($name in @(
    "Fail", "Require-File", "Require-Property", "Require-String", "Require-Boolean", "Require-Integer",
    "Require-Object", "Require-Identifier", "Require-Sha256", "Require-CommitSha", "Read-JsonFile",
    "Find-UniqueFile", "Find-ArtifactDirectory", "Get-LockHashes", "Compare-Value", "Get-ExpectedArtifacts",
    "Assert-RuntimePackage", "Validate-QualityProvenance", "Validate-QualityBuildMetadata", "Validate-QualityEvidence", "Add-Archive"
)) {
    $definition = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq $name }, $true))
    if ($definition.Count -ne 1) { throw "Expected one $name function in promotion script" }
    . ([scriptblock]::Create($definition[0].Extent.Text))
}

function New-TestPackage([string]$Path, [string]$Fault = "") {
    $file = [System.IO.File]::Create($Path)
    $gzip = [System.IO.Compression.GZipStream]::new($file, [System.IO.Compression.CompressionMode]::Compress)
    $writer = [System.Formats.Tar.TarWriter]::new($gzip, [System.Formats.Tar.TarEntryFormat]::Gnu, $true)
    try {
        foreach ($name in @("bin/claw", "bin/claw-gateway", "lib/claw/libsqlite3.so.0")) {
            if ($Fault -eq "missing library" -and $name -eq "lib/claw/libsqlite3.so.0") { continue }
            $entryName = if ($Fault -eq "invalid path" -and $name -eq "bin/claw") { "../bin/claw" } else { $name }
            $entry = [System.Formats.Tar.GnuTarEntry]::new([System.Formats.Tar.TarEntryType]::RegularFile, $entryName)
            $entry.Mode = [System.IO.UnixFileMode]493
            $entry.DataStream = [System.IO.MemoryStream]::new([System.Text.Encoding]::UTF8.GetBytes($name))
            $writer.WriteEntry($entry)
        }
        $link = [System.Formats.Tar.GnuTarEntry]::new([System.Formats.Tar.TarEntryType]::SymbolicLink, "lib/claw/libsqlite3.so")
        $link.LinkName = if ($Fault -eq "wrong symlink") { "../../outside" } else { "libsqlite3.so.0" }
        $writer.WriteEntry($link)
    } finally {
        $writer.Dispose()
        $gzip.Dispose()
        $file.Dispose()
    }
}

function Assert-Rejected([scriptblock]$Action, [string]$Label) {
    $rejected = $false
    try { & $Action } catch { $rejected = $true }
    if (-not $rejected) { throw "$Label was accepted" }
}

$temporaryRoot = [System.IO.Path]::GetFullPath((Join-Path $repoRoot ".tmp"))
New-Item -ItemType Directory -Path $temporaryRoot -Force | Out-Null
if ((Get-Item -LiteralPath $temporaryRoot -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
    throw "Refusing to create fixtures under a linked .tmp directory"
}
$fixtureRoot = Join-Path $temporaryRoot ("release-candidate-artifact-test-" + [guid]::NewGuid().ToString("N"))
if (Test-Path -LiteralPath $fixtureRoot) { throw "Fixture directory already exists: $fixtureRoot" }
New-Item -ItemType Directory -Path $fixtureRoot -Force | Out-Null
try {
    $workflow = Get-Content -LiteralPath (Join-Path $repoRoot ".github/workflows/quality.yml") -Raw
    $block = [regex]::Match($workflow, "(?ms)^ {16}if ! python3 - .*? <<'PY'\r?\n(.*?)^ {10}PY\r?$")
    if (-not $block.Success) { throw "Could not locate the aggregate runtime package validator" }
    $validator = Join-Path $fixtureRoot "aggregate_validator.py"
    $validatorText = [regex]::Replace($block.Groups[1].Value, '(?m)^ {10}', '')
    [System.IO.File]::WriteAllText($validator, $validatorText, [System.Text.UTF8Encoding]::new($false))
    $python = Get-Command python3 -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $python) { $python = Get-Command python -ErrorAction Stop | Select-Object -First 1 }

    $hostPath = Join-Path $fixtureRoot "host"
    [System.IO.File]::WriteAllText($hostPath, "bin/claw", [System.Text.UTF8Encoding]::new($false))
    $hostHash = (Get-FileHash -LiteralPath $hostPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $packagePath = Join-Path $fixtureRoot "runtime.tar.gz"
    New-TestPackage $packagePath
    $packageHash = (Get-FileHash -LiteralPath $packagePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $packageSize = [long](Get-Item -LiteralPath $packagePath).Length
    Assert-RuntimePackage $packagePath $packageHash $packageSize $hostHash
    & $python.Source $validator $packagePath $hostHash
    if ($LASTEXITCODE -ne 0) { throw "Aggregate validator rejected a valid runtime package" }

    Assert-Rejected { Assert-RuntimePackage $packagePath ("0" * 64) $packageSize $hostHash } "Wrong package hash"
    Assert-Rejected { Assert-RuntimePackage $packagePath $packageHash $packageSize ("0" * 64) } "Wrong host hash"
    & $python.Source $validator $packagePath ("0" * 64) 2>&1 | Out-Null
    if ($LASTEXITCODE -eq 0) { throw "Aggregate validator accepted a wrong host hash" }
    foreach ($fault in @("missing library", "wrong symlink", "invalid path")) {
        $badPackage = Join-Path $fixtureRoot ($fault.Replace(" ", "-") + ".tar.gz")
        New-TestPackage $badPackage $fault
        $badHash = (Get-FileHash -LiteralPath $badPackage -Algorithm SHA256).Hash.ToLowerInvariant()
        $badSize = [long](Get-Item -LiteralPath $badPackage).Length
        Assert-Rejected { Assert-RuntimePackage $badPackage $badHash $badSize $hostHash } $fault
        & $python.Source $validator $badPackage $hostHash 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) { throw "Aggregate validator accepted $fault" }
    }

    $qualityRoot = Join-Path $fixtureRoot "quality"
    $binaryRoot = Join-Path $fixtureRoot "binary"
    New-Item -ItemType Directory -Path $qualityRoot, $binaryRoot | Out-Null
    $commit = "a" * 40
    $locks = Get-LockHashes $repoRoot
    $summary = [ordered]@{
        schemaVersion = 3; auditProvenanceComplete = $true; status = "VERIFIED"; releaseEligible = $true
        dirty = $false; repositoryIntegrity = $true; artifactIntegrity = $true; score = 100
        commit = $commit; checkedOutCommit = $commit; lockfiles = $locks; artifactValidationErrors = @()
        toolchain = @{ rust = "1.99.1" }
        provenance = @{ runId = 12345; runAttempt = 1; repository = "example/repo"; workflowPath = ".github/workflows/quality.yml"; workflowRef = "example/repo/.github/workflows/quality.yml@refs/heads/main"; ref = "refs/heads/main"; headSha = $commit; conclusion = "success" }
        audit = @{
            cargoAudit = @{ status = "passed"; conclusion = "success"; version = "0.22.1"; jsonSha256 = ("a" * 64); rustsecDbRevision = $commit; rustsecDbTreeHash = $commit }
            npmAudit = @{ status = "passed"; conclusion = "success"; registry = "https://example.invalid"; jsonSha256 = ("a" * 64) }
        }
        binaryArtifacts = @()
    }
    foreach ($spec in Get-ExpectedArtifacts) {
        $dir = Join-Path $binaryRoot $spec.EvidenceName
        New-Item -ItemType Directory -Path $dir | Out-Null
        Copy-Item -LiteralPath $hostPath -Destination (Join-Path $dir $spec.ArtifactFile)
        $manifest = [ordered]@{
            schemaVersion = 1; variant = $spec.Variant; platform = $spec.Platform; target = $spec.Target
            profile = $spec.Profile; profileDir = $spec.ProfileDir; features = $spec.Features
            artifactFile = $spec.ArtifactFile; artifactSha256 = $hostHash; sizeBytes = [long](Get-Item -LiteralPath $hostPath).Length
            maxBytes = $spec.MaxBytes; machine = $spec.Machine; architecture = $spec.Architecture
            commit = $commit; rustToolchain = "1.99.1"; lockfiles = $locks
        }
        $summaryEntry = [ordered]@{
            evidenceArtifact = $spec.EvidenceName; artifactFile = $spec.ArtifactFile; artifactSha256 = $hostHash
            downloadedSha256 = $hostHash; downloadedSizeBytes = [long](Get-Item -LiteralPath $hostPath).Length
            target = $spec.Target; profile = $spec.Profile; profileDir = $spec.ProfileDir
            commit = $commit; machine = $spec.Machine; architecture = $spec.Architecture; validated = $true
        }
        if ($spec.Variant -eq "linux-embedded-aarch64") {
            $runtimeFile = "claw-linux-embedded-aarch64-runtime.tar.gz"
            Copy-Item -LiteralPath $packagePath -Destination (Join-Path $dir $runtimeFile)
            $manifest.runtimePackageFile = $runtimeFile
            $manifest.runtimePackageSha256 = $packageHash
            $manifest.runtimePackageSizeBytes = $packageSize
            $summaryEntry.runtimePackageFile = $runtimeFile
            $summaryEntry.runtimePackageSha256 = $packageHash
            $summaryEntry.runtimePackageSizeBytes = $packageSize
            $summaryEntry.downloadedRuntimePackageSha256 = $packageHash
            $summaryEntry.downloadedRuntimePackageSizeBytes = $packageSize
            $runtimeManifest = $manifest
            $runtimeSummary = $summaryEntry
            $runtimeManifestPath = Join-Path $dir "artifact-manifest.json"
        }
        $manifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $dir "artifact-manifest.json") -Encoding utf8
        $summary.binaryArtifacts += $summaryEntry
    }
    $summaryPath = Join-Path $qualityRoot "summary.json"
    $summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $summaryPath -Encoding utf8
    $evidence = Validate-QualityEvidence $qualityRoot $binaryRoot $commit $repoRoot "12345"
    if ($evidence.Records.Count -ne 5) { throw "All five existing evidence variants must validate" }
    $runtimeManifest.runtimePackageFile = "../runtime.tar.gz"
    $runtimeManifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $runtimeManifestPath -Encoding utf8
    Assert-Rejected { Validate-QualityEvidence $qualityRoot $binaryRoot $commit $repoRoot "12345" } "Invalid manifest path"
    $runtimeManifest.runtimePackageFile = $runtimeFile
    $runtimeManifest.runtimePackageSha256 = "0" * 64
    $runtimeManifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $runtimeManifestPath -Encoding utf8
    Assert-Rejected { Validate-QualityEvidence $qualityRoot $binaryRoot $commit $repoRoot "12345" } "Wrong manifest package hash"
    $runtimeManifest.runtimePackageSha256 = $packageHash
    $runtimeManifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $runtimeManifestPath -Encoding utf8
    $runtimeSummary.downloadedRuntimePackageSha256 = "0" * 64
    $summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $summaryPath -Encoding utf8
    Assert-Rejected { Validate-QualityEvidence $qualityRoot $binaryRoot $commit $repoRoot "12345" } "Wrong downloaded package hash"
    $runtimeEvidencePackage = Join-Path (Split-Path -Parent $runtimeManifestPath) $runtimeFile
    foreach ($fault in @("missing library", "wrong symlink")) {
        $badPackage = Join-Path $fixtureRoot ($fault.Replace(" ", "-") + ".tar.gz")
        Copy-Item -LiteralPath $badPackage -Destination $runtimeEvidencePackage -Force
        $badHash = (Get-FileHash -LiteralPath $badPackage -Algorithm SHA256).Hash.ToLowerInvariant()
        $badSize = [long](Get-Item -LiteralPath $badPackage).Length
        $runtimeManifest.runtimePackageSha256 = $badHash
        $runtimeManifest.runtimePackageSizeBytes = $badSize
        $runtimeSummary.runtimePackageSha256 = $badHash
        $runtimeSummary.downloadedRuntimePackageSha256 = $badHash
        $runtimeSummary.runtimePackageSizeBytes = $badSize
        $runtimeSummary.downloadedRuntimePackageSizeBytes = $badSize
        $runtimeManifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $runtimeManifestPath -Encoding utf8
        $summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $summaryPath -Encoding utf8
        Assert-Rejected { Validate-QualityEvidence $qualityRoot $binaryRoot $commit $repoRoot "12345" } $fault
    }
    Copy-Item -LiteralPath $packagePath -Destination $runtimeEvidencePackage -Force

    $output = Join-Path $fixtureRoot "output"
    $staging = Join-Path $fixtureRoot "staging"
    New-Item -ItemType Directory -Path $output, $staging | Out-Null
    $runtimeRecord = @($evidence.Records | Where-Object { $_.Spec.Variant -eq "linux-embedded-aarch64" })[0]
    Copy-Item -LiteralPath (Join-Path $fixtureRoot "wrong-symlink.tar.gz") -Destination $runtimeEvidencePackage -Force
    Assert-Rejected { Add-Archive $runtimeRecord $output $staging } "Changed runtime package during copy"
    Copy-Item -LiteralPath $packagePath -Destination $runtimeEvidencePackage -Force
    foreach ($record in $evidence.Records) {
        $spec = $record.Spec
        $created = Add-Archive $record $output $staging
        if ($spec.Variant -eq "linux-embedded-aarch64") {
            if ($created.Sha256 -cne $packageHash -or $created.SizeBytes -ne $packageSize) { throw "Runtime package copy changed" }
        } elseif ($spec.Platform -eq "linux") {
            $listed = @(& tar -tzf $created.Path)
            if ($LASTEXITCODE -ne 0 -or "./$($spec.ArtifactFile)" -notin $listed -or "./artifact-manifest.json" -notin $listed) {
                throw "$($spec.EvidenceName) Linux package is missing its original files"
            }
        } else {
            $zip = [System.IO.Compression.ZipFile]::OpenRead($created.Path)
            try {
                $listed = @($zip.Entries | ForEach-Object { $_.FullName })
                if ($spec.ArtifactFile -notin $listed -or "artifact-manifest.json" -notin $listed) {
                    throw "$($spec.EvidenceName) Windows package is missing its original files"
                }
            } finally { $zip.Dispose() }
        }
    }
    Write-Output "Release candidate artifact fixtures passed."
} finally {
    $resolvedFixture = (Resolve-Path -LiteralPath $fixtureRoot).Path
    $expectedPrefix = $temporaryRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    if (-not $resolvedFixture.StartsWith($expectedPrefix, [System.StringComparison]::OrdinalIgnoreCase)) { throw "Refusing to remove fixture outside .tmp" }
    if ((Get-Item -LiteralPath $resolvedFixture -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint) { throw "Refusing to remove a linked fixture directory" }
    Remove-Item -LiteralPath $resolvedFixture -Recurse -Force
}
