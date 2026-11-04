[CmdletBinding()]
param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot)
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Owner: GUI branding. Input: public/brand/claw-app-icon.svg.
# Output: crates/claw-gui/src-tauri/icons/* consumed by tauri.conf.json,
#         public/brand/claw-app-icon.png (512px) and claw-touch-icon.png (180px).
# Exit code: 0 on success, non-zero when the checked-in Tauri CLI cannot generate assets.
$guiRoot = Join-Path $Root "crates/claw-gui"
$source = Join-Path $guiRoot "public/brand/claw-app-icon.svg"
$publicAppIcon = Join-Path $guiRoot "public/brand/claw-app-icon.png"
$publicTouchIcon = Join-Path $guiRoot "public/brand/claw-touch-icon.png"

if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
    throw "GUI icon source was not found: $source"
}

Push-Location $guiRoot
try {
    & npx --no-install tauri icon "public/brand/claw-app-icon.svg" --verbose
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }

    $generatedIcon = Join-Path $guiRoot "src-tauri/icons/icon.png"
    Copy-Item -LiteralPath $generatedIcon -Destination $publicAppIcon -Force

    Add-Type -AssemblyName System.Drawing
    $sourceImage = [System.Drawing.Image]::FromFile($generatedIcon)
    $touchBitmap = [System.Drawing.Bitmap]::new(180, 180, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $graphics = [System.Drawing.Graphics]::FromImage($touchBitmap)
    try {
        $graphics.Clear([System.Drawing.Color]::Transparent)
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $graphics.DrawImage($sourceImage, 0, 0, 180, 180)
        $touchBitmap.Save($publicTouchIcon, [System.Drawing.Imaging.ImageFormat]::Png)
    }
    finally {
        $graphics.Dispose()
        $touchBitmap.Dispose()
        $sourceImage.Dispose()
    }
}
finally {
    Pop-Location
}
