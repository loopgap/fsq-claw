#!/bin/sh
# Keep deployment links on the pinned legacy SDK; native checks use the host compiler.
set -eu
sdk=${MICRODUCK_DEPLOY_SDK:-/opt/fsq-deploy-sdk}
export LD_LIBRARY_PATH="$sdk/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
case "$(basename "$0")" in
    fsq-deploy-x86_64-cc) triple=x86_64-linux-gnu; compiler=gcc-10 ;;
    fsq-deploy-aarch64-cc|aarch64-linux-gnu-gcc) triple=aarch64-linux-gnu; compiler=aarch64-linux-gnu-gcc-10 ;;
    fsq-deploy-x86_64-ar) exec "$sdk/usr/bin/x86_64-linux-gnu-ar" "$@" ;;
    fsq-deploy-aarch64-ar|aarch64-linux-gnu-ar) exec "$sdk/usr/bin/aarch64-linux-gnu-ar" "$@" ;;
    *) echo 'Unknown deployment toolchain entrypoint' >&2; exit 2 ;;
esac
if [ "$triple" = x86_64-linux-gnu ]; then
    gcclib=$sdk/usr/lib/gcc/$triple/10
    exec "$sdk/usr/bin/$compiler" --sysroot="$sdk" -B"$gcclib/" -B"$sdk/usr/bin/" \
        -nostdinc -isystem "$gcclib/include" -isystem "$sdk/usr/include" \
        -isystem "$sdk/usr/include/$triple" -L"$sdk/usr/lib/$triple" -L"$sdk/lib/$triple" "$@"
fi
target=$sdk/usr/$triple
gcclib=$sdk/usr/lib/gcc-cross/$triple/10
exec "$sdk/usr/bin/$compiler" --sysroot="$sdk" -B"$gcclib/" -B"$target/bin/" -B"$target/lib/" \
    -nostdinc -isystem "$gcclib/include" -isystem "$target/include" -L"$target/lib" "$@"
