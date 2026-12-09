"""Read-only verification of an image against its SHA-256 sidecar."""
import argparse
import hashlib
from pathlib import Path
import re
import sys


def verify(image, sha_file=None):
    image = Path(image).resolve(strict=True)
    sidecar = Path(sha_file) if sha_file else image.with_name(image.name + '.sha256')
    with sidecar.open(encoding='utf-8-sig') as stream:
        first = stream.readline().split()
    if not first or not re.fullmatch(r'[0-9a-fA-F]{64}', first[0]):
        raise ValueError(f'invalid SHA-256 sidecar: {sidecar}')
    with image.open('rb') as stream:
        actual = hashlib.file_digest(stream, 'sha256').hexdigest()
    if actual != first[0].lower():
        raise ValueError(f'SHA-256 mismatch; do not flash {image}')
    return actual


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', required=True, type=Path)
    parser.add_argument('--sha-file', type=Path)
    args = parser.parse_args(argv)
    print('OK: SHA-256 matches:', verify(args.image, args.sha_file))
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(1)
