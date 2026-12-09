"""Regenerate checked-in GUI icons with the installed, locked Tauri CLI."""
import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def generate(root=ROOT):
    gui = Path(root) / 'crates/claw-gui'
    source = gui / 'public/brand/claw-app-icon.svg'
    if not source.is_file():
        raise ValueError(f'GUI icon source missing: {source}')
    # Use the checked-in npm dependency, never npx package installation.
    cli = gui / 'node_modules/@tauri-apps/cli/tauri.js'
    if not cli.is_file():
        raise ValueError('run the locked GUI npm install before generating icons')
    command = ['node', str(cli), 'icon', str(source)]
    subprocess.run([*command, '--output', str(gui / 'src-tauri/icons')], cwd=gui, check=True)
    shutil.copyfile(gui / 'src-tauri/icons/icon.png', gui / 'public/brand/claw-app-icon.png')
    temporary_root = Path(root) / '.tmp'
    temporary_root.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='gui-icons-', dir=temporary_root) as temporary:
        subprocess.run([*command, '--png', '180', '--output', temporary], cwd=gui, check=True)
        shutil.copyfile(Path(temporary) / '180x180.png', gui / 'public/brand/claw-touch-icon.png')


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=ROOT)
    args = parser.parse_args(argv)
    generate(args.root)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
