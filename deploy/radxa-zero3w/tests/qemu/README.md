# QEMU full-system boot harness (test-only kernel)

## Why this exists

The image vendor kernel `6.1.84-10-rk2410-nocsf` cannot be used for QEMU
full-system boot as-is. Its `/boot/config-6.1.84-10-rk2410-nocsf` has:

```text
# CONFIG_VIRTIO_MMIO is not set
# CONFIG_VIRTIO_PCI is not set
# CONFIG_VIRTIO_BLK is not set
# CONFIG_SCSI_VIRTIO is not set
# CONFIG_SERIAL_AMBA_PL011 is not set
# CONFIG_NET_9P is not set
```

Thus QEMU `virt` cannot provide a block device, serial console, or 9P
transport to that kernel. This is a **kernel configuration** limitation, not
a bug in the image rootfs.

## Fix

`build-qemu-kernel.sh` builds a separate mainline Linux `6.1.84` arm64
kernel with the same version as the vendor kernel, using `defconfig` plus
the QEMU transport options (`VIRTIO_MMIO`, `VIRTIO_BLK`, `VIRTIO_PCI`,
`PL011`, `9P`). The resulting `Image` is a **test-only host artifact**:

- it is **not** baked into the image and does not replace the vendor kernel;
- it boots the actual image rootfs read-only via a QEMU qcow2 overlay;
- it proves kernel + rootfs + systemd userspace boot, not RK3568 hardware,
  U-Boot, NPU, camera, audio, or board HIL.

`boot-image-qemu.sh` creates the overlay, boots with serial logging, and
checks for systemd multi-user markers. The base raw image is never written.

## Usage

```bash
# 1. Build the test kernel (downloads linux-6.1.84.tar.xz once; CONFIG_IPV6=y).
sudo bash deploy/radxa-zero3w/tests/qemu/build-qemu-kernel.sh \
  --workdir /home/radxa/radxa/qemu-kernel \
  --out /home/radxa/radxa/qemu-kernel/out-ipv6

# 2. Boot the current general-r2 raw image read-only, with NIC + IPv6.
sudo bash deploy/radxa-zero3w/tests/qemu/boot-image-qemu.sh \
  --image /home/radxa/radxa/work/fsq-camera-20261212-general-r2.img \
  --kernel /home/radxa/radxa/qemu-kernel/out-ipv6/Image \
  --out .sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/qemu-fullboot-net-ipv6 \
  --timeout 240 --network
```

Expected result: the script prints `QEMU_BOOT_PASS`; `boot-check.log` has
`BOOT_MARKER=1`, `PANIC_MARKER=0`, and `serial.log` has `Reached target`
and a `login:` prompt. A timeout after boot is expected because the guest
has no poweroff trigger; the harness treats `timeout(124)` as normal when the
boot markers are present.

## Kernel options (asserted by build script)

| Kconfig | Why QEMU virt needs it |
|---|---|
| `CONFIG_PCI_HOST_GENERIC` + `CONFIG_VIRTIO_PCI` | PCIe host bridge and PCI virtio transport |
| `CONFIG_VIRTIO_MMIO` + `CONFIG_VIRTIO_BLK` | MMIO virtio block device for `root=/dev/vda3` |
| `CONFIG_SERIAL_AMBA_PL011` + `CONFIG_SERIAL_AMBA_PL011_CONSOLE` | `ttyAMA0` serial console (`console=ttyAMA0`) |
| `CONFIG_VIRTIO_CONSOLE` + `CONFIG_VIRTIO_NET` | optional virtio console/network transport |
| `CONFIG_NET_9P` + `CONFIG_NET_9P_VIRTIO` + `CONFIG_9P_FS` + `9P_FS_POSIX_ACL` + `9P_FS_SECURITY` | host 9P share mount |
| `CONFIG_IPV6` | IPv6 is built in (`=y`, not `=m`), so the guest systemd boot can create IPv6 sockets without loading an unavailable module; this is what lets `claw-gateway` and the Samba daemons get past address-family setup |
| `CONFIG_EXT4_FS` + `CONFIG_DEVTMPFS` + `CONFIG_BLK_DEV_INITRD` | actual rootfs and initramfs-less direct boot |

The build script runs `scripts/config --enable ...`, `olddefconfig`, and then
greps each required `=y`; a missing option fails the build before `Image` is
copied.

## QEMU parameters

| Parameter | Value / purpose |
|---|---|
| machine / CPU | `-machine virt,accel=tcg -cpu max` (no KVM on the WSL host) |
| memory / SMP | `-m 2048`, `-smp 4` |
| kernel / cmdline | `-kernel <Image>`, `console=ttyAMA0 earlycon=pl011,0x09000000 root=/dev/vda3 rw rootwait rootfstype=ext4` |
| disk | qcow2 overlay backed by the raw image, `virtio-blk-device` (full boot) / `virtio-blk-pci` (PCI smoke) |
| serial | `-serial file:<serial.log>` (full boot) / `-serial stdio` (PCI/9P smoke) |
| 9P | `-fsdev local,...,security_model=none` + `virtio-9p-device`/`virtio-9p-pci`, `mount_tag=host0` |

The full-system boot intentionally runs until `timeout`; the PCI/9P smoke
exits with `poweroff -f` inside the `init=/bin/sh` shell. The full-boot
cmdline additionally sets `systemd.unit=multi-user.target`,
`systemd.show_status=1`, and `systemd.log_target=console`; with
`--network` it appends `ip=dhcp`.

## PCI + 9P smoke

`boot-pci-9p.sh` boots the same rootfs with `init=/bin/sh`, uses
`virtio-blk-pci` and `virtio-9p-pci`, mounts the host share, and checks
`QEMU_PCI_BLK_PASS` / `QEMU_9P_MOUNT_PASS` / `QEMU_9P_FILE_PASS`:

```bash
sudo bash deploy/radxa-zero3w/tests/qemu/boot-pci-9p.sh \
  --image /home/radxa/radxa/work/fsq-camera-20261212-general-r2.img \
  --kernel /home/radxa/radxa/qemu-kernel/out-ipv6/Image \
  --out .sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/qemu-fullboot \
  --hostshare /home/radxa/radxa/qemu-kernel/out-ipv6
```

Observed on 2026-12-12: `QEMU_PCI_9P_PASS`; PCI root mounted at
`/dev/vda3`, 9P read `kernel-identity.txt`. The historical no-NIC full-system
boot (`qemu-fullboot/`) also has `QEMU_BOOT_PASS` (`Startup finished ...
1min 42.160s`, `Debian GNU/Linux 12 fsq-test ttyAMA0`, `fsq-test login:`).
The IPv6 follow-up full boot is recorded in `qemu-fullboot-net-ipv6/`;
see below.

## Guest runtime suite (init=/bin/sh, 9P)

`boot-guest-suite.sh` boots the same raw image and test kernel with
`init=/bin/sh`, attaches a writable 9P share, copies `guest-suite.sh`
into it, and runs the suite inside the guest against the **real image
rootfs** (not the host chroot). The QEMU overlay is disposable; the raw image
is never written.

Indented command (run as root in WSL):

    bash deploy/radxa-zero3w/tests/qemu/boot-guest-suite.sh \
      --image /home/radxa/radxa/work/fsq-camera-20261212-general-r2.img \
      --kernel /home/radxa/radxa/qemu-kernel/out-ipv6/Image \
      --out .sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/qemu-guest-ipv6 \
      --timeout 180

Expected host result: `QEMU_GUEST_SUITE_PASS`; the harness checks
`QEMU_GUEST_SUITE_FAIL` and these markers in `guest-suite.log`:
`KERNEL=6.1.84`, `BOOT_STATIC_RC=0`, `MANIFEST_RC=0`,
`DEPLOY_VERIFY_RC=0`, `CLI_HELP_RC=0`, `CAMERA_FIXED_RC=2`,
`HTTP_NOAUTH=401`, `HTTP_AUTH=200`, `HEALTH_MIN_PASS=1`,
`GUEST_SUITE_DONE`, `GUEST_SUITE_RC=0`, and `GUEST_9P_MOUNT_PASS`.

Coverage:

- kernel/rootfs identity, static boot chain, bundle manifest, deploy verify;
- CLI help matrix (serve/status/storage-migrate/debug/restart-state/
  restart-permit/config/tool/skill/memory/deploy/probe);
- baked XDG config, `claw status`, `systemd-analyze verify` for
  `claw-host`/`claw-gateway`, enabled symlinks, `samba-ad-dc` absent;
- fail-closed camera without `/dev/video*`;
- real `robotd --fake` + `claw serve` sockets, gateway on
  `127.0.0.1:18085`, HTTP 401/200/404 matrix;
- health-probe with 5 passing probes on a fresh data root (storage ledger,
  WAL, audit are unavailable first-boot semantics);
- fresh data-root `restart-state`/`restart-permit` fail-closed behavior;
- service-user runtime probe: `claw serve` run as uid/gid `claw` with the
  `robot` supplementary group and a private 0700 runtime directory; it must
  create the socket (`CLAW_USER_SOCKET=1`) just like `claw-host.service`;
- manual service smoke: `testparm`, `smbd` on TCP 445, `nmbd` on UDP 137/138,
  `cupsd`, and `sshd` on 22. The image has no `smbclient`, so SMB client
  listing is informational only.

Observed on 2026-12-12: `QEMU_GUEST_SUITE_PASS`; `guest-suite.log` ends
`GUEST_SUITE_RC=0`; host `guest-suite-check.log` has
`GUEST_HARNESS_RC=0`, `PANIC_MARKER=0`, `GUEST_SUITE_DONE=1`,
and all markers above. The IPv6 follow-up run adds
`CLAW_USER_SOCKET=1`, `HEALTH_PASS=5`, `SMBD_START=1`, `NMBD_START=1`,
`NMB_PORT=1`, `CUPS_START=1`, and `SSHD_START=1`. See
`round-20261212-general-r2/qemu-guest-ipv6/` and
`qemu-simulation-summary.md`.

### Optional guest NIC

`boot-image-qemu.sh --network` adds `virtio-net-device` and appends
`ip=dhcp`; in QEMU user networking the guest receives `10.0.2.15` and
reaches `network-online.target`.

`qemu-fullboot-net-dhcp/` used the first test kernel (`CONFIG_IPV6=m`) and
left `claw-gateway`, `nmbd`, and `smbd` activating (historical). The rebuilt
test kernel `out-ipv6/` has `CONFIG_IPV6=y`; in `qemu-fullboot-net-ipv6/` the
old image reaches `Started claw-gateway.service`, `Started cups.service`, and
`Reached target network-online.target` (`Startup finished in 6.034s (kernel)
+ 1min 36.600s (userspace) = 1min 42.634s`), but `nmbd`/`smbd` remain a
systemd activation defect in that old artifact. The source-fixed general-r2
artifact now uses `samba-fixed-artifact/qemu-fullboot-*` and
`samba-fixed-artifact/qemu-samba-state-serial.log`: `Type=simple`,
`ActiveState=active`, `SubState=running` for both daemons. These are host QEMU
observations, not board HIL.

## Scope

- This closes the **host QEMU full-system boot** gap for the rootfs, with a
  test kernel. It does not make the image vendor kernel QEMU-bootable.
- It does not replace flash/boot on the Radxa board; board HIL remains
  required.
- `CONFIG_NET_9P_VIRTIO` + `CONFIG_9P_FS` + QEMU `virtio-9p-device` are
  present so the harness can optionally mount a host share, but the default
  boot check only needs virtio-blk and PL011.
