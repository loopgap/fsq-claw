# Offline Debian package payload

This directory is part of the image build input, not a runtime package source.

## avahi-utils

- Package: avahi-utils
- Version: 0.8-10+deb12u1
- Architecture: arm64
- Size: 43,460 bytes
- SHA256: 870c3e741bb36d622417892f1e5fc5c4f78248372a6db0dea0f55b74d1ad33fe
- Source: https://deb.debian.org/debian/pool/main/a/avahi/avahi-utils_0.8-10+deb12u1_arm64.deb
- License: see `usr/share/doc/avahi-utils/copyright` inside the package; the main Avahi code is LGPL-2.0-or-later, with separately listed component licenses.

B1 already has avahi-daemon and all library dependencies used by these utilities.
The build extracts the package with dpkg-deb -x instead of invoking dpkg from
the image postinst; rsdk install holds the outer dpkg lock while postinst runs.
This provides avahi-resolve for the one-shot host-name conflict check without
requiring the board to download anything at first boot.

Do not replace this file with an unverified download. Check the SHA256 and
architecture before rebuilding.
