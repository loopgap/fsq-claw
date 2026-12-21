#!/usr/bin/env bash
# Regression coverage for stage-payload.sh staging cleanup and failure safety.
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(cd -- "$script_dir/../../../.." && pwd)
source_stage="$repo_root/deploy/radxa-zero3w/stage-payload.sh"
tmp_root=$(mktemp -d /tmp/stage-payload-regression.XXXXXX)
trap 'rm -rf -- "$tmp_root"' EXIT HUP INT TERM

fail() {
    printf 'FAIL %s\n' "$*" >&2
    exit 1
}

prepare_fixture() {
    local root="$1"
    local board="$root/deploy/radxa-zero3w"
    local item
    mkdir -p "$board/payload" "$root/scripts/deploy" "$root/input/bin"
    cp "$source_stage" "$board/stage-payload.sh" || fail 'copy stage-payload.sh'
    for item in board.env preflight-board.sh install-board.sh README.md systemd; do
        cp -R "$repo_root/deploy/radxa-zero3w/$item" "$board/" || fail "copy $item"
    done
    for item in preflight.sh health-probe.sh; do
        cp "$repo_root/scripts/deploy/$item" "$root/scripts/deploy/$item" || fail "copy $item"
    done
    : > "$root/input/bin/claw"
    : > "$root/input/bin/claw-gateway"
    cat > "$root/scripts/deploy/deploy-bundle.sh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
if [ "$STUB_DEPLOY_BUNDLE_FAIL" = 1 ]; then
    printf 'stub build failure\n' >&2
    exit 23
fi
out=
while [ "$#" -gt 0 ]; do
    if [ "$1" = --out ]; then out="$2"; shift 2; else shift; fi
done
[ -n "$out" ] || exit 64
mkdir -p "$out/bin"
printf 'fixture bundle\n' > "$out/bin/claw"
STUB
    chmod +x "$root/scripts/deploy/deploy-bundle.sh"
}

seed_previous_payload() {
    local payload="$1"
    mkdir -p "$payload/bundle" "$payload/board"
    printf 'previous bundle\n' > "$payload/bundle/keep.txt"
    printf 'previous board\n' > "$payload/board/keep.txt"
    ( cd "$payload" && find bundle board -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum ) \
        > "$payload/SHA256-INDEX.txt" || fail 'create previous payload index'
}

assert_previous_payload() {
    local payload="$1"
    local log="$2"
    local verify_log="$3"
    local require_reported_path="$4"
    local previous_dir
    previous_dir=$(find "$payload" -maxdepth 1 -mindepth 1 -type d -name 'previous-*' -print -quit)
    [ -n "$previous_dir" ] && [ -f "$previous_dir/SHA256-INDEX.txt" ] ||
        fail 'previous payload index is missing'
    ( cd "$previous_dir" && sha256sum --check --strict SHA256-INDEX.txt ) > "$verify_log" 2>&1 || {
        cat "$verify_log" >&2
        fail 'previous payload index does not validate its bundle and board files'
    }
    if [ "$require_reported_path" = 1 ]; then
        grep -F -- "$previous_dir" "$log" > /dev/null || {
            cat "$log" >&2
            fail 'failed staging did not print the previous payload recovery path'
        }
    fi
}

assert_no_stage_dirs() {
    local payload="$1"
    local stage_dir
    stage_dir=$(find "$payload" -maxdepth 1 -mindepth 1 -type d -name '.stage.*' -print -quit)
    [ -z "$stage_dir" ] || fail "staging directory left behind: $stage_dir"
}

success_root="$tmp_root/success"
prepare_fixture "$success_root"
success_payload="$success_root/deploy/radxa-zero3w/payload"
seed_previous_payload "$success_payload"
STUB_DEPLOY_BUNDLE_FAIL=0 bash "$success_root/deploy/radxa-zero3w/stage-payload.sh" \
    --bin-dir "$success_root/input/bin" > "$tmp_root/success.log" 2>&1 || {
    cat "$tmp_root/success.log" >&2
    fail 'successful staging fixture returned nonzero'
}
[ -f "$success_payload/bundle/bin/claw" ] &&
    [ -f "$success_payload/board/health-probe.sh" ] &&
    [ -f "$success_payload/SHA256-INDEX.txt" ] || fail 'successful staging output is incomplete'
assert_previous_payload "$success_payload" "$tmp_root/success.log" "$tmp_root/success-previous-verify.log" 0
( cd "$success_payload" && sha256sum --check --strict SHA256-INDEX.txt ) > "$tmp_root/success-verify.log" 2>&1 || {
    cat "$tmp_root/success-verify.log" >&2
    fail 'new payload index does not validate the new bundle and board files'
}
assert_no_stage_dirs "$success_payload"
printf 'PASS successful staging archives a verifiable previous payload and leaves no .stage.* directory\n'

failure_root="$tmp_root/failure"
prepare_fixture "$failure_root"
failure_payload="$failure_root/deploy/radxa-zero3w/payload"
seed_previous_payload "$failure_payload"
( cd "$failure_payload" && find bundle board SHA256-INDEX.txt -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum ) \
    > "$tmp_root/before.sha256" || fail 'snapshot previous payload'
set +e
STUB_DEPLOY_BUNDLE_FAIL=1 bash "$failure_root/deploy/radxa-zero3w/stage-payload.sh" \
    --bin-dir "$failure_root/input/bin" > "$tmp_root/failure.log" 2>&1
stage_rc=$?
set -e
[ "$stage_rc" -eq 1 ] || {
    cat "$tmp_root/failure.log" >&2
    fail "build failure returned $stage_rc instead of 1"
}
( cd "$failure_payload" && find bundle board SHA256-INDEX.txt -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum ) \
    > "$tmp_root/after.sha256" || fail 'snapshot payload after failed build'
cmp -s "$tmp_root/before.sha256" "$tmp_root/after.sha256" || fail 'failed build changed existing bundle, board, or index'
assert_no_stage_dirs "$failure_payload"
[ -z "$(find "$failure_payload" -maxdepth 1 -mindepth 1 -type d -name 'previous-*' -print -quit)" ] ||
    fail 'failed build archived the existing payload'
printf 'PASS failed staging preserves bundle, board, and index and removes .stage.*\n'

real_mv=$(command -v mv)
[ -x "$real_mv" ] || fail 'could not locate the real mv command'
for fault in bundle board index; do
    fault_root="$tmp_root/mv-$fault"
    prepare_fixture "$fault_root"
    fault_payload="$fault_root/deploy/radxa-zero3w/payload"
    seed_previous_payload "$fault_payload"
    fault_bin="$fault_root/fault-bin"
    mkdir -p "$fault_bin"
    cat > "$fault_bin/mv" <<'WRAPPER'
#!/usr/bin/env bash
set -euo pipefail
destination=
for argument in "$@"; do destination="$argument"; done
if [ "$destination" = "$STAGE_TEST_MV_DEST" ]; then
    printf 'injected publish rename failure: %s\n' "$destination" >&2
    exit 71
fi
exec "$STAGE_REAL_MV" "$@"
WRAPPER
    chmod +x "$fault_bin/mv"
    case "$fault" in
        bundle) fault_dest="$fault_payload/bundle" ;;
        board) fault_dest="$fault_payload/board" ;;
        index) fault_dest="$fault_payload/SHA256-INDEX.txt" ;;
    esac
    fault_log="$tmp_root/mv-$fault.log"
    set +e
    PATH="$fault_bin:$PATH" STAGE_TEST_MV_DEST="$fault_dest" STAGE_REAL_MV="$real_mv" \
        STUB_DEPLOY_BUNDLE_FAIL=0 bash "$fault_root/deploy/radxa-zero3w/stage-payload.sh" \
        --bin-dir "$fault_root/input/bin" > "$fault_log" 2>&1
    stage_rc=$?
    set -e
    [ "$stage_rc" -eq 1 ] || {
        cat "$fault_log" >&2
        fail "$fault publish rename returned $stage_rc instead of 1"
    }
    assert_previous_payload "$fault_payload" "$fault_log" "$tmp_root/mv-$fault-previous-verify.log" 1
    assert_no_stage_dirs "$fault_payload"
    if [ -f "$fault_payload/SHA256-INDEX.txt" ] &&
        ( cd "$fault_payload" && sha256sum --check --strict SHA256-INDEX.txt ) > /dev/null 2>&1; then
        fail "$fault publish failure left a valid index for a partial current payload"
    fi
    printf 'PASS %s publish rename failure keeps previous payload recoverable and removes .stage.*\n' "$fault"
done
