[CmdletBinding()]
param(
    [switch]$Production,
    [string]$JsonPath
)

$ErrorActionPreference = "Stop"

function Get-RequiredProperty {
    param(
        [Parameter(Mandatory)] [object]$Object,
        [Parameter(Mandatory)] [string]$Name,
        [Parameter(Mandatory)] [string]$Context
    )

    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property -or $null -eq $property.Value) {
        throw "$Context is missing required property '$Name'."
    }
    Write-Output -NoEnumerate -InputObject $property.Value
}

function Assert-JsonObject {
    param(
        [Parameter(Mandatory)] [object]$Value,
        [Parameter(Mandatory)] [string]$Context
    )

    if ($null -eq $Value -or $Value -is [string] -or
        $Value -is [ValueType] -or $Value -is [System.Array]) {
        throw "$Context must be a JSON object."
    }
}

function Convert-ToCount {
    param(
        [Parameter(Mandatory)] [object]$Value,
        [Parameter(Mandatory)] [string]$Context
    )

    $text = [string]$Value
    if ($text -notmatch '^\d+$') {
        throw "$Context must be a non-negative integer."
    }
    try {
        return [Int64]::Parse($text, [Globalization.CultureInfo]::InvariantCulture)
    } catch {
        throw "$Context is outside the supported integer range."
    }
}

function Add-AdvisoryIds {
    param(
        [AllowNull()] [object]$Value,
        # `[ValidateNotNull()]` instead of `[Parameter(Mandatory)]`: on a strongly
        # typed collection the mandatory binder fails with "cannot bind member
        # name 'Ids' to a strongly typed expression", and it also rejects a valid
        # empty set. Null is still rejected, so the fail-closed guarantee holds.
        [ValidateNotNull()] [System.Collections.Generic.HashSet[string]]$Ids
    )

    if ($null -eq $Value) { return }
    if ($Value -is [string]) {
        foreach ($match in [regex]::Matches($Value, '(?i)GHSA-[0-9A-Z-]+')) {
            [void]$Ids.Add($match.Value.ToUpperInvariant())
        }
        return
    }
    if ($Value -is [System.Collections.IEnumerable]) {
        foreach ($item in $Value) {
            Add-AdvisoryIds -Value $item -Ids $Ids
        }
        return
    }
    foreach ($property in $Value.PSObject.Properties) {
        Add-AdvisoryIds -Value $property.Value -Ids $Ids
    }
}

function Parse-NpmAuditJson {
    param(
        [Parameter(Mandatory)] [string]$Output
    )

    try {
        $report = $Output | ConvertFrom-Json -Depth 100
    } catch {
        throw "npm audit output is not valid JSON: $($_.Exception.Message)"
    }
    Assert-JsonObject -Value $report -Context "npm audit report"

    $reportVersion = Get-RequiredProperty -Object $report -Name "auditReportVersion" -Context "npm audit report"
    if ([string]$reportVersion -ne "2") {
        throw "Unsupported npm auditReportVersion '$reportVersion'; expected 2."
    }

    $vulnerabilities = Get-RequiredProperty -Object $report -Name "vulnerabilities" -Context "npm audit report"
    Assert-JsonObject -Value $vulnerabilities -Context "npm audit vulnerabilities"
    $metadata = Get-RequiredProperty -Object $report -Name "metadata" -Context "npm audit report"
    Assert-JsonObject -Value $metadata -Context "npm audit metadata"
    $metadataVulnerabilities = Get-RequiredProperty -Object $metadata -Name "vulnerabilities" -Context "npm audit metadata"
    Assert-JsonObject -Value $metadataVulnerabilities -Context "npm audit metadata.vulnerabilities"

    $countNames = @("info", "low", "moderate", "high", "critical", "total")
    $counts = [ordered]@{}
    foreach ($name in $countNames) {
        $value = Get-RequiredProperty -Object $metadataVulnerabilities -Name $name -Context "npm audit metadata.vulnerabilities"
        $counts[$name] = Convert-ToCount -Value $value -Context "npm audit metadata.vulnerabilities.$name"
    }
    $sum = [Int64]0
    foreach ($name in @("info", "low", "moderate", "high", "critical")) {
        $sum += $counts[$name]
    }
    if ($counts.total -ne $sum) {
        throw "npm audit metadata vulnerability counts do not add up to total."
    }

    $advisoryIds = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $records = [System.Collections.Generic.List[object]]::new()
    $unidentified = [System.Collections.Generic.List[string]]::new()
    foreach ($property in @($vulnerabilities.PSObject.Properties)) {
        $packageName = [string]$property.Name
        $record = $property.Value
        Assert-JsonObject -Value $record -Context "npm audit vulnerability '$packageName'"
        $severity = [string](Get-RequiredProperty -Object $record -Name "severity" -Context "npm audit vulnerability '$packageName'").ToLowerInvariant()
        if ($severity -notin @("info", "low", "moderate", "high", "critical")) {
            throw "npm audit vulnerability '$packageName' has unsupported severity '$severity'."
        }
        $via = Get-RequiredProperty -Object $record -Name "via" -Context "npm audit vulnerability '$packageName'"
        if (-not ($via -is [System.Array])) {
            throw "npm audit vulnerability '$packageName'.via must be an array."
        }
        $recordIds = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        # npm audit shapes .via entries in two ways: advisory objects (carry the
        # GHSA url) and package-name strings ("vite".via = "picomatch") that
        # reference the root advisory transitively. A string reference resolves
        # into the referenced package's own via chain so the chain's GHSA id
        # reaches the reviewed exception match - the id is still the tracked
        # advisory's, the exception still expires, and a chain that carries no
        # GHSA anywhere still lands in $unidentified (fail-closed unchanged).
        function Resolve-ViaGhsaIds {
            param(
                [string]$Name,
                $Vulnerabilities,
                [System.Collections.Generic.HashSet[string]]$Ids,
                [System.Collections.Generic.HashSet[string]]$Visited
            )
            if ([string]::IsNullOrEmpty($Name) -or $Visited.Contains($Name)) { return }
            [void]$Visited.Add($Name)
            $property = $Vulnerabilities.PSObject.Properties[$Name]
            if ($null -eq $property) { return }
            $referenced = $property.Value
            $referencedVia = $referenced.via
            if (-not ($referencedVia -is [System.Array])) { return }
            foreach ($entry in $referencedVia) {
                if ($null -eq $entry -or ($entry -isnot [string] -and $entry -is [ValueType])) { continue }
                if ($entry -is [string]) {
                    Resolve-ViaGhsaIds -Name $entry -Vulnerabilities $Vulnerabilities -Ids $Ids -Visited $Visited
                } else {
                    Add-AdvisoryIds -Value $entry -Ids $Ids
                }
            }
        }
        $viaVisited = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($entry in $via) {
            if ($null -eq $entry -or ($entry -isnot [string] -and $entry -is [ValueType])) {
                throw "npm audit vulnerability '$packageName'.via contains an invalid entry."
            }
            if ($entry -is [string]) {
                Resolve-ViaGhsaIds -Name $entry -Vulnerabilities $vulnerabilities -Ids $recordIds -Visited $viaVisited
            } else {
                Add-AdvisoryIds -Value $entry -Ids $recordIds
            }
        }
        foreach ($id in $recordIds) { [void]$advisoryIds.Add($id) }
        # Every severity is guarded, not only moderate-or-higher. An advisory
        # with no GHSA id cannot be matched against the reviewed exception set,
        # so it would otherwise pass silently while still inflating the total.
        if ($recordIds.Count -eq 0) {
            [void]$unidentified.Add("$packageName ($severity)")
        }
        [void]$records.Add([PSCustomObject]@{
            Name = $packageName
            Severity = $severity
            AdvisoryIds = $recordIds
        })
    }

    $recordCount = $records.Count
    if (($counts.total -eq 0 -and $recordCount -gt 0) -or
        ($counts.total -gt 0 -and $recordCount -eq 0)) {
        throw "npm audit metadata total is inconsistent with the vulnerabilities object."
    }

    return [PSCustomObject]@{
        Counts = $counts
        Records = $records
        AdvisoryIds = $advisoryIds
        Unidentified = $unidentified
    }
}

function Get-ReviewedAllowlist {
    $allowlistPath = Join-Path $PSScriptRoot "gui-audit-exceptions.json"
    $rawAllowlist = Get-Content -Raw -LiteralPath $allowlistPath
    if ([string]::IsNullOrWhiteSpace($rawAllowlist) -or
        -not $rawAllowlist.Trim().StartsWith("[") -or
        -not $rawAllowlist.Trim().EndsWith("]")) {
        throw "GUI audit exception file must contain a JSON array."
    }
    try {
        $allowlistValue = $rawAllowlist | ConvertFrom-Json -Depth 20
    } catch {
        throw "GUI audit exception file is invalid: $($_.Exception.Message)"
    }
    $allowlist = @($allowlistValue)

    # Keep the reviewed exception policy in code as well as in the tracked data
    # file. An edit that silently broadens the file must fail closed and require
    # a reviewed script/policy change.
    $policy = @(
        @{
            id = "GHSA-fc5q-39xc-vjpf"
            expires = "2026-12-18"
            package = "picomatch"
            note = ("picomatch ReDoS: <=4.0.7 全线上游无修复版（npm audit " +
                "2026-11-18 实测 patched_versions=null）；12 条 HIGH 全经 " +
                "eslint/vite/vitest 开发工具链传播，gui-audit-production 同轮 " +
                "PASS 实证零运行时暴露；到期强制复审，上游修复即刷新锁文件并移除本条")
        }
    )
    $policyById = @{}
    foreach ($entry in $policy) { $policyById[[string]$entry.id] = $entry }

    $today = [DateTime]::UtcNow.Date
    $allowed = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($entry in $allowlist) {
        if ($null -eq $entry -or $entry -is [string] -or
            $null -eq $entry.PSObject.Properties["id"] -or
            $null -eq $entry.PSObject.Properties["expires"]) {
            throw "GUI audit exception entries require non-empty id and expires fields."
        }
        $id = ([string]$entry.id).ToUpperInvariant()
        $expires = [string]$entry.expires
        if ([string]::IsNullOrWhiteSpace($id) -or [string]::IsNullOrWhiteSpace($expires)) {
            throw "GUI audit exception entries require non-empty id and expires fields."
        }
        if ($id -notmatch '^GHSA-[0-9A-Z-]+$') {
            throw "GUI audit exception is not a valid GHSA identifier: $id"
        }
        if (-not $policyById.ContainsKey($id) -or $expires -ne [string]$policyById[$id].expires) {
            throw "GUI audit exception is not in the reviewed policy or has changed expiry: $id"
        }
        try {
            $expiry = [DateTime]::ParseExact(
                $expires,
                "yyyy-MM-dd",
                [Globalization.CultureInfo]::InvariantCulture,
                [Globalization.DateTimeStyles]::AssumeUniversal
            ).Date
        } catch {
            throw "GUI audit exception has an invalid expiry date: $id"
        }
        if ($expiry -lt $today) { throw "GUI audit exception expired: $id" }
        if (-not $allowed.Add($id)) { throw "GUI audit exception list contains a duplicate identifier: $id" }
    }
    Write-Output -NoEnumerate -InputObject $allowed
}

function Write-AuditJson {
    param(
        [Parameter(Mandatory)] [string]$Output
    )

    if ([string]::IsNullOrWhiteSpace($JsonPath)) { return }
    $fullPath = [IO.Path]::GetFullPath($JsonPath)
    $parent = Split-Path -Parent $fullPath
    if ([string]::IsNullOrWhiteSpace($parent) -or
        -not (Test-Path -LiteralPath $parent -PathType Container)) {
        throw "npm audit JSON parent directory does not exist: $parent"
    }
    $stream = $null
    $writer = $null
    try {
        $stream = [IO.File]::Open(
            $fullPath,
            [IO.FileMode]::CreateNew,
            [IO.FileAccess]::Write,
            [IO.FileShare]::None
        )
        $writer = [IO.StreamWriter]::new($stream, [Text.UTF8Encoding]::new($false))
        $stream = $null
        $writer.Write($Output)
        $writer.Flush()
    }
    finally {
        if ($null -ne $writer) { $writer.Dispose() }
        if ($null -ne $stream) { $stream.Dispose() }
    }
}

$guiRoot = Join-Path (Join-Path (Join-Path $PSScriptRoot "..") "crates") "claw-gui"
$guiRoot = [IO.Path]::GetFullPath($guiRoot)
# The advisory lookup must hit a registry that implements /-/npm/v1/security/*.
# Mirror registries (e.g. npmmirror.com) return 404 for that endpoint, so pin
# the audit query to the official registry; package installs keep using the
# configured mirror.
$auditArgs = @("audit", "--audit-level=moderate", "--json", "--registry=https://registry.npmjs.org")
if ($Production) { $auditArgs += "--omit=dev" }

$npmCommand = Get-Command npm.cmd -ErrorAction SilentlyContinue
if ($null -eq $npmCommand) { $npmCommand = Get-Command npm -ErrorAction Stop }
$output = ""
$exitCode = $null
try {
    $output = (& $npmCommand.Source --prefix $guiRoot @auditArgs 2>&1 | Out-String)
    $exitCode = $LASTEXITCODE
} catch {
    Write-AuditJson -Output $output
    throw "npm audit command failed to start: $($_.Exception.Message)"
}
Write-AuditJson -Output $output
Write-Output $output

if ($null -eq $exitCode) { throw "npm audit did not provide an exit code." }
if ([string]::IsNullOrWhiteSpace($output)) { throw "npm audit produced no output." }
$parsed = Parse-NpmAuditJson -Output $output
$moderatePlusCount = $parsed.Counts.moderate + $parsed.Counts.high + $parsed.Counts.critical
if ($parsed.Unidentified.Count -gt 0) {
    throw "npm audit has vulnerabilities without a GHSA advisory ID: $($parsed.Unidentified -join ', ')"
}

if ($Production) {
    if ($moderatePlusCount -ne 0) {
        throw "Production npm audit found $moderatePlusCount moderate-or-higher vulnerabilities."
    }
    $recordModeratePlus = @($parsed.Records | Where-Object { $_.Severity -in @("moderate", "high", "critical") })
    if ($recordModeratePlus.Count -gt 0) {
        throw "Production npm audit vulnerability records include moderate-or-higher findings."
    }
    if ($exitCode -ne 0) { throw "Production npm audit failed with exit code $exitCode." }
    exit 0
}

$allowed = Get-ReviewedAllowlist
$found = @($parsed.AdvisoryIds | Sort-Object)
if ($parsed.Counts.total -gt 0 -and $found.Count -eq 0) {
    throw "Full npm audit reported vulnerabilities but no GHSA advisory IDs were present."
}
$unexpected = @($found | Where-Object { -not $allowed.Contains($_) })
$missing = @($allowed | Where-Object { $found -notcontains $_ })
if ($unexpected.Count -gt 0) { throw "GUI audit found untracked advisories: $($unexpected -join ', ')" }
if ($missing.Count -gt 0) { throw "GUI audit exception list no longer matches advisories: $($missing -join ', ')" }
if ($exitCode -notin @(0, 1)) { throw "Full npm audit command failed with exit code $exitCode." }
if ($exitCode -eq 1 -and $parsed.Counts.total -eq 0) {
    throw "Full npm audit returned exit code 1 without reported vulnerabilities."
}
exit 0
