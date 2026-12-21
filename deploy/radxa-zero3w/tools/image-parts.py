"""Split a published .img.xz into cloud-drive parts and merge them back with checks."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

SCHEMA = 'fsq-image-parts/v1'
HELPER_FILES = ('merge-image-parts.ps1', 'check-image.py', 'image-parts.py')
DEFAULT_PART_MB = 95  # below common 100 MB cloud-drive per-file limits
CHUNK = 1024 * 1024


def sha256(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def read_sidecar_sha(image):
    sidecar = image.with_name(image.name + '.sha256')
    if not sidecar.is_file():
        return None
    first = sidecar.read_text(encoding='utf-8-sig').split()
    if not first or len(first[0]) != 64:
        raise ValueError(f'invalid SHA-256 sidecar: {sidecar}')
    return first[0].lower()


def ensure_space(directory, needed):
    free = shutil.disk_usage(directory).free
    if free < needed:
        raise ValueError(f'not enough free space in {directory}: need {needed}, have {free}')


def write_json(path, data):
    with path.open('w', encoding='utf-8', newline='\n') as stream:
        stream.write(json.dumps(data, ensure_ascii=False, indent=2) + '\n')


def split(args):
    image = Path(args.image).resolve(strict=True)
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    part_size = args.part_size_mb * CHUNK
    if part_size <= 0:
        raise ValueError('--part-size-mb must be positive')

    sidecar_sha = read_sidecar_sha(image)
    source_sha = sha256(image)
    if sidecar_sha and sidecar_sha != source_sha:
        raise ValueError('image SHA-256 does not match its sidecar; refuse to split')
    size = image.stat().st_size
    part_count = (size + part_size - 1) // part_size
    width = max(3, len(str(part_count)))
    manifest_path = out / (image.name + '.parts.json')
    if manifest_path.exists() and not args.force:
        raise ValueError(f'{manifest_path} exists; use --force')
    ensure_space(out, size + 64 * CHUNK)

    parts = []
    with image.open('rb') as source:
        for index in range(1, part_count + 1):
            name = f'{image.name}.part-{index:0{width}d}'
            target = out / name
            temp = target.with_name(target.name + '.tmp')
            digest = hashlib.sha256()
            written = 0
            with temp.open('wb') as sink:
                while written < part_size:
                    block = source.read(min(CHUNK, part_size - written))
                    if not block:
                        break
                    sink.write(block)
                    digest.update(block)
                    written += len(block)
            temp.replace(target)
            parts.append({'name': name, 'bytes': written, 'sha256': digest.hexdigest()})
            print(f'PART {index}/{part_count} {name} {written} bytes')

    if sum(part['bytes'] for part in parts) != size:
        raise ValueError('internal error: split sizes do not add up')

    stem = image.name[:-len('.img.xz')] if image.name.endswith('.img.xz') else image.stem
    sidecars = (
        image.with_name(image.name + '.sha256'),
        image.with_name(stem + '.manifest.json'),
        image.with_name(stem + '.tools.txt'),
    )
    for source_sidecar in sidecars:
        if source_sidecar.is_file():
            shutil.copy2(source_sidecar, out / source_sidecar.name)
    for helper in HELPER_FILES:
        source_helper = Path(__file__).with_name(helper)
        if source_helper.is_file():
            shutil.copy2(source_helper, out / helper)

    manifest = {
        'schema': SCHEMA,
        'created_utc': datetime.now(timezone.utc).isoformat(timespec='seconds'),
        'source': {'file': image.name, 'bytes': size, 'sha256': source_sha},
        'part_size_bytes': part_size,
        'part_count': len(parts),
        'parts': parts,
    }
    write_json(manifest_path, manifest)
    with (out / 'parts.sha256').open('w', encoding='utf-8', newline='\n') as stream:
        stream.write(''.join(f"{part['sha256']}  {part['name']}\n" for part in parts))

    merge_cmd = (
        '@echo off\r\n'
        'setlocal\r\n'
        'cd /d "%~dp0"\r\n'
        f'powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0merge-image-parts.ps1" -Manifest "%~dp0{manifest_path.name}"\r\n'
        'set RC=%ERRORLEVEL%\r\n'
        'echo.\r\n'
        'if "%RC%"=="0" (echo Merge OK.) else (echo Merge FAILED, exit code %RC%.)\r\n'
        'pause\r\n'
        'exit /b %RC%\r\n'
    )
    with (out / 'merge.cmd').open('w', encoding='ascii', newline='') as stream:
        stream.write(merge_cmd)
    (out / '合并说明.txt').write_text(
        '局域网测试镜像分片\n\n'
        f'原文件：{image.name}\n'
        f'原大小：{size} bytes\n'
        f'原 SHA-256：{source_sha}\n'
        f'分片数：{len(parts)}\n\n'
        'Windows：双击 merge.cmd，等待合并和 SHA-256 校验通过。\n'
        '或运行：\n'
        f'  powershell -NoProfile -ExecutionPolicy Bypass -File .\\merge-image-parts.ps1 -Manifest .\\{manifest_path.name}\n\n'
        '合并后可再运行：\n'
        f'  python -B .\\check-image.py --image .\\{image.name}\n'
        f'  python image-parts.py verify --manifest .\\{manifest_path.name} --merged .\\{image.name}\n',
        encoding='utf-8-sig',
    )
    print(f'SPLIT OK: {len(parts)} parts -> {out}')
    print(f'SOURCE SHA-256: {source_sha}')
    return 0


def load_manifest(path):
    manifest_path = Path(path).resolve(strict=True)
    data = json.loads(manifest_path.read_text(encoding='utf-8'))
    if data.get('schema') != SCHEMA:
        raise ValueError(f'unsupported parts manifest: {manifest_path}')
    return manifest_path, data


def part_path(manifest_path, part):
    return manifest_path.parent / part['name']


def verify_parts(manifest_path, data):
    missing = [part['name'] for part in data['parts'] if not part_path(manifest_path, part).is_file()]
    if missing:
        raise ValueError('missing parts: ' + ', '.join(missing))
    for part in data['parts']:
        path = part_path(manifest_path, part)
        size = path.stat().st_size
        if size != part['bytes']:
            raise ValueError(f'part size mismatch: {part["name"]}: {size} != {part["bytes"]}')
        actual = sha256(path)
        if actual != part['sha256']:
            raise ValueError(f'part SHA-256 mismatch: {part["name"]}')
    if sum(part['bytes'] for part in data['parts']) != data['source']['bytes']:
        raise ValueError('part sizes do not add up to source size')
    print(f'PARTS OK: {len(data["parts"])} files, {data["source"]["bytes"]} bytes')
    return sum(part['bytes'] for part in data['parts'])


def xz_test(path):
    try:
        subprocess.run(['xz', '-t', str(path)], check=True)
    except FileNotFoundError:
        print('note: xz not found; skipped xz -t', file=sys.stderr)
    except subprocess.CalledProcessError as error:
        raise ValueError(f'xz -t failed: {path}') from error


def merge(args):
    manifest_path, data = load_manifest(args.manifest)
    total = verify_parts(manifest_path, data)
    output = Path(args.out).resolve() if args.out else manifest_path.parent / data['source']['file']
    if output.exists() and not args.force:
        raise ValueError(f'{output} exists; use --force')
    output.parent.mkdir(parents=True, exist_ok=True)
    ensure_space(output.parent, total + 64 * CHUNK)
    temp = output.with_name(output.name + '.merging')
    if temp.exists():
        temp.unlink()

    digest = hashlib.sha256()
    with temp.open('wb') as sink:
        for part in data['parts']:
            with part_path(manifest_path, part).open('rb') as source:
                while block := source.read(CHUNK):
                    sink.write(block)
                    digest.update(block)
    actual = digest.hexdigest()
    if actual != data['source']['sha256']:
        temp.unlink()
        raise ValueError(f'merged SHA-256 mismatch: {actual} != {data["source"]["sha256"]}')
    temp.replace(output)
    if args.xz_test:
        xz_test(output)
    print(f'MERGE OK: {output}')
    print(f'SHA-256: {actual}')
    return 0


def verify(args):
    manifest_path, data = load_manifest(args.manifest)
    verify_parts(manifest_path, data)
    if args.merged:
        merged = Path(args.merged).resolve(strict=True)
        actual = sha256(merged)
        if actual != data['source']['sha256']:
            raise ValueError(f'merged SHA-256 mismatch: {actual} != {data["source"]["sha256"]}')
        if args.xz_test:
            xz_test(merged)
        print(f'MERGED OK: {merged}')
        print(f'SHA-256: {actual}')
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)

    split_parser = sub.add_parser('split', help='split .img.xz for upload')
    split_parser.add_argument('--image', required=True, type=Path)
    split_parser.add_argument('--out', required=True, type=Path)
    split_parser.add_argument('--part-size-mb', type=int, default=DEFAULT_PART_MB)
    split_parser.add_argument('--force', action='store_true')
    split_parser.set_defaults(func=split)

    merge_parser = sub.add_parser('merge', help='verify parts and concatenate')
    merge_parser.add_argument('--manifest', required=True, type=Path)
    merge_parser.add_argument('--out', type=Path)
    merge_parser.add_argument('--force', action='store_true')
    merge_parser.add_argument('--xz-test', action='store_true')
    merge_parser.set_defaults(func=merge)

    verify_parser = sub.add_parser('verify', help='verify parts and optional merged image')
    verify_parser.add_argument('--manifest', required=True, type=Path)
    verify_parser.add_argument('--merged', type=Path)
    verify_parser.add_argument('--xz-test', action='store_true')
    verify_parser.set_defaults(func=verify)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(1)
