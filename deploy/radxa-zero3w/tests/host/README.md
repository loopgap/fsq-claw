# Host regression harness

这些脚本在 **WSL + qemu-aarch64-static** 下运行 candidate 的 aarch64 二进制，不启动板卡、不修改镜像。全部脚本只读写临时目录和证据目录。

## 入口

```bash
# root；默认取仓库内 candidate 路径
sudo bash deploy/radxa-zero3w/tests/host/run-all.sh
```

单独复跑：

```bash
sudo bash deploy/radxa-zero3w/tests/host/claw-gateway-e2e.sh
sudo bash deploy/radxa-zero3w/tests/host/claw-freshstart-e2e.sh
sudo bash deploy/radxa-zero3w/tests/host/restart-simulation.sh
```

## 环境变量

| 变量 | 默认 | 用途 |
|---|---|---|
| `REPO_ROOT` | 由脚本位置上溯 4 级 | 仓库根 |
| `BUNDLE_DIR` | `$REPO_ROOT/.tmp/deploy-candidate-22d01d5/bundle` | candidate `bin/claw`、`bin/claw-gateway` |
| `EVIDENCE_DIR` | `$REPO_ROOT/.sisyphus/evidence/deploy-22d01d5-20261211` | 证据根；日志写入 `round-20261211-image/` |
| `QEMU` | `/usr/bin/qemu-aarch64-static` | qemu 用户态 |
| `GATEWAY_PORT` | gateway E2E 18081 / fresh-start 18082 | 避免端口冲突 |
| `CLAW_BIN` | `$BUNDLE_DIR/bin/claw` | 真实 aarch64 claw；脚本自己套 qemu |
| `CLAW_PROBE_BIN` | `qemu-claw.sh` | 供 deploy 合同测试的 qemu 包装 |

`run-all.sh` 额外使用 `STAGE_DIR`、`FINAL_XZ`、`FINAL_MANIFEST`、`IMAGE_RAW` 做 image verify、镜像安全面和交叉验证；路径不在仓库内时必须显式覆盖。
