"""Exercise build-input paths and exclusion without compiling Rust or using a device."""

from pathlib import Path
import hashlib
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest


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
    rustc)
        printf '%s\n' "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER-}" \
            "CC_x86_64_unknown_linux_gnu=${CC_x86_64_unknown_linux_gnu-}" \
            "AR_x86_64_unknown_linux_gnu=${AR_x86_64_unknown_linux_gnu-}" > "$CLAW_TEST_CARGO_ENV"
        exit 48;;
    *) exit 49;;
esac
''')
        environment = self.environment.copy()
        environment.update(MICRODUCK_X86_64_CC=str(self.bin / "fsq-deploy-x86_64-cc"),
                           MICRODUCK_X86_64_AR="fixture-host-ar", MICRODUCK_X86_64_LOADER="",
                           MICRODUCK_AARCH64_QEMU=str(self.bin / "qemu"),
                           CLAW_TEST_CARGO_ENV=str(cargo_environment))
        environment.pop("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", None)
        for target in ("aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"):
            with self.subTest(target=target):
                cargo_environment.unlink(missing_ok=True)
                environment["MICRODUCK_BUILD_DIR"] = str(self.root / target)
                result = subprocess.run(["sh", str(self.repo / "scripts/check-microduck-linux.sh"), target],
                                        env=environment, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 48, result.stderr)
                values = dict(line.split("=", 1) for line in cargo_environment.read_text().splitlines())
                self.assertEqual(values.get("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER"),
                                 environment["MICRODUCK_X86_64_CC"])
                self.assertEqual(values.get("CC_x86_64_unknown_linux_gnu"), environment["MICRODUCK_X86_64_CC"])
                self.assertEqual(values.get("AR_x86_64_unknown_linux_gnu"), environment["MICRODUCK_X86_64_AR"])


if __name__ == "__main__":
    if not sys.platform.startswith("linux"):
        raise SystemExit("Microduck build cache contracts require Linux")
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(BuildCacheContracts)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() and result.testsRun > 0 and not result.skipped else 1)
