#!/usr/bin/env python3
"""Apply the test-image overlay to a mounted Radxa rootfs.

Runs on the build host (x86_64) and edits the mounted aarch64 rootfs as data.
It never executes target binaries. Account and unit state is written directly,
so this path does not require qemu or a working rsdk chroot.
"""
from __future__ import annotations

import argparse
import crypt
import hashlib
import os
import shlex
import shutil
import stat
import subprocess
import sys
from pathlib import Path


IMAGE_DIR = Path(__file__).resolve().parent


def load_env(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        try:
            parts = shlex.split(line, comments=True)
        except ValueError as error:
            raise SystemExit(f"invalid env line: {raw!r}: {error}")
        if not parts:
            continue
        key, sep, value = parts[0].partition("=")
        if not sep:
            continue
        values[key] = value
    return values


def read_lines(path: Path) -> list[str]:
    return path.read_text(encoding="utf-8").splitlines()


def write_lines(path: Path, lines: list[str], mode: int | None = None) -> None:
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    if mode is not None:
        path.chmod(mode)


def group_id(path: Path, name: str) -> int | None:
    for line in read_lines(path):
        parts = line.split(":")
        if len(parts) >= 3 and parts[0] == name:
            return int(parts[2])
    return None


def user_entry(path: Path, name: str) -> list[str] | None:
    for line in read_lines(path):
        parts = line.split(":")
        if parts and parts[0] == name:
            return parts
    return None


def ensure_group(path: Path, name: str, preferred: int) -> int:
    existing = group_id(path, name)
    if existing is not None:
        return existing
    used = set()
    for line in read_lines(path):
        parts = line.split(":")
        if len(parts) >= 3:
            used.add(int(parts[2]))
    gid = preferred
    while gid in used:
        gid += 1
    with path.open("a", encoding="utf-8") as handle:
        handle.write(f"{name}:x:{gid}:\n")
    return gid


def ensure_user(passwd: Path, shadow: Path, name: str, uid: int, gid: int, home: str, shell: str, password: str) -> int:
    entry = user_entry(passwd, name)
    used_uids = set()
    for line in read_lines(passwd):
        parts = line.split(":")
        if len(parts) >= 4:
            used_uids.add(int(parts[2]))
    if entry is None:
        actual_uid = uid
        while actual_uid in used_uids:
            actual_uid += 1
        with passwd.open("a", encoding="utf-8") as handle:
            handle.write(f"{name}:x:{actual_uid}:{gid}:{home}:{shell}\n")
    else:
        actual_uid = int(entry[2])
    shadow_lines = read_lines(shadow)
    digest = "!" if password == "!" else crypt.crypt(password, crypt.mksalt(crypt.METHOD_SHA512))
    replaced = False
    for index, line in enumerate(shadow_lines):
        parts = line.split(":")
        if parts and parts[0] == name:
            parts[1] = digest
            if len(parts) >= 5:
                parts[3:5] = ["0", "99999"]
            shadow_lines[index] = ":".join(parts)
            replaced = True
            break
    if not replaced:
        shadow_lines.append(f"{name}:{digest}:0:0:99999:7:::")
    write_lines(shadow, shadow_lines, 0o640)
    return actual_uid


def add_member(group_path: Path, group_name: str, user: str) -> None:
    lines = read_lines(group_path)
    for index, line in enumerate(lines):
        parts = line.split(":")
        if len(parts) < 4 or parts[0] != group_name:
            continue
        members = [item for item in parts[3].split(",") if item]
        if user not in members:
            members.append(user)
            parts[3] = ",".join(members)
            lines[index] = ":".join(parts)
            write_lines(group_path, lines)
        return


def copy_overlay(overlay: Path, root: Path, skip: set[str]) -> None:
    for source in sorted(overlay.rglob("*")):
        relative = source.relative_to(overlay).as_posix()
        if relative in skip:
            continue
        destination = root / relative
        if source.is_dir():
            destination.mkdir(parents=True, exist_ok=True)
        elif source.is_symlink():
            destination.parent.mkdir(parents=True, exist_ok=True)
            if destination.exists() or destination.is_symlink():
                destination.unlink()
            destination.symlink_to(os.readlink(source))
        else:
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
            os.chown(destination, 0, 0)
        if destination.is_dir():
            os.chmod(destination, 0o755)
            os.chown(destination, 0, 0)


def enable_camera_overlay(root: Path) -> None:
    """Enable the Radxa 8M 219 (IMX219) CSI overlay in the target rootfs."""
    name = "radxa-zero3-radxa-camera-8m.dtbo"
    dtbo = root / "boot" / "dtbo" / name
    disabled = root / "boot" / "dtbo" / f"{name}.disabled"
    if disabled.exists():
        disabled.rename(dtbo)
    if not dtbo.is_file():
        raise SystemExit(f"missing camera overlay: {dtbo}")

    extlinux = root / "boot/extlinux/extlinux.conf"
    if not extlinux.is_file():
        raise SystemExit(f"missing boot config: {extlinux}")
    lines = extlinux.read_text(encoding="utf-8").splitlines()
    if any("fdtoverlays" in line and name in line for line in lines):
        return

    overlay_line = f"\tfdtoverlays  /boot/dtbo/{name}"
    result: list[str] = []
    inserted = False
    for line in lines:
        result.append(line)
        if not inserted and line.lstrip().startswith("fdtdir "):
            result.append(overlay_line)
            inserted = True
    if not inserted:
        raise SystemExit(f"no fdtdir entry in {extlinux}")
    extlinux.write_text("\n".join(result) + "\n", encoding="utf-8")


def enable_npu_overlay(root: Path) -> None:
    """Enable the corrected RK3566 NPU overlay next to the camera overlay."""
    name = "rk3568-npu.dtbo"
    dtbo = root / "boot" / "dtbo" / name
    disabled = root / "boot" / "dtbo" / f"{name}.disabled"
    if disabled.exists():
        disabled.rename(dtbo)
    if not dtbo.is_file():
        raise SystemExit(f"missing NPU overlay: {dtbo}")

    extlinux = root / "boot/extlinux/extlinux.conf"
    if not extlinux.is_file():
        raise SystemExit(f"missing boot config: {extlinux}")
    lines = extlinux.read_text(encoding="utf-8").splitlines()
    target = f"/boot/dtbo/{name}"
    current: list[str] = []
    for line in lines:
        stripped = line.lstrip()
        if stripped.startswith("fdtoverlays"):
            current = stripped.split()[1:]
            break
    if target in current:
        return
    current.append(target)
    overlay_line = "\tfdtoverlays  " + " ".join(current)
    result: list[str] = []
    inserted = False
    for line in lines:
        if line.lstrip().startswith("fdtoverlays"):
            continue
        result.append(line)
        if not inserted and line.lstrip().startswith("fdtdir "):
            result.append(overlay_line)
            inserted = True
    if not inserted:
        raise SystemExit(f"no fdtdir entry in {extlinux}")
    extlinux.write_text("\n".join(result) + "\n", encoding="utf-8")


def link(target: Path, path: Path) -> None:
    if path.is_symlink() or path.exists():
        path.unlink()
    path.symlink_to(target)


def enable(root: Path, unit: str) -> None:
    wants = root / "etc/systemd/system/multi-user.target.wants"
    wants.mkdir(parents=True, exist_ok=True)
    if unit.startswith("serial-getty@"):
        target = Path("/lib/systemd/system/serial-getty@.service")
    elif (root / "etc/systemd/system" / unit).exists():
        target = Path("/etc/systemd/system") / unit
    else:
        target = Path("/lib/systemd/system") / unit
    link(target, wants / unit)


def mask(root: Path, unit: str) -> None:
    link(Path("/dev/null"), root / "etc/systemd/system" / unit)


def disable(root: Path, unit: str) -> None:
    """Remove enable and mask symlinks without masking the unit."""
    paths = [root / "etc/systemd/system" / unit]
    for base in (root / "etc/systemd/system", root / "usr/lib/systemd/system"):
        paths.extend(base.glob(f"*.wants/{unit}"))
        paths.extend(base.glob(f"*.requires/{unit}"))
    for path in paths:
        if path.is_symlink():
            path.unlink()


def disable_user(root: Path, unit: str) -> None:
    for base in (root / "etc/systemd/user", root / "usr/lib/systemd/user"):
        for path in base.glob(f"*.wants/{unit}"):
            if path.is_symlink():
                path.unlink()


def disable_from_file(root: Path, path: Path, user: bool = False) -> None:
    for raw in read_lines(path):
        unit = raw.strip()
        if not unit or unit.startswith("#"):
            continue
        if user:
            disable_user(root, unit)
        else:
            disable(root, unit)


def unmask_from_file(root: Path, path: Path) -> None:
    """Remove stale mask symlinks from an older image; keep real files."""
    for raw in read_lines(path):
        unit = raw.strip()
        if not unit or unit.startswith("#"):
            continue
        link_path = root / "etc/systemd/system" / unit
        if link_path.is_symlink():
            link_path.unlink()


def mask_from_file(root: Path, path: Path) -> None:
    """Mask only units present in the B1 rootfs; keep the list data-driven."""
    for raw in read_lines(path):
        unit = raw.strip()
        if not unit or unit.startswith("#"):
            continue
        if (root / "lib/systemd/system" / unit).exists() or \
           (root / "usr/lib/systemd/system" / unit).exists() or \
           (root / "etc/systemd/system" / unit).exists() or \
           (root / "etc/systemd/system" / unit).is_symlink():
            mask(root, unit)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--overlay", required=True, type=Path)
    parser.add_argument("--config", required=True, type=Path)
    parser.add_argument("--before", required=True, type=Path)
    parser.add_argument("--env", required=True, type=Path)
    args = parser.parse_args()

    root = args.root.resolve()
    if not (root / "etc/os-release").is_file():
        raise SystemExit(f"not a rootfs: {root}")
    env = load_env(args.env)
    hostname = env.get("BOARD_HOSTNAME") or env.get("HOSTNAME", "fsq-test")
    ssh_user = env.get("SSH_USER", "radxa")
    ssh_password = env.get("SSH_PASSWORD", "radxa")
    robotd_required = env.get("ROBOTD_REQUIRED", "0")

    passwd = root / "etc/passwd"
    group = root / "etc/group"
    shadow = root / "etc/shadow"

    radxa_gid = ensure_group(group, ssh_user, 1000)
    claw_gid = ensure_group(group, "claw", 995)
    robot_gid = ensure_group(group, "robot", 994)
    radxa_uid = ensure_user(passwd, shadow, ssh_user, 1000, radxa_gid, f"/home/{ssh_user}", "/bin/bash", ssh_password)
    claw_uid = ensure_user(passwd, shadow, "claw", 995, claw_gid, "/var/lib/claw-agent", "/usr/sbin/nologin", "!")

    for name in ("sudo", "audio", "video", "plugdev", "render", "gpio", "spidev", "pwm", "i2c"):
        if group_id(group, name) is not None:
            add_member(group, name, ssh_user)
    add_member(group, "robot", "claw")

    copy_overlay(args.overlay, root, {"usr/lib/fsq-test-image/provision.env"})
    enable_camera_overlay(root)
    npu_enabled = env.get("NPU_ENABLED", "1") != "0"
    if npu_enabled:
        enable_npu_overlay(root)

    # /etc/avahi/avahi-daemon.conf is owned by the base avahi-daemon package,
    # so the staged copy lives under /usr/lib and is installed here.
    avahi_staged = root / "usr/lib/fsq-test-image/avahi-daemon.conf"
    if not avahi_staged.is_file():
        raise SystemExit("staged Avahi config is missing")
    avahi_target = root / "etc/avahi/avahi-daemon.conf"
    avahi_target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(avahi_staged, avahi_target)
    os.chmod(avahi_target, 0o644)

    # B1 ships avahi-daemon but not avahi-utils.  Extract the offline utility
    # package as data; this path must not execute target maintainer scripts.
    avahi_resolve = root / "usr/bin/avahi-resolve"
    if not avahi_resolve.exists():
        deb = next((root / "usr/lib/fsq-test-image/offline").glob("avahi-utils_*.deb"), None)
        if deb is None:
            raise SystemExit("offline avahi-utils package is missing")
        subprocess.run(["dpkg-deb", "-x", str(deb), str(root)], check=True)
        deb.unlink()
    if not avahi_resolve.exists():
        raise SystemExit("avahi-resolve is still missing after offline extraction")

    profiles = root / "etc/NetworkManager/system-connections"
    profile_count = 0
    for profile in profiles.glob("*.nmconnection"):
        os.chmod(profile, 0o600)
        profile_count += 1
    if profile_count == 0:
        raise SystemExit("no NetworkManager profiles were copied")
    conflict = root / "usr/local/sbin/fsq-avahi-conflict-check"
    if conflict.is_file():
        os.chmod(conflict, 0o755)

    home = root / "home" / ssh_user
    home.mkdir(parents=True, exist_ok=True)
    os.chown(home, radxa_uid, radxa_gid)
    os.chmod(home, 0o755)
    sudoers = root / "etc/sudoers.d/90-fsq-test"
    sudoers.parent.mkdir(parents=True, exist_ok=True)
    sudoers.write_text(f"{ssh_user} ALL=(ALL) NOPASSWD:ALL\n", encoding="utf-8")
    os.chmod(sudoers, 0o440)

    state = root / "var/lib/claw-agent"
    state.mkdir(parents=True, exist_ok=True)
    os.chown(state, claw_uid, claw_gid)
    os.chmod(state, 0o700)
    for name in ("memory", "logs", "tmp"):
        child = state / name
        child.mkdir(parents=True, exist_ok=True)
        os.chown(child, claw_uid, claw_gid)
        os.chmod(child, 0o700)
    for relative in ("config/config.toml", "etc/fsq-claw/gateway.env"):
        path = root / relative if relative.startswith("etc/") else root / "opt/fsq-claw" / relative
        if path.is_file():
            os.chown(path, 0, claw_gid)
            os.chmod(path, 0o640)

    (root / "etc/hostname").write_text(hostname + "\n", encoding="utf-8")
    hosts = root / "etc/hosts"
    host_lines = [line for line in read_lines(hosts) if not line.startswith("127.0.1.1")]
    host_lines.append(f"127.0.1.1 {hostname} {hostname}.local")
    write_lines(hosts, host_lines)
    (root / "etc/machine-id").write_text(hashlib.sha256(os.urandom(32)).hexdigest()[:32] + "\n", encoding="utf-8")
    os.chmod(root / "etc/machine-id", 0o444)

    localtime = root / "etc/localtime"
    if localtime.is_symlink() or localtime.exists():
        localtime.unlink()
    localtime.symlink_to("/usr/share/zoneinfo/Asia/Shanghai")
    (root / "etc/timezone").write_text("Asia/Shanghai\n", encoding="utf-8")
    locale = root / "etc/default/locale"
    locale.write_text("LANG=en_US.UTF-8\n", encoding="utf-8")

    systemd = root / "etc/systemd/system"
    link(Path("/lib/systemd/system/multi-user.target"), systemd / "default.target")
    display_manager = systemd / "display-manager.service"
    if display_manager.is_symlink() or display_manager.exists():
        display_manager.unlink()
    for unit in ("gdm3.service", "sddm.service"):
        disable(root, unit)
    if (root / "lib/systemd/system/rsetup-aic8800-reset@.service").exists() or \
       (root / "usr/lib/systemd/system/rsetup-aic8800-reset@.service").exists():
        # The reset oneshot races hciattach on this board; keep hciattach.
        disable(root, "rsetup-aic8800-reset@ttyS1.service")
    for unit in ("apt-daily.timer", "apt-daily-upgrade.timer", "unattended-upgrades.service"):
        if (root / "lib/systemd/system" / unit).exists() or (root / "usr/lib/systemd/system" / unit).exists():
            disable(root, unit)

    unmask_file = IMAGE_DIR / "unmask-units.txt"
    mask_file = IMAGE_DIR / "disable-units.txt"
    if not unmask_file.is_file() or not mask_file.is_file():
        raise SystemExit("missing service policy files")
    unmask_from_file(root, unmask_file)
    mask_from_file(root, mask_file)
    disable_list = IMAGE_DIR / "disable-services.txt"
    disable_user_list = IMAGE_DIR / "disable-user-services.txt"
    if not disable_list.is_file() or not disable_user_list.is_file():
        raise SystemExit("missing disable-services policy files")
    disable_from_file(root, disable_list)
    disable_from_file(root, disable_user_list, user=True)

    for unit in ("ssh.service", "NetworkManager.service", "systemd-timesyncd.service",
                 "avahi-daemon.service", "avahi-conflict-check.service",
                 "rsetup-hciattach@ttyS1.service",
                 "claw-host.service", "claw-gateway.service", "wifi-country.service"):
        enable(root, unit)
    if npu_enabled:
        enable(root, "rknpu2.service")
    disable(root, "NetworkManager-wait-online.service")
    enable(root, "serial-getty@ttyFIQ0.service")
    if robotd_required == "1" and (root / "opt/fsq-claw/bin/robotd").is_file():
        enable(root, "robotd.service")

    for relative in ("boot/extlinux/extlinux.conf", "etc/kernel/cmdline"):
        path = root / relative
        if path.is_file():
            text = path.read_text(encoding="utf-8")
            text = text.replace("quiet splash", "loglevel=7")
            path.write_text(text, encoding="utf-8")

    args.config.mkdir(parents=True, exist_ok=True)
    for stale in ("before.txt", "after.txt"):
        candidate = args.config / stale
        if candidate.exists():
            candidate.unlink()
    shutil.copyfile(args.before, args.config / "before.txt")

    print(f"provisioned {root}")
    print(f"user={ssh_user} uid={radxa_uid} gid={radxa_gid}")
    print(f"claw gid={claw_gid} robot gid={robot_gid}")
    print(f"hostname={hostname} robotd_required={robotd_required}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
