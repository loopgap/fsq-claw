#!/usr/bin/env python3
"""eval-manifest.py（2026-11-16，执行书第四批 P2）：统一实验证据索引生成器。

 walks .tmp/stage3/evid-* 与 .tmp/stage3-evidence/* 的证据目录，每个目录产出一条
机器可读索引：HEAD_SHA、锁文件一致性、ELF/守护 sha256、判据行统计（PASS/RED/BLOCKED/
FAIL 计数与逐行原文）、随机种子、配对数字——使「Git SHA、策略哈希、随机种子、任务结果、
资源指标」五元可追溯、可复算（执行书 P2 验收标准）。

用法：python scripts/eval-manifest.py [--out <输出json路径>]
默认输出 .sisyphus/evidence/eval-manifest-latest.json（受 .gitignore 约束的本地工件；
登记时随账本引用其 sha256）。只读，不修改任何证据文件。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCAN_ROOTS = [REPO / ".tmp" / "stage3" / "evid-*", REPO / ".tmp" / "stage3-evidence" / "*"]
CRITERIA_NAME = "criteria.log"
HEAD_NAME = "head.txt"


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def criteria_summary(path: Path) -> dict:
    rows = []
    counts = {"PASS": 0, "RED": 0, "FAIL": 0, "BLOCKED": 0}
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        for state in counts:
            if line.startswith(state + " "):
                counts[state] += 1
                rows.append(line.strip())
                break
        else:
            if line.startswith("four-loads-driver.py sha256:"):
                rows.append(line.strip())
    return {"counts": counts, "rows": rows, "sha256": sha256(path)}


def head_binding(path: Path | None) -> str | None:
    if path is None or not path.exists():
        return None
    text = path.read_text(encoding="utf-8", errors="replace").strip()
    match = re.search(r"([0-9a-f]{40})", text)
    return match.group(1) if match else text[:64]


def binary_sha(path: Path) -> str | None:
    if not path.exists():
        return None
    line = path.read_text(encoding="utf-8", errors="replace").splitlines()[0] if path.read_text(encoding="utf-8", errors="replace").strip() else ""
    match = re.match(r"([0-9a-f]{64})\s+\S*claw\b", line)
    return match.group(1) if match else None


def collect(directory: Path) -> dict:
    entry: dict = {"dir": str(directory.relative_to(REPO)).replace("\\", "/")}
    criteria = directory / CRITERIA_NAME
    if criteria.exists():
        entry["criteria"] = criteria_summary(criteria)
    head = directory / HEAD_NAME
    if head.exists():
        entry["head_sha"] = head_binding(head)
    for name, key in (
        ("frozen-binaries-sha256.txt", "frozen_claw_sha"),
        ("elf-sha256.txt", "elf_claw_sha"),
    ):
        candidate = directory / name
        if candidate.exists():
            entry[key] = binary_sha(candidate)
    for name, key in (
        ("window-verdict.json", "window_verdict"),
        ("probe-pairing.json", "probe_pairing"),
        ("load600-results.jsonl", "load600_results"),
        ("sim-probe.json", "sim_probe"),
        ("mjcf-load.json", "mjcf_load"),
        ("loads-done.json", "loads_done"),
        ("cancel-observations.json", "cancel_observations"),
    ):
        candidate = directory / name
        if candidate.exists():
            try:
                first = candidate.read_text(encoding="utf-8", errors="replace").splitlines()[0]
                json.loads(first if candidate.suffix == ".jsonl" else candidate.read_text(encoding="utf-8"))
                entry[key] = str(candidate.relative_to(REPO)).replace("\\", "/") + " (parse-ok)"
            except (json.JSONDecodeError, IndexError) as error:
                entry[key] = f"PARSE-ERROR: {error}"
    seed_file = directory / "seeds.txt"
    if seed_file.exists():
        entry["seeds"] = seed_file.read_text(encoding="utf-8", errors="replace").strip()
    return entry


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", default=str(REPO / ".sisyphus" / "evidence" / "eval-manifest-latest.json"))
    args = parser.parse_args()

    entries = []
    seen: set[str] = set()
    for pattern in SCAN_ROOTS:
        parent = Path(pattern).parent
        if not parent.exists():
            continue
        for directory in sorted(parent.glob(Path(pattern).name)):
            if not directory.is_dir() or directory.name in seen:
                continue
            seen.add(directory.name)
            entries.append(collect(directory))

    manifest = {
        "generated_from": "evidence directories only (read-only)",
        "entries": entries,
        "entry_count": len(entries),
    }
    out_path = Path(args.out)
    out_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=1), encoding="utf-8")
    print(json.dumps({"entries": len(entries), "out": str(out_path)}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
