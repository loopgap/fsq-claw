#!/usr/bin/env bash
# ============================================================================
# preflight-board.sh —— Radxa Zero 3W 板卡前置检查
#
# 分层：通用 aarch64 检查由 scripts/deploy/preflight.sh 负责（架构、cgroup v2、
# 磁盘水位、运行时命令）；本脚本**只加板卡专属判据**，并复用同一 PASS/FAIL/ADV
# 输出与退出语义，避免两套事实源：
#   board_model              device-tree model 含 "Radxa Zero 3W"，或 compatible 含 radxa,zero3w
#   board_glibc              glibc >= 2.30（产物符号上限，见 board.env）
#   board_cgroup_controllers 控制器含 board.env 要求的集合（memory cpu）
#   board_ram_tier           内存档位必须是官方档位之一；1 GiB 档允许向下 128 MiB 保留容差；低于 4 GiB 对"同机全载"
#                            拓扑给 ADV 警告（预判，不是判定）
#
# 退出码：0 = 通用与板卡检查全部 PASS；1 = 存在 FAIL；2 = 找不到通用 preflight。
# ============================================================================
set -u
export LC_ALL=C

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
board_env="$script_dir/board.env"

[ -f "$board_env" ] || { printf 'FAIL board_env: 缺少 %s\n' "$board_env"; exit 1; }
# shellcheck source=board.env
. "$board_env"

# 通用 preflight.sh 的位置：板上是 payload/board/ 自带（同目录），仓库内是 scripts/deploy/。
# 也允许用 BOARD_GENERIC_PREFLIGHT 显式指定，避免任何"猜路径"。
generic="${BOARD_GENERIC_PREFLIGHT:-}"
tried=
if [ -z "$generic" ]; then
    for candidate in "$script_dir/preflight.sh" "$script_dir/../../scripts/deploy/preflight.sh"; do
        tried="$tried $candidate"
        if [ -f "$candidate" ]; then generic="$candidate"; break; fi
    done
fi

FAIL_COUNT=0
pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAIL_COUNT=$((FAIL_COUNT + 1)); }
adv() { printf 'ADV  %s: %s\n' "$1" "$2"; }

printf '== Radxa Zero 3W 板卡前置检查（%s）==\n' "$BOARD_SOC"
printf -- '-- 通用 aarch64 检查（preflight.sh）--\n'
if [ -z "$generic" ]; then
    printf 'FAIL generic_preflight: 找不到通用 preflight.sh\n'
    printf '     已尝试: %s\n' "$tried"
    printf '     修复: 把 scripts/deploy/preflight.sh 放在本脚本同目录（payload/board/ 已自带），\n'
    printf '           或设 BOARD_GENERIC_PREFLIGHT=<路径>\n'
    exit 2
fi
printf '     使用: %s\n' "$generic"
PREFLIGHT_MIN_FREE_MIB="${PREFLIGHT_MIN_FREE_MIB:-$BOARD_MIN_FREE_MIB}" \
    bash "$generic"
generic_rc=$?
[ "$generic_rc" -eq 0 ] || FAIL_COUNT=$((FAIL_COUNT + 1))

printf -- '-- 板卡专属检查 --\n'

# ---- device-tree model --------------------------------------------------------
model_file=
for candidate in /proc/device-tree/model /sys/firmware/devicetree/base/model; do
    if [ -r "$candidate" ]; then model_file=$candidate; break; fi
done
if [ -z "$model_file" ]; then
    fail board_model "读不到 device-tree model（非 Radxa 板或容器内；本检查只在实机上有意义）"
else
    model=$(tr -d '\000' < "$model_file")
    model_ok=0
    case "$model" in
        *"$BOARD_MODEL_HINT"*) model_ok=1 ;;
    esac
    if [ "$model_ok" -eq 0 ] && [ -n "${BOARD_MODEL_COMPATIBLE_HINT:-}" ]; then
        for candidate in /proc/device-tree/compatible /sys/firmware/devicetree/base/compatible; do
            if [ -r "$candidate" ]; then
                compatible=$(tr -d '\000' < "$candidate")
                case "$compatible" in
                    *"$BOARD_MODEL_COMPATIBLE_HINT"*) model_ok=1 ;;
                esac
                break
            fi
        done
    fi
    if [ "$model_ok" -eq 1 ]; then
        pass board_model "$model"
    else
        fail board_model "model='$model'，期望含 '$BOARD_MODEL_HINT'，或 compatible 含 '${BOARD_MODEL_COMPATIBLE_HINT:-}'"
    fi
fi

# ---- glibc 版本 ---------------------------------------------------------------
ver=
if command -v getconf >/dev/null 2>&1; then
    glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null) || glibc=
    [ -n "$glibc" ] && ver=$(printf '%s\n' "$glibc" | awk '{print $NF}')
fi
if [ -z "$ver" ] && command -v ldd >/dev/null 2>&1; then
    ver=$(ldd --version 2>/dev/null | head -n 1 | awk '{print $NF}')
fi
if [ -z "$ver" ]; then
    fail board_glibc "无法读取 glibc 版本（缺 getconf/ldd）"
elif [ "$(printf '%s\n%s\n' "$BOARD_MIN_GLIBC" "$ver" | sort -V | head -n 1)" = "$BOARD_MIN_GLIBC" ]; then
    pass board_glibc "glibc $ver >= $BOARD_MIN_GLIBC"
else
    fail board_glibc "glibc $ver < $BOARD_MIN_GLIBC（产物符号上限，启动会缺符号）"
fi

# ---- cgroup 控制器集合 ---------------------------------------------------------
if [ -r /sys/fs/cgroup/cgroup.controllers ]; then
    missing=
    for ctrl in $BOARD_CGROUP_REQUIRED; do
        grep -qw "$ctrl" /sys/fs/cgroup/cgroup.controllers || missing="$missing $ctrl"
    done
    if [ -z "$missing" ]; then
        pass board_cgroup_controllers "$BOARD_CGROUP_REQUIRED 齐备"
    else
        fail board_cgroup_controllers "缺少控制器:$missing"
    fi
else
    fail board_cgroup_controllers "/sys/fs/cgroup/cgroup.controllers 不可读"
fi

# ---- 内存档位 ------------------------------------------------------------------
ram_mib=$(awk '/^MemTotal:/ {printf "%d", $2 / 1024}' /proc/meminfo 2>/dev/null)
if [ -z "$ram_mib" ]; then
    fail board_ram_tier "读不到 /proc/meminfo"
else
    case " $BOARD_RAM_TIERS_MIB " in
        *" $ram_mib "*) pass board_ram_tier "$ram_mib MiB（官方档位）" ;;
        *)
            tier_match=0
            for tier in $BOARD_RAM_TIERS_MIB; do
                lower=$((tier - ${BOARD_RAM_TIER_TOLERANCE_MIB:-128}))
                if [ "$ram_mib" -ge "$lower" ] && [ "$ram_mib" -le "$tier" ]; then
                    pass board_ram_tier "$ram_mib MiB（≈${tier} MiB 档位，含 ${BOARD_RAM_TIER_TOLERANCE_MIB:-128} MiB 保留容差）"
                    tier_match=1
                    break
                fi
            done
            if [ "$tier_match" -eq 0 ]; then
                if [ "$ram_mib" -ge "$BOARD_MIN_RAM_MIB" ]; then
                    adv board_ram_tier "$ram_mib MiB 不在官方档位表（$BOARD_RAM_TIERS_MIB）内，但高于下限"
                else
                    fail board_ram_tier "$ram_mib MiB < 下限 $BOARD_MIN_RAM_MIB MiB"
                fi
            fi
            ;;
    esac
    if [ "$ram_mib" -lt "$BOARD_SINGLE_HOST_MIN_RAM_MIB" ]; then
        adv board_topology "内存 $ram_mib MiB < $BOARD_SINGLE_HOST_MIN_RAM_MIB MiB：'同机全载'拓扑预判不可行（预判须实机实测，见前置文档第 3 节）"
    fi
fi

printf '\n== 板卡预检汇总 ==\n'
if [ "$FAIL_COUNT" -gt 0 ]; then
    printf '结果: FAIL（%s 项未过）\n' "$FAIL_COUNT"
    exit 1
fi
printf '结果: PASS\n'
exit 0
