#!/usr/bin/env bash
# gate.sh —— L0 薄壳门禁入口（Linux 宿主无 pwsh 时的容器化门禁入口，
# docs/QUALITY_GATES.md「容器化门禁」L0 层）。
#
# 一次 docker run 包住整个 stage：容器内执行 pwsh -NoProfile -File
# /repo/scripts/quality-check.ps1（镜像自带 pwsh，宿主不需要），镜像/挂载/
# 环境/网络/身份契约与 scripts/quality-check.ps1 -InContainer 一致。默认镜像
# 引用从 quality-check.ps1 的单源常量 $script:VerifyImageRef 读取——本文件不
# 自持镜像常量，读不到时显式失败，绝不猜一个镜像名。
#
# docker 命令缺失或 daemon 不可达时输出显式 NotRun 判定行并退出 2，绝不静默
# 回退宿主执行。退出码 0/1/2 原样透传。
#
# 用法：scripts/gate.sh [-Stage <stage>] [quality-check.ps1 其余参数...]
#   （无参数时等价于 -Stage all；证据/日志按挂载契约落盘宿主同一份文件）
set -u

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"

# 防递归契约：已在容器内（quality-check 包装注入 CLAW_VERIFY=1）时不再嵌套
# docker run。
if [ "${CLAW_VERIFY:-}" = "1" ]; then
    printf '[NotRun] CLAW_VERIFY=1：已在容器内，gate.sh 不再嵌套 docker run\n'
    exit 2
fi

if ! command -v docker >/dev/null 2>&1; then
    printf '[NotRun] docker 命令不可用：容器化门禁未执行，不回退宿主执行\n'
    exit 2
fi
if ! docker version >/dev/null 2>&1; then
    printf '[NotRun] docker daemon 不可达：容器化门禁未执行，不回退宿主执行\n'
    exit 2
fi

# 镜像单源：读 scripts/quality-check.ps1 的 $script:VerifyImageRef 行。
default_image="$(sed -n 's/^[[:space:]]*\$script:VerifyImageRef = "\(.*\)"[[:space:]]*$/\1/p' "$script_dir/quality-check.ps1" | head -n 1)"
if [ -z "$default_image" ]; then
    printf '[NotRun] 无法从 scripts/quality-check.ps1 读取镜像单源常量 $script:VerifyImageRef：镜像契约漂移，容器化门禁未执行\n'
    exit 2
fi
image="${FSQ_CLAW_VERIFY_IMAGE:-$default_image}"

# 挂载源目录先于容器启动准备就绪。
# cargo target（/target）的宿主源目录必须带有与 quality-check.ps1
# Initialize-OwnedCargoTarget 相同 schema（v1）的所有权标记——容器内脚本拒绝
# 使用"存在但无所有权标记"的目录，而 bind mount 的宿主源目录在 docker run
# 时就已物化。这里只在目录为空且无标记时播种（字段取容器内视图
# repositoryRoot=/repo、targetPath=/target，HEAD 与 Cargo.lock 哈希取自宿主
# 同一棵树）；已有标记或已有内容时一律不动，交由容器内 fail-closed 校验裁决。
# git/sha256sum 是本仓库门禁的既有前置依赖；缺它们时显式失败，不伪造标记。
repo_root_unix="$(printf '%s' "$repo_root" | tr '\\' '/')"
mkdir -p "$repo_root/.tmp" "$repo_root/.sisyphus/evidence"
mkdir -p "$repo_root/.tmp/container-gui/"{node_modules,dist,gen}

cache_root="${CLAW_VERIFY_CACHE_ROOT:-$repo_root-build-cache}"
case "$cache_root" in
    /* | [a-zA-Z]:/* | [a-zA-Z]:\\*) ;;
    *) printf '[NotRun] CLAW_VERIFY_CACHE_ROOT 必须是绝对路径\n'; exit 2 ;;
esac
case "$cache_root" in
    *$'\n'* | *$'\r'*) printf '[NotRun] 验证缓存路径不能含换行\n'; exit 2 ;;
esac
for legacy in container-cargo container-target; do
    if [ -e "$repo_root/.tmp/$legacy" ] || [ -L "$repo_root/.tmp/$legacy" ]; then
        printf '[NotRun] 旧验证缓存 .tmp/%s 尚未迁移，不创建重复缓存\n' "$legacy"
        exit 2
    fi
done
cache_check="$cache_root"
while [ "$cache_check" != / ] && [ "$cache_check" != . ]; do
    if [ -L "$cache_check" ] || { [ -e "$cache_check" ] && [ ! -d "$cache_check" ]; }; then
        printf '[NotRun] 验证缓存路径包含链接或非目录\n'; exit 2
    fi
    cache_parent="$(dirname "$cache_check")"
    [ "$cache_parent" = "$cache_check" ] && break
    cache_check="$cache_parent"
done
cache_root="$(realpath -m "$cache_root")" || exit 2
if [ -e "$cache_root/.fsq-claw-verification-cache-migrating" ] || [ -L "$cache_root/.fsq-claw-verification-cache-migrating" ]; then
    printf '[NotRun] 验证缓存迁移未完成，先续接同一迁移\n'; exit 2
fi
if [ -e "$cache_root/.fsq-claw-verification-cache-migration.jsonl" ] && [ ! -e "$cache_root/.fsq-claw-verification-cache-volume" ]; then
    printf '[NotRun] 原生缓存登记缺失，不启动空的 bind 缓存\n'; exit 2
fi
repo_owner="$repo_root"
cache_owner="$cache_root"
case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
        repo_owner="$(cd "$repo_root" && pwd -W)"
        cache_owner="$(cygpath -m "$cache_root")" || exit 2
        repo_owner="$(printf '%s' "$repo_owner" | tr '[:upper:]' '[:lower:]')"
        cache_owner="$(printf '%s' "$cache_owner" | tr '[:upper:]' '[:lower:]')"
        repo_root_unix="$repo_owner"
        ;;
esac
case "$cache_owner/" in
    "$repo_owner/"*) printf '[NotRun] 验证缓存必须位于仓库之外\n'; exit 2 ;;
esac
mkdir -p "$cache_root" || exit 2
cache_marker="$cache_root/.fsq-claw-verification-cache-owner"
if [ -L "$cache_marker" ]; then
    printf '[NotRun] 验证缓存所有权标记不能是链接\n'; exit 2
fi
if [ -e "$cache_marker" ]; then
    if [ ! -f "$cache_marker" ] || ! printf 'fsq-claw-verification-cache-v1\n%s\n%s\n' "$repo_owner" "$cache_owner" | cmp -s - "$cache_marker"; then
        printf '[NotRun] 验证缓存所有权与仓库或路径不符\n'; exit 2
    fi
else
    if [ -n "$(ls -A "$cache_root")" ]; then
        printf '[NotRun] 验证缓存非空且无所有权标记\n'; exit 2
    fi
    (set -o noclobber; printf 'fsq-claw-verification-cache-v1\n%s\n%s\n' "$repo_owner" "$cache_owner" > "$cache_marker") || exit 2
fi
native_volume=""
volume_marker="$cache_root/.fsq-claw-verification-cache-volume"
if [ -e "$volume_marker" ] || [ -L "$volume_marker" ]; then
    if [ -L "$volume_marker" ] || [ ! -f "$volume_marker" ]; then
        printf '[NotRun] 原生缓存登记不能是链接或目录\n'; exit 2
    fi
    mapfile -t registration < "$volume_marker"
    if [ "${#registration[@]}" -ne 4 ] || [ "${registration[0]}" != fsq-claw-verification-volume-v1 ] ||
       [ "${registration[1]}" != "$repo_owner" ] || [ "${registration[2]}" != "$cache_owner" ] ||
       [[ ! "${registration[3]}" =~ ^[a-z0-9][a-z0-9_.-]{0,127}$ ]]; then
        printf '[NotRun] 原生缓存登记与仓库、路径或卷不符\n'; exit 2
    fi
    native_volume="${registration[3]}"
    for cache_part in cargo target; do
        if [ -e "$cache_root/$cache_part" ] || [ -L "$cache_root/$cache_part" ]; then
            printf '[NotRun] 原生缓存登记后仍有旧数据\n'; exit 2
        fi
    done
    volume_format='{{printf "%s\n%s\n%s\n%s\n" .Driver (index .Labels "io.fsq.claw.verify-cache.schema") (index .Labels "io.fsq.claw.verify-cache.repository") (index .Labels "io.fsq.claw.verify-cache.root")}}'
    volume_identity="$(docker volume inspect --format "$volume_format" "$native_volume" 2>/dev/null)" || {
        printf '[NotRun] 已登记的原生缓存卷不存在\n'; exit 2
    }
    if [ "$volume_identity" != "$(printf 'local\n1\n%s\n%s' "$repo_owner" "$cache_owner")" ]; then
        printf '[NotRun] 原生缓存卷所有权不符\n'; exit 2
    fi
fi
if [ -z "$native_volume" ]; then
for cache_part in cargo target; do
    if [ -L "$cache_root/$cache_part" ]; then printf '[NotRun] 验证缓存目录不能是链接\n'; exit 2; fi
    mkdir -p "$cache_root/$cache_part" || exit 2
done
container_target_dir="$cache_root/target"
container_target_marker="$container_target_dir/.fsq-claw-cargo-target-owner.json"
mkdir -p "$container_target_dir"
if [ ! -e "$container_target_marker" ] && [ -z "$(ls -A "$container_target_dir" 2>/dev/null)" ]; then
    if ! command -v git >/dev/null 2>&1 || ! command -v sha256sum >/dev/null 2>&1; then
        printf '[NotRun] git 或 sha256sum 不可用：无法播种容器 cargo-target 所有权标记，容器化门禁未执行\n'
        exit 2
    fi
    marker_head="$(git -C "$repo_root" rev-parse HEAD 2>/dev/null)" || {
        printf '[NotRun] 无法读取 git HEAD：无法播种容器 cargo-target 所有权标记，容器化门禁未执行\n'
        exit 2
    }
    marker_lock="$(sha256sum "$repo_root/Cargo.lock" 2>/dev/null | cut -d" " -f1)" || {
        printf '[NotRun] 无法哈希 Cargo.lock：无法播种容器 cargo-target 所有权标记，容器化门禁未执行\n'
        exit 2
    }
    case "$marker_head" in
        *[!0-9a-fA-F]* | "") printf '[NotRun] git HEAD 非十六进制提交哈希：%s\n' "$marker_head"; exit 2 ;;
    esac
    case "$marker_lock" in
        *[!0-9a-fA-F]* | "") printf '[NotRun] Cargo.lock 哈希非十六进制：%s\n' "$marker_lock"; exit 2 ;;
    esac
    # taskId 单源：与 quality-check.ps1 的 $script:CargoTargetTaskId 同一登记。
    marker_task="$(sed -n 's/^[[:space:]]*\$script:CargoTargetTaskId = "\(.*\)".*$/\1/p' "$script_dir/quality-check.ps1" | head -n 1)"
    if [ -z "$marker_task" ]; then
        printf '[NotRun] 无法从 scripts/quality-check.ps1 读取 cargo-target 任务单源常量：容器化门禁未执行\n'
        exit 2
    fi
    printf '{"createdUtc": "%s", "cargoLockSha256": "%s", "initialHead": "%s", "targetPath": "/target", "taskId": "%s", "repositoryRoot": "/repo", "schemaVersion": 1}\n' \
        "$(date -u +%Y-%m-%dT%H:%M:%S.0000000Z)" "$marker_lock" "$marker_head" "$marker_task" > "$container_target_marker"
fi
fi

# L0 与 L1 参数过滤对齐（scripts/quality-check.ps1 Invoke-ContainerizedQualityRun
# 同款契约）：宿主路径参数 -ReportDir/-LogDir/-CargoTargetDir 不进容器——容器内
# 按挂载契约使用托管根（/repo/.sisyphus/evidence、/repo/.tmp/quality、/target）；
# -Image 由本脚本消费为镜像引用（与 L1 的 -Image 同语义，覆盖 FSQ_CLAW_VERIFY_
# IMAGE 与单源常量），不透传。其余参数原样透传。
filtered_args=()
skip_next=0
skip_value_of=""
for arg in "$@"; do
    if [ "$skip_next" -eq 1 ]; then
        case "$skip_value_of" in
            -Image) image="$arg" ;;
        esac
        skip_next=0
        continue
    fi
    case "$arg" in
        -ReportDir | -LogDir | -CargoTargetDir | -Image)
            skip_next=1
            skip_value_of="$arg"
            continue
            ;;
        -ReportDir:* | -LogDir:* | -CargoTargetDir:*)
            continue
            ;;
        -Image:*)
            image="${arg#-Image:}"
            continue
            ;;
    esac
    filtered_args+=("$arg")
done

docker_args=(run --rm --network none -w /repo
    -v "$repo_root_unix:/repo:ro"
    -v "$repo_root_unix/.tmp:/repo/.tmp"
    -v "$repo_root_unix/.sisyphus/evidence:/repo/.sisyphus/evidence"
    -v "$repo_root_unix/.tmp/container-gui/node_modules:/repo/crates/claw-gui/node_modules"
    -v "$repo_root_unix/.tmp/container-gui/dist:/repo/crates/claw-gui/dist"
    -v "$repo_root_unix/.tmp/container-gui/gen:/repo/crates/claw-gui/src-tauri/gen"
    -e LANG=C.UTF-8 -e TZ=UTC
    -e CLAW_VERIFY=1 -e CLAW_VERIFY_IMAGE="$image"
    -e CLAW_VERIFY_CACHE_ROOT=/verify-cache -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target)
if [ -n "$native_volume" ]; then
    docker_args+=(--mount "type=volume,source=$native_volume,target=/verify-cache,readonly,volume-nocopy"
        --mount "type=volume,source=$native_volume,target=/cargo,volume-subpath=cargo,volume-nocopy"
        --mount "type=volume,source=$native_volume,target=/target,volume-subpath=target,volume-nocopy"
        -v "$cache_owner:/verify-cache-control:ro" -e CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control)
else
    docker_args+=(-v "$cache_owner:/verify-cache:ro" -v "$cache_owner/cargo:/cargo" -v "$cache_owner/target:/target")
fi

# 身份契约：Windows 宿主（含 Git Bash 调 Docker Desktop）省略 --user；
# 其余宿主以调用者身份进容器，HOME 指到容器内可写目录。
case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) ;;
    *)
        docker_args+=(--user "$(id -u):$(id -g)" -e HOME=/tmp)
        ;;
esac

# MSYS_NO_PATHCONV=1：Git Bash 会把 /repo 等容器内绝对路径改写成宿主 Windows
# 路径；该变量在真实 Linux 上只是无害的未使用环境变量，不引入新依赖。
MSYS_NO_PATHCONV=1 docker "${docker_args[@]}" "$image" \
    pwsh -NoProfile -File /repo/scripts/quality-check.ps1 \
    ${filtered_args[@]+"${filtered_args[@]}"}

run_exit=$?
if [ "$run_exit" -eq 0 ] || [ "$run_exit" -eq 1 ] || [ "$run_exit" -eq 2 ]; then
    exit "$run_exit"
fi
printf '[NotRun] docker run 自身失败（退出码 %s）：容器内门禁未产出判定，按执行能力缺失处理\n' "$run_exit"
exit 2
