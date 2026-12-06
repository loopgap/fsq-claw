#!/usr/bin/env python3
"""Deterministic tests for the NetworkManager profile renderer.

These are host-side template/model tests.  They do not claim that a radio,
DHCP server, or Avahi peer was exercised.
"""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

IMAGE_DIR = Path(__file__).resolve().parents[1] / "image"
sys.path.insert(0, str(IMAGE_DIR))

import render_networks as rn  # noqa: E402


def network(**overrides: object) -> dict[str, object]:
    value: dict[str, object] = {
        "name": "test-net",
        "ssid": "radxa-test",
        "security": "wpa-psk",
        "psk": "test-password-123",
        "autoconnect": True,
        "priority": 80,
        "ipv4": {"method": "auto"},
        "ipv6": {"method": "auto"},
        "default_route": True,
    }
    value.update(overrides)
    return value


class RendererTests(unittest.TestCase):
    def test_example_renders_canonical_test_profile(self) -> None:
        example = json.loads((IMAGE_DIR / "networks.example.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "networks.json"
            source.write_text(json.dumps(example), encoding="utf-8")
            networks = rn.load_networks(source)
        self.assertEqual([n["priority"] for n in networks], [100])
        self.assertEqual([n["ssid"] for n in networks], ["radxa-test"])
        rendered = rn.render(networks[0])
        self.assertIn("ssid=radxa-test", rendered)
        self.assertIn("psk=00000000", rendered)
        self.assertIn("autoconnect=true", rendered)
        self.assertIn("autoconnect-retries=0", rendered)

    def test_duplicate_ssid_is_refused(self) -> None:
        document = {"networks": [network(name="one"), network(name="two")]}
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "networks.json"
            source.write_text(json.dumps(document), encoding="utf-8")
            with self.assertRaises(SystemExit) as raised:
                rn.load_networks(source)
        self.assertIn("duplicate SSID", str(raised.exception))

    def test_special_characters_are_quoted_and_escaped(self) -> None:
        item = network(
            name='Café "Lab"; #1',
            ssid='Café "Lab"; #1',
            psk='p@ss "word"; # x',
        )
        rendered = rn.render(rn.validate_network(item, 0))
        self.assertIn('ssid="Café \\"Lab\\"; #1"', rendered)
        self.assertIn('id="Café \\"Lab\\"; #1"', rendered)
        self.assertIn('psk="p@ss \\"word\\"; # x"', rendered)

    def test_invalid_security_and_ipv4_are_rejected(self) -> None:
        for item in (
            network(security="open"),
            network(ipv4={"method": "manual"}),
            network(priority=1000),
        ):
            with self.assertRaises(SystemExit):
                rn.validate_network(item, 0)

    def test_default_route_and_ipv6_controls(self) -> None:
        rendered = rn.render(
            rn.validate_network(
                network(autoconnect=False, default_route=False, ipv6={"method": "disabled"}),
                0,
            )
        )
        self.assertIn("autoconnect=false", rendered)
        self.assertIn("never-default=true", rendered)
        self.assertIn("method=disabled", rendered)

    def test_uuid_is_deterministic(self) -> None:
        first = rn.render(rn.validate_network(network(), 0))
        second = rn.render(rn.validate_network(network(), 0))
        self.assertEqual(first, second)
        self.assertIn("uuid=", first)

    def test_cli_writes_profiles_without_printing_psk(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "networks.json"
            source.write_text(
                json.dumps({"networks": [network(name="one"), network(name="two", ssid="FSQ-TWO")]}),
                encoding="utf-8",
            )
            out = root / "out"
            result = subprocess.run(
                [sys.executable, str(IMAGE_DIR / "render_networks.py"), "--input", str(source), "--out", str(out)],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(result.stdout.strip(), "rendered 2 network profile(s)")
            self.assertNotIn("test-password-123", result.stdout + result.stderr)
            self.assertEqual(len(list(out.glob("fsq-*.nmconnection"))), 2)


if __name__ == "__main__":
    unittest.main()
