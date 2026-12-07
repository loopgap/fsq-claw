"""Read-only verification-image gate; the existing quality runner owns evidence."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess


ROOT = Path(__file__).resolve().parents[1]
CAPABILITY_PROBE = " && ".join((
    "pwsh --version | grep -qx 'PowerShell 7.7.0'",
    "shellcheck --version | sed -n 2p | grep -q 'version: 0.10.0'",
    "qemu-aarch64 --version | grep -q 'qemu-aarch64'",
    "fsq-deploy-aarch64-cc -dumpmachine | grep -qx aarch64-linux-gnu",
    "fsq-deploy-x86_64-cc -dumpmachine | grep -qx x86_64-linux-gnu",
    "rustc --version | grep -q '1.99.1'",
    "cargo --version | grep -q '1.99.1'",
    "cargo audit --version | grep -qx 'cargo-audit-audit 0.22.1'",
    "rg --version | grep -q '^ripgrep '",
    "git --version",
    "bash --version | grep -q 'GNU bash'",
    "python3 --version",
    "patch --version | grep -q 'GNU patch'",
    "uv --version | grep -q 'uv 0.13.7'",
    "uv run --no-project --offline --no-python-downloads --python 3.15.0b1 python --version | grep -qx 'Python 3.15.0b1'",
    "uv run --no-project --offline --no-python-downloads --python 3.15.2 python --version | grep -qx 'Python 3.15.2'",
    "node --version | grep -q '^v22\\.'",
    "npm --version",
    "pkg-config --atleast-version=2.70 glib-2.0 && pkg-config --exists gobject-2.0 gio-2.0 gtk+-3.0 webkit2gtk-4.1",
    "test -d /opt/fsq-npm-cache/_cacache",
    "sh /opt/fsq-test-deploy-toolchain.sh",
    "python -c \"import mujoco, numpy; assert mujoco.__version__ == '4.0.0' and numpy.__version__ == '2.5.5'\"",
    "test -e /lib/ld-linux-aarch64.so.1",
))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def image_contract(root):
    """Read the existing tag and pin owners instead of introducing another pin."""
    source = (root / 'scripts/quality-check.ps1').read_text(encoding='utf-8')
    tags = re.findall(r'^\$script:VerifyImageRef = "([^"]+)"\s*$', source, re.MULTILINE)
    require(len(tags) == 1, 'expected one registered verification-image tag')
    dockerfile = (root / 'docker/verify.Dockerfile').read_text(encoding='utf-8')
    pins = re.findall(r'IMAGE-ID-PIN:?\s*(sha256:[0-9a-fA-F]{64})', dockerfile)
    require(len(pins) == 1, 'expected one Dockerfile IMAGE-ID-PIN')
    references = re.findall(r'^\s*(?:FROM\s+|COPY\s+--from=)(\S+)', dockerfile, re.MULTILINE)
    require(references and not any(ref.startswith('fsq-claw-') for ref in references),
            'Dockerfile must be self-contained, without local fsq-claw image dependencies')
    require('ghcr.io/astral-sh/uv' in dockerfile and
            'RUN python /opt/fsq-mujoco4/test_mujoco4.py' in dockerfile,
            'Dockerfile is missing the uv/MuJoCo build self-check')
    for name in ('embedded-builder.Dockerfile', 'mujoco4.Dockerfile'):
        require(not (root / 'integrations/microduck' / name).exists(), f'redundant Dockerfile: {name}')
    workflow = (root / '.github/workflows/quality.yml').read_text(encoding='utf-8')
    require(not re.search(r'embedded-builder\.Dockerfile|mujoco4\.Dockerfile|fsq-microduck-builder', workflow)
            and '-f docker/verify.Dockerfile' in workflow, 'CI must use the shared verification Dockerfile')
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
    checked_command(docker, 'run', '--rm', '--network', 'none', '--entrypoint', 'sh', image,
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
