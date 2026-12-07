# Compatibility entry point; Python owns the image checks and Docker invocations.
param(
    [string]$ImageTag,
    [switch]$Candidate
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$checker = Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts/verification-image.py'
$pythonVersion = if ($env:CI -eq 'true') { '3.15.2' } else { '3.15.0b1' }
$checkerArgs = @()
if ($PSBoundParameters.ContainsKey('ImageTag')) { $checkerArgs += @('--image', $ImageTag) }
if ($Candidate) { $checkerArgs += '--candidate' }
if (-not (Get-Command uv -ErrorAction SilentlyContinue)) {
    Write-Output '[NotRun] uv is unavailable; image gate did not execute'
    exit 2
}
& uv run --no-project --offline --no-python-downloads --python $pythonVersion python -B $checker @checkerArgs
exit $LASTEXITCODE
