# 板上升级到新构建（storage ledger v3）

> 2026-12-11 补充（本批）：板上已部署 22d01d5 候选包（`claw`/`claw-gateway` 来自 `.tmp/deploy-candidate-22d01d5`；`robotd` 来自外部 agent 补丁构建 `d13be2c1…`，patch `5b57379a…`）。本文第 1 节的 2026-11-29 构建是历史，不是本批。22d01d5 的部署、cold boot、5 分钟负载、30 次串行 ACK、TLS/OTA/回滚边界见 [TEST-REPORT.md §19–§20](TEST-REPORT.md)。正常 cold boot 在预算清空时通过；短时间多次启停会耗尽 `restart-permit`（2 次/15 分钟、4 次/小时），不要删除或重置 `restart-budget.json`，先等窗口释放并核对 `claw restart-state`。

> 历史操作记录：2026-11-26—2026-11-30。文内路径、构建身份和 PASS 只适用于对应批次；新部署须重新核对受测产物、配置及授权范围。工作区进度见[主线任务看板](../../docs/specs/2026-12-04-mainline-task-board.md)。

本文只描述可核对证据的升级路径与已知失败点，不是通用发布流程。当前章节对应 **2026-11-29 构建（HEAD 38ceb4c；777c4bf 与 38ceb4c 的 Rust 源码相同，diff 仅两个 quality 脚本）**；canonical 全量部署见 §1.5.3；2026-11-26 构建章节保留为历史，见第 2 节。

> 证据口径：本文引用的证据位于 `.sisyphus/evidence/npu-20261129-param-matrix/…`。该目录在 `.gitignore` 内，**不进 Git**，只用于本轮复核。qemu 证据只证明 qemu 行为，不等于 Radxa 实机；板卡曾在 2026-11-29T04:57Z 离线，11:30Z 重启后恢复。2026-11-29T12:22–12:33Z 先执行版本化目录持久化（§1.5.1）；同日 14:59Z 全量覆盖安装到官方 `/opt/fsq-claw`（HEAD 38ceb4c；`/opt/fsq-claw-777c4bf` 已删除；§1.5.3）。数据根为 `/var/lib/claw-agent-v5`；15:01:35Z 冷启动后 8 项矩阵为 7 PASS + D1 FAIL（§1.5.3）。本文板端数字按 v4（持久化前）、v5（canonical 前）与 canonical（全量部署后）分别标注。
>
> 状态口径：PASS = 本轮有直接证据；PARTIAL = 仅 qemu/部分证据，或已发现缺陷；BLOCKED = 外部状态或前置缺失，未在新构建上复测；缺证 = 有操作记录但无归档证据。

## 1. 2026-11-29 构建（HEAD 777c4bf）

### 1.1 构建输入与产物（本机实测）

| 项 | 值 | 证据（相对仓库根） |
|---|---|---|
| 构建入口 | `sh scripts/check-microduck-linux.sh aarch64-unknown-linux-gnu`，容器内执行 | `.tmp/param-build-777c4bf/run-build.ps1:16`（工作脚本，不入 Git）；产物哈希见 `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sha.txt` |
| 构建镜像 | `sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779`，与 `fsq-claw-verify:20261119` 同一 image id | `.tmp/param-build-777c4bf/run-build.ps1:15`；复核命令见 §1.1.1 |
| 源码基线 | 构建时 HEAD `777c4bf`（分支 `codex/workspace-closure-20261127`）。当前检出 `38ceb4c`，仅多 `scripts/quality-check.ps1` 与 `tests/quality_test_execution.ps1` 两个提交内容 | `git diff --stat 777c4bf..HEAD` |
| 构建时 dirty | staged 删除 `integrations/microduck/embedded-builder.Dockerfile`；未跟踪 `deploy/`（均为用户改动，未覆盖、未重置） | `git status --short --branch` |
| `bin/claw` | 6,596,440 B；sha256 `97dc5328205a393b6c1ad6b00c0e8aa6f29230ce4462e41a4b8133a23d065b6c` | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sha.txt:1`；大小取自 `.tmp/param-build-777c4bf/build.log:87`（工作日志，不入 Git） |
| `bin/claw-gateway` | 2,045,792 B；sha256 `ff2516781b7c55b2093d6d8e2b286b5736d7f3d0c60c84aa77c674b135930f98` | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sha.txt:2`；大小 `.tmp/param-build-777c4bf/build.log:97` |
| `lib/claw/libsqlite3.so.0` | 1,207,616 B；sha256 `4fda8e0414064fa05be13cd5f77318210cff368a7775856893bb08aef51ba069` | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sha.txt:3`；大小 `.tmp/param-build-777c4bf/build.log:106` |
| ELF 属性 | `bin/claw`：ARM aarch64 PIE，最高 `GLIBC_2.30`，`stripped`；`claw-gateway` 最高 `GLIBC_2.29` | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/version.txt:4-5`；`.tmp/param-build-777c4bf/build.log:85-87、104-106` |
| 与 11-26 对比 | `claw` 从 6,977,480 B（11-26，历史章节记录）变为 6,596,440 B | 旧大小见第 2 节；新大小见上行 |

#### 1.1.1 构建复核命令

```powershell
docker image inspect fsq-claw-verify:20261119 --format '{{.Id}}'
# 期望：sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779

pwsh -NoProfile -File .tmp/param-build-777c4bf/run-build.ps1
# 产物：.tmp/param-build-777c4bf/aarch64-unknown-linux-gnu/{bin,lib/claw}
```

### 1.2 与 2026-11-26 构建的差异

#### 1.2.1 CLI 子命令与关键参数

| 项 | 2026-11-26（旧板上二进制） | 777c4bf（本轮新二进制） | 状态 | 证据 |
|---|---|---|---|---|
| 顶层子命令 | serve、status、restart-state、restart-permit、config、tool、memory、help | serve、status、storage-migrate、debug、restart-state、restart-permit、config、tool、skill、memory、deploy、probe、help | PASS（help 输出直接可见） | 旧：`.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/claw-help.txt:6-14`；新：`.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/help.txt:6-19` |
| `serve` 的 Microduck/运动参数 | `--microduck-socket`；无 agent socket、无 `--allow-motion` | 新增 `--microduck-agent-socket`、`--allow-motion`；`--microduck-socket` 仍仅接健康查询 | PASS（help 输出） | 旧：`.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/serve-help.txt:11-14`；新：`.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sub-help.txt:12-19` |
| `storage-migrate` | 无 | 新增；用于生成隔离迁移候选，原状态不变 | PASS（help 输出） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/help.txt:9` |
| `debug` | 无 | 新增；从现有私有 headless host 读取原始 run 诊断 | PASS（help 输出） | 同上，`help.txt:10` |
| `skill` | 无 | 新增；`skill preview` 只读校验，`skill run` 执行固定技能；`skill run` 带 `--microduck-socket`、`--microduck-agent-socket`、`--allow-motion` | PASS（help 输出） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/help.txt:15`；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log:137-172` |
| `deploy` | 无 | 新增；`deploy verify` 必须带 `--bundle-dir <BUNDLE_DIR>`，位置参数 `.` 会退 64 | PASS（qemu CLI 实测） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log:52-75` |
| `probe` | 无 | 新增；`storage_ledger` / `wal_db_sizes`，NDJSON，状态 pass/threshold/unavailable，退出码 0/1/2 | PASS（qemu CLI 实测） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log:30-50、193-197` |
| `status` | 有 | 仍有；但输出展示面有缺陷（见 §1.7） | PARTIAL | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log:117-125` |

说明：`status` 在 11-26 的 `--help` 中已经存在（`baseline-20261129/claw-help.txt:8`），不是 777c4bf 新增；本节按实际 help 对比列示。

#### 1.2.2 `/v1/runtime` 字段变化（11-26 板上快照 vs 777c4bf 板上快照）

| 字段 | 2026-11-26 板上快照 | 777c4bf 板上快照 | 结论 | 证据 |
|---|---|---|---|---|
| `configuration.agent` | 只有 `max_concurrent_runs: 1` | `context_window: 0`、`max_tokens: 2048`、`max_concurrent_runs: 1` | 新增两个配置报值 | 旧：`.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/runtime.json`（`configuration.agent`）；新：`.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `admission` | 无 | `diagnostic` / `ordinary` / `stop`，各含 `active`、`available_active`、`available_waiting`、`waiting` | **本轮新增** | 旧：同上无该键；新：`runtime-full-777c4bf.json` |
| `model_context` | 无 | `context_window: 4096`、`headroom: 256`、`output_reserve: 2048`、`system_tokens: 0`、`tool_schema_tokens: 1947`、`input_budget_tokens: null` | **本轮新增**；生效值与配置值分离 | 旧：同上无该键；新：`runtime-full-777c4bf.json` |
| `resource_limits` | 已有完整结构 | 同结构仍存在 | 非本轮新增（旧快照已有） | 旧、新两份 JSON 均含该键 |
| `microduck` | 已有 `motion: null`、`motion_available: false`、`reference_api_version: 47`、`reference_commit: d13be2c1…`、`health` | 同结构仍存在 | 非本轮新增（旧快照已有） | 旧、新两份 JSON 均含该键 |
| `maintenance.last_media` | 无 | 新增 `busy`、`database_scan_deferred`、`orphan_scan_deferred`、`removed_file_bytes`、`removed_objects`、`removed_orphan_files` | **本轮新增** | 旧：`baseline-20261129/runtime.json`（`maintenance` 无 `last_media`）；新：`runtime-full-777c4bf.json` |

对 11-26 板上快照逐项比对后，`resource_limits` 与 `microduck` 并不是 777c4bf 首次新增；本轮真正新增的是 `admission`、`model_context`、`configuration.agent` 的 `context_window`/`max_tokens` 和 `maintenance.last_media`。旧交接若把四个字段都写成“新增”，以本节证据为准（旧结论已按 2026-11-29 证据修正）。

#### 1.2.3 配置值与生效值对照（`configuration` vs `model_context`）

| 用例 | `configuration.agent`（配置值） | `model_context`（生效值） | 状态 | 证据 |
|---|---|---|---|---|
| 板端默认（777c4bf） | `context_window: 0`、`max_tokens: 2048` | `context_window: 4096`、`output_reserve: 2048`、`tool_schema_tokens: 1947`、`input_budget_tokens: null` | PASS（板端 20 次串行 health；均值 1.593 s） | `.sisyphus/evidence/npu-20261129-param-matrix/board-matrix-v4.json:108-179、180-621`；`runtime-full-777c4bf.json` |
| qemu 默认 | `context_window: 0`、`max_tokens: 2048` | `context_window: 4096`、`output_reserve: 2048`、`tool_schema_tokens: 1728`、`input_budget_tokens: 64` | PARTIAL（qemu） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（case `default`） |
| `max_tokens=4096` | `max_tokens: 4096` | `output_reserve: 2048`（被钳制），其余同默认 | PARTIAL（qemu） | `matrix-results-qemu.json`（case `tokens4096`） |
| `max_tokens=5000` | `max_tokens: 5000` | `output_reserve: 2048`（被钳制） | PARTIAL（qemu） | `matrix-results-qemu.json`（case `tokens5000`） |
| `max_tokens=512` | `max_tokens: 512` | `output_reserve: 512`、`input_budget_tokens: 1600` | PARTIAL（qemu） | `matrix-results-qemu.json`（case `tokens512`） |
| `context_window=8192` | `context_window: 8192`（仍报原值） | `context_window: 4096`（被钳制） | PARTIAL（qemu） | `matrix-results-qemu.json`（case `window8192`） |
| `context_window=1024` + `max_tokens=2048` | `context_window: 1024`、`max_tokens: 2048` | `context_window: 1024`、`output_reserve: 2048`、`input_budget_tokens: null`；宿主**正常启动** | PARTIAL（qemu；已知 fail-open 缺陷） | `matrix-results-qemu.json`（case `smallwin`，`outcome: ok`） |
| `context_window=0` | `context_window: 0` | `context_window: 4096` | PARTIAL（qemu） | `matrix-results-qemu.json`（case `window0`） |

观测口径：`input_budget_tokens` 与 `context_window - output_reserve - headroom - tool_schema_tokens` 一致；为负值时 API 返回 `null`，宿主仍启动（`smallwin` 已验证）。这是 **fail-open**，不是 fail-closed；板端新构建只测了默认配置，其他组合未上板。

各 qemu case 在 `matrix-results-qemu.json` 中的行号：`default` 4–260、`window8192` 261–484、`tokens512` 485–709、`tokens4096` 710–933、`maxconc4` 934–1158、`waiting0` 1159–1413、`tokens5000` 1414–1505、`smallwin` 1506–1597、`profile_full` 1598–1691、`window0` 1692–1786。

### 1.3 本轮实测的升级命令序列（本机 → 板端）

> 下列命令按本轮实际执行路径整理；能直接复核的是输出证据：`.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sha.txt`、`probe-health-1.json`、`runtime-full-777c4bf.json`。命令行本身的逐条 shell 日志未归档（缺证），复测时可直接重放；板卡已在 11:30Z 恢复在线，重放前先确认旧 unit 和 `/tmp` 状态。

```bash
# 0) 前提：板卡在线、SSH 可达；重启后先确认 /tmp 和旧 unit 状态。

# 1) 本机构建：Docker image 与 fsq-claw-verify:20261119 同一 image id
pwsh -NoProfile -File .tmp/param-build-777c4bf/run-build.ps1
# 实际：Finished embedded-release；bin/claw 6,596,440 B；sha256 97dc5328…

# 2) 拷贝到板端候选目录 /tmp/claw-777c4bf（保留 bin/ 与 lib/claw/ 相对布局）
scp -r .tmp/param-build-777c4bf/aarch64-unknown-linux-gnu/bin \
       .tmp/param-build-777c4bf/aarch64-unknown-linux-gnu/lib \
       radxa@<BOARD_IP>:/tmp/claw-777c4bf/

# 3) sha256 校验（与 build.log 对账；本轮实测三个值一致）
ssh radxa@<BOARD_IP> 'cd /tmp/claw-777c4bf && sha256sum bin/claw bin/claw-gateway lib/claw/libsqlite3.so.0'

# 4) 停 systemd 单元（停止不消耗重启许可）
ssh radxa@<BOARD_IP> 'sudo systemctl stop claw-gateway.service claw-host.service'

# 5) 首次用全新 v4 数据根启动宿主：首启只做登记，**不要**对未登记目录申请 restart-permit
ssh radxa@<BOARD_IP> "sudo -u claw sh -c 'cd /var/lib/claw-agent-v4 && \
  setsid nohup /tmp/claw-777c4bf/bin/claw serve \
    --socket /run/claw-agent/runtime.sock --principal operator \
    --microduck-socket /run/robotd.sock \
    --microduck-agent-socket /run/robotd-agent.sock \
    --model-socket /run/claw-agent/model.sock --allow-motion \
    > host.log 2>&1 < /dev/null &'"

# 6) 以同一 claw 用户起网关；本轮实机为 diagnostic profile
ssh radxa@<BOARD_IP> "sudo -u claw env \
  FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock \
  FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_TOKEN='\$TOKEN' \
  FSQ_GATEWAY_LISTEN=0.0.0.0:8080 FSQ_RESOURCE_PROFILE=diagnostic \
  setsid nohup /tmp/claw-777c4bf/bin/claw-gateway > /tmp/gw.log 2>&1 < /dev/null &"

# 7) 只有“重启已登记数据根”才申请许可：先停宿主，再申请；不要把许可用在首启
ssh radxa@<BOARD_IP> 'sudo systemctl stop claw-777-test.service 2>/dev/null || true; sudo pkill -f "/tmp/claw-777c4bf/bin/claw serve"'
ssh radxa@<BOARD_IP> 'sudo -u claw /tmp/claw-777c4bf/bin/claw restart-permit --data-dir /var/lib/claw-agent-v4'
# 实测：宿主运行时 rc=1（restart-owner.lock 拒绝）；宿主退出后 rc=0，restart-state 变 2/2 且 permit_pending=true

# 8) 校验 /v1/runtime 与一次 health run
curl -sS -o /dev/null -w '%{http_code}\n' \
  -H "Authorization: Bearer $TOKEN" http://<BOARD_IP>:8080/v1/runtime
# 实际：200
curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"message":"microduck health","max_tokens":2048,"context_window":0}' \
  http://<BOARD_IP>:8080/v1/runs
```

本轮实际输出片段：

```text
# newbin-verify/sha.txt（板端 /tmp/claw-777c4bf 的三个文件）
97dc5328205a393b6c1ad6b00c0e8aa6f29230ce4462e41a4b8133a23d065b6c  /tmp/claw-777c4bf/bin/claw
ff2516781b7c55b2093d6d8e2b286b5736d7f3d0c60c84aa77c674b135930f98  /tmp/claw-777c4bf/bin/claw-gateway
4fda8e0414064fa05be13cd5f77318210cff368a7775856893bb08aef51ba069  /tmp/claw-777c4bf/lib/claw/libsqlite3.so.0

# probe-health-1.json：1 轮、1 并发
runtime_status=200
state=completed_pending_ack  messages=1  ack_status=200  elapsed_s=1.942

# runtime-full-777c4bf.json：板端 /v1/runtime 关键字段
model_context.context_window=4096
model_context.output_reserve=2048
model_context.tool_schema_tokens=1947
model_context.input_budget_tokens=null
configuration.agent.context_window=0
configuration.agent.max_tokens=2048
```

状态：本序列的构建、拷贝、哈希、启动、200 校验和健康 run 有本轮证据；后续板端复测见 §1.7.3（持久化前 v4）与 §1.5.2（持久化后 v5）。持久化到 `/opt` + systemd drop-in 已执行，见 §1.5.1。

### 1.4 预算与钳制（2026-11-29 证据修订）

| 结论 | 实测值 | 状态 | 证据 |
|---|---|---|---|
| `max_tokens` 超过 2048 被钳到 2048 | 4096 → `output_reserve: 2048`；5000 → 2048 | PARTIAL（qemu；板端未逐项测） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`tokens4096`、`tokens5000`） |
| `context_window` 超过 4096 被钳到 4096 | 8192 → `model_context.context_window: 4096`，`configuration.agent.context_window` 仍报 8192 | PARTIAL（qemu） | `matrix-results-qemu.json`（`window8192`） |
| `context_window=0` 表示沿用内嵌 4096 | 0 → 4096 | PARTIAL（qemu） | `matrix-results-qemu.json`（`window0`） |
| `max_tokens=512` 时 `input_budget_tokens` | 4096 − 512 − 256 − 1728 = 1600 | PARTIAL（qemu） | `matrix-results-qemu.json`（`tokens512`） |
| `context_window=1024` + `max_tokens=2048` 仍能启动 | 宿主正常启动，`input_budget_tokens: null`（应为负值却 fail-open） | PARTIAL（qemu 复现；板端未测） | `matrix-results-qemu.json`（`smallwin`，`outcome: ok`） |
| 板端默认 `max_tokens=2048` 下 `microduck health` | `state=completed_pending_ack`、`messages=1`、`ack=200`、`1.942 s` | PASS（板端单次） | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json:42-52` |
| 板端 20 次串行 health | 20/20 `completed_pending_ack` + ack 200；单次 1.498–1.830 s，均值 1.593 s；重启后再测 1.885 s | PASS（板端） | `.sisyphus/evidence/npu-20261129-param-matrix/board-matrix-v4.json:180-621`；`board-final-verify.txt:3-4` |

**旧结论已按 2026-11-29 证据修正**：第 2 节（2026-11-26 历史）里“降到 512 才能完成 health，512 是绕过策略”的说法只对 11-26 构建成立。777c4bf 在默认 `max_tokens=2048` 下，板端 `microduck health` 实测状态为 `completed_pending_ack`、`messages=1`、`ack=200`、`1.942 s`（`probe-health-1.json:42-52`）；不再把 512 写成“唯一可行”路径。512 的作用是降低输出预留，使 qemu 默认工具 schema 下 `input_budget_tokens=1600`，属于配置权衡，不是新构建的启动前提。

### 1.5 重启许可复核（板端 PASS）

| 检查项 | 实机值 | 状态 | 证据 |
|---|---|---|---|
| 宿主运行中申请许可 | rc=1；`Error: 无法申请重启许可；旧宿主必须已退出，且不得超过重启次数上限`；`Caused by: restart budget is busy: /var/lib/claw-agent-v4/memory/control/restart-owner.lock` | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/board-restart-permit.txt:15-21` |
| 宿主退出后申请许可 | rc=0；`restart-state` 变为 `last_15_minutes:2`、`last_hour:2`、`permit_pending:true`、`last_process.pid:1193` | PASS | `board-restart-permit.txt:4-9` |
| 新宿主注册后 | 同一窗口仍为 2/2；`permit_pending:false`、`last_process.pid:1298`（许可被消费） | PASS | `board-restart-permit.txt:10-14` |
| 重启后再运行中申请 | rc=1；同一 `restart-owner.lock` | PASS | `board-restart-permit.txt:15-21` |
| 新建数据目录首启不消耗许可 | v4 全新目录首次启动前未调用 `restart-permit`，宿主可服务且 20/20 health+ack 完成；qemu 10 个全新 case 均从空目录启动且 `outcome: ok`，未出现许可拒绝 | PASS（qemu + 板端首启） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（10 个 case 均为 `outcome: ok`）；`board-matrix-v4.json:180-621` |
| `restart-permit` 对未登记数据目录报错 | `Error: 首次部署尚未登记，无法申请自动替换；请先确认旧宿主已停止，再正常启动宿主完成登记` | PASS（qemu CLI） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log:132-135`（第 17 段） |

此前缺证已补齐：`permit_pending=true` 的瞬时态在 `board-restart-permit.txt:7/9`，启动后 `permit_pending:false` 在 `:14`。当前 v4 窗口累计 **2 次/15 分钟、2 次/小时**；再次在宿主运行中申请会被 `restart-owner.lock` 拒绝。11-29 首轮 v3 启动记录为 `last_15_minutes=1`/`permit_pending=true`（`TEST-REPORT.md:470`），v4 本轮 grant 后为 2/2；`baseline-20261129/restart-state-v3.txt` 的 0/0 是启动前快照。两者是不同数据根/不同时序，不与 v4 的 2/2 矛盾。

可复用实验手法：**每次实验使用新的数据目录**（qemu 里每个 case 一个目录，板端用 v4），首次启动只做初始化登记，不消耗 2/15 分钟、4/小时的重启预算；因此参数矩阵可以连续跑 20 次 health。旧章节“重启许可对测试的影响”仍适用：换配置/对比实验若复用同一个已登记数据根，必须先看 `restart-state` 再决定等待窗口。v4 是持久化前实验根；当前 v5 也已用 2/15、2/hour（§1.5.1），后续重启仍需等窗口。

#### 1.5.1 部署持久化执行记录（2026-11-29T20:22–20:33 +08）

> 历史阶段说明：本节记录版本化 `/opt/fsq-claw-777c4bf` 的持久化执行；2026-11-29T14:59Z 已全量覆盖安装到 `/opt/fsq-claw` 并删除版本化目录，最新状态见 §1.5.3。

**状态：PASS（部署已执行，冷启动有证据；D1 仍 FAIL，见 §1.5.2/§1.8）。** 此前草案中的人工批准清单已在 2026-11-29T20:22–20:33 +08 执行：新构建放入持久目录，`claw-host`/`claw-gateway` 用 drop-in 指向新路径，数据迁移到 `/var/lib/claw-agent-v5`。旧 `/opt/fsq-claw` 与旧数据根 `/var/lib/claw-agent` **未覆盖、未迁移，原样保留**作回滚；`/var/lib/claw-agent-v5/preimage` 保留迁移前 v2 双库与 ledger 快照。

> 本节证据缩写：`deploy-evidence.tgz` = `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence.tgz`（内部路径 `deploy-evidence/`）；`deploy-evidence-post-reboot.tgz` = `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-post-reboot.tgz`（内部 `ev2/`）；`board-deploy-facts-20261129.txt` = `.tmp/board-deploy-facts-20261129.txt`（临时工作记录，不入 Git；同内容已归档为同目录 `deploy-facts-20261129.md`）；`deploy-evidence-supplement.txt` = `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-supplement.txt`（安装 sha256/尺寸、migration.json、systemd-analyze、is-enabled、drop-in 全文与生效 ExecStart/ExecStartPre 快照）。

**安装与备份**

| 项 | 记录 | 证据 |
|---|---|---|
| 安装目录 | `/opt/fsq-claw-777c4bf/{bin,lib/claw}`，root:root；`bin` 0755、`lib` 0644 | `deploy-after-reboot.txt:5-7`（ExecStart/WorkingDirectory）；现场安装记录 `.tmp/board-deploy-facts-20261129.txt:5-9`（临时工作文件，不入 Git） |
| `bin/claw` | 6,596,440 B；sha256 `97dc5328205a393b6c1ad6b00c0e8aa6f29230ce4462e41a4b8133a23d065b6c` | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sha.txt:1`；安装记录 `board-deploy-facts-20261129.txt:6` |
| `bin/claw-gateway` | 2,045,792 B；sha256 `ff2516781b7c55b2093d6d8e2b286b5736d7f3d0c60c84aa77c674b135930f98` | `newbin-verify/sha.txt:2`；安装记录 `board-deploy-facts-20261129.txt:7` |
| `lib/claw/libsqlite3.so.0` | 1,207,616 B；sha256 `4fda8e0414064fa05be13cd5f77318210cff368a7775856893bb08aef51ba069` | `newbin-verify/sha.txt:3`；安装记录 `board-deploy-facts-20261129.txt:8` |
| 备份 | 旧数据根 `/root/backups/claw-agent-20261129T122221Z.tgz`（4.88 MB）；旧 unit/drop-in `/root/backups/systemd-claw-20261129T122221Z.tgz` | `board-deploy-facts-20261129.txt:9` |

**数据迁移（storage-migrate）**

旧生产根 `/var/lib/claw-agent` 的 ledger version=2；先用 `claw config show` 在 cwd=`/var/lib/claw-agent` 导出 142 行 `/tmp/src-config.toml`，再以 root 执行：

```bash
cd /var/lib/claw-agent && claw storage-migrate --source-config /tmp/src-config.toml --destination /var/lib/claw-agent-v5
```

| migration.json 字段 | 值 | 证据 |
|---|---|---|
| `recovery_required` | 0 | `deploy-evidence.tgz（deploy-evidence/migration.json:5）` |
| `graph_version` / `checkpoint_version` / `ledger_version` | 2 / 5 / 3 | `deploy-evidence.tgz（migration.json:6-8）` |
| `original_memory_sha256` → `candidate_memory_sha256` | `1bb2b8a3c6e5e1d672c9da4d2e0713e79489b4239c04f552373f8bc32757d9a4` → `ae720fd60fba966bdadc526fb8c6e60df28a14ea539d16ad155ca1b870bd1c7a` | `deploy-evidence.tgz（migration.json:9,11）` |
| `original_graph_sha256` → `candidate_graph_sha256` | `2eb1442c525a63d7c20ede1b42f48ebbd9e788d30db014749441512c83b2ccc6` → `1f44d865e8ecbad10b9bbd40da048fe7f813c2d2f9394fba590ac32202516420` | `deploy-evidence.tgz（migration.json:10,12）` |

候选目录为 `/var/lib/claw-agent-v5/{preimage,runtime,candidate.toml,migration.json}`；`runtime/` 内有 `memory.db`、`graph-checkpoints.db`、`.claw-storage-ledger.json`（v3）、`media`、`logs`、`backups`、`memory-backups`。激活时把 `candidate.toml` 复制为 `/var/lib/claw-agent-v5/config.toml`，并将 `WorkingDirectory` 设为 `/var/lib/claw-agent-v5`（`board-deploy-facts-20261129.txt:16-17`；`deploy-after-reboot.txt:6`）。

**systemd drop-in 全文（未改原 unit 文件）**

```ini
# /etc/systemd/system/claw-host.service.d/40-build-777c4bf.conf
[Service]
WorkingDirectory=/var/lib/claw-agent-v5
ExecStartPre=
ExecStartPre=/usr/bin/timeout 10 /bin/sh -c 'until [ -S /run/robotd.sock ]; do sleep 0.1; done'
ExecStartPre=/bin/sh -c 'test ! -f /var/lib/claw-agent-v5/runtime/control/restart-budget.json || /opt/fsq-claw-777c4bf/bin/claw restart-permit --data-dir /var/lib/claw-agent-v5/runtime'
ExecStart=
ExecStart=/opt/fsq-claw-777c4bf/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator --microduck-socket /run/robotd.sock
```

```ini
# /etc/systemd/system/claw-gateway.service.d/10-build-777c4bf.conf
[Service]
ExecStart=
ExecStart=/opt/fsq-claw-777c4bf/bin/claw-gateway
```

证据：`deploy-evidence.tgz（deploy-evidence/unit-claw-host.txt:48-55、unit-claw-gateway.txt:25-28）`。执行 `systemctl daemon-reload` 后用 `systemd-analyze verify` 检查，仅有既存的无关告警 `rkaiq_3A.service world-writable`（`board-deploy-facts-20261129.txt:19-22`）。

**首启、重启与冷启动三阶段许可证据**

| 阶段 | 观测 | 证据 |
|---|---|---|
| 首次启动（v5 未登记根） | `restart-budget.json` 的 `attempts=[]`、`permit_pending=false`、pid 2457；首启只登记，不消耗许可 | `board-deploy-facts-20261129.txt:26` |
| `systemctl restart claw-host` | `ExecStartPre` 输出 `last_15_minutes:1`、`last_hour:1`、`permit_pending:true`；新 pid 2690；随后 `restart-state` 为 1/15、1/hour、attempts 1 条、`permit_pending:false` | `board-deploy-facts-20261129.txt:27` |
| 冷启动（`systemctl reboot`） | 12:29:46Z → 12:30:35Z 恢复，约 49 s；开机 `ExecStartPre` 输出 `last_15_minutes:2`、`last_hour:2`、`permit_pending:true`；host pid 590、gateway pid 595 均 active；`restart-state` 为 2/15、2/hour、attempts 2 条、`permit_pending:false`，boot_id `f42a8ff4…` | `deploy-evidence-post-reboot.tgz（ev2/units.txt:1-3、restart-state.json:2）`；`deploy-after-reboot.txt:11,17,19`；`board-deploy-facts-20261129.txt:28` |

**回滚**

```bash
sudo rm -f /etc/systemd/system/claw-host.service.d/40-build-777c4bf.conf \
           /etc/systemd/system/claw-gateway.service.d/10-build-777c4bf.conf
sudo systemctl daemon-reload
sudo systemctl start claw-host.service claw-gateway.service
```

旧 `/opt/fsq-claw` 与 `/var/lib/claw-agent` 原样保留；数据回滚可用 `/var/lib/claw-agent-v5/preimage`，必要时再用上面两个 `/root/backups/*.tgz`。回滚只删本构建的两个 drop-in，不删除 v5 数据根，便于保留现场。

#### 1.5.2 持久化部署后验证摘要（v5，2026-11-29T12:30:35Z 冷启动后）

> 历史阶段说明：本节记录版本化 `/opt/fsq-claw-777c4bf` 阶段的 v5 验证；canonical `/opt/fsq-claw` 的 14:59Z 全量部署与 15:01:35Z 冷启动验证见 §1.5.3。

部署后以 `/opt/fsq-claw-777c4bf/bin/claw` 和 `/var/lib/claw-agent-v5/runtime` 运行，用 `board_matrix.py --seq-runs 20` 复测。**判定口径说明**：重启前那一轮 `deployed-matrix.log:4-13` 的 `admission_busy_429` 因突发只出现 1 个 429（提交序列 200,429,200）记为 FAIL，属时序敏感；冷启动后 `deploy-evidence-post-reboot.tgz（ev2/matrix.log:4-13）` 为 **7 PASS + `probe_storage_ledger` FAIL（D1）**，下表采用冷启动后结果。

> 本节证据缩写：`deployed-matrix.json` / `deployed-matrix.log` = `.sisyphus/evidence/npu-20261129-param-matrix/` 下的预重启文件；`deploy-evidence-post-reboot.tgz` = `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-post-reboot.tgz`（内部 `ev2/`，冷启动后矩阵为 `ev2/deployed-matrix.json`）；`deployed-runtime-full.json` = 同目录直读文件；`http-edge.json` / `cli.txt` / `cli2.txt` / `probe.txt` / `ev2/matrix.log` 均来自 `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-post-reboot.tgz`（`ev2/`）；`deploy-after-reboot.txt` 来自 `deploy-evidence.tgz`（`deploy-evidence/`）。

**8 项矩阵**

| 检查项 | 冷启动后实测 | 状态 | 证据 |
|---|---|---|---|
| runtime_contract | `/v1/runtime` 200；`admission.ordinary.available_active=1`、`available_waiting=16`；`diagnostic` 为 1/0 | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:22-30,33-53）`；`ev2/matrix.log:5` |
| clamp_visible | 配置 `max_tokens:2048`、`context_window:0`；生效 `context_window:4096`、`output_reserve:2048`、`headroom:256`、`tool_schema_tokens:1947`、`input_budget_tokens:null` | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:108-115）`；`ev2/matrix.log:6,18-22` |
| health_ack_loop | 20/20 串行 `completed_pending_ack` + ack 200；单次 1.511–1.931 s、均值 1.627 s | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:180-621）`；`ev2/matrix.log:7,24` |
| admission_busy_429 | burst 3 → 200、429、429；429 `code:"busy"`、`runtime_tasks:1/1` | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:622-667）`；`ev2/matrix.log:8,25` |
| retry_after_header | 两个 429 均带 `Retry-After: 1`（JSON `retry_after:"1"`） | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:643-665）`；`ev2/matrix.log:9,26` |
| ack_releases_slot | ack 后再提交 200，并再次 ack 200 | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:668-689）`；`ev2/matrix.log:10,27` |
| probe_storage_ledger | `threshold`：`LEDGER_VERSION 3（运行时要求 version=2）`；D1 已知缺陷，部署不改变 | FAIL | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:702-714）`；`ev2/matrix.log:11,28` |
| probe_wal_db_sizes | `pass`：matrix JSON 记录 `memory.db=557056B`、`graph-checkpoints.db=487424B`、WAL `4124152/4128272B`、两库合计 `8252424B`；同一 v5 根更早采样 `deploy-after-reboot.txt:23` 为 421888/307200/0（20 次串行后 WAL 增长，不影响 pass 判定） | PASS | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:715-727）`；`ev2/matrix.log:12,29`；`deploy-after-reboot.txt:23` |

**`/v1/runtime` 关键字段（200，3211 B）**

| 字段 | 值 |
|---|---|
| `model_context.context_window` / `headroom` / `input_budget_tokens` / `output_reserve` / `system_tokens` / `tool_schema_tokens` | `4096` / `256` / `null` / `2048` / `0` / `1947` |
| `configuration.agent.context_window` / `max_tokens` / `max_concurrent_runs` | `0` / `2048` / `1`（配置值；生效值见上） |
| `admission.diagnostic` / `ordinary` / `stop` | `1/0` / `1/16` / `1/0`（active/available） |
| `snapshot_fingerprint` | `sha256:547020990e80f12ec072fbce81653817b742e8dcc090141d0ca99cbb8af2d8ff` |

证据：`deployed-runtime-full.json:1`（完整 JSON）；`deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:108-115）`（model_context）；`deploy-after-reboot.txt:20`（`runtime=200 bytes=3211`）；`deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:677）`（snapshot fingerprint）。

**健康查询（真实值）**

`POST /v1/runs` 的 `microduck health`：`state=completed_pending_ack`、ack=200、耗时 1.762 s，消息为 `{"cpu_temp_c":65.625,"degraded":false,"healthy":true,"reason":null}`；CPU 采样 64–66 ℃。证据：`deploy-after-reboot.txt:27`；另一条 HTTP edge 采样为 `68.125` ℃（`http-edge.json:72-82`），同为 `healthy:true`。

**HTTP 边界（部署后）**

| 场景 | 结果 | 证据 |
|---|---|---|
| 错误 token / 无 token | 401，`code:"unauthorized"` | `deploy-evidence-post-reboot.tgz（ev2/http-edge.json:2-4）` |
| 未知路由 / `/healthz` / `PUT /v1/runtime` | 404，`code:"not_found"`，无 405 | `http-edge.json:6-12,30-33` |
| 非法 JSON / 缺字段 | 400，`code:"invalid_request"` / `invalid operation body` | `http-edge.json:14-20` |
| 未知 run 的 GET 与 ack | 404，`run 'does-not-exist' was not found` | `http-edge.json:22-28` |
| `POST /v1/skills/preview` 用 `microduck_health` / 错字段 | 502 `unknown skill 'microduck_health'` / 400 | `http-edge.json:35-41` |
| 400 KB 请求体 | 413，上限 262144 B，中文消息 + `payload_limit` | `http-edge.json:43-45` |

**CLI 行为（`/opt/fsq-claw-777c4bf/bin/claw`）**

| 项 | 结果 | 证据 |
|---|---|---|
| `--version` / `--help` / `status` / `serve` 缺参 | rc=0 / rc=0 / rc=0（`Status: Unavailable`）/ rc=64 | `cli.txt:1-4` |
| `restart-state` / 宿主运行中 `restart-permit` | rc=0，状态 2/15、2/hour；rc=1（旧宿主必须已退出） | `cli.txt:5-6` |
| `probe --json --data-root /var/lib/claw-agent-v5/runtime` | rc=1；`storage_ledger` threshold（D1），`wal_db_sizes` pass | `cli2.txt:1-4`；`probe.txt:2-3` |
| `deploy verify --bundle-dir /opt/fsq-claw-777c4bf` / `--bundle-dir /opt/fsq-claw` | 均 rc=1：前者缺 `MANIFEST-sha256.txt`；后者 `MANIFEST 条数(7) 与 FILE-COUNT(7)+1 不一致`（旧包自身清单问题） | `cli2.txt:42-48` |
| `tool list` / `memory list` | rc=0，4 个工具（file/glob/grep/skill_run）；0 条记忆 | `cli2.txt:5-16,49-53` |
| 配置 fail-closed / fail-open | `max_tokens="many"`、`waiting_tasks=-1`、`max_concurrent_runs=0` → rc=1；`temperature=2.5`、未知键 `bogus_key` → rc=0 接受 | `cli.txt:16-20`；`board-deploy-facts-20261129.txt:49-50` |
| **D14**：CLI 子命令以 cwd 为数据根 | `tool list`/`memory list` 会实例化 runtime 并创建 `<cwd>/memory/backups`；实测出现 `/tmp/memory/backups`，另一次在 `/home/radxa/memory` 下产生备份目录；生产应固定 cwd 或显式 `--data-dir` | `cli2.txt:8,16,52,55`；`board-deploy-facts-20261129.txt:51` |

**重启与冷启动时间线**

| 时间（+08 / UTC） | 事件 | 证据 |
|---|---|---|
| 20:22–20:33 / 12:22–12:33Z | 安装、`storage-migrate`、drop-in、daemon-reload、首次启动与 `systemctl restart` | `board-deploy-facts-20261129.txt:1,25-28` |
| 20:29:46 / 12:29:46Z | 发起 `systemctl reboot` | `board-deploy-facts-20261129.txt:28` |
| 20:30:35 / 12:30:35Z | 冷启动恢复（约 49 s），host/gateway 均 active | `board-deploy-facts-20261129.txt:28`；`deploy-after-reboot.txt:2-7` |
| 20:30:50 / 12:30:50Z | post-reboot 验证采集；矩阵随后完成 | `deploy-after-reboot.txt:1`；`ev2/matrix.log:4-13` |
| 20:32 / 12:32Z | CLI 边界采样（`tool list`、`memory list`、probe） | `cli2.txt:7,16,52` |

**残留风险（部署不关闭）**

| 缺陷 | 现状 | 证据 |
|---|---|---|
| D1 `probe_storage_ledger` 阈值 | 探测期望 ledger `version=2`，运行时写 `version=3`，部署后仍为 `threshold`/FAIL | `deploy-evidence-post-reboot.tgz（ev2/deployed-matrix.json:702-714）`；源码 `crates/claw-probe-core/src/ledger.rs:54-55,205-211` 与 `crates/claw-runtime/src/storage_budget.rs:1652` |
| D14 CLI cwd 副作用 | 子命令以 cwd 为数据根创建 `memory/backups`；不固定 cwd 会在非预期目录写状态 | `cli2.txt:8,16,52,55`；`board-deploy-facts-20261129.txt:51` |
| 旧部署包 MANIFEST 不一致 | `/opt/fsq-claw` 的 `MANIFEST 条数(7)` 与 `FILE-COUNT(7)+1` 不一致，`deploy verify` fail-closed rc=1 | `cli2.txt:46-48` |

D2/D3/D4/D5/D6/D8 仍按原缺陷清单开放（静默 clamp、负预算 fail-open、未知键/无范围、config set 默认值、`/healthz` 404、数据根布局），本次部署未修复；状态汇总见 `board-deploy-facts-20261129.txt:53-56`。

#### 1.5.3 全量部署到 canonical /opt/fsq-claw（2026-11-29T14:59Z）

**状态：PASS（canonical 安装与冷启动验证；D1 仍 FAIL；D15/D16 为部署包/验收语义缺陷）。** 本节记录 2026-11-29T14:59:12Z 的全量覆盖安装：官方路径 `/opt/fsq-claw` 即 HEAD 38ceb4c 的当前构建，版本化 `/opt/fsq-claw-777c4bf` 已删除；数据根仍为 `/var/lib/claw-agent-v5`。事实与证据：`.sisyphus/evidence/npu-20261129-param-matrix/deploy-canonical-facts.md`（以下简称 `facts`）§1–§5（含 §2 末尾交叉环境校验）与 §7（CLI/HTTP 边界面）；qemu+sysroot 打包检查不能替代板端可执行性。

**构建身份复验（部署文件就是 HEAD 重编译产物）**

| 项 | 复验结果 | 证据 |
|---|---|---|
| 仓库 HEAD | `38ceb4c fix(quality): isolate native exit status for each step`，分支 `codex/workspace-closure-20261127` | `facts:7` |
| 重编译环境 | 同一 HEAD、镜像 sha256 `f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779`，`--network none`、`CARGO_NET_OFFLINE=true`、`scripts/check-microduck-linux.sh aarch64-unknown-linux-gnu` | `facts:8` |
| `bin/claw` | 6,596,440 B；sha256 `97dc5328205a393b6c1ad6b00c0e8aa6f29230ce4462e41a4b8133a23d065b6c`；重编译产物与部署文件逐字节一致 | `facts:8-9` |
| `bin/claw-gateway` | 2,045,792 B；sha256 `ff2516781b7c55b2093d6d8e2b286b5736d7f3d0c60c84aa77c674b135930f98`；逐字节一致 | `facts:8,10` |
| `lib/claw/libsqlite3.so.0` | 1,207,616 B；sha256 `4fda8e0414064fa05be13cd5f77318210cff368a7775856893bb08aef51ba069`；逐字节一致 | `facts:8,11` |
| 结论 | 不存在“比已部署更新”的 claw 二进制；777c4bf 与 38ceb4c 的 Rust 源码相同，diff 仅 `scripts/quality-check.ps1` +1 行、`tests/quality_test_execution.ps1` +10 行 | `facts:12` |

**官方部署包组装（`deploy-bundle.sh` → xtask bundle）**

容器内命令：

```bash
bash scripts/deploy/deploy-bundle.sh --bin-dir <HEAD构建>/bin --lib-src <HEAD构建>/lib/claw --robotd deploy/radxa-zero3w/payload/bundle/bin/robotd --out <空目录> --gcc aarch64-linux-gnu-gcc --qemu qemu-aarch64 --sysroot /opt/fsq-deploy-sdk
```

| 结果项 | 事实 | 证据 |
|---|---|---|
| 退出码与包清单 | rc=0；包内 `bin/claw`、`bin/claw-gateway`、`bin/robotd`、`config/config.example.toml`、`docs/monitor-contract.md`、`lib/claw/{libc.so.6,libdl.so.2,libgcc_s.so.1,libm.so.6,libpthread.so.0,libsqlite3.so.0}`、`FILE-COUNT.txt`（=11）；`MANIFEST-sha256.txt` 12 条（含 `FILE-COUNT.txt` 自身） | `facts:17` |
| robotd | 仍是 0.18.4，sha256 `d67093b3a7c9f005ea2e85bfc5ba999a27009a9ec23fcb1460ff35dde4de0e18`，9,503,976 B；claw 仓库不构建 robotd，本次原样收录现有产物 | `facts:18` |
| 交叉环境官方校验 | `deploy-verify: PASS /b`（qemu-aarch64 -L /opt/fsq-deploy-sdk；MANIFEST 自校验 OK；file-count=11；shared-libs (lib/claw): libc.so.6 libdl.so.2 libgcc_s.so.1 libm.so.6 libpthread.so.0 libsqlite3.so.0；包内 claw ELF 身份与 NEEDED 自足、fail-closed 复查过）；rc=0；仅为构建环境语义 | `facts:20-21` |

结论：包本身在“构建环境语义”下自洽；但在板端原生 glibc 2.36 上不可直接执行（D15，见下）。

**D15：包内 glibc 2.31 与板端 2.36 混合导致 `bin/claw` 不可执行**

xtask bundle 的 NEEDED 收集把交叉 sysroot 的 glibc 2.31 家族（`libc.so.6`、`libm.so.6`、`libpthread.so.0`、`libdl.so.2`）打进 `lib/claw`；包内 `bin/claw` 的 `RUNPATH=$ORIGIN/../lib/claw` 会优先加载这些 2.31 库，而板端是 glibc 2.36 + 系统 ld.so 2.36，执行 `bin/claw --version` 直接触发：

```text
Inconsistency detected by ld.so: dl-call-libc-early-init.c: 37: _dl_call_libc_early_init: Assertion 'sym != NULL' failed!
```

结论：部署到板端时只安装 `lib/claw/libsqlite3.so.0` 与 `lib/claw/libgcc_s.so.1`（与旧包一致），**绝不安装 glibc 家族库**；打包启动检查在 qemu+sysroot 内通过，不能代表板端可执行（`facts:25-27`）。

**D16：`deploy verify` 只适用于“包”，不适用于安装根**

`claw deploy verify --bundle-dir /opt/fsq-claw` 在安装根（只有 sqlite/libgcc，无 libc 拷贝）上报：

```text
FAIL NEEDED 共享库无法解析: libc.so.6（bin 目录运行布局与 --lib-src 各层无此文件，交叉工具链 aarch64-linux-gnu-gcc 也未提供）——包会缺运行库，拒绝打包（fail-closed）
```

官方 verify 假定目录内有全部 NEEDED 库（跨环境包），与板端原生安装布局互斥，不能作为板端部署验收命令（`facts:28-30,61`）。

**覆盖安装清单与备份**

| 项 | 记录 | 证据 |
|---|---|---|
| 备份 | `/root/backups/opt-fsq-claw-20261129T145912Z.tgz`（8,616,595 B，旧 `/opt/fsq-claw` 整目录）；`/root/backups/systemd-claw-20261129T145912Z.tgz`（1,362 B，旧 unit+drop-in） | `facts:34` |
| 覆盖安装文件 | `bin/claw` 97dc53…（6,596,440 B, 0755）；`bin/claw-gateway` ff2516…（2,045,792 B, 0755）；`bin/robotd` d67093…（9,503,976 B, 0755，未变）；`lib/claw/libsqlite3.so.0` 4fda8e…（1,207,616 B, 0644）；`lib/claw/libgcc_s.so.1` 42cfc6…（80,072 B, 0644）；`config/config.example.toml`、`docs/monitor-contract.md` | `facts:35-41` |
| 保留项 | `robotd`、`models`、`tests`、`config/config.toml`、`board` | `facts:35` |
| 安装根 MANIFEST | 重新生成 31 行（30 个 payload 文件 + `FILE-COUNT.txt` 自身），`FILE-COUNT.txt=30`；`sha256sum --check --strict` 通过（manifest-selfcheck-ok）；它覆盖安装根全部文件（含历史附加文件），与官方包清单语义不同 | `facts:42` |

**systemd drop-in 重写与版本化目录删除**

- `claw-host.service.d/40-canonical.conf`：`WorkingDirectory=/var/lib/claw-agent-v5`；`ExecStartPre` 重置后依次等待 `/run/robotd.sock`、执行 `restart-permit --data-dir /var/lib/claw-agent-v5/runtime`；`ExecStart=/opt/fsq-claw/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator --microduck-socket /run/robotd.sock`（`facts:43-44`）。
- `claw-gateway.service.d/10-canonical.conf`：`ExecStart=/opt/fsq-claw/bin/claw-gateway`（`facts:45`）。
- 删除 `40-build-777c4bf.conf` / `10-build-777c4bf.conf`；旧 `20-microduck.conf`、`30-boot-permit.conf`（旧路径）保留但被 40 的 `ExecStartPre` 重置覆盖，不生效（`facts:43-46`）。
- 删除 `/opt/fsq-claw-777c4bf`，`/opt` 下仅剩 `/opt/fsq-claw`（`facts:47`）。

**重启、冷启动与许可预算**

| 阶段 | 观测 | 证据 |
|---|---|---|
| 14:59:20Z 重启 | permit 1/15、1/小时；runtime 200 | `facts:48` |
| 15:01:35Z 冷启动 | boot_id `c4d70edc-574f-4385-9a77-095c787d5723`；三服务 active（claw-host pid 590、claw-gateway 595、robotd 403）；`ExecStart=/opt/fsq-claw/bin/claw …`；`WorkingDirectory=/var/lib/claw-agent-v5`；`restart-budget` attempts=2（`f42a8ff4` 一次 + `c4d70edc` 一次），`restart-state` `last_15_minutes=2`、`last_hour=2`、`permit_pending=false` | `facts:49` |

**冷启动后验证摘要**

| 项 | 结果 | 证据 |
|---|---|---|
| runtime | HTTP 200，3214 B；`model_context` 4096/256/null/2048/0/1947；`admission` diagnostic 1/0、ordinary 1/16、stop 1/0；`snapshot_fingerprint` `sha256:547020990e80f12ec072fbce81653817b742e8dcc090141d0ca99cbb8af2d8ff` | `facts:53` |
| 健康闭环 | 两次 `completed_pending_ack`，1.291 s / 1.689 s，`cpu_temp_c` 66.25 / 66.875，`healthy:true`，ack 200 | `facts:54` |
| 参数矩阵 | 8 项判定 7 PASS + `probe_storage_ledger` FAIL（D1）；20/20 `completed_pending_ack` + ack 200，均值 1.625 s（1.511–1.794 s）；burst 200/429/429（`Retry-After: 1`）；首次 canonical 运行曾出现 200/429/200，属提交时序抖动，非功能回归 | `facts:55-60` |
| `deploy verify` | 安装根失败（D16，见 §3） | `facts:61` |

CLI/HTTP 边界面 canonical 复测见 `facts §7`：`version/help/status` rc=0、`serve` 无参 rc=64、`probe --probe` rc=64（旧旗标不存在，探针用 `--only`）、`deploy verify --bundle-dir /opt/fsq-claw` rc=1（D16）；HTTP bad_token 401、unknown_route/healthz 404、bad_json/missing_fields 400、payload limit 413。

**回滚步骤（canonical）**

```bash
# 先核对两个归档的目录布局，再按归档内原路径解包
sudo tar -tzf /root/backups/opt-fsq-claw-20261129T145912Z.tgz
sudo tar -tzf /root/backups/systemd-claw-20261129T145912Z.tgz
sudo tar -xzf /root/backups/opt-fsq-claw-20261129T145912Z.tgz -C /
sudo tar -xzf /root/backups/systemd-claw-20261129T145912Z.tgz -C /
sudo systemctl daemon-reload
sudo systemctl start claw-host.service claw-gateway.service
```

两个备份分别覆盖旧 `/opt/fsq-claw` 整目录与旧 systemd unit+drop-in；解包后执行 `daemon-reload` 并启动旧 unit（`facts:34,43-47`）。

### 1.6 qemu 参数矩阵摘要（同一 sha256 产物）

证据：`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（其中 `binary_sha` 为 `97dc5328…`，与 §1.1 的 `bin/claw` 一致）。容器内使用 qemu-aarch64 与 `/opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`，**无 robotd**；所有用例只是宿主/网关启动与 HTTP 面验证，不是实机。

| 用例 | 配置变化 | 关键结果 | 状态 | 证据（行列） |
|---|---|---|---|---|
| `default` | 默认 | `runtime=200`；health run `state=failed`（无 robotd，provider 错误，未伪造成功） | PARTIAL（qemu） | `matrix-results-qemu.json:4-260` |
| `window8192` | `context_window=8192` | `model_context.context_window` 钳到 4096；`configuration` 仍报 8192 | PARTIAL（qemu） | `matrix-results-qemu.json:261-484` |
| `tokens512` | `max_tokens=512` | `output_reserve=512`、`input_budget_tokens=1600` | PARTIAL（qemu） | `matrix-results-qemu.json:485-709` |
| `tokens4096` | `max_tokens=4096` | `output_reserve` 钳到 2048 | PARTIAL（qemu） | `matrix-results-qemu.json:710-933` |
| `maxconc4` | `max_concurrent_runs=4`、`active_tasks=8` | `admission.ordinary.available_active=4`、`available_waiting=4` | PARTIAL（qemu） | `matrix-results-qemu.json:934-1158` |
| `waiting0` | `waiting_tasks=0` | `admission.ordinary.available_waiting=0` | PARTIAL（qemu） | `matrix-results-qemu.json:1159-1413` |
| `tokens5000` | `max_tokens=5000` | `output_reserve` 钳到 2048 | PARTIAL（qemu） | `matrix-results-qemu.json:1414-1505` |
| `smallwin` | `context_window=1024`、`max_tokens=2048` | 宿主正常启动；`input_budget_tokens=null`（fail-open） | PARTIAL（qemu；缺陷） | `matrix-results-qemu.json:1506-1597` |
| `profile_full` | 网关 `profile=full`、宿主 diagnostic | `/v1/runtime=200`，`resource_status.peer_profile_matches=false` | PARTIAL（qemu） | `matrix-results-qemu.json:1598-1691` |
| `window0` | `context_window=0` | `model_context.context_window=4096` | PARTIAL（qemu） | `matrix-results-qemu.json:1692-1786` |

10 个用例的 `outcome` 均为 `ok`；host_log 含 checkpoint/service 初始化，gateway 日志存在，`http.runtime=200`，因此可判定 10/10 用例 host+gateway 均启动（不是实机）。详细值见 JSON 各 case 的 `model_context`、`admission`、`configuration`。

### 1.7 HTTP 面与 CLI 现状（qemu + 板端，2026-11-29）

#### 1.7.1 HTTP

| 请求 | 结果 | 状态 | 证据 |
|---|---|---|---|
| `GET /v1/runtime` 无 token | 401 | PASS（qemu） | `matrix-results-qemu.json:69-96`（`default.http.no_auth`） |
| `GET /v1/runtime` 错 token | 401 | PASS（qemu） | `matrix-results-qemu.json:69-96`（`bad_token`） |
| 未知路由 | 404 | PASS（qemu） | `matrix-results-qemu.json:69-96`（`unknown_route`） |
| `/healthz` | 404 | PASS（qemu） | `matrix-results-qemu.json:69-75`（`healthz`） |
| 非法 body | 400，`{code:"invalid_request",message:"invalid operation body"}` | PASS（qemu） | `matrix-results-qemu.json:75-82`（`bad_body` / `bad_body_detail`） |
| 未知 run 的 snapshot 与 ack | 均 404 | PASS（qemu） | `matrix-results-qemu.json:83-87`（`missing_run`、`ack_missing`） |
| 无 robotd 时 `microduck health` | `state=failed`，`error={code:"provider",message:"Provider error: Microduck health is unavailable in this runtime snapshot",retryable:false}` | PASS（qemu；明确失败，未伪造成功） | `matrix-results-qemu.json:97-109` |
| `GET /v1/runs/{id}/diagnostics` | 200，`agent_context_budget{outcome:"fits",request_upper_bound:2370,tool_schema_tokens:34}` | PASS（qemu） | `matrix-results-qemu.json:110-128` |
| 并发 3 个 run | 第 1 个 200；第 2/3 个 429 `{code:"busy",message:"runtime is busy (runtime_tasks: 1/1)",retryable:true}` | PASS（qemu） | `matrix-results-qemu.json:225-255` |
| `Retry-After` | qemu 脚本读到 `retry_after:null`；板端两个 429 均读到 `retry_after:"1"` | PARTIAL（qemu 脚本漏读；板端 PASS） | qemu：`matrix-results-qemu.json:225-255`；板端：`board-matrix-v4.json:622-667` |
| 网关 full、宿主 diagnostic | `/v1/runtime` 200，`resource_status.profile=diagnostic`、`peer_profile_matches=false` | PARTIAL（qemu） | `matrix-results-qemu.json:1598-1691`（`profile_full`） |

#### 1.7.2 CLI

| 项 | 结果 | 状态 | 证据 |
|---|---|---|---|
| `claw --help` | 子命令：serve/status/storage-migrate/debug/restart-state/restart-permit/config/tool/skill/memory/deploy/probe | PASS（qemu） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/help.txt:6-19` |
| `claw config show` 默认 | 142 行 | PASS（qemu） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log:2-6` |
| `claw config set` 支持范围 | 仅 `agent.*`、`memory.*`、`security.sandbox_enabled`；未知键报 `unknown config key 'agent.nope' (supported: agent.*, memory.*, security.sandbox_enabled)`；非法值报 `invalid digit` | PASS（qemu） | `cli-matrix-qemu.log:12-25`（第 2–4 段） |
| `claw probe` 输出/退出码 | NDJSON；状态 pass/threshold/unavailable；退出码 0/1/2 | PASS（qemu） | `cli-matrix-qemu.log:30-50、193-197` |
| `claw probe storage_ledger` 版本判断 | 期望 `version=2`；新运行时写 `version=3`，健康 v3 数据根被报 `threshold`：`LEDGER_VERSION 3（运行时要求 version=2）` | PARTIAL（qemu 缺陷） | `cli-matrix-qemu.log:46-50`（第 9 段）、`:193-197`（第 22 段） |
| `claw probe wal_db_sizes` 阈值 | 每库 ≤134217728 B；单库 WAL 软 25165824/硬 33554432 B；两库合计软 33554432/硬 67108864 B | PASS（qemu） | `cli-matrix-qemu.log:33、43、49、196` |
| `claw deploy verify` | 必须 `--bundle-dir`；`deploy verify .` 报 `unexpected argument '.'` 并退 64 | PASS（qemu） | `cli-matrix-qemu.log:52-75`（第 10–11 段） |
| `claw status` | 报 `Status: Unavailable (CLI is not connected to a live runtime)`；Model/Provider 显示 `claude-3-5-sonnet-20241022`，与配置默认 `llama3.2:latest` 不一致 | PARTIAL（qemu 展示面缺陷） | `cli-matrix-qemu.log:117-125`（第 15 段）；配置默认值见 `newbin-verify/config-default.toml:51` |
| `claw skill run` 新参数 | 含 `--microduck-socket`、`--microduck-agent-socket`、`--allow-motion` | PASS（qemu） | `cli-matrix-qemu.log:153-172`（第 18 段） |

#### 1.7.3 板端矩阵（2026-11-29T11:35Z，`board_matrix.py`）

实机入口为 `deploy/radxa-zero3w/tests/param-matrix/board_matrix.py`（说明见同目录 `README.md`），使用 `/tmp/claw-777c4bf` 的新构建和全新数据根 `/var/lib/claw-agent-v4`（diagnostic profile）。8 项判定汇总见 `board-retest-summary.md:7-17`，逐项原始输出见 `board-matrix-v4.json`。**本节是持久化部署前的 v4 矩阵，不能与 §1.5.2 的 v5 部署后矩阵混用；v4 证据保留作历史对照。**

| 检查项 | 实机结果 | 状态 | 证据 |
|---|---|---|---|
| runtime_contract | `/v1/runtime` 200；`admission.ordinary.available_active=1`、`available_waiting=16`；`diagnostic` 为 1/0 | PASS | `board-matrix-v4.json:33-53` |
| clamp_visible | 配置 `max_tokens:2048`、`context_window:0`；生效 `context_window:4096`、`output_reserve:2048`、`headroom:256`、`tool_schema_tokens:1947`、`input_budget_tokens:null` | PASS | `board-matrix-v4.json:54-67、108-179` |
| health_ack_loop | 20/20 串行均 `completed_pending_ack` 且 ack 200；单次 1.498–1.830 s、均值 1.593 s；重启后再测 1.885 s | PASS | `board-matrix-v4.json:180-621`；`board-final-verify.txt:3-4` |
| admission_busy_429 | burst 3 → 200、429、429；429 body `code:"busy"`、`runtime_tasks: 1/1` | PASS | `board-matrix-v4.json:622-667` |
| retry_after_header | 两个 429 均带 `Retry-After: 1`（JSON 里 `retry_after:"1"`） | PASS | `board-matrix-v4.json:643-665` |
| ack_releases_slot | ack 后再提交 200，并再次 ack 200 | PASS | `board-matrix-v4.json:668-689` |
| probe_storage_ledger | 真实新运行时被判 `threshold`：`LEDGER_VERSION 3（运行时要求 version=2）`；v4 与 v3 数据根同样复现 | FAIL（已知缺陷） | `board-retest-summary.md:14`；`board-matrix-v4.json:691-717` |
| probe_wal_db_sizes | v3 数据根 pass（memory.db=884736 B、graph-checkpoints.db=901120 B、合计=679864 B）；v4 全新根 unavailable（memory.db 在根、ledger/checkpoints 在 `memory/` 子目录，单一 `--data-root` 覆盖不到） | PARTIAL（脚本 verdict 记 FAIL） | `board-retest-summary.md:15-17`；`board-matrix-v4.json:691-717` |

数据根布局是本轮新增事实：新构建以 cwd 为根启动时，`memory.db` 在根、`.claw-storage-ledger.json` 与 `graph-checkpoints.db` 在 `memory/` 子目录；旧部署（v3）把三者都放在 data root 内。probe 期望三者同根，所以全新根上必然有一个 probe 报 unavailable（`board-retest-summary.md:17`）。

注意 `board-matrix-v4.json` 的 `data_dir` 字段写的是 `/var/lib/claw-agent-v4/runtime`，这是脚本期望的 probe 根；实际宿主 cwd/根是 `/var/lib/claw-agent-v4`，锁文件在 `/var/lib/claw-agent-v4/memory/control/restart-owner.lock`。`board-matrix-v4.log:2-5` 里 `restart-state --data-dir .../runtime` 报 `data root must already exist`，正是该差异的旁证；不要把 `runtime/` 当成实际数据根。

补充 Microduck 实机租约（`agent-probe-v4.json`，robotd fake + `/run/robotd-agent.sock`，60 s）：`attempt_hz` 49.03、`accepted` 2868（`accepted_hz` 47.8）、`rejected` 74 条 `expired or invalid control`、59 个 lease、首个拒绝在 acquire 后 1.006 s、`observation_age_at_send_ms` 最大 7.1 ms、`deadline_slack_ms` 192.9–198.1 ms。拒绝原因是 `LEASE_MS=1000` 到期且无续租，说明 47.6 Hz 级上限仍是 robotd 租约协议限制，不是 claw 构建能修复的项；该结果只覆盖 fake robotd 租约路径，物理运动未验，整体 PARTIAL（`board-retest-summary.md:21`）。

### 1.8 仍未闭合项与复测命令（BLOCKED/PARTIAL/FAIL）

> **2026-11-30 状态更新**：D1/D15/D16 已修复并在板端复测通过（见 §1.10 与 `TEST-REPORT.md` §18）；下表这三行保留失败历史。新增 D17（terminal cancel 502，观察项）、D18（health-probe 默认 agent socket，已修复）、D19（NDJSON 纯度，已修复）见 §1.10。

canonical 全量部署已关闭 D9：HEAD 38ceb4c 全量安装到 `/opt/fsq-claw`，数据根 `/var/lib/claw-agent-v5`，14:59Z 后冷启动 host/gateway/robotd 均 active（§1.5.3）。canonical 健康查询返回真实板端温度 `cpu_temp_c 66.25/66.875`、`healthy:true`（`deploy-canonical-facts.md:54`），所以不再把“robotd 健康查询”列为 BLOCKED；但它只证明两次健康请求，不证明物理运动。以下项目仍未闭合，状态不得写成 PASS：

| 项 | 状态 | 本轮现状 | 复测命令 |
|---|---|---|---|
| Microduck 物理运动/停止 | BLOCKED | 47.6 Hz 级租约上限已用 fake robotd 复现（`board-retest-summary.md:21`）；v5 健康查询有真实温度，但物理速度、停止和运动链路未验证 | 按 `deploy/radxa-zero3w/tests/full-load/README.md` 的 Microduck 两条路径脚本，在真实 robotd/电机上执行并记录租约与停止 |
| NPU / 摄像头 | BLOCKED | 本轮未跑；11-24 结果是旧构建，不能套到 38ceb4c/777c4bf | 摄像头：`sh /opt/fsq-claw/tests/camera-preflight.sh`；NPU：按 `tests/history/TEST-MATRIX-2026-11-23-26.md` 的 NPU 步骤重跑 rknnlite/负载；两者均需在新构建上重测 |
| 温度 / 内存（full-load） | BLOCKED | canonical 仅采到两次健康查询的 `cpu_temp_c=66.25/66.875`；没有 full-load 温度/内存曲线 | `ssh radxa@<BOARD_IP> 'cat /sys/class/thermal/thermal_zone0/temp; free -m; ps -eo pid,rss,comm --sort=-rss \| head'`，在 full-load 期间连续采样 |
| D1 `probe_storage_ledger` | **已修复（2026-11-30）** | 探针接受 ledger version 2/3；板端 canonical 8/8 矩阵中 `probe_storage_ledger` PASS（§1.10） | `claw probe --json --only storage_ledger --data-root /var/lib/claw-agent-v5/runtime` 期望 rc=0 |
| D14 CLI cwd 副作用 | PARTIAL | `tool list`/`memory list` 以 cwd 为数据根，创建 `<cwd>/memory/backups`；canonical CLI 复测见 `deploy-canonical-facts.md` §7 | 在空目录分别运行 `claw tool list`、`claw memory list`，检查 cwd 下新增目录；生产固定 cwd 或加 `--data-dir` |
| D15 包内 glibc 2.31 / 板端 2.36 | **已修复（2026-11-30）** | `claw-deploy-core` 的 `HOST_PROVIDED_SONAMES` 将 glibc 家族排除出包（只保留 `libsqlite3.so.0`/`libgcc_s.so.1`）；板端解包直接执行成功，`ldd` 显示 glibc 来自 `/lib/aarch64-linux-gnu`（§1.10） | `claw deploy verify --bundle-dir <包目录>` 期望 PASS；包内无 `lib/claw/libc.so.6` |
| D16 `deploy verify` 安装根 | **已修复（2026-11-30）** | verify 对包内库要求自足、glibc 家族按宿主解析；`claw deploy verify --bundle-dir /opt/fsq-claw` 返回 PASS/rc=0（file-count=30），见 §1.10 | `sudo /opt/fsq-claw/bin/claw deploy verify --bundle-dir /opt/fsq-claw` 期望 rc=0 |

canonical 安装根 MANIFEST 已重建为 31 行（30 个 payload 文件 + `FILE-COUNT.txt` 自身），`FILE-COUNT=30`，`sha256sum --check --strict` 通过（`deploy-canonical-facts.md:42`）；它与官方包清单语义不同，旧 7 条清单不一致不再作为当前状态。此外 D2/D3/D4/D5/D6/D8 仍开放（静默 clamp、负预算 fail-open、未知键/无范围、config set 默认值、`/healthz` 404、数据根布局），本次部署未修复；清单见 `board-deploy-facts-20261129.txt:53-56`。

### 1.9 回滚（canonical 38ceb4c）

canonical 全量部署后的正式回滚见 §1.5.3：用 `/root/backups/opt-fsq-claw-20261129T145912Z.tgz` 恢复旧 `/opt/fsq-claw` 整目录，用 `/root/backups/systemd-claw-20261129T145912Z.tgz` 恢复旧 unit+drop-in，`systemctl daemon-reload` 后启动 `claw-host.service`/`claw-gateway.service`；数据根 `/var/lib/claw-agent-v5` 保留。下面命令只用于回退持久化前的 `/tmp` 手动进程：

```bash
sudo pkill -f '/tmp/claw-777c4bf/bin/claw serve'
sudo pkill -f '/tmp/claw-777c4bf/bin/claw-gateway'
sudo systemctl start claw-host.service claw-gateway.service   # 旧二进制 + 原数据目录
```

canonical 部署只覆盖 `/opt/fsq-claw` 与 systemd drop-in，数据根 `/var/lib/claw-agent-v5` 保留；`/var/lib/claw-agent-v4` 是持久化前实验根；回滚时都保留现场。持久化前实机矩阵结束后曾把 `claw-host`/`claw-gateway`/`robotd` 三个旧 unit 恢复（`board-final-verify.txt:5-9` 记录 active/activating/active，8080 未授权 401 正常）；`/tmp` 是 tmpfs，重启会清空 `/tmp/claw-777c4bf`（11:30Z 已发生一次），不依赖它。第 2 节记录的是 11-26 的迁移/回滚历史，不替代本轮操作。

### 1.10 2026-11-30 优化批次（D1/D15/D16/D18/D19 修复）

本节是当前事实；详细证据与复现见 `TEST-REPORT.md` §18 与 `.sisyphus/evidence/npu-20261130-optimize/`。

**构建/部署事实**

- 基线 HEAD 仍为 `38ceb4c`；修复工作树**未提交**，dirty 树含其他会话文件。
- 新 `bin/claw` 6,597,384 B sha256 `a3bc0245dff656549d74f9f9f282ea944c1c095a303609b0d571ff4ea7fe84a0`；`bin/claw-gateway` 不变 `ff251678…930f98`；新增包内 `lib/claw/libgcc_s.so.1` `42cfc60a…01406`（80,072 B），`libsqlite3.so.0` `4fda8e04…ba069`。
- aarch64 sysroot：`/opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`（**不是** `/opt/fsq-deploy-sdk`，后者是 x86_64 树）；bundle 命令：`bash scripts/deploy/deploy-bundle.sh --bin-dir <bin> --lib-src <lib/claw> --out <空目录> --sysroot /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`（不要传 `--qemu qemu-aarch64`，会破坏 argv0 解析）。
- 新 bundle tgz sha256 `7c1a486e…54ec`（5,138,388 B，含本批次文档）；包内 `shared-libs (lib/claw): libgcc_s.so.1 libsqlite3.so.0`，`host-provided: libc.so.6 libdl.so.2 libm.so.6 libpthread.so.0`。
- `/opt/fsq-claw` 覆盖安装后重生成 `FILE-COUNT=30`、`MANIFEST-sha256.txt` 31 行；`deploy verify --bundle-dir /opt/fsq-claw` **PASS rc=0**；服务重启后 host/gateway/robotd 均 active，`/proc/<pid>/exe` 哈希与新 binary 一致。
- **2026-11-30T01:56+08 板端重启后回灌文档**：最终 bundle 的 `docs/monitor-contract.md`（`03a27cff…a37e`）写入 `/opt/fsq-claw/docs/`（旧副本备份 `/root/backups/monitor-contract-20261130T0155Z.md`），MANIFEST 对应行同步；随后（02:00）把修复后的 `board/health-probe.sh`（`86f061c0…9b87`，D18 默认 socket、D19 stderr 转发）安装到 canonical（旧副本备份 `/root/backups/board-health-probe-20261130T0200Z.sh`）。`sha256sum -c --strict` **31/31 OK**，`FILE-COUNT=30`、MANIFEST 31 行，安装根 verify **PASS rc=0**。docs/脚本变更未重启服务。

**板端复测**

- 参数矩阵 8/8 PASS（含 `probe_storage_ledger`）；20/20 `completed_pending_ack` + ack 200，均值 1.673 s（1.534–1.965 s）；burst 连续提交 200/429/429 + `Retry-After: 1`（单线程不等待完成，非线程并发）。
- `health-probe.sh --json` **7/7 pass、7 行纯 NDJSON、rc=0**；stdout 无横幅、stderr 仅有 `[embedded]` 两条；默认 socket `/run/robotd-agent.sock` 观测成功。原始 `board-health-opt31d.ndjson`/`.stderr` 已取回。
- `test-health-probe.sh` 板端 **36/36 PASS**（含 S5b v3、P1 stderr 保留、P3 空输出）；`test-deploy-bundle.sh` 容器 6/6；`claw-probe-core` 38 + `claw-deploy-core` 63 单测通过。
- probe 负例（板端 01:57 复跑）：v3/v2 pass rc=0；v1/v4/bad JSON/负值/**oversized_limit** threshold rc=1；缺失/空根 unavailable rc=2。原始 `board-probe-neg.txt` 已取回。
- 重启后状态（01:58）：`claw-host`/`claw-gateway`/`robotd` active（pid 584/590），`restart-state` 1/15、2/hour、`permit_pending=false`，ledger version=3。
- 板端 preflight（02:50）：发现 `board_model`（3W DTS model 为 `Radxa ZERO 3`，compatible 为 `radxa,zero3w-aic8800ds2`）、`cgroup.controllers` 整行匹配、1 GiB 档 `MemTotal=973 MiB` 三处误判；已修 `board.env`/`preflight-board.sh`，临时目录复跑 PASS；canonical 待下次回灌。
- 网络（2026-11-30 02:17）：主机 Windows Mobile Hotspot 停止/重开导致一次断连；板端 `aicwf_sdio` 仅 reason 1，26 s 自动恢复；`wifi.powersave=2`/`iw power_save off`、autoconnect-retries=0 已生效；恢复后 canonical health-probe 7/7 pass rc=0（02:42）；`test-health-probe.sh` 36/36、`deploy verify` PASS、MANIFEST 31/31、`real-board-network.sh` PASS、双向 60 s ping 0% loss（02:46–02:48）。02:08 SSH 超时无板端断连记录；详见 `TEST-REPORT.md` §18.7 与 `NETWORKING.md` §9。

**已修复**

- D1/D15/D16/D18/D19：见 `TEST-REPORT.md` §18.4；D18 的默认 socket 现为 `/run/robotd-agent.sock`，`/run/robotd.sock` 是操作员通道，`agent.observe` 返回 `-32601`。

**仍开放**

- D17（观察项）：对已 terminal 的 run 调 cancel 返回 502 `config`，与 `specs/http-api.md` §4.6 文档一致；是否改为 409 属产品语义裁决，未改核心语义。
- D2/D3/D4/D5/D6/D7/D8/D12/D14 保持开放；本批次未触碰 agent 主线。

**回滚**

- 本批次前备份：`/root/backups/opt-fsq-claw-20261130T0105Z.tgz`、`/root/backups/claw-97dc-20261130.bin`、`/root/backups/claw-gateway-ff25-20261130.bin`；恢复旧 `/opt/fsq-claw` 整目录后重启 `claw-host`/`claw-gateway` 即可。数据根 `/var/lib/claw-agent-v5` 不动。

## 2. 历史：2026-11-26 构建（storage ledger v3）

> 历史章节（日期：2026-11-26；保留当时原文事实）。以下二进制大小、迁移输出、回滚结论均针对当时的 11-26 构建，不代表 777c4bf；与第 1 节冲突处已注明“旧结论已按 2026-11-29 证据修正”。

### 2.1 为什么不能直接替换二进制

2026-11-26 构建（`claw` 6,977,480 B，GLIBC ≤ 2.30）启动时要求存储账本 `version == 3`。
板上现有数据目录仍是旧版本，直接启动会在会话持久化初始化阶段失败：

    Error: session persistence initialization failed:
      Configuration error: storage ledger requires the explicit offline format migration

失败是 fail-closed 的：`claw-host` 立即退出，`claw-gateway` 因 `ExecStartPre` 等不到
`/run/claw-agent/runtime.sock` 而超时（124/125），两个单元都不会半启动。
`deploy/radxa-zero3w/tests/full-load/install-binary.sh` 的自动回滚当时记录为有效：
它把旧二进制和 `record.txt` 恢复到 `/var/lib/claw-agent/rollback/<stamp>/` 并重启成功。

### 2.2 迁移前必须停服务

`claw storage-migrate` 要求源运行时已停止并 drain。停止不消耗重启许可：

    sudo systemctl stop claw-gateway.service claw-host.service
    sudo cp -a /var/lib/claw-agent /var/lib/claw-agent-backup-$(date +%Y%m%d-%H%M%S)

### 2.3 源配置必须能被新二进制解析

`claw storage-migrate --source-config` 走 `Config::load`，要求**完整**配置（缺字段直接报错）。
镜像里的 `/opt/fsq-claw/config/config.toml` 有两个问题：

1. `claw serve` 没有 `--config` 参数，配置发现只看 `cwd/config.toml`、`cwd/.claw/config.toml`
   和全局层；该文件从未被 `claw-host` 加载；
2. 它缺少新 schema 的 `[memory] backend`，新二进制拒绝解析：

       TOML parse error at line 23, column 1: missing field `backend`

因此用新二进制自己导出一份完整默认配置，再把三个路径指到现有数据：

    sudo install -d -o claw -g claw -m 700 /tmp/cfgdir
    sudo -u claw env HOME=/tmp/cfgdir sh -c 'cd /tmp/cfgdir && /tmp/claw-new/claw config show' > /tmp/newcfg.toml
    # [memory] path          = "/var/lib/claw-agent/memory.db"
    # [workspace] root       = "/var/lib/claw-agent"
    # [workspace] memory_dir = "/var/lib/claw-agent/memory"

### 2.4 迁移到候选目录

目标目录必须**不存在**，由工具自己创建；`/var/lib` 归 root，因此以 root 执行再改属主：

    sudo env HOME=/tmp/cfgdir sh -c 'cd /var/lib/claw-agent && \
      /tmp/claw-new/claw storage-migrate \
        --source-config /tmp/newcfg-patched.toml \
        --destination /var/lib/claw-agent-v3'
    sudo chown -R claw:claw /var/lib/claw-agent-v3

成功时打印 JSON，当时实测值：

| 字段 | 值 |
|---|---|
| `ledger_version` | 3 |
| `graph_version` | 2 |
| `checkpoint_version` | 5 |
| `recovery_required` | 0 |
| `preimage` | `/var/lib/claw-agent-v3/preimage`（保留原 memory.db、graph-checkpoints.db、ledger） |
| 体积 | 3.0 MiB |

候选目录结构：`candidate.toml`、`migration.json`、`preimage/`、`runtime/`
（`runtime/` 才是新数据根：memory.db、graph-checkpoints.db、ledger、logs、backups）。

**源数据目录不被修改**，迁移只读取源；回滚 = 放弃候选目录。

### 2.5 用候选目录启动新宿主

`candidate.toml` 的 `[workspace] root` 仍指向原目录；复测时复制成
`<candidate>/config.toml` 并把 `root` 改到候选目录，避免新宿主写旧数据：

    sudo install -o claw -g claw -m 600 /tmp/candidate-root.toml /var/lib/claw-agent-v3/config.toml
    sudo install -d -o claw -g claw -m 700 /run/claw-agent      # systemd 停机后 RuntimeDirectory 已清理
    sudo -u claw /tmp/claw-new/claw restart-permit --data-dir /var/lib/claw-agent-v3/runtime
    sudo -u claw sh -c 'cd /var/lib/claw-agent-v3 && setsid nohup /tmp/claw-new/claw serve \
      --socket /run/claw-agent/runtime.sock --principal operator \
      --microduck-socket /run/robotd.sock > host.log 2>&1 < /dev/null &'

#### 2.5.1 重启许可对测试的影响

手动启动同样受重启预算约束。许可未授予时启动直接失败：

    Error: 重启登记失败；请确认旧宿主已停止，并查看 claw restart-state 获取说明
    Caused by: restart budget unavailable: restart permit has not been granted

预算口径为 2 次/15 分钟、4 次/小时（`<data>/control/restart-budget.json`）。
连续复测（换配置、对比实验）很容易在第 3 次启动时被拒，必须先跑
`claw restart-permit --data-dir <data>` 看 `last_15_minutes` 再决定等待窗口。

### 2.6 回滚

    sudo pkill -f '/tmp/claw-new/claw serve'
    sudo pkill -f '/tmp/claw-new/claw-gateway'
    sudo systemctl start claw-host.service claw-gateway.service   # 旧二进制 + 原数据目录

原 `/var/lib/claw-agent` 自始至终未被迁移修改；候选目录可整体删除。

#### 2.6.1 手动启动时网关必须是 claw 用户

`claw-host` 的 socket 是 `srw------- claw:claw`，网关要以同一个用户连接。
用 root 启动 `claw-gateway` 时 HTTP 端点会返回：

    {"code":"unavailable","message":"宿主连接不可用；请检查路径、账号并确认宿主支持控制 socket。"}

这条信息不指向真正的权限原因，容易误判成宿主没起来。systemd 单元里是
`User=claw`，手动复现时要一致：

    sudo -u claw setsid nohup env FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock \
      FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_TOKEN="$TOKEN" \
      FSQ_GATEWAY_LISTEN=0.0.0.0:8080 FSQ_RESOURCE_PROFILE=diagnostic \
      /tmp/claw-new/claw-gateway > /tmp/gw.log 2>&1 < /dev/null &

#### 2.6.2 预算相关的两个配置项

- `[agent] max_tokens`：输出预留，内嵌默认 2048；在 4096 窗口下它与 1947 token 的工具
  schema 相加已超窗，`4096 - 2048 - 256 - 1947 = -155`。当时实测降到 512 后 `microduck health`
  可以完成（1.9 s），但这是绕过策略，不是修复。
- `[agent] context_window = 0`：表示沿用内嵌 profile（4096）。镜像自带的
  `image/templates/config.toml.tmpl` 还把 `max_tokens` 写成 4096，比 2048 更不可行。

> **旧结论已按 2026-11-29 证据修正**：`max_tokens>2048` 会被钳制到 2048，`context_window>4096` 会被钳制到 4096；qemu 的 `1024+2048` 组合还出现 `input_budget_tokens=null` 的 fail-open 缺陷。旧文“降到 512 是唯一可行绕过”只适用于当时 4096 窗口 + 1947 token schema 的特定组合；新构建可在 2048 输出预留下完成 health（约 1.5~1.9 s），不需要 512。

#### 2.6.3 准入并发不是配置项

`max_concurrent_runs` 和 `available_waiting` 只出现在 API 报告里。宿主没有
`--model-socket` 时只接受只读诊断请求，这条路径固定使用
`AdmissionBudget::new(1, 0)`（`crates/claw-runtime/src/facade.rs:1309`，入口
`start_read_only_with_budget` 在 `facade.rs:2433`），所以：

- 4 路并发永远是 1 成功 + 3 × 429 `runtime is busy (runtime_tasks: 1/1)`；
- 把 `max_concurrent_runs` 改成 2，API 会显示 2 和 `available_active=2`，当时实测仍是 1/1；
- 网关侧改 `FSQ_RESOURCE_PROFILE=full` 也不改变宿主侧 1/1；
- `Retry-After: 1` 短于一次真实 run（1.9~4.2 s）。

要真正排队，需要宿主装配 model socket 走普通准入，或修改诊断准入的 waiting 槽位。


> **2026-11-29 补充**：板端 20/20 health+ack 已 PASS（`board-matrix-v4.json:180-621`）；burst 3 仍为 1×200 + 2×429，但 429 已确认带 `Retry-After: 1`（`:622-667`）；ack 后再提交 200（`:668-689`）。`max_concurrent_runs`/`available_waiting` 仍是 API 投影，真正并发需 model socket 常规准入。

#### 2.6.4 停旧宿主前先看重启预算

`claw restart-permit` 限 **2 次/15 分钟、4 次/小时**（`claw restart-state --data-dir <data>`
里的 `last_15_minutes` / `last_hour`）。许可被拒时报：

    Error: 无法申请重启许可；旧宿主必须已退出，且不得超过重启次数上限
    Caused by: restart budget exhausted

此时若已经停掉旧宿主，板子会处于"没有宿主、网关 502"的状态，必须立刻用备份二进制
`systemctl start claw-host claw-gateway` 恢复。**停止与启动不是原子的**：
先确认余量，再决定是否切换版本或改配置。

还有一个更隐蔽的坑：`restart-permit` 只是**先记一次重启用量并把 `permit_pending` 置真**，
真正消费它的是新宿主自己的注册（`crates/claw-runtime/src/restart.rs:400-465`）。
如果新宿主在注册前就崩了（例如 socket 仍被上一个进程占用，报
`bind socket ... Address already in use`），这次许可就**已经被计数、又没有清掉 wait 状态**，
于是接下来 15 分钟内的启动都会被拒（`restart budget exhausted`），
只能等窗口滑过去。实操结论：

- 切换前先 `systemctl stop claw-host claw-gateway` 并 `ss -xl | grep claw-agent` 确认没有监听；
- 不要用 `pkill` + 立刻 `systemctl start` 的方式抢 socket；
- 手动起宿主时，先把 `/run/claw-agent/runtime.sock` 所属实例确认已退出。

## 3. 通用能力型镜像回滚边界（2026-12-12）

当前通用候选 `fsq-test-1gb-camera-20261212-general-r2.img.xz` **未烧录/未启动**；本节只约定烧录到备用 SD 后的回滚边界：

- 不动原 SD、`/opt/fsq-claw`、`/var/lib/claw-agent-v5` 和任何 `restart-budget.json`；备用 SD 失败时换回原 SD 即可，原板状态不经过本镜像。
- 若已写入备用 SD 并首次启动，回滚 = 断电换回原 SD；不要在原 SD 上执行本镜像的 `apply-image`/`pack-image`。
- 若在通用镜像上另做运行时部署（bundle/二进制），沿用 §1.5.3 的 `/root/backups/*.tgz` 备份和 `claw deploy verify`；不要用本镜像的回滚代替运行时回滚。
- 本镜像的 `samba-ad-dc.service` 在能力型 profile 中被显式移除 wants，回滚/重配 Samba 时先确认 `smbd`/`nmbd` 端口占用，不要直接把 AD DC 链接加回。Debian Samba 4.17.12 的 `smbd`/`nmbd` 不发送 systemd `READY=1`，能力型 profile 需保留 `etc/systemd/system/{smbd,nmbd}.service.d/50-activation.conf`（`Type=simple`、`RuntimeDirectory=samba`）；当前 source-fixed `general-r2` artifact 已包含该修复（QEMU state probe 实测 nmbd/smbd active）；旧 general-r2 artifact 早于修复，仅作历史。
- 旧 r1 general 镜像仅作历史追溯；当前候选的 sha256/字节数见 [TEST-REPORT.md §21.16.8](TEST-REPORT.md)，不以文件名猜身份。
