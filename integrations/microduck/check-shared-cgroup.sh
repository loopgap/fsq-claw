#!/bin/sh
# Read-only cgroup v2 example. Pass the configured memory bound, not a guessed default.
set -eu
export LC_ALL=C

if [ "$#" -ne 5 ]; then
    echo 'Usage: check-shared-cgroup.sh GROUP HOST_PID GATEWAY_PID ROBOTD_PID MEMORY_MAX_BYTES' >&2
    exit 2
fi
group=$1
host=$2
gateway=$3
robotd=$4
expected_memory=$5
for value in "$host" "$gateway" "$robotd" "$expected_memory"; do
    case "$value" in ''|*[!0-9]*) echo 'PID and memory arguments must be positive integers' >&2; exit 2 ;; esac
    [ "$value" -gt 0 ] || { echo 'PID and memory arguments must be positive' >&2; exit 2; }
done
[ "$host" != "$gateway" ] && [ "$host" != "$robotd" ] && [ "$gateway" != "$robotd" ] || {
    echo 'Processes must have distinct PIDs' >&2; exit 2;
}
case "$group" in /*) ;; *) echo 'GROUP must be an absolute cgroup hierarchy path' >&2; exit 2 ;; esac
case "/$group/" in */../*|*/./*) echo 'GROUP must not contain dot components' >&2; exit 2 ;; esac
[ "$group" != / ] || { echo 'The global cgroup root cannot be the service group' >&2; exit 2; }
case "$group" in */) echo 'GROUP must not have a trailing slash' >&2; exit 2 ;; esac
[ "$(readlink /proc/self/ns/cgroup)" = 'cgroup:[4026531835]' ] || {
    echo 'Cannot prove ancestor isolation outside the initial cgroup namespace' >&2; exit 1;
}
[ "$(stat -fc %T /sys/fs/cgroup)" = cgroup2fs ] || {
    echo 'This example requires a visible cgroup v2 mount' >&2; exit 1;
}
mount_root=$(readlink -f /sys/fs/cgroup)
group_dir=$(readlink -f "/sys/fs/cgroup$group")
case "$group_dir/" in "$mount_root"/*) ;; *) echo 'GROUP is outside the visible cgroup mount' >&2; exit 1 ;; esac

member() {
    file="/proc/$1/cgroup"
    [ -r "$file" ] || { echo "Cannot read $file" >&2; return 1; }
    value=$(sed -n 's/^0:://p' "$file")
    case "$value" in /*) ;; *) echo "Invalid or missing cgroup for PID $1" >&2; return 1 ;; esac
    case "/$value/" in */../*|*/./*) echo "Hidden cgroup ancestor for PID $1" >&2; return 1 ;; esac
    printf '%s\n' "$value"
}

start_time() {
    [ -r "/proc/$1/stat" ] || return 1
    sed 's/^.*) //' "/proc/$1/stat" | awk '{ if (NF < 20 || $20 !~ /^[0-9]+$/) exit 1; print $20 }'
}

within() {
    [ "$2" != / ] || return 0
    case "$1/" in "$2/"*) return 0 ;; *) return 1 ;; esac
}

host_start=$(start_time "$host")
gateway_start=$(start_time "$gateway")
robotd_start=$(start_time "$robotd")
host_group=$(member "$host")
gateway_group=$(member "$gateway")
robotd_group=$(member "$robotd")
within "$host_group" "$group" && within "$gateway_group" "$group" || {
    echo 'Host and gateway are not both descendants of GROUP' >&2; exit 1;
}
if within "$robotd_group" "$group"; then
    echo 'robotd is inside the Agent resource group' >&2; exit 1
fi

memory=$(cat "$group_dir/memory.max")
pids=$(cat "$group_dir/pids.max")
read -r quota period < "$group_dir/cpu.max"
for value in "$memory" "$pids" "$quota" "$period"; do
    case "$value" in ''|*[!0-9]*) echo 'A required group limit is missing or unlimited' >&2; exit 1 ;; esac
done
[ "$memory" -le "$expected_memory" ] && [ "$pids" -le 64 ] && [ "$period" -eq 100000 ] && [ "$quota" -gt 0 ] && [ "$quota" -le "$period" ] || {
    echo 'GROUP exceeds the requested memory, CPU, period, or process limit' >&2; exit 1;
}
[ -r "$group_dir/memory.swap.max" ] && [ "$(cat "$group_dir/memory.swap.max")" = 0 ] || {
    echo 'A zero swap limit could not be verified for GROUP' >&2; exit 1;
}

# Refuse to claim separation if any visible common ancestor has a hard limit
# or an OOM-group setting that also includes robotd.
ancestor=${group%/*}
[ -n "$ancestor" ] || ancestor=/
while :; do
    if within "$robotd_group" "$ancestor"; then
        dir=$(readlink -f "/sys/fs/cgroup$ancestor")
        if [ "$ancestor" != / ]; then
            for file in memory.max memory.swap.max memory.oom.group cpu.max pids.max; do
                [ -r "$dir/$file" ] || { echo "Cannot inspect $dir/$file" >&2; exit 1; }
            done
        fi
        if [ -r "$dir/memory.oom.group" ] && [ "$(cat "$dir/memory.oom.group")" != 0 ]; then
            echo "robotd shares an OOM group at $ancestor" >&2; exit 1
        fi
        if [ -r "$dir/memory.max" ] && [ "$(cat "$dir/memory.max")" != max ]; then
            echo "robotd shares a finite memory ancestor at $ancestor" >&2; exit 1
        fi
        if [ -r "$dir/memory.swap.max" ] && [ "$(cat "$dir/memory.swap.max")" != max ]; then
            echo "robotd shares a finite swap ancestor at $ancestor" >&2; exit 1
        fi
        if [ -r "$dir/cpu.max" ]; then
            read -r ancestor_quota _ < "$dir/cpu.max"
            [ "$ancestor_quota" = max ] || { echo "robotd shares a finite CPU ancestor at $ancestor" >&2; exit 1; }
        fi
        if [ -r "$dir/pids.max" ] && [ "$(cat "$dir/pids.max")" != max ]; then
            echo "robotd shares a finite pids ancestor at $ancestor" >&2; exit 1
        fi
    fi
    [ "$ancestor" != / ] || break
    ancestor=${ancestor%/*}
    [ -n "$ancestor" ] || ancestor=/
done

for pid in "$host" "$gateway"; do
    limits=$(awk '/^Max open files/ { print $4, $5 }' "/proc/$pid/limits")
    set -- $limits
    [ "$#" -eq 2 ] || { echo "Cannot inspect FD limits for PID $pid" >&2; exit 1; }
    case "$1:$2" in *[!0-9:]*) echo "FD limits unavailable for PID $pid" >&2; exit 1 ;; esac
    [ "$1" -le 256 ] && [ "$2" -le 256 ] || { echo "FD limit exceeds 256 for PID $pid" >&2; exit 1; }
done

available_kib=$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo)
case "$available_kib" in ''|*[!0-9]*) echo 'MemAvailable is unavailable' >&2; exit 1 ;; esac
expected_kib=$((expected_memory / 1024 + (expected_memory % 1024 != 0)))
required_kib=$((expected_kib + 131072))
[ "$available_kib" -ge "$required_kib" ] || {
    echo 'Available memory is below the configured group budget plus 128 MiB' >&2; exit 1;
}
[ "$(start_time "$host")" = "$host_start" ] && [ "$(start_time "$gateway")" = "$gateway_start" ] && [ "$(start_time "$robotd")" = "$robotd_start" ] &&
    [ "$(member "$host")" = "$host_group" ] && [ "$(member "$gateway")" = "$gateway_group" ] && [ "$(member "$robotd")" = "$robotd_group" ] || {
    echo 'A PID or cgroup membership changed during inspection' >&2; exit 1;
}
printf 'shared_group=%s memory_max=%s cpu_quota=%s cpu_period=%s pids_max=%s\n' "$group" "$memory" "$quota" "$period" "$pids"
printf 'memory_current=%s pids_current=%s system_available_kib=%s\n' "$(cat "$group_dir/memory.current")" "$(cat "$group_dir/pids.current")" "$available_kib"
echo 'FD limits are per process; the memory availability check is conservative and is not a permanent reservation.'
