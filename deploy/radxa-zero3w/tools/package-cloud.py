"""Build a simple cloud-drive package: one zip per part, one-click merge.cmd."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

CHUNK = 1024 * 1024
DEFAULT_PART_MB = 90
EXPECTED_SCHEMA = 'fsq-cloud-package/v3'


def sha256(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def source_sha(image):
    sidecar = image.with_name(image.name + '.sha256')
    if sidecar.is_file():
        first = sidecar.read_text(encoding='utf-8-sig').split()
        if not first or len(first[0]) != 64:
            raise ValueError(f'invalid SHA-256 sidecar: {sidecar}')
        expected = first[0].lower()
        actual = sha256(image)
        if actual != expected:
            raise ValueError('image SHA-256 does not match its sidecar')
        return actual
    return sha256(image)


def render_pdf(markdown, target, font):
    pandoc = shutil.which('pandoc')
    if not pandoc:
        raise ValueError('pandoc not found; cannot generate README.pdf')
    temp = target.with_name('.README.tmp.md')
    temp.write_text(markdown, encoding='utf-8', newline='\n')
    try:
        subprocess.run([
            pandoc, str(temp), '-o', str(target), '--pdf-engine=xelatex',
            '--metadata', f'title={target.stem}',
            '-V', f'mainfont={font}',
            '-V', f'CJKmainfont={font}',
            '-V', 'geometry:a4paper',
            '-V', 'geometry:margin=1.5cm',
            '-V', 'fontsize=10pt',
        ], check=True)
    except subprocess.CalledProcessError as error:
        raise ValueError(f'pandoc failed to generate {target}') from error
    finally:
        temp.unlink(missing_ok=True)


def merge_cmd(name, count, width):
    return f'''@echo off
setlocal EnableExtensions
set "ROOT=%~dp0"
if not exist "%ROOT%{name}-{1:0{width}d}.zip" set "ROOT=%~dp0.."
for %%I in ("%ROOT%") do set "ROOT=%%~fI"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0merge.ps1" -Root "%ROOT%"
set RC=%ERRORLEVEL%
echo.
if "%RC%"=="0" (echo Merge OK.) else (echo Merge FAILED, exit code %RC%.)
pause
exit /b %RC%
'''


def merge_ps1(name, expected, count, width):
    return rf'''param([string]$Root)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$tools = Split-Path -Parent $MyInvocation.MyCommand.Path
if ($Root) {{
    $root = [IO.Path]::GetFullPath($Root)
}} else {{
    $root = $tools
    if (-not (Test-Path -LiteralPath (Join-Path $root '{name}-{1:0{width}d}.zip'))) {{
        $root = Split-Path -Parent $root
    }}
}}
$out = Join-Path $root '{name}.img.xz'
$temp = "$out.merging"
if (Test-Path -LiteralPath $out) {{ Remove-Item -LiteralPath $out -Force }}
if (Test-Path -LiteralPath $temp) {{ Remove-Item -LiteralPath $temp -Force }}
$zips = @(Get-ChildItem -LiteralPath $root -File | Where-Object {{ $_.Name -match '^{name}-\d{{{width}}}\.zip$' }} | Sort-Object Name)
if ($zips.Count -ne {count}) {{ throw "expected {count} part zip files, found $($zips.Count)" }}
$sink = [IO.File]::Create($temp)
try {{
    foreach ($zipPath in $zips) {{
        $zip = [IO.Compression.ZipFile]::OpenRead($zipPath.FullName)
        try {{
            if ($zip.Entries.Count -ne 1) {{ throw "zip must contain one entry: $($zipPath.Name)" }}
            $input = $zip.Entries[0].Open()
            try {{ $input.CopyTo($sink) }} finally {{ $input.Dispose() }}
        }} finally {{
            $zip.Dispose()
        }}
    }}
}} finally {{
    $sink.Dispose()
}}
$actual = (Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash.ToLower()
if ($actual -ne '{expected}') {{
    Remove-Item -LiteralPath $temp -Force
    throw "SHA-256 mismatch: $actual"
}}
Move-Item -LiteralPath $temp -Destination $out -Force
Write-Host "Merge OK: $out"
Write-Host "SHA-256: $actual"
'''


def merge_sh(name, count, width):
    return f'''#!/bin/sh
set -eu
TOOLS=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT="$TOOLS"
if [ ! -f "$ROOT/{name}-{1:0{width}d}.zip" ]; then ROOT=$(dirname "$ROOT"); fi
cd "$ROOT"
OUT="{name}.img.xz"
rm -f "$OUT"
if command -v unzip >/dev/null 2>&1; then
    for z in {name}-[0-9]*.zip; do unzip -p "$z" >> "$OUT"; done
elif command -v python3 >/dev/null 2>&1; then
    python3 - "$OUT" "{name}" <<'PY'
import sys, zipfile, glob
out, name = sys.argv[1], sys.argv[2]
with open(out, 'wb') as sink:
    for path in sorted(glob.glob(name + '-[0-9]*.zip')):
        with zipfile.ZipFile(path) as archive:
            sink.write(archive.read(archive.namelist()[0]))
PY
else
    echo "Need unzip or python3" >&2
    exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$TOOLS/{name}.sha256"
else
    shasum -a 256 -c "$TOOLS/{name}.sha256"
fi
echo "Merge OK: $OUT"
'''


def build(args):
    image = Path(args.image).resolve(strict=True)
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    name = args.name
    part_size = args.part_size_mb * CHUNK
    if part_size <= 0:
        raise ValueError('--part-size-mb must be positive')
    existing_parts = list(out.glob(f'{name}.part*')) + list(out.glob(f'{name}-[0-9]*.zip'))
    if existing_parts and not args.force:
        raise ValueError(f'{out} already contains {name} parts; use --force')
    if args.force:
        for existing in existing_parts:
            existing.unlink()
        for stale in ('README.md', 'README.pdf', 'README.txt', 'merge.cmd', 'merge.sh', 'merge.ps1', 'package.json', '合并.cmd', f'{name}.img.xz', f'{name}.sha256', f'{name}.manifest.json', f'{name}.tools.txt', f'{name}-tools.zip'):
            path = out / stale
            if path.exists():
                path.unlink()
    expected = source_sha(image)
    size = image.stat().st_size
    if getattr(args, 'parts', None):
        if args.parts <= 0:
            raise ValueError('--parts must be positive')
        part_size = (size + args.parts - 1) // args.parts
    count = (size + part_size - 1) // part_size
    width = max(2, len(str(count)))
    free = shutil.disk_usage(out).free
    if free < size + 64 * CHUNK:
        raise ValueError(f'not enough free space in {out}: need {size}, have {free}')

    parts = []
    with image.open('rb') as source:
        for index in range(1, count + 1):
            part_name = f'{name}-{index:0{width}d}'
            temp = out / (part_name + '.tmp')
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
            zip_name = part_name + '.zip'
            with zipfile.ZipFile(out / zip_name, 'w', compression=zipfile.ZIP_STORED) as archive:
                archive.write(temp, arcname=part_name)
            temp.unlink()
            parts.append({'name': part_name, 'zip': zip_name, 'bytes': written, 'sha256': digest.hexdigest()})
            print(f'PART {index}/{count} {zip_name} {written} bytes')
    if sum(part['bytes'] for part in parts) != size:
        raise ValueError('internal error: split sizes do not add up')

    stem = image.name[:-len('.img.xz')] if image.name.endswith('.img.xz') else image.stem
    metadata = {
        'schema': EXPECTED_SCHEMA,
        'name': name,
        'source': {'file': image.name, 'bytes': size, 'sha256': expected},
        'part_size_bytes': part_size,
        'part_count': count,
        'parts': parts,
    }
    tools_zip = out / f'{name}-tools.zip'
    with zipfile.ZipFile(tools_zip, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr('merge.cmd', merge_cmd(name, count, width).encode('ascii'))
        archive.writestr('merge.ps1', merge_ps1(name, expected, count, width).encode('utf-8'))
        archive.writestr('merge.sh', merge_sh(name, count, width).encode('utf-8'))
        archive.writestr(f'{name}.sha256', f'{expected}  {name}.img.xz\n')
        for source_sidecar, target_name in (
            (image.with_name(stem + '.manifest.json'), f'{name}.manifest.json'),
            (image.with_name(stem + '.tools.txt'), f'{name}.tools.txt'),
        ):
            if source_sidecar.is_file():
                archive.write(source_sidecar, arcname=target_name)
        archive.writestr('package.json', json.dumps(metadata, ensure_ascii=False, indent=2) + '\n')

    readme = (
        f'# {name} — Radxa Zero 3W 1G 测试镜像\n\n'
        '## 合并\n\n'
        '每个分片是 zip；工具会直接读取 zip 内文件，不需要手工解压分片。\n\n'
        f'1. 解压 `{name}-tools.zip` 到本目录（与分片同级）。\n'
        '2. Windows 双击 `merge.cmd`；macOS/Linux 运行 `sh merge.sh`。\n'
        f'3. 得到 `{name}.img.xz`，脚本会自动校验 SHA-256。\n\n'
        '手工最简命令（macOS/Linux，先解压工具包）：\n\n'
        '```sh\n'
        f'unzip {name}-tools.zip\n'
        f'for z in {name}-[0-9]*.zip; do unzip -p "$z" >> {name}.img.xz; done\n'
        f'sha256sum -c {name}.sha256\n'
        '```\n\n'
        '## 文件\n\n'
        f'- 分片：`{name}-{1:0{width}d}.zip` ... `{name}-{count:0{width}d}.zip`\n'
        f'- 工具：`{name}-tools.zip`\n'
        f'- 合并后 SHA-256：`{expected}`\n\n'
        f'原始镜像：`{image.name}`（{size} bytes）\n'
    )
    render_pdf(readme, out / 'README.pdf', args.pdf_font)
    print(f'PACKAGE OK: {count} zip parts + {tools_zip.name} + README.pdf -> {out}')
    print(f'SHA-256: {expected}')
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', required=True, type=Path)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--name', required=True)
    parser.add_argument('--part-size-mb', type=int, default=DEFAULT_PART_MB)
    parser.add_argument('--parts', type=int)
    parser.add_argument('--pdf-font', default='Microsoft YaHei')
    parser.add_argument('--force', action='store_true')
    return build(parser.parse_args(argv))


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(1)
