#!/usr/bin/env bash
# ============================================================================
# test-deploy-bundle.sh —— deploy-bundle.sh 共享库布局回归用例
#
# 覆盖 2026-11-18 修复的缺陷（G0）：包内共享库必须落在 bin/claw 的 `ORIGIN` 相对
# RUNPATH 期望的目录（真实 linux-embedded 产物为 `ORIGIN@/../lib/claw），并且包在不设
# LD_LIBRARY_PATH 时可直接运行。修复前的实现把库摊平到 lib/，同时用 LD_LIBRARY_PATH
# 启动包内二进制，于是本地 PA$、上板 exit 127——本用例的断言 2/3/5 会红。
#
# 环境要求：aarch64 交叉 gcc、readelf，以及能执行 aarch64 ELF 的运行时
# （原生 aarch64 / qemu-aarch64 / binfmt_misc 任一）。没有执行能力时整体 SKIP：
# "包可运行"无法在不执行目标 ELF 的前提下证明，不降级成假通过。
#
# 退出码：0 = 全部断言通过 或 显式 SKIP；1 = 有断言失败；2 = 前置工具缺失。
# 汇总行格式与 test-health-probe.sh 一致，供 scripts/quality-native-gates.py --gate deploy-script-contracts 复用。
# ============================================================================
set -u
export LC_ALL=C

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
bundle="$repo_root/scripts/deploy/deploy-bundle.sh"
cc=${DEPLOY_BUNDLE_TEST_CC:-aarch64-linux-gnu-gcc}
readelf_bin=${DEPLOY_BUNDLE_TEST_READELF:-readelf}
qemu_opt=${DEPLOY_BUNDLE_TEST_QEMU:-}

for tool in "$cc" "$readelf_bin"; do
    command -v "$tool" >/dev/null 2>&1 || {
        printf 'SKIP deploy-bundle 布局用例：缺工具 %s\n' "$tool"
        exit 2
    }
done

scratch=$(mktemp -d "${TMPDIR:-/tmp}/deploy-bundle-test.XXXXXX")
trap 'rm -rf "$scratch"' EXIT

pass=0
fail=0
ok() { pass=$((pass + 1)); printf 'PASS %s\n' "$1"; }
no() { fail=$((fail + 1)); printf 'FAIL %s\n' "$1"; }

# ---- 目标架构执行能力探测 -----------------------------------------------------
runner=direct
if [ -n "$qemu_opt" ]; then
    runner="$qemu_opt"
elif command -v qemu-aarch64 >/dev/null 2>&1; then
    runner=$(command -v qemu-aarch64)
else
    case "$(uname -m)" in
        aarch64 | arm64) runner=direct ;;
        *)
            printf 'int main(void){return 0;}\n' > "$scratch/probe.c"
            if "$cc" -o "$scratch/probe" "$scratch/probe.c" >/dev/null 2>&1 &&
               "$scratch/probe" >/dev/null 2>&1; then
                runner=direct
            else
                runner=""
            fi
            ;;
    esac
fi
if [ -z "$runner" ]; then
    printf 'SKIP deploy-bundle 布局用例：无 aarch64 执行能力（原生/qemu/binfmt 均不可用）\n'
    exit 0
fi

qemu_args=()
cross_sysroot=/usr/aarch64-linux-gnu
if [ -n "${MICRODUCK_AARCH64_SDK:-}" ]; then
    cross_sysroot=$MICRODUCK_AARCH64_SDK/usr/aarch64-linux-gnu
fi
if [ "$runner" != direct ] && [ -e "$cross_sysroot/lib/ld-linux-aarch64.so.1" ]; then
    qemu_args=(-L "$cross_sysroot")
fi

# ---- 夹具：宿主 RUNPATH 与真实产物一致 ----------------------------------------
pkg="$scratch/pkg"
mkdir -p "$pkg/bin" "$pkg/lib/claw"
printf 'int marker(void){return 42;}\n' > "$scratch/lib.c"
"$cc" -shared -fPIC -Wl,-soname,libsqlite3.so.0 -o "$pkg/lib/claw/libsqlite3.so.0" "$scratch/lib.c" \
    || { no '夹具私有库编译'; printf '\n== 汇总：通过 %s / 失败 %s ==\n' "$pass" "$fail"; exit 1; }
ln -sf libsqlite3.so.0 "$pkg/lib/claw/libsqlite3.so"
printf '#include <stdio.h>\nextern int marker(void);\nint main(void){ printf("%%d\\n", marker()); return 0; }\n' > "$scratch/app.c"
"$cc" -o "$pkg/bin/claw" "$scratch/app.c" -L"$pkg/lib/claw" -lsqlite3 \
    -Wl,-rpath,'$ORIGIN/../lib/claw' \
    || { no '夹具宿主编译'; printf '\n== 汇总：通过 %s / 失败 %s ==\n' "$pass" "$fail"; exit 1; }
cp "$pkg/bin/claw" "$pkg/bin/claw-gateway"

# ---- 断言 1：打包成功 ---------------------------------------------------------
out="$scratch/out"
if [ "$runner" = direct ]; then
    bundle_rc=0
    bash "$bundle" --bin-dir "$pkg/bin" --lib-src "$pkg" --repo-root "$repo_root" \
        --out "$out" --sysroot "$cross_sysroot" >"$scratch/bundle.log" 2>&1 || bundle_rc=$?
else
    bundle_rc=0
    bash "$bundle" --bin-dir "$pkg/bin" --lib-src "$pkg" --repo-root "$repo_root" \
        --out "$out" --sysroot "$cross_sysroot" --qemu "$runner" >"$scratch/bundle.log" 2>&1 || bundle_rc=$?
fi
if [ "$bundle_rc" -eq 0 ]; then
    ok '打包退出 0（含启动检查）'
else
    no "打包失败（退出 $bundle_rc）"
    cat "$scratch/bundle.log"
fi

# ---- 断言 2/3/4：布局跟随 RUNPATH ---------------------------------------------
if [ -f "$out/lib/claw/libsqlite3.so.0" ]; then
    ok '私有库落在 RUNPATH 期望的 lib/claw/'
else
    no '私有库不在 lib/claw/（RUNPATH 布局失败）'
fi
if [ -e "$out/lib/libsqlite3.so.0" ]; then
    no '私有库被摊平到 lib/'
else
    ok '私有库未被摊平到 lib/'
fi
if [ -f "$out/MANIFEST-sha256.txt" ] && grep -q 'lib/claw/libsqlite3.so.0' "$out/MANIFEST-sha256.txt"; then
    ok 'MANIFEST 记录 lib/claw/libsqlite3.so.0'
else
    no 'MANIFEST 未记录 lib/claw/libsqlite3.so.0'
fi

# ---- 断言 5：不设 LD_LIBRARY_PATH 也能运行（上板真实条件）---------------------
if [ -x "$out/bin/claw" ]; then
    run_rc=0
    if [ "$runner" = direct ]; then
        output=$(env -u LD_LIBRARY_PATH "$out/bin/claw" 2>&1) || run_rc=$?
    else
        output=$(env -u LD_LIBRARY_PATH "$runner" "${qemu_args[@]+"${qemu_args[@]}"}" "$out/bin/claw" 2>&1) || run_rc=$?
    fi
    if [ "$run_rc" -eq 0 ] && [ "$output" = 42 ]; then
        ok '包内 claw 在不设 LD_LIBRARY_PATH 时运行成功'
    else
        no "包内 claw 运行失败（退出 $run_rc）：$output"
    fi
else
    no '包内缺少可执行 bin/claw'
fi

# ---- 断言 6：无 RUNPATH 的旧式产物仍落到 lib/ ---------------------------------
oldpkg="$scratch/oldpkg"
mkdir -p "$oldpkg/bin"
# 无 RUNPATH 的旧式产物：只 NEEDED glibc 家族。glibc 按目标机 ABI 提供、不打包
# （D15）；lib_subdir=lib 的回落布局由 claw-deploy-core 的 Rust 单测覆盖
# （assemble_without_runpath_falls_back_to_lib），这里验证打包不再携带 glibc。
printf 'int main(void){return 0;}\n' > "$scratch/plain.c"
"$cc" -o "$oldpkg/bin/claw" "$scratch/plain.c"
cp "$oldpkg/bin/claw" "$oldpkg/bin/claw-gateway"
oldout="$scratch/oldout"
old_rc=0
if [ "$runner" = direct ]; then
    bash "$bundle" --bin-dir "$oldpkg/bin" --repo-root "$repo_root" --out "$oldout" \
        --sysroot "$cross_sysroot" >"$scratch/old.log" 2>&1 || old_rc=$?
else
    bash "$bundle" --bin-dir "$oldpkg/bin" --repo-root "$repo_root" --out "$oldout" \
        --sysroot "$cross_sysroot" --qemu "$runner" >"$scratch/old.log" 2>&1 || old_rc=$?
fi
if [ "$old_rc" -eq 0 ] && [ ! -e "$oldout/lib/libc.so.6" ] && [ ! -e "$oldout/lib/claw/libc.so.6" ]; then
    ok '无 RUNPATH 产物打包成功且不携带 glibc（回落布局由 Rust 单测覆盖）'
else
    no "无 RUNPATH 产物打包/glibc 排除不符合预期：$(tail -n 1 "$scratch/old.log")"
fi

printf '\n== 汇总：通过 %s / 失败 %s ==\n' "$pass" "$fail"
[ "$fail" -eq 0 ] || exit 1
exit 0
