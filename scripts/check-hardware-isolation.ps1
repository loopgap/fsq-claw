# ============================================================================
# check-hardware-isolation.ps1 —— 硬件隔离门禁
#
# 规则（一条）：板卡身份标识不得出现在"通用 agent 代码 + 通用部署脚本"里。
#   禁止出现的目录：crates/ src/ tools/ tests/ scripts/
#   允许出现的目录：deploy/（板卡层）、docs/（资料与规范）、integrations/（硬件集成层）
#
# 判据是四类**字面标识**：板卡厂商名、SoC 型号、板卡型号串、板端部署路径前缀。
# 命中即失败；不提供行内豁免（要豁免就把内容移进 deploy/ 或 docs/）。
# 规则里的厂商名与路径用片段拼接，避免本脚本被自己的规则命中（不设自我豁免）。
#
# 退出码：0 = 无越界；1 = 存在越界（列出文件:行:内容）；2 = 扫描根不存在（fail-closed）。
# ============================================================================
param(
    [string]$Root = "."
)

$ErrorActionPreference = "Stop"
$rootPath = [System.IO.Path]::GetFullPath((Join-Path (Resolve-Path -LiteralPath $Root).Path "."))
if (-not (Test-Path -LiteralPath $rootPath -PathType Container)) {
    Write-Host "isolation check: root not found: $Root" -ForegroundColor Red
    exit 2
}

$scopeDirs = @("crates", "src", "tools", "tests", "scripts")
$present = @($scopeDirs | Where-Object { Test-Path -LiteralPath (Join-Path $rootPath $_) -PathType Container })
if ($present.Count -eq 0) {
    Write-Host "isolation check: none of the scoped directories exist under $rootPath (fail-closed)" -ForegroundColor Red
    exit 2
}

$includeExtensions = @(
    ".rs", ".sh", ".ps1", ".psm1", ".py", ".toml", ".yml", ".yaml",
    ".json", ".ts", ".tsx", ".js", ".service", ".slice", ".cmd", ".bat"
)
$skipDirNames = @("target", "node_modules", "dist", "bin", "obj", ".git", ".tmp", ".sisyphus")

# 厂商名与板端路径按片段拼接：源码里不出现完整字面量，规则才不会自我命中。
$vendorAlternatives = @(
    ('ra' + 'dxa'),
    ('ro' + 'ck\s*pi'),
    ('rasp' + 'berry\s*pi'),
    ('jet' + 'son'),
    ('ban' + 'ana\s*pi')
) -join '|'
$boardPathLiteral = '/opt/' + 'fsq' + '-claw'

$rules = @(
    @{ Name = "board-vendor"; Pattern = ('(?i)\b(' + $vendorAlternatives + ')\b') },
    @{ Name = "board-soc";    Pattern = '(?i)\b(rk3[0-9]{3}|bcm27[0-9]{2}|rk35[0-9]{2})\b' },
    @{ Name = "board-model";  Pattern = '(?i)zero\s*3\s*w' },
    @{ Name = "board-path";   Pattern = $boardPathLiteral.Replace('\', '\\') }
)

$violations = New-Object System.Collections.Generic.List[string]
$scanned = 0

foreach ($dir in $present) {
    $base = Join-Path $rootPath $dir
    $pending = New-Object 'System.Collections.Generic.Stack[string]'
    $pending.Push($base)
    while ($pending.Count -gt 0) {
        $current = $pending.Pop()
        foreach ($item in Get-ChildItem -LiteralPath $current -Force -ErrorAction Stop) {
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { continue }
            if ($item.PSIsContainer) {
                if ($skipDirNames -contains $item.Name) { continue }
                $pending.Push($item.FullName)
                continue
            }
            if ($includeExtensions -notcontains $item.Extension.ToLowerInvariant()) { continue }
            $scanned++
            $lineNumber = 0
            foreach ($line in [System.IO.File]::ReadLines($item.FullName)) {
                $lineNumber++
                foreach ($rule in $rules) {
                    if ([regex]::IsMatch($line, $rule.Pattern)) {
                        $relative = $item.FullName.Substring($rootPath.Length).TrimStart([char[]]@("\", "/")).Replace("\", "/")
                        $trimmed = $line.Trim()
                        if ($trimmed.Length -gt 160) { $trimmed = $trimmed.Substring(0, 160) + "…" }
                        $violations.Add(("{0}:{1}: [{2}] {3}" -f $relative, $lineNumber, $rule.Name, $trimmed))
                    }
                }
            }
        }
    }
}

Write-Host ("isolation check: scanned {0} files under: {1}" -f $scanned, ($present -join ", "))
if ($violations.Count -gt 0) {
    Write-Host ("isolation check failed: {0} violation(s) — 板卡标识越界到通用层" -f $violations.Count) -ForegroundColor Red
    foreach ($violation in $violations) { Write-Host ("  {0}" -f $violation) }
    exit 1
}
Write-Host "isolation check passed: 通用层（crates/src/tools/tests/scripts）无板卡身份标识" -ForegroundColor Green
exit 0
