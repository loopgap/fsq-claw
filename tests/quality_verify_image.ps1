# quality_verify_image.ps1 —— 统一门禁镜像契约校验
#
# 校验对象（docs/QUALITY_GATES.md「容器化门禁」的镜像契约）：
#   1. docker/verify.Dockerfile 自包含性：所有 FROM/COPY --from 引用都指向
#      公共 registry 的 digest/tag 或本文件内的构建阶段，不引用任何
#      fsq-claw-* 本地标签——旧本地标签
#      删除后该文件仍可独立复现构建（TS-I1 镜像统一的根基）。
#   2. 构建时自证链在 Dockerfile 中可解析：uv + /opt/fsq-mujoco4 venv
#      （python 3.12.16 + mujoco-core 4.0.0 + numpy 2.5.5）+
#      COPY integrations/microduck/test_mujoco4.py + RUN 自证。
#   3. 本地 fsq-claw-verify:20261119 的镜像 ID 等于 Dockerfile 的
#      IMAGE-ID-PIN 钉值：tag 被重指或镜像被替换时这里变红。重建会产生
#      新 ID（BuildKit config 含构建时间戳，实测复现），重建后必须同步
#      更新 Dockerfile 钉值，不允许静默漂移。
#   4. 能力自证：一次 --network none 容器运行探测全部工具（pwsh、
#      shellcheck 0.10.0、qemu-aarch64、aarch64-linux-gnu-gcc、rustc/cargo
#      1.99.1、git、bash、python3、patch、uv、mujoco venv）——能力缺口
#      在这里红，不靠"层链推断"。
#
# 退出码：0 = 全部通过；1 = 任一校验失败；2 = docker 命令不可用或 daemon
# 不可达（执行能力缺失，显式 NotRun，不伪造通过，也不回退宿主判定）。

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$dockerfilePath = Join-Path $repoRoot "docker/verify.Dockerfile"
# 统一镜像 tag 单源：与 scripts/quality-check.ps1 的 $script:VerifyImageRef
# 同一登记；默认门禁入口不再依赖旧别名。
$verifyImageTag = "fsq-claw-verify:20261119"

function Get-DockerfileReferences {
    param([string[]]$Lines)
    foreach ($line in $Lines) {
        if ($line -match '^\s*(?:FROM\s+|COPY\s+--from=)(\S+)') {
            [pscustomobject]@{ Line = $line.Trim(); Ref = $Matches[1] }
        }
    }
}

function Write-Check {
    param([string]$Status, [string]$Message)
    Write-Host ("[{0}] {1}" -f $Status, $Message)
}

$failed = 0

foreach ($retired in @("integrations/microduck/embedded-builder.Dockerfile", "integrations/microduck/mujoco4.Dockerfile")) {
    if (Test-Path -LiteralPath (Join-Path $repoRoot $retired)) {
        Write-Check "FAIL" "重复 Docker 构建入口仍存在：$retired"
        $failed++
    }
}
$workflow = [IO.File]::ReadAllText((Join-Path $repoRoot ".github/workflows/quality.yml"))
if ($workflow -match 'embedded-builder\.Dockerfile|mujoco4\.Dockerfile|fsq-microduck-builder' -or
    $workflow -notmatch '-f docker/verify\.Dockerfile') {
    Write-Check "FAIL" "CI 部署构建未收敛到统一 Docker 配方"
    $failed++
}

# ---- docker 执行能力 ----------------------------------------------------------
$dockerCommand = Get-Command docker -ErrorAction SilentlyContinue
if ($null -eq $dockerCommand) {
    Write-Check "NotRun" "docker 命令不可用：镜像契约校验未执行，不伪造通过"
    exit 2
}
$dockerExe = $dockerCommand.Source
$null = & $dockerExe version 2>&1
if ($null -eq $LASTEXITCODE -or $LASTEXITCODE -ne 0) {
    Write-Check "NotRun" "docker daemon 不可达：镜像契约校验未执行，不伪造通过"
    exit 2
}

# ---- 1. Dockerfile 自包含性与自证链解析 ----------------------------------------
if (-not (Test-Path -LiteralPath $dockerfilePath -PathType Leaf)) {
    Write-Check "FAIL" ("Dockerfile 不存在：{0}" -f $dockerfilePath)
    exit 1
}
$dockerfileLines = [System.IO.File]::ReadAllLines($dockerfilePath)
$pinnedImageId = $null
$referenceLines = @(Get-DockerfileReferences $dockerfileLines)
$hasMujocoSelftest = $false
$hasUvLayer = $false
foreach ($line in $dockerfileLines) {
    if ($null -eq $pinnedImageId -and $line -match 'IMAGE-ID-PIN:?\s*(sha256:[0-9a-fA-F]{64})') {
        $pinnedImageId = $Matches[1]
    }
    if ($line -match 'RUN python /opt/fsq-mujoco4/test_mujoco4\.py') {
        $hasMujocoSelftest = $true
    }
    if ($line -match 'ghcr\.io/astral-sh/uv') {
        $hasUvLayer = $true
    }
}
if ([string]::IsNullOrWhiteSpace($pinnedImageId)) {
    Write-Check "FAIL" "Dockerfile 缺少可解析的 IMAGE-ID-PIN 钉值行"
    exit 1
}
$localTagReferences = @($referenceLines | Where-Object { $_.Ref -like "fsq-claw-*" })
if ($localTagReferences.Count -gt 0) {
    Write-Check "FAIL" ("Dockerfile 仍引用 fsq-claw-* 本地标签（自包含性破坏）：{0}" -f (($localTagReferences | ForEach-Object { $_.Line }) -join "；"))
    $failed++
}
else {
    Write-Check "PASS" ("Dockerfile 自包含：{0} 个 FROM/COPY --from 引用无 fsq-claw-* 本地标签" -f $referenceLines.Count)
}
if ($hasUvLayer -and $hasMujocoSelftest) {
    Write-Check "PASS" "mujoco 层契约在 Dockerfile 中可解析：uv 层 + venv 安装 + test_mujoco4.py 构建时自证"
}
else {
    Write-Check "FAIL" "Dockerfile 缺少 uv 层或 test_mujoco4.py 构建时自证（mujoco 吸收链断裂）"
    $failed++
}

# ---- 2. 统一镜像存在且 tag→ID 等于钉值 ------------------------------------------
$verifyInspect = & $dockerExe image inspect --format "{{.Id}}" $verifyImageTag 2>&1
if ($null -eq $LASTEXITCODE -or $LASTEXITCODE -ne 0) {
    Write-Check "FAIL" ("统一镜像不存在：{0}（按 docker/verify.Dockerfile 头部登记的命令构建）" -f $verifyImageTag)
    exit 1
}
$verifyImageId = ([string]($verifyInspect | Select-Object -First 1)).Trim().ToLowerInvariant()
if ($verifyImageId -eq $pinnedImageId.ToLowerInvariant()) {
    Write-Check "PASS" ("统一镜像 ID 与钉值一致：{0}" -f $verifyImageId)
}
else {
    Write-Check "FAIL" ("统一镜像 ID 漂移：本地 {0} ≠ 钉值 {1}（镜像被重建或 tag 被重指；重建后必须同步更新 Dockerfile 的 IMAGE-ID-PIN）" -f $verifyImageId, $pinnedImageId)
    $failed++
}

# ---- 3. 能力自证（--network none 一次容器运行全探测）-----------------------------
$capabilityProbe = @(
    "pwsh --version | grep -qx 'PowerShell 7.7.0'",
    "shellcheck --version | sed -n 2p | grep -q 'version: 0.10.0'",
    "qemu-aarch64 --version | grep -q 'qemu-aarch64'",
    "fsq-deploy-aarch64-cc -dumpmachine | grep -qx aarch64-linux-gnu",
    "fsq-deploy-x86_64-cc -dumpmachine | grep -qx x86_64-linux-gnu",
    "rustc --version | grep -q '1.99.1'",
    "cargo --version | grep -q '1.99.1'",
    "cargo audit --version | grep -qx 'cargo-audit-audit 0.22.1'",
    "rg --version | grep -q '^ripgrep '",
    "git --version",
    "bash --version | grep -q 'GNU bash'",
    "python3 --version",
    "patch --version | grep -q 'GNU patch'",
    "uv --version | grep -q 'uv 0.13.7'",
    "uv run --no-project --offline --no-python-downloads --python 3.15.0b1 python --version | grep -qx 'Python 3.15.0b1'",
    "uv run --no-project --offline --no-python-downloads --python 3.15.2 python --version | grep -qx 'Python 3.15.2'",
    "node --version | grep -q '^v22\.'",
    "npm --version",
    "pkg-config --atleast-version=2.70 glib-2.0 && pkg-config --exists gobject-2.0 gio-2.0 gtk+-3.0 webkit2gtk-4.1",
    "test -d /opt/fsq-npm-cache/_cacache",
    "sh /opt/fsq-test-deploy-toolchain.sh",
    "python -c `"import mujoco, numpy; assert mujoco.__version__ == '4.0.0' and numpy.__version__ == '2.5.5'`"",
    "test -e /lib/ld-linux-aarch64.so.1"
) -join " && "
$probeOutput = & $dockerExe run --rm --network none --entrypoint sh $verifyImageTag -c $capabilityProbe 2>&1
if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -eq 0) {
    Write-Check "PASS" "能力自证：原工具链、双架构旧 ABI SDK、Node22/npm离线缓存、GLib2.70+/GTK/WebKit、两版门禁Python及MuJoCo全部在位"
}
else {
    $detail = (($probeOutput | Select-Object -Last 2) -join " ").Trim()
    Write-Check "FAIL" ("能力自证失败（退出码 {0}）：{1}" -f $LASTEXITCODE, $detail)
    $failed++
}

# ---- verdict --------------------------------------------------------------------
if ($failed -gt 0) {
    Write-Check "FAIL" ("统一镜像契约校验：{0} 项未过" -f $failed)
    exit 1
}
Write-Check "PASS" "统一镜像契约校验：Dockerfile 自包含、IMAGE-ID-PIN 钉值与能力自证全部一致"
exit 0
