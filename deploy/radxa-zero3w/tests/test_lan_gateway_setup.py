from __future__ import annotations

import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SETUP = ROOT / "image/overlay/usr/local/sbin/fsq-lan-gateway-setup"
WAIT = ROOT / "image/overlay/usr/local/sbin/fsq-gateway-wait-address"

if os.name == "nt":
    raise unittest.SkipTest("POSIX shell integration requires WSL or Linux")


class LanGatewaySetupTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="fsq-lan-test-")
        self.base = Path(self.temp.name)
        self.config = self.base / "config"
        self.config.mkdir()
        self.bin = self.base / "bin"
        self.bin.mkdir()
        self.calls = self.base / "systemctl.calls"
        self.env_file = self.config / "gateway.env"
        self.write_env("127.0.0.1:49271")
        self.write_mock(
            "ip",
            """#!/bin/sh
case "$*" in
  '-4 -o address show scope global') printf '%s\\n' "$FSQ_TEST_ADDRS" ;;
  '-4 route show dev '*)
    interface=$5
    eval "routes=\\${FSQ_TEST_ROUTES_$interface:-}"
    printf '%s\\n' "$routes"
    ;;
  *) echo "unexpected ip arguments: $*" >&2; exit 2 ;;
esac
""",
        )
        self.write_mock(
            "systemctl",
            """#!/bin/sh
printf '%s\\n' "$*" >> "$FSQ_TEST_CALLS"
if [ "${FSQ_TEST_STOP_FAIL:-0}" = 1 ] && [ "$1" = stop ]; then exit 1; fi
if [ "${FSQ_TEST_START_FAIL:-0}" = 1 ] && [ "$1" = start ]; then exit 1; fi
""",
        )
        self.write_mock(
            "cp",
            """#!/bin/sh
if [ "${FSQ_TEST_CP_FAIL:-0}" = 1 ]; then exit 1; fi
exec /usr/bin/cp "$@"
""",
        )
        self.write_mock(
            "install",
            """#!/bin/sh
args=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|-g) shift 2 ;;
    *) args="$args '$1'"; shift ;;
  esac
done
eval "exec /usr/bin/install $args"
""",
        )
        self.write_mock(
            "openssl",
            """#!/bin/sh
if [ "${FSQ_TEST_OPENSSL_FAIL:-0}" = 1 ]; then exit 1; fi
exec /usr/bin/openssl "$@"
""",
        )
        self.environment = os.environ.copy()
        self.environment.update(
            {
                "PATH": f"{self.bin}:/usr/bin:/bin",
                "FSQ_LAN_CONFIG_DIR": str(self.config),
                "FSQ_LAN_LOCK_FILE": str(self.base / "gateway.lock"),
                "FSQ_LAN_WAIT_SECONDS": "0",
                "FSQ_TEST_CALLS": str(self.calls),
                "FSQ_TEST_ADDRS": (
                    "2: docker0 inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\n"
                    "3: eth0 inet 10.0.2.15/24 brd 10.0.2.255 scope global eth0"
                ),
                "FSQ_TEST_ROUTES_docker0": "172.17.0.0/16 proto kernel scope link src 172.17.0.1",
                "FSQ_TEST_ROUTES_eth0": "10.0.2.0/24 proto kernel scope link src 10.0.2.15",
            }
        )

    def tearDown(self) -> None:
        self.temp.cleanup()

    def write_mock(self, name: str, content: str) -> None:
        path = self.bin / name
        path.write_text(content, encoding="utf-8")
        path.chmod(0o755)

    def write_env(self, listen: str) -> None:
        self.env_file.write_text(
            "FSQ_GATEWAY_TOKEN=fixture-token\n"
            f"FSQ_GATEWAY_LISTEN={listen}\n"
            "FSQ_GATEWAY_TLS_CERT=/etc/fsq-claw/gateway.crt\n"
            "FSQ_GATEWAY_TLS_KEY=/etc/fsq-claw/gateway.key\n",
            encoding="utf-8",
        )

    def run_setup(self, *args: str, check: bool = True, **updates: str) -> subprocess.CompletedProcess[str]:
        environment = self.environment | updates
        result = subprocess.run(
            [str(SETUP), *args], env=environment, text=True, capture_output=True, timeout=20
        )
        if check and result.returncode != 0:
            self.fail(f"setup failed: {result.returncode}: {result.stderr}")
        return result

    def calls_text(self) -> str:
        return self.calls.read_text(encoding="utf-8") if self.calls.exists() else ""

    def test_selects_physical_lan_and_ignores_unchanged_refresh(self) -> None:
        self.run_setup()
        first = self.env_file.read_text(encoding="utf-8")
        self.assertIn("FSQ_GATEWAY_LISTEN=10.0.2.15:8443", first)
        self.assertNotIn("172.17.0.1", first)
        certificate = self.value("FSQ_GATEWAY_TLS_CERT")
        key = self.value("FSQ_GATEWAY_TLS_KEY")
        self.assertEqual(stat.S_IMODE(Path(key).stat().st_mode), 0o600)
        original = Path(certificate).read_bytes()
        self.run_setup("--refresh")
        self.assertEqual(Path(certificate).read_bytes(), original)
        self.assertEqual(self.calls_text(), "")
        self.assertEqual(self.value("FSQ_GATEWAY_TLS_CERT"), certificate)

    def test_address_change_stops_then_atomically_activates_new_profile(self) -> None:
        self.run_setup()
        old_certificate = self.value("FSQ_GATEWAY_TLS_CERT")
        self.environment["FSQ_TEST_ADDRS"] = (
            "3: eth0 inet 10.0.2.16/24 brd 10.0.2.255 scope global dynamic eth0"
        )
        self.environment["FSQ_TEST_ROUTES_eth0"] = (
            "10.0.2.0/24 proto kernel scope link src 10.0.2.16"
        )
        self.run_setup("--refresh")
        self.assertEqual(self.calls_text().splitlines(), ["stop claw-gateway.service", "start claw-gateway.service"])
        certificate = Path(self.value("FSQ_GATEWAY_TLS_CERT"))
        self.assertNotEqual(certificate.read_bytes(), old_certificate)
        self.assertTrue(Path(old_certificate).exists())
        san = subprocess.run(
            ["/usr/bin/openssl", "x509", "-noout", "-ext", "subjectAltName", "-in", str(certificate)],
            check=True, text=True, capture_output=True,
        ).stdout
        self.assertIn("IP Address:10.0.2.16", san)
        self.assertTrue(Path(old_certificate).exists())

    def test_generation_failure_preserves_profile_and_does_not_stop_gateway(self) -> None:
        self.run_setup()
        before = self.env_file.read_bytes()
        self.run_setup("--refresh", check=False, FSQ_TEST_OPENSSL_FAIL="1", FSQ_TEST_FORCE_RENEW="1")
        self.assertEqual(self.env_file.read_bytes(), before)
        self.assertEqual(self.calls_text(), "")
        self.assertFalse(any(self.config.glob(".lan-setup.*")))

    def test_stop_failure_preserves_profile_and_certificate(self) -> None:
        self.run_setup()
        before = self.env_file.read_bytes()
        certificate = Path(self.value("FSQ_GATEWAY_TLS_CERT"))
        before_certificate = certificate.read_bytes()
        self.environment["FSQ_TEST_ADDRS"] = (
            "3: eth0 inet 10.0.2.16/24 brd 10.0.2.255 scope global eth0"
        )
        self.environment["FSQ_TEST_ROUTES_eth0"] = (
            "10.0.2.0/24 proto kernel scope link src 10.0.2.16"
        )
        self.run_setup("--refresh", check=False, FSQ_TEST_STOP_FAIL="1")
        self.assertEqual(self.env_file.read_bytes(), before)
        self.assertEqual(certificate.read_bytes(), before_certificate)
        self.assertEqual(self.calls_text().splitlines(), ["stop claw-gateway.service"])
        self.assertFalse(any(self.config.glob(".lan-setup.*")))

    def test_concurrent_refresh_keeps_matching_key_and_certificate(self) -> None:
        self.run_setup()
        self.environment["FSQ_TEST_ADDRS"] = (
            "3: eth0 inet 10.0.2.16/24 brd 10.0.2.255 scope global eth0"
        )
        self.environment["FSQ_TEST_ROUTES_eth0"] = (
            "10.0.2.0/24 proto kernel scope link src 10.0.2.16"
        )
        with subprocess.Popen([str(SETUP), "--refresh"], env=self.environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as first:
            second = subprocess.run([str(SETUP), "--refresh"], env=self.environment, capture_output=True, text=True, timeout=20)
            stdout, stderr = first.communicate(timeout=20)
        self.assertEqual(first.returncode, 0, stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        result = subprocess.run(
            ["/usr/bin/openssl", "x509", "-noout", "-modulus", "-in", self.value("FSQ_GATEWAY_TLS_CERT")],
            capture_output=True, check=True,
        ).stdout
        key = subprocess.run(
            ["/usr/bin/openssl", "rsa", "-noout", "-modulus", "-in", self.value("FSQ_GATEWAY_TLS_KEY")],
            capture_output=True, check=True,
        ).stdout
        self.assertEqual(result, key)

    def test_backup_failure_keeps_gateway_running(self) -> None:
        self.run_setup()
        self.run_setup("--refresh", check=False, FSQ_TEST_CP_FAIL="1")
        self.assertNotIn("stop claw-gateway.service", self.calls_text())

    def test_start_failure_attempts_recovery(self) -> None:
        self.run_setup()
        before = self.env_file.read_bytes()
        key = Path(self.value("FSQ_GATEWAY_TLS_KEY"))
        cert = Path(self.value("FSQ_GATEWAY_TLS_CERT"))
        old_key, old_cert = key.read_bytes(), cert.read_bytes()
        self.environment["FSQ_TEST_ADDRS"] = "3: eth0 inet 10.0.2.16/24 brd 10.0.2.255 scope global eth0"
        self.environment["FSQ_TEST_ROUTES_eth0"] = "10.0.2.0/24 proto kernel scope link src 10.0.2.16"
        self.run_setup("--refresh", check=False, FSQ_TEST_START_FAIL="1")
        self.assertEqual(self.calls_text().splitlines(), ["stop claw-gateway.service", "start claw-gateway.service", "start claw-gateway.service"])
        self.assertEqual(self.env_file.read_bytes(), before)
        self.assertEqual(key.read_bytes(), old_key)
        self.assertEqual(cert.read_bytes(), old_cert)
        self.assertFalse(any(self.config.glob(".lan-setup.*")))

    def test_wait_accepts_unknown_interface_state_and_rejects_absence(self) -> None:
        self.write_env("10.0.2.15:8443")
        result = subprocess.run([str(WAIT)], env=self.environment, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write_env("10.0.2.99:8443")
        self.environment["FSQ_LAN_WAIT_SECONDS"] = "0"
        result = subprocess.run([str(WAIT)], env=self.environment, capture_output=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)

    def value(self, name: str) -> str:
        for line in self.env_file.read_text(encoding="utf-8").splitlines():
            if line.startswith(name + "="):
                return line.split("=", 1)[1]
        self.fail(f"missing {name}")


if __name__ == "__main__":
    unittest.main()
