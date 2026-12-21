"""Read-only verification-image gate; the existing quality runner owns evidence."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tomllib


ROOT = Path(__file__).resolve().parents[1]
CAPABILITY_PROBE = " && ".join((
    "shellcheck --version | sed -n 2p | grep -Fqx 'version: 0.10.0'",
    r"""java -version 2>&1 | grep -Fq 'openjdk version "17.0.21.1"'""",
    "qemu-aarch64 --version | grep -q 'qemu-aarch64'",
    "fsq-deploy-aarch64-cc -dumpmachine | grep -qx aarch64-linux-gnu",
    "fsq-deploy-x86_64-cc -dumpmachine | grep -qx x86_64-linux-gnu",
    r"rustc --version | grep -Eq '^rustc 1\.100\.1 \('",
    r"cargo --version | grep -Eq '^cargo 1\.100\.1 \('",
    "cargo audit --version | grep -Fqx 'cargo-audit-audit 0.22.1'",
    "RUSTUP_AUTO_INSTALL=0 rustc +1.99.1 --print sysroot | grep -Fxq \"$(readlink /opt/fsq-deploy-rust)\"",
    "test -d /opt/fsq-deploy-rust/lib/rustlib/aarch64-unknown-linux-gnu/lib",
    "rg --version | grep -q '^ripgrep '",
    "git --version",
    "bash --version | grep -q 'GNU bash'",
    "python3 --version",
    "patch --version | grep -q 'GNU patch'",
    r"uv --version | grep -Eq '^uv 0\.13\.15( |$)'",
    "uv run --no-project --offline --no-python-downloads --managed-python --python 3.15.3 python --version | grep -Fqx 'Python 3.15.3'",
    "pkg-config --atleast-version=2.70 glib-2.0 && pkg-config --exists gobject-2.0 gio-2.0 fontconfig",
    # GPUI needs the linkable development libraries even on headless test hosts.
    "printf '%s\\n' '#include <xkbcommon/xkbcommon-x11.h>' '#include <wayland-client.h>' "
    "'int main(void) { return 0; }' | cc -x c - -o /dev/null -lxkbcommon-x11 -lxkbcommon -lxcb -lwayland-client",
    "sh /opt/fsq-test-deploy-toolchain.sh",
    "/opt/fsq-mujoco4/venv/bin/python -c \"import mujoco, numpy; assert mujoco.__version__ == '4.0.0' and numpy.__version__ == '2.5.5'\"",
    "test -e /lib/ld-linux-aarch64.so.1",
))

IMAGE_PROOF_SCHEMA = 1
IMAGE_PROOF_PATH = "/run/fsq-claw-image-proof.json"
IMAGE_PROOF_SOURCE_FILES = (
    "docker/verify.Dockerfile",
    "scripts/verification-image.py",
    "scripts/quality-container.py",
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def source_hashes(root):
    """Hash the small source contract copied into the verification container."""
    return {name: hashlib.sha256((root / name).read_bytes()).hexdigest()
            for name in IMAGE_PROOF_SOURCE_FILES}


def read_image_proof(root=ROOT, environ=None):
    """Read and verify the host's immutable image receipt."""
    environ = os.environ if environ is None else environ
    values = {name: environ.get(name) for name in (
        'CLAW_VERIFY_IMAGE_PROOF', 'CLAW_VERIFY_IMAGE_PROOF_SHA256',
        'CLAW_VERIFY_RUN_TOKEN', 'CLAW_VERIFY_IMAGE')}
    if not any(environ.get(name) is not None for name in values if name != 'CLAW_VERIFY_IMAGE'):
        return None
    require(all(values.values()), 'image proof environment is incomplete')
    path = Path(values['CLAW_VERIFY_IMAGE_PROOF'])
    require(path == Path(IMAGE_PROOF_PATH), 'image proof path is not the fixed container path')
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and not path.is_symlink() and
            not getattr(info, 'st_file_attributes', 0) & 0x400,
            'image proof must be a regular file')
    with path.open('rb') as stream:
        raw = stream.read(65537)
    require(0 < len(raw) <= 65536, 'image proof size is invalid')
    require(re.fullmatch(r'[0-9a-f]{64}', values['CLAW_VERIFY_IMAGE_PROOF_SHA256']) and
            hashlib.sha256(raw).hexdigest() == values['CLAW_VERIFY_IMAGE_PROOF_SHA256'],
            'image proof hash mismatch')
    proof = json.loads(raw)
    require(isinstance(proof, dict) and type(proof.get('schema')) is int and
            proof['schema'] == IMAGE_PROOF_SCHEMA,
            'unsupported image proof schema')
    require(proof.get('runToken') == values['CLAW_VERIFY_RUN_TOKEN'] and
            re.fullmatch(r'[0-9a-f]{32}', values['CLAW_VERIFY_RUN_TOKEN']),
            'image proof run token mismatch')
    require(proof.get('image') == values['CLAW_VERIFY_IMAGE'], 'image proof tag mismatch')
    require(isinstance(proof.get('imageId'), str) and
            re.fullmatch(r'sha256:[0-9a-f]{64}', proof['imageId']),
            'image proof image ID is invalid')
    canonical, pin = image_contract(root)
    require(proof['image'] == canonical and proof['imageId'] == pin, 'image proof official pin mismatch')
    require(proof.get('sourceHashes') == source_hashes(root), 'image proof source hashes changed')
    inventory = proof.get('inventory')
    require(isinstance(inventory, str), 'image proof inventory is invalid')
    single_image_inventory(inventory, values['CLAW_VERIFY_IMAGE'], proof['imageId'])
    return proof


def verify_image_proof(root=ROOT, environ=None):
    """Verify the host's immutable image receipt before any quality gate runs."""
    proof = read_image_proof(root, environ)
    if proof is None:
        return 2
    result = subprocess.run(['sh', '-c', CAPABILITY_PROBE], capture_output=True, text=True, check=False)
    require(result.returncode == 0, 'verification image capability probe failed: ' +
            (result.stderr or result.stdout).strip()[-1000:])
    return 0


def local_copy_sources_exist(root, dockerfile):
    """Every non --from= COPY must reference a local source that exists on disk."""
    for line in dockerfile.splitlines():
        match = re.match(r'^\s*COPY\s+(.*)$', line)
        if not match:
            continue
        tokens = match.group(1).split()
        if tokens and tokens[0].startswith('--from='):
            continue
        require(len(tokens) >= 2, f'Dockerfile COPY is missing source or destination: {line}')
        sources = tokens[:-1]
        for source in sources:
            if any(mark in source for mark in ('*', '?', '[')):
                parent = root / source.rsplit('/', 1)[0]
                require(parent.is_dir(), f'Dockerfile COPY glob source parent is missing: {source}')
                continue
            require((root / source).exists(), f'Dockerfile COPY local source is missing: {source}')


def image_contract(root):
    """Read the canonical tag and immutable ID from the single build recipe."""
    dockerfile = (root / 'docker/verify.Dockerfile').read_text(encoding='utf-8')
    tags = re.findall(r'^# IMAGE-REF:\s*(\S+)\s*$', dockerfile, re.MULTILINE)
    require(len(tags) == 1 and re.fullmatch(r'fsq-claw-verify:[a-zA-Z0-9_.-]+', tags[0]),
            'expected one registered Dockerfile IMAGE-REF tag')
    pins = re.findall(r'^# IMAGE-ID-PIN:\s*(sha256:[0-9a-fA-F]{64})\s*$', dockerfile, re.MULTILINE)
    require(len(pins) == 1, 'expected one Dockerfile IMAGE-ID-PIN')
    references = re.findall(r'^\s*(?:FROM\s+|COPY\s+--from=)(\S+)', dockerfile, re.MULTILINE)
    require(references and not any(ref.startswith('fsq-claw-') for ref in references),
            'Dockerfile must be self-contained, without local fsq-claw image dependencies')
    require('ghcr.io/astral-sh/uv' in dockerfile and
            'RUN python /opt/fsq-mujoco4/test_mujoco4.py' in dockerfile,
            'Dockerfile is missing the uv/MuJoCo build self-check')
    rust_version = tomllib.loads((root / 'rust-toolchain.toml').read_text(encoding='utf-8'))['toolchain']['channel']
    rust_bases = re.findall(r'^FROM\s+(rust:[^\s@]+)@sha256:[0-9a-f]{64}\s+AS\s+rust\s*$',
                            dockerfile, re.MULTILINE)
    require(rust_bases == [f'rust:{rust_version}-bookworm'],
            'verification image Rust base must use the pinned stable Rust toolchain and bookworm')
    docker_db = re.findall(
        r'git -C /audit-db fetch --depth=1 https://github\.com/RustSec/advisory-db ([0-9a-f]{40})',
        dockerfile)
    for name in ('embedded-builder.Dockerfile', 'mujoco4.Dockerfile'):
        require(not (root / 'integrations/microduck' / name).exists(), f'redundant Dockerfile: {name}')
    workflow = (root / '.github/workflows/quality.yml').read_text(encoding='utf-8')
    require(not re.search(r'embedded-builder\.Dockerfile|mujoco4\.Dockerfile|fsq-microduck-builder', workflow)
            and '-f docker/verify.Dockerfile' in workflow, 'CI must use the shared verification Dockerfile')
    workflow_db = re.findall(r'^\s*RUSTSEC_DB_REVISION:\s*"([0-9a-f]{40})"\s*$',
                             workflow, re.MULTILINE)
    require(len(docker_db) == len(workflow_db) == 1 and docker_db == workflow_db,
            'Docker and CI must pin the same RustSec advisory database revision')
    local_copy_sources_exist(root, dockerfile)
    require('IMAGE-REF:' in workflow
            and '-t "$verify_image"' in workflow
            and '-w /work "$verify_image" sh scripts/check-microduck-linux.sh' in workflow
            and not re.search(r'fsq-claw-verify:[a-zA-Z0-9_.-]+', workflow),
            'CI build and run must consume the Dockerfile IMAGE-REF')
    return tags[0], pins[0].lower()


def single_image_inventory(output, canonical, pinned_id):
    """Official acceptance includes retirement of old project tags and images."""
    rows = [json.loads(line) for line in output.splitlines() if line.strip()]
    repository, tag = canonical.rsplit(':', 1)
    require(all(isinstance(row, dict) and all(isinstance(row.get(field), str) and row[field]
                for field in ('Repository', 'Tag', 'ID')) for row in rows), 'invalid Docker inventory row')
    rows = [row for row in rows if row['Repository'] == repository or row['ID'] == pinned_id or
            row['Repository'].rsplit('/', 1)[-1].startswith(('fsq-claw-', 'fsq-microduck-'))]
    require(len(rows) == 1 and
            rows[0].get('Repository') == repository and rows[0].get('Tag') == tag and
            rows[0].get('ID') == pinned_id,
            f'keep only {canonical} at {pinned_id}; retire extra project images/tags after checking consumers')


def docker_command(docker, *arguments):
    return subprocess.run([docker, *arguments], capture_output=True, encoding='utf-8', check=False)


def checked_command(docker, *arguments):
    result = docker_command(docker, *arguments)
    require(result.returncode == 0,
            f'docker {arguments[0]} failed ({result.returncode}): {(result.stderr or result.stdout).strip()[-1000:]}')
    return result.stdout


def check(root, image=None, candidate=False):
    canonical, pinned_id = image_contract(root)
    image = canonical if image is None else image.strip()
    require(image, 'image reference cannot be empty')
    require(candidate or image == canonical, 'non-canonical images require explicit --candidate')
    require(not candidate or image != canonical, 'candidate mode cannot bypass the official pin')
    if os.environ.get('CLAW_VERIFY') == '1':
        require(not candidate, 'candidate image checks require the host Docker verifier')
        code = verify_image_proof(root)
        if code == 2:
            print('[NotRun] host image proof is absent; image gate did not execute')
        else:
            print('[PASS] host image identity, single-image inventory and current container capabilities')
        return code
    docker = shutil.which('docker')
    if docker is None:
        print('[NotRun] docker is unavailable; image gate did not execute')
        return 2
    try:
        probe = docker_command(docker, 'version')
    except OSError as error:
        print(f'[NotRun] docker could not start: {error}')
        return 2
    if probe.returncode != 0:
        print('[NotRun] docker daemon is unavailable; image gate did not execute')
        return 2
    actual_id = checked_command(docker, 'image', 'inspect', '--format', '{{.Id}}', image).strip().lower()
    require(re.fullmatch(r'sha256:[0-9a-f]{64}', actual_id), 'invalid inspected image ID')
    if not candidate:
        require(actual_id == pinned_id, f'official image ID drift: {actual_id} != {pinned_id}')
        inventory = checked_command(docker, 'image', 'ls', '--all', '--no-trunc', '--format', '{{json .}}')
        single_image_inventory(inventory, canonical, pinned_id)
        print(f'[PASS] single official verification image: {image} -> {actual_id}')
    else:
        print(f'[PASS] candidate image: {image} -> {actual_id}; official pin unchanged')
    checked_command(docker, 'run', '--rm', '--network', 'none', '--entrypoint', 'sh', actual_id,
                    '-c', CAPABILITY_PROBE)
    print('[PASS] Dockerfile, image identity and offline toolchain capabilities')
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image')
    parser.add_argument('--candidate', action='store_true')
    args = parser.parse_args(argv)
    try:
        return check(ROOT, args.image, args.candidate)
    except (OSError, ValueError, UnicodeError) as error:
        print(f'[FAIL] {error}')
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
