#!/usr/bin/env python3
"""Exercise SQLite's disk-full path in a new, quota-limited container layer."""

import json
import os
import sqlite3
import sys
from pathlib import Path


def main() -> int:
    if os.environ.get("CLAW_QUOTA_PROBE") != "1" or not Path("/.dockerenv").is_file():
        print("A dedicated Docker container and CLAW_QUOTA_PROBE=1 are required", file=sys.stderr)
        return 2

    parent = Path(os.environ.get("CLAW_QUOTA_PARENT", "/"))
    if not parent.is_absolute() or not parent.is_mount():
        print("The probe parent must be an existing filesystem mount", file=sys.stderr)
        return 2
    initial = os.statvfs(parent)
    directory = parent / "claw-quota-probe"
    try:
        directory.mkdir(mode=0o700)
    except FileExistsError:
        print("Refusing to use an existing probe directory", file=sys.stderr)
        return 2
    temporary = directory / "tmp"
    temporary.mkdir(mode=0o700)
    os.environ["SQLITE_TMPDIR"] = str(temporary)
    os.environ["TMPDIR"] = str(temporary)

    database = directory / "state.sqlite3"
    connection = sqlite3.connect(database)
    try:
        mode = connection.execute("PRAGMA journal_mode=WAL").fetchone()[0]
        if mode.lower() != "wal":
            print("WAL mode unavailable", file=sys.stderr)
            return 1
        connection.execute("PRAGMA wal_autocheckpoint=0")
        connection.execute("CREATE TABLE payload (value BLOB)")
        connection.commit()
        for index in range(1024):
            try:
                connection.execute("INSERT INTO payload VALUES (zeroblob(1048576))")
                connection.commit()
            except sqlite3.OperationalError as error:
                if getattr(error, "sqlite_errorcode", None) != sqlite3.SQLITE_FULL:
                    raise
                sizes = {}
                for path in sorted(directory.iterdir()):
                    if path.is_file():
                        sizes[path.name] = path.stat().st_size
                final = os.statvfs(parent)
                image = os.environ.get("CLAW_QUOTA_IMAGE")
                image_bytes = Path(image).stat().st_size if image else None
                total = initial.f_blocks * initial.f_frsize
                print(json.dumps({
                    "result": "SQLITE_FULL",
                    "sqlite_version": sqlite3.sqlite_version,
                    "committed_chunks": index,
                    "image_bytes": image_bytes,
                    "filesystem_total_bytes": total,
                    "filesystem_metadata_bytes": max(0, image_bytes - total) if image_bytes is not None else None,
                    "initial_free_bytes": initial.f_bfree * initial.f_frsize,
                    "initial_available_bytes": initial.f_bavail * initial.f_frsize,
                    "initial_reserved_bytes": (initial.f_bfree - initial.f_bavail) * initial.f_frsize,
                    "final_free_bytes": final.f_bfree * final.f_frsize,
                    "final_available_bytes": final.f_bavail * final.f_frsize,
                    "file_sizes": sizes,
                }))
                return 0
        print("SQLite did not reach its disk limit within 1 GiB of payload", file=sys.stderr)
        return 1
    finally:
        connection.close()


if __name__ == "__main__":
    raise SystemExit(main())
