param(
    [Parameter(Mandatory = $true)][string]$Manifest,
    [string]$Output,
    [switch]$Force
)
$ErrorActionPreference = 'Stop'

$manifestPath = (Resolve-Path -LiteralPath $Manifest).Path
$dir = Split-Path -Parent $manifestPath
$data = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
if ($data.schema -ne 'fsq-image-parts/v1') { throw "unsupported parts manifest: $manifestPath" }

$outputPath = if ($Output) { [IO.Path]::GetFullPath($Output) } else { Join-Path $dir $data.source.file }
$outputDir = Split-Path -Parent $outputPath
if (-not (Test-Path -LiteralPath $outputDir)) { New-Item -ItemType Directory -Force -Path $outputDir | Out-Null }
if ((Test-Path -LiteralPath $outputPath) -and -not $Force) { throw "$outputPath exists; use -Force" }

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$total = 0L
$parts = @()
foreach ($part in $data.parts) {
    $path = Join-Path $dir $part.name
    if (-not (Test-Path -LiteralPath $path)) { throw "missing part: $path" }
    $size = (Get-Item -LiteralPath $path).Length
    if ($size -ne [int64]$part.bytes) { throw "part size mismatch: $($part.name)" }
    $hash = Get-Sha256 $path
    if ($hash -ne $part.sha256) { throw "part SHA-256 mismatch: $($part.name)" }
    $parts += $path
    $total += $size
    Write-Host "PART OK: $($part.name) $size bytes"
}
if ($total -ne [int64]$data.source.bytes) { throw "part sizes do not add up to source size" }

$temp = $outputPath + '.merging'
if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Force }
$buffer = New-Object byte[] (1MB)
$sink = [IO.File]::Create($temp)
try {
    foreach ($path in $parts) {
        $source = [IO.File]::OpenRead($path)
        try {
            while (($read = $source.Read($buffer, 0, $buffer.Length)) -gt 0) {
                $sink.Write($buffer, 0, $read)
            }
        } finally {
            $source.Dispose()
        }
    }
} finally {
    $sink.Dispose()
}

$actual = Get-Sha256 $temp
if ($actual -ne $data.source.sha256) {
    Remove-Item -LiteralPath $temp -Force
    throw "merged SHA-256 mismatch: $actual != $($data.source.sha256)"
}
Move-Item -LiteralPath $temp -Destination $outputPath -Force
Write-Host "MERGE OK: $outputPath"
Write-Host "SHA-256: $actual"
