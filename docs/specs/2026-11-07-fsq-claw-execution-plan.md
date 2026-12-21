# fsq-claw 全架构收口与长程验收完整工程设计

> 状态（2026-12-19）：历史执行计划（已执行完毕，保留为验收依据与历史记录）。当前事实以 [STATUS.md](../STATUS.md) 与 [CLAW_RUNTIME_ARCHITECTURE.md](../CLAW_RUNTIME_ARCHITECTURE.md) 为准。

> 主控执行文档。落盘于 2026-11-08（内容为用户 2026-11-07 批准的执行计划原文要点 + 当前执行状态标注）。
> 关联：`docs/specs/2026-11-05-rust-backend-python-validation.md`（主规格，含「统一负载与恢复口径（2026-11-07）」）。

## 一、全局基线与已冻结的核心参数

### 1. 代码与环境基线

* 主分支基线：`844592549460cbf3801ba79d23ea61ec5ac6993c`（83 修改 / 6 删除 / 47 未跟踪）。
* `Cargo.lock` SHA-256：`1e02344108241979d1b6485967574ed7d4e5f6343477aa65af34d02d4c6947c7`。
* 测试记分板（2026-11-08 凌晨状态）：
  * 主库 643/643；Memory 171/171；回执 41/41；
  * storage_budget **40/40**（6 个共享尾部测试夹具钉 `wal_reserve_bytes: 8 MiB`）；
  * checkpoint_space 2/2（known_gap 反写待做）；
  * runtime_services **21/24**（剩 3 个 Elapsed）；execution_recovery_contract **15/17**（剩 2 个 cancel 竞争）。

### 2. 已落地的 C+A' 预算核心参数（禁止偏离）

| 维度 | 设定 | 机制 |
|---|---|---|
| 单库 WAL 线 | 软 24 MiB / 硬 32 MiB | 24 MiB 拦截普通写入；24-32 MiB 为共享收尾余量 |
| 共享尾部上限（A'） | min(32 MiB, wal_reserve) | 生产默认 32 MiB；测试夹具钉 8 MiB |
| 请求初始尾部 | 256 KiB/库 | 替代原 2 MiB/库；运行期 top_up 按需补足；单事务上限仍 2 MiB |
| 终态余量收缩（C） | 64 KiB ACK 保留额 | 钩子于 `persist_managed_runtime_event` 成功返回处 |
| 主库增长承诺（C） | 按实测核销 | `realize_main_growth` 按 checkpoint 后主库真实增量核销 |
| 探针预算 | 常驻 ≤64 KiB / 限时 ≤256 KiB | 热路径零堆分配/JSON/阻塞；环形缓冲 4096×64B 最长 60 秒 |

## 二、阶段二收口（当前执行位）

### 1. 三个 Elapsed（runtime_services）
1. `serializes_concurrent_confirmation_resume`（1299 行：approved continuation Elapsed）— **当前诊断点**：resume 入口对已结算启动游标的回执等待短路。
2. `reconstructs_waiting_and_committed_runs_after_restart`（1637）
3. `old_backups_and_interrupted_restore_block_duplicate_effects`（2463）— 备份协调锁与事件回执循环等待检查

诊断路径：
- resume/reconstruct 入口检查持久账本——若该 request_id 的启动游标已在上一周期结算，不得再次等待启动回执通道。
- Waiting 状态（WaitingConfirmation）必须完成当次回执结算并释放活跃写入锁，让出执行槽；收缩钩子只在真终态（CompletedPendingAck/Completed/Failed/Cancelled）触发（已实现 ✓，复核 Waiting 不误触）。
- old_backups：确认成套备份跨库只读快照不阻塞 event_worker 结算回执。

### 2. 两个 cancel 竞争（execution_recovery_contract）
- "could not queue cancellation event: task was cancelled"：托管事件通道必须保持开启至所有在途终态事件与迟到结果落盘并触发终态收缩后才关闭。
- 通道已关时降级为同步托管补偿结算（对齐 `managed_event_closed_send_retains_committed_work_until_receipt` 语义）。
- 复核 `process.rs` store_memory 门控：两个记忆测试已随托管绑定修复转绿 ✓（保持绿）。

### 3. known_gap 反写 + ECC 竞态
1. `checkpoint_space_tests.rs`：`known_gap_...` 重命名为 `checkpoint_main_growth_commitment_persists_after_receipt_settlement`，断言改为"结算后承诺占预算拦截超额写入；checkpoint + realize 后按实测释放"。红绿验证。
2. ECC：50 次循环 `escalated_ecc_cycle`，退出许可稳定 4/4。

### 4. 宿主机清理 + 全绿门禁 + 两笔提交
- 清理已做 ✓（572 MB）；gate-run 已固化 `scripts/win-gate-run.cmd` ✓。
- 全门禁 100% 绿 → Commit 1（源码+网关切换+Cargo.lock+6 个 Go 删除）、Commit 2（规格+archive+DEV.md+脚本+证据清单）——**提交前需用户授权**。

## 三、阶段三：Linux 容器（冻结 HEAD 后）
容器 `ffc33f22ab23...`；/tmp 768 MiB（空闲 ~141 MiB，16 MiB 止损）。单次 `--no-run` 编译 + 名称过滤复用。
- 实验一：storage/checkpoint/backup Linux 闭环 + 小配额回收 + 慢订阅 + 备份反例 + SIGKILL 恢复。
- 实验二：官方 API 47 FakeIo（robotd 0.18.4 复用）+ 四合一满载紧急停止。
- 实验三：ARM64 release ≤ 5 MiB + QEMU 五步（--version → 静态探针 → 动态探针 → 私有 SQLite FTS/JSON → 完整宿主）。
- 修订（2026-11-12，裁决 diag-exp3-r1）：实验三大小上限由 5 MiB 改为 8 MiB（8,388,608 字节），口径不变（strip 后 ELF）。上行 5 MiB 为历史值，从未被任何真实构建满足：2026-11-04 参考构建即 6,180,136 字节（`.tmp/microduck-linux-resources/build.log` 第 557-558 行，sha256 f49fae6b…，`build.sh` 第 23 行自检在 `set -e` 下失败；其后 formal 构建因 `.cargo-build-lock` Permission denied 未完成）；2026-11-12 冻结 HEAD 实测 7,795,080 字节（`.tmp/stage3-evidence/exp3-red-5mib-20261112/`），超限增量归因于 8445925..HEAD 已提交且门禁全绿的 90 个 .rs 文件（+59,696 行，口径：`git diff --stat 8445925..HEAD -- '*.rs' ':(exclude)**/tests/**'`，2026-11-13 于 HEAD df34be7 实测；session/facade/checkpoint/storage_budget/backup/sqlite_vfs/voice 等）与冻结依赖升级（sqlx =0.9.0、libsqlite3-sys =0.37.0，bundled sqlite3.c 源 +301,426 字节；Cargo.lock 冻结哈希 1e023441…）。8 MiB 是软件膨胀回归闸（当前余量 593,528 字节 ≈ 7.1%），不是板端容量声明；Face Board 实际存储预算未验证——若板端实测预算更小，二进制瘦身为 D 类硬件验证后的独立工作项。实验三第五步（完整宿主链路）另经裁决 diag-exp3-r1 记 BLOCKED 收口：tools/embodied/smoke_gateway.py 第一阶段"无 robotd 在线跑模型"与 1f7d742 加固后的宿主服务组核验（src/host.rs:881-886）互斥，属工具契约回归（A 类实施队列已登记）；容器在线模式供应（cgroup 有界内存组、swap 禁用）与 FSQ_RESOURCE_PROFILE=full 贯通列为 D 类独立工作包；方案 C（放宽 src/host.rs 在线门）明确拒绝。
- 实验四：四工况摸底 + 三类单位成本表 + 探针正反序配对（RSS ≤1 MiB、CPU ≤1%、p99 ≤5%）+ 600 独立到达请求（接纳 ≥570、100% 完成、p594 达标）。

## 四、阶段四：长程挂机
- 1 小时双实例（256 MiB cgroup，15/30/45 分钟注入）。
- 24 小时单轨（第 8 小时切片；6 类故障 ×3 + 第 20 小时四合一组合）。
- 放行：重启 ≤ 每小时上限；19 次故障预算内收口；首尾稳态无单调增长。

## 五、交付包
`.sisyphus/evidence/`：身份清单（HEAD/SHA-256/ELF Build ID）、全部门禁与实验日志、单位成本与配对报告、长测时序与 19 次故障对账、`VERIFIED_SOFTWARE` / `UNVERIFIED_HARDWARE` 状态声明。

## 一票否决线
双重领取；终态被迟到事件重开；自动换身份重发未知副作用；结算后 checkpoint 突破 32 MiB；紧急停止被普通队列/模型/日志/信号量队首阻塞；测试中途人工干预或改代码。
