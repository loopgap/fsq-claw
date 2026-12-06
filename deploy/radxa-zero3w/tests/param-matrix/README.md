# 板端参数矩阵复测（board_matrix.py）

用途：板卡恢复后一次性复测 2026-11-29 构建（构建树 `777c4bf`，工作区 HEAD `38ceb4c`）的参数行为，输出 JSON 与 PASS/FAIL 判定。脚本查询状态并提交 `microduck health` 运行及 ACK，不替换 `/opt/fsq-claw` 的安装文件，但会更新被测实例的持久运行记录；仅在明确授权的测试实例执行。

## 运行

    scp deploy/radxa-zero3w/tests/param-matrix/board_matrix.py radxa@<board>:/tmp/board_matrix.py
    ssh radxa@<board> "mkdir -p /tmp/param-matrix && sudo python3 /tmp/board_matrix.py \
        --base http://127.0.0.1:8080 \
        --claw /tmp/claw-777c4bf/bin/claw \
        --data-dir /var/lib/claw-agent-v3/runtime \
        --out /tmp/param-matrix/board.json"
    scp radxa@<board>:/tmp/param-matrix/board.json .sisyphus/evidence/npu-20261129-param-matrix/

## 覆盖的判定

| 判定 | 含义 | 依据 |
| --- | --- | --- |
| runtime_contract | `/v1/runtime` 200 且带 admission/model_context/configuration | 板端 2026-11-29T04:53Z 已观测 |
| clamp_visible | `configuration.agent.context_window` 与 `model_context.context_window` 分列配置值与生效值 | 8192 被钳到 4096 |
| health_ack_loop | N 次串行 health 全部 `completed_pending_ack` 且 ack 200 | 旧构建在 max_tokens=2048 下 512 截断，新构建 1.942 s 完成 |
| admission_busy_429 | burst 并发只剩 1 个 200，其余 429 `code=busy` | `max_concurrent_runs=1` + `active_tasks` |
| retry_after_header | 429 响应带 `Retry-After` | 板端上一轮曾见 `Retry-After: 1`，qemu 网关未读到，需板端定案 |
| ack_releases_slot | ack 后立即再次提交可得 200 | 准入槽位释放语义 |
| probe_storage_ledger / probe_wal_db_sizes | `claw probe` 两点均为 `pass` | 2026-11-30 起 probe 接受 ledger version 2/3，健康运行时应为 `pass`（D1 已修复，见 `TEST-REPORT.md` §18）；仍为 `threshold` 时按真实失败上报 |

## 注意

- 需要 `sudo` 才能读 `/var/lib/claw-agent-v3`（0700 claw）与 `/etc/fsq-claw/gateway.env`。
- `--seq-runs` 决定串行次数（默认 20，约 2 s/次）。
- burst 在无 ack 情况下提交，脚本会在测完后对残留运行补 ack，避免占用槽位。
- 退出码 0 表示全部判定 PASS；否则 1，并把详细过程写入 `--out` 指定的 JSON。
