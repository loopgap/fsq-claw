"""Verify an image, then open the operator-controlled Windows Rufus GUI.

This command never selects a device or starts flashing.
"""
import argparse
import importlib.util
import os
from pathlib import Path
import subprocess


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', type=Path, required=True)
    parser.add_argument('--sha-file', type=Path)
    parser.add_argument('--rufus', type=Path, default=Path(__file__).with_name('rufus-4.16.exe'))
    args = parser.parse_args(argv)
    if os.name != 'nt':
        raise ValueError('Rufus GUI requires Windows; image verification is cross-platform')
    spec = importlib.util.spec_from_file_location('check_image', Path(__file__).with_name('check-image.py'))
    check = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(check)
    check.verify(args.image, args.sha_file)
    executable = args.rufus.resolve(strict=True)
    print('Verify the target card and its capacity in Rufus. Select the verified image:', args.image)
    print('Device selection and START confirmation remain manual; no disk has been written.')
    subprocess.Popen([str(executable)])
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
