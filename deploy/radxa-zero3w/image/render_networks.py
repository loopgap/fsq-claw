#!/usr/bin/env python3
"""Render structured Wi-Fi definitions into NetworkManager keyfiles.

The input is a JSON document owned by the build operator and stored outside
the repository (normally $HOME/radxa/secrets/networks.json, mode 0600).  This
program never prints pre-shared keys.  It rejects ambiguous definitions rather
than relying on NetworkManager's undocumented tie-breaking behaviour.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import uuid
from pathlib import Path


PREFIX = "fsq-"
SAFE_SLUG = re.compile(r"[^a-z0-9]+")
SAFE_VALUE = re.compile(r"^[A-Za-z0-9_.:/@+-]+$")
NAME_PREFIXES = {"wpa-psk": "wpa-psk", "sae": "sae"}


def fail(message: str) -> None:
    raise SystemExit(f"render_networks.py: {message}")


def keyfile_value(value: str) -> str:
    """Quote a keyfile string when it contains syntax-significant characters."""
    if value and SAFE_VALUE.fullmatch(value):
        return value
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


def require_bool(value: object, field: str, default: bool) -> bool:
    if value is None:
        return default
    if not isinstance(value, bool):
        fail(f"{field} must be a boolean")
    return value


def require_text(value: object, field: str, max_chars: int) -> str:
    if not isinstance(value, str) or not value:
        fail(f"{field} must be a non-empty string")
    if len(value) > max_chars:
        fail(f"{field} is longer than {max_chars} characters")
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in value):
        fail(f"{field} contains a control character")
    return value


def validate_network(raw: object, index: int) -> dict[str, object]:
    where = f"networks[{index}]"
    if not isinstance(raw, dict):
        fail(f"{where} must be an object")

    name = require_text(raw.get("name"), f"{where}.name", 64)
    ssid = require_text(raw.get("ssid"), f"{where}.ssid", 128)
    if len(ssid.encode("utf-8")) > 32:
        fail(f"{where}.ssid exceeds the 32-byte 802.11 limit")

    security = raw.get("security")
    if security not in NAME_PREFIXES:
        fail(f"{where}.security must be one of: wpa-psk, sae")
    psk = raw.get("psk")
    if not isinstance(psk, str) or not (8 <= len(psk.encode("utf-8")) <= 63):
        fail(f"{where}.psk must be an 8..63 byte passphrase")
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in psk):
        fail(f"{where}.psk contains a control character")

    autoconnect = require_bool(raw.get("autoconnect"), f"{where}.autoconnect", True)
    priority = raw.get("priority", 0)
    if isinstance(priority, bool) or not isinstance(priority, int) or not 0 <= priority <= 999:
        fail(f"{where}.priority must be an integer in 0..999")
    default_route = require_bool(raw.get("default_route"), f"{where}.default_route", True)
    hidden = require_bool(raw.get("hidden"), f"{where}.hidden", False)

    ipv4 = raw.get("ipv4", {})
    if not isinstance(ipv4, dict) or ipv4.get("method", "auto") != "auto":
        fail(f"{where}.ipv4.method must be auto")
    ipv6 = raw.get("ipv6", {})
    if not isinstance(ipv6, dict):
        fail(f"{where}.ipv6 must be an object")
    ipv6_method = ipv6.get("method", "auto")
    if ipv6_method not in {"auto", "disabled", "ignore", "dhcp", "link-local"}:
        fail(f"{where}.ipv6.method is not supported")

    return {
        "name": name,
        "ssid": ssid,
        "security": security,
        "psk": psk,
        "autoconnect": autoconnect,
        "priority": priority,
        "default_route": default_route,
        "hidden": hidden,
        "ipv6_method": ipv6_method,
    }


def load_networks(path: Path) -> list[dict[str, object]]:
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        fail(f"network file not found: {path}")
    except json.JSONDecodeError as error:
        fail(f"network file is not valid JSON: {error.msg}")
    if not isinstance(document, dict) or not isinstance(document.get("networks"), list):
        fail("network file must be an object with a networks array")
    networks = document["networks"]
    if not networks:
        fail("networks array is empty")
    if len(networks) > 32:
        fail("at most 32 networks are supported")

    parsed = [validate_network(item, index) for index, item in enumerate(networks)]
    names: set[str] = set()
    ssids: set[str] = set()
    for network in parsed:
        name = str(network["name"])
        ssid = str(network["ssid"])
        if name in names:
            fail(f"duplicate connection name: {name!r}")
        if ssid in ssids:
            fail(f"duplicate SSID is ambiguous and is refused: {ssid!r}")
        names.add(name)
        ssids.add(ssid)
    return parsed


def render(network: dict[str, object]) -> str:
    name = str(network["name"])
    ssid = str(network["ssid"])
    security = str(network["security"])
    psk = str(network["psk"])
    priority = int(network["priority"])
    autoconnect = "true" if network["autoconnect"] else "false"
    ipv6_method = str(network["ipv6_method"])

    lines = [
        "[connection]",
        f"id={keyfile_value(name)}",
        f"uuid={uuid.uuid5(uuid.NAMESPACE_URL, f'fsq-test:{name}:{ssid}')}",
        "type=wifi",
        f"autoconnect={autoconnect}",
        f"autoconnect-priority={priority}",
        # 0 means retry indefinitely: the hotspot may start after the board.
        "autoconnect-retries=0",
        "",
        "[wifi]",
        f"ssid={keyfile_value(ssid)}",
        "mode=infrastructure",
        "powersave=2",
        "cloned-mac-address=permanent",
    ]
    if network["hidden"]:
        lines.append("hidden=true")
    lines.extend([
        "",
        "[802-11-wireless-security]",
        f"key-mgmt={NAME_PREFIXES[security]}",
        f"psk={keyfile_value(psk)}",
        "",
        "[ipv4]",
        "method=auto",
    ])
    if not network["default_route"]:
        lines.append("never-default=true")
    lines.extend([
        "",
        "[ipv6]",
        f"method={ipv6_method}",
    ])
    if not network["default_route"]:
        lines.append("never-default=true")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    networks = load_networks(args.input)
    args.out.mkdir(parents=True, exist_ok=True)
    for stale in args.out.glob(f"{PREFIX}*.nmconnection"):
        stale.unlink()

    slugs: set[str] = set()
    for network in networks:
        slug = SAFE_SLUG.sub("-", str(network["name"]).lower()).strip("-")[:40] or "network"
        if slug in slugs:
            fail(f"connection names produce the same file slug: {network['name']!r}")
        slugs.add(slug)
        target = args.out / f"{PREFIX}{slug}.nmconnection"
        temporary = target.with_suffix(".tmp")
        temporary.write_text(render(network), encoding="utf-8")
        os.chmod(temporary, 0o600)
        temporary.replace(target)
        # NTFS/DrvFs does not expose POSIX modes.  The image build always runs
        # on WSL ext4 and verify.sh checks the resulting package payload.
        if os.name != "nt" and (target.stat().st_mode & 0o777) != 0o600:
            fail(f"could not set 0600 on {target}")

    print(f"rendered {len(networks)} network profile(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
