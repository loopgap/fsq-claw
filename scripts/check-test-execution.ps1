[CmdletBinding(DefaultParameterSetName = 'Command')]
param(
    [Parameter(Mandatory = $true, ParameterSetName = 'Command')][ValidateSet('Cargo','Unittest','Vitest')][string]$Format,
    [Parameter(Mandatory = $true, ParameterSetName = 'Command')][string[]]$Command,
    [Parameter(ParameterSetName = 'Command')][string]$SectionKind,
    [Parameter(ParameterSetName = 'Command')][string]$SectionBin,
    [Parameter(ParameterSetName = 'Command')][string[]]$RequiredTests = @(),
    [Parameter(Mandatory = $true, ParameterSetName = 'Group')][ValidateSet('execution','skills','media','storage','all')][string]$Group,
    [Parameter(Mandatory = $true, ParameterSetName = 'Named')][string]$Name,
    [string]$LogDir
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
Import-Module (Join-Path $PSScriptRoot 'quality-contracts.psm1') -Force
$repoRoot = Split-Path -Parent $PSScriptRoot
$runId = 'contracts-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmssfff') + '-' + [guid]::NewGuid().ToString('N')
$logBase = if ([string]::IsNullOrWhiteSpace($LogDir)) { Join-Path $repoRoot '.tmp/quality' } else { [IO.Path]::GetFullPath($LogDir) }
$logRoot = Join-Path $logBase $runId
New-Item -ItemType Directory -Path $logRoot -Force | Out-Null
if ($PSCmdlet.ParameterSetName -eq 'Command') {
    $result = Invoke-ContractTest -Command $Command -Format $Format -SectionKind $SectionKind -SectionBin $SectionBin -RequiredTests $RequiredTests -LogPath (Join-Path $logRoot 'test.log')
    $result | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $logRoot 'result.json')
    if (-not $result.Passed) { Write-Host "Test execution proof failed; log: $($result.LogPath)"; exit 1 }
    Write-Output "$Format test evidence: running=$($result.RunningTests), executed=$($result.ExecutedTests)"
    exit 0
}
if (-not $IsLinux) { Write-Host 'NotRun: runtime contract groups require Linux'; exit 2 }
function Write-ContractReceipt {
    param([string]$Path, [object]$Value)
    $temporaryPath = $Path + '.pending'
    $bytes = [Text.Encoding]::UTF8.GetBytes(($Value | ConvertTo-Json -Depth 12))
    $stream = [IO.FileStream]::new($temporaryPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $stream.Write($bytes, 0, $bytes.Length); $stream.Flush($true) }
    finally { $stream.Dispose() }
    [IO.File]::Move($temporaryPath, $Path)
}
$contracts = @()
if ($PSCmdlet.ParameterSetName -eq 'Named') {
    $contracts = @(Get-RuntimeContractDefinitions | Where-Object { $_.Name -eq $Name })
    if (-not $contracts.Count) { throw "Unknown runtime contract '$Name'" }
} else {
    $groups = if ($Group -eq 'all') { @('execution','skills','media','storage') } else { @($Group) }
    foreach ($requestedGroup in $groups) {
        $selected = @(Get-RuntimeContractDefinitions -Group $requestedGroup)
        if (-not $selected.Count) { Write-Host "NotRun: no implemented test targets in group '$requestedGroup'"; exit 2 }
        $contracts += $selected
    }
}
$results = @()
$before = Get-ContractInput -Root $repoRoot
$inputPath = Join-Path $logRoot 'input.json'
Write-ContractReceipt -Path $inputPath -Value $before
$inputSha256 = (Get-FileHash -LiteralPath $inputPath -Algorithm SHA256).Hash.ToLowerInvariant()
Push-Location $repoRoot
try {
    $index = 0
    foreach ($batch in @(Get-RuntimeContractBatches -Contracts $contracts)) {
        $result = Invoke-ContractTest -Command $batch.Command -Format Cargo -Sections $batch.Sections -LogPath (Join-Path $logRoot ("$($batch.Package)-$index.log"))
        $batchResult = [pscustomobject]@{ Package=$batch.Package; Targets=$batch.Sections.Name; Command=$batch.Command; Result=$result }
        Write-ContractReceipt -Path (Join-Path $logRoot ('batch-{0:D4}.json' -f $index)) -Value ([ordered]@{
            runId=$runId; scope='targeted-batch'; group=$Group; name=$Name; batchIndex=$index
            inputPath=$inputPath; inputSha256=$inputSha256; inputStable=$null; fullGroupCompleted=$false
            batch=$batchResult
        })
        $results += $batchResult
        $index++
    }
}
finally { Pop-Location }
$after = Get-ContractInput -Root $repoRoot
$stable = ($before | ConvertTo-Json -Depth 8 -Compress) -ceq ($after | ConvertTo-Json -Depth 8 -Compress)
$report = [ordered]@{
    runId = $runId
    scope = 'targeted'
    group = $Group
    name = $Name
    input = $before
    finalInput = $after
    inputStable = $stable
    results = $results
}
$report | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $logRoot 'result.json')
Write-Output "Targeted contract evidence: $logRoot"
if (-not $stable -or @($results | Where-Object { -not $_.Result.Passed }).Count) { exit 1 }
exit 0
