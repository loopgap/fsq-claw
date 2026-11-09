[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$QualityEvidenceRoot,

    [Parameter(Mandatory = $true)]
    [string]$BinaryEvidenceRoot,

    [Parameter(Mandatory = $true)]
    [string]$ExpectedCommit,

    [Parameter(Mandatory = $true)]
    [string]$OutputRoot,

    [string]$QualityRunId = "local-validation",

    [string]$QualityRunProvenancePath,

    [string]$SbomToolVersionsPath,

    [string]$RepositoryRoot = (Split-Path -Parent $PSScriptRoot),

    [string]$NsisPath,

    [switch]$ValidateOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Fail([string]$Message) {
    throw "release-candidate validation failed: $Message"
}

function Require-Directory([string]$Path, [string]$Label) {
    if ([string]::IsNullOrWhiteSpace($Path)) {
        Fail "$Label is empty"
    }
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        Fail "$Label does not exist: $Path"
    }
    return (Get-Item -LiteralPath $Path -Force).FullName
}

function Require-File([string]$Path, [string]$Label) {
    if ([string]::IsNullOrWhiteSpace($Path)) {
        Fail "$Label is empty"
    }
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Fail "$Label does not exist: $Path"
    }
    return (Get-Item -LiteralPath $Path -Force).FullName
}

function Require-Property($Object, [string]$Name, [string]$Context) {
    if ($null -eq $Object -or $null -eq $Object.PSObject.Properties[$Name]) {
        Fail "$Context is missing '$Name'"
    }
    return $Object.$Name
}

function Require-String($Object, [string]$Name, [string]$Context) {
    $value = Require-Property $Object $Name $Context
    if ($value -isnot [string] -or [string]::IsNullOrWhiteSpace($value)) {
        Fail "$Context.$Name must be a non-empty string"
    }
    return [string]$value
}

function Require-Boolean($Object, [string]$Name, [string]$Context) {
    $value = Require-Property $Object $Name $Context
    if ($value -isnot [bool]) {
        Fail "$Context.$Name must be a JSON boolean"
    }
    return [bool]$value
}

function Require-Integer($Object, [string]$Name, [string]$Context) {
    $value = Require-Property $Object $Name $Context
    if ($value -isnot [int] -and $value -isnot [long] -and $value -isnot [double]) {
        Fail "$Context.$Name must be numeric"
    }
    if ([double]$value -ne [math]::Truncate([double]$value)) {
        Fail "$Context.$Name must be an integer"
    }
    return [long]$value
}

function Require-Object($Object, [string]$Name, [string]$Context) {
    $value = Require-Property $Object $Name $Context
    if ($null -eq $value -or $value -is [string] -or $value -is [ValueType] -or $value -is [array]) {
        Fail "$Context.$Name must be a JSON object"
    }
    return $value
}

function Require-Identifier($Object, [string]$Name, [string]$Context) {
    $value = Require-Property $Object $Name $Context
    if ($value -is [string]) {
        if ([string]::IsNullOrWhiteSpace($value)) {
            Fail "$Context.$Name must be a non-empty identifier"
        }
        return [string]$value
    }
    if ($value -is [int] -or $value -is [long] -or $value -is [double]) {
        if ([double]$value -ne [math]::Truncate([double]$value) -or [long]$value -lt 1) {
            Fail "$Context.$Name must be a positive integer or non-empty string"
        }
        return [string]([long]$value)
    }
    Fail "$Context.$Name must be a positive integer or non-empty string"
}

function Require-Sha256([string]$Value, [string]$Context) {
    if ($Value -notmatch '^[0-9a-fA-F]{64}$') {
        Fail "$Context must be a 64-character SHA-256 value"
    }
    return $Value.ToLowerInvariant()
}

function Require-CommitSha([string]$Value, [string]$Context) {
    if ($Value -notmatch '^[0-9a-fA-F]{40}$') {
        Fail "$Context must be a 40-character commit SHA"
    }
    return $Value.ToLowerInvariant()
}

function Read-JsonFile([string]$Path, [string]$Label) {
    try {
        $json = Get-Content -LiteralPath $Path -Raw
        if ($PSVersionTable.PSVersion.Major -ge 6) {
            return ($json | ConvertFrom-Json -Depth 100)
        }
        return ($json | ConvertFrom-Json)
    } catch {
        Fail "$Label is not valid JSON: $($_.Exception.Message)"
    }
}

function Invoke-GitText([string]$Root, [string[]]$Arguments, [string]$Label) {
    $git = Get-Command git -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $git) {
        Fail "git is required to validate $Label"
    }
    $global:LASTEXITCODE = 0
    $lines = @(& $git.Source -C $Root @Arguments 2>&1)
    $exitCode = [int]$global:LASTEXITCODE
    if ($exitCode -ne 0) {
        $details = ($lines | ForEach-Object { [string]$_ }) -join "`n"
        if ([string]::IsNullOrWhiteSpace($details)) {
            $details = "no diagnostics"
        }
        Fail "$Label failed with exit code ${exitCode}: $details"
    }
    return (($lines | ForEach-Object { [string]$_ }) -join "`n").Trim()
}

function Assert-RepositoryState([string]$Root, [string]$Commit) {
    $providedRoot = [System.IO.Path]::GetFullPath($Root).TrimEnd([char[]]@("\", "/"))
    $gitRoot = Invoke-GitText $Root @("rev-parse", "--show-toplevel") "repository root probe"
    $canonicalGitRoot = [System.IO.Path]::GetFullPath($gitRoot).TrimEnd([char[]]@("\", "/"))
    if (-not [System.String]::Equals($providedRoot, $canonicalGitRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        Fail "RepositoryRoot is not the Git repository root: $Root"
    }
    $head = Invoke-GitText $Root @("rev-parse", "--verify", "HEAD") "repository HEAD probe"
    if ($head -notmatch '^[0-9a-fA-F]{40}$') {
        Fail "repository HEAD probe did not return a commit SHA: $head"
    }
    Compare-Value $head.ToLowerInvariant() $Commit "repository HEAD"
    $status = Invoke-GitText $Root @("status", "--porcelain=v1", "--untracked-files=all") "repository clean-state probe"
    if (-not [string]::IsNullOrWhiteSpace($status)) {
        Fail "calling repository must be clean; git status reported: $status"
    }
    return [pscustomobject]@{
        Root = $canonicalGitRoot
        Head = $head.ToLowerInvariant()
        Clean = $true
        Lockfiles = Get-LockHashes $Root
    }
}

function Find-UniqueFile([string]$Root, [string]$Name, [string]$Label) {
    $matches = @(Get-ChildItem -LiteralPath $Root -Recurse -File -Filter $Name -Force)
    if ($matches.Count -ne 1) {
        Fail "$Label must contain exactly one $Name (found $($matches.Count))"
    }
    return $matches[0].FullName
}

function Find-ArtifactDirectory([string]$Root, [string]$Name) {
    $directories = @(Get-ChildItem -LiteralPath $Root -Recurse -Directory -Force |
        Where-Object { $_.Name -eq $Name })
    $valid = @($directories | Where-Object {
        Test-Path -LiteralPath (Join-Path $_.FullName "artifact-manifest.json") -PathType Leaf
    })
    if ($valid.Count -ne 1) {
        Fail "binary evidence must contain exactly one $Name directory with artifact-manifest.json (found $($valid.Count))"
    }
    return $valid[0].FullName
}

function Get-LockHashes([string]$Root) {
    $cargo = Require-File (Join-Path $Root "Cargo.lock") "Cargo.lock"
    $gui = Require-File (Join-Path $Root "crates/claw-gui/package-lock.json") "GUI package-lock.json"
    return [ordered]@{
        "Cargo.lock" = (Get-FileHash -LiteralPath $cargo -Algorithm SHA256).Hash.ToLowerInvariant()
        "crates/claw-gui/package-lock.json" = (Get-FileHash -LiteralPath $gui -Algorithm SHA256).Hash.ToLowerInvariant()
    }
}

function Get-CrateManifestHashes([string]$Root) {
    $rootFullPath = [System.IO.Path]::GetFullPath($Root).TrimEnd([char[]]@("\\", "/"))
    $cratesRoot = Join-Path $rootFullPath "crates"
    $snapshot = [ordered]@{}
    if (-not (Test-Path -LiteralPath $cratesRoot -PathType Container)) {
        return $snapshot
    }
    $manifests = @(Get-ChildItem -LiteralPath $cratesRoot -Recurse -File -Filter "Cargo.toml" -Force | Sort-Object -Property FullName)
    foreach ($manifest in $manifests) {
        $relative = $manifest.FullName.Substring($rootFullPath.Length).TrimStart([char[]]@("\\", "/")) -replace "\\", "/"
        $snapshot[$relative] = [ordered]@{
            sha256 = (Get-FileHash -LiteralPath $manifest.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            sizeBytes = [long]$manifest.Length
        }
    }
    return $snapshot
}

function Compare-CrateManifestHashes($Initial, $Final, [string]$Context) {
    $initialKeys = @($Initial.Keys | ForEach-Object { [string]$_ })
    $finalKeys = @($Final.Keys | ForEach-Object { [string]$_ })
    if ($initialKeys.Count -ne $finalKeys.Count) {
        Fail "$Context changed the set of crates/**/Cargo.toml inputs"
    }
    foreach ($path in $initialKeys) {
        if (-not $Final.Contains($path)) {
            Fail "$Context is missing crates input $path"
        }
        $initialEntry = $Initial[$path]
        $finalEntry = $Final[$path]
        Compare-Value $finalEntry.sha256 $initialEntry.sha256 "$Context.$path.sha256"
        Compare-Value $finalEntry.sizeBytes $initialEntry.sizeBytes "$Context.$path.sizeBytes"
    }
}

function Get-ExpectedArtifacts {
    return @(
        [pscustomobject]@{ EvidenceName = "binary-size-pc-agent"; Variant = "pc-agent"; Platform = "linux"; Target = "x86_64-unknown-linux-gnu"; Profile = "release"; ProfileDir = "release"; ArtifactFile = "claw-pc-agent"; MaxBytes = 10485760; Features = "--no-default-features --features pc-agent"; Machine = "Advanced Micro Devices X86-64"; Architecture = "x86-64"; PackageExtension = ".tar.gz" }
        [pscustomobject]@{ EvidenceName = "binary-size-minimal"; Variant = "minimal"; Platform = "linux"; Target = "x86_64-unknown-linux-gnu"; Profile = "release"; ProfileDir = "release"; ArtifactFile = "claw-minimal"; MaxBytes = 5242880; Features = "--no-default-features --features minimal"; Machine = "Advanced Micro Devices X86-64"; Architecture = "x86-64"; PackageExtension = ".tar.gz" }
        [pscustomobject]@{ EvidenceName = "binary-size-linux-embedded-aarch64"; Variant = "linux-embedded-aarch64"; Platform = "linux"; Target = "aarch64-unknown-linux-gnu"; Profile = "embedded-release"; ProfileDir = "embedded-release"; ArtifactFile = "claw-linux-embedded-aarch64"; MaxBytes = 5242880; Features = "--no-default-features --features linux-embedded"; Machine = "AArch64"; Architecture = "aarch64"; PackageExtension = ".tar.gz" }
        [pscustomobject]@{ EvidenceName = "binary-size-windows-pc-agent"; Variant = "pc-agent"; Platform = "windows"; Target = "x86_64-pc-windows-msvc"; Profile = "release"; ProfileDir = "release"; ArtifactFile = "claw-pc-agent.exe"; MaxBytes = 10485760; Features = "--no-default-features --features pc-agent"; Machine = "0x8664"; Architecture = "x86-64"; PackageExtension = ".zip" }
        [pscustomobject]@{ EvidenceName = "binary-size-windows-minimal"; Variant = "minimal"; Platform = "windows"; Target = "x86_64-pc-windows-msvc"; Profile = "embedded-release"; ProfileDir = "embedded-release"; ArtifactFile = "claw-minimal.exe"; MaxBytes = 5242880; Features = "--no-default-features --features minimal"; Machine = "0x8664"; Architecture = "x86-64"; PackageExtension = ".zip" }
    )
}

function Compare-Value($Actual, $Expected, [string]$Context) {
    if ([string]$Actual -ne [string]$Expected) {
        Fail "$Context is '$Actual', expected '$Expected'"
    }
}

function Assert-RuntimePackage([string]$Path, [string]$PackageHash, [long]$PackageSize, [string]$HostHash) {
    $file = Require-File $Path "AArch64 runtime package"
    Compare-Value (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() $PackageHash "runtime package SHA-256"
    Compare-Value ([long](Get-Item -LiteralPath $file).Length) $PackageSize "runtime package size"
    if ($PackageSize -le 0) { Fail "runtime package must not be empty" }
    $names = @("bin/claw", "bin/claw-gateway", "lib/claw/libsqlite3.so.0", "lib/claw/libsqlite3.so")
    $seen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $fileStream = [System.IO.File]::OpenRead($file)
    $gzipStream = $null
    $reader = $null
    try {
        $gzipStream = [System.IO.Compression.GZipStream]::new($fileStream, [System.IO.Compression.CompressionMode]::Decompress)
        $reader = [System.Formats.Tar.TarReader]::new($gzipStream)
        while ($null -ne ($entry = $reader.GetNextEntry())) {
            if ($entry.Name -cnotin $names -or -not $seen.Add($entry.Name)) {
                Fail "runtime package contains an unexpected or duplicate path: $($entry.Name)"
            }
            if ($entry.Name -ceq "lib/claw/libsqlite3.so") {
                if ($entry.EntryType -ne [System.Formats.Tar.TarEntryType]::SymbolicLink -or $entry.LinkName -cne "libsqlite3.so.0") {
                    Fail "runtime package contains an invalid SQLite linker symlink"
                }
                continue
            }
            if ($entry.EntryType -notin @([System.Formats.Tar.TarEntryType]::RegularFile, [System.Formats.Tar.TarEntryType]::V7RegularFile) -or $entry.Length -le 0) {
                Fail "runtime package $($entry.Name) must be a non-empty regular file"
            }
            if ($entry.Name -clike "bin/*" -and (([int]$entry.Mode -band 73) -ne 73)) {
                Fail "runtime package $($entry.Name) must be executable"
            }
            if ($entry.Name -ceq "lib/claw/libsqlite3.so.0" -and (([int]$entry.Mode -band 292) -ne 292)) {
                Fail "runtime package SQLite library must be readable"
            }
            if ($entry.Name -ceq "bin/claw") {
                $hasher = [System.Security.Cryptography.SHA256]::Create()
                try {
                    $hostHashInPackage = ([System.BitConverter]::ToString($hasher.ComputeHash($entry.DataStream))).Replace("-", "").ToLowerInvariant()
                } finally {
                    $hasher.Dispose()
                }
                Compare-Value $hostHashInPackage $HostHash "runtime package host SHA-256"
            }
        }
        if ($seen.Count -ne $names.Count) { Fail "runtime package is missing required paths" }
    } finally {
        if ($null -ne $reader) { $reader.Dispose() }
        if ($null -ne $gzipStream) { $gzipStream.Dispose() }
        $fileStream.Dispose()
    }
}

function Validate-QualityProvenance($Summary, [string]$Commit, [string]$RunId) {
    $context = "quality summary.provenance"
    $provenance = Require-Object $Summary "provenance" "quality summary"
    $provenanceRunId = Require-Identifier $provenance "runId" $context
    Compare-Value $provenanceRunId $RunId "$context.runId"
    $runAttempt = Require-Integer $provenance "runAttempt" $context
    if ($runAttempt -lt 1) {
        Fail "$context.runAttempt must be at least 1"
    }
    [void](Require-String $provenance "repository" $context)
    Compare-Value (Require-String $provenance "workflowPath" $context) ".github/workflows/quality.yml" "$context.workflowPath"
    [void](Require-String $provenance "workflowRef" $context)
    $ref = Require-String $provenance "ref" $context
    if ($ref -notmatch '^refs/(heads|tags|pull)/') {
        Fail "$context.ref must be a fully qualified Git ref"
    }
    Compare-Value (Require-CommitSha (Require-String $provenance "headSha" $context) "$context.headSha") $Commit "$context.headSha"
    $conclusion = (Require-String $provenance "conclusion" $context).ToLowerInvariant()
    if ($conclusion -ne "success") {
        Fail "$context.conclusion must be success"
    }
    return $provenance
}

function Validate-QualityRunProvenance([string]$Path, $SummaryProvenance, [string]$Commit, [string]$RunId) {
    $apiPath = Require-File $Path "quality run provenance"
    $api = Read-JsonFile $apiPath "quality run provenance"
    $context = "quality run provenance"
    Compare-Value (Require-Identifier $api "runId" $context) (Require-Identifier $SummaryProvenance "runId" "quality summary.provenance") "$context.runId"
    $runAttempt = Require-Integer $api "runAttempt" $context
    if ($runAttempt -lt 1) {
        Fail "$context.runAttempt must be at least 1"
    }
    Compare-Value $runAttempt (Require-Integer $SummaryProvenance "runAttempt" "quality summary.provenance") "$context.runAttempt"
    Compare-Value (Require-String $api "repository" $context) (Require-String $SummaryProvenance "repository" "quality summary.provenance") "$context.repository"
    Compare-Value (Require-String $api "workflowPath" $context) (Require-String $SummaryProvenance "workflowPath" "quality summary.provenance") "$context.workflowPath"
    Compare-Value (Require-String $api "workflowRef" $context) (Require-String $SummaryProvenance "workflowRef" "quality summary.provenance") "$context.workflowRef"
    Compare-Value (Require-String $api "ref" $context) (Require-String $SummaryProvenance "ref" "quality summary.provenance") "$context.ref"
    $apiHead = Require-CommitSha (Require-String $api "head_sha" $context) "$context.head_sha"
    Compare-Value $apiHead $Commit "$context.head_sha"
    Compare-Value $apiHead (Require-CommitSha (Require-String $SummaryProvenance "headSha" "quality summary.provenance") "quality summary.provenance.headSha") "$context.head_sha"
    $apiConclusion = (Require-String $api "conclusion" $context).ToLowerInvariant()
    if ($apiConclusion -ne "success") {
        Fail "$context.conclusion must be success"
    }
    $summaryConclusion = (Require-String $SummaryProvenance "conclusion" "quality summary.provenance").ToLowerInvariant()
    Compare-Value $apiConclusion $summaryConclusion "$context.conclusion"
    return $api
}

function Validate-QualityBuildMetadata($Summary) {
    if ($null -ne $Summary.PSObject.Properties["toolchain"]) {
        $toolchain = Require-Object $Summary "toolchain" "quality summary"
    } else {
        $toolchain = [pscustomobject]@{}
        if ($null -ne $Summary.PSObject.Properties["rustToolchain"]) {
            $toolchain | Add-Member -NotePropertyName rustToolchain -NotePropertyValue $Summary.rustToolchain
        }
    }
    $rustToolchain = $null
    foreach ($name in @("rust", "rustToolchain", "rustc", "rustVersion")) {
        if ($null -eq $toolchain.PSObject.Properties[$name]) {
            continue
        }
        $candidate = $toolchain.$name
        if ($null -eq $candidate) {
            Fail "quality summary.toolchain.$name must be non-empty"
        }
        if ($candidate -is [string]) {
            $rustToolchain = Require-String $toolchain $name "quality summary.toolchain"
        } else {
            foreach ($nestedName in @("version", "toolchain", "rustToolchain")) {
                if ($null -ne $candidate.PSObject.Properties[$nestedName]) {
                    $rustToolchain = Require-String $candidate $nestedName "quality summary.toolchain.$name"
                    break
                }
            }
        }
        if (-not [string]::IsNullOrWhiteSpace([string]$rustToolchain)) {
            break
        }
    }
    if ([string]::IsNullOrWhiteSpace([string]$rustToolchain)) {
        Fail "quality summary.toolchain must include the Rust toolchain"
    }
    Compare-Value $rustToolchain "1.99.1" "quality summary.toolchain.rust"

    if ($null -ne $Summary.PSObject.Properties["audit"]) {
        $audit = Require-Object $Summary "audit" "quality summary"
    } else {
        $audit = [pscustomobject]@{}
        foreach ($name in @("cargoAuditEvidence", "cargoAuditState", "cargoAuditStatus", "cargoAuditVersion", "cargoAuditReportedVersion")) {
            if ($null -ne $Summary.PSObject.Properties[$name]) {
                $audit | Add-Member -NotePropertyName $name -NotePropertyValue $Summary.$name
            }
        }
    }
    $cargoAuditRecord = Require-Object $audit "cargoAudit" "quality summary.audit"
    $cargoAuditStatus = (Require-String $cargoAuditRecord "status" "quality summary.audit.cargoAudit").ToLowerInvariant()
    if ($cargoAuditStatus -ne "passed") {
        Fail "quality summary.audit.cargoAudit.status must be passed"
    }
    $cargoAuditConclusion = (Require-String $cargoAuditRecord "conclusion" "quality summary.audit.cargoAudit").ToLowerInvariant()
    if ($cargoAuditConclusion -ne "success") {
        Fail "quality summary.audit.cargoAudit.conclusion must be success"
    }
    [void](Require-String $cargoAuditRecord "version" "quality summary.audit.cargoAudit")
    [void](Require-Sha256 (Require-String $cargoAuditRecord "jsonSha256" "quality summary.audit.cargoAudit") "quality summary.audit.cargoAudit.jsonSha256")
    [void](Require-CommitSha (Require-String $cargoAuditRecord "rustsecDbRevision" "quality summary.audit.cargoAudit") "quality summary.audit.cargoAudit.rustsecDbRevision")
    [void](Require-CommitSha (Require-String $cargoAuditRecord "rustsecDbTreeHash" "quality summary.audit.cargoAudit") "quality summary.audit.cargoAudit.rustsecDbTreeHash")
    $npmAuditRecord = Require-Object $audit "npmAudit" "quality summary.audit"
    $npmAuditStatus = (Require-String $npmAuditRecord "status" "quality summary.audit.npmAudit").ToLowerInvariant()
    if ($npmAuditStatus -ne "passed") {
        Fail "quality summary.audit.npmAudit.status must be passed"
    }
    $npmAuditConclusion = (Require-String $npmAuditRecord "conclusion" "quality summary.audit.npmAudit").ToLowerInvariant()
    if ($npmAuditConclusion -ne "success") {
        Fail "quality summary.audit.npmAudit.conclusion must be success"
    }
    [void](Require-String $npmAuditRecord "registry" "quality summary.audit.npmAudit")
    [void](Require-Sha256 (Require-String $npmAuditRecord "jsonSha256" "quality summary.audit.npmAudit") "quality summary.audit.npmAudit.jsonSha256")
    $auditState = $null
    foreach ($name in @("cargoAuditEvidence", "cargoAuditState", "cargoAuditStatus", "status", "conclusion")) {
        if ($null -ne $audit.PSObject.Properties[$name]) {
            $auditState = Require-String $audit $name "quality summary.audit"
            break
        }
    }
    if ($null -eq $auditState -and $null -ne $audit.PSObject.Properties["cargoAudit"]) {
        $cargoAudit = $audit.cargoAudit
        if ($cargoAudit -is [string]) {
            $auditState = [string]$cargoAudit
        } elseif ($null -ne $cargoAudit.PSObject.Properties["status"]) {
            $auditState = Require-String $cargoAudit "status" "quality summary.audit.cargoAudit"
        } elseif ($null -ne $cargoAudit.PSObject.Properties["state"]) {
            $auditState = Require-String $cargoAudit "state" "quality summary.audit.cargoAudit"
        } elseif ($null -ne $cargoAudit.PSObject.Properties["conclusion"]) {
            $auditState = Require-String $cargoAudit "conclusion" "quality summary.audit.cargoAudit"
        }
    }
    if ([string]::IsNullOrWhiteSpace($auditState)) {
        Fail "quality summary.audit must include cargo-audit evidence"
    }
    $normalizedAuditState = $auditState.ToLowerInvariant()
    if ($normalizedAuditState -notin @("passed", "pass", "success", "verified", "ok")) {
        Fail "quality summary.audit cargo-audit evidence must be passed"
    }

    foreach ($name in @("npmAuditEvidence", "npmAuditState", "npmAuditStatus")) {
        if ($null -ne $audit.PSObject.Properties[$name]) {
            $npmState = (Require-String $audit $name "quality summary.audit").ToLowerInvariant()
            if ($npmState -notin @("passed", "pass", "success", "verified", "ok")) {
                Fail "quality summary.audit npm-audit evidence must be passed"
            }
            break
        }
    }

    $auditVersion = $null
    foreach ($name in @("cargoAuditVersion", "cargoAuditReportedVersion", "version")) {
        if ($null -ne $audit.PSObject.Properties[$name]) {
            $auditVersion = Require-String $audit $name "quality summary.audit"
            break
        }
    }
    if ($null -eq $auditVersion -and $null -ne $audit.PSObject.Properties["cargoAudit"]) {
        $cargoAudit = $audit.cargoAudit
        foreach ($name in @("version", "reportedVersion")) {
            if ($null -ne $cargoAudit.PSObject.Properties[$name]) {
                $auditVersion = Require-String $cargoAudit $name "quality summary.audit.cargoAudit"
                break
            }
        }
    }
    if ($null -ne $auditVersion -and $auditVersion -notmatch '(?<![0-9])0\.22\.1(?![0-9])') {
        Fail "quality summary.audit cargo-audit version must bind 0.22.1"
    }
    return [pscustomobject]@{
        Toolchain = $toolchain
        Audit = $audit
    }
}

function Validate-QualityEvidence([string]$QualityRoot, [string]$BinaryRoot, [string]$Commit, [string]$RepoRoot, [string]$RunId) {
    $summaryPath = Find-UniqueFile $QualityRoot "summary.json" "quality evidence"
    $summary = Read-JsonFile $summaryPath "quality summary"
    Compare-Value (Require-Integer $summary "schemaVersion" "quality summary") 3 "quality summary.schemaVersion"
    $provenance = Validate-QualityProvenance $summary $Commit $RunId
    if (-not (Require-Boolean $summary "auditProvenanceComplete" "quality summary")) {
        Fail "quality summary.auditProvenanceComplete must be true"
    }
    $buildMetadata = Validate-QualityBuildMetadata $summary
    Compare-Value (Require-String $summary "status" "quality summary") "VERIFIED" "quality summary.status"
    if (-not (Require-Boolean $summary "releaseEligible" "quality summary")) { Fail "quality summary.releaseEligible must be true" }
    $dirty = Require-Boolean $summary "dirty" "quality summary"
    if ($dirty) { Fail "quality summary.dirty must be false" }
    if (-not (Require-Boolean $summary "repositoryIntegrity" "quality summary")) { Fail "quality summary.repositoryIntegrity must be true" }
    if (-not (Require-Boolean $summary "artifactIntegrity" "quality summary")) { Fail "quality summary.artifactIntegrity must be true" }
    Compare-Value (Require-Integer $summary "score" "quality summary") 100 "quality summary.score"
    Compare-Value (Require-String $summary "commit" "quality summary") $Commit "quality summary.commit"
    Compare-Value (Require-String $summary "checkedOutCommit" "quality summary") $Commit "quality summary.checkedOutCommit"
    $qualityLock = Require-Property $summary "lockfiles" "quality summary"
    $repoLocks = Get-LockHashes $RepoRoot
    foreach ($lockName in $repoLocks.Keys) {
        $reported = Require-Sha256 (Require-String $qualityLock $lockName "quality summary.lockfiles") "quality summary.lockfiles.$lockName"
        Compare-Value $reported $repoLocks[$lockName] "quality summary.lockfiles.$lockName"
    }
    $errors = @(Require-Property $summary "artifactValidationErrors" "quality summary")
    if ($errors.Count -ne 0) { Fail "quality summary.artifactValidationErrors must be an empty array" }

    $expected = Get-ExpectedArtifacts
    $summaryArtifacts = Require-Property $summary "binaryArtifacts" "quality summary"
    if ($summaryArtifacts -isnot [array] -or $summaryArtifacts.Count -ne $expected.Count) {
        Fail "quality summary.binaryArtifacts must contain exactly $($expected.Count) entries"
    }
    $manifestFiles = @(Get-ChildItem -LiteralPath $BinaryRoot -Recurse -File -Filter "artifact-manifest.json" -Force)
    if ($manifestFiles.Count -ne $expected.Count) {
        Fail "binary evidence must contain exactly $($expected.Count) artifact-manifest.json files (found $($manifestFiles.Count))"
    }
    $records = @()
    foreach ($spec in $expected) {
        $dir = Find-ArtifactDirectory $BinaryRoot $spec.EvidenceName
        $manifestPath = Require-File (Join-Path $dir "artifact-manifest.json") "$($spec.EvidenceName) manifest"
        $manifest = Read-JsonFile $manifestPath "$($spec.EvidenceName) manifest"
        $context = "$($spec.EvidenceName) manifest"
        Compare-Value (Require-Integer $manifest "schemaVersion" $context) 1 "$context.schemaVersion"
        foreach ($field in @("variant", "platform", "target", "profile", "profileDir", "features", "artifactFile", "machine", "architecture", "commit", "rustToolchain")) {
            [void](Require-String $manifest $field $context)
        }
        Compare-Value $manifest.variant $spec.Variant "$context.variant"
        Compare-Value $manifest.platform $spec.Platform "$context.platform"
        Compare-Value $manifest.target $spec.Target "$context.target"
        Compare-Value $manifest.profile $spec.Profile "$context.profile"
        Compare-Value $manifest.profileDir $spec.ProfileDir "$context.profileDir"
        Compare-Value $manifest.features $spec.Features "$context.features"
        Compare-Value $manifest.artifactFile $spec.ArtifactFile "$context.artifactFile"
        Compare-Value $manifest.machine $spec.Machine "$context.machine"
        Compare-Value $manifest.architecture $spec.Architecture "$context.architecture"
        Compare-Value $manifest.commit $Commit "$context.commit"
        Compare-Value $manifest.rustToolchain "1.99.1" "$context.rustToolchain"
        $manifestLock = Require-Property $manifest "lockfiles" $context
        foreach ($lockName in $repoLocks.Keys) {
            $reported = Require-Sha256 (Require-String $manifestLock $lockName "$context.lockfiles") "$context.lockfiles.$lockName"
            Compare-Value $reported $repoLocks[$lockName] "$context.lockfiles.$lockName"
        }
        $binaryPath = Require-File (Join-Path $dir $spec.ArtifactFile) "$($spec.EvidenceName) binary"
        $actualHash = (Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
        $actualSize = (Get-Item -LiteralPath $binaryPath -Force).Length
        Compare-Value (Require-Sha256 (Require-String $manifest "artifactSha256" $context) "$context.artifactSha256") $actualHash "$context.artifactSha256"
        Compare-Value (Require-Integer $manifest "sizeBytes" $context) $actualSize "$context.sizeBytes"
        Compare-Value (Require-Integer $manifest "maxBytes" $context) $spec.MaxBytes "$context.maxBytes"
        if ($actualSize -gt $spec.MaxBytes) { Fail "$context binary exceeds $($spec.MaxBytes) bytes" }
        $runtimePackagePath = $null
        $runtimePackageHash = $null
        $runtimePackageSize = $null
        if ($spec.Variant -eq "linux-embedded-aarch64") {
            $runtimePackageFile = "claw-linux-embedded-aarch64-runtime.tar.gz"
            Compare-Value (Require-String $manifest "runtimePackageFile" $context) $runtimePackageFile "$context.runtimePackageFile"
            $runtimePackageHash = Require-Sha256 (Require-String $manifest "runtimePackageSha256" $context) "$context.runtimePackageSha256"
            $runtimePackageSize = Require-Integer $manifest "runtimePackageSizeBytes" $context
            $runtimePackagePath = Join-Path $dir $runtimePackageFile
            Assert-RuntimePackage $runtimePackagePath $runtimePackageHash $runtimePackageSize $actualHash
        }
        $summaryEntry = @($summaryArtifacts | Where-Object { $_.evidenceArtifact -eq $spec.EvidenceName })
        if ($summaryEntry.Count -ne 1) { Fail "quality summary has no unique $($spec.EvidenceName) artifact entry" }
        $entry = $summaryEntry[0]
        foreach ($field in @("artifactFile", "artifactSha256", "downloadedSha256", "downloadedSizeBytes", "target", "profile", "profileDir", "commit", "machine", "architecture")) {
            [void](Require-Property $entry $field "quality summary.$($spec.EvidenceName)")
        }
        Compare-Value $entry.artifactFile $spec.ArtifactFile "quality summary.$($spec.EvidenceName).artifactFile"
        Compare-Value $entry.target $spec.Target "quality summary.$($spec.EvidenceName).target"
        Compare-Value $entry.profile $spec.Profile "quality summary.$($spec.EvidenceName).profile"
        Compare-Value $entry.profileDir $spec.ProfileDir "quality summary.$($spec.EvidenceName).profileDir"
        Compare-Value $entry.commit $Commit "quality summary.$($spec.EvidenceName).commit"
        Compare-Value $entry.machine $spec.Machine "quality summary.$($spec.EvidenceName).machine"
        Compare-Value $entry.architecture $spec.Architecture "quality summary.$($spec.EvidenceName).architecture"
        Compare-Value (Require-Sha256 ([string]$entry.artifactSha256) "quality summary.$($spec.EvidenceName).artifactSha256") $actualHash "quality summary.$($spec.EvidenceName).artifactSha256"
        Compare-Value (Require-Sha256 ([string]$entry.downloadedSha256) "quality summary.$($spec.EvidenceName).downloadedSha256") $actualHash "quality summary.$($spec.EvidenceName).downloadedSha256"
        Compare-Value (Require-Integer $entry "downloadedSizeBytes" "quality summary.$($spec.EvidenceName)") $actualSize "quality summary.$($spec.EvidenceName).downloadedSizeBytes"
        if ($spec.Variant -eq "linux-embedded-aarch64") {
            $entryContext = "quality summary.$($spec.EvidenceName)"
            Compare-Value (Require-String $entry "runtimePackageFile" $entryContext) $runtimePackageFile "$entryContext.runtimePackageFile"
            Compare-Value (Require-Sha256 (Require-String $entry "runtimePackageSha256" $entryContext) "$entryContext.runtimePackageSha256") $runtimePackageHash "$entryContext.runtimePackageSha256"
            Compare-Value (Require-Sha256 (Require-String $entry "downloadedRuntimePackageSha256" $entryContext) "$entryContext.downloadedRuntimePackageSha256") $runtimePackageHash "$entryContext.downloadedRuntimePackageSha256"
            Compare-Value (Require-Integer $entry "runtimePackageSizeBytes" $entryContext) $runtimePackageSize "$entryContext.runtimePackageSizeBytes"
            Compare-Value (Require-Integer $entry "downloadedRuntimePackageSizeBytes" $entryContext) $runtimePackageSize "$entryContext.downloadedRuntimePackageSizeBytes"
        }
        if (-not (Require-Boolean $entry "validated" "quality summary.$($spec.EvidenceName)")) { Fail "quality summary.$($spec.EvidenceName).validated must be true" }
        $records += [pscustomobject]@{
            Spec = $spec
            Directory = $dir
            ManifestPath = $manifestPath
            Manifest = $manifest
            BinaryPath = $binaryPath
            SourceHash = $actualHash
            SourceSize = [long]$actualSize
            RuntimePackagePath = $runtimePackagePath
            RuntimePackageHash = $runtimePackageHash
            RuntimePackageSize = $runtimePackageSize
        }
    }
    return [pscustomobject]@{
        Summary = $summary
        SummaryPath = $summaryPath
        Provenance = $provenance
        Toolchain = $buildMetadata.Toolchain
        Audit = $buildMetadata.Audit
        Lockfiles = $repoLocks
        Records = $records
    }
}

function Get-PeInfo([string]$Path) {
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 64 -or $bytes[0] -ne 0x4d -or $bytes[1] -ne 0x5a) { Fail "NSIS candidate is not a PE image with an MZ header" }
    $peOffset = [BitConverter]::ToInt32($bytes, 0x3c)
    if ($peOffset -lt 0 -or $peOffset + 24 -ge $bytes.Length) { Fail "NSIS candidate has an invalid PE header offset" }
    if ($bytes[$peOffset] -ne 0x50 -or $bytes[$peOffset + 1] -ne 0x45 -or $bytes[$peOffset + 2] -ne 0 -or $bytes[$peOffset + 3] -ne 0) { Fail "NSIS candidate is missing the PE signature" }
    $machine = [BitConverter]::ToUInt16($bytes, $peOffset + 4)
    if ($machine -ne 0x8664) { Fail ("NSIS candidate has PE machine 0x{0:X4}; expected 0x8664" -f $machine) }
    $optional = $peOffset + 24
    if ($optional + 112 -gt $bytes.Length) { Fail "NSIS candidate has a truncated optional PE header" }
    $magic = [BitConverter]::ToUInt16($bytes, $optional)
    if ($magic -ne 0x20b) { Fail "NSIS candidate is not a PE32+ x64 image" }
    $numberDirectories = [BitConverter]::ToUInt32($bytes, $optional + 108)
    $certificateSize = 0
    if ($numberDirectories -gt 4 -and $optional + 112 + (8 * 4) + 4 -le $bytes.Length) {
        $certificateSize = [BitConverter]::ToUInt32($bytes, $optional + 112 + (8 * 4) + 4)
    }
    return [pscustomobject]@{ Machine = ("0x{0:X4}" -f $machine); Architecture = "x86-64"; Signed = ($certificateSize -gt 0) }
}

function Add-Archive([pscustomobject]$Record, [string]$Root, [string]$StagingRoot) {
    $spec = $Record.Spec
    $packageName = "claw-$($spec.Variant)-$($spec.Target)$($spec.PackageExtension)"
    $packagePath = Join-Path $Root $packageName
    if ($spec.Variant -eq "linux-embedded-aarch64") {
        Copy-Item -LiteralPath $Record.RuntimePackagePath -Destination $packagePath -Force
        Compare-Value (Get-FileHash -LiteralPath $packagePath -Algorithm SHA256).Hash.ToLowerInvariant() $Record.RuntimePackageHash "runtime package copy SHA-256"
        Compare-Value ([long](Get-Item -LiteralPath $packagePath).Length) $Record.RuntimePackageSize "runtime package copy size"
    } else {
        $dir = Join-Path $StagingRoot $spec.EvidenceName
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item -LiteralPath $Record.BinaryPath -Destination (Join-Path $dir $spec.ArtifactFile) -Force
        Copy-Item -LiteralPath $Record.ManifestPath -Destination (Join-Path $dir "artifact-manifest.json") -Force
        if ($spec.Platform -eq "linux") {
            $tar = Get-Command tar -ErrorAction SilentlyContinue
            if ($null -eq $tar) { Fail "tar is required to create Linux CLI package $packageName" }
            & $tar.Source -czf $packagePath -C $dir .
            if ($LASTEXITCODE -ne 0) { Fail "tar failed while creating $packageName" }
        } else {
            Compress-Archive -Path (Join-Path $dir "*") -DestinationPath $packagePath -CompressionLevel Optimal -Force
        }
    }
    $package = Get-Item -LiteralPath $packagePath -Force
    if ($spec.Variant -ne "linux-embedded-aarch64" -and $package.Length -gt $spec.MaxBytes) { Fail "$packageName exceeds its $($spec.MaxBytes)-byte CLI budget" }
    return [pscustomobject]@{
        Name = $packageName
        Path = $package.FullName
        Kind = "cli"
        Platform = $spec.Platform
        Target = $spec.Target
        Profile = $spec.Profile
        Machine = $spec.Machine
        Architecture = $spec.Architecture
        Signed = $false
        SourceArtifact = $spec.ArtifactFile
        SourceArtifactSha256 = $Record.SourceHash
        SourceSizeBytes = $Record.SourceSize
        SizeBytes = [long]$package.Length
        Sha256 = (Get-FileHash -LiteralPath $package.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    }
}

function Add-SupportingArtifact([string]$SourcePath, [string]$DestinationRoot, [string]$DestinationName, [string]$Kind) {
    $source = Require-File $SourcePath "$Kind evidence"
    $sourceItem = Get-Item -LiteralPath $source -Force
    $sourceHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant()
    $destination = Join-Path $DestinationRoot $DestinationName
    $sourceFullPath = [System.IO.Path]::GetFullPath($source)
    $destinationFullPath = [System.IO.Path]::GetFullPath($destination)
    if (-not [System.String]::Equals($sourceFullPath, $destinationFullPath, [System.StringComparison]::OrdinalIgnoreCase)) {
        Copy-Item -LiteralPath $source -Destination $destination -Force
    }
    $destinationItem = Get-Item -LiteralPath $destination -Force
    $destinationHash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash.ToLowerInvariant()
    Compare-Value $destinationHash $sourceHash "$Kind evidence copy hash"
    return [pscustomobject]@{
        Name = $DestinationName
        Path = $destinationItem.FullName
        Kind = $Kind
        Platform = "evidence"
        Target = "evidence"
        Profile = "none"
        Machine = "n/a"
        Architecture = "n/a"
        Signed = $false
        SourceArtifact = $sourceItem.Name
        SourceArtifactSha256 = $sourceHash
        SourceSizeBytes = [long]$sourceItem.Length
        SizeBytes = [long]$destinationItem.Length
        Sha256 = $destinationHash
    }
}

function Validate-SbomToolVersions([string]$Path, $Index, $Summary) {
    $toolRecord = Read-JsonFile (Require-File $Path "SBOM tool versions") "SBOM tool versions"
    $context = "SBOM tool versions"
    $expectedVersions = [ordered]@{
        cargoCyclonedx = "0.5.9"
        cargoAbout = "0.9.1"
        cyclonedxNpm = "6.0.0"
    }
    foreach ($toolName in $expectedVersions.Keys) {
        $version = Require-String $toolRecord $toolName $context
        $expectedVersion = $expectedVersions[$toolName]
        if ($version -notmatch "(?<![0-9])$([regex]::Escape($expectedVersion))(?![0-9])") {
            Fail "$context.$toolName must bind pinned version $expectedVersion (got '$version')"
        }
    }
    $sidecarNodeVersion = Require-String $toolRecord "nodeVersion" $context
    $sidecarNpmVersion = Require-String $toolRecord "npmVersion" $context
    $binaries = Require-Object $toolRecord "binaries" $context
    $sidecarHashes = [ordered]@{}
    foreach ($binaryName in @("cargo", "cargoCyclonedx", "cargoAbout", "node", "npm", "npx")) {
        $binaryContext = "$context.binaries.$binaryName"
        $binary = Require-Object $binaries $binaryName "$context.binaries"
        [void](Require-String $binary "command" $binaryContext)
        $binaryPath = Require-File (Require-String $binary "path" $binaryContext) "$binaryContext.path"
        $reportedHash = Require-Sha256 (Require-String $binary "sha256" $binaryContext) "$binaryContext.sha256"
        $actualHash = (Get-FileHash -LiteralPath $binaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
        Compare-Value $reportedHash $actualHash "$binaryContext.sha256"
        $sidecarHashes[$binaryName] = $reportedHash
    }

    $indexContext = "SBOM index"
    $indexTools = Require-Object $Index "tools" $indexContext
    $indexHashes = Require-Object $indexTools "binarySha256" "$indexContext.tools"
    foreach ($binaryName in @("cargo", "cargoCyclonedx", "cargoAbout", "node", "npm")) {
        $indexHash = Require-Sha256 (Require-String $indexHashes $binaryName "$indexContext.tools.binarySha256") "$indexContext.tools.binarySha256.$binaryName"
        Compare-Value $sidecarHashes[$binaryName] $indexHash "$context.binaries.$binaryName.sha256"
    }
    Compare-Value $sidecarNodeVersion (Require-String $indexTools "nodeVersion" "$indexContext.tools") "$context.nodeVersion"
    Compare-Value $sidecarNpmVersion (Require-String $indexTools "npmVersion" "$indexContext.tools") "$context.npmVersion"
    Compare-Value $sidecarNodeVersion (Require-String $Index "nodeVersion" $indexContext) "$context.nodeVersion"
    Compare-Value $sidecarNpmVersion (Require-String $Index "npmVersion" $indexContext) "$context.npmVersion"

    $summaryVersions = [ordered]@{ node = @(); npm = @() }
    foreach ($containerName in @("toolchain", "runtimeVersions", "toolVersions")) {
        if ($null -eq $Summary.PSObject.Properties[$containerName]) {
            continue
        }
        $container = Require-Object $Summary $containerName "quality summary"
        foreach ($versionName in @("node", "npm")) {
            if ($null -ne $container.PSObject.Properties[$versionName]) {
                $summaryVersion = Require-String $container $versionName "quality summary.$containerName"
                $summaryVersions[$versionName] = @($summaryVersions[$versionName] + $summaryVersion)
            }
        }
    }
    foreach ($versionName in @("node", "npm")) {
        if ($summaryVersions[$versionName].Count -eq 0) {
            Fail "quality summary must include $versionName version for SBOM tool provenance"
        }
        $sidecarVersion = if ($versionName -eq "node") { $sidecarNodeVersion } else { $sidecarNpmVersion }
        foreach ($summaryVersion in $summaryVersions[$versionName]) {
            Compare-Value $sidecarVersion $summaryVersion "quality summary.$versionName/SBOM tool versions"
        }
    }
    return $toolRecord
}

function Get-SbomArtifactEntry($Artifacts, [string]$Name, [string]$Context) {
    if ($Artifacts -is [array]) {
        $entries = @($Artifacts | Where-Object {
            ($_.PSObject.Properties["file"] -and [string]$_.file -eq $Name) -or
            ($_.PSObject.Properties["name"] -and [string]$_.name -eq $Name) -or
            ($_.PSObject.Properties["path"] -and [string]$_.path -eq $Name)
        })
        if ($entries.Count -ne 1) { Fail "$Context.artifacts must contain one entry for $Name" }
        return $entries[0]
    }
    if ($null -ne $Artifacts.PSObject.Properties[$Name]) {
        return $Artifacts.$Name
    }
    Fail "$Context.artifacts is missing $Name"
}

function Get-ArtifactHash($Entry, [string]$Name, [string]$Context) {
    if ($Entry -is [string]) {
        return (Require-Sha256 ([string]$Entry) "$Context.$Name")
    }
    foreach ($field in @("sha256", "sha", "hash", "artifactSha256")) {
        if ($Entry.PSObject.Properties[$field]) {
            return (Require-Sha256 ([string]$Entry.$field) "$Context.$Name.$field")
        }
    }
    Fail "$Context.artifacts.$Name has no SHA-256 field"
}

function Invoke-ComplianceAndReadMetadata([string]$Root, [string]$StagingRoot, [string]$Commit, [hashtable]$Locks) {
    [void](Assert-RepositoryState $Root $Commit)
    $initialCrateManifests = Get-CrateManifestHashes $Root
    $compliance = Require-File (Join-Path $Root "scripts/generate-release-compliance.ps1") "release compliance generator"
    $complianceRoot = Join-Path $StagingRoot "compliance"
    New-Item -ItemType Directory -Force -Path $complianceRoot | Out-Null
    & pwsh -NoProfile -File $compliance -Root $Root -StagingDir $complianceRoot
    if ($LASTEXITCODE -ne 0) { Fail "release compliance generator exited with $LASTEXITCODE" }
    $required = @("rust.cdx.json", "gui-npm.cdx.json", "sbom-index.json", "THIRD_PARTY_LICENSES.html", "license-manifest.json")
    $files = @()
    foreach ($name in $required) {
        $path = Require-File (Join-Path $complianceRoot $name) "release compliance output $name"
        $files += [pscustomobject]@{ Name = $name; Path = $path; SizeBytes = [long](Get-Item -LiteralPath $path -Force).Length; Sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() }
    }
    $indexPath = Join-Path $complianceRoot "sbom-index.json"
    $index = Read-JsonFile $indexPath "SBOM index"
    $context = "SBOM index"
    Compare-Value (Require-Integer $index "schemaVersion" $context) 1 "$context.schemaVersion"
    Compare-Value (Require-String $index "project" $context) "fsq-claw" "$context.project"
    Compare-Value (Require-String $index "head" $context) $Commit "$context.head"
    Compare-Value (Require-Sha256 (Require-String $index "cargoLockSha256" $context) "$context.cargoLockSha256") $Locks["Cargo.lock"] "$context.cargoLockSha256"
    Compare-Value (Require-Sha256 (Require-String $index "npmLockSha256" $context) "$context.npmLockSha256") $Locks["crates/claw-gui/package-lock.json"] "$context.npmLockSha256"
    $repositoryStable = Require-Boolean $index "repositoryStable" $context
    if (-not $repositoryStable) { Fail "$context.repositoryStable must be true" }
    foreach ($repositoryField in @("initialRepository", "finalRepository")) {
        $repositoryContext = "$context.$repositoryField"
        $repository = Require-Object $index $repositoryField $context
        if (-not (Require-Boolean $repository "clean" $repositoryContext)) {
            Fail "$repositoryContext.clean must be true"
        }
        Compare-Value (Require-Integer $repository "statusCount" $repositoryContext) 0 "$repositoryContext.statusCount"
        [void](Require-Property $repository "status" $repositoryContext)
        Compare-Value (Require-CommitSha (Require-String $repository "head" $repositoryContext) "$repositoryContext.head") $Commit "$repositoryContext.head"
    }
    $inputs = Require-Object $index "inputs" $context
    if (-not (Require-Boolean $inputs "stable" "$context.inputs")) {
        Fail "$context.inputs.stable must be true"
    }
    $initialInputs = Require-Object $inputs "initial" "$context.inputs"
    $finalInputs = Require-Object $inputs "final" "$context.inputs"
    $requiredInputPaths = @("Cargo.toml", "Cargo.lock", "crates/claw-gui/package.json", "crates/claw-gui/package-lock.json", "about.toml", "LICENSE")
    $initialInputPaths = @($initialInputs.PSObject.Properties | ForEach-Object { [string]$_.Name })
    $finalInputPaths = @($finalInputs.PSObject.Properties | ForEach-Object { [string]$_.Name })
    if ($initialInputPaths.Count -ne $finalInputPaths.Count) {
        Fail "$context.inputs.initial/final must contain the same complete input set"
    }
    foreach ($inputPath in $initialInputPaths) {
        if ($finalInputPaths -notcontains $inputPath) {
            Fail "$context.inputs.final is missing input $inputPath"
        }
        $isCrateManifest = $inputPath -match '^crates/(?:[^/]+/)*Cargo\.toml$'
        if ($inputPath -notin $requiredInputPaths -and $inputPath -ne ".cargo/config.toml" -and -not $isCrateManifest) {
            Fail "$context.inputs contains unsupported path $inputPath"
        }
    }
    foreach ($requiredInputPath in $requiredInputPaths) {
        if ($initialInputPaths -notcontains $requiredInputPath) {
            Fail "$context.inputs.initial is missing required input $requiredInputPath"
        }
    }
    if (@($initialInputPaths | Where-Object { $_ -match '^crates/(?:[^/]+/)*Cargo\.toml$' }).Count -eq 0) {
        Fail "$context.inputs.initial must include crates/**/Cargo.toml inputs"
    }
    $crateManifestSnapshot = Get-CrateManifestHashes $Root
    foreach ($crateManifestPath in @($crateManifestSnapshot.Keys)) {
        if ($initialInputPaths -notcontains [string]$crateManifestPath) {
            Fail "$context.inputs.initial is missing discovered crate manifest $crateManifestPath"
        }
    }
    $configPath = Join-Path $Root ".cargo/config.toml"
    if ((Test-Path -LiteralPath $configPath -PathType Leaf) -and $initialInputPaths -notcontains ".cargo/config.toml") {
        Fail "$context.inputs.initial is missing .cargo/config.toml"
    }
    foreach ($inputPath in $initialInputPaths) {
        $initialInput = Require-Object $initialInputs $inputPath "$context.inputs.initial"
        $finalInput = Require-Object $finalInputs $inputPath "$context.inputs.final"
        $initialHash = Require-Sha256 (Require-String $initialInput "sha256" "$context.inputs.initial.$inputPath") "$context.inputs.initial.$inputPath.sha256"
        $finalHash = Require-Sha256 (Require-String $finalInput "sha256" "$context.inputs.final.$inputPath") "$context.inputs.final.$inputPath.sha256"
        Compare-Value $finalHash $initialHash "$context.inputs.$inputPath.sha256"
        $inputFile = Require-File (Join-Path $Root $inputPath) "SBOM input $inputPath"
        $actualInputHash = (Get-FileHash -LiteralPath $inputFile -Algorithm SHA256).Hash.ToLowerInvariant()
        Compare-Value $initialHash $actualInputHash "$context.inputs.$inputPath.sha256"
        $actualInputSize = [long](Get-Item -LiteralPath $inputFile -Force).Length
        Compare-Value (Require-Integer $initialInput "sizeBytes" "$context.inputs.initial.$inputPath") $actualInputSize "$context.inputs.initial.$inputPath.sizeBytes"
        Compare-Value (Require-Integer $finalInput "sizeBytes" "$context.inputs.final.$inputPath") $actualInputSize "$context.inputs.final.$inputPath.sizeBytes"
        if ($inputPath -match '^crates/(?:[^/]+/)*Cargo\.toml$') {
            if (-not $crateManifestSnapshot.Contains($inputPath)) {
                Fail "$context.inputs is missing discovered crate manifest $inputPath"
            }
            Compare-Value $initialHash $crateManifestSnapshot[$inputPath].sha256 "$context.inputs.$inputPath.sha256"
            Compare-Value $actualInputSize $crateManifestSnapshot[$inputPath].sizeBytes "$context.inputs.$inputPath.sizeBytes"
        }
    }
    $epoch = Require-Integer $index "sourceDateEpoch" $context
    if ($epoch -lt 0) { Fail "$context.sourceDateEpoch must be non-negative" }
    $tools = Require-Object $index "tools" $context
    foreach ($tool in @("cargoCyclonedx", "cyclonedxNpm", "cargoAbout")) {
        $value = Require-String $tools $tool "$context.tools"
        $expectedVersion = switch ($tool) {
            "cargoCyclonedx" { "0.5.9" }
            "cyclonedxNpm" { "6.0.0" }
            "cargoAbout" { "0.9.1" }
        }
        if ($value -notmatch [regex]::Escape($expectedVersion)) { Fail "$context.tools.$tool must bind pinned version $expectedVersion (got '$value')" }
    }
    foreach ($toolField in @("nodeVersion", "npmVersion")) {
        [void](Require-String $tools $toolField "$context.tools")
    }
    $toolHashes = Require-Object $tools "binarySha256" "$context.tools"
    foreach ($toolName in @("cargo", "cargoCyclonedx", "cargoAbout", "node", "npm")) {
        [void](Require-Sha256 (Require-String $toolHashes $toolName "$context.tools.binarySha256") "$context.tools.binarySha256.$toolName")
    }
    Compare-Value (Require-String $index "nodeVersion" $context) $tools.nodeVersion "$context.nodeVersion"
    Compare-Value (Require-String $index "npmVersion" $context) $tools.npmVersion "$context.npmVersion"
    $topLevelToolHashes = Require-Object $index "toolBinaries" $context
    foreach ($toolName in @("cargo", "cargoCyclonedx", "cargoAbout", "node", "npm")) {
        Compare-Value (Require-Sha256 (Require-String $topLevelToolHashes $toolName "$context.toolBinaries") "$context.toolBinaries.$toolName") $toolHashes.$toolName "$context.toolBinaries.$toolName"
    }
    $artifacts = Require-Property $index "artifacts" $context
    if ($artifacts -isnot [array] -or $artifacts.Count -ne 4) {
        Fail "$context.artifacts must contain exactly four non-index artifacts"
    }
    # sbom-index.json records the hashes of the other four outputs.  It cannot
    # contain its own hash without a recursive/self-hash paradox; the index's
    # own hash is bound separately in the candidate manifest below.
    $indexedFiles = @($files | Where-Object { $_.Name -ne "sbom-index.json" })
    if ($indexedFiles.Count -ne 4) { Fail "$context must validate exactly four non-index artifacts" }
    foreach ($file in $indexedFiles) {
        $entry = Get-SbomArtifactEntry $artifacts $file.Name $context
        Compare-Value (Get-ArtifactHash $entry $file.Name $context) $file.Sha256 "$context.artifacts.$($file.Name)"
    }
    [void](Assert-RepositoryState $Root $Commit)
    $finalCrateManifests = Get-CrateManifestHashes $Root
    Compare-CrateManifestHashes $initialCrateManifests $finalCrateManifests "$context.crateManifests"
    $metadataSize = [long](($files | Measure-Object -Property SizeBytes -Sum).Sum)
    if ($metadataSize -gt (16 * 1024 * 1024)) { Fail "SBOM and license outputs exceed the 16 MiB budget" }
    return [pscustomobject]@{ Root = $complianceRoot; IndexPath = $indexPath; Index = $index; Files = $files; SizeBytes = $metadataSize; CrateManifestHashes = $initialCrateManifests }
}

function New-CandidateManifest([string]$Output, [string]$Commit, [string]$RunId, [pscustomobject]$Evidence, [array]$Artifacts, [pscustomobject]$Metadata, [pscustomobject]$Nsis, [array]$SupportingArtifacts) {
    $all = @($Artifacts + $Nsis + $SupportingArtifacts)
    $payloadSize = [long](($all | Measure-Object -Property SizeBytes -Sum).Sum + $Metadata.SizeBytes)
    $manifest = [ordered]@{
        schemaVersion = 1
        candidateType = "release-candidate"
        published = $false
        publicationEligible = $false
        qualityRunId = $RunId
        qualityEvidenceSchemaVersion = [int]$Evidence.Summary.schemaVersion
        commit = $Commit
        checkedOutCommit = $Commit
        rustToolchain = "1.99.1"
        provenance = $Evidence.Provenance
        qualityRunProvenance = $Evidence.ApiProvenance
        toolchain = $Evidence.Toolchain
        audit = $Evidence.Audit
        lockfiles = $Evidence.Lockfiles
        compliance = [ordered]@{
            head = $Metadata.Index.head
            cargoLockSha256 = $Metadata.Index.cargoLockSha256
            npmLockSha256 = $Metadata.Index.npmLockSha256
            sourceDateEpoch = $Metadata.Index.sourceDateEpoch
            initialRepository = $Metadata.Index.initialRepository
            finalRepository = $Metadata.Index.finalRepository
            repositoryStable = $Metadata.Index.repositoryStable
            inputs = $Metadata.Index.inputs
            crateManifests = $Metadata.CrateManifestHashes
            tools = $Metadata.Index.tools
        }
        artifacts = @($all | ForEach-Object {
            [ordered]@{
                name = $_.Name
                kind = $_.Kind
                platform = $_.Platform
                target = $_.Target
                profile = $_.Profile
                machine = $_.Machine
                architecture = $_.Architecture
                packageFile = $_.Name
                packageSha256 = $_.Sha256
                packageSizeBytes = $_.SizeBytes
                sourceArtifact = $_.SourceArtifact
                sourceArtifactSha256 = $_.SourceArtifactSha256
                sourceSizeBytes = $_.SourceSizeBytes
                signed = $_.Signed
            }
        })
        metadata = [ordered]@{
            sbomIndexFile = "sbom-index.json"
            sbomIndexSha256 = ($Metadata.Files | Where-Object Name -eq "sbom-index.json").Sha256
            rustCycloneDxFile = "rust.cdx.json"
            rustCycloneDxSha256 = ($Metadata.Files | Where-Object Name -eq "rust.cdx.json").Sha256
            guiCycloneDxFile = "gui-npm.cdx.json"
            guiCycloneDxSha256 = ($Metadata.Files | Where-Object Name -eq "gui-npm.cdx.json").Sha256
            thirdPartyLicensesFile = "THIRD_PARTY_LICENSES.html"
            thirdPartyLicensesSha256 = ($Metadata.Files | Where-Object Name -eq "THIRD_PARTY_LICENSES.html").Sha256
            licenseManifestFile = "license-manifest.json"
            licenseManifestSha256 = ($Metadata.Files | Where-Object Name -eq "license-manifest.json").Sha256
            sizeBytes = $Metadata.SizeBytes
        }
        limits = [ordered]@{ cliPcAgentBytes = 10485760; cliMinimalBytes = 5242880; nsisBytes = 67108864; metadataBytes = 16777216; totalBytes = 134217728 }
        totalSizeBytes = $payloadSize
    }
    $manifestPath = Join-Path $Output "release-candidate-manifest.json"
    $encoding = New-Object System.Text.UTF8Encoding($false)
    $manifestJson = $null
    $manifestSize = 0L
    $totalSize = 0L
    for ($attempt = 0; $attempt -lt 16; $attempt++) {
        $manifestJson = $manifest | ConvertTo-Json -Depth 30
        $manifestSize = [long]$encoding.GetByteCount($manifestJson)
        $totalSize = $payloadSize + $manifestSize
        if ([long]$manifest.totalSizeBytes -eq $totalSize) {
            break
        }
        $manifest.totalSizeBytes = $totalSize
    }
    $manifestJson = $manifest | ConvertTo-Json -Depth 30
    $manifestSize = [long]$encoding.GetByteCount($manifestJson)
    $totalSize = $payloadSize + $manifestSize
    if ([long]$manifest.totalSizeBytes -ne $totalSize) {
        $manifest.totalSizeBytes = $totalSize
        $manifestJson = $manifest | ConvertTo-Json -Depth 30
        $manifestSize = [long]$encoding.GetByteCount($manifestJson)
        $totalSize = $payloadSize + $manifestSize
    }
    if ($totalSize -gt (128 * 1024 * 1024)) { Fail "candidate files, including the final manifest, exceed the 128 MiB total budget" }
    [System.IO.File]::WriteAllText($manifestPath, $manifestJson, $encoding)
    $writtenSize = [long](Get-Item -LiteralPath $manifestPath -Force).Length
    if ($writtenSize -ne $manifestSize) {
        Fail "candidate manifest size changed while writing"
    }
    $writtenTotal = $payloadSize + $writtenSize
    if ($writtenTotal -gt (128 * 1024 * 1024)) {
        Fail "candidate files, including the final manifest, exceed the 128 MiB total budget"
    }
    if ([long]$manifest.totalSizeBytes -ne $writtenTotal) {
        Fail "candidate manifest totalSizeBytes does not include its final size"
    }
    return $manifestPath
}

$qualityRoot = Require-Directory $QualityEvidenceRoot "quality evidence root"
$binaryRoot = Require-Directory $BinaryEvidenceRoot "binary evidence root"
$repoRoot = Require-Directory $RepositoryRoot "repository root"
if ($ExpectedCommit -notmatch '^[0-9a-fA-F]{40}$') { Fail "ExpectedCommit must be a 40-character commit SHA" }
$ExpectedCommit = $ExpectedCommit.ToLowerInvariant()
if ([string]::IsNullOrWhiteSpace($QualityRunId)) { Fail "QualityRunId must be non-empty" }
[void](Assert-RepositoryState $repoRoot $ExpectedCommit)
$evidence = Validate-QualityEvidence $qualityRoot $binaryRoot $ExpectedCommit $repoRoot $QualityRunId
$apiProvenance = $null
if (-not [string]::IsNullOrWhiteSpace($QualityRunProvenancePath)) {
    $apiProvenance = Validate-QualityRunProvenance $QualityRunProvenancePath $evidence.Provenance $ExpectedCommit $QualityRunId
} elseif (-not $ValidateOnly) {
    Fail "QualityRunProvenancePath is required when creating a release candidate"
}
if ($null -ne $apiProvenance) {
    $evidence | Add-Member -NotePropertyName ApiProvenance -NotePropertyValue $apiProvenance
}

if ($ValidateOnly) {
    Write-Output "Evidence validated."
    exit 0
}
if ([string]::IsNullOrWhiteSpace($NsisPath)) { Fail "NsisPath is required unless -ValidateOnly is used" }
$nsisFile = Require-File $NsisPath "NSIS candidate"
$nsisItem = Get-Item -LiteralPath $nsisFile -Force
if ($nsisItem.Length -gt (64 * 1024 * 1024)) { Fail "NSIS candidate exceeds the 64 MiB budget" }
$pe = Get-PeInfo $nsisFile
if ($pe.Signed) { Fail "NSIS candidate contains an Authenticode certificate; expected unsigned=true" }
$output = [System.IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $output) {
    $existing = @(Get-ChildItem -LiteralPath $output -Force)
    if ($existing.Count -ne 0) { Fail "OutputRoot must be empty to avoid overwriting an existing candidate" }
} else {
    New-Item -ItemType Directory -Force -Path $output | Out-Null
}
$staging = Join-Path $output ".staging"
New-Item -ItemType Directory -Force -Path $staging | Out-Null
try {
    $sbomSource = $SbomToolVersionsPath
    if ([string]::IsNullOrWhiteSpace($sbomSource)) {
        $environmentSbomSource = [Environment]::GetEnvironmentVariable("RC_SBOM_TOOL_VERSIONS", "Process")
        if (-not [string]::IsNullOrWhiteSpace($environmentSbomSource)) {
            $sbomSource = $environmentSbomSource
        }
    }
    if ([string]::IsNullOrWhiteSpace($sbomSource) -and -not [string]::IsNullOrWhiteSpace($QualityRunProvenancePath)) {
        $sbomSource = Join-Path (Split-Path -Parent $QualityRunProvenancePath) "rc-sbom-tool-versions.json"
    }
    if ([string]::IsNullOrWhiteSpace($sbomSource)) {
        Fail "SbomToolVersionsPath is required when creating a release candidate"
    }
    $packages = @()
    foreach ($record in $evidence.Records) { $packages += Add-Archive $record $output $staging }
    $nsisName = "claw-gui-x64-unsigned-nsis.exe"
    $nsisDestination = Join-Path $output $nsisName
    Copy-Item -LiteralPath $nsisFile -Destination $nsisDestination -Force
    $nsisPackage = [pscustomobject]@{
        Name = $nsisName; Path = $nsisDestination; Kind = "nsis"; Platform = "windows"; Target = "x86_64-pc-windows-msvc"; Profile = "release"; Machine = $pe.Machine; Architecture = $pe.Architecture; Signed = $false; SourceArtifact = [System.IO.Path]::GetFileName($nsisFile); SourceArtifactSha256 = (Get-FileHash -LiteralPath $nsisFile -Algorithm SHA256).Hash.ToLowerInvariant(); SourceSizeBytes = [long]$nsisItem.Length; SizeBytes = [long](Get-Item -LiteralPath $nsisDestination).Length; Sha256 = (Get-FileHash -LiteralPath $nsisDestination -Algorithm SHA256).Hash.ToLowerInvariant()
    }
    $metadata = Invoke-ComplianceAndReadMetadata $repoRoot $staging $ExpectedCommit $evidence.Lockfiles
    [void](Validate-SbomToolVersions $sbomSource $metadata.Index $evidence.Summary)
    $supportingArtifacts = @()
    $supportingArtifacts += Add-SupportingArtifact $QualityRunProvenancePath $output "quality-run-provenance.json" "provenance"
    $supportingArtifacts += Add-SupportingArtifact $sbomSource $output "sbom-tool-versions.json" "tooling"
    foreach ($metadataFile in $metadata.Files) {
        Copy-Item -LiteralPath $metadataFile.Path -Destination (Join-Path $output $metadataFile.Name) -Force
    }
    $manifestPath = New-CandidateManifest $output $ExpectedCommit $QualityRunId $evidence $packages $metadata $nsisPackage $supportingArtifacts
    Write-Output "Release-candidate manifest: $manifestPath"
} finally {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}
