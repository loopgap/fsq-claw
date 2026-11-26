# gate.ps1 —— L0 薄壳门禁入口（docs/QUALITY_GATES.md「容器化门禁」L0 层）。
#
# 只做参数转交：把调用参数原样转给 scripts/quality-check.ps1，并默认附加
# -InContainer（整个 stage 包成一次 docker run）。调用者显式给出 -InContainer
# 或 -InContainer:$false 时不再重复附加；要宿主直跑请直接调用
# scripts/quality-check.ps1。本文件不做任何门禁判定，也不复制镜像/挂载常量
# ——镜像单源常量与容器契约都在 quality-check.ps1 与 docs/QUALITY_GATES.md。
#
# 用法示例：
#   pwsh -NoProfile -File scripts/gate.ps1 -Stage hardware -PlanOnly
#   pwsh -NoProfile -File scripts/gate.ps1 -ListStages
param(
    [Parameter(ValueFromRemainingArguments = $true)][string[]]$GateArgs
)

$ErrorActionPreference = "Stop"

$forwarded = @()
if ($null -ne $GateArgs) {
    $forwarded = @($GateArgs | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
}
$hasInContainerSwitch = $false
foreach ($argument in $forwarded) {
    if ($argument -like "-InContainer*") {
        $hasInContainerSwitch = $true
        break
    }
}
if (-not $hasInContainerSwitch) {
    $forwarded += "-InContainer"
}

# 转交方式：PowerShell 的 @数组 splat 会把元素当作字面量按位置绑定（实测
# "-Stage" 会被绑成 Stage 的值而触发 ValidateSet 失败），无法承载命名参数
# token；因此经子进程 pwsh -File 原生转发——argv 元素在子脚本里重新按命名
# 参数解析，任意 quality-check.ps1 参数都能原样透传。
& pwsh -NoProfile -File (Join-Path $PSScriptRoot "quality-check.ps1") @forwarded
exit $LASTEXITCODE
