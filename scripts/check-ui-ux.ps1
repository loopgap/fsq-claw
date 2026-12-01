# Static UI/UX scorecard for the React/Tauri surface.
#
# Input: repository root and an optional minimum score.
# Output: human-readable weighted checks for the quality evidence log.
# Exit codes: 0 when the score and critical checks pass; 1 otherwise.

param(
    [string]$Root = ".",
    [ValidateRange(0, 100)][int]$MinScore = 90
)

$ErrorActionPreference = "Stop"
$rootPath = (Resolve-Path -LiteralPath $Root).Path
$checks = New-Object System.Collections.Generic.List[object]

function Get-Source {
    param([Parameter(Mandatory = $true)][string]$RelativePath)

    $path = Join-Path $rootPath $RelativePath
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        return ""
    }
    return Get-Content -LiteralPath $path -Raw
}

function Add-Check {
    param(
        [Parameter(Mandatory = $true)][string]$Dimension,
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][int]$Weight,
        [Parameter(Mandatory = $true)][bool]$Passed,
        [Parameter(Mandatory = $true)][string]$Evidence,
        [bool]$Critical = $false
    )

    $checks.Add([pscustomobject]@{
        Dimension = $Dimension
        Name      = $Name
        Weight    = $Weight
        Passed    = $Passed
        Critical  = $Critical
        Evidence  = $Evidence
    })
}

$app = Get-Source "crates/claw-gui/src/App.tsx"
$sidebar = Get-Source "crates/claw-gui/src/components/sidebar/Sidebar.tsx"
$keyboard = Get-Source "crates/claw-gui/src/hooks/useKeyboard.ts"
$store = Get-Source "crates/claw-gui/src/store/appStore.ts"
$styles = Get-Source "crates/claw-gui/src/styles/globals.css"
$tailwind = $styles
$runCenter = Get-Source "crates/claw-gui/src/components/run-center/RunCenterPanel.tsx"
$componentTests = Get-Source "crates/claw-gui/src/__tests__/components.test.tsx"
$storeTests = Get-Source "crates/claw-gui/src/__tests__/store.test.ts"
$tauriMain = Get-Source "crates/claw-gui/src-tauri/src/main.rs"
$guiSourceText = (
    Get-ChildItem -LiteralPath (Join-Path $rootPath "crates/claw-gui/src") -Recurse -File |
        Where-Object { $_.Extension -in @(".ts", ".tsx", ".css") } |
        ForEach-Object { Get-Content -LiteralPath $_.FullName -Raw }
) -join "`n"

Add-Check "Accessibility" "skip-link-and-main-target" 10 (
    $app -match 'href="#main-content"' -and $app -match 'id="main-content"' -and $app -match 'tabIndex=\{-1\}'
) "App.tsx: skip link, main id, focus target" $true
Add-Check "Accessibility" "route-focus-transfer" 10 (
    $app -match 'focus\(\{\s*preventScroll:\s*true\s*\}\)' -and $app -match 'activePanel'
) "App.tsx: focus moves after panel changes" $true
Add-Check "Responsive" "mobile-drawer-and-desktop-sidebar" 15 (
    $sidebar -match 'fixed inset-y-0 left-0' -and $sidebar -match 'md:static' -and
    $sidebar -match 'md:translate-x-0' -and $sidebar -match 'w-\[min\(18rem,85vw\)\]'
) "Sidebar.tsx: mobile drawer plus desktop layout" $true
Add-Check "Accessibility" "navigation-labels-and-controls" 10 (
    ($sidebar -match 'aria-label="Primary navigation"' -or $sidebar -match 'aria-label=\{t\("nav\.primary"\)\}') -and $sidebar -match 'aria-current' -and
    $sidebar -match 'min-h-11' -and $app -match 'aria-controls="primary-navigation"'
) "Sidebar/App: labelled navigation and 44px controls (including localized labels)" $true
Add-Check "Interaction" "escape-and-editing-guard" 10 (
    $keyboard -match 'e\.key === "Escape"' -and $keyboard -match 'isContentEditable' -and
    $keyboard -match 'setMobileNavOpen\(false\)'
) "useKeyboard.ts: Escape close and no shortcut capture while editing" $true
Add-Check "Motion" "reduced-motion-and-touch-action" 10 (
    $styles -match 'prefers-reduced-motion' -and $styles -match 'touch-action:\s*manipulation'
) "globals.css: reduced motion and touch-action" $true
Add-Check "Motion" "nonlinear-motion-tokens" 10 (
    $styles -match '--ease-standard:\s*cubic-bezier' -and
    $styles -match '--ease-enter:\s*cubic-bezier' -and
    $styles -match '--motion-duration-base' -and
    $styles -match '\.motion-surface' -and
    $styles -match '\.motion-progress' -and
    $tailwind -match 'var\(--ease-enter\)'
) "globals.css/tailwind: shared cubic-bezier curves, durations and motion primitives"
Add-Check "Motion" "layout-animation-discipline" 10 (
    $guiSourceText -notmatch 'transition-all' -and
    $guiSourceText -notmatch 'transition-\[width\]' -and
    $guiSourceText -match 'motion-progress'
) "GUI source: progress uses transform motion and avoids broad/layout transition-all"
Add-Check "State feedback" "projection-status-model" 10 (
    $store -match '"loading" \| "ready" \| "empty" \| "error" \| "unavailable"' -and
    ($runCenter -match 'Loading durable run state' -or $runCenter -match 't\("panel\.loadingDurableRuns"\)') -and
    ($runCenter -match 'Run Center is unavailable' -or $runCenter -match 't\("panel\.runUnavailable"\)')
) "store/Run Center: loading, empty, error and unavailable states (including localized copy)" $true
Add-Check "Runtime connection" "event-and-snapshot-regression-tests" 10 (
    $store -match 'invoke<string>\(\s*request\.inputParts\.length\s*>\s*0\s*\?\s*"start_multimodal_run"\s*:\s*"start_run"\s*,' -and
    $tauriMain -match 'commands::chat::start_run' -and $tauriMain -match 'commands::chat::start_multimodal_run' -and
    $storeTests -match 'runtime-event' -and $storeTests -match 'type: "snapshot"' -and
    $storeTests -match 'stale or identity-mismatched'
) "start_run bridge plus runtime-event snapshot compensation and stale-state coverage"
Add-Check "Resilience" "error-boundary-and-suspense" 5 (
    $app -match '<ErrorBoundary>' -and $app -match '<Suspense'
) "App.tsx: rendering failure and async panel boundaries"
Add-Check "Layout" "overflow-guardrails" 5 (
    $app -match 'min-w-0 overflow-hidden' -and $sidebar -match 'overflow-y-auto'
) "App/Sidebar: constrained horizontal layout and scrollable nav"
Add-Check "Touch" "minimum-target-coverage" 5 (
    ([regex]::Matches(($app + $sidebar + $runCenter), 'min-h-11|min-w-11')).Count -ge 10
) "App/Sidebar/Run Center: repeated 44px minimum target utilities"

$totalWeight = ($checks | Measure-Object -Property Weight -Sum).Sum
$passedWeight = ($checks | Where-Object Passed | Measure-Object -Property Weight -Sum).Sum
if ($null -eq $totalWeight -or $totalWeight -eq 0) { $totalWeight = 1 }
if ($null -eq $passedWeight) { $passedWeight = 0 }
$score = [math]::Round(($passedWeight / $totalWeight) * 100)
$criticalFailures = @($checks | Where-Object { $_.Critical -and -not $_.Passed })

Write-Host "UI/UX scorecard (commit $(& git -C $rootPath rev-parse HEAD))"
$checks | Format-Table Dimension, Name, Weight, Passed, Critical, Evidence -AutoSize
Write-Host ("Score: {0}/100 (minimum {1})" -f $score, $MinScore)

if ($criticalFailures.Count -gt 0) {
    Write-Host "Critical UI/UX checks failed:" -ForegroundColor Red
    $criticalFailures | ForEach-Object { Write-Host (" - {0}" -f $_.Name) -ForegroundColor Red }
    exit 1
}
if ($score -lt $MinScore) {
    Write-Host "UI/UX score is below the configured minimum." -ForegroundColor Red
    exit 1
}

Write-Host "UI/UX scorecard passed." -ForegroundColor Green
exit 0
