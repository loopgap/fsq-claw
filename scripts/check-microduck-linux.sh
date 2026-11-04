#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
output=${MICRODUCK_BUILD_DIR:-"$PWD/.tmp/microduck-linux-build"}
mkdir -p "$output"
output=$(cd "$output" && pwd)
export RUSTUP_TOOLCHAIN=1.99.1
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$output/target"}
case "$CARGO_TARGET_DIR" in /*) ;; *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;; esac
export CARGO_TARGET_DIR
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}

case "$#:$*" in
    0:) targets='x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu' ;;
    1:x86_64-unknown-linux-gnu|1:aarch64-unknown-linux-gnu) targets=$1 ;;
    *) echo 'Usage: check-microduck-linux.sh [x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu]' >&2; exit 2 ;;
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

for target in $targets; do
    cargo fetch --locked --target "$target"
    cargo tree --locked -p claw --target "$target" --no-default-features \
        --features linux-embedded > "$output/tree-$target.txt"
    if [ "$target" = x86_64-unknown-linux-gnu ]; then
        (
            unset LIBSQLITE3_SYS_USE_PKG_CONFIG SQLITE3_LIB_DIR SQLITE3_INCLUDE_DIR SQLITE3_STATIC
            cargo build --locked -p claw --target "$target" --profile embedded-release \
                --no-default-features --features linux-embedded
        )
        check_elf "$CARGO_TARGET_DIR/$target/embedded-release/claw" 'Advanced Micro Devices X86-64'
        continue
    fi

    # These SQLite flags correspond to the locked libsqlite3-sys version and features.
    cargo tree --locked -p claw --target "$target" --no-default-features \
        --features linux-embedded -e features -i libsqlite3-sys@0.30.1 > "$output/sqlite-features.txt"
    if grep -Eq 'libsqlite3-sys feature "(preupdate_hook|session|sqlcipher|bundled-sqlcipher|with-asan|loadable_extension)"' "$output/sqlite-features.txt"; then
        echo 'Review SQLite compilation flags for the enabled features' >&2; exit 1
    fi
    archive=
    for candidate in "${CARGO_HOME:-$HOME/.cargo}"/registry/cache/*/libsqlite3-sys-0.30.1.crate; do
        if [ -f "$candidate" ]; then
            [ -z "$archive" ] || { echo 'Multiple locked SQLite archives found' >&2; exit 1; }
            archive=$candidate
        fi
    done
    [ -n "$archive" ] || { echo 'Locked SQLite archive not found' >&2; exit 1; }
    mkdir -p "$output/sqlite-source" "$output/sqlite-link-only"
    tar -xzf "$archive" -C "$output/sqlite-source" --strip-components=1 \
        libsqlite3-sys-0.30.1/sqlite3/sqlite3.c libsqlite3-sys-0.30.1/sqlite3/sqlite3.h
    sqlite_src="$output/sqlite-source/sqlite3"
    aarch64-linux-gnu-gcc -Os -fPIC -shared -Wl,-soname,libsqlite3.so.0 \
        -DSQLITE_CORE -DSQLITE_DEFAULT_FOREIGN_KEYS=1 -DSQLITE_ENABLE_API_ARMOR \
        -DSQLITE_ENABLE_COLUMN_METADATA -DSQLITE_ENABLE_DBSTAT_VTAB \
        -DSQLITE_ENABLE_FTS3 -DSQLITE_ENABLE_FTS3_PARENTHESIS -DSQLITE_ENABLE_FTS5 \
        -DSQLITE_ENABLE_JSON1 -DSQLITE_ENABLE_LOAD_EXTENSION=1 \
        -DSQLITE_ENABLE_MEMORY_MANAGEMENT -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_STAT4 \
        -DSQLITE_SOUNDEX -DSQLITE_THREADSAFE=1 -DSQLITE_USE_URI -DHAVE_USLEEP=1 \
        -DHAVE_ISNAN -DHAVE_LOCALTIME_R -DSQLITE_ENABLE_UNLOCK_NOTIFY \
        -D_POSIX_THREAD_SAFE_FUNCTIONS "$sqlite_src/sqlite3.c" \
        -lm -ldl -lpthread -o "$output/sqlite-link-only/libsqlite3.so.0"
    ln -sf libsqlite3.so.0 "$output/sqlite-link-only/libsqlite3.so"
    (
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
        export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
        export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
        export LIBSQLITE3_SYS_USE_PKG_CONFIG=1 SQLITE3_STATIC=0
        export SQLITE3_LIB_DIR="$output/sqlite-link-only" SQLITE3_INCLUDE_DIR="$sqlite_src"
        cargo build --locked -p claw --target "$target" --profile embedded-release \
            --no-default-features --features linux-embedded
    )
    arm="$CARGO_TARGET_DIR/$target/embedded-release/claw"
    check_elf "$arm" AArch64
    readelf -d "$arm" | grep -F 'libsqlite3.so.0'
    [ "$(stat -c %s "$arm")" -le 5242880 ] || { echo 'AArch64 executable exceeds 5 MiB' >&2; exit 1; }
    check_elf "$output/sqlite-link-only/libsqlite3.so.0" AArch64
done