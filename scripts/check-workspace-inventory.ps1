# Check Cargo workspace inventory and optional Git ownership hygiene.

param(
    [string]$Root = ".",
    [switch]$StrictGitState,
    [switch]$ListUntrackedFiles,
    [ValidateRange(1, 200)]
    [int]$MaxUntrackedFiles = 25
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$rootPath = (Resolve-Path -LiteralPath $Root).Path
$violations = New-Object System.Collections.Generic.List[object]
$warnings = New-Object System.Collections.Generic.List[object]

function Get-RelativeToRoot {
    param([string]$Path)

    $fullPath = (Resolve-Path -LiteralPath $Path).Path
    $relativePath = [System.IO.Path]::GetRelativePath($rootPath, $fullPath)
    if ($relativePath -eq ".") {
        return "."
    }
    $parentPrefix = "..$([System.IO.Path]::DirectorySeparatorChar)"
    if ([System.IO.Path]::IsPathRooted($relativePath) -or $relativePath -eq ".." -or
        $relativePath.StartsWith($parentPrefix, [System.StringComparison]::Ordinal)) {
        throw "path is outside workspace root: $Path"
    }
    return ($relativePath -replace "\\", "/")
}

function Test-GitTracked {
    param([string]$RelativePath)

    git -C $rootPath ls-files --error-unmatch -- $RelativePath *> $null
    return $LASTEXITCODE -eq 0
}

function Test-GitIgnored {
    param([string]$RelativePath)

    git -C $rootPath check-ignore -q -- $RelativePath
    return $LASTEXITCODE -eq 0
}

function Get-GitStatusLines {
    param([string]$RelativePath)

    return @(git -C $rootPath status --porcelain --untracked-files=all -- $RelativePath)
}

function Get-OwnershipRoot {
    param([string]$ManifestPath)

    $packageDir = Split-Path -Parent $ManifestPath
    if ((Split-Path -Leaf $packageDir) -eq "src-tauri") {
        $appRoot = Split-Path -Parent $packageDir
        $packageJson = Join-Path $appRoot "package.json"
        if (Test-Path -LiteralPath $packageJson -PathType Leaf) {
            return $appRoot
        }
    }

    return $packageDir
}

function Get-UntrackedDetails {
    param([string[]]$Lines)

    if (-not $ListUntrackedFiles) {
        return @()
    }

    $details = @($Lines | Select-Object -First $MaxUntrackedFiles)
    if ($Lines.Count -gt $MaxUntrackedFiles) {
        $remaining = $Lines.Count - $MaxUntrackedFiles
        $details += "... $remaining more untracked files omitted"
    }
    return $details
}

function Add-InventoryIssue {
    param(
        [System.Collections.Generic.List[object]]$Target,
        [string]$Message,
        [string[]]$Details = @()
    )

    $Target.Add([pscustomobject]@{
        Message = $Message
        Details = @($Details)
    })
}

function Write-InventoryIssues {
    param(
        [System.Collections.Generic.List[object]]$Issues,
        [System.ConsoleColor]$Color
    )

    foreach ($issue in $Issues) {
        Write-Host " - $($issue.Message)" -ForegroundColor $Color
        foreach ($detail in $issue.Details) {
            Write-Host "   $detail" -ForegroundColor $Color
        }
    }
}

$metadataJson = & cargo metadata --locked --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) {
    throw "cargo metadata failed with exit code $LASTEXITCODE."
}

$metadata = $metadataJson | ConvertFrom-Json
$packages = @($metadata.packages)

foreach ($package in $packages) {
    $manifestPath = [string]$package.manifest_path
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        Add-InventoryIssue $violations "missing manifest for package '$($package.name)': $manifestPath"
        continue
    }

    $manifestRel = Get-RelativeToRoot $manifestPath
    $packageDir = Split-Path -Parent $manifestPath
    $packageRel = Get-RelativeToRoot $packageDir
    $ownershipRoot = Get-OwnershipRoot $manifestPath
    $ownershipRel = Get-RelativeToRoot $ownershipRoot

    if (Test-GitIgnored $manifestRel) {
        Add-InventoryIssue $violations "workspace manifest is ignored by git: $manifestRel"
    }

    if (Test-GitIgnored $packageRel) {
        Add-InventoryIssue $violations "workspace package directory is ignored by git: $packageRel"
    }

    if (($ownershipRel -ne $packageRel) -and (Test-GitIgnored $ownershipRel)) {
        Add-InventoryIssue $violations "workspace ownership root is ignored by git: $ownershipRel"
    }

    if (-not (Test-GitTracked $manifestRel)) {
        $message = "workspace manifest is not tracked: $manifestRel"
        if ($StrictGitState) {
            Add-InventoryIssue $violations $message
        } else {
            Add-InventoryIssue $warnings $message
        }
    }

    $untrackedLines = if ($ownershipRel -eq ".") {
        @()
    } else {
        Get-GitStatusLines $ownershipRel | Where-Object { $_ -match "^\?\?" }
    }

    if ($untrackedLines.Count -gt 0) {
        $message = "workspace ownership root has untracked files: $ownershipRel ($($untrackedLines.Count))"
        $details = Get-UntrackedDetails $untrackedLines
        if ($StrictGitState) {
            Add-InventoryIssue $violations $message $details
        } else {
            Add-InventoryIssue $warnings $message $details
        }
    }
}

if ($warnings.Count -gt 0) {
    Write-Host "Workspace inventory warnings:" -ForegroundColor Yellow
    Write-InventoryIssues $warnings Yellow
}

if ($violations.Count -gt 0) {
    Write-Host "Workspace inventory check failed:" -ForegroundColor Red
    Write-InventoryIssues $violations Red
    exit 1
}

Write-Host "Workspace inventory check passed for $($packages.Count) packages." -ForegroundColor Green
exit 0
