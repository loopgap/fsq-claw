<#
.SYNOPSIS
Verify a Radxa test image against its .sha256 file before flashing.
.DESCRIPTION
Reads the first line of <Image>.sha256, expects a 64-hex SHA256, and compares
Get-FileHash. Read-only: never writes to the image or any disk.
#>
[CmdletBinding()]
param(
    [string]$Image = "D:\Radxa\final\fsq-test-1gb-tools.img.xz",
    [string]$ShaFile
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $Image -PathType Leaf)) {
    Write-Error "image not found: $Image"
    exit 1
}
$full = (Resolve-Path -LiteralPath $Image).Path
if ([string]::IsNullOrWhiteSpace($ShaFile)) {
    $ShaFile = "$full.sha256"
}
if (-not (Test-Path -LiteralPath $ShaFile -PathType Leaf)) {
    Write-Error "checksum file not found: $ShaFile"
    exit 1
}

$line = Get-Content -LiteralPath $ShaFile -TotalCount 1
$expected = (($line -split '\s+')[0]).ToLowerInvariant()
if ($expected -notmatch '^[0-9a-f]{64}$') {
    Write-Error "invalid SHA256 in $ShaFile : $line"
    exit 1
}

Write-Host "image:    $full"
Write-Host "sha file: $ShaFile"
Write-Host "hashing (about 1.5 GB, a few seconds)..."
$actual = (Get-FileHash -LiteralPath $full -Algorithm SHA256).Hash.ToLowerInvariant()

if ($actual -ne $expected) {
    Write-Host "expected: $expected" -ForegroundColor Red
    Write-Host "actual:   $actual" -ForegroundColor Red
    Write-Error "SHA256 mismatch; do not flash this file"
    exit 1
}

Write-Host "OK: SHA256 matches" -ForegroundColor Green
Write-Host "    $actual"
exit 0
