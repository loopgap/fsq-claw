param([string]$ScorecardPath = "")

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $ScorecardPath) { $ScorecardPath = Join-Path $repoRoot "scripts/check-ui-ux.ps1" }

$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($ScorecardPath, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) { throw "Scorecard does not parse: $ScorecardPath" }
$checks = @($ast.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.CommandAst] -and
    $node.GetCommandName() -eq "Add-Check" -and $node.CommandElements.Count -gt 4 -and
    $node.CommandElements[2] -is [System.Management.Automation.Language.StringConstantExpressionAst] -and
    $node.CommandElements[2].Value -eq "event-and-snapshot-regression-tests"
}, $true))
if ($checks.Count -ne 1) { throw "Expected one runtime event scorecard check" }
$expression = $checks[0].CommandElements[4]
if ($expression -isnot [System.Management.Automation.Language.ParenExpressionAst]) {
    throw "Expected the runtime event check's actual Passed expression"
}
$predicate = [scriptblock]::Create('param($store, $tauriMain, $storeTests)' + "`n" + $expression.Extent.Text)
$store = [IO.File]::ReadAllText((Join-Path $repoRoot "crates/claw-gui/src/store/appStore.ts"))
$tauriMain = [IO.File]::ReadAllText((Join-Path $repoRoot "crates/claw-gui/src-tauri/src/main.rs"))
$storeTests = [IO.File]::ReadAllText((Join-Path $repoRoot "crates/claw-gui/src/__tests__/store.test.ts"))

function Replace-Required([string]$Source, [string]$Old, [string]$New) {
    if (-not $Source.Contains($Old)) { throw "Missing fixture input: $Old" }
    return $Source.Replace($Old, $New)
}

$dispatch = 'invoke<string>(request.inputParts.length > 0 ? "start_multimodal_run" : "start_run",'
$spacedDispatch = "invoke<string>(`n request.inputParts.length > 0`n ? `"start_multimodal_run`"`n : `"start_run`" ,"
$cases = @(
    @{ Name = "real shared dispatch"; Expected = $true },
    @{ Name = "shared dispatch with whitespace"; Expected = $true;
       Store = (Replace-Required $store $dispatch $spacedDispatch) },
    @{ Name = "missing text branch"; Expected = $false;
       Store = (Replace-Required $store '"start_run"' '""') },
    @{ Name = "missing multimodal branch"; Expected = $false;
       Store = (Replace-Required $store '"start_multimodal_run"' '""') },
    @{ Name = "reversed command branches"; Expected = $false;
       Store = (Replace-Required $store '? "start_multimodal_run" : "start_run"' '? "start_run" : "start_multimodal_run"') },
    @{ Name = "missing text command registration"; Expected = $false;
       Main = (Replace-Required $tauriMain 'commands::chat::start_run' 'commands::chat::removed_text_command') },
    @{ Name = "missing multimodal command registration"; Expected = $false;
       Main = (Replace-Required $tauriMain 'commands::chat::start_multimodal_run' 'commands::chat::removed_multimodal_command') },
    @{ Name = "missing runtime event regression"; Expected = $false;
       Tests = (Replace-Required $storeTests 'runtime-event' 'removed-event') },
    @{ Name = "missing snapshot regression"; Expected = $false;
       Tests = (Replace-Required $storeTests 'type: "snapshot"' 'type: "removed"') },
    @{ Name = "missing stale identity regression"; Expected = $false;
       Tests = (Replace-Required $storeTests 'stale or identity-mismatched' 'removed identity coverage') }
)
$failures = 0
foreach ($case in $cases) {
    $caseStore = if ($case.ContainsKey("Store")) { $case.Store } else { $store }
    $caseMain = if ($case.ContainsKey("Main")) { $case.Main } else { $tauriMain }
    $caseTests = if ($case.ContainsKey("Tests")) { $case.Tests } else { $storeTests }
    $actual = & $predicate $caseStore $caseMain $caseTests
    if ($actual -isnot [bool]) { throw "Predicate did not return one Boolean: $($case.Name)" }
    if ($actual -ne $case.Expected) {
        $failures += 1
        Write-Output "FAIL $($case.Name): expected=$($case.Expected) actual=$actual"
    } else {
        Write-Output "PASS $($case.Name)"
    }
}
if ($failures) { throw "$failures runtime event scorecard regression(s) failed" }
