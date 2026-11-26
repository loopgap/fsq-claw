#!/bin/sh
set -eu
sdk=${MICRODUCK_DEPLOY_SDK:-/opt/fsq-deploy-sdk}
scratch=$(mktemp -d)
trap 'rm -f "$scratch/probe.c" "$scratch/probe" "$scratch/probe.so" "$scratch/probe.o" "$scratch/probe.a"; rmdir "$scratch"' EXIT
cat > "$scratch/probe.c" <<'EOF'
#include <stdio.h>
#include <pthread.h>
#include <dlfcn.h>
#include <math.h>
static void *worker(void *value) { return value; }
int main(void) {
    pthread_t thread;
    void *handle = dlopen(NULL, RTLD_NOW);
    volatile double input = 0.5;
    if (!handle || dlclose(handle) || cos(input) < 0.0) return 1;
    if (pthread_create(&thread, NULL, worker, NULL) || pthread_join(thread, NULL)) return 1;
    return puts("legacy SDK probe") < 0;
}
EOF
for arch in x86_64 aarch64; do
    cc=/usr/local/bin/fsq-deploy-$arch-cc
    ar=/usr/local/bin/fsq-deploy-$arch-ar
    [ "$("$cc" -dumpmachine)" = "$arch-linux-gnu" ]
    "$cc" -Wall -Wextra -Werror "$scratch/probe.c" -lm -ldl -lpthread -o "$scratch/probe"
    "$cc" -shared -fPIC -Wall -Wextra -Werror "$scratch/probe.c" -lm -ldl -lpthread -o "$scratch/probe.so"
    "$cc" -c "$scratch/probe.c" -o "$scratch/probe.o"
    "$ar" rcs "$scratch/probe.a" "$scratch/probe.o"
    "$ar" t "$scratch/probe.a" | grep -qx probe.o
    version=$(readelf --version-info "$scratch/probe" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | sort -Vu | tail -n 1 | cut -d_ -f2)
    [ -n "$version" ] && [ "$(printf '%s\n' 2.31 "$version" | sort -V | tail -n 1)" = 2.31 ]
    if [ "$arch" = x86_64 ]; then
        "$sdk/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2" \
            --library-path "$sdk/lib/x86_64-linux-gnu:$sdk/usr/lib/x86_64-linux-gnu" "$scratch/probe"
    else
        qemu-aarch64 -L "$sdk/usr/aarch64-linux-gnu" "$scratch/probe"
    fi
    printf '%s compiler, archiver, GLIBC %s and legacy execution passed\n' "$arch" "$version"
done
