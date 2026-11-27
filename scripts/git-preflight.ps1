# Read-only Git preflight for safe staging and review.

[CmdletBinding()]
param(
    [string]$Root = ".",
    [ValidateRange(1, 107374182400)]
    [long]$MaxStagedBytes = 10MB,
    [switch]$RequireClean
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

function Invoke-GitText {
    param(
        [string[]]$Arguments,
        [switch]$AllowFailure
    )

    $output = @(& git -C $script:RootPath @Arguments 2>&1)
    $exitCode = $LASTEXITCODE
    if (-not $AllowFailure -and $exitCode -ne 0) {
        throw "git $($Arguments -join ' ') failed with exit code ${exitCode}: $($output -join [Environment]::NewLine)"
    }
    return [pscustomobject]@{
        Output   = $output
        ExitCode = $exitCode
    }
}

try {
    $script:RootPath = (Resolve-Path -LiteralPath $Root).Path
    $rootProbe = Invoke-GitText @("rev-parse", "--show-toplevel")
    $script:RootPath = (Resolve-Path -LiteralPath ($rootProbe.Output | Select-Object -First 1)).Path

    $violations = New-Object System.Collections.Generic.List[string]
    $status = @(
        (Invoke-GitText @("status", "--porcelain=v1", "--untracked-files=all")).Output |
            Where-Object { $null -ne $_ -and $_.ToString().Length -gt 0 }
    )
    $stagedPaths = @((Invoke-GitText @("diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z")).Output -join "`n" -split "`0" | Where-Object { $_ })
    $trackedIgnored = @(Invoke-GitText @("ls-files", "-ci", "--exclude-standard", "-z")).Output -join "`n" -split "`0" | Where-Object { $_ }

    if ($trackedIgnored.Count -gt 0) {
        $violations.Add("tracked files are now ignored: $($trackedIgnored -join ', ')")
    }

    foreach ($check in @(
            @{ Name = "unstaged whitespace"; Arguments = @("diff", "--check") },
            @{ Name = "staged whitespace"; Arguments = @("diff", "--cached", "--check") }
        )) {
        $result = Invoke-GitText $check.Arguments -AllowFailure
        if ($result.ExitCode -ne 0) {
            $violations.Add("$($check.Name) check failed: $($result.Output -join ' ')")
        }
    }

    $generatedPattern = '(^|/)(\.tmp|target[^/]*|node_modules|logs|memory|output|onnxruntime|\.claw|\.sisyphus/evidence)(/|$)'
    $secretPattern = '(^|/)(\.env(\..*)?|.*(secret|credential|token|apikey|api[_-]?key).*)$|\.(pem|p12|pfx|key)$'
    foreach ($path in $stagedPaths) {
        $normalizedPath = $path.Replace('\', '/')
        if ($normalizedPath -match $generatedPattern) {
            $violations.Add("generated or local runtime path is staged: $normalizedPath")
        }
        if ($normalizedPath -match $secretPattern) {
            $violations.Add("possible credential or secret path is staged: $normalizedPath")
        }

        $sizeResult = Invoke-GitText @("cat-file", "-s", ":$path") -AllowFailure
        if ($sizeResult.ExitCode -eq 0 -and $sizeResult.Output.Count -gt 0) {
            $size = 0L
            if ([long]::TryParse(($sizeResult.Output | Select-Object -First 1).Trim(), [ref]$size) -and $size -gt $MaxStagedBytes) {
                $violations.Add("staged file exceeds $MaxStagedBytes bytes: $normalizedPath ($size bytes)")
            }
        }
    }

    if ($RequireClean -and $status.Count -gt 0) {
        $violations.Add("working tree is not clean")
    }

    $stagedCount = @($status | Where-Object { $_.Length -ge 2 -and $_.Substring(0, 1) -notin @(' ', '?') }).Count
    $untrackedCount = @($status | Where-Object { $_.StartsWith("??") }).Count
    $unstagedCount = @($status | Where-Object { $_.Length -ge 2 -and $_.Substring(1, 1) -notin @(' ', '?') }).Count
    $changedCount = $status.Count - $untrackedCount

    Write-Host "Git preflight: $($script:RootPath)"
    Write-Host "Status: $(if ($status.Count -eq 0) { 'clean' } else { 'dirty' }); changed=$changedCount; staged=$stagedCount; unstaged=$unstagedCount; untracked=$untrackedCount"
    Write-Host "Tracked-ignored files: $($trackedIgnored.Count)"
    Write-Host "Staged size limit: $MaxStagedBytes bytes"

    if ($violations.Count -gt 0) {
        Write-Host "Git preflight: FAILED" -ForegroundColor Red
        foreach ($violation in $violations) {
            Write-Host " - $violation" -ForegroundColor Red
        }
        exit 1
    }

    Write-Host "Git preflight: PASSED" -ForegroundColor Green
    exit 0
}
catch {
    Write-Error $_
    exit 1
}
