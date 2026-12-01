"""Exercise build-input paths and exclusion without compiling Rust or using a device."""

from pathlib import Path
import hashlib
import importlib.util
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock


class BuildCacheContracts(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="claw-build-cache-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.repo = self.root / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        source = Path(__file__).resolve().parents[2] / "scripts/check-microduck-linux.sh"
        shutil.copyfile(source, self.repo / "scripts/check-microduck-linux.sh")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.capture = self.root / "compiler-args"
        self.compiler = '#!/bin/sh\nprintf "%s\\n" "$0" "$@" > "$CLAW_TEST_COMPILER_ARGS"\nexit 47\n'
        for name in ("fsq-deploy-aarch64-cc", "fsq-deploy-aarch64-ar"):
            self.executable(self.bin / name, self.compiler)
        self.executable(self.bin / "cargo", '#!/bin/sh\ncase "$1" in --version) printf "fixture cargo\\n";; fetch) exit 0;; tree) printf \'libsqlite3-sys feature "unlock_notify"\\n\';; *) exit 48;; esac\n')
        self.executable(self.bin / "rustc", '#!/bin/sh\nprintf "fixture rustc\\n"\n')
        self.sdk = self.make_sdk("sdk")
        self.sysroot = self.root / "rust"
        (self.sysroot / "lib/rustlib/aarch64-unknown-linux-gnu/lib").mkdir(parents=True)
        archive = self.root / "cargo/registry/cache/fixture/libsqlite3-sys-0.37.0.crate"
        archive.parent.mkdir(parents=True)
        with tarfile.open(archive, "w:gz") as stream:
            for name, body in (("sqlite3.c", b"/* cache path fixture */\n"),
                               ("sqlite3.h", b'#define SQLITE_VERSION "3.51.3"\n')):
                entry = tarfile.TarInfo("libsqlite3-sys-0.37.0/sqlite3/" + name)
                entry.size = len(body)
                stream.addfile(entry, io.BytesIO(body))
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.repo / "Cargo.lock").write_text('[[package]]\nname = "libsqlite3-sys"\nversion = "0.37.0"\nchecksum = "' + checksum + '"\n')
        self.environment = os.environ.copy()
        self.environment.update(PATH=str(self.bin) + ":/usr/bin:/bin", CARGO_HOME=str(self.root / "cargo"),
                                CARGO_TARGET_DIR=str(self.root / "target"), MICRODUCK_DEPLOY_SDK=str(self.sdk),
                                MICRODUCK_AARCH64_SDK=str(self.sdk), MICRODUCK_AARCH64_RUST_SYSROOT=str(self.sysroot),
                                CLAW_TEST_COMPILER_ARGS=str(self.capture))
        self.environment.pop("CARGO_ENCODED_RUSTFLAGS", None)

    @staticmethod
    def executable(path, content):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        path.chmod(0o700)

    def make_sdk(self, name):
        sdk = self.root / name
        for path in ("usr/lib/gcc-cross/aarch64-linux-gnu/10/include", "usr/aarch64-linux-gnu/include"):
            (sdk / path).mkdir(parents=True)
        library = sdk / "usr/aarch64-linux-gnu/lib/libc.so.6"
        library.parent.mkdir(parents=True)
        library.touch()
        for binary in ("aarch64-linux-gnu-gcc-10", "aarch64-linux-gnu-ar"):
            self.executable(sdk / "usr/bin" / binary, self.compiler)
        return sdk

    def invoke(self, output, environment=None):
        env = self.environment.copy() if environment is None else environment.copy()
        env["MICRODUCK_BUILD_DIR"] = str(self.root / output)
        self.capture.unlink(missing_ok=True)
        result = subprocess.run(["sh", str(self.repo / "scripts/check-microduck-linux.sh"),
                                 "aarch64-unknown-linux-gnu"], env=env, capture_output=True,
                                text=True, timeout=10)
        return result, self.capture.read_text().splitlines() if self.capture.exists() else []

    def test_output_directory_does_not_change_compiler_or_sqlite_inputs(self):
        runs = [self.invoke(name) for name in ("first-package", "second-package")]
        for result, arguments in runs:
            self.assertEqual(result.returncode, 47, result.stderr)
            self.assertIn("AArch64 compiler: " + str(self.bin / "fsq-deploy-aarch64-cc"), result.stdout)
            self.assertEqual(arguments[0], str(self.bin / "fsq-deploy-aarch64-cc"))
        sources = [next(arg for arg in arguments if arg.endswith("/sqlite3.c")) for _, arguments in runs]
        libraries = [arguments[arguments.index("-o") + 1] for _, arguments in runs]
        self.assertEqual(sources[0], sources[1])
        self.assertEqual(libraries[0], libraries[1])
        for path in sources + libraries:
            self.assertTrue(Path(path).is_relative_to(self.root / "target"), path)

    def test_custom_sdk_and_missing_installed_archiver_keep_private_compiler(self):
        custom = self.make_sdk("custom-sdk")
        for missing_archiver in (False, True):
            with self.subTest(missing_archiver=missing_archiver):
                env = self.environment.copy()
                selected = self.sdk if missing_archiver else custom
                env["MICRODUCK_AARCH64_SDK"] = str(selected)
                if missing_archiver:
                    (self.bin / "fsq-deploy-aarch64-ar").unlink()
                result, arguments = self.invoke("private-package", env)
                self.assertEqual(result.returncode, 47, result.stderr)
                self.assertEqual(arguments[0], str(selected / "usr/bin/aarch64-linux-gnu-gcc-10"))
                self.assertIn("--sysroot=" + str(selected), arguments)
                self.assertIn("-nostdinc", arguments)

    def test_shared_build_cache_rejects_another_writer_before_compilation(self):
        import fcntl

        target = self.root / "target"
        target.mkdir()
        with (target / ".microduck-build.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result, arguments = self.invoke("busy-package")
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn("Microduck build cache is already in use", result.stderr)
            self.assertEqual(arguments, [])

    def test_host_rust_compiler_is_fixed_for_both_deployment_targets(self):
        cargo_environment = self.root / "cargo-environment"
        claw_arguments = self.root / "cargo-claw-arguments"
        gateway_arguments = self.root / "cargo-gateway-arguments"
        compiler = '''#!/bin/sh
output=
while [ "$#" -gt 0 ]; do
    if [ "$1" = -o ]; then shift; output=$1; fi
    shift
done
printf '#!/bin/sh\nexit 0\n' > "$output"
chmod 700 "$output"
'''
        for name in ("fsq-deploy-aarch64-cc", "fsq-deploy-x86_64-cc"):
            self.executable(self.bin / name, compiler)
        self.executable(self.bin / "nm", '#!/bin/sh\nprintf "T %s\\n" sqlite3_libversion sqlite3_sourceid sqlite3_unlock_notify sqlite3_serialize sqlite3_deserialize\n')
        self.executable(self.bin / "qemu", '#!/bin/sh\nexit 0\n')
        self.executable(self.bin / "cargo", '''#!/bin/sh
case "$1" in
    --version) printf 'fixture cargo\n';;
    fetch) exit 0;;
    tree) printf 'libsqlite3-sys feature "unlock_notify"\n';;
    rustc|build)
        if [ -f "$CLAW_TEST_CLAW_ARGS" ]; then
            printf '%s\n' "$@" > "$CLAW_TEST_GATEWAY_ARGS"
            exit 48
        fi
        printf '%s\n' "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER-}" \
            "CC_x86_64_unknown_linux_gnu=${CC_x86_64_unknown_linux_gnu-}" \
            "AR_x86_64_unknown_linux_gnu=${AR_x86_64_unknown_linux_gnu-}" > "$CLAW_TEST_CARGO_ENV"
        printf '%s\n' "$@" > "$CLAW_TEST_CLAW_ARGS"
        exit 0;;
    *) exit 49;;
esac
''')
        environment = self.environment.copy()
        environment.update(MICRODUCK_X86_64_CC=str(self.bin / "fsq-deploy-x86_64-cc"),
                           MICRODUCK_X86_64_AR="fixture-host-ar", MICRODUCK_X86_64_LOADER="",
                           MICRODUCK_AARCH64_QEMU=str(self.bin / "qemu"),
                           CLAW_TEST_CARGO_ENV=str(cargo_environment),
                           CLAW_TEST_CLAW_ARGS=str(claw_arguments),
                           CLAW_TEST_GATEWAY_ARGS=str(gateway_arguments), ORIGIN="poison-origin")
        environment.pop("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", None)
        for target in ("aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"):
            with self.subTest(target=target):
                cargo_environment.unlink(missing_ok=True)
                claw_arguments.unlink(missing_ok=True)
                gateway_arguments.unlink(missing_ok=True)
                environment["MICRODUCK_BUILD_DIR"] = str(self.root / target)
                result = subprocess.run(["sh", str(self.repo / "scripts/check-microduck-linux.sh"), target],
                                        env=environment, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 48, result.stderr)
                values = dict(line.split("=", 1) for line in cargo_environment.read_text().splitlines())
                self.assertEqual(values.get("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER"),
                                 environment["MICRODUCK_X86_64_CC"])
                self.assertEqual(values.get("CC_x86_64_unknown_linux_gnu"), environment["MICRODUCK_X86_64_CC"])
                self.assertEqual(values.get("AR_x86_64_unknown_linux_gnu"), environment["MICRODUCK_X86_64_AR"])
                claw_args = claw_arguments.read_text().splitlines()
                gateway_args = gateway_arguments.read_text().splitlines()
                self.assertEqual(claw_args[0], "rustc", claw_args)
                self.assertEqual(claw_args[claw_args.index("-p") + 1], "claw")
                self.assertEqual(gateway_args[0], "rustc", gateway_args)
                self.assertEqual(gateway_args[gateway_args.index("-p") + 1], "claw-gateway")
                self.assertEqual(gateway_args[gateway_args.index("--bin") + 1], "claw-gateway")
                self.assertEqual(gateway_args[gateway_args.index("--target") + 1], target)
                self.assertEqual(gateway_args[gateway_args.index("--profile") + 1], "embedded-release")
                self.assertEqual(gateway_args[gateway_args.index("--") + 1:],
                                 ["-C", "link-arg=-Wl,-rpath,$ORIGIN/../lib/claw"])


class NativeVerificationCacheContracts(unittest.TestCase):
    def setUp(self):
        module_path = Path(__file__).resolve().parents[2] / "scripts/verification-cache.py"
        spec = importlib.util.spec_from_file_location("verification_cache", module_path)
        self.cache = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.cache)
        temporary = tempfile.TemporaryDirectory(prefix="claw-native-cache-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.control, self.native = self.root / "control", self.root / "native"
        (self.control / "cargo").mkdir(parents=True)
        (self.control / "target").mkdir()
        self.native.mkdir()
        self.repository = "/fixture/repository"
        self.owner = "fsq-claw-verification-cache-v1\n/fixture/repository\n/fixture/cache\n"
        (self.control / self.cache.OWNER).write_text(self.owner)
        self.source = self.control / "target/artifact"
        self.source.write_bytes(b"cached artifact")
        self.receipt = self.root / "receipt.json"

    def migrate(self):
        return self.cache.migrate(self.control, self.native, self.repository,
                                  "/fixture/cache", "fixture-cache", self.receipt)

    def test_migration_preserves_actual_bytes_mode_and_subsecond_time(self):
        self.source.chmod(0o700)
        os.utime(self.source, ns=(1700000000123456789, 1700000000123456789))
        result = self.migrate()
        destination = self.native / "target/artifact"
        self.assertEqual(destination.read_bytes(), b"cached artifact")
        self.assertEqual(destination.stat().st_mtime_ns, 1700000000123456789)
        self.assertEqual(destination.stat().st_mode & 0o777, 0o700)
        self.assertFalse((self.control / "target").exists())
        self.assertEqual(result["files"], 1)
        self.assertEqual(result["combined_bytes"], self.cache.size(self.control, self.native))
        self.cache.validate_native(self.control, self.native)

    def test_single_copy_over_quota_preserves_the_recovery_source(self):
        self.source.write_bytes(b"x" * 100000)
        with mock.patch.object(self.cache, "BUDGET", 150000):
            with self.assertRaisesRegex(ValueError, "exceeding"):
                self.migrate()
        self.assertEqual(self.source.read_bytes(), b"x" * 100000)
        self.assertFalse((self.native / "target/artifact").exists())
        self.assertFalse((self.control / self.cache.VOLUME).exists())

    def test_interruption_after_copy_publication_resumes_without_recopied_data(self):
        original = self.cache.os.replace

        def interrupt(source, destination):
            original(source, destination)
            if Path(source).name == self.cache.TRANSFER:
                raise OSError("interrupted after publishing the verified copy")

        with mock.patch.object(self.cache.os, "replace", side_effect=interrupt):
            with self.assertRaisesRegex(OSError, "interrupted"):
                self.migrate()
        self.assertTrue(self.source.exists())
        self.assertEqual((self.native / "target/artifact").read_bytes(), self.source.read_bytes())
        with mock.patch.object(self.cache.shutil, "copyfileobj", side_effect=AssertionError("duplicate copy")):
            self.assertEqual(self.migrate()["files"], 1)
        self.assertFalse((self.control / self.cache.MIGRATING).exists())

    def test_journal_sync_failure_keeps_source_until_explicit_resume(self):
        original = self.cache.os.fsync

        def fail_journal(descriptor):
            if Path(os.readlink(f"/proc/self/fd/{descriptor}")).name == self.cache.JOURNAL and os.fstat(descriptor).st_size:
                raise OSError("journal sync failed")
            original(descriptor)

        with mock.patch.object(self.cache.os, "fsync", side_effect=fail_journal):
            with self.assertRaisesRegex(OSError, "journal sync"):
                self.migrate()
        self.assertTrue(self.source.exists())
        self.assertFalse((self.control / self.cache.VOLUME).exists())
        self.migrate()
        self.assertEqual(len((self.control / self.cache.JOURNAL).read_text().splitlines()), 1)

    def test_registered_cache_can_recover_a_missing_final_receipt(self):
        original = self.cache.publish

        def fail_receipt(path, body):
            if path == self.receipt:
                raise OSError("receipt publication failed")
            original(path, body)

        with mock.patch.object(self.cache, "publish", side_effect=fail_receipt):
            with self.assertRaisesRegex(OSError, "receipt publication"):
                self.migrate()
        self.assertTrue((self.control / self.cache.VOLUME).exists())
        self.assertFalse(self.receipt.exists())
        self.assertEqual(self.migrate()["files"], 1)
        self.assertTrue(self.receipt.exists())

    def test_corrupted_migrated_copy_blocks_resume_and_registration(self):
        original = self.cache.publish

        def fail_registration(path, body):
            if path.name == self.cache.VOLUME:
                raise OSError("registration unavailable")
            original(path, body)

        with mock.patch.object(self.cache, "publish", side_effect=fail_registration):
            with self.assertRaises(OSError):
                self.migrate()
        destination = self.native / "target/artifact"
        destination.write_bytes(b"corrupted")
        with self.assertRaisesRegex(ValueError, "migrated file changed"):
            self.migrate()
        destination.unlink()
        with self.assertRaisesRegex(ValueError, "migrated file changed or is missing"):
            self.migrate()
        self.assertFalse((self.control / self.cache.VOLUME).exists())
        self.assertTrue((self.control / self.cache.MIGRATING).exists())

    def test_link_rejection_occurs_before_source_retirement(self):
        (self.control / "target/link").symlink_to(self.source)
        with self.assertRaisesRegex(ValueError, "link or special"):
            self.migrate()
        self.assertTrue(self.source.exists())
        self.assertFalse((self.control / self.cache.VOLUME).exists())

    def test_cache_guard_rejects_wrong_owner_before_running_payload(self):
        self.migrate()
        (self.native / self.cache.OWNER).write_text("wrong owner")
        sentinel = self.root / "must-not-execute"
        result = subprocess.run([sys.executable, "-B", str(Path(__file__).resolve().parents[2] / "scripts/verification-cache.py"),
                                 "run", "--control", str(self.control), "--native", str(self.native), "--",
                                 sys.executable, "-c", f"from pathlib import Path; Path({str(sentinel)!r}).touch()"],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("[NotRun]", result.stderr)
        self.assertFalse(sentinel.exists())

    def test_cache_guard_keeps_native_child_failure_and_literal_arguments(self):
        self.migrate()
        sentinel = self.root / "arguments"
        command = [sys.executable, "-c", f"from pathlib import Path; import sys; Path({str(sentinel)!r}).write_text(repr(sys.argv[1:])); sys.exit(7)",
                   "--control", "literal-value"]
        with mock.patch.object(sys, "argv", ["verification-cache", "run", "--control", str(self.control),
                                            "--native", str(self.native), "--", *command]):
            self.assertEqual(self.cache.main(), 7)
        self.assertEqual(sentinel.read_text(), "['--control', 'literal-value']")

    def test_post_payload_capacity_failure_is_not_reported_as_not_run(self):
        self.migrate()
        artifact = self.native / "target/new-artifact"
        command = [sys.executable, "-c", f"from pathlib import Path; Path({str(artifact)!r}).write_bytes(b'x' * 256)"]
        error = io.StringIO()
        with mock.patch.object(sys, "argv", ["verification-cache", "run", "--control", str(self.control),
                                            "--native", str(self.native), "--", *command]), \
                mock.patch.object(self.cache, "BUDGET", self.cache.size(self.control, self.native) + 64), \
                mock.patch.object(sys, "stderr", error):
            self.assertEqual(self.cache.main(), 1)
        self.assertTrue(artifact.exists())
        self.assertIn("[Fail]", error.getvalue())
        self.assertNotIn("[NotRun]", error.getvalue())


if __name__ == "__main__":
    if not sys.platform.startswith("linux"):
        raise SystemExit("Microduck build cache contracts require Linux")
    suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(case)
                               for case in (BuildCacheContracts, NativeVerificationCacheContracts))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() and result.testsRun > 0 and not result.skipped else 1)
