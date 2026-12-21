#!/usr/bin/env bash
# Isolated install and fail-closed checks for the board payload.
#
# Usage on the board (root):
#   BUNDLE=/tmp/r2-payload/bundle BOARD=/tmp/r2-payload/board #     bash board-isolated-install.sh
#
# It installs into /tmp only, never /opt or /etc, then injects a corrupted
# bundle and a missing-file bundle and asserts both are rejected before the
# installed root is modified. Expected: ISOLATED_INSTALL_PASS.
set -u
ROOT=${ROOT:-/tmp/r2-iso-test}
BUNDLE=${BUNDLE:?set BUNDLE to the extracted bundle directory}
BOARD=${BOARD:?set BOARD to the extracted board directory}
INSTALL="$BUNDLE/install-board.sh"
[ -f "$INSTALL" ] || INSTALL="$BOARD/install-board.sh"
LOG="$ROOT/install.log"
mkdir -p "$ROOT"
exec > >(tee -a "$LOG") 2>&1
say(){ printf '%s\n' "$*"; }
rm -rf "$ROOT/root" "$ROOT/units" "$ROOT/bad-bundle" "$ROOT/missing-bundle" "$ROOT/bad-root" "$ROOT/missing-root"
mkdir -p "$ROOT/units"
say "ISOLATED_INSTALL_START=$(date -Is)"
say "== apply"
bash "$INSTALL" --bundle "$BUNDLE" --board "$BOARD" --data-root "$ROOT/root" --unit-dir "$ROOT/units" --apply > "$ROOT/apply.log" 2>&1; ARC=$?
say "APPLY_RC=$ARC"
tail -15 "$ROOT/apply.log" | tee -a "$LOG"
[ "$ARC" = 0 ] || exit 10
say "== verify"
"$ROOT/root/bin/claw" deploy verify --bundle-dir "$ROOT/root" > "$ROOT/verify.log" 2>&1; VRC=$?
say "VERIFY_RC=$VRC"
cat "$ROOT/verify.log" | tee -a "$LOG"
[ "$VRC" = 0 ] || exit 11
( cd "$ROOT/root" && sha256sum -c MANIFEST-sha256.txt > "$ROOT/manifest.log" 2>&1 ); MRC=$?
say "MANIFEST_RC=$MRC"
[ "$MRC" = 0 ] || exit 12
ROOT_MANIFEST_BEFORE=$(sha256sum "$ROOT/root/MANIFEST-sha256.txt" | cut -d' ' -f1)
say "ROOT_MANIFEST_BEFORE=$ROOT_MANIFEST_BEFORE"
say "== corrupted bundle"
cp -a "$BUNDLE" "$ROOT/bad-bundle"
printf 'X' >> "$ROOT/bad-bundle/bin/claw"
bash "$INSTALL" --bundle "$ROOT/bad-bundle" --board "$BOARD" --data-root "$ROOT/bad-root" --unit-dir "$ROOT/units" --apply > "$ROOT/bad.log" 2>&1; BRC=$?
say "CORRUPT_BUNDLE_RC=$BRC"
tail -4 "$ROOT/bad.log" | tee -a "$LOG"
[ "$BRC" = 1 ] || exit 13
[ ! -e "$ROOT/bad-root" ] || { say "CORRUPT_BUNDLE_CREATED_ROOT=1"; exit 14; }
say "CORRUPT_BUNDLE_FAIL_CLOSED=1"
say "== missing-file bundle"
cp -a "$BUNDLE" "$ROOT/missing-bundle"
rm -f "$ROOT/missing-bundle/lib/claw/libsqlite3.so.0"
bash "$INSTALL" --bundle "$ROOT/missing-bundle" --board "$BOARD" --data-root "$ROOT/missing-root" --unit-dir "$ROOT/units" --apply > "$ROOT/missing.log" 2>&1; M2RC=$?
say "MISSING_FILE_RC=$M2RC"
tail -4 "$ROOT/missing.log" | tee -a "$LOG"
[ "$M2RC" = 1 ] || exit 15
[ ! -e "$ROOT/missing-root" ] || { say "MISSING_FILE_CREATED_ROOT=1"; exit 16; }
say "MISSING_FILE_FAIL_CLOSED=1"
ROOT_MANIFEST_AFTER=$(sha256sum "$ROOT/root/MANIFEST-sha256.txt" | cut -d' ' -f1)
say "ROOT_MANIFEST_AFTER=$ROOT_MANIFEST_AFTER"
[ "$ROOT_MANIFEST_BEFORE" = "$ROOT_MANIFEST_AFTER" ] || exit 17
say "ROLLBACK_UNCHANGED=1"
say "ISOLATED_INSTALL_PASS"
