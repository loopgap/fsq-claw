#!/usr/bin/env python3
"""Local SSH option and tunnel contracts; never connect to a host."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
SSH_DIR = Path(__file__).resolve().parents[1] / "ssh"


class PasswordSshTests(unittest.TestCase):
    def expanded(self, *args):
        result = subprocess.run(
            ["ssh", "-G", *map(str, args)], capture_output=True, text=True, timeout=10
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return dict(line.split(" ", 1) for line in result.stdout.splitlines())

    def assert_password_options(self, options):
        for key, enabled in {
            "pubkeyauthentication": False, "passwordauthentication": True,
            "kbdinteractiveauthentication": True, "batchmode": False,
            "stricthostkeychecking": True, "updatehostkeys": False,
            "controlmaster": False,
        }.items():
            with self.subTest(option=key):
                self.assertIn(options[key], ("yes", "true") if enabled else ("no", "false"))
        self.assertEqual(options["preferredauthentications"], "password,keyboard-interactive")
        self.assertEqual(options["identityagent"], "none")
        self.assertEqual(options["numberofpasswordprompts"], "1")
        self.assertIn(options.get("controlpath"), (None, "none"))

    def test_config(self):
        for host in ("zero3", "radxa-ip"):
            with self.subTest(host=host):
                self.assert_password_options(self.expanded("-F", SSH_DIR / "config.snippet", host))

    def test_tunnel(self):
        self.assertNotEqual(os.name, "nt", "Run dynamic tunnel checks with POSIX Python/Bash (e.g. WSL).")
        bash = shutil.which("bash")
        self.assertIsNotNone(bash, "Bash is required; dynamic tunnel checks are unverified.")
        (ROOT / ".tmp").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="password-ssh-", dir=ROOT / ".tmp") as directory:
            temporary = Path(directory)
            config = temporary / "old-user.fixture"
            config.write_text(
                "Host *\n    SessionType none\n    RequestTTY force\n"
                "    PreferredAuthentications publickey\n    PubkeyAuthentication yes\n"
                "    PasswordAuthentication no\n    KbdInteractiveAuthentication no\n"
                "    IdentityAgent /tmp/old-agent\n    BatchMode yes\n"
                "    StrictHostKeyChecking no\n    UpdateHostKeys yes\n"
                "    NumberOfPasswordPrompts 9\n    ControlMaster auto\n    ControlPath /tmp/old-control\n",
                encoding="utf-8"
            )
            capture = temporary / "argv"
            stub = temporary / "ssh"
            stub.write_text(
                '#!/usr/bin/env bash\nprintf \'%s\\0\' "$@" > "$PASSWORD_SSH_CAPTURE"\n'
                'exit "$PASSWORD_SSH_STATUS"\n', encoding="utf-8"
            )
            stub.chmod(0o700)
            env = {**os.environ, "PATH": str(temporary) + os.pathsep + os.defpath,
                   "PASSWORD_SSH_CAPTURE": str(capture), "PASSWORD_SSH_STATUS": "73"}
            env.pop("LOCAL_PORT", None)
            for host, port in ((None, "49271"), ("operator@board.invalid", "54321"),
                               ("operator@board.invalid", "1"), ("operator@board.invalid", "65535")):
                with self.subTest(host=host, port=port):
                    if host is not None:
                        env["LOCAL_PORT"] = port
                    result = subprocess.run(
                        [bash, str(SSH_DIR / "gateway-tunnel.sh"), *([host] if host else [])],
                        env=env, capture_output=True, text=True, timeout=10
                    )
                    self.assertEqual(result.returncode, 73, result.stderr)
                    args = capture.read_bytes().decode().rstrip("\0").split("\0")
                    self.assertEqual(args[-2], host or "radxa@fsq-test.local")
                    self.assertEqual(args[-3], "--")
                    self.assertEqual(args[-1], f"sudo -n LOCAL_PORT={port} /usr/local/bin/fsq-gateway-tunnel")
                    self.assertEqual(args[args.index("-L") + 1], f"{port}:127.0.0.1:{port}")
                    options = self.expanded("-F", config, *args)
                    self.assert_password_options(options)
                    self.assertIn(options["exitonforwardfailure"], ("yes", "true"))
                    self.assertEqual(options["sessiontype"], "default")
                    self.assertIn(options["requesttty"], ("no", "false"))
            for host in ("-oRegressionProbe=1", "-V"):
                with self.subTest(option_host=host):
                    result = subprocess.run(
                        [bash, str(SSH_DIR / "gateway-tunnel.sh"), host], env=env,
                        capture_output=True, text=True, timeout=10
                    )
                    self.assertEqual(result.returncode, 73, result.stderr)
                    args = capture.read_bytes().decode().rstrip("\0").split("\0")
                    self.assertEqual(args[-3:-1], ["--", host])
                    result = subprocess.run(
                        ["ssh", "-G", "-F", "none", *args], capture_output=True, text=True, timeout=10
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertNotIn("Bad configuration option", result.stderr)
                    self.assertNotIn("OpenSSH", result.stderr)
            for port in ("0", "65536", "abc", "22;exit 0"):
                with self.subTest(invalid_port=port):
                    capture.unlink(missing_ok=True)
                    env["LOCAL_PORT"] = port
                    result = subprocess.run(
                        [bash, str(SSH_DIR / "gateway-tunnel.sh")], env=env,
                        capture_output=True, text=True, timeout=10
                    )
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn("invalid LOCAL_PORT", result.stderr)
                    self.assertFalse(capture.exists(), "SSH ran before rejecting LOCAL_PORT")


if __name__ == "__main__":
    unittest.main()
