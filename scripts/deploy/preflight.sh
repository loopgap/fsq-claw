#!/usr/bin/env bash
# ============================================================================
# preflight.sh —— 部署机预检（通用层：任意 aarch64 原生 Linux）
#
# 本脚本只做与机型无关的检查。板卡专属判据（SoC/device-tree 型号、内存档位、镜像 glibc
# 下限、单元调参）放在 deploy/<board-id>/，由那边的 preflight-board.sh 先调用本脚本、
# 再追加板卡判据。通用层不认知任何具体板卡型号。
#
# 检查点（每个独立判定：任一 FAIL 不中断其余检查点，全部跑完后统一汇总）：
#   arch_aarch64          架构必须是 aarch64（uname -m）
#   cgroup_v2_controllers /sys/fs/cgroup/cgroup.controllers 存在且含 memory 与 cpu 控制器
#   disk_free_watermark   数据分区空闲 ≥ 512 MiB
#   runtime_commands      必需运行时 bash 与 sha256sum 可用
#
# 附加 advisory（ADV，不计入退出码）：
#   python3 可用性 —— health-probe.sh 的 agent_socket_observe 与 storage_ledger 探测点
#   需要 python3 做 Unix socket JSON-RPC 往返与台账解析；缺失时这两个探测点会如实
#   上报"不可用"。advisory 只提示，不改变预检判定。
#
# 退出码：0 = 全部检查点 PASS；1 = 存在 FAIL。
#
# 参数（环境变量可覆盖，缺省值与出处口径）：
#   PREFLIGHT_DATA_PARTITION   数据分区路径，缺省 /
#                              （磁盘水位检查对象；部署数据若放独立分区须显式传入）
#   PREFLIGHT_MIN_FREE_MIB     空闲水位，缺省 512（MiB）
#                              出处：本部署任务书预检口径"数据分区空闲 ≥512MiB"。
#
# 平台依据：aarch64 原生 Linux 应提供 cgroup v2 统一层（/sys/fs/cgroup/cgroup.controllers）。
#   具体机型的镜像事实（SoC、内存档位、glibc 下限）见 deploy/<board-id>/board.env，
#   具体机型的平台事实由 deploy/<board-id>/materials/ 与对应 spec 承载。
# ============================================================================
set -u

PREFLIGHT_DATA_PARTITION="${PREFLIGHT_DATA_PARTITION:-/}"
PREFLIGHT_MIN_FREE_MIB="${PREFLIGHT_MIN_FREE_MIB:-512}"
CGROUP_CONTROLLERS="/sys/fs/cgroup/cgroup.controllers"
CGROUP_REQUIRED="memory cpu"

FAIL_COUNT=0

pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; FAIL_COUNT=$((FAIL_COUNT + 1)); }

# ---- 检查点 1：架构 aarch64 ------------------------------------------------
check_arch() {
    local arch
    arch="$(uname -m 2>/dev/null)" || arch="<uname 执行失败>"
    if [ "$arch" = "aarch64" ]; then
        pass "arch_aarch64" "uname -m = $arch"
    else
        fail "arch_aarch64" "uname -m = $arch，期望 aarch64（部署目标是 aarch64 原生 Linux；Windows/x86 宿主上必然 FAIL）"
    fi
}

# ---- 检查点 2：cgroup v2 控制器 -------------------------------------------
# /sys/fs/cgroup/cgroup.controllers 是 cgroup v2 统一层的控制器清单文件；
# 逐词精确匹配（grep -x），避免 "cpu" 误匹配 "cpuset" 的子串陷阱。
check_cgroup_v2() {
    if [ ! -f "$CGROUP_CONTROLLERS" ]; then
        fail "cgroup_v2_controllers" "$CGROUP_CONTROLLERS 不存在（可能挂载为 cgroup v1 或未挂载；实机原生 Debian/Ubuntu 应有 cgroup v2 统一层）"
        return
    fi
    local missing="" tok controllers
    controllers="$(cat "$CGROUP_CONTROLLERS" 2>/dev/null)" || controllers=""
    if [ -z "$controllers" ]; then
        fail "cgroup_v2_controllers" "控制器清单文件存在但不可读"
        return
    fi
    for tok in $CGROUP_REQUIRED; do
        if ! printf '%s\n' $controllers | grep -qx "$tok"; then
            missing="$missing $tok"
        fi
    done
    if [ -z "$missing" ]; then
        pass "cgroup_v2_controllers" "控制器清单：$controllers"
    else
        fail "cgroup_v2_controllers" "缺控制器:$missing（实际清单：$controllers）"
    fi
}

# ---- 检查点 3：磁盘水位 ----------------------------------------------------
# df -Pm：POSIX 可移植格式 + MiB 单位，第 4 列为"可用"容量。
check_disk_free() {
    local free_mib
    if [ ! -e "$PREFLIGHT_DATA_PARTITION" ]; then
        fail "disk_free_watermark" "数据分区路径不存在: $PREFLIGHT_DATA_PARTITION"
        return
    fi
    free_mib="$(df -Pm -- "$PREFLIGHT_DATA_PARTITION" 2>/dev/null | awk 'NR==2 {print $4}')"
    case "$free_mib" in
        '' | *[!0-9]*)
            fail "disk_free_watermark" "df 输出不可解析（分区: $PREFLIGHT_DATA_PARTITION，得到: '${free_mib:-空}'）"
            return
            ;;
    esac
    if [ "$free_mib" -ge "$PREFLIGHT_MIN_FREE_MIB" ]; then
        pass "disk_free_watermark" "$PREFLIGHT_DATA_PARTITION 空闲 ${free_mib}MiB ≥ ${PREFLIGHT_MIN_FREE_MIB}MiB"
    else
        fail "disk_free_watermark" "$PREFLIGHT_DATA_PARTITION 空闲 ${free_mib}MiB < ${PREFLIGHT_MIN_FREE_MIB}MiB"
    fi
}

# ---- 检查点 4：必需运行时 --------------------------------------------------
check_runtime() {
    local bash_path sha_path
    bash_path="$(command -v bash 2>/dev/null || true)"
    sha_path="$(command -v sha256sum 2>/dev/null || true)"
    if [ -n "$bash_path" ] && [ -n "$sha_path" ]; then
        pass "runtime_commands" "bash=$bash_path sha256sum=$sha_path"
    else
        fail "runtime_commands" "缺运行时：$([ -z "$bash_path" ] && printf 'bash ')$([ -z "$sha_path" ] && printf 'sha256sum')"
    fi
}

# ---- advisory：python3（不计入退出码）--------------------------------------
report_python3_advisory() {
    if command -v python3 >/dev/null 2>&1; then
        printf 'ADV  python3: %s（agent_socket_observe / storage_ledger 探测点可用）\n' "$(command -v python3)"
    else
        printf 'ADV  python3: 缺失（agent_socket_observe 与 storage_ledger 探测点将如实上报不可用；本 advisory 不影响预检退出码）\n'
    fi
}

# ---- 主流程：四个检查点独立执行，互不短路 ------------------------------------
printf '== 部署机预检（通用层：aarch64 原生 Linux；板卡判据见 deploy/<board-id>/preflight-board.sh）==\n'
printf '数据分区: %s    水位: ≥%sMiB\n\n' "$PREFLIGHT_DATA_PARTITION" "$PREFLIGHT_MIN_FREE_MIB"

check_arch
check_cgroup_v2
check_disk_free
check_runtime
report_python3_advisory

printf '\n== 预检汇总 ==\n'
if [ "$FAIL_COUNT" -gt 0 ]; then
    printf '结果: FAIL（%d 个检查点未过）\n' "$FAIL_COUNT"
    exit 1
fi
printf '结果: PASS（4 个检查点全部通过）\n'
exit 0
