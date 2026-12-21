# 部署监控探测协议（monitor-contract）

适用对象：fsq-claw 部署包（见 `scripts/deploy/deploy-bundle.sh`）与 Radxa Zero 3W 真机运行期（RK3566，aarch64 原生 Debian/Ubuntu，平台依据 docs/specs/2026-11-17-radxa-zero3w-microduck-preconditions.md 第 2 节）。

定位：轻量化多点监控与探测。**无守护进程**——全部探测是短生命周期的一次性脚本进程，跑完即退；按需手动执行，或用系统 cron 定时执行。探测全部只读：不重启进程、不清理文件、不修改配置、不调用任何带副作用的运行时接口。

脚本：`scripts/deploy/preflight.sh`（部署前预检）、`scripts/deploy/health-probe.sh`（多点健康探测）。本文档随部署包复制为 `docs/monitor-contract.md`。

## 1. 统一退出语义

`health-probe.sh` 每个探测点独立判定，语义统一为三态：

| 退出码 | JSON status | 含义 |
| --- | --- | --- |
| 0 | `pass` | 探测对象可达且满足期望/阈值 |
| 1 | `threshold` | 探测对象可达，但期望或阈值未满足 |
| 2 | `unavailable` | 探测对象不存在、无法连接、或本机缺探测所需工具 |

脚本整体退出码取最坏级别：任一探测点为 2 → 整体 2；否则任一为 1 → 整体 1；全部通过 → 整体 0；用法错误 → 64。

`--json` 输出为 NDJSON，每探测点一行，字段恰为四个：`{"probe","status","value","expected"}`。`value` 是本次探测读到的实际值（尺寸、计数、原因说明），`expected` 是期望与阈值口径——两字段都如实输出，供上游（人或其他脚本）裁决，不做二次加工。

`preflight.sh` 的检查点用 `PASS/FAIL` 行式输出，任一 FAIL 整体退出 1；另有 `ADV` 行（advisory，不计入退出码）。

## 2. preflight.sh 检查点（部署机预检，真机 Linux 上执行）

| 检查点 | 命令/对象 | 期望 | 阈值 | 退出语义 |
| --- | --- | --- | --- | --- |
| arch_aarch64 | `uname -m` | 输出恰为 `aarch64` | 无数值阈值 | 非 aarch64 → FAIL |
| cgroup_v2_controllers | `/sys/fs/cgroup/cgroup.controllers` | 文件存在且控制器清单含 `memory` 与 `cpu`（逐词精确匹配，避免 `cpu` 误匹配 `cpuset`） | 无数值阈值 | 文件缺失或控制器缺失 → FAIL |
| disk_free_watermark | `df -Pm <数据分区>` | 空闲容量达标 | ≥512 MiB（环境变量 `PREFLIGHT_MIN_FREE_MIB` 可调） | 低于水位 → FAIL |
| runtime_commands | `command -v bash sha256sum` | 两个命令都可用 | 无数值阈值 | 任一缺失 → FAIL |
| python3（advisory） | `command -v python3` | 提示可用性，不计入退出码 | 无 | 只输出 ADV 行 |

每个检查点独立判定：任一 FAIL 不中断其余检查点，全部跑完统一汇总。本脚本是**通用层**：只做与机型无关的检查，不含任何板卡型号/内存档位/单元路径硬编码。
板卡专属判据放在 `deploy/<board-id>/preflight-board.sh`（首个实现 `deploy/radxa-zero3w/`）：它先调用本脚本、再追加机型判据，沿用同一 `PASS/FAIL/ADV` 与退出语义。机型平台依据见 `deploy/radxa-zero3w/README.md` 与前置条件核对文档第 2 节（RK3566 四核 Cortex-A55，官方镜像含 cgroup v2 内核能力）。

## 3. health-probe.sh 探测点

阈值与环境变量缺省值的出处口径见脚本文件头注释（每个变量一行出处），要点：

- 磁盘水位 512 MiB——与 preflight.sh 同一任务书口径；
- 数据库 128 MiB——仓库 `StorageLimits` 缺省值（crates/claw-api/src/budget.rs:48-49）。WAL 有四条停止线，与运行时 `check_capacity`（crates/claw-runtime/src/storage_budget.rs:480-645）一致，全部"严格大于判超、恰在线上不判"（storage_budget.rs:531/544/563/574 均为 `>`）：单库软线 24 MiB（`wal_per_database_soft_bytes`，budget.rs:52）、单库硬线 32 MiB（`wal_per_database_hard_bytes`，budget.rs:53）、合计软线 32 MiB（`wal_soft_bytes`，budget.rs:50，两库合计越线时正常写入停止）、合计硬线 64 MiB（`wal_soft_bytes + wal_reserve_bytes`，budget.rs:50-51，运行时合成于 storage_budget.rs:489-492）。注意语义差异：运行时达到这些线会**内部停止写入**，探针达到这些线只**外部如实上报**，探针阈值是观察护栏不是处置触发器；
- 版本兼容口径（2026-11-30 修正）：运行时**写出并运行要求** `version=3`（storage_budget.rs:273/:310/:469 对 `!=3` 分别返回 offline migration 或 busy）；解码路径接受 1..=3（:1703 结构检查、:1739 范围检查），其中 2 仅为迁移前只读兼容口径。探针是只读监控，接受 **2 或 3**；此前只接受 2 会把健康运行时误判 `threshold`（D1）。其余版本（1、≥4）仍判 `threshold` 并提示 migration；
- 文件探针的路径由 `claw probe` 解析：未提供 `--data-root` 且 `CLAW_DATA_ROOT` 未设置或为空时，使用标准全局／项目分层配置；记忆库取 `memory.path`，图库取 `<workspace.memory_dir>/graph-checkpoints.db`，台账取 `<workspace.memory_dir>/.claw-storage-ledger.json`。因此缺省记忆库为当前目录的 `memory.db`，图库与台账位于 `memory/`。显式 `--data-root` 优先于非空 `CLAW_DATA_ROOT`，两库按该根派生；`CLAW_MEMORY_DB`、`CLAW_GRAPH_DB` 始终分别覆盖对应数据库。wrapper 保留这些环境变量的原值，仅将显式 CLI 数据根作为旗标传递，不合成配置覆盖。
- shell 探针 `log_tail`、`disk_free` 不加载上述配置，继续使用显式 `--data-root`、非空 `CLAW_DATA_ROOT` 或缺省 `memory`；日志目录由非空 `CLAW_LOGS_DIR` 覆盖，否则为该数据根下的 `logs/`。相对路径均相对脚本调用时的当前目录。

| 探测点 | 命令/对象 | 期望 | 阈值 | 退出语义（0/1/2） |
| --- | --- | --- | --- | --- |
| binary_alive | `claw --version`（claw CLI 声明 --version，src/cli.rs:11） | 退出 0 | 无数值阈值 | 命令不存在→2；退出非 0→1；退出 0→0 |
| gateway_tcp | bash `/dev/tcp` 连接 `CLAW_GATEWAY_ADDR`（缺省 127.0.0.1:8080，services/gateway-rust/README.md:5） | TCP 连接成功 | 连接超时 5s（`CLAW_PROBE_TCP_TIMEOUT_SECS`） | 连接失败/超时→2；地址不可解析→2；成功→0 |
| agent_socket_observe | python3 AF_UNIX 连接 `CLAW_AGENT_SOCKET`（缺省 /run/robotd-agent.sock；`/run/robotd.sock` 是操作员通道，`agent.observe` 返回 -32601；默认值已更新，D18 现场默认环境仍待验），发送 `{"jsonrpc":"2.0","id":1,"method":"agent.observe"}` 往返一次 | 响应 id=1、无 error，result 含 `session`/`observation`/`captured_ms`（协议 integrations/microduck/README.md:22-29） | 往返超时 5s（`CLAW_PROBE_AGENT_TIMEOUT_SECS`） | python3 缺/socket 不存在/连接失败或超时→2；连接建立后不合规（无响应行/响应非 JSON/id≠1/超 65536 字节帧上限/带 error/缺字段）→1；往返完整→0 |
| storage_ledger | `claw probe` 解析 `<数据根>/.claw-storage-ledger.json`（`health-probe.sh` 委托，见 §9） | 可解析、`version` 为 **2 或 3**（当前运行时写 3；2 为迁移前兼容口径）、reserved_bytes 组成项（`reservations` demands、`request_tails` 的 `remaining` 与 `in_flight` tail/demands、`pending_main_growth`）均为非负整数；求和即运行时 `reserved_bytes` 的等价值 | 文件 ≤256 KiB（仓库硬上限，storage_budget.rs:452-454）；reserved_bytes 上限 `CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES`（缺省 0=不限） | 文件缺失/执行体不可得→2；解析失败/版本不在 {2,3}/结构错/超上限→1；全部满足→0 |
| wal_db_sizes | `claw probe` 读取按上述规则解析的 memory db、graph db 及各自 `-wal` sidecar 尺寸 | 文件存在且尺寸对阈值 | db ≤128 MiB（`CLAW_PROBE_MAX_DB_BYTES`）；每个 WAL ≤24 MiB 单库软线（`CLAW_PROBE_WAL_PER_DB_SOFT_BYTES`）且 ≤32 MiB 单库硬线（`CLAW_PROBE_MAX_WAL_BYTES`）；两库合计 ≤32 MiB 合计软线（`CLAW_PROBE_WAL_COMBINED_SOFT_BYTES`）且 ≤64 MiB 合计硬线（`CLAW_PROBE_WAL_COMBINED_HARD_BYTES`） | db 主文件缺失→2；任一线越线→1（`value` 注明越线判据与全部尺寸）；WAL sidecar 缺失属正常按 0 字节计→0 |
| log_tail | 读 `<CLAW_LOGS_DIR>/audit.jsonl` 与最新 `<CLAW_LOGS_DIR>/claw-diagnostic-YYYY-MM-DD.jsonl`，目录缺省为上述 shell 数据根下的 `logs/` | 审计日志存在、尾部可读；python3 可用时尾行为合法 JSON；最新诊断日志尾部可读 | 无数值阈值 | audit.jsonl 缺失→2；空文件/尾行 JSON 损坏/诊断日志不可读→1；通过→0；诊断日志当天尚无如实上报 `diagnostic=none` 不判失败 |
| disk_free | `df -Pm <数据根>` | 空闲容量达标 | ≥512 MiB（`CLAW_PROBE_MIN_FREE_MIB`） | 数据根不存在/df 不可解析→2；低于水位→1；达标→0 |
| runtime_recovery | `GET http://<CLAW_GATEWAY_ADDR>/v1/runtime`（Bearer token 来自 `CLAW_GATEWAY_TOKEN`/`--gateway-token`/`--gateway-token-file`；缺省 token file `/etc/fsq-claw/gateway.env` 可读时读取，不打印） | HTTP 200 且 body `mode != "storage_recovery"`、`reconciliation_required != true`；`storage_recovery`/`reconciliation_required=true` 表示需要人工恢复 | HTTP 超时 5s（`CLAW_PROBE_RUNTIME_TIMEOUT_SECS`） | 401/403/连接失败/非 JSON→2；`storage_recovery` 或 `reconciliation_required=true`→1；正常→0 |

关于 storage_ledger 的事实口径：台账文件本身**不含**顶层 `reserved_bytes` 字段——运行时的 `reserved_bytes` 是计算值：`StorageBudget::status`（crates/claw-runtime/src/storage_budget.rs:250-268）先 `ledger_usage(Usage::default(), &ledger)`（:256）再 `Usage::total()`（:257，6 类合计 :1351-1356）。`ledger_usage`（storage_budget.rs:1515-1547）的求和组成项：`reservations` 全部 `StorageDemand.bytes`（:1518-1521）、`request_tails` 每条 `TailRecord` 的 `remaining.memory_bytes/graph_bytes`（:1523-1524）与 `in_flight` 每个分配的 `tail`（:1525-1532）及 `demands`（:1533-1536）、`pending_main_growth` 全部值（:1542-1545）。台账文件内容为 `{"version":2或3,"layout":...,"reservations":{...},"request_tails":{...},...}`（storage_budget.rs:44-62；`request_tails` 与 `pending_main_growth` 为 serde 缺省空、可缺席），运行时写出并运行要求 `version=3`（storage_budget.rs:273/:310/:469）；解码器接受 1..=3（:1703/:1739），2 仅为迁移前只读兼容；运行时对 `!=3` 要求 exclusive offline migration（:273-277/:310-316），探针按只读格式口径接受 2/3、其余判 `threshold`。探针按同一口径求和，作为"reserved_bytes 有值"的外部等价校验，把总和放进 `value`；`value` 里的 `reservations` 计数按运行时 `ledger_entries`（storage_budget.rs:1474-1486）口径。

`runtime_recovery` 仅在 token 可读或显式指定时自动追加为第八点；无 token 时默认仍保留原七点，不改变既有巡检口径（显式 `--only runtime_recovery` 无 token 时如实判 2）。P0 修复（2026-12-12）：该探针用 loopback fake 覆盖 ok/storage_recovery/401/无 token 四态，板端 live 为 8/8 PASS；实际损坏库的新探针复跑未执行，历史 7/7 仅作旧盲区证据。

覆盖状态（诚实登记）：文件类与 TCP 类探测点（binary_alive 的路径校验、wal_db_sizes、log_tail 的可读性半边、disk_free、storage_ledger 的解析半边）已在宿主 Git Bash 用合成夹具实测（见第 6 节）；`agent_socket_observe` 依赖 Unix socket，宿主 Windows 无 AF_UNIX，只能给骨架——**真机首验前该探测点的连接路径未实测**，属真机骨架探测点。另注意 integrations/microduck/README.md:3/:31 的既有限制：`--fake` 限制移除四前置（独立审查、控制环性能评估、设备 ACL 验证、匹配设备/固件/校准的 HIL）逐项落实之前，agent socket 探针只对 `--fake` 实例有意义。

## 4. 建议节奏

**部署机上脚本的位置来源**：部署包只含二进制、claw 的**非 glibc** NEEDED 共享库（子目录跟随 `bin/claw` 的 `$ORIGIN` 相对 RUNPATH：真实 linux-embedded 产物为 `$ORIGIN/../lib/claw`，故私有 SQLite 落在 `lib/claw/`；由 deploy-bundle.sh 从 bin 目录运行布局或交叉工具链收集，并对包内 claw 做目标架构启动检查后才可出包——启动检查不设 `LD_LIBRARY_PATH`，与上板真实解析路径一致）、配置模板与本文档副本。**glibc 家族（`libc.so.6`/`libm.so.6`/`libpthread.so.0`/`libdl.so.2`/loader）由目标机发行版提供，不进入部署包**（`HOST_PROVIDED_SONAMES`，D15 修复）；目标机 glibc 必须满足对应产物的 GLIBC 符号需求；脚本中的 2.30 是固定提示，不能代替逐产物 ABI 解析或目标机装载验证。包内收集 SQLite、libgcc 等实际需要的非 glibc 共享库。（deploy-bundle.sh 的白名单里没有 scripts/），探测脚本本身**不在包内**——需随部署流程另行从仓库工作树拷贝 `scripts/deploy/preflight.sh` 与 `scripts/deploy/health-probe.sh` 到部署机（建议与部署包同放，下文 cron 示例中的 `./scripts/deploy/health-probe.sh` 即指该拷贝；仓库工作树里的原版是事实源，部署机拷贝升级时以同版本覆盖更新并保持本文档口径一致）。本文档其余各节提到的 `scripts/deploy/...` 命令均指这两个脚本在部署机上的拷贝。

- **按需执行**（最低要求）：部署包组装后（deploy-bundle 通过后对包内 claw 跑 binary_alive）、部署机上架前（preflight）、升级/重启后与人工巡检时（health-probe）。
- **cron 化**（可选）：真机运行期在部署机 crontab 加一行即可，例如每 5 分钟一轮并把 NDJSON 追加到部署侧日志：

  ```
  */5 * * * * cd /opt/fsq-claw && ./scripts/deploy/health-probe.sh --json >> /var/log/fsq-claw-probe.ndjson 2>&1
  ```

  cron 环境变量稀薄，所有参数用绝对路径显式传（`--data-root /opt/fsq-claw/memory` 等），不要依赖登录 shell 的环境变量。
- **明确不做**：不装守护进程、不做常驻探针进程、不做探测结果二次聚合服务。历史探测输出按日期留档即可，探针自身不写运行数据（cron 的输出重定向由部署者管理）。

## 5. 与既有接口的衔接

**resource_probe example 的探针操作**（crates/claw-runtime/examples/resource_probe.rs）：该 example 是 NDJSON 协议的测试探针——每行一个 `{"id","op",...}` 请求（resource_probe.rs:230-233 分发），与本协议相关的 op 有 `resources`（运行时资源快照，:276）、`storage_status`（存储记账状态，:277-289）、`recovery_status`（恢复状态，:290-304）。它需要真实运行时装配，且文件头声明 test-only："Never expose this process or its fault controls as a production service"（resource_probe.rs:1-2）。与本协议的分工：health-probe.sh 是**无侵入的外部观察**（不要求运行时在线，读文件、连端口），resource_probe 是**进程内观测**（必须先装配运行时，能看到记账与恢复的内部状态）；真机验收阶段（前置文档第 8 节三阶段）需要看运行时内部状态时用 resource_probe，日常巡检用 health-probe.sh，二者互补不互替。

**robotd-timing.patch 的 45Hz 控制环健康门**（integrations/microduck/README.md:35-50）：诊断构建设置 `MICRODUCK_TIMING=1` 后记录控制循环计划周期耗时，超过 20 ms 单独计数，分析用 `analyze_timing.py`；"控制循环 45 Hz 健康门槛不变"（README.md:50）。本协议不重复实现该门槛：health-probe.sh 不做控制环计时（普通二进制不含探针，README.md:35），实机阶段按 README.md:39-48 的流程在诊断构建上采样并分析，45 Hz 采样报告是前置文档第 8 节实机验收阶段一的判据之一。探针与 timing 探针的分工：health-probe.sh 报"进程与端口活着"，timing 探针报"控制环周期达标率"。

**agent.observe 观测接口**（integrations/microduck/README.md:24）：`agent_socket_observe` 探测点就是该接口的最小只读使用——每个连接保留自己的最新观测，其他连接的读取不会使其失效，因此周期性探针连接不会干扰 Agent 控制连接的观测时效。探针只调用 `agent.observe`，不调用 `agent.acquire`/`agent.move`/`agent.stop`——探测协议不取得租约、不发动作，控制面与观测面严格分离。

## 6. 纪律：探测失败不自动处置，只如实上报

本协议的失败处理只有一条路：**如实输出（人读行或 NDJSON），退出码给出三态判定，其余交给部署裁决者**。具体约束：

- 探针不重启进程、不清理文件、不改配置、不重试外部副作用操作。这条与仓库架构不变量同源：可能产生外部副作用的操作必须先有 durable checkpoint 再执行；能力未接通时返回明确的 Unavailable，禁止固定成功或合成结果。
- "不可用"（2）与"未过阈值"（1）严格分开上报，不做归并——前者说明探测对象触不到（服务没起、路径不对、工具缺失），后者说明触到了但状态不对（尺寸超限、响应缺字段）。裁决动作完全不同，探针无权替裁决者做这个区分的反向合并。
- 探针自身尽量只读；唯一的写动作是 cron 场景下部署者自己配置的输出重定向。探针失败（例如 python3 缺失）时如实降级并写明原因，不伪造"通过"。
- 上游消费方（人工或自动裁决脚本）拿到的每一行都带 `value` 与 `expected`，可复核。探针不做告警抑制、不做失败计数、不做自动恢复——那是裁决层的职责，且按仓库纪律需要人工审批面。

## 7. 本轮证据（2026-11-18，宿主 Git Bash 实测）

- 语法自检：`bash -n scripts/deploy/preflight.sh`、`bash -n scripts/deploy/health-probe.sh`、`bash -n scripts/deploy/deploy-bundle.sh` 逐个执行，全过（退出 0，无输出）；四文件均无 CRLF 字节。
- preflight.sh 宿主实测：4 个检查点独立判定——arch_aarch64 FAIL（x86_64）、cgroup_v2_controllers FAIL（文件不存在）、disk_free_watermark PASS、runtime_commands PASS、python3 ADV，整体退出 1。验证了"每检查点独立判定、互不短路"。
- health-probe.sh 宿主实测（合成夹具：.tmp/deploy-probe-selfcheck-20261118-014848/data-root，含 version=2 的合成台账、两个数据库与一个 WAL sidecar、合法尾行审计日志）：7 个探测点一次全跑——storage_ledger（reserved_bytes=107000 demands=3，即 100000+5000+2000 求和）、wal_db_sizes（WAL sidecar 缺失按 0B 计）、log_tail、disk_free、binary_alive（夹具假 claw）为 pass；gateway_tcp 与 agent_socket_observe 如实 unavailable；整体退出 2。`--json` 模式 7 行 NDJSON 逐行经 python 解析校验，字段恰为四个且枚举合法。
- **runtime_recovery 回归（2026-12-12）**：`scripts/deploy/test-health-probe.sh` **95 通过 / 0 失败**（`CLAW_PROBE_BIN=deploy/radxa-zero3w/tests/host/qemu-claw.sh`）；板端 `tests/board-runtime-recovery.sh` 四态 `RUNTIME_RECOVERY_PROBE_PASS`，live `board-health-8probe.log` 8/8 PASS。
- 负例实测（.tmp/deploy-probe-selfcheck-20261118-014932-neg）：--version 退出 3 的假 claw → binary_alive=threshold(1)；审计尾行坏 JSON → log_tail=threshold(1) 且诊断日志如实上报 none；`CLAW_PROBE_MAX_WAL_BYTES=1` → wal_db_sizes=threshold(1)；`CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES=1` → storage_ledger=threshold(1)（RESERVED_EXCEED 100000 > 1）；未知探测点 → 退出 64。
- deploy-bundle.sh 宿主实测（夹具假二进制）：组装 PASS、FILE-COUNT=4、MANIFEST-sha256.txt 生成且 `sha256sum --check --strict` 复验全 OK、MANIFEST 不列自身；显式 `--robotd` 时 bin/ 三文件收录、FILE-COUNT=5、MANIFEST 6 条复验 OK；非空输出目录拒绝覆盖退出 1（LAW 8）；--repo-root 指向不存在目录时报配置模板缺失退出 1。
- fail-closed 复查的**通过路径**已随上述组装执行；**命中负例未实测**——白名单式收集使包内只会出现固定文件名，本轮没有自然触发场景，该防线属防御未来布局改动的冗余校验，如实登记。
- 未实测项：真机 Linux 上 aarch64/cgroup v2 判定路径；agent_socket_observe 的 socket 连接路径（真机骨架）；45Hz timing 探针真机采样（属前置文档第 8 节实机验收范围）。
- 探测期间发现并修复一处实现问题：--json 模式下人读标题/汇总行曾混入 NDJSON 流，修复后 JSON 模式输出纯 NDJSON（修复前后的解析校验均见上）。

## 8. 评审修正登记（2026-11-18 第二轮）

三项评审修正，修正后全部重验：

1. **agent_socket_observe 退出码与三态定义对齐**（修正前：响应非 JSON / id≠1 走 python `except Exception` 统一退出 5，bash 兜底判 2——把"服务坏了"误报成"不可达"）。修正后按连接层划分：无法建立连接/连接超时 → 2（不可用）；连接建立后的任何不合规（无响应行、响应非 JSON、id≠1、超 65536 字节帧上限、I/O 故障、带 error、缺字段）→ 1（未过阈值）。第 3 节表格退出语义列同步更新，脚本 expected 文案补齐"响应 id=1、无 error"。验证：两段内嵌 python 经 `py_compile` 语法编译通过；连接路径本身宿主无 AF_UNIX **未实测运行**，此为代码级修正，真机首验时以本节口径复核。
2. **NDJSON 控制字符转义缺口**（评审员实测复现：假 claw 在 --version 输出 ANSI 转义（ESC 0x1B）时，`--json` 输出被下游 `json.loads` 报 Invalid control character）。修正：json_string 在既有转义之上增加 `sed 's/[[:cntrl:]]/ /g'`，其余 C0 控制字符与 DEL 一律压成空格（中文等多字节字符不受影响）。验证：新建含 ESC 输出的假 claw 夹具（.tmp/deploy-probe-selfcheck-esc-*/bin-fixture/claw-esc）复跑 `--only binary_alive --json`，`json.loads` 解析通过，ESC 已成空格。
3. **随包文档的脚本位置来源**：部署包白名单不含 scripts/（deploy-bundle.sh 实测包清单确认），第 4 节原 cron 示例按包内容配置会找不到脚本。修正：第 4 节开头新增"部署机上脚本的位置来源"段——preflight.sh 与 health-probe.sh 不在包内，需随部署流程从仓库工作树另行拷贝到部署机（建议与部署包同放），文档各节 `scripts/deploy/...` 命令均指部署机上的这份拷贝，升级时以同版本覆盖并保持本文档口径一致。
4. 修正后回归（全部重跑）：bash -n 三脚本全过；7 探测点 `--json` 7 行 NDJSON 逐行解析合法、整体退出 2；四组 threshold 负例均 1、未知探测点 64；preflight 宿主退出 1（独立判定不变）；deploy-bundle 非空输出目录拒绝退出 1（LAW 8 不变）。

## 9. 探针停止线口径修正（2026-11-18 第三轮）

两项已受控夹具复现的误判修正，复现夹具随修复保留为 `scripts/deploy/test-health-probe.sh` 回归用例；第 3 节表格与脚本文件头的阈值口径已同步更新：

1. **storage_ledger 漏算请求预留**（修正前：探针只累加台账 `reservations` 的 demand——受控夹具台账含 1 MiB 请求尾（`request_tails.trace-1.remaining.memory_bytes=1048576`）、阈值 512 KiB 时输出 `reserved_bytes=0` 并通过，实测退出 0）。修正：求和口径对齐运行时 `ledger_usage`（crates/claw-runtime/src/storage_budget.rs:1515-1547）——补齐 `request_tails` 的 `remaining`（:1523-1524）与 `in_flight` 的 `tail`/`demands`（:1525-1536）、`pending_main_growth`（:1542-1545）；`value` 同时给出按运行时 `ledger_entries`（:1474-1486）口径的 `reservations` 计数。复现夹具修复后实测退出 1（`RESERVED_EXCEED 1048576 > 524288`）。
2. **wal_db_sizes 漏两库合计限制**（修正前：逐文件比 32 MiB——两 WAL 各 20 MiB（合计 40 MiB，越合计软线 32 MiB）仍通过，实测退出 0；且旧文件头把该 32 MiB 误注出处为合计线 `wal_soft_bytes`，其数值实际对应单库硬线 `wal_per_database_hard_bytes`，两条线缺省同为 32 MiB 属巧合）。修正：探针按运行时 `check_capacity`（crates/claw-runtime/src/storage_budget.rs:480-645）检查四条停止线——单库软线/单库硬线/合计软线/合计硬线（= `wal_soft_bytes + wal_reserve_bytes`，budget.rs:50-51，运行时合成于 storage_budget.rs:489-492），全部严格大于判超。复现夹具修复后实测退出 1（`两库合计41943040B>合计软线33554432`）。
3. **回归用例落成** `scripts/deploy/test-health-probe.sh`：受控夹具（合成台账与 truncate 稀疏 WAL 文件）+ 逐断言运行 `health-probe.sh --json --only <探测点>` 断言退出码与 `value` 内容，共 26 断言——台账口径含全组成项合计（1055076，五组成项逐一列出处）与结构错负例；WAL 四条线全部覆盖临界值（恰在线上=通过、恰超 1 字节=失败），另含探测点自身 unavailable 语义两例。宿主 Git Bash 实测 26 通过/0 失败，套件退出 0。
4. 自证：`bash -n` 两脚本退出 0；shellcheck 0.10.0 `--severity=warning` 对两脚本实跑零发现（退出 0）；两文件无 CRLF 字节。修复前误判复现与修复后 fail-closed 的前后对照在 `.tmp/probe-fix-baseline/`（临时过程夹具，不长期保留；长期回归以 `scripts/deploy/test-health-probe.sh` 为准）。

## 9. 2026-11-30 更新：probe 版本兼容、NDJSON 纯度与 bundle/verify 语义

- **D1（probe 台账版本）已修复**：`crates/claw-probe-core/src/ledger.rs` 接受 `version` 2 或 3（错误文案同步为 `LEDGER_VERSION <n>（运行时要求 version=2 或 3）`）。板端复测：v3 实根 `pass`；v2 合成台账 `pass`；v1/v4 `threshold` rc=1；坏 JSON `threshold`；负 `pending_main_growth` `threshold`；缺失台账 `unavailable` rc=2；`CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES=1` 时 `RESERVED_EXCEED` rc=1。证据：`.sisyphus/evidence/npu-20261130-optimize/`。
- **NDJSON 纯度（D19）**：`health-probe.sh` 委托 `claw probe` 时不再把 stderr 启动横幅（`[embedded] tokio worker threads limited to 2`）并入 stdout/探测值；stdout 严格逐行 JSON，横幅转发到 stderr。`binary_alive.value` 取 stdout，不再把横幅当版本。板端实测 7 行 NDJSON、7/7 `pass`、rc=0；回归用例 P1/P2 见 `scripts/deploy/test-health-probe.sh`。
- **D15（部署包携带 glibc）实现已更新**：`claw-deploy-core` 的 `HOST_PROVIDED_SONAMES` 把 glibc 家族从包内 NEEDED 收集与 `deploy verify` 解析中排除；包内按实际依赖保留 SQLite、libgcc 等非 glibc 库。汇总中的 `host-provided (glibc family, target ABI >= 2.30)` 是固定文案，不是逐产物 ABI 检测。本节未提供绑定同源产物的原生 `ldd` 回执；具体 GLIBC 符号需求、目标机库来源和装载兼容继续验收。
- **D18（health-probe 默认 agent socket）代码默认值已更新**：`health-probe.sh` 默认 `CLAW_AGENT_SOCKET` 改为 `/run/robotd-agent.sock`；`/run/robotd.sock` 是操作员通道，`agent.observe` 会返回 `-32601 unknown method`。仍可用 `CLAW_AGENT_SOCKET` 环境变量或 `--agent-socket` 覆盖。现场默认环境仍须绑定具体命令、环境变量、产物和原始响应，不能仅凭代码默认值关闭 D18。
- **D16（安装根不可 verify）已修复**：`deploy verify` 现在对包目录与板端安装根使用同一 NEEDED 语义（包内库必须自足、glibc 家族按宿主解析），不再要求安装根携带 glibc。板端 `/opt/fsq-claw` 复验 `deploy-verify: PASS`、rc=0。
