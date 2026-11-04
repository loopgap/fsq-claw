# Export a reviewable mixed-worktree inventory without mutating Git state.

param(
    [string]$Root = ".",
    [string]$OutputPath
)

$ErrorActionPreference = "Stop"
$rootPath = (Resolve-Path -LiteralPath $Root).Path

function Get-Batch([string]$Path) {
    if ($Path -match '^(AGENTS\.md|CLAUDE\.md|CONTRIBUTING\.md|\.github/|\.cursor/|\.gitattributes|\.gitignore|scripts/check-|scripts/quality-check)') { return "governance" }
    if ($Path -match '^crates/(claw-runtime|claw-api|claw-memory|claw-tools|claw-device-bridge)/') { return "runtime" }
    if ($Path -match '^crates/claw-gui/') { return "gui" }
    if ($Path -match '^(docs/|README\.md|SECURITY\.md|deny\.toml|Cargo\.lock|.*package-lock\.json|.*schema)') { return "evidence" }
    return "review"
}

function Get-Class([string]$Path) {
    if ($Path -match '(^|/)(target|node_modules|\.fastembed_cache|\.playwright-cli|\.omo|\.tmp|\.cache)(/|$)') { return "generated-or-temporary" }
    if ($Path -match '(^|/)gen/schemas/|\.lock$|Cargo\.lock$|package-lock\.json$') { return "generated-or-locked" }
    if ($Path -match '\.(rs|ts|tsx|js|jsx|toml|ps1|css|html)$') { return "handwritten-source-or-config" }
    if ($Path -match '\.(md|mdc)$') { return "documentation-or-policy" }
    return "other"
}

function Get-Decision([string]$Class, [string]$Path) {
    if ($Class -like "generated-or-temporary") { return "ignore-or-regenerate" }
    if ($Path -match '^crates/(claw-runtime|claw-api|claw-memory|claw-tools|claw-device-bridge)/') { return "retain-and-adopt" }
    if ($Path -match '^crates/claw-gui/') { return "retain-and-adopt" }
    if ($Class -eq "documentation-or-policy") { return "retain-or-archive-after-reference-check" }
    return "review-before-adoption"
}

$records = foreach ($line in @(git -C $rootPath status --porcelain=v1 --untracked-files=all)) {
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    $x = $line.Substring(0, 1)
    $y = $line.Substring(1, 1)
    $path = $line.Substring(3).Trim()
    if ($path -match ' -> ') { $path = $path.Split(' -> ')[1] }
    $status = if ($line.StartsWith("??")) { "untracked" } else { "staged=$x;unstaged=$y" }
    $class = Get-Class $path
    [pscustomobject]@{
        path = $path
        status = $status
        batch = Get-Batch $path
        classification = $class
        decision = Get-Decision $class $path
        reference_check = "run rg/CodeGraph before archive or removal"
    }
}

$records = @($records | Sort-Object batch, path)
if ($OutputPath) {
    $target = if ([System.IO.Path]::IsPathRooted($OutputPath)) {
        [System.IO.Path]::GetFullPath($OutputPath)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path $rootPath $OutputPath))
    }
    $parent = Split-Path -Parent $target
    if ($parent -and -not (Test-Path -LiteralPath $parent -PathType Container)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    $records | ConvertTo-Csv -NoTypeInformation | Set-Content -LiteralPath $target -Encoding utf8
    Write-Host "Workspace inventory written to $target"
} else {
    $records | ConvertTo-Csv -NoTypeInformation
}
