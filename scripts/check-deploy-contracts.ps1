# 部署脚本契约门禁的委托层：检查逻辑的唯一事实源在 xtask 的 shell-static 子命令
# （xtask/src/shell_static.rs），本文件不再包含任何检查规则，只负责二进制解析与
# 退出码透传。调用方（本地门禁 / CI hardware-contracts job）契约不变：
#   退出码 0 = 全部通过（SKIP 如实登记）；1 = 任一 FAIL；2 = bash 不可用（本机
#   NotRun，本地门禁按建议性处理，CI 视为失败）。旧式「部署脚本契约」判定行由
#   xtask shell-static 打印，CI 日志保持可读。
$ErrorActionPreference = "Stop"
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
} catch {
    Write-Warning ("Unable to force UTF-8 child-output decoding: {0}" -f $_.Exception.Message)
}
# 二进制新鲜度校验（与容器路径 xtask/src/runner.rs container_binary_fresh 同源）：
# 二进制 mtime 必须不早于任一参与构建的源码文件（xtask 与两个下沉库的全部 .rs
# 与三个 Cargo.toml、根 Cargo.toml/Cargo.lock），否则视为过期——静默执行旧规则集编译的二进制会让门禁对
# 自身规则产生陈旧判定，过期一律跳过该候选、回落 cargo run（cargo run 以源码
# 现态为准，自重建）。stat 失败按过期处理（fail-closed）。显式 CLAW_XTASK_BIN
# 与容器路径语义一致：调用方自担其有效性，不做此校验。
function Test-XtaskBinaryFresh {
    param([string]$BinaryPath, [string]$RepoRoot)
    try {
        $binaryTime = (Get-Item -LiteralPath $BinaryPath -ErrorAction Stop).LastWriteTimeUtc
        foreach ($relative in @(
            "Cargo.toml",
            "Cargo.lock",
            "xtask/Cargo.toml",
            "crates/claw-deploy-core/Cargo.toml",
            "crates/claw-probe-core/Cargo.toml"
        )) {
            $path = Join-Path $RepoRoot $relative
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
            if ((Get-Item -LiteralPath $path).LastWriteTimeUtc -gt $binaryTime) { return $false }
        }
        foreach ($relative in @(
            "xtask/src",
            "crates/claw-deploy-core/src",
            "crates/claw-probe-core/src"
        )) {
            $dir = Join-Path $RepoRoot $relative
            if (-not (Test-Path -LiteralPath $dir -PathType Container)) { return $false }
            $newest = Get-ChildItem -LiteralPath $dir -Recurse -File -Filter *.rs `
                -ErrorAction Stop |
                Sort-Object -Property LastWriteTimeUtc -Descending | Select-Object -First 1
            if ($null -eq $newest) { return $false }
            if ($newest.LastWriteTimeUtc -gt $binaryTime) { return $false }
        }
    } catch {
        return $false
    }
    return $true
}
$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
# 二进制解析顺序（与所有入口统一）：CLAW_XTASK_BIN → target/release/xtask →
# target/debug/xtask → cargo run --quiet --locked -p xtask 兜底。显式设置的
# CLAW_XTASK_BIN 指向不存在的文件时显式报错退出 2，不静默回退兜底；
# release/debug 候选须通过新鲜度校验，过期视为缺失、继续向后解析。
if ($env:CLAW_XTASK_BIN) {
    if (-not (Test-Path -LiteralPath $env:CLAW_XTASK_BIN -PathType Leaf)) {
        Write-Error ("CLAW_XTASK_BIN 指向的二进制不存在：{0}" -f $env:CLAW_XTASK_BIN)
        exit 2
    }
    & $env:CLAW_XTASK_BIN shell-static
    exit $LASTEXITCODE
}
$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot "target" }
$exe = if ($PSVersionTable.PSEdition -eq "Core" -and -not $IsWindows) { "xtask" } else { "xtask.exe" }
foreach ($candidate in @((Join-Path $targetRoot "release/$exe"), (Join-Path $targetRoot "debug/$exe"))) {
    if ((Test-Path -LiteralPath $candidate -PathType Leaf) -and
        (Test-XtaskBinaryFresh -BinaryPath $candidate -RepoRoot $repoRoot)) {
        & $candidate shell-static
        exit $LASTEXITCODE
    }
}
cargo run --quiet --locked -p xtask -- shell-static
exit $LASTEXITCODE
