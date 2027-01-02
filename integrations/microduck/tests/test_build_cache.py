"""Exercise build-input paths and exclusion without compiling Rust or using a device."""

from pathlib import Path
import hashlib
import importlib.util
import io
import itertools
import json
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
        source = Path(__file__).resolve().parents[3] / "scripts/check-microduck-linux.sh"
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
        archive = self.root / "cargo/registry/cache/fixture/libsqlite3-sys-0.39.1.crate"
        archive.parent.mkdir(parents=True)
        with tarfile.open(archive, "w:gz") as stream:
            for name, body in (("sqlite3.c", b"/* cache path fixture */\n"),
                               ("sqlite3.h", b'#define SQLITE_VERSION "3.54.1"\n')):
                entry = tarfile.TarInfo("libsqlite3-sys-0.39.1/sqlite3/" + name)
                entry.size = len(body)
                stream.addfile(entry, io.BytesIO(body))
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.repo / "Cargo.lock").write_text('[[package]]\nname = "libsqlite3-sys"\nversion = "0.39.1"\nchecksum = "' + checksum + '"\n')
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

    def test_shared_output_rejects_another_cache_before_invalidating_manifest(self):
        import fcntl

        output = self.root / "shared-output"
        manifest = output / "aarch64-unknown-linux-gnu/artifact-manifest.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_text("current writer")
        directory = os.open(output, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, directory)
        fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
        result, arguments = self.invoke(output, dict(self.environment, CARGO_TARGET_DIR=str(self.root / "other-cache")))
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("Microduck package output is already in use", result.stderr)
        self.assertEqual(arguments, [])
        self.assertEqual(manifest.read_text(), "current writer")

    def test_unknown_or_misplaced_profile_fails_before_building(self):
        target = "aarch64-unknown-linux-gnu"
        for args in (("--unknown",), (target, "--microduck"), ("--microduck", "--microduck"),
                     ("--microduck", "unknown"), ("--profile",), ("--profile", ""),
                     ("--microduck", "--profile", "debug", target), (target, "--profile", "release"),
                     ("--profile", "release", "--microduck"),
                     ("--profile", "release", "--profile", "embedded-release")):
            with self.subTest(args=args):
                result = subprocess.run(["sh", str(self.repo / "scripts/check-microduck-linux.sh"), *args],
                                        env=self.environment, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("Usage: check-microduck-linux.sh", result.stderr)
                self.assertFalse((self.root / "target").exists())

    def install_compiler_fixtures(self):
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

    def test_offline_manifest_binds_checked_files_and_expires_on_rebuild(self):
        self.install_compiler_fixtures()
        (self.repo / ".git").mkdir()
        (self.repo / "config.example.toml").write_bytes(b"# template\n")
        self.executable(self.bin / "git", '''#!/bin/sh
case "$*" in
    *status*) echo "$CLAW_TEST_STATUS";;
    *:crates/claw-microduck) printf '%040d\n' 2;;
    *HEAD) printf '%040d\n' 1;;
    *) exit 49;;
esac
''')
        self.executable(self.bin / "cargo", '''#!/bin/sh
echo 'libsqlite3-sys feature "unlock_notify"'
exit "$CLAW_TEST_EXIT"
''')
        self.executable(self.bin / "readelf", '''#!/bin/sh
echo 'Machine: Advanced Micro Devices X86-64
GLIBC_2.31
NEEDED libsqlite3.so.0
Library runpath: [$ORIGIN/../lib/claw]'
''')
        target = "x86_64-unknown-linux-gnu"
        binaries = self.root / "target" / target / "release"
        self.executable(binaries / "claw", '''#!/bin/sh
echo "calling init: ${0%/*}/../lib/claw/libsqlite3.so.0" >&2
echo '--socket --principal --microduck-socket'
''')
        self.executable(binaries / "claw-gateway", '#!/bin/sh\necho "claw-gateway FSQ_GATEWAY_SOCKET FSQ_GATEWAY_PRINCIPAL FSQ_GATEWAY_TOKEN"\n')
        self.executable(binaries / "examples/microduck_observe", '#!/bin/sh\nexit 0\n')
        output = self.root / "packages"
        env = dict(self.environment, MICRODUCK_BUILD_DIR=str(output), CLAW_TEST_STATUS="", CLAW_TEST_EXIT="0",
                   MICRODUCK_X86_64_CC=str(self.bin / "fsq-deploy-x86_64-cc"), MICRODUCK_X86_64_LOADER="")
        for feature in ("linux-embedded", "microduck"):
            options = ["--microduck"] if feature == "microduck" else []
            command = ["sh", self.repo / "scripts/check-microduck-linux.sh", *options, "--profile", "release", target]
            package = (output / "microduck" if options else output) / "release" / target
            path = package / "artifact-manifest.json"
            result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            manifest = json.loads(path.read_bytes())
            self.assertEqual(manifest["commit"], f"{1:040d}")
            self.assertEqual(manifest["variant"], feature)
            self.assertEqual(manifest["profile"], "release")
            self.assertEqual(manifest["target"], target)
            self.assertEqual(manifest["artifactSha256"], hashlib.sha256((package / "bin/claw").read_bytes()).hexdigest())
            self.assertEqual("bin/microduck_observe" in manifest["runtimeFiles"], bool(options))
            self.assertEqual("adapter" in manifest, bool(options))
            for key, parent in (("runtimeFiles", package), ("evidence", package.parent)):
                for name, digest in manifest[key].items():
                    self.assertEqual(digest, hashlib.sha256((parent / name).read_bytes()).hexdigest())
            for status, code in ((" M Cargo.lock", 0), ("", 48)):
                path.write_text("stale")
                result = subprocess.run(command, env=dict(env, CLAW_TEST_STATUS=status, CLAW_TEST_EXIT=str(code)),
                                        capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertFalse(path.exists())

    def test_host_rust_compiler_is_fixed_for_both_deployment_targets(self):
        self.install_compiler_fixtures()
        cargo_environment = self.root / "cargo-environment"
        claw_arguments = self.root / "cargo-claw-arguments"
        gateway_arguments = self.root / "cargo-gateway-arguments"
        probe_arguments = self.root / "cargo-probe-arguments"
        self.executable(self.bin / "cargo", '''#!/bin/sh
case "$1" in
    --version) printf 'fixture cargo\n';;
    fetch) exit 0;;
    tree) printf 'libsqlite3-sys feature "unlock_notify"\n%s\n' "$*";;
    build)
        printf '%s\n' "$@" > "$CLAW_TEST_PROBE_ARGS"
        exit 48;;
    rustc)
        if [ -f "$CLAW_TEST_CLAW_ARGS" ]; then
            printf '%s\n' "$@" > "$CLAW_TEST_GATEWAY_ARGS"
            if [ "$CLAW_TEST_PROFILE" = microduck ]; then exit 0; fi
            exit 48
        fi
        printf '%s\n' "RUSTUP_TOOLCHAIN=$RUSTUP_TOOLCHAIN" "RUSTFLAGS=${RUSTFLAGS-}" \
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER-}" \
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
                           CLAW_TEST_PROBE_ARGS=str(probe_arguments),
                           CLAW_TEST_GATEWAY_ARGS=str(gateway_arguments), ORIGIN="poison-origin")
        environment.pop("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", None)
        environment.pop("MICRODUCK_CI_TOOLCHAIN", None)
        environment["RUSTUP_TOOLCHAIN"] = "ambient-toolchain"
        targets = ("aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu")
        output = self.root / "packages"
        environment["MICRODUCK_BUILD_DIR"] = str(output)
        for target, profile, requested_profile in itertools.product(
                targets, ("linux-embedded", "microduck"), (None, "embedded-release", "release")):
            with self.subTest(target=target, profile=profile, requested_profile=requested_profile):
                cargo_environment.unlink(missing_ok=True)
                claw_arguments.unlink(missing_ok=True)
                gateway_arguments.unlink(missing_ok=True)
                probe_arguments.unlink(missing_ok=True)
                environment["CLAW_TEST_PROFILE"] = profile
                options = ["--microduck"] if profile == "microduck" else []
                if requested_profile:
                    options.extend(["--profile", requested_profile])
                cargo_profile = requested_profile or "embedded-release"
                build_env = environment.copy()
                if target == "aarch64-unknown-linux-gnu" and profile == "linux-embedded" and requested_profile is None:
                    build_env["MICRODUCK_CI_TOOLCHAIN"] = "1.100.1"
                result = subprocess.run(["sh", str(self.repo / "scripts/check-microduck-linux.sh"), *options, target],
                                        env=build_env, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 48, result.stderr)
                directory = output / "microduck" if profile == "microduck" else output
                if cargo_profile == "release":
                    directory /= "release"
                for report in ("tree", "sqlite-features"):
                    self.assertIn("--features " + profile, (directory / f"{report}-{target}.txt").read_text())
                self.assertIn("--features linux-embedded", (output / f"tree-{target}.txt").read_text())
                self.assertEqual(probe_arguments.exists(), profile == "microduck")
                if profile == "microduck":
                    self.assertEqual(probe_arguments.read_text().splitlines(), [
                        "build", "--locked", "-p", "claw-device-bridge", "--example", "microduck_observe",
                        "--target", target, "--profile", cargo_profile,
                    ])
                values = dict(line.split("=", 1) for line in cargo_environment.read_text().splitlines())
                self.assertEqual(values["RUSTUP_TOOLCHAIN"], build_env.get("MICRODUCK_CI_TOOLCHAIN", "1.99.1"))
                if target == "aarch64-unknown-linux-gnu":
                    self.assertIn(f"--sysroot={self.sysroot}", values["RUSTFLAGS"].split())
                self.assertEqual(values.get("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER"),
                                 environment["MICRODUCK_X86_64_CC"])
                self.assertEqual(values.get("CC_x86_64_unknown_linux_gnu"), environment["MICRODUCK_X86_64_CC"])
                self.assertEqual(values.get("AR_x86_64_unknown_linux_gnu"), environment["MICRODUCK_X86_64_AR"])
                claw_args = claw_arguments.read_text().splitlines()
                gateway_args = gateway_arguments.read_text().splitlines()
                self.assertEqual(claw_args[0], "rustc", claw_args)
                self.assertEqual(claw_args[claw_args.index("-p") + 1], "claw")
                self.assertIn("--no-default-features", claw_args)
                self.assertEqual(claw_args[claw_args.index("--features") + 1], profile)
                self.assertEqual(gateway_args[0], "rustc", gateway_args)
                self.assertEqual(gateway_args[gateway_args.index("-p") + 1], "claw-gateway")
                self.assertEqual(gateway_args[gateway_args.index("--bin") + 1], "claw-gateway")
                self.assertEqual(gateway_args[gateway_args.index("--target") + 1], target)
                for args in (claw_args, gateway_args):
                    self.assertEqual(args[args.index("--profile") + 1], cargo_profile)
                self.assertEqual(gateway_args[gateway_args.index("--") + 1:],
                                 ["-C", "link-arg=-Wl,-rpath,$ORIGIN/../lib/claw"])


class RobotdBuildContracts(unittest.TestCase):
    commit = "d13be2c1a2f4b1e0b0e499b08b92f870518b1384"
    tree = "6aedff9678815d7b9c5180c294cb8d8fa60acf63"
    lock = b'version = 4\n\n[[package]]\nname = "robotd"\nversion = "0.0.0"\n'
    executable = staticmethod(BuildCacheContracts.executable)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="claw-robotd-builder-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / "source"
        (self.source / ".git").mkdir(parents=True)
        (self.source / "Cargo.lock").write_bytes(b"working-tree lock must not be used\n")
        self.poison = self.source / "working-tree-only"
        self.poison.write_text("do not archive the working tree\n")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.capture = self.root / "cargo-capture.json"
        self.cargo_calls = self.root / "cargo-calls.jsonl"
        self.git_calls = self.root / "git-calls.jsonl"
        self.archive_hash = self.root / "archive-sha256"
        self.script = Path(__file__).resolve().parents[3] / "scripts/build-microduck-robotd.py"
        self.patch = self.script.parent.parent / "integrations/microduck/patches/robotd-agent.patch"
        self.sdk = self.root / "sdk"
        self.sdk.mkdir()
        (self.root / "target").mkdir()
        self.sysroot = self.root / "rust-sysroot"
        (self.sysroot / "lib/rustlib/aarch64-unknown-linux-gnu/lib").mkdir(parents=True)
        temporary_root = self.root / "temporary"
        temporary_root.mkdir()
        for name in ("fsq-deploy-aarch64-cc", "fsq-deploy-aarch64-ar",
                     "fsq-deploy-x86_64-cc", "fsq-deploy-x86_64-ar"):
            self.executable(self.bin / name, "#!/bin/sh\nexit 0\n")
        self.environment = os.environ.copy()
        self.environment.update(
            PATH=str(self.bin) + ":/usr/bin:/bin", TMPDIR=str(temporary_root),
            CARGO_TARGET_DIR=str(self.root / "target"), CARGO_HOME=str(self.root / "cargo"),
            MICRODUCK_DEPLOY_SDK=str(self.sdk), MICRODUCK_AARCH64_SDK=str(self.sdk),
            MICRODUCK_AARCH64_RUST_SYSROOT=str(self.sysroot),
            MICRODUCK_X86_64_CC=str(self.bin / "fsq-deploy-x86_64-cc"),
            MICRODUCK_X86_64_AR=str(self.bin / "fsq-deploy-x86_64-ar"),
            RUSTFLAGS="-C debuginfo=1", ORIGIN="poison-origin",
            CLAW_TEST_ROBOTD_COMMIT=self.commit, CLAW_TEST_ROBOTD_TREE=self.tree,
            CLAW_TEST_ROBOTD_LOCK=self.lock.decode(), CLAW_TEST_ROBOTD_CAPTURE=str(self.capture),
            CLAW_TEST_ROBOTD_CARGO_CALLS=str(self.cargo_calls),
            CLAW_TEST_ROBOTD_GIT_CALLS=str(self.git_calls),
            CLAW_TEST_ROBOTD_ARCHIVE_HASH=str(self.archive_hash))
        self.environment.pop("CARGO_ENCODED_RUSTFLAGS", None)
        python = f"#!{sys.executable}\n"
        self.executable(self.bin / "git", python + '''import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile

arguments = sys.argv[1:]
with open(os.environ["CLAW_TEST_ROBOTD_GIT_CALLS"], "a") as stream:
    stream.write(json.dumps({"arguments": arguments, "cwd": str(Path.cwd())}) + "\\n")
args = [arg for arg in arguments if arg != "--no-optional-locks"]
if args[:2] == ["-c", "core.autocrlf=false"]:
    args = args[2:]
if args[:1] == ["-C"]:
    args = args[2:]
mode = os.environ.get("CLAW_TEST_ROBOTD_MODE", "")
if args[0] == "rev-parse":
    if args[-1].endswith("^{commit}"):
        assert args[-1] == os.environ["CLAW_TEST_ROBOTD_COMMIT"] + "^{commit}", args
        print("0" * 40 if mode == "wrong-commit" else os.environ["CLAW_TEST_ROBOTD_COMMIT"])
    elif args[-1].endswith("^{tree}"):
        assert args[-1] == os.environ["CLAW_TEST_ROBOTD_COMMIT"] + "^{tree}", args
        print("0" * 40 if mode == "wrong-tree" else os.environ["CLAW_TEST_ROBOTD_TREE"])
    else:
        raise SystemExit(91)
elif args[0] == "archive":
    assert args[-1] == os.environ["CLAW_TEST_ROBOTD_COMMIT"], args
    archive = Path(args[args.index("--output") + 1])
    if os.environ.get("CLAW_TEST_ROBOTD_REAL_GIT"):
        subprocess.run([os.environ["CLAW_TEST_ROBOTD_REAL_GIT"], *arguments], check=True)
    else:
        with tarfile.open(archive, "w") as stream:
            files = {"Cargo.toml": b'[workspace]\\nmembers = ["robotd"]\\n',
                     "Cargo.lock": os.environ["CLAW_TEST_ROBOTD_LOCK"].encode(),
                     "robotd/Cargo.toml": b'[package]\\nname = "robotd"\\nversion = "0.0.0"\\n',
                     "robotd/src/main.rs": b'fn main() {}\\n'}
            for name, body in files.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(body)
                stream.addfile(entry, io.BytesIO(body))
    Path(os.environ["CLAW_TEST_ROBOTD_ARCHIVE_HASH"]).write_text(hashlib.sha256(archive.read_bytes()).hexdigest())
elif args[0] == "apply":
    assert args[-1].endswith("robotd-agent.patch"), args
    if os.environ.get("CLAW_TEST_ROBOTD_REAL_GIT"):
        subprocess.run([os.environ["CLAW_TEST_ROBOTD_REAL_GIT"], *args], check=True)
    if "--check" not in args:
        Path("agent-patch-applied").write_text("once")
        if mode == "patch-lock-change":
            with open("Cargo.lock", "ab") as stream:
                stream.write(b"changed by patch\\n")
        if mode == "patch-input-change":
            patch = Path(os.environ["CLAW_TEST_ROBOTD_PATCH"])
            patch.write_bytes(patch.read_bytes().replace(b"/* applied */", b"/* changed */"))
else:
    raise SystemExit(92)
''')
        self.executable(self.bin / "cargo", python + '''import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
with open(os.environ["CLAW_TEST_ROBOTD_CARGO_CALLS"], "a") as stream:
    stream.write(json.dumps(args) + "\\n")
if args == ["--version"]:
    print("cargo 1.99.1 fixture")
    raise SystemExit(0)
environment = {key: value for key, value in os.environ.items()
               if key.startswith(("CARGO_TARGET_", "CC_", "AR_")) or key in
               ("RUSTUP_TOOLCHAIN", "CARGO_NET_OFFLINE", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")}
capture = {"arguments": args, "cwd": str(Path.cwd()), "environment": environment,
           "patchApplied": Path("agent-patch-applied").is_file(),
           "sourceMain": Path("robotd/src/main.rs").read_text(),
           "workingTreeUsed": Path("working-tree-only").exists()}
Path(os.environ["CLAW_TEST_ROBOTD_CAPTURE"]).write_text(json.dumps(capture))
mode = os.environ.get("CLAW_TEST_ROBOTD_MODE", "")
if mode == "cargo-failure":
    raise SystemExit(37)
target = args[args.index("--target") + 1]
artifact = Path(os.environ["CARGO_TARGET_DIR"]) / target / "release/robotd"
artifact.parent.mkdir(parents=True, exist_ok=True)
machine = 0xB7 if target.startswith("aarch64-") else 0x3E
artifact.write_bytes(b"\\x7fELF" + bytes([2, 1, 1]) + b"\\0" * 11 + machine.to_bytes(2, "little") + b"\\0" * 44)
if mode == "cargo-lock-change":
    with open("Cargo.lock", "ab") as stream:
        stream.write(b"changed by cargo\\n")
if mode == "cargo-patch-input-change":
    patch = Path(os.environ["CLAW_TEST_ROBOTD_PATCH"])
    patch.write_bytes(patch.read_bytes().replace(b"/* applied */", b"/* changed */"))
''')
        self.executable(self.bin / "rustc", "#!/bin/sh\nprintf 'rustc 1.99.1 fixture\\n'\n")
        self.executable(self.bin / "readelf", python + '''import os
import sys

mode = os.environ.get("CLAW_TEST_ROBOTD_MODE", "")
if sys.argv[1] == "-h":
    machine = "AArch64" if os.environ["CLAW_TEST_ROBOTD_TARGET"].startswith("aarch64-") and mode != "wrong-machine" else "Advanced Micro Devices X86-64"
    print("  Machine: " + machine)
elif sys.argv[1] == "-d":
    print("  (NEEDED) Shared library: [libgcc_s.so.1]")
    print("  (NEEDED) Shared library: [libc.so.6]")
    if mode != "missing-runpath":
        print("  (RUNPATH) Library runpath: [$ORIGIN/../lib/claw]")
elif sys.argv[1] == "--version-info":
    print("  Name: GLIBC_2.17  Flags: none")
    print("  Name: GLIBC_2.32  Flags: none" if mode == "high-glibc" else "  Name: GLIBC_2.30  Flags: none")
else:
    raise SystemExit(93)
''')

    def invoke(self, name, target="aarch64-unknown-linux-gnu", mode="", encoded=False):
        for path in (self.capture, self.cargo_calls, self.git_calls, self.archive_hash):
            path.unlink(missing_ok=True)
        environment = self.environment.copy()
        environment.update(CLAW_TEST_ROBOTD_TARGET=target, CLAW_TEST_ROBOTD_MODE=mode)
        if encoded:
            environment["CARGO_ENCODED_RUSTFLAGS"] = "-C\x1fdebuginfo=1"
        output = self.root / name
        result = subprocess.run([sys.executable, "-B", str(self.script), "--source", str(self.source),
                                 "--out", str(output), "--target", target], env=environment,
                                capture_output=True, text=True, timeout=10)
        return result, output

    def test_pinned_archive_and_private_runpath_for_both_targets(self):
        for target, encoded in (("aarch64-unknown-linux-gnu", False),
                                ("x86_64-unknown-linux-gnu", False),
                                ("aarch64-unknown-linux-gnu", True)):
            with self.subTest(target=target, encoded=encoded):
                previous_cwd = None
                for repeat in range(2):
                    result, output = self.invoke(f"out-{target}-{encoded}-{repeat}", target, encoded=encoded)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    capture = json.loads(self.capture.read_text())
                    expected = ["rustc", "--locked", "--offline", "--release", "-p", "robotd",
                                "--bin", "robotd", "--target", target, "--", "-C",
                                "link-arg=-Wl,-rpath,$ORIGIN/../lib/claw"]
                    self.assertEqual(capture["arguments"], expected)
                    self.assertTrue(capture["patchApplied"])
                    self.assertFalse(capture["workingTreeUsed"])
                    self.assertNotEqual(Path(capture["cwd"]), self.source)
                    self.assertFalse(Path(capture["cwd"]).exists(), "private snapshot leaked")
                    if previous_cwd is not None:
                        self.assertEqual(capture["cwd"], previous_cwd)
                    previous_cwd = capture["cwd"]
                    environment = capture["environment"]
                    for variable in ("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", "CC_x86_64_unknown_linux_gnu"):
                        self.assertEqual(environment[variable], self.environment["MICRODUCK_X86_64_CC"])
                    self.assertEqual(environment["AR_x86_64_unknown_linux_gnu"], self.environment["MICRODUCK_X86_64_AR"])
                    self.assertEqual(environment["CARGO_TARGET_DIR"], self.environment["CARGO_TARGET_DIR"])
                    self.assertEqual(environment["RUSTUP_TOOLCHAIN"], "1.99.1")
                    self.assertEqual(environment["CARGO_NET_OFFLINE"], "true")
                    if target.startswith("aarch64-"):
                        for variable in ("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER", "CC_aarch64_unknown_linux_gnu"):
                            self.assertEqual(environment[variable], str(self.bin / "fsq-deploy-aarch64-cc"))
                        self.assertEqual(environment["AR_aarch64_unknown_linux_gnu"], str(self.bin / "fsq-deploy-aarch64-ar"))
                        if encoded:
                            self.assertEqual(environment["CARGO_ENCODED_RUSTFLAGS"],
                                             "-C\x1fdebuginfo=1\x1f--sysroot\x1f" + str(self.sysroot))
                            self.assertEqual(environment["RUSTFLAGS"], self.environment["RUSTFLAGS"])
                        else:
                            self.assertEqual(environment["RUSTFLAGS"],
                                             self.environment["RUSTFLAGS"] + " --sysroot=" + str(self.sysroot))
                    else:
                        self.assertEqual(environment["RUSTFLAGS"], self.environment["RUSTFLAGS"])
                    metadata = json.loads((output / "build.json").read_text())
                    self.assertEqual(metadata["sourceCommit"], self.commit)
                    self.assertEqual(metadata["sourceTree"], self.tree)
                    self.assertEqual(metadata["archiveSha256"], self.archive_hash.read_text())
                    self.assertEqual(metadata["originalCargoLockSha256"], hashlib.sha256(self.lock).hexdigest())
                    self.assertEqual(metadata["agentPatchSha256"],
                                     hashlib.sha256(self.patch.read_bytes().replace(b"\r\n", b"\n")).hexdigest())
                    self.assertEqual(metadata["target"], target)
                    self.assertEqual(metadata["profile"], "release")
                    self.assertEqual(metadata["command"], ["cargo", *expected])
                    binary = (output / "robotd").read_bytes()
                    self.assertEqual(metadata["artifact"]["bytes"], len(binary))
                    self.assertEqual(metadata["artifact"]["sha256"], hashlib.sha256(binary).hexdigest())
                    self.assertCountEqual(metadata["artifact"]["needed"], ["libgcc_s.so.1", "libc.so.6"])
                    self.assertEqual(metadata["artifact"]["runpath"], "$ORIGIN/../lib/claw")
                    self.assertEqual(metadata["artifact"]["highestGlibcRequirement"], "2.30")
                    calls = [json.loads(line) for line in self.git_calls.read_text().splitlines()]
                    archive = next(call for call in calls if "archive" in call["arguments"])
                    self.assertEqual(archive["arguments"][-1], self.commit)
                    applies = [call for call in calls if "apply" in call["arguments"]]
                    self.assertEqual(len(applies), 2)
                    self.assertEqual(sum("--check" not in call["arguments"] for call in applies), 1)
                    self.assertTrue(all(str(Path(capture["cwd"]).parent / "robotd-agent.patch")
                                        == call["arguments"][-1] for call in applies))
                    self.assertEqual((self.source / "Cargo.lock").read_bytes(), b"working-tree lock must not be used\n")
                    self.assertEqual(self.poison.read_text(), "do not archive the working tree\n")
                workspace = Path(previous_cwd)
                self.assertTrue(workspace.is_relative_to(self.root / "temporary"))
                workspace.mkdir(parents=True)
                sentinel = workspace / "existing-owner"
                sentinel.write_text("preserve existing workspace")
                try:
                    result, output = self.invoke(f"busy-{target}-{encoded}", target, encoded=encoded)
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertFalse(self.capture.exists(), "cargo ran in an occupied workspace")
                    self.assertEqual(sentinel.read_text(), "preserve existing workspace")
                    self.assertFalse((output / "build.json").exists())
                finally:
                    sentinel.unlink()
                    current = workspace
                    while current != self.root / "temporary":
                        current.rmdir()
                        current = current.parent

    def test_wrong_source_and_patch_lock_changes_reject_before_cargo(self):
        for mode in ("wrong-commit", "wrong-tree", "patch-lock-change"):
            with self.subTest(mode=mode):
                result, output = self.invoke("out-" + mode, mode=mode)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertFalse(self.cargo_calls.exists(), "cargo ran before source/lock validation")
                self.assertFalse((output / "build.json").exists())
                self.assertFalse((output / "robotd").exists())
                self.assertEqual(self.poison.read_text(), "do not archive the working tree\n")
        for location in ("output", "target"):
            with self.subTest(source_location=location):
                overrides = {"CARGO_TARGET_DIR": str(self.source / "target")} if location == "target" else {}
                with mock.patch.dict(self.environment, overrides):
                    name = "source/refused-output" if location == "output" else "refused-target"
                    result, output = self.invoke(name)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertFalse(self.capture.exists(), "cargo wrote inside the source repository")
                self.assertFalse((self.source / "refused-output").exists())
                self.assertFalse((self.source / "target").exists())
        with mock.patch.dict(self.environment, {"TMPDIR": str(self.source)}):
            result, output = self.invoke("refused-source-workspace")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.capture.exists(), "cargo used a workspace inside the source repository")
        self.assertCountEqual([path.name for path in self.source.iterdir()],
                              [".git", "Cargo.lock", "working-tree-only"])
        for target_dir in ("relative-target", ""):
            with self.subTest(invalid_target_dir=target_dir):
                with mock.patch.dict(self.environment, {"CARGO_TARGET_DIR": target_dir}):
                    result, output = self.invoke("refused-target-dir")
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertFalse(self.capture.exists(), "cargo accepted an unconfigured absolute target")
        occupied_output = self.root / "occupied-output"
        occupied_output.mkdir()
        sentinel = occupied_output / "existing-output"
        sentinel.write_text("preserve original output")
        result, output = self.invoke("occupied-output")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(sentinel.read_text(), "preserve original output")
        self.assertFalse(self.capture.exists(), "cargo ran before nonempty output was rejected")
        self.assertFalse((output / "build.json").exists())

    def test_cargo_failure_and_lock_changes_do_not_publish_outputs(self):
        for mode, expected_code in (("cargo-failure", 37), ("cargo-lock-change", 1),
                                    ("wrong-machine", 1), ("missing-runpath", 1), ("high-glibc", 1)):
            with self.subTest(mode=mode):
                result, output = self.invoke("out-" + mode, mode=mode)
                self.assertEqual(result.returncode, expected_code, result.stdout + result.stderr)
                self.assertTrue(self.capture.exists(), "fixture did not reach the cargo leaf")
                self.assertFalse((output / "build.json").exists())
                self.assertFalse((output / "robotd").exists())
                self.assertFalse(Path(json.loads(self.capture.read_text())["cwd"]).exists())

    def test_agent_patch_line_endings_and_changes_inside_an_outer_git_repository(self):
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git, "real Git is required for archive patch isolation")
        subprocess.run([real_git, "init", "-q", str(self.root)], check=True,
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        subprocess.run([real_git, "init", "-q", str(self.source)], check=True,
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        (self.source / "robotd/src").mkdir(parents=True)
        (self.source / "Cargo.toml").write_bytes(b'[workspace]\nmembers = ["robotd"]\n')
        (self.source / "Cargo.lock").write_bytes(self.lock)
        (self.source / "robotd/Cargo.toml").write_bytes(
            b'[package]\nname = "robotd"\nversion = "0.0.0"\n')
        (self.source / "robotd/src/main.rs").write_bytes(b'fn main() {}\n')
        subprocess.run([real_git, "-C", str(self.source), "-c", "core.autocrlf=false", "add",
                        "Cargo.toml", "Cargo.lock", "robotd"], check=True, capture_output=True)
        subprocess.run([real_git, "-C", str(self.source), "-c", "user.name=Fixture",
                        "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture"],
                       check=True, capture_output=True)
        commit = subprocess.check_output([real_git, "-C", str(self.source), "rev-parse", "HEAD"], text=True).strip()
        tree = subprocess.check_output([real_git, "-C", str(self.source), "rev-parse", "HEAD^{tree}"], text=True).strip()
        self.environment.update(CLAW_TEST_ROBOTD_COMMIT=commit, CLAW_TEST_ROBOTD_TREE=tree)
        copied_root = self.root / "builder-copy"
        (copied_root / "scripts").mkdir(parents=True)
        copied_script = copied_root / "scripts/build-microduck-robotd.py"
        copied_script.write_bytes(self.script.read_bytes().replace(self.commit.encode(), commit.encode())
                                  .replace(self.tree.encode(), tree.encode()))
        patch = copied_root / "integrations/microduck/patches/robotd-agent.patch"
        patch.parent.mkdir(parents=True)
        patch_bytes = (b"diff --git a/robotd/src/main.rs b/robotd/src/main.rs\n"
                       b"--- a/robotd/src/main.rs\n+++ b/robotd/src/main.rs\n"
                       b"@@ -1 +1 @@\n-fn main() {}\n+fn main() { /* applied */ }\n")
        self.script = copied_script
        previous_cwd, previous_archive = None, None
        for autocrlf, newline, mode in itertools.product(("false", "true"), (b"\n", b"\r\n"),
                                                ("", "patch-input-change", "cargo-patch-input-change")):
            with self.subTest(autocrlf=autocrlf, newline=newline, mode=mode):
                subprocess.run([real_git, "-C", str(self.source), "config", "core.autocrlf", autocrlf],
                               check=True, capture_output=True)
                original = patch_bytes.replace(b"\n", newline)
                patch.write_bytes(original)
                overrides = {"CLAW_TEST_ROBOTD_REAL_GIT": real_git,
                             "CLAW_TEST_ROBOTD_PATCH": str(patch)}
                with mock.patch.dict(self.environment, overrides):
                    result, output = self.invoke(f"outer-repository-{autocrlf}-{len(newline)}-{mode}", mode=mode)
                self.assertEqual(subprocess.check_output(
                    [real_git, "-C", str(self.source), "config", "core.autocrlf"], text=True).strip(), autocrlf)
                self.assertEqual(result.returncode, 1 if mode else 0, result.stdout + result.stderr)
                if mode:
                    self.assertIn("agent patch or original upstream Cargo.lock", result.stderr)
                    self.assertEqual(self.capture.exists(), mode == "cargo-patch-input-change")
                    self.assertFalse((output / "build.json").exists())
                    self.assertFalse((output / "robotd").exists())
                    continue
                capture = json.loads(self.capture.read_text())
                self.assertEqual(capture["sourceMain"], "fn main() { /* applied */ }\n")
                if previous_cwd is not None:
                    self.assertEqual(capture["cwd"], previous_cwd)
                previous_cwd = capture["cwd"]
                metadata = json.loads((output / "build.json").read_text())
                if previous_archive is not None:
                    self.assertEqual(metadata["archiveSha256"], previous_archive)
                previous_archive = metadata["archiveSha256"]
                self.assertEqual(metadata["originalCargoLockSha256"], hashlib.sha256(self.lock).hexdigest())
                self.assertEqual(metadata["agentPatchSha256"], hashlib.sha256(patch_bytes).hexdigest())
                self.assertEqual(patch.read_bytes(), original)


class NativeVerificationCacheContracts(unittest.TestCase):
    def setUp(self):
        module_path = Path(__file__).resolve().parents[3] / "scripts/verification-cache.py"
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
        result = subprocess.run([sys.executable, "-B", str(Path(__file__).resolve().parents[3] / "scripts/verification-cache.py"),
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
                               for case in (BuildCacheContracts, RobotdBuildContracts, NativeVerificationCacheContracts))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() and result.testsRun > 0 and not result.skipped else 1)
