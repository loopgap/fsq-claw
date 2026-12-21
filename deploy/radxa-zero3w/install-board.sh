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
default_board="$script_dir"
if [ -d "$script_dir/payload/board" ]; then
    default_board="$script_dir/payload/board"
fi
board_source="$default_board"
unit_dir="${BOARD_UNIT_DIR:-/etc/systemd/system}"

usage() {
    printf '用法: %s --bundle <部署包目录> [--board <板端脚本目录>] [--data-root <%s>] [--unit-dir <目录>] [--apply]\n' "$(basename "$0")" "$BOARD_DATA_ROOT"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --bundle) bundle="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --board) board_source="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --data-root) data_root="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --unit-dir) unit_dir="${2:-}"; shift 2 || { usage; exit 64; } ;;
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
[ -d "$board_source" ] || fail "板端脚本目录不存在: $board_source"
[ -f "$board_source/board.env" ] || fail "板端脚本目录缺少 board.env: $board_source"
[ -f "$board_source/install-board.sh" ] || fail "板端脚本目录缺少 install-board.sh: $board_source"
[ -f "$board_source/preflight-board.sh" ] || fail "板端脚本目录缺少 preflight-board.sh: $board_source"
[ -d "$board_source/systemd" ] || fail "板端脚本目录缺少 systemd/: $board_source"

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
note "板端脚本: $board_source"
note "数据根: $data_root"
note "服务单元目录: $unit_dir"
note "服务单元: $BOARD_SERVICE, $BOARD_SLICE"
note "运行用户: $BOARD_RUNTIME_USER（由 systemd 单元的 User= 指定，安装脚本不创建用户）"
for item in bin lib config docs; do
    [ -e "$bundle/$item" ] && note "将投放: $item/ → $data_root/$item/"
done
[ -d "$board_source" ] && note "将投放: board/ → $data_root/board/（含板端脚本、单元副本和 README）"

if [ "$apply" -ne 1 ]; then
    printf '\nDRY-RUN：未做任何改动。确认无误后加 --apply 执行。\n'
    exit 0
fi

printf '== 执行安装 ==\n'
install -d -m 0755 "$data_root"
for item in config docs; do
    [ -e "$bundle/$item" ] || continue
    cp -R "$bundle/$item" "$data_root/" || fail "投放 $item 失败"
    note "已投放 $item/"
done
# 运行中的 claw/claw-gateway/robotd 正映射 bin/ 与 lib/claw 的 inode，
# 直接 cp 覆盖会 ETXTBSY。先写同目录临时文件，再用 rename 原子替换；
# 已运行的进程继续持有旧 inode，新进程拿到新文件。
for item in bin lib; do
    [ -e "$bundle/$item" ] || continue
    while IFS= read -r -d '' src; do
        rel="${src#"$bundle/$item"/}"
        dest="$data_root/$item/$rel"
        install -d -m 0755 "$(dirname "$dest")"
        tmp="$dest.fsq-new.$"
        cp "$src" "$tmp" || { rm -f "$tmp"; fail "准备 $item/$rel 失败"; }
        chmod 0755 "$tmp"
        mv -f "$tmp" "$dest" || { rm -f "$tmp"; fail "替换 $item/$rel 失败"; }
    done < <(find "$bundle/$item" -type f -print0)
    note "已原子替换 $item/"
done
# 板端脚本必须随安装根一起落地，否则 SSH 上只有 bundle，没有 preflight/health/单元副本。
install -d -m 0755 "$data_root/board"
cp -R "$board_source/." "$data_root/board/" || fail "投放 board 失败"
find "$data_root/board" -type f -name '*.sh' -exec chmod 0755 {} + 2>/dev/null || true
note "已投放 board/"
# 只投放 config.example.toml，不覆盖现场 config.toml
if [ -f "$bundle/config/config.example.toml" ]; then
    install -d -m 0755 "$data_root/config"
    install -m 0644 "$bundle/config/config.example.toml" "$data_root/config/config.example.toml"
    note "已投放 config/config.example.toml（未触碰现场 config.toml）"
fi

for unit in "$BOARD_SERVICE" "$BOARD_SLICE"; do
    src="$board_source/systemd/$unit"
    [ -f "$src" ] || fail "缺少单元文件: $src"
    install -m 0644 "$src" "$unit_dir/$unit" || fail "安装 $unit 失败"
    note "已安装 $unit_dir/$unit"
done
if [ "$unit_dir" = /etc/systemd/system ]; then
    systemctl daemon-reload || fail "systemctl daemon-reload 失败"
else
    note "单元目录非 /etc/systemd/system，跳过 daemon-reload（测试模式）"
fi

# 安装根是 canonical bundle + board 的合并视图；清单必须重新生成，不能沿用
# bundle/MANIFEST-sha256.txt（它只覆盖 7 个包文件，会把 board 留在清单之外）。
printf '== 刷新安装根清单 ==\n'
tmp_manifest=$(mktemp "${TMPDIR:-/tmp}/fsq-manifest.XXXXXX") || fail "无法创建临时清单"
trap 'rm -f "$tmp_manifest"' EXIT HUP INT TERM
(
    cd "$data_root" || exit 1
    count=$(find . -type f ! -name FILE-COUNT.txt ! -name MANIFEST-sha256.txt | wc -l)
    printf '%s\n' "$count" > FILE-COUNT.txt
    sha256sum FILE-COUNT.txt > "$tmp_manifest"
    find . -type f ! -name FILE-COUNT.txt ! -name MANIFEST-sha256.txt -printf '%P\0' \
        | LC_ALL=C sort -z | xargs -0 sha256sum >> "$tmp_manifest"
) || fail "生成安装根清单失败"
mv "$tmp_manifest" "$data_root/MANIFEST-sha256.txt" || fail "替换安装根清单失败"
trap - EXIT HUP INT TERM
chmod 0644 "$data_root/FILE-COUNT.txt" "$data_root/MANIFEST-sha256.txt"
( cd "$data_root" && sha256sum --check --strict MANIFEST-sha256.txt >/dev/null ) || fail "安装根清单自校验失败"
note "已刷新 FILE-COUNT.txt=$(cat "$data_root/FILE-COUNT.txt")，MANIFEST=$(wc -l < "$data_root/MANIFEST-sha256.txt") 行"

printf '\n安装完成（服务未启用、未启动）。后续步骤需人工执行：\n'
printf '  1) 首次部署先完成登记：按 %s 中 ExecStartPre 注释执行一次 restart-permit\n' "$BOARD_SERVICE"
printf '  2) systemctl enable %s\n' "$BOARD_SERVICE"
printf '  3) systemctl start %s && systemctl status %s\n' "$BOARD_SERVICE" "$BOARD_SERVICE"
printf '  4) bash %s/board/health-probe.sh --json\n' "$data_root"
exit 0
