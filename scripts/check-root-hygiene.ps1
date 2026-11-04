# Check repository-root hygiene for temporary outputs and build artifact dirs.

param(
    [string]$Root = ".",
    [int64]$TargetBudgetMiB = (7 * 1024),
    [int64]$TmpBudgetMiB = (1 * 1024),
    [int64]$NodeModulesBudgetMiB = 512,
    [int64]$GuiDistBudgetMiB = 64,
    [int64]$EvidenceBudgetMiB = 64,
    [int64]$ManagedBudgetMiB = (8 * 1024)
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$resolvedRoot = Resolve-Path -LiteralPath $Root -ErrorAction Stop
if (-not (Test-Path -LiteralPath $resolvedRoot.Path -PathType Container)) {
    throw "Root must be an existing directory: $Root"
}
$rootItem = Get-Item -LiteralPath $resolvedRoot.Path -Force -ErrorAction Stop
if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "Root must not be a reparse point: $Root"
}

$rootPath = [System.IO.Path]::GetFullPath($resolvedRoot.Path).TrimEnd(
    [System.IO.Path]::DirectorySeparatorChar,
    [System.IO.Path]::AltDirectorySeparatorChar
)
if ([string]::IsNullOrEmpty($rootPath)) { $rootPath = [System.IO.Path]::GetPathRoot($resolvedRoot.Path) }
$rootPrefix = "$rootPath$([System.IO.Path]::DirectorySeparatorChar)"

function Test-NoReparsePathComponents {
    param([string]$Path)
    $volumeRoot = [System.IO.Path]::GetPathRoot($Path)
    $relative = $Path.Substring($volumeRoot.Length).TrimStart([char[]]@("\", "/"))
    $current = $volumeRoot
    foreach ($segment in ($relative -split "[\\/]+")) {
        if ([string]::IsNullOrEmpty($segment)) { continue }
        $current = Join-Path $current $segment
        $item = Get-Item -LiteralPath $current -Force -ErrorAction Stop
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            return $false
        }
    }
    return $true
}
if (-not (Test-NoReparsePathComponents -Path $rootPath)) {
    throw "Root path contains a reparse-point component: $Root"
}

$forbiddenRootFilePatterns = @(
    "clippy*.log",
    "clippy_output.txt",
    "*_output.txt",
    "*_results.txt",
    "*_report.txt",
    "*.tmp"
)

$violations = New-Object System.Collections.Generic.List[string]
$maxBudgetMiB = [int64]8796093022207 # floor(Int64.MaxValue / 1,048,576)
foreach ($budget in @($TargetBudgetMiB, $TmpBudgetMiB, $NodeModulesBudgetMiB, $GuiDistBudgetMiB, $EvidenceBudgetMiB, $ManagedBudgetMiB)) {
    if ($budget -lt 0 -or $budget -gt $maxBudgetMiB) {
        throw "Volume budgets must be non-negative and fit in Int64 MiB: $budget"
    }
}

function Get-DirectoryBytes {
    param([string]$Path)
    $enumerationOptionsType = [type]::GetType(
        "System.IO.EnumerationOptions, System.Private.CoreLib",
        $false
    )
    if ($null -ne $enumerationOptionsType) {
        $options = [System.IO.EnumerationOptions]::new()
        $options.RecurseSubdirectories = $true
        $options.AttributesToSkip = [System.IO.FileAttributes]::ReparsePoint
        $total = [int64]0
        foreach ($filePath in [System.IO.Directory]::EnumerateFiles($Path, "*", $options)) {
            $length = [int64]([System.IO.FileInfo]::new($filePath).Length)
            if ($length -gt ([int64]::MaxValue - $total)) {
                throw "volume scan size overflow: $Path"
            }
            $total += $length
        }
        return $total
    }

    # Windows PowerShell 5.1 lacks EnumerationOptions. Walk explicitly so
    # reparse points remain excluded instead of following links outside root.
    $pending = New-Object 'System.Collections.Generic.Stack[string]'
    $pending.Push($Path)
    $total = [int64]0
    while ($pending.Count -gt 0) {
        $current = $pending.Pop()
        foreach ($item in Get-ChildItem -LiteralPath $current -Force -ErrorAction Stop) {
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                continue
            }
            if ($item.PSIsContainer) {
                $pending.Push($item.FullName)
                continue
            }
            $length = [int64]$item.Length
            if ($length -gt ([int64]::MaxValue - $total)) {
                throw "volume scan size overflow: $Path"
            }
            $total += $length
        }
    }
    return $total
}

function Test-NoReparseComponents {
    param([string]$Path)
    $relative = $Path.Substring($rootPath.Length).TrimStart([char[]]@("\", "/"))
    if ([string]::IsNullOrEmpty($relative)) { return $true }
    $current = $rootPath
    foreach ($segment in ($relative -split "[\\/]+")) {
        if ([string]::IsNullOrEmpty($segment)) { continue }
        $current = Join-Path $current $segment
        try {
            $item = Get-Item -LiteralPath $current -Force -ErrorAction Stop
        }
        catch {
            if ($_.CategoryInfo.Category -eq "ObjectNotFound") { break }
            throw
        }
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            return $false
        }
    }
    return $true
}

foreach ($pattern in $forbiddenRootFilePatterns) {
    try {
        Get-ChildItem -LiteralPath $rootPath -File -Filter $pattern -Force -ErrorAction Stop |
            ForEach-Object {
                $violations.Add("temporary root file: $($_.Name)")
            }
    }
    catch {
        $violations.Add("root file scan error: $($_.Exception.Message)")
    }
}

try {
    Get-ChildItem -LiteralPath $rootPath -Directory -Filter "target*" -Force -ErrorAction Stop |
        Where-Object { $_.Name -ne "target" } |
        ForEach-Object {
            git -C $rootPath check-ignore -q -- $_.Name
            if ($LASTEXITCODE -ne 0) {
                $violations.Add("unignored build artifact directory: $($_.Name)")
            }
        }
}
catch {
    $violations.Add("root build-directory scan error: $($_.Exception.Message)")
}

$scopes = @(
    @{ Label = "target"; Path = "target"; Budget = $TargetBudgetMiB },
    @{ Label = ".tmp"; Path = ".tmp"; Budget = $TmpBudgetMiB },
    @{ Label = "crates/claw-gui/node_modules"; Path = "crates/claw-gui/node_modules"; Budget = $NodeModulesBudgetMiB },
    @{ Label = "crates/claw-gui/dist"; Path = "crates/claw-gui/dist"; Budget = $GuiDistBudgetMiB },
    @{ Label = ".sisyphus/evidence"; Path = ".sisyphus/evidence"; Budget = $EvidenceBudgetMiB }
)
$totalBytes = [int64]0
foreach ($scope in $scopes) {
    $candidate = [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($rootPath, $scope.Path))
    if (-not $candidate.StartsWith($rootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        $violations.Add("managed path is outside the workspace root: $($scope.Label)")
        continue
    }
    $scopeItem = $null
    $scopeMissing = $false
    try {
        $scopeItem = Get-Item -LiteralPath $candidate -Force -ErrorAction Stop
    }
    catch {
        if ($_.CategoryInfo.Category -eq "ObjectNotFound") {
            $scopeMissing = $true
        }
        else {
            $violations.Add("volume scope error: unable to inspect $($scope.Label): $($_.Exception.Message)")
        }
    }

    $bytes = if ($scopeMissing) {
        [int64]0
    }
    elseif ($null -eq $scopeItem) {
        $violations.Add("volume scope lookup returned no item: $($scope.Label)")
        [int64]0
    }
    elseif (-not $scopeItem.PSIsContainer) {
        $violations.Add("managed scope is not a directory: $($scope.Label)")
        [int64]0
    }
    elseif (($scopeItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        $violations.Add("managed scope is a reparse point; refusing to scan: $($scope.Label)")
        [int64]0
    }
    elseif (-not (Test-NoReparseComponents -Path $candidate)) {
        $violations.Add("managed scope has a reparse-point parent; refusing to scan: $($scope.Label)")
        [int64]0
    }
    else {
        $canonical = [System.IO.Path]::GetFullPath($scopeItem.FullName)
        if (-not $canonical.StartsWith($rootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            $violations.Add("managed path resolves outside the workspace root: $($scope.Label)")
            [int64]0
        }
        else {
            try { Get-DirectoryBytes -Path $canonical }
            catch {
                $violations.Add("volume scan error: unable to measure $($scope.Label): $($_.Exception.Message)")
                [int64]0
            }
        }
    }
    if ($bytes -gt ([int64]::MaxValue - $totalBytes)) {
        $violations.Add("volume scan size overflow: managed total")
        $totalBytes = [int64]::MaxValue
    }
    else {
        $totalBytes += $bytes
    }
    $budgetBytes = [int64]($scope.Budget * 1MB)
    Write-Host (" - {0}: {1:N2} MiB / {2:N2} MiB" -f $scope.Label, ($bytes / 1MB), $scope.Budget)
    if ($bytes -gt $budgetBytes) {
        $violations.Add("volume budget exceeded: $($scope.Label) is $([math]::Round($bytes / 1MB, 2)) MiB (budget $($scope.Budget) MiB)")
    }
}
$managedBudgetBytes = [int64]($ManagedBudgetMiB * 1MB)
Write-Host ("Workspace volume guard (generated/temporary state only); managed total: {0:N2} MiB / {1:N2} MiB" -f ($totalBytes / 1MB), $ManagedBudgetMiB)
Write-Host "Excluded: tracked source/manifests and runtime-protected state (logs, memory, output, audit, checkpoints, backups, recovery/quarantine)."
Write-Host "Protected evidence: .sisyphus/evidence is never auto-cleaned by this guard; its usage is measured against its budget."
if ($totalBytes -gt $managedBudgetBytes) {
    $violations.Add("volume budget exceeded: managed total is $([math]::Round($totalBytes / 1MB, 2)) MiB (budget $ManagedBudgetMiB MiB)")
}

if ($violations.Count -gt 0) {
    Write-Host "Root hygiene check failed:" -ForegroundColor Red
    foreach ($violation in $violations) {
        Write-Host " - $violation" -ForegroundColor Red
    }
    exit 1
}

Write-Host "Root hygiene check passed." -ForegroundColor Green
exit 0
