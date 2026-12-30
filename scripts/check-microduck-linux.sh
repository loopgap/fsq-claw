#!/bin/sh
set -eu
export LC_ALL=C

cd "$(dirname "$0")/.."
usage() {
    echo 'Usage: check-microduck-linux.sh [--microduck] [--profile release|embedded-release] [x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu]' >&2
    exit 2
}

feature=linux-embedded
if [ "${1:-}" = --microduck ]; then
    feature=microduck
    shift
fi
profile=embedded-release
if [ "${1:-}" = --profile ]; then
    case "${2:-}" in
        release|embedded-release) profile=$2; shift 2 ;;
        *) usage ;;
    esac
fi
case "$#:$*" in
    0:) targets='x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu' ;;
    1:x86_64-unknown-linux-gnu|1:aarch64-unknown-linux-gnu) targets=$1 ;;
    *) usage ;;
esac

output=${MICRODUCK_BUILD_DIR:-"$PWD/.tmp/microduck-linux-build"}
mkdir -p "$output"
output=$(cd "$output" && pwd)
# Mainline CI mounts matching target libraries. Standalone deployments use the SDK pin.
export RUSTUP_TOOLCHAIN="${MICRODUCK_CI_TOOLCHAIN:-1.99.1}"
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$output/target"}
case "$CARGO_TARGET_DIR" in /*) ;; *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;; esac
export CARGO_TARGET_DIR
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}

# Keep build inputs shared and each profile's packages and reports separate.
if [ "$feature" = microduck ]; then
    output="$output/microduck"
fi
if [ "$profile" = release ]; then
    output="$output/release"
fi
mkdir -p "$CARGO_TARGET_DIR" "$output"
exec 9> "$CARGO_TARGET_DIR/.microduck-build.lock"
flock -n 9 || { echo 'Microduck build cache is already in use' >&2; exit 2; }
# Independent Cargo caches can publish into the same package directory.
exec 8< "$output"
flock -n 8 || { echo 'Microduck package output is already in use' >&2; exit 2; }

# A failed rebuild must not leave the previous package certified.
for target in $targets; do
    rm -f -- "$output/$target/artifact-manifest.json"
done
clean_head() {
    [ -e .git ] && changes=$(git --no-optional-locks status --porcelain --untracked-files=normal) &&
        [ -z "$changes" ] && git rev-parse --verify HEAD
}
build_head=$(clean_head || :)

arm_qemu=${MICRODUCK_AARCH64_QEMU:-qemu-aarch64}
arm_qemu_prefix=/usr/aarch64-linux-gnu
arm_compiler=aarch64-linux-gnu-gcc
arm_ar=aarch64-linux-gnu-ar
host_compiler=${MICRODUCK_X86_64_CC:-gcc}
host_ar=${MICRODUCK_X86_64_AR:-ar}
host_loader=${MICRODUCK_X86_64_LOADER:-}
if [ -n "$host_loader" ]; then
    [ -n "${MICRODUCK_DEPLOY_SDK:-}" ] && [ -x "$host_compiler" ] && [ -x "$host_ar" ] && [ -x "$host_loader" ] || {
        echo 'Private x86_64 deployment SDK is unavailable' >&2; exit 2;
    }
fi
private_tool_dir=
case " $targets " in
    *' aarch64-unknown-linux-gnu '*)
        if [ -n "${MICRODUCK_AARCH64_SDK:-}" ] || [ -n "${MICRODUCK_AARCH64_RUST_SYSROOT:-}" ]; then
            [ -n "${MICRODUCK_AARCH64_SDK:-}" ] && [ -n "${MICRODUCK_AARCH64_RUST_SYSROOT:-}" ] || {
                echo 'Set both MICRODUCK_AARCH64_SDK and MICRODUCK_AARCH64_RUST_SYSROOT' >&2; exit 2;
            }
            case "$MICRODUCK_AARCH64_SDK" in /*) ;; *) echo 'Private SDK must be an absolute path' >&2; exit 2 ;; esac
            case "$MICRODUCK_AARCH64_RUST_SYSROOT" in /*) ;; *) echo 'Rust sysroot must be an absolute path' >&2; exit 2 ;; esac
            if [ "${CARGO_ENCODED_RUSTFLAGS+x}" = x ]; then
                separator=$(printf '\037')
                case "$MICRODUCK_AARCH64_RUST_SYSROOT" in
                    *"$separator"*) echo 'Rust sysroot contains a flag separator' >&2; exit 2 ;;
                esac
            else
                case "$MICRODUCK_AARCH64_RUST_SYSROOT" in
                    *[[:space:]]*) echo 'Rust sysroot with whitespace requires CARGO_ENCODED_RUSTFLAGS' >&2; exit 2 ;;
                esac
            fi
            [ -x "$MICRODUCK_AARCH64_SDK/usr/bin/aarch64-linux-gnu-gcc-10" ] && \
            [ -x "$MICRODUCK_AARCH64_SDK/usr/bin/aarch64-linux-gnu-ar" ] && \
            [ -d "$MICRODUCK_AARCH64_SDK/usr/lib/gcc-cross/aarch64-linux-gnu/10/include" ] && \
            [ -d "$MICRODUCK_AARCH64_SDK/usr/aarch64-linux-gnu/include" ] && \
            [ -r "$MICRODUCK_AARCH64_SDK/usr/aarch64-linux-gnu/lib/libc.so.6" ] && \
            [ -d "$MICRODUCK_AARCH64_RUST_SYSROOT/lib/rustlib/aarch64-unknown-linux-gnu/lib" ] || {
                echo 'Private AArch64 SDK or Rust target libraries are unavailable' >&2; exit 2;
            }
            export MICRODUCK_AARCH64_SDK
            # The pinned image already has fixed entrypoints with these SDK flags.
            if [ "${MICRODUCK_DEPLOY_SDK:-}" = "$MICRODUCK_AARCH64_SDK" ] && \
                command -v fsq-deploy-aarch64-cc >/dev/null 2>&1 && \
                command -v fsq-deploy-aarch64-ar >/dev/null 2>&1; then
                arm_compiler=$(command -v fsq-deploy-aarch64-cc)
                arm_ar=$(command -v fsq-deploy-aarch64-ar)
            else
                private_tool_dir=$(mktemp -d "$output/.aarch64-toolchain.XXXXXXXX")
                trap 'rm -f -- "$private_tool_dir/cc" "$private_tool_dir/ar"; rmdir -- "$private_tool_dir"' EXIT
                cat > "$private_tool_dir/cc" <<'EOF'
#!/bin/sh
set -eu
sdk=$MICRODUCK_AARCH64_SDK
target=$sdk/usr/aarch64-linux-gnu
gcclib=$sdk/usr/lib/gcc-cross/aarch64-linux-gnu/10
export LD_LIBRARY_PATH="$sdk/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$sdk/usr/bin/aarch64-linux-gnu-gcc-10" --sysroot="$sdk" -B"$gcclib/" -B"$target/bin/" -B"$target/lib/" \
    -nostdinc -isystem "$gcclib/include" -isystem "$target/include" -L"$target/lib" "$@"
EOF
                cat > "$private_tool_dir/ar" <<'EOF'
#!/bin/sh
set -eu
sdk=$MICRODUCK_AARCH64_SDK
export LD_LIBRARY_PATH="$sdk/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$sdk/usr/bin/aarch64-linux-gnu-ar" "$@"
EOF
                chmod 700 "$private_tool_dir/cc" "$private_tool_dir/ar"
                arm_compiler=$private_tool_dir/cc
                arm_ar=$private_tool_dir/ar
            fi
            arm_qemu_prefix=$MICRODUCK_AARCH64_SDK/usr/aarch64-linux-gnu
            printf 'AArch64 SDK: %s\nAArch64 Rust sysroot: %s\nAArch64 QEMU root: %s\nAArch64 compiler: %s\nAArch64 archiver: %s\n' \
                "$MICRODUCK_AARCH64_SDK" "$MICRODUCK_AARCH64_RUST_SYSROOT" "$arm_qemu_prefix" "$arm_compiler" "$arm_ar"
        fi
        ;;
esac

rustc --version
cargo --version
sha256sum Cargo.lock

check_elf() {
    elf=$1
    machine=$2
    readelf -h "$elf" | grep -F 'Machine:' | grep -F "$machine"
    version=$(readelf --version-info "$elf" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | sort -Vu | tail -n 1 | cut -d_ -f2)
    [ -n "$version" ] && [ "$(printf '%s\n' 2.31 "$version" | sort -V | tail -n 1)" = 2.31 ] || {
        echo "Unsupported glibc requirement: $version" >&2; exit 1;
    }
    echo "Highest GLIBC requirement: $version"
    stat -c '%s bytes' "$elf"
    sha256sum "$elf"
    readelf -d "$elf" | grep NEEDED
}

run_clean() {
    if [ "$target" = aarch64-unknown-linux-gnu ]; then
        env -i PATH=/usr/bin:/bin LC_ALL=C "$arm_qemu" -L "$arm_qemu_prefix" "$@"
    else
        if [ -n "$host_loader" ]; then
            env -i PATH=/usr/bin:/bin LC_ALL=C "$host_loader" \
                --library-path "$MICRODUCK_DEPLOY_SDK/lib/x86_64-linux-gnu:$MICRODUCK_DEPLOY_SDK/usr/lib/x86_64-linux-gnu" "$@"
        else
            env -i PATH=/usr/bin:/bin LC_ALL=C "$@"
        fi
    fi
}

for target in $targets; do
    cargo fetch --locked --target "$target"
done

sqlite_sys=0.39.1
archive=
for candidate in "${CARGO_HOME:-$HOME/.cargo}"/registry/cache/*/libsqlite3-sys-"$sqlite_sys".crate; do
    if [ -f "$candidate" ]; then
        [ -z "$archive" ] || { echo 'Multiple locked SQLite archives found' >&2; exit 1; }
        archive=$candidate
    fi
done
[ -n "$archive" ] || { echo 'Locked SQLite archive not found' >&2; exit 1; }
checksum=$(awk -v version="\"$sqlite_sys\"" '
    /^name = "libsqlite3-sys"$/ { found = 1; next }
    found && /^version = / { if ($3 != version) exit 1; next }
    found && /^checksum = / { gsub(/"/, "", $3); print $3; exit }
    /^\[\[package\]\]$/ { found = 0 }
' Cargo.lock)
[ -n "$checksum" ] || { echo 'Locked SQLite checksum not found' >&2; exit 1; }
printf '%s  %s\n' "$checksum" "$archive" | sha256sum -c -
sqlite_cache="$CARGO_TARGET_DIR/microduck-sqlite/$checksum"
mkdir -p "$sqlite_cache"
tar -xzf "$archive" -C "$sqlite_cache" --strip-components=1 \
    "libsqlite3-sys-$sqlite_sys/sqlite3/sqlite3.c" "libsqlite3-sys-$sqlite_sys/sqlite3/sqlite3.h"
sqlite_src="$sqlite_cache/sqlite3"
grep -Eq '^#define SQLITE_VERSION +"3\.54\.1"' "$sqlite_src/sqlite3.h"

for target in $targets; do
    case "$target" in
        x86_64-unknown-linux-gnu) compiler=$host_compiler; machine='Advanced Micro Devices X86-64' ;;
        aarch64-unknown-linux-gnu) compiler=$arm_compiler; machine=AArch64 ;;
    esac
    package="$output/$target"
    binaries="$CARGO_TARGET_DIR/$target/$profile"
    printf 'Building %s (%s, %s) in %s\n' "$feature" "$profile" "$target" "$package"
    sqlite_lib="$sqlite_cache/$target"
    mkdir -p "$package/bin" "$package/lib/claw" "$sqlite_lib"
    cargo tree --locked -p claw --target "$target" --no-default-features \
        --features "$feature" > "$output/tree-$target.txt"
    cargo tree --locked -p claw --target "$target" --no-default-features \
        --features "$feature" -e features -i "libsqlite3-sys@$sqlite_sys" > "$output/sqlite-features-$target.txt"
    grep -F 'libsqlite3-sys feature "unlock_notify"' "$output/sqlite-features-$target.txt"
    if grep -Eq 'libsqlite3-sys feature "(preupdate_hook|session|sqlcipher|bundled-sqlcipher|with-asan|loadable_extension)"' "$output/sqlite-features-$target.txt"; then
        echo 'Review SQLite compilation flags for the enabled features' >&2; exit 1
    fi

    # Match the flags used by the locked libsqlite3-sys bundled build.
    "$compiler" -Os -fPIC -shared -Wl,-soname,libsqlite3.so.0 \
        -DSQLITE_CORE -DSQLITE_DEFAULT_FOREIGN_KEYS=1 -DSQLITE_ENABLE_API_ARMOR \
        -DSQLITE_ENABLE_COLUMN_METADATA -DSQLITE_ENABLE_DBSTAT_VTAB \
        -DSQLITE_ENABLE_FTS3 -DSQLITE_ENABLE_FTS3_PARENTHESIS -DSQLITE_ENABLE_FTS5 \
        -DSQLITE_ENABLE_JSON1 -DSQLITE_ENABLE_LOAD_EXTENSION=1 \
        -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_STAT4 \
        -DSQLITE_SOUNDEX -DSQLITE_THREADSAFE=1 -DSQLITE_USE_URI -DHAVE_USLEEP=1 \
        -DHAVE_ISNAN -DHAVE_LOCALTIME_R -DSQLITE_ENABLE_UNLOCK_NOTIFY \
        -D_POSIX_THREAD_SAFE_FUNCTIONS "$sqlite_src/sqlite3.c" \
        -lm -ldl -lpthread -o "$sqlite_lib/libsqlite3.so.0"
    # The managed Cargo cache rejects links; only the published package uses one.
    install -m 755 "$sqlite_lib/libsqlite3.so.0" "$sqlite_lib/libsqlite3.so"
    install -m 755 "$sqlite_lib/libsqlite3.so.0" "$package/lib/claw/libsqlite3.so.0"
    ln -sf libsqlite3.so.0 "$package/lib/claw/libsqlite3.so"
    nm -D --defined-only "$package/lib/claw/libsqlite3.so.0" > "$output/sqlite-symbols-$target.txt"
    for symbol in sqlite3_libversion sqlite3_sourceid sqlite3_unlock_notify sqlite3_serialize sqlite3_deserialize; do
        grep -Eq "[[:space:]]$symbol$" "$output/sqlite-symbols-$target.txt"
    done
    "$compiler" -std=c11 -Wall -Wextra -Werror integrations/microduck/tests/test_sqlite_compat.c -I"$sqlite_src" -L"$package/lib/claw" \
        "-Wl,-rpath,\$ORIGIN/$target/lib/claw" -lsqlite3 -ldl -o "$output/sqlite-probe-$target"
    if [ "$target" = aarch64-unknown-linux-gnu ]; then
        "$arm_qemu" -L "$arm_qemu_prefix" "$output/sqlite-probe-$target" "$package/lib/claw/libsqlite3.so.0"
    else
        run_clean "$output/sqlite-probe-$target" "$package/lib/claw/libsqlite3.so.0"
    fi

    (
        # Keep pkg-config from replacing the private SQLite with the native GUI library.
        export LIBSQLITE3_SYS_USE_PKG_CONFIG=1 SQLITE3_STATIC=0 SQLITE3_NO_PKG_CONFIG=1
        export SQLITE3_LIB_DIR="$sqlite_lib" SQLITE3_INCLUDE_DIR="$sqlite_src"
        # Both targets share host build scripts and proc macros in the same cache.
        export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$host_compiler"
        export CC_x86_64_unknown_linux_gnu="$host_compiler"
        export AR_x86_64_unknown_linux_gnu="$host_ar"
        if [ "$target" = aarch64-unknown-linux-gnu ]; then
            export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$arm_compiler"
            export CC_aarch64_unknown_linux_gnu="$arm_compiler"
            export AR_aarch64_unknown_linux_gnu="$arm_ar"
            if [ -n "${MICRODUCK_AARCH64_RUST_SYSROOT:-}" ]; then
                if [ "${CARGO_ENCODED_RUSTFLAGS+x}" = x ]; then
                    CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS:+$CARGO_ENCODED_RUSTFLAGS$separator}--sysroot${separator}$MICRODUCK_AARCH64_RUST_SYSROOT"
                    export CARGO_ENCODED_RUSTFLAGS
                else
                    existing_flags=${RUSTFLAGS-${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS-${CARGO_BUILD_RUSTFLAGS-}}}
                    RUSTFLAGS="${existing_flags:+$existing_flags }--sysroot=$MICRODUCK_AARCH64_RUST_SYSROOT"
                    export RUSTFLAGS
                fi
            fi
        fi
        cargo rustc --locked -p claw --bin claw --target "$target" --profile "$profile" \
            --no-default-features --features "$feature" -- -C 'link-arg=-Wl,-rpath,$ORIGIN/../lib/claw'
        cargo rustc --locked -p claw-gateway --bin claw-gateway --target "$target" --profile "$profile" \
            -- -C 'link-arg=-Wl,-rpath,$ORIGIN/../lib/claw'
        if [ "$feature" = microduck ]; then
            cargo build --locked -p claw-device-bridge --example microduck_observe \
                --target "$target" --profile "$profile"
        fi
    )
    install -m 755 "$binaries/claw" "$package/bin/claw"
    install -m 755 "$binaries/claw-gateway" "$package/bin/claw-gateway"
    if [ "$feature" = microduck ]; then
        install -m 755 "$binaries/examples/microduck_observe" "$package/bin/microduck_observe"
        check_elf "$package/bin/microduck_observe" "$machine"
    fi
    check_elf "$package/bin/claw" "$machine"
    check_elf "$package/bin/claw-gateway" "$machine"
    check_elf "$package/lib/claw/libsqlite3.so.0" "$machine"
    readelf -d "$package/bin/claw" | grep -F 'libsqlite3.so.0'
    readelf -d "$package/bin/claw" | grep -F 'Library runpath: [$ORIGIN/../lib/claw]'
    readelf -d "$package/bin/claw-gateway" | grep -F 'Library runpath: [$ORIGIN/../lib/claw]'
    if [ "$target" = aarch64-unknown-linux-gnu ]; then
        # 8 MiB per the 2026-11-12 ruling diag-exp3-r1 (the historical 5 MiB
        # floor was unsatisfiable since the 2026-11-04 reference build at
        # 6,180,136 bytes); matches exp3-arm64.sh SIZE_LIMIT=8388608.
        [ "$(stat -c %s "$package/bin/claw")" -le 8388608 ] || { echo 'AArch64 executable exceeds 8 MiB (8388608)' >&2; exit 1; }
    fi
    (
        unset LD_LIBRARY_PATH LD_PRELOAD
        if [ "$target" = aarch64-unknown-linux-gnu ]; then
            "$arm_qemu" -L "$arm_qemu_prefix" -E LD_DEBUG=libs "$package/bin/claw" --version
        elif [ -n "$host_loader" ]; then
            LD_DEBUG=libs "$host_loader" \
                --library-path "$MICRODUCK_DEPLOY_SDK/lib/x86_64-linux-gnu:$MICRODUCK_DEPLOY_SDK/usr/lib/x86_64-linux-gnu" "$package/bin/claw" --version
        else
            LD_DEBUG=libs "$package/bin/claw" --version
        fi
    ) 2> "$output/loader-$target.txt"
    loaded=$(sed -n 's/.*calling init: \(.*libsqlite3\.so\.0\).*/\1/p' "$output/loader-$target.txt" | head -n 1)
    [ -n "$loaded" ] && [ "$(realpath "$loaded")" = "$(realpath "$package/lib/claw/libsqlite3.so.0")" ] || {
        echo 'Host did not load the packaged SQLite library' >&2; exit 1;
    }
    echo "Host loaded: $(realpath "$loaded")"
    run_clean "$package/bin/claw" serve --help > "$output/serve-help-$target.txt"
    run_clean "$package/bin/claw-gateway" --help > "$output/gateway-help-$target.txt"
    run_clean "$package/bin/claw-gateway" --version > "$output/gateway-version-$target.txt"
    for option in --socket --principal --microduck-socket; do
        grep -F -- "$option" "$output/serve-help-$target.txt" >/dev/null
    done
    for variable in FSQ_GATEWAY_SOCKET FSQ_GATEWAY_PRINCIPAL FSQ_GATEWAY_TOKEN; do
        grep -F -- "$variable" "$output/gateway-help-$target.txt" >/dev/null
    done
    grep -F 'claw-gateway ' "$output/gateway-version-$target.txt"

    if [ -z "$build_head" ] || [ "$build_head" != "$(clean_head || :)" ]; then
        echo "Skipping $target manifest: need a clean, stable Git checkout" >&2
        continue
    fi
    # Match the host manifest consumed by tools/embodied/trials.py. CI supplies its own run provenance.
    python3 -B - "$package" "$feature" "$profile" "$build_head" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()

package = Path(sys.argv[1])
feature, profile, commit = sys.argv[2:]
target = package.name
host = package / 'bin/claw'
runtime = ['bin/claw-gateway', 'lib/claw/libsqlite3.so.0']
reports = ('tree', 'sqlite-features', 'sqlite-symbols', 'loader', 'serve-help', 'gateway-help', 'gateway-version')
manifest = dict(schemaVersion=1, variant=feature, platform='linux', target=target,
                profile=profile, profileDir=profile, features='--no-default-features --features ' + feature,
                rustToolchain=os.environ['RUSTUP_TOOLCHAIN'], commit=commit, headSha=commit,
                provenance={'headSha': commit}, lockfiles={'Cargo.lock': digest(Path('Cargo.lock'))},
                configTemplateSha256=digest(Path('config.example.toml')),
                artifactFile=host.name, artifactSha256=digest(host), sizeBytes=host.stat().st_size)
if feature == 'microduck':
    runtime.append('bin/microduck_observe')
    tree = subprocess.check_output(['git', 'rev-parse', '--verify', commit + ':crates/claw-microduck'], text=True)
    manifest.update(edition='embodied', adapter={'crate': 'claw-microduck', 'sourceTree': tree.strip()})
manifest['runtimeFiles'] = {name: digest(package / name) for name in runtime}
manifest['evidence'] = {name: digest(package.parent / name) for name in
                        (f'{prefix}-{target}.txt' for prefix in reports)}
with tempfile.NamedTemporaryFile(mode='w', dir=package, delete=False) as output:
    json.dump(manifest, output, indent=2)
    output.write('\n')
os.replace(output.name, package / 'artifact-manifest.json')
PY
done
