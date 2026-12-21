# 镜像 rootfs 内测试（chroot + qemu-aarch64）

本目录针对**已构建的 2026-12-11 相机镜像**执行不依赖真实板卡的 rootfs 内测试。
镜像以只读方式挂载；所有可变目录（`/tmp`、`/run`、`/var/lib/claw-agent`）都是 tmpfs，
因此测试不会写入镜像文件。

## 前置条件

- WSL 内以 root 运行（需要 `losetup`、`mount`、`chroot`、`qemu-aarch64-static`）。
- WSL 已注册 `qemu-aarch64` binfmt（本机 `/proc/sys/fs/binfmt_misc/qemu-aarch64` 存在）。
- 镜像路径默认：

  `/home/radxa/radxa/work/fsq-camera-20261211-camera.img`

  可用 `IMAGE=/path/to/image.img` 覆盖。

## 入口

```bash
bash deploy/radxa-zero3w/tests/image/run-all.sh
```

输出默认写到：

```text
.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image-r2/image-rootfs/
```

包含：

| 文件 | 内容 |
| --- | --- |
| `run-all.log` | 汇总；必须出现 `IMAGE_ROOTFS_RUN_ALL_PASS` / `IMAGE_ROOTFS_RUN_ALL_DONE` |
| `image-rootfs-assets.log` | manifest、deploy verify（正/负）、CLI help、ONNX、FakeIo、API47、dependency preflight、camera、network、config、restart-state；`MANIFEST_RC`/`FSCK_RC` 也在此文件 |
| `image-rootfs-cli.log` | 镜像自带 `claw` 的 status/config/tool/memory/restart-state/restart-permit/probe |
| `image-rootfs-config.log` | 镜像自带 config.toml 复制到 XDG 配置路径（`$HOME/.config/claw/config.toml`）后的实际加载结果 |
| `image-rootfs-e2e.log` | 镜像自带 `claw serve` + `claw-gateway` 的 HTTP 认证/路由 E2E |
| `image-rootfs-health.log` | 镜像自带 `health-probe.sh` 的 7 个探测点 |
| `image-rootfs-health.log.health` | `health-probe.sh --json` 原始 NDJSON |

## 结果语义

- `run-all.sh` 的 PASS 要求：fsck、静态启动链（`BOOT_STATIC_RC=0`）、manifest、deploy verify 正测/负测、CLI help、ONNX、FakeIo、API47、dependency preflight、E2E、health 的 binary/gateway/agent/disk 探测点全部符合预期。
- `HEALTH_RC=2` 是**新数据根第一次启动**的预期结果：storage ledger / WAL 尚不存在，audit.jsonl 为空；这不是镜像损坏，脚本会记录各探测点原文。真实板端在产生运行数据后应按 §21 的板端结果复核。
- r2 镜像已把修复后的 `camera-preflight.sh` 固化进 p3：`CAMERA_IMAGE_RC=2` 与 `CAMERA_FIXED_RC=2` 一致，均为无相机时的 `NO_CAMERA`/RC=2；旧镜像（`round-20261211-image`）的历史记录保留 `CAMERA_IMAGE_RC=1`。
- 镜像内 config 现在位于 `/var/lib/claw-agent/.config/claw/config.toml`（`995:render`、0600），`CONFIG_BAKED=yes` 验证交付路径，`CONFIG_IMAGE_LOADED=yes` / `CONFIG_LOADED=yes` 验证 `claw status` 与 `claw config show` 真正加载；新增 `CONFIG_STAT=995:994 600` 验证权限/属主；旧模板缺 `memory.backend`/`security` 等必填字段的问题已修复。
- `NETWORK_RC=1` 是 chroot 内没有 NetworkManager/Avahi daemon 导致；该脚本的板端有效结果只能在真实板卡上取得。
- 本目录**不测试**内核启动、U-Boot、真实相机、Wi-Fi、NPU、HIL 或真实 LLM；这些仍属于板端/硬件批次。
