#!/bin/bash
# Guest-side simulation suite for the provisioned image, run inside QEMU with
# the test-only mainline kernel and init=/bin/sh.  This is a real kernel +
# real rootfs run, not a chroot/qemu-user approximation.  It never touches the
# host raw image (the QEMU disk is a qcow2 overlay).
set -u

OUT="${GUEST_OUT:-/mnt/host9p/guest-output}"
mkdir -p "$OUT" 2>/dev/null || OUT=/tmp/guest-output
mkdir -p "$OUT" 2>/dev/null || true
LOG="$OUT/guest-suite.log"
exec >"$LOG" 2>&1
for _ in $(seq 1 100); do [ -r /proc/sys/kernel/random/boot_id ] && break; mount -t proc proc /proc 2>/dev/null || true; sleep 0.1; done
[ -r /proc/sys/kernel/random/boot_id ] || { echo "GUEST_SUITE_RC=1"; echo "missing /proc boot_id"; exit 1; }

FAIL=0
pass(){ echo "PASS $*"; }
fail(){ echo "FAIL $*"; FAIL=1; }
section(){ echo; echo "=== $*"; }
rc_check(){ local desc="$1" want="$2" rc="$3"; if [ "$rc" -eq "$want" ]; then pass "$desc RC=$rc"; else fail "$desc RC=$rc want=$want"; fi; }

echo "GUEST_SUITE_START"
section "kernel and rootfs"
echo "GUEST_KERNEL=$(uname -r)"
echo "GUEST_CMDLINE=$(cat /proc/cmdline 2>/dev/null || echo missing)"
[ "$(uname -r)" = "6.1.84" ] && pass "test kernel 6.1.84" || fail "expected test kernel 6.1.84, got $(uname -r)"
ROOTDEV=$(awk '$2=="/" {print $1; exit}' /proc/mounts 2>/dev/null)
echo "ROOTDEV=$ROOTDEV"
if [ "$ROOTDEV" = "/dev/vda3" ] || { [ "$ROOTDEV" = "/dev/root" ] && grep -q 'root=/dev/vda3' /proc/cmdline; }; then
  pass "root is image p3 (/dev/vda3 via $ROOTDEV)"
else
  fail "root is $ROOTDEV"
fi
[ -d /opt/fsq-claw ] && pass "bundle present" || fail "bundle missing"
[ -f /etc/os-release ] && pass "os-release present" || fail "os-release missing"
echo "OS_RELEASE=$(grep -E '^PRETTY_NAME=' /etc/os-release 2>/dev/null | head -1)"

section "boot chain static"
BOOT_RC=0
for f in /boot/extlinux/extlinux.conf /etc/fstab; do [ -f "$f" ] || { echo "MISSING $f"; BOOT_RC=1; }; done
grep -q 'fdtoverlays' /boot/extlinux/extlinux.conf 2>/dev/null || { echo "NO_FDTOVERLAYS"; BOOT_RC=1; }
grep -q 'root=UUID=' /boot/extlinux/extlinux.conf 2>/dev/null || { echo "NO_ROOT_UUID"; BOOT_RC=1; }
grep -q 'radxa-camera-8m' /boot/extlinux/extlinux.conf 2>/dev/null || { echo "NO_CAMERA_DTBO_REF"; BOOT_RC=1; }
KERNEL=$(find /boot -maxdepth 1 -name 'vmlinuz-*' -type f 2>/dev/null | head -1)
INITRD=$(find /boot -maxdepth 1 -name 'initrd.img-*' -type f 2>/dev/null | head -1)
DTBO=/boot/dtbo/radxa-zero3-radxa-camera-8m.dtbo
[ -n "$KERNEL" ] || { echo "NO_KERNEL"; BOOT_RC=1; }
[ -n "$INITRD" ] || { echo "NO_INITRD"; BOOT_RC=1; }
[ -f "$DTBO" ] || { echo "NO_DTBO"; BOOT_RC=1; }
echo "BOOT_KERNEL=$(basename "$KERNEL" 2>/dev/null || echo missing)"
echo "BOOT_INITRD=$(basename "$INITRD" 2>/dev/null || echo missing)"
echo "BOOT_DTBO=$(basename "$DTBO" 2>/dev/null || echo missing)"
echo "BOOT_STATIC_RC=$BOOT_RC"
rc_check boot_static 0 "$BOOT_RC"

section "bundle manifest"
cd /opt/fsq-claw || fail "cannot cd bundle"
sha256sum -c MANIFEST-sha256.txt >/tmp/manifest.out 2>&1
MANIFEST_RC=$?
echo "MANIFEST_RC=$MANIFEST_RC"; tail -2 /tmp/manifest.out
rc_check manifest 0 "$MANIFEST_RC"

section "deploy verify"
/opt/fsq-claw/bin/claw deploy verify --bundle-dir /opt/fsq-claw >/tmp/deploy.out 2>&1
DEPLOY_RC=$?
echo "DEPLOY_VERIFY_RC=$DEPLOY_RC"; tail -3 /tmp/deploy.out
rc_check deploy_verify 0 "$DEPLOY_RC"

section "CLI help matrix"
CLI_RC=0
for c in serve status storage-migrate debug restart-state restart-permit config tool skill memory deploy probe; do
  /opt/fsq-claw/bin/claw "$c" --help >/tmp/cli-$c.out 2>&1 || { echo "CLI_FAIL=$c"; CLI_RC=1; }
done
echo "CLI_HELP_RC=$CLI_RC"
rc_check cli_help 0 "$CLI_RC"

section "baked config and status"
mkdir -p /var/lib/claw-agent/memory /var/lib/claw-agent/logs /var/lib/claw-agent/tmp
chown claw:claw /var/lib/claw-agent /var/lib/claw-agent/memory /var/lib/claw-agent/logs /var/lib/claw-agent/tmp
chmod 700 /var/lib/claw-agent /var/lib/claw-agent/memory /var/lib/claw-agent/logs /var/lib/claw-agent/tmp 2>/dev/null || true
export HOME=/var/lib/claw-agent
/opt/fsq-claw/bin/claw config show >/tmp/config-show.out 2>&1
CONFIG_RC=$?
grep -q 'deepseek-chat' /tmp/config-show.out && CONFIG_MODEL=yes || CONFIG_MODEL=no
grep -q '/var/lib/claw-agent/memory.db' /tmp/config-show.out && CONFIG_MEMORY=yes || CONFIG_MEMORY=no
/opt/fsq-claw/bin/claw status >/tmp/claw-status.out 2>&1
STATUS_RC=$?
echo "CONFIG_SHOW_RC=$CONFIG_RC CONFIG_MODEL=$CONFIG_MODEL CONFIG_MEMORY=$CONFIG_MEMORY"
echo "CLAW_STATUS_RC=$STATUS_RC"
tail -5 /tmp/claw-status.out
[ "$CONFIG_RC" -eq 0 ] && [ "$CONFIG_MODEL" = yes ] && [ "$CONFIG_MEMORY" = yes ] && pass "baked config loaded" || fail "baked config mismatch"
rc_check claw_status 0 "$STATUS_RC"

section "camera fail-closed"
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin timeout 20 /opt/fsq-claw/tests/camera-preflight.sh >/tmp/camera.out 2>&1
CAM_RC=$?
echo "CAMERA_FIXED_RC=$CAM_RC"; tail -5 /tmp/camera.out
rc_check camera_no_device 2 "$CAM_RC"

section "dependency preflight (informational if no systemd bus)"
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin timeout 30 /opt/fsq-claw/tests/preflight-dependencies.sh >/tmp/dep-preflight.out 2>&1
DEP_RC=$?
echo "DEP_PREFLIGHT_RC=$DEP_RC"; tail -5 /tmp/dep-preflight.out

section "systemd unit static verify"
for u in claw-host.service claw-gateway.service; do
  timeout 10 systemd-analyze verify "/etc/systemd/system/$u" >/tmp/unit-$u.out 2>&1
  URC=$?
  echo "UNIT_VERIFY_$u=$URC"; tail -3 /tmp/unit-$u.out
  rc_check "unit_$u" 0 "$URC"
done
[ -L /etc/systemd/system/multi-user.target.wants/claw-host.service ] && pass "claw-host enabled" || fail "claw-host not enabled"
[ -L /etc/systemd/system/multi-user.target.wants/claw-gateway.service ] && pass "claw-gateway enabled" || fail "claw-gateway not enabled"
[ ! -L /etc/systemd/system/multi-user.target.wants/samba-ad-dc.service ] && pass "samba-ad-dc absent" || fail "samba-ad-dc enabled"

section "service-user runtime (informational; systemd-equivalent uid/group)"
# systemd starts claw-host as User=claw Group=claw SupplementaryGroups=robot.
# Recreate that identity manually with a fresh runtime dir to catch permission
# mistakes that root-run tests cannot see. This runs before the root runtime.
rm -rf /run/claw-agent-user
rm -rf /run/claw-agent-fallback
mkdir -p /run/claw-agent-user
mkdir -p /run/claw-agent-fallback
chown claw:claw /run/claw-agent-fallback
chmod 700 /run/claw-agent-fallback
chown claw:claw /run/claw-agent-user
chmod 700 /run/claw-agent-user
mkdir -p /run/claw-agent-user/memory /run/claw-agent-user/logs /run/claw-agent-user/tmp /run/claw-agent-user/.config/claw
chown -R claw:claw /run/claw-agent-user
sed 's#/var/lib/claw-agent#/run/claw-agent-user#g' /opt/fsq-claw/config/config.toml > /run/claw-agent-user/.config/claw/config.toml
chown claw:claw /run/claw-agent-user/.config/claw/config.toml
setpriv --reuid=claw --regid=claw --groups=993 \
  env HOME=/run/claw-agent-user XDG_CONFIG_HOME=/run/claw-agent-user/.config \
  /opt/fsq-claw/bin/claw serve --socket /run/claw-agent-user/runtime-as-claw.sock --principal operator \
  >/tmp/claw-as-claw.log 2>&1 &
AS_PID=$!
AS_SOCKET=0
for _ in $(seq 1 100); do [ -S /run/claw-agent-user/runtime-as-claw.sock ] && { AS_SOCKET=1; break; }; sleep 0.1; done
echo "CLAW_USER_SOCKET=$AS_SOCKET CLAW_USER_PID=$AS_PID"
tail -8 /tmp/claw-as-claw.log
kill -9 "$AS_PID" 2>/dev/null || true

section "runtime start"
# Match claw-host.service WorkingDirectory; relative memory_dir resolves here.
cd /var/lib/claw-agent || exit 1
# QEMU init=/bin/sh has no NetworkManager/systemd; bring loopback up for the gateway
ip link set lo up 2>/dev/null || ifconfig lo up 2>/dev/null || true
ip addr show lo 2>/dev/null | head -4 || true
mkdir -p /run/claw-agent
chmod 700 /run/claw-agent
chown claw:claw /run/claw-agent
rm -f /run/claw-agent/gateway-listen
rm -f /run/robotd.sock /run/robotd-agent.sock /run/claw-agent/runtime.sock
/opt/fsq-claw/bin/robotd --fake --no-policy --socket /run/robotd.sock --agent-socket /run/robotd-agent.sock >/tmp/robotd.log 2>&1 &
ROBOT_PID=$!
for _ in $(seq 1 100); do [ -S /run/robotd-agent.sock ] && break; sleep 0.1; done
[ -S /run/robotd-agent.sock ] && pass "robotd socket" || { fail "robotd socket"; tail -5 /tmp/robotd.log; }
mkdir -p /run/claw-agent/.config/claw
sed 's#/var/lib/claw-agent#/run/claw-agent#g' /opt/fsq-claw/config/config.toml > /run/claw-agent/.config/claw/config.toml
chown -R claw:claw /run/claw-agent
setpriv --reuid=claw --regid=claw --groups=993 env HOME=/run/claw-agent XDG_CONFIG_HOME=/run/claw-agent/.config /opt/fsq-claw/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator >/tmp/claw-serve.log 2>&1 &
CLAW_PID=$!
for _ in $(seq 1 100); do [ -S /run/claw-agent/runtime.sock ] && break; sleep 0.1; done
[ -S /run/claw-agent/runtime.sock ] && pass "claw runtime socket" || { fail "claw runtime socket"; tail -5 /tmp/claw-serve.log; }
HOST_READY=0
for _ in $(seq 1 100); do
  if setpriv --reuid=claw --regid=claw --groups=993 python3 - 2>/dev/null <<'PY'
import json,socket
s=socket.socket(socket.AF_UNIX)
s.settimeout(10)
s.connect('/run/claw-agent/runtime.control.sock')
s.sendall((json.dumps({'version':1,'principal':'operator','op':'runtime','run_id':'','body':{'resource_profile':'diagnostic'}})+'\n').encode())
reply=json.loads(s.recv(65535))
assert reply.get('type') == 'result', reply
PY
  then HOST_READY=1; break; fi
  sleep 0.2
done
echo "HOST_CONTROL_READY=$HOST_READY"
[ "$HOST_READY" = 1 ] && pass "claw control ready" || { fail "claw control ready"; cat /tmp/claw-serve.log; }
cp /tmp/claw-serve.log "$OUT/claw-serve.log" 2>/dev/null || true
ls -la /run/claw-agent > "$OUT/runtime-directory.txt"
ps -o pid,uid,gid,comm,args > "$OUT/processes.txt"
TOKEN=$(awk -F= '$1=="FSQ_GATEWAY_TOKEN"{print $2}' /etc/fsq-claw/gateway.env | tr -d '\r')
echo "GATEWAY_TOKEN_PRESENT=$([ -n "$TOKEN" ] && echo yes || echo no)"
setpriv --reuid=claw --regid=claw --groups=993 env HOME=/var/lib/claw-agent FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_LISTEN=127.0.0.1:18085 FSQ_RESOURCE_PROFILE=diagnostic /opt/fsq-claw/bin/claw-gateway >/tmp/gateway.log 2>&1 &
GW_PID=$!
for _ in $(seq 1 100); do timeout 1 bash -c 'exec 3<>/dev/tcp/127.0.0.1/18085' 2>/dev/null && break; sleep 0.1; done
timeout 1 bash -c 'exec 3<>/dev/tcp/127.0.0.1/18085' 2>/dev/null && pass "gateway port" || { fail "gateway port"; tail -5 /tmp/gateway.log; }

http_code(){ timeout 15 curl -s --no-keepalive -H 'Connection: close' -o /tmp/http-body -w '%{http_code}' "$@"; }
NOAUTH=$(http_code http://127.0.0.1:18085/v1/runtime 2>/tmp/http-noauth.err); NOAUTH_RC=$?
AUTH=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18085/v1/runtime 2>/tmp/http-auth.err); AUTH_RC=$?
HEALTHZ=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18085/healthz 2>/tmp/http-healthz.err); HEALTHZ_RC=$?
V1HEALTH=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18085/v1/health 2>/tmp/http-v1health.err); V1HEALTH_RC=$?
echo "HTTP_NOAUTH=$NOAUTH HTTP_AUTH=$AUTH HTTP_HEALTHZ=$HEALTHZ HTTP_V1HEALTH=$V1HEALTH"
echo "HTTP_CURL_RC=$NOAUTH_RC/$AUTH_RC/$HEALTHZ_RC/$V1HEALTH_RC"
kill -0 "$GW_PID" 2>/dev/null && pass "gateway process alive" || fail "gateway process exited"
cat /tmp/gateway.log
if [ "$AUTH" != 200 ]; then
  setpriv --reuid=claw --regid=claw --groups=993 python3 - <<'PY'
import json,socket
s=socket.socket(socket.AF_UNIX)
s.settimeout(15)
s.connect('/run/claw-agent/runtime.control.sock')
s.sendall((json.dumps({'version':1,'principal':'operator','op':'runtime','run_id':'','body':{'resource_profile':'diagnostic'}})+'\n').encode())
print('GATEWAY_DEBUG_HOST_TYPE',json.loads(s.recv(65535)).get('type'))
PY
fi
LOCAL_PORT=49273 FSQ_GATEWAY_LISTEN_STATE=/tmp/primary-gateway-listen sh -c 'echo 127.0.0.1:18085 >/tmp/primary-gateway-listen; exec /usr/local/bin/fsq-gateway-tunnel' >/tmp/gateway-tunnel.log 2>&1 &
TUNNEL_PID=$!
for _ in $(seq 1 50); do
  timeout 1 bash -c 'exec 3<>/dev/tcp/127.0.0.1/49273' 2>/dev/null && break
  sleep 0.1
done
TUNNEL_AUTH=000
for _ in $(seq 1 50); do
  TUNNEL_AUTH=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:49273/v1/runtime 2>/tmp/http-tunnel.err)
  [ "$TUNNEL_AUTH" = 200 ] && break
  sleep 0.1
done
echo "GATEWAY_TUNNEL_HTTP=$TUNNEL_AUTH"
[ "$TUNNEL_AUTH" = 200 ] && pass "gateway discovered-port tunnel" || { fail "gateway tunnel $TUNNEL_AUTH"; cat /tmp/gateway-tunnel.log; }
kill "$TUNNEL_PID" 2>/dev/null || true
wait "$TUNNEL_PID" 2>/dev/null || true
section "port collision fallback and address discovery"
setpriv --reuid=claw --regid=claw --groups=993 env HOME=/var/lib/claw-agent FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_LISTEN=127.0.0.1:18085 FSQ_RESOURCE_PROFILE=diagnostic /opt/fsq-claw/bin/claw-gateway >/tmp/gateway-user-check.log 2>&1 &
USER_CHECK_PID=$!
USER_CHECK_AUTH=000
for _ in $(seq 1 100); do
  USER_CHECK_AUTH=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18085/v1/runtime 2>/tmp/http-user-check.err)
  [ "$USER_CHECK_AUTH" = 200 ] && break
  sleep 0.1
done
kill "$USER_CHECK_PID" 2>/dev/null || true
wait "$USER_CHECK_PID" 2>/dev/null || true
cp /tmp/gateway-user-check.log "$OUT/gateway-user-check.log" 2>/dev/null || true
echo "GATEWAY_SERVICE_USER_HTTP=$USER_CHECK_AUTH"
[ "$USER_CHECK_AUTH" = 200 ] && pass "gateway service user HTTP" || fail "gateway service user $USER_CHECK_AUTH"
FALLBACK_DIR=/run/claw-agent-fallback
mkdir -p "$FALLBACK_DIR"
chown claw:claw "$FALLBACK_DIR"
chmod 700 "$FALLBACK_DIR"
setpriv --reuid=claw --regid=claw --groups=993 timeout 20 python3 -c 'import socket,time;s=socket.socket();s.bind(("127.0.0.1",49271));s.listen();print("LISTENER_READY",flush=True);time.sleep(15)' >/tmp/gateway-blocker.log 2>&1 &
BLOCKER_PID=$!
for _ in $(seq 1 100); do grep -q LISTENER_READY /tmp/gateway-blocker.log 2>/dev/null && break; sleep 0.1; done
grep -q LISTENER_READY /tmp/gateway-blocker.log || fail "port blocker did not bind"
setpriv --reuid=claw --regid=claw --groups=993 env HOME=/var/lib/claw-agent FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_LISTEN=127.0.0.1:49271 FSQ_GATEWAY_LISTEN_STATE="$FALLBACK_DIR/gateway-listen" FSQ_RESOURCE_PROFILE=diagnostic /opt/fsq-claw/bin/claw-gateway >/tmp/gateway-fallback.log 2>&1 &
FALLBACK_PID=$!
for _ in $(seq 1 150); do [ -s "$FALLBACK_DIR/gateway-listen" ] && break; sleep 0.1; done
LISTEN_ADDR=$(cat "$FALLBACK_DIR/gateway-listen" 2>/dev/null || true)
LISTEN_PORT=${LISTEN_ADDR##*:}
LISTEN_MODE=$(stat -c %a "$FALLBACK_DIR/gateway-listen" 2>/dev/null || echo missing)
FALLBACK_AUTH=000
for _ in $(seq 1 30); do
  FALLBACK_AUTH=$(http_code -H "Authorization: Bearer $TOKEN" "http://$LISTEN_ADDR/v1/runtime" 2>/tmp/http-fallback.err)
  [ "$FALLBACK_AUTH" = 200 ] && break
  sleep 0.2
done
echo "GATEWAY_FALLBACK_ADDR=$LISTEN_ADDR GATEWAY_FALLBACK_MODE=$LISTEN_MODE HTTP_FALLBACK=$FALLBACK_AUTH"
cat /tmp/http-body 2>/dev/null || true
cat /tmp/gateway-fallback.log 2>/dev/null || true
cp /tmp/gateway-fallback.log "$OUT/gateway-fallback.log" 2>/dev/null || true
cp /tmp/http-body "$OUT/fallback-http-body.txt" 2>/dev/null || true
[ "$LISTEN_PORT" -ge 49272 ] && [ "$LISTEN_PORT" -le 49367 ] && pass "gateway avoids occupied preferred port" || fail "gateway fallback address $LISTEN_ADDR"
[ "$LISTEN_MODE" = 600 ] && pass "gateway listen file mode 0600" || fail "gateway listen file mode $LISTEN_MODE"
[ "$FALLBACK_AUTH" = 200 ] && pass "gateway fallback token 200" || fail "gateway fallback $FALLBACK_AUTH"
LOCAL_PORT=49273 FSQ_GATEWAY_LISTEN_STATE="$FALLBACK_DIR/gateway-listen" fsq-gateway-tunnel >/tmp/gateway-fallback-tunnel.log 2>&1 &
TUNNEL_PID=$!
for _ in $(seq 1 50); do
  timeout 1 bash -c 'exec 3<>/dev/tcp/127.0.0.1/49273' 2>/dev/null && break
  sleep 0.1
done
TUNNEL_AUTH=000
for _ in $(seq 1 50); do
  TUNNEL_AUTH=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:49273/v1/runtime 2>/tmp/http-tunnel.err)
  [ "$TUNNEL_AUTH" = 200 ] && break
  sleep 0.1
done
echo "GATEWAY_FALLBACK_TUNNEL_HTTP=$TUNNEL_AUTH"
[ "$TUNNEL_AUTH" = 200 ] && pass "gateway fallback discovered-port tunnel" || { fail "gateway fallback tunnel $TUNNEL_AUTH"; cat /tmp/gateway-fallback-tunnel.log; }
kill "$TUNNEL_PID" "$FALLBACK_PID" "$BLOCKER_PID" 2>/dev/null || true
wait "$FALLBACK_PID" 2>/dev/null || true
wait "$BLOCKER_PID" 2>/dev/null || true
setpriv --reuid=claw --regid=claw --groups=993 env HOME=/var/lib/claw-agent FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_LISTEN=127.0.0.1:49271 FSQ_GATEWAY_LISTEN_STATE="$FALLBACK_DIR/gateway-listen" FSQ_RESOURCE_PROFILE=diagnostic /opt/fsq-claw/bin/claw-gateway >/tmp/gateway-restart.log 2>&1 &
RESTART_PID=$!
for _ in $(seq 1 100); do [ "$(cat "$FALLBACK_DIR/gateway-listen" 2>/dev/null)" = 127.0.0.1:49271 ] && break; sleep 0.1; done
RESTART_AUTH=$(http_code -H "Authorization: Bearer $TOKEN" http://127.0.0.1:49271/v1/runtime 2>/tmp/http-restart.err)
echo "GATEWAY_RECOVERY_ADDR=$(cat "$FALLBACK_DIR/gateway-listen" 2>/dev/null) HTTP_RECOVERY=$RESTART_AUTH"
[ "$RESTART_AUTH" = 200 ] && pass "gateway recovers previous preferred port" || fail "gateway recovered port $RESTART_AUTH"
kill "$RESTART_PID" 2>/dev/null || true
wait "$RESTART_PID" 2>/dev/null || true
cp /tmp/gateway-restart.log "$OUT/gateway-restart.log" 2>/dev/null || true
for invalid_port in 0 not-a-port 65536; do
  if LOCAL_PORT="$invalid_port" fsq-gateway-tunnel >/tmp/gateway-tunnel-invalid.log 2>&1; then
    fail "gateway tunnel accepted invalid local port $invalid_port"
  else
    pass "gateway tunnel rejects local port $invalid_port"
  fi
done
wait "$TUNNEL_PID" 2>/dev/null || true
wait "$FALLBACK_PID" 2>/dev/null || true
wait "$BLOCKER_PID" 2>/dev/null || true
cp /tmp/gateway-fallback.log "$OUT/gateway-fallback.log" 2>/dev/null || true

tail -3 /tmp/http-auth.err 2>/dev/null || true
[ "$NOAUTH" = 401 ] && pass "gateway noauth 401" || fail "gateway noauth $NOAUTH"
[ "$AUTH" = 200 ] && pass "gateway token 200" || fail "gateway token $AUTH"
[ "$HEALTHZ" = 404 ] && pass "healthz 404" || fail "healthz $HEALTHZ"
[ "$V1HEALTH" = 404 ] && pass "v1health 404" || fail "v1health $V1HEALTH"

section "health probe"
setpriv --reuid=claw --regid=claw --groups=993 env HOME=/var/lib/claw-agent CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw timeout 30 /opt/fsq-claw/board/health-probe.sh --json --claw /opt/fsq-claw/bin/claw --gateway-addr 127.0.0.1:18085 --agent-socket /run/robotd-agent.sock --data-root /var/lib/claw-agent >/tmp/health.ndjson 2>&1
HEALTH_RC=$?
HEALTH_PASS=$(grep -c '"status":"pass"' /tmp/health.ndjson 2>/dev/null || echo 0)
echo "HEALTH_RC=$HEALTH_RC HEALTH_PASS=$HEALTH_PASS"
tail -8 /tmp/health.ndjson
[ "$HEALTH_PASS" -ge 4 ] && { pass "health has at least 4 passing probes"; echo "HEALTH_MIN_PASS=1"; } || fail "health has $HEALTH_PASS passing probes"

section "manual service smoke (real kernel, no systemd)"
mkdir -p /run/samba /run/cups /run/sshd
testparm -s >/tmp/testparm.out 2>&1; TESTPARM_RC=$?
echo "TESTPARM_RC=$TESTPARM_RC"; tail -4 /tmp/testparm.out
rc_check testparm 0 "$TESTPARM_RC"
timeout 15 /usr/sbin/smbd --foreground --no-process-group >/tmp/smbd.log 2>&1 &
SMB_PID=$!
sleep 5
if kill -0 "$SMB_PID" 2>/dev/null; then SMBD_START=1; else SMBD_START=0; fi
echo "SMBD_PID=$SMB_PID SMBD_START=$SMBD_START"
tail -5 /tmp/smbd.log
tail -10 /var/log/samba/log.smbd 2>/dev/null || true
[ "$SMBD_START" = 1 ] && pass "smbd process" || fail "smbd process"
SMBD_PORT=0
for p in 01BD 008B; do grep -q ":$p" /proc/net/tcp /proc/net/tcp6 2>/dev/null && SMBD_PORT=1; done
echo "SMBD_PORT=$SMBD_PORT"
if command -v smbclient >/dev/null 2>&1; then
  timeout 10 smbclient -L 127.0.0.1 -N >/tmp/smbclient.out 2>&1; SMBC_RC=$?
  echo "SMBCLIENT_RC=$SMBC_RC"; tail -5 /tmp/smbclient.out
  [ "$SMBC_RC" = 0 ] && pass "smbclient list" || fail "smbclient list $SMBC_RC"
else
  echo "SMBCLIENT_RC=missing (not installed in image; informational)"
fi
timeout -k 2 15 /usr/sbin/nmbd --foreground --no-process-group >/tmp/nmbd.log 2>&1 &
NMB_PID=$!
sleep 5
if kill -0 "$NMB_PID" 2>/dev/null; then NMBD_START=1; else NMBD_START=0; fi
echo "NMBD_PID=$NMB_PID NMBD_START=$NMBD_START"
tail -5 /tmp/nmbd.log
[ "$NMBD_START" = 1 ] && pass "nmbd process" || fail "nmbd process"
NMB_PORT=0
for p in 0089 008A; do grep -q ":$p" /proc/net/udp /proc/net/udp6 2>/dev/null && NMB_PORT=1; done
echo "NMB_PORT=$NMB_PORT"
timeout 15 /usr/sbin/cupsd -f >/tmp/cupsd.log 2>&1 &
CUPS_PID=$!
sleep 2
if kill -0 "$CUPS_PID" 2>/dev/null; then CUPS_START=1; else CUPS_START=0; fi
echo "CUPS_PID=$CUPS_PID CUPS_START=$CUPS_START"
tail -5 /tmp/cupsd.log
[ "$CUPS_START" = 1 ] && pass "cupsd process" || fail "cupsd process"
timeout 15 /usr/sbin/sshd -D -e -f /etc/ssh/sshd_config >/tmp/sshd.log 2>&1 &
SSH_PID=$!
sleep 5
if kill -0 "$SSH_PID" 2>/dev/null; then SSH_START=1; else SSH_START=0; fi
echo "SSHD_PID=$SSH_PID SSHD_START=$SSH_START"
tail -5 /tmp/sshd.log
[ "$SSH_START" = 1 ] && pass "sshd process" || fail "sshd process"
if grep -q ':0277' /proc/net/tcp /proc/net/tcp6 2>/dev/null; then CUPS_PORT=1; else CUPS_PORT=0; fi
echo "CUPS_PORT=$CUPS_PORT"
# service wrappers are bounded by timeout(1); no blocking cleanup here

section "fresh data-root simulation"
FB=/tmp/claw-firstboot
rm -rf "$FB"
mkdir -p "$FB/memory" "$FB/logs" "$FB/tmp" "$FB/.config/claw"
chmod 700 "$FB/memory" "$FB/logs" "$FB/tmp"
cp /var/lib/claw-agent/.config/claw/config.toml "$FB/.config/claw/config.toml" 2>/dev/null || true
HOME="$FB" /opt/fsq-claw/bin/claw status >/tmp/firstboot-status.out 2>&1
FB_STATUS=$?
HOME="$FB" /opt/fsq-claw/bin/claw restart-state --data-dir "$FB/memory" >/tmp/firstboot-state.out 2>&1
FB_STATE=$?
HOME="$FB" /opt/fsq-claw/bin/claw restart-permit --data-dir "$FB/memory" >/tmp/firstboot-permit.out 2>&1
FB_PERMIT=$?
echo "FIRSTBOOT_STATUS_RC=$FB_STATUS FIRSTBOOT_STATE_RC=$FB_STATE FIRSTBOOT_PERMIT_RC=$FB_PERMIT"
[ "$FB_STATUS" -eq 0 ] && pass "first-boot status" || fail "first-boot status $FB_STATUS"
[ "$FB_PERMIT" -eq 1 ] && pass "first-boot permit fail-closed" || fail "first-boot permit $FB_PERMIT"

section "platform availability (informational)"
for d in /dev/video0 /dev/rknpu /dev/rknpu2 /dev/ttyFIQ0; do [ -e "$d" ] && echo "$d=present" || echo "$d=absent"; done
[ -e /dev/video0 ] && echo "CAMERA_DEVICE=present" || echo "CAMERA_DEVICE=absent"
command -v wpctl >/dev/null 2>&1 && echo "WPCTL=present" || echo "WPCTL=absent"
command -v nmcli >/dev/null 2>&1 && echo "NMCLI=present" || echo "NMCLI=absent"

cp /tmp/gateway.log "$OUT/gateway.log" 2>/dev/null || true
cp /tmp/claw-serve.log "$OUT/claw-serve.log" 2>/dev/null || true
cp /tmp/robotd.log "$OUT/robotd.log" 2>/dev/null || true
kill "$GW_PID" "$CLAW_PID" "$ROBOT_PID" 2>/dev/null || true
wait 2>/dev/null || true
sync
echo "GUEST_SUITE_RC=$FAIL"
echo "GUEST_SUITE_DONE"
exit "$FAIL"
