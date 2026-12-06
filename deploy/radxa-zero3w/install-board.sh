#!/usr/bin/env bash
# ============================================================================
# install-board.sh —— Radxa Zero 3W 板端安装（板卡专属布局，幂等、fail-closed）
#
# 默认是 dry-run：只打印将要做的事，不改任何文件。加 --apply 才执行，且必须 root。
#
# 刻意不做的事（避免越权副作用）：
#   - 不 enable / 不 start 服务（首次启动需要人工完成登记，见单元里的 restart-permit 注释）
#   - 不创建用户、不改 sshd、不写 /etc 下除 systemd 单元之外的任何文件
#   - 不覆盖已有的 config/config.toml（只投放 config.example.toml）
#   - 不自动重试失败步骤
#
# 退出码：0 = 成功（或 dry-run 计划打印完成）；1 = 校验或安装失败；64 = 用法错误。
# ============================================================================
set -u
export LC_ALL=C

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$script_dir/board.env"

bundle=
apply=0
data_root="$BOARD_DATA_ROOT"

usage() {
    printf '用法: %s --bundle <部署包目录> [--data-root <%s>] [--apply]\n' "$(basename "$0")" "$BOARD_DATA_ROOT"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --bundle) bundle="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --data-root) data_root="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --apply) apply=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf '未知参数: %s\n' "$1" >&2; usage; exit 64 ;;
    esac
done
[ -n "$bundle" ] || { usage; exit 64; }

fail() { printf 'FAIL %s\n' "$1" >&2; exit 1; }
note() { printf '  %s\n' "$1"; }

[ -d "$bundle" ] || fail "部署包目录不存在: $bundle"
[ -f "$bundle/MANIFEST-sha256.txt" ] || fail "部署包缺少 MANIFEST-sha256.txt"

printf '== 校验部署包清单 ==\n'
if ! (cd "$bundle" && sha256sum --check --strict MANIFEST-sha256.txt >/dev/null 2>&1); then
    fail "清单校验失败（包损坏或被改动），拒绝安装"
fi
note "MANIFEST 校验通过"

if [ "$apply" -eq 1 ] && [ "$(id -u)" -ne 0 ]; then
    fail "--apply 需要 root 权限"
fi

printf '== 安装计划 ==\n'
note "部署包: $bundle"
note "数据根: $data_root"
note "服务单元: $BOARD_SERVICE, $BOARD_SLICE"
note "运行用户: $BOARD_RUNTIME_USER（由 systemd 单元的 User= 指定，安装脚本不创建用户）"
for item in bin lib config docs; do
    [ -e "$bundle/$item" ] && note "将投放: $item/ → $data_root/$item/"
done

if [ "$apply" -ne 1 ]; then
    printf '\nDRY-RUN：未做任何改动。确认无误后加 --apply 执行。\n'
    exit 0
fi

printf '== 执行安装 ==\n'
install -d -m 0755 "$data_root"
for item in bin lib config docs; do
    [ -e "$bundle/$item" ] || continue
    cp -R "$bundle/$item" "$data_root/" || fail "投放 $item 失败"
    note "已投放 $item/"
done
# 只投放 config.example.toml，不覆盖现场 config.toml
if [ -f "$bundle/config/config.example.toml" ]; then
    install -d -m 0755 "$data_root/config"
    install -m 0644 "$bundle/config/config.example.toml" "$data_root/config/config.example.toml"
    note "已投放 config/config.example.toml（未触碰现场 config.toml）"
fi

for unit in "$BOARD_SERVICE" "$BOARD_SLICE"; do
    src="$script_dir/systemd/$unit"
    [ -f "$src" ] || fail "缺少单元文件: $src"
    install -m 0644 "$src" "/etc/systemd/system/$unit" || fail "安装 $unit 失败"
    note "已安装 /etc/systemd/system/$unit"
done
systemctl daemon-reload || fail "systemctl daemon-reload 失败"

printf '\n安装完成（服务未启用、未启动）。后续步骤需人工执行：\n'
printf '  1) 首次部署先完成登记：按 %s 中 ExecStartPre 注释执行一次 restart-permit\n' "$BOARD_SERVICE"
printf '  2) systemctl enable %s\n' "$BOARD_SERVICE"
printf '  3) systemctl start %s && systemctl status %s\n' "$BOARD_SERVICE" "$BOARD_SERVICE"
printf '  4) bash %s/../../scripts/deploy/health-probe.sh --json\n' "$script_dir"
exit 0
