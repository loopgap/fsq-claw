#!/usr/bin/env python3
"""Build the pinned Microduck robotd from a local archive without network access."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile


SOURCE_COMMIT = "d13be2c1a2f4b1e0b0e499b08b92f870518b1384"
SOURCE_TREE = "6aedff9678815d7b9c5180c294cb8d8fa60acf63"
RUNPATH = "$ORIGIN/../lib/claw"
TARGETS = {
    "aarch64-unknown-linux-gnu": (183, "AArch64"),
    "x86_64-unknown-linux-gnu": (62, "Advanced Micro Devices X86-64"),
}


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(command, *, cwd, env, capture=False):
    result = subprocess.run(command, cwd=cwd, env=env, check=True,
                            text=True, stdout=subprocess.PIPE if capture else None)
    return result.stdout.strip() if capture else None


def overlaps(left, right):
    return left.is_relative_to(right) or right.is_relative_to(left)


def build_environment(target):
    env = os.environ.copy()
    env.update(RUSTUP_TOOLCHAIN="1.99.1", RUSTUP_AUTO_INSTALL="0",
               CARGO_NET_OFFLINE="true", GIT_OPTIONAL_LOCKS="0",
               GIT_NO_LAZY_FETCH="1", LC_ALL="C")
    for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
                 "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"):
        env.pop(name, None)

    def directory(name):
        value = env.get(name, "")
        path = Path(value)
        if not value or not path.is_absolute() or not path.is_dir():
            raise ValueError(f"{name} must name an existing absolute SDK directory")
        return path.resolve()

    def tool(value):
        found = shutil.which(value, path=env.get("PATH"))
        if not found:
            raise ValueError(f"Required deployment SDK tool is unavailable: {value}")
        return str(Path(found).absolute())

    sdk = directory("MICRODUCK_DEPLOY_SDK")
    host_cc = tool(env.get("MICRODUCK_X86_64_CC") or "fsq-deploy-x86_64-cc")
    host_ar = tool(env.get("MICRODUCK_X86_64_AR") or "fsq-deploy-x86_64-ar")
    env.update(CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=host_cc,
               CC_x86_64_unknown_linux_gnu=host_cc,
               AR_x86_64_unknown_linux_gnu=host_ar)
    if target == "aarch64-unknown-linux-gnu":
        if directory("MICRODUCK_AARCH64_SDK") != sdk:
            raise ValueError("The installed AArch64 wrappers require MICRODUCK_DEPLOY_SDK")
        sysroot = directory("MICRODUCK_AARCH64_RUST_SYSROOT")
        if not (sysroot / "lib/rustlib/aarch64-unknown-linux-gnu/lib").is_dir():
            raise ValueError("AArch64 Rust target libraries are unavailable in the SDK sysroot")
        arm_cc = tool("fsq-deploy-aarch64-cc")
        arm_ar = tool("fsq-deploy-aarch64-ar")
        env.update(CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=arm_cc,
                   CC_aarch64_unknown_linux_gnu=arm_cc,
                   AR_aarch64_unknown_linux_gnu=arm_ar)
        if "CARGO_ENCODED_RUSTFLAGS" in env:
            if "\x1f" in str(sysroot):
                raise ValueError("Rust sysroot contains a flag separator")
            previous = env["CARGO_ENCODED_RUSTFLAGS"]
            env["CARGO_ENCODED_RUSTFLAGS"] = (previous + "\x1f" if previous else "") + "--sysroot\x1f" + str(sysroot)
        else:
            if any(character.isspace() for character in str(sysroot)):
                raise ValueError("Rust sysroot with whitespace requires CARGO_ENCODED_RUSTFLAGS")
            previous = env.get("RUSTFLAGS", env.get("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
                                                   env.get("CARGO_BUILD_RUSTFLAGS", "")))
            env["RUSTFLAGS"] = (previous + " " if previous else "") + "--sysroot=" + str(sysroot)
    return env


def inspect_elf(path, target, env):
    expected_id, expected_machine = TARGETS[target]
    with path.open("rb") as stream:
        header = stream.read(64)
    if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
            or int.from_bytes(header[18:20], "little") != expected_id):
        raise ValueError(f"robotd is not a 64-bit little-endian {expected_machine} ELF")
    description = run(["readelf", "-h", str(path)], cwd=path.parent, env=env, capture=True)
    machine = re.search(r"^\s*Machine:\s*(.+)$", description, re.MULTILINE)
    if not machine or machine.group(1).strip() != expected_machine:
        raise ValueError(f"readelf did not confirm the expected machine: {expected_machine}")
    dynamic = run(["readelf", "-d", str(path)], cwd=path.parent, env=env, capture=True)
    runpaths = re.findall(r"\(RUNPATH\).*?\[([^\]]*)\]", dynamic)
    if runpaths != [RUNPATH]:
        raise ValueError(f"robotd must have the literal RUNPATH {RUNPATH}")
    versions = run(["readelf", "--version-info", str(path)], cwd=path.parent, env=env, capture=True)
    glibc = re.findall(r"\bGLIBC_(\d+(?:\.\d+)+)\b", versions)
    if not glibc:
        raise ValueError("readelf did not report robotd GLIBC requirements")
    highest = max(glibc, key=lambda value: tuple(map(int, value.split("."))))
    if tuple(map(int, highest.split("."))) > (2, 31):
        raise ValueError(f"robotd requires GLIBC_{highest}, exceeding GLIBC_2.31")
    return {
        "bytes": path.stat().st_size,
        "sha256": sha256(path),
        "machine": expected_machine,
        "needed": re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", dynamic),
        "runpath": RUNPATH,
        "highestGlibcRequirement": highest,
    }


def build(args):
    source = args.source.resolve()
    output = args.out.resolve()
    if not source.is_dir() or not (source / ".git").exists():
        raise ValueError("--source must be the root of a local Git checkout")
    target_value = os.environ.get("CARGO_TARGET_DIR", "")
    if not target_value or not Path(target_value).is_absolute():
        raise ValueError("CARGO_TARGET_DIR must already be configured as an absolute path")
    target_dir = Path(target_value).resolve()
    if output.is_relative_to(source) or target_dir.is_relative_to(source):
        raise ValueError("Output and CARGO_TARGET_DIR must be outside the source repository")
    if output.exists() and (not output.is_dir() or any(output.iterdir())):
        raise ValueError("--out must be a new or empty directory")
    if target_dir.exists() and not target_dir.is_dir():
        raise ValueError("CARGO_TARGET_DIR is not a directory")

    patch = Path(__file__).resolve().parents[1] / "integrations/microduck/patches/robotd-agent.patch"
    patch_bytes = patch.read_bytes()
    original_patch_hash = hashlib.sha256(patch_bytes).hexdigest()
    # This fixed Rust patch uses LF; existing Windows checkouts may contain CRLF.
    patch_bytes = patch_bytes.replace(b"\r\n", b"\n")
    patch_hash = hashlib.sha256(patch_bytes).hexdigest()
    temporary_root = Path(os.environ["TMPDIR"] if "TMPDIR" in os.environ else tempfile.gettempdir())
    if not temporary_root.is_absolute() or not temporary_root.is_dir():
        raise ValueError("TMPDIR must name an existing absolute directory")
    temporary_root = temporary_root.resolve()
    workspace = temporary_root / f"claw-robotd-{SOURCE_COMMIT}-{patch_hash}"
    if (temporary_root.is_relative_to(source)
            or any(overlaps(workspace.resolve(), path) for path in (source, output, target_dir))):
        raise ValueError("Private workspace must not overlap the source, output, or Cargo target")
    env = build_environment(args.target)
    git = ["git", "--no-optional-locks"]
    commit = run([*git, "-C", str(source), "rev-parse", SOURCE_COMMIT + "^{commit}"],
                 cwd=source, env=env, capture=True)
    tree = run([*git, "-C", str(source), "rev-parse", SOURCE_COMMIT + "^{tree}"],
               cwd=source, env=env, capture=True)
    if commit != SOURCE_COMMIT or tree != SOURCE_TREE:
        raise ValueError("Local repository does not contain the pinned robotd commit and tree")

    # The exclusive, stable source path also keeps Cargo path fingerprints stable.
    workspace.mkdir(mode=0o700)
    try:
        normalized_patch = workspace / "robotd-agent.patch"
        normalized_patch.write_bytes(patch_bytes)
        archive = workspace / "source.tar"
        snapshot = workspace / "source"
        snapshot.mkdir(mode=0o700)
        run([*git, "-c", "core.autocrlf=false", "-C", str(source), "archive", "--format=tar",
             "--output", str(archive), SOURCE_COMMIT],
            cwd=source, env=env)
        archive_hash = sha256(archive)
        with tarfile.open(archive, "r:") as stream:
            stream.extractall(snapshot, filter="data")
        lock = snapshot / "Cargo.lock"
        lock_hash = sha256(lock)
        apply_env = dict(env, GIT_CEILING_DIRECTORIES=str(workspace))
        run([*git, "apply", "--check", str(normalized_patch)], cwd=snapshot, env=apply_env)
        run([*git, "apply", str(normalized_patch)], cwd=snapshot, env=apply_env)
        if sha256(lock) != lock_hash or sha256(patch) != original_patch_hash:
            raise ValueError("The agent patch or original upstream Cargo.lock changed")
        versions = {tool: run([tool, "--version"], cwd=snapshot, env=env, capture=True)
                    for tool in ("rustc", "cargo")}
        command = ["cargo", "rustc", "--locked", "--offline", "--release", "-p", "robotd",
                   "--bin", "robotd", "--target", args.target, "--", "-C", "link-arg=-Wl,-rpath," + RUNPATH]
        run(command, cwd=snapshot, env=env)
        if sha256(lock) != lock_hash or sha256(patch) != original_patch_hash:
            raise ValueError("The build changed the agent patch or original upstream Cargo.lock")
        binary = workspace / "robotd"
        shutil.copyfile(target_dir / args.target / "release/robotd", binary)
        artifact = inspect_elf(binary, args.target, env)
        metadata = {
            "schemaVersion": 1,
            "sourceCommit": commit,
            "sourceTree": tree,
            "archiveSha256": archive_hash,
            "originalCargoLockSha256": lock_hash,
            "agentPatchSha256": patch_hash,
            "target": args.target,
            "profile": "release",
            "command": command,
            "toolVersions": versions,
            "artifact": artifact,
        }
        if output.exists() and (not output.is_dir() or any(output.iterdir())):
            raise ValueError("--out became nonempty during the build")
        output.mkdir(parents=True, exist_ok=True)
        with binary.open("rb") as src, (output / "robotd").open("xb") as dst:
            shutil.copyfileobj(src, dst)
        (output / "robotd").chmod(0o755)
        with (output / "build.json").open("x", encoding="utf-8") as stream:
            json.dump(metadata, stream, indent=2)
            stream.write("\n")
        print(f"Built {output / 'robotd'} ({artifact['sha256']})")
    finally:
        shutil.rmtree(workspace)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--target", required=True, choices=TARGETS)
    args = parser.parse_args()
    try:
        build(args)
    except subprocess.CalledProcessError as error:
        print(f"robotd build command failed ({error.returncode}): {error.cmd}", file=sys.stderr)
        return error.returncode
    except (OSError, ValueError, tarfile.TarError) as error:
        print(f"robotd build failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
