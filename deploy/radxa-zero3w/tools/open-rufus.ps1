<#
.SYNOPSIS
Verify the Radxa image, then open the local Rufus GUI.
.DESCRIPTION
This helper is intentionally not an automatic writer. It verifies the image
hash, opens the official Rufus GUI, and leaves device selection and the final
"START" confirmation to the operator.
#>
[CmdletBinding()]
param(
    [string]$Image = "D:\Radxa\final\fsq-test-1gb-tools.img.xz",
    [string]$Rufus = (Join-Path $PSScriptRoot "rufus-4.16.exe")
)

$ErrorActionPreference = "Stop"
$check = Join-Path $PSScriptRoot "check-image.ps1"

& $check -Image $Image
if ($LASTEXITCODE -ne 0) {
    Write-Error "image verification failed; Rufus was not opened"
    exit $LASTEXITCODE
}

if (-not (Test-Path -LiteralPath $Rufus -PathType Leaf)) {
    Write-Host "Rufus not found at: $Rufus" -ForegroundColor Yellow
    Write-Host "Download it from the official page: https://rufus.ie/zh/"
    Write-Host "Then put rufus-4.16.exe in: $PSScriptRoot"
    exit 1
}

Write-Host ""
Write-Host "下一步 / Next:" -ForegroundColor Cyan
Write-Host "  1. Rufus -> 设备/Device: 选择 TF 卡（核对容量，别选系统盘）"
Write-Host "  2. 选择/ SELECT: $Image"
Write-Host "  3. 分区类型/Partition scheme: GPT；目标系统/Target: UEFI"
Write-Host "  4. 点 START，确认清空该卡，等待完成"
Write-Host "  5. 完成后先弹出卡，再插到板子；不要格式化卡"
Write-Host ""
Write-Host "Rufus: $Rufus"
Start-Process -FilePath $Rufus
