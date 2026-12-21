"""Single source of truth for the claw feature-profile forbidden dependency boundary.

The native gate, the CI Windows recorder and the GitHub workflow previously kept
three separate copies of the forbidden term lists and their per-variant applicability.
This module owns that registry; every consumer imports :func:`forbidden_hits` instead
of restating the regexes.

The registry encodes the canonical, most-strict union of the three former sides:

* ``base`` (8 terms) applies to ``minimal``, ``linux-embedded`` and
  ``linux-embedded-aarch64``;
* ``platform_bridge`` (2 terms) applies to ``minimal`` only;
* ``pc-agent`` declares no forbidden group (its desktop capabilities are legal).

Matching is a cargo tree text substring search, matching the former three sides'
``findall`` / ``re.search`` / ``grep -E`` semantics.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys

#: Core profile forbidden dependencies/features (P_base, 8 terms).
FORBIDDEN_BASE: tuple[str, ...] = (
    'claw-providers',
    'claw-tui',
    'claw-telegram',
    'claw-channels',
    'claw-sandbox',
    'reqwest v',
    'keyring v',
    'claw-tools feature "shell"',
)

#: Extra minimal-only platform/device bridge dependencies (P_extra, 2 terms).
FORBIDDEN_PLATFORM_BRIDGE: tuple[str, ...] = (
    'claw-device-bridge',
    'claw-platform',
)

#: Group name -> terms, so the profile matrix can name groups instead of terms.
_FORBIDDEN_GROUPS: dict[str, tuple[str, ...]] = {
    'base': FORBIDDEN_BASE,
    'platform_bridge': FORBIDDEN_PLATFORM_BRIDGE,
}

#: profile -> forbidden group names applicable to that profile.
FORBIDDEN_BY_PROFILE: dict[str, frozenset[str]] = {
    'minimal': frozenset({'base', 'platform_bridge'}),
    'linux-embedded': frozenset({'base'}),
    'linux-embedded-aarch64': frozenset({'base'}),
    'pc-agent': frozenset(),
}


def forbidden_hits(profile: str, tree_text: str) -> list[str]:
    """Return forbidden terms matched in a cargo tree text for ``profile``.

    Terms are returned in registry order, deduplicated. An unknown profile has
    no declared group and therefore reports no hits.
    """
    groups = FORBIDDEN_BY_PROFILE.get(profile, frozenset())
    hits: list[str] = []
    seen: set[str] = set()
    for group in groups:
        for term in _FORBIDDEN_GROUPS[group]:
            if term not in seen and re.search(re.escape(term), tree_text):
                hits.append(term)
                seen.add(term)
    return hits


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description='Forbidden dependency boundary check for a cargo tree.')
    parser.add_argument('--variant', required=True, help='feature profile (minimal/linux-embedded/linux-embedded-aarch64/pc-agent)')
    parser.add_argument('--tree', required=True, help='path to the captured cargo tree text file')
    args = parser.parse_args(argv)
    tree_text = Path(args.tree).read_text(encoding='utf-8', errors='replace')
    hits = forbidden_hits(args.variant, tree_text)
    if hits:
        print(f'{args.variant} contains a forbidden dependency or feature: {", ".join(hits)}')
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
