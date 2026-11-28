param(
    [Parameter(Mandatory = $true)][ValidatePattern('^[a-z0-9][a-z0-9_.-]{0,127}$')][string]$VolumeName,
    [string]$CacheRoot = $env:CLAW_VERIFY_CACHE_ROOT,
    [string]$Image,
    [Parameter(Mandatory = $true)][string]$ReceiptPath
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repository = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
Import-Module (Join-Path $PSScriptRoot 'quality-contracts.psm1') -Force
$resolved = Resolve-VerificationCacheRoot -RepositoryRoot $repository -RequestedPath $CacheRoot
$repositoryOwner = ConvertTo-VerificationOwnerPath $repository
$cacheOwner = ConvertTo-VerificationOwnerPath $resolved
$receipt = [IO.Path]::GetFullPath($ReceiptPath)
$temporaryRoot = [IO.Path]::GetFullPath((Join-Path $repository '.tmp')).TrimEnd([char[]]@('\', '/'))
if (-not $receipt.StartsWith($temporaryRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Migration receipt must be inside the managed .tmp directory'
}
$receiptContainer = '/repo/' + [IO.Path]::GetRelativePath($repository, $receipt).Replace('\', '/')
if (-not (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-owner'))) {
    throw 'Only an existing owned verification cache may be migrated'
}
$expectedOwner = "fsq-claw-verification-cache-v1`n$repositoryOwner`n$cacheOwner`n"
if ([IO.File]::ReadAllText((Join-Path $resolved '.fsq-claw-verification-cache-owner')) -cne $expectedOwner) {
    throw 'Source cache ownership mismatch'
}
$sourceBytes = Assert-VerificationCacheBudget -CacheRoot $resolved
$active = @(& docker ps -q)
if ($LASTEXITCODE -ne 0 -or $active.Count) { throw 'Stop Docker cache consumers before migration' }
if (Get-Process cargo, rustc -ErrorAction SilentlyContinue) { throw 'Stop Cargo consumers before migration' }
if ([string]::IsNullOrWhiteSpace($Image)) {
    $match = Select-String -LiteralPath (Join-Path $PSScriptRoot 'quality-check.ps1') -Pattern '^\$script:VerifyImageRef = "([^"]+)"$'
    if (@($match).Count -ne 1) { throw 'Verification image constant is unavailable' }
    $Image = $match.Matches[0].Groups[1].Value
}
$existing = @(& docker volume ls --format '{{.Name}}')
if ($LASTEXITCODE -ne 0) { throw 'Docker volumes are unavailable' }
$created = $existing -cnotcontains $VolumeName
if ($created) {
    $null = & docker volume create --driver local `
        --label 'io.fsq.claw.verify-cache.schema=1' `
        --label "io.fsq.claw.verify-cache.repository=$repositoryOwner" `
        --label "io.fsq.claw.verify-cache.root=$cacheOwner" $VolumeName
    if ($LASTEXITCODE -ne 0) { throw 'Could not create the explicitly requested native cache volume' }
}
$format = '{{printf "%s\n%s\n%s\n%s\n" .Driver (index .Labels "io.fsq.claw.verify-cache.schema") (index .Labels "io.fsq.claw.verify-cache.repository") (index .Labels "io.fsq.claw.verify-cache.root")}}'
$actual = @(& docker volume inspect --format $format $VolumeName)
if ($LASTEXITCODE -ne 0 -or ($actual -join "`n").TrimEnd("`r", "`n") -cne "local`n1`n$repositoryOwner`n$cacheOwner") {
    throw 'Native cache volume has a different owner or backend'
}
if ($created -and -not $IsWindows) {
    $null = & docker run --rm --network none --cpus 2 --memory 4g `
        --mount "type=volume,source=$VolumeName,target=/native,volume-nocopy" `
        $Image chown "$(id -u):$(id -g)" /native
    if ($LASTEXITCODE -ne 0) { throw 'Could not assign the empty native volume to its calling user' }
}
[IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($receipt)) | Out-Null
$mounts = @('run', '--rm', '--network', 'none', '--cpus', '2', '--memory', '4g',
    '-v', "$($repository.Replace('\', '/')):/repo:ro", '-v', "$($temporaryRoot.Replace('\', '/')):/repo/.tmp",
    '-v', "$($resolved.Replace('\', '/')):/source", '--mount', "type=volume,source=$VolumeName,target=/native,volume-nocopy",
    '-w', '/repo', '-e', 'CARGO_HOME=/source/cargo')
if (-not $IsWindows) { $mounts += @('--user', "$(id -u):$(id -g)", '-e', 'HOME=/tmp') }
$helper = @($Image, 'python3', '-B', '/repo/scripts/verification-cache.py')
if (-not (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-migrating')) -and
    -not (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-volume'))) {
    & docker @mounts @helper probe --control /source --native /native --control-bytes $sourceBytes
    if ($LASTEXITCODE -ne 0) { throw 'Native metadata/Cargo probe failed; migration was not started' }
}
& docker @mounts @helper migrate --control /source --native /native `
    --repository $repositoryOwner --root-identity $cacheOwner --volume $VolumeName --receipt $receiptContainer
if ($LASTEXITCODE -ne 0) { throw 'Migration stopped with both endpoints preserved; resume the same volume' }
Write-Output "Native cache registered: $VolumeName; receipt: $receipt"
