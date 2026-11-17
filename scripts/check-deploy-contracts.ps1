# Single shared definition of the deploy-script contracts. Both verification
# entrances call this one file so there is exactly one rule set to maintain:
#   - local gate: scripts/quality-check.ps1 `deploy-script-contracts` step
#     (hardware stage, advisory; a host without bash records an advisory NotRun)
#   - CI: .github/workflows/quality.yml hardware-contracts job (required; Linux
#     runners always have bash, so any non-zero exit fails the job)
#
# The rule set (one definition, two callers):
#   1. bash -n on the four scripts/deploy/*.sh scripts (preflight, health-probe,
#      deploy-bundle, test-health-probe).
#   2. shellcheck --severity=warning on the same four scripts. shellcheck is
#      looked up on PATH and then .tmp/tools (shellcheck.exe, shellcheck); it
#      runs only when present, and an absent binary is registered as an explicit
#      SKIP line - never as a silent pass, never as a fake failure.
#   3. bash scripts/deploy/test-health-probe.sh regression self-test. Fail-closed
#      twice: the exit code must be 0, and the summary line must exist with a
#      non-zero pass count and zero failures, so an empty or truncated run
#      cannot read as a pass.
#
# Exit codes: 0 = all checks passed; 1 = a check failed; 2 = bash is unavailable
# (nothing could be executed - the local gate classifies this as advisory NotRun,
# CI treats it as a failure).

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
# Git Bash and CI Linux emit UTF-8. pwsh on Windows decodes native child output
# with the console codepage by default, which turned the self-test's Chinese
# summary line into mojibake and made the summary check below fail on a run
# that had actually passed. Decode child output as UTF-8 explicitly; a host
# that rejects the change keeps environment-controlled decoding, and the
# fail-closed summary check then surfaces the mismatch instead of hiding it.
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
} catch {
    Write-Warning ("Unable to force UTF-8 child-output decoding: {0}" -f $_.Exception.Message)
}

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$deployDir = Join-Path $repoRoot "scripts\deploy"
$deployScripts = @("preflight.sh", "health-probe.sh", "deploy-bundle.sh", "test-health-probe.sh")
$shellcheckCandidates = @(
    (Join-Path $repoRoot ".tmp\tools\shellcheck.exe"),
    (Join-Path $repoRoot ".tmp\tools\shellcheck")
)
$selfTestSummaryPattern = '== 汇总：通过 (\d+) / 失败 (\d+) =='

$failed = 0

function Write-Check {
    param([string]$Status, [string]$Message)
    Write-Host ("[{0}] {1}" -f $Status, $Message)
}

function Convert-ToBashPath {
    param([string]$Path)
    return $Path.Replace('\', '/')
}

# ---- bash availability -------------------------------------------------------
$bashCommand = Get-Command bash -ErrorAction SilentlyContinue
if ($null -eq $bashCommand) {
    Write-Check "NotRun" "bash 不可用：部署脚本契约（bash -n、shellcheck、回归自证）未执行"
    exit 2
}
$bashExe = $bashCommand.Source

# ---- 1. bash -n syntax checks -------------------------------------------------
foreach ($name in $deployScripts) {
    $path = Join-Path $deployDir $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Write-Check "FAIL" ("bash -n {0}: 脚本不存在" -f $name)
        $failed++
        continue
    }
    $bashArg = Convert-ToBashPath $path
    & $bashExe -n $bashArg
    if ($LASTEXITCODE -eq 0) {
        Write-Check "PASS" ("bash -n {0}" -f $name)
    }
    else {
        Write-Check "FAIL" ("bash -n {0}（退出码 {1}）" -f $name, $LASTEXITCODE)
        $failed++
    }
}

# ---- 2. shellcheck (warning severity, run only when present) -------------------
$shellcheckCommand = Get-Command shellcheck -ErrorAction SilentlyContinue
$shellcheckPath = if ($null -ne $shellcheckCommand) { $shellcheckCommand.Source } else { $null }
if ([string]::IsNullOrWhiteSpace($shellcheckPath)) {
    foreach ($candidate in $shellcheckCandidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $shellcheckPath = $candidate
            break
        }
    }
}
if ([string]::IsNullOrWhiteSpace($shellcheckPath)) {
    # Registered skip, not a pass: static analysis simply did not execute here.
    Write-Check "SKIP" "shellcheck 不可用（PATH 与 .tmp/tools 均无 shellcheck 可执行文件）：静态检查未执行，如实登记"
}
else {
    foreach ($name in $deployScripts) {
        $path = Join-Path $deployDir $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            # Already counted by the bash -n loop above.
            continue
        }
        $shellcheckOutput = & $shellcheckPath --severity=warning (Convert-ToBashPath $path) 2>&1
        if ($LASTEXITCODE -eq 0) {
            Write-Check "PASS" ("shellcheck --severity=warning {0}" -f $name)
        }
        else {
            Write-Check "FAIL" ("shellcheck --severity=warning {0}（退出码 {1}）" -f $name, $LASTEXITCODE)
            $failed++
            foreach ($line in @($shellcheckOutput)) {
                Write-Host ("    {0}" -f $line)
            }
        }
    }
}

# ---- 3. regression self-test (fail-closed on exit code and summary) ------------
$selfTestPath = Join-Path $deployDir "test-health-probe.sh"
if (-not (Test-Path -LiteralPath $selfTestPath -PathType Leaf)) {
    Write-Check "FAIL" "test-health-probe.sh 不存在：回归自证未执行"
    $failed++
}
else {
    $selfTestOutput = (& $bashExe (Convert-ToBashPath $selfTestPath) 2>&1 | Out-String).Trim()
    $selfTestExit = $LASTEXITCODE
    foreach ($line in @($selfTestOutput -split "\r?\n")) {
        Write-Host ("    {0}" -f $line)
    }
    $summary = [regex]::Match($selfTestOutput, $selfTestSummaryPattern)
    if ($selfTestExit -ne 0) {
        Write-Check "FAIL" ("test-health-probe.sh 回归自证失败（退出码 {0}）" -f $selfTestExit)
        $failed++
    }
    elseif (-not $summary.Success) {
        Write-Check "FAIL" "test-health-probe.sh 退出 0 但未产出汇总行（空跑不等于通过，fail-closed）"
        $failed++
    }
    else {
        $passedCount = [int]$summary.Groups[1].Value
        $failedCount = [int]$summary.Groups[2].Value
        if ($passedCount -le 0 -or $failedCount -ne 0) {
            Write-Check "FAIL" ("test-health-probe.sh 汇总异常：通过 {0} / 失败 {1}" -f $passedCount, $failedCount)
            $failed++
        }
        else {
            Write-Check "PASS" ("test-health-probe.sh 回归自证：通过 {0} / 失败 {1}" -f $passedCount, $failedCount)
        }
    }
}

# ---- verdict -------------------------------------------------------------------
if ($failed -gt 0) {
    Write-Check "FAIL" ("部署脚本契约：{0} 项检查未过" -f $failed)
    exit 1
}
Write-Check "PASS" "部署脚本契约：bash -n 四脚本、shellcheck、回归自证全部通过"
exit 0
