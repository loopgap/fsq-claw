# 保护停车 attestation 设计 proposal（device 身份绑定 / paired-backend 信任 / Known 完成回归 / snapshot 分离核实）

- 任务 ID：ATT-1（lane D，docs-only，§8.3 设计批）
- 基线：HEAD `9a2c42739c1eedddef0d7b5b467ed66e139e3bd2`，branch `codex/workspace-closure-20261127`
- 日期：2026-12-22
- 状态：待 §8.3 人工审批；本批零源码改动，唯一写入文件即本文档
- 事实源：spec §13.9 / §13.10 / §13.12 T6；`.sisyphus/evidence/cleanup-20261222/cl4/disposition.md`；`contracts.md` lane D 九字段契约

## 1. 背景与问题

### 1.1 现状链路（行号均按 HEAD 9a2c427 实读）

- 能力握手：`crates/claw-device-bridge/src/robot.rs` `negotiate_capabilities`（:1094-1154）通过 V2 交换取回 `RobotDeviceCapabilities`（:48-70），其中 `device_id`（:53）、`session_id`（:57）均由对端上报；`protocol_mode()`（:798-804）投影协商结果。
- runtime 装配：`crates/claw-runtime/src/robot.rs` `RobotBrain::connect`（:127-197）在 :163-172 以 `false` 实参调用 `RobotController::with_host_verified_backend(...)`；握手后仅校验 `supports_protocol` / `supports_guarded`（:186-194），未做配置身份与远端身份的绑定，无独立物理/行为 attestation。
- 工具完成性判定：`crates/claw-tools/src/robot.rs` `recovery_capabilities_for`（:353-370）——`stop`/`emergency_stop` 仅在 `protocol_mode()==V2` 且 `safe_stop_ack_proves_completion()` 时才报 `ExecutionFinished`（:357-362），否则落 `Unknown`（:363）。该标志在 `with_host_verified_backend`（bridge:747-761）构造时按三条件 AND（:754-756），当前恒为 false（:731）。
- 内核完成性条件：`crates/claw-runtime/src/graph.rs` 两处 `completion_known`（:2119-2128、:2649-2657）要求 completion 不为 `Unknown` 且 `recovery_snapshot_matches` 为真；potentially-effectful 且 `!completion_known` 即 `Interrupted(UncertainSideEffect)`。
- dispatcher 映射：`crates/claw-runtime/src/services.rs` `dispatch_robot_protective_stop`（:1256-1357）把 `Interrupted` 映射为 recovery-required `Shutdown`（:1322-1326）；`Completed`/`Recovered` 输出仍复核 `safe_state_confirmed` 与 `ack_stage`（:1343-1352）。无自动重发。

### 1.2 为什么 host-verified=false 是内核正确的保守行为

- V2 能力握手本质是**远端声明**：对端上报的能力、`device_id`、`session_id` 均可被伪造方任意声明；把它当作 host 核验，等于掏空 `with_host_verified_backend` 的文档契约（bridge:740-745：host 必须检查真实后端，不得信声明、预置响应或远端主张；SafeState ACK 不是物理测量，:743）。
- 现状链路下「Stop + SafeState ACK → 完成不可证 → Uncertain → recovery-required → 不自动重试」是 fail-closed 的正确姿态（cl4 disposition 裁决 8；spec T6）。host-verified=false 是**特性缺口，不是 bug**；翻标志凑绿属安全姿态放宽，本 proposal 不做。

### 1.3 本 proposal 要回答的三个问题

1. host 如何**独立核验**后端真实性，而不是采信远端声明/预置响应/远端主张。
2. 信任机制健全后，「保护停车 Known 完成」成功回归如何落地；落地前保守链必须保持。
3. `recovery_snapshot_matches` 与完成证据链的分离核实：静态 snapshot 比对与停车返回的 SafeState ACK 各证明什么、不证明什么。

## 2. 威胁模型与第一性原理

### 2.1 对手面

- 未授权/伪造后端冒充配对设备；重放旧握手或旧 ACK；声明冒充（自报配对身份/能力）；ACK 伪造；传输层中间人（现 V2 为 TCP JSON，无加密通道，见 §7.2）。

### 2.2 第一性原理（不可放宽）

1. **远端声明 ≠ 独立核验**。对端上报的身份与能力不构成 host 对后端真实性的证据；核验必须基于 host 侧持有、对端无法伪造的依据。
2. **不得掏空标志契约**。`safe_stop_ack_proves_completion` 的置真前提是 host 独立核验成立；把握手回显、静态声明或 ACK 当核验，等同放宽安全姿态。
3. **内核 Uncertain 边界不可绕过**。dispatcher 不得在内核 Uncertain 边界之外承认完成；完成性只走既有 `completion_known` 条件（graph.rs:2119-2128、:2649-2657）。
4. **缺省 fail-closed**：无信任锚、无配对凭据、核验失败 → 回到保守链，不降级成功、不静默升级为 trusted。
5. **证据层级不可越级**（`crates/claw-api/src/tool.rs` `ToolCompletionEvidence` :191-199）：`Unknown` < `ExecutionFinished` < `PhysicalTargetObserved`。SafeState ACK 当前最多支撑「设备已应答」，不构成物理目标观测。

## 3. 候选方案对比与推荐

### 3.1 候选方案

| 方案 | 机制 | 权衡 | 结论 |
|---|---|---|---|
| A 静态配对声明 | 配置期望 `device_id`，connect 比对远端 `capabilities.device_id` | `device_id` 由对端上报，伪造方可任意声明；比对仍是声明对声明，不构成独立核验。实现成本最低，但信任强度不足 | 只能作诊断性提示，**任何层级都不得作为置真依据** |
| B 本机持久化 trust store + 带外配对 + challenge-response 证明持有（推荐目标） | host 本地 trust store 持久化信任锚（设备公钥或预共享密钥指纹）；enrollment 带外完成；连接核验时 host 发随机 nonce 挑战，设备用配对凭据签名/HMAC，host 比对 trust store；nonce/session 绑定抗重放 | 证明持有配对凭据，声明本身不可伪造；代价：信任锚存储、握手协议扩展、enrollment 流程；密钥/机密管理归部署侧；传输层限制见 §7.2 | 目标设计，按 §11 分阶段；落地并经 §8.3 批准前维持 C |
| C 仅文档化、保持保守链 | 零新 prod 语义；host-verified 保持 false；Known 完成不落地；记录缺口与约束 | 无新风险；beta 内若判定 B 不做即走此路径；过渡期兜底 | 现状兜底，默认保持 |
| D 物理带外观测 / 人工 HIL 核验 | 操作员或真机验收门确认物理目标状态 | 非自动化软件 attestation；归真机/HIL 验收门（spec T8） | 与软件信任链互补，不替代 |

### 3.2 推荐

B 为目标设计，分阶段实施；B 落地并经 §8.3 批准前维持 C。A 不得作为置真依据；D 与软件 attestation 互补。

### 3.3 待用户裁决（新 prod 语义，未决前不实施）

- **R1** 信任锚类型：公钥对 vs 预共享对称密钥。
- **R2** trust store 持久化位置/格式/备份恢复与机密归属。
- **R3** enrollment 流程与身份变更：是否沿用 `robot_id`「重启生效、不可热改」口径（config.rs:833-835、:2190-2191）。
- **R4** 核验失败策略：拒绝连接 vs 降级保守链（建议缺省降级保守链并显式告警）。
- **R5** 是否引入新密码学依赖；任何锁变更须有独立依赖变更依据。

## 4. 推荐方案改动范围（设计提案，本批不实施）

本节逐项列文件、函数、现行行号与改动性质；全部属后续实施批，须新 proposal fingerprint 经 §8.3 审批。**本批（ATT-1）不改任何源码、脚本、spec、锁文件与既有 proposal。**

### 4.1 配置层

- `crates/claw-config/src/config.rs` `RobotConfig`（:829-882；现仅 :835 `robot_id`，无 trust/attestation/paired 字段，全 crate 检索无 attestation/trust_store/paired_backend 概念）。
  - 拟新增：可选配对策略字段（信任锚引用、attestation 模式）；serde default = 无配对/不核验；未知或显式非法变体 fail-closed，沿用 `assurance_mode` 反序列化口径。
  - 性质：新配置字段 + serde 默认 + 校验；不改既有字段语义。

### 4.2 协议 / bridge 层

- `crates/claw-device-bridge/src/robot.rs`
  - `RobotDeviceCapabilities`（:48-70）：`device_id`（:53）/`session_id`（:57）为对端上报；核验不得依赖其自报身份。
  - `negotiate_capabilities`（:1094-1154）：拟在握手后增加身份核验分支（challenge-response 验证），产出 attestation verdict；不把握手回显当核验。
  - `with_host_verified_backend`（:747-761）/ `safe_stop_ack_proves_completion`（:771-773）：verdict 健全后才允许把核验结论接入构造参数；文档契约措辞不动。
  - 性质：握手扩展 + verdict 派生；完成性判定接入点保持现状。

### 4.3 runtime 装配层

- `crates/claw-runtime/src/robot.rs` `RobotBrain::connect`（:127-197）
  - 现状：:163-172 以 `false` 调构造函数；:176-194 仅能力校验。
  - 拟：绑定配置期望身份与远端出示凭据；核验通过后由装配层把 verified 结论传入构造；核验失败保持 `false`。
  - 性质：装配接线；不新建组件、不自建 controller/registry（遵守架构不变量：CLI/TUI/GUI 经 facade 进入，宿主不自建核心组件）。

### 4.4 完成性判定层（未来接入，条件性）

- `crates/claw-tools/src/robot.rs` `recovery_capabilities_for`（:353-370）
  - 现状：置真条件 = V2 && `safe_stop_ack_proves_completion()`（:357-362），否则 `Unknown`（:363）。
  - 拟：仅在 attestation verdict 健全 + 配对核验通过后扩展该置真路径；completion 映射仍走内核既有条件。
  - 性质：条件性判定接入；本批不改。
- 内核 `graph.rs` completion_known（:2119-2128、:2649-2657）与 `execution.rs::recovery_snapshot_matches`（:1696-1707）：**不改**，仅作观察锚点。

### 4.5 dispatcher / checkpoint（语义不变）

- `services.rs` `dispatch_robot_protective_stop`（:1256-1357）：owner 装配 :1295-1300；`Interrupted`→recovery Shutdown :1322-1326；SafeState 输出复核 :1343-1352。语义不改；不提案任何绕过 Uncertain 的映射。
- `checkpoint.rs` Independent WAL 归属（:248-311、:3542-3551、:3658-3666）：保持先 durable 后副作用、预算校验、四字段身份；不动。

### 4.6 不在本 proposal 实施清单

- 不改：源码、scripts、Cargo.lock、spec、既有 proposal、用户 WIP 5 文件（根 `Cargo.toml`、`scripts/check-microduck-linux.sh`、`docs/CLAW_RUNTIME_ARCHITECTURE.md`、`docs/DEV.md`、`integrations/microduck/tests/test_build_cache.py`）。
- 不翻 host-verified 标志；不新增 dispatcher 旁路；不把 ACK/握手声称为核验。
- 信任锚模块/文件位置待 R2 裁决；若最终改动超出 §4.1–4.4 清单，须重新 §8.3 审批。

## 5. 配套测试与回归清单

### 5.1 既有保守链回归（必须保持绿，不得改断言凑绿）

- R1' 断连保守链：durable 派发 → Stop 一次 → SafeState ACK → 完成不可证 → Uncertain → recovery-required；无重发（cl4 disposition 三.1）。
- R2' 陈旧遥测看门狗保守链（三.2）。
- R4 身份空 fail-closed：无 snapshot/身份上下文在派发前拒绝（三.4）。

### 5.2 无 attestation 时的 fail-closed 契约

- 缺省配置：`stop`/`emergency_stop` completion = `Unknown`；action 落 `Uncertain`；dispatcher 映射 recovery-required；无自动重试。
- 伪造声明：远端自报配对 `device_id` 不置真；身份空/未知配置变体反序列化拒绝。
- 伪造 ACK：无配对凭据的 SafeState 伪造不得被判完成；`safe_state_confirmed` 复核口径保持（services.rs:1343-1352）。

### 5.3 未来 Known 完成成功回归（B 落地后，独立回归批）

- 配对核验通过 + challenge-response 成功 + SafeState ACK + snapshot match → `ExecutionFinished`/`Committed`，终端持久化成功。
- 丢 ACK / 核验失败 / snapshot 漂移：保持 `Uncertain`，recovery-required，不重试。
- 重放挑战：旧 nonce/旧 session 的挑战被拒。

### 5.4 snapshot 分离核实测试

- 证 `recovery_snapshot_matches` 只比对注册表派生 profile（`tool_resources` 相等、`recovery_capabilities_for(arguments)` 整结构相等、`safety_action` 相等，execution.rs:1702-1706），不读取 ACK 或物理结果。
- 注入 profile 漂移 / resource 变更 / 工具未注册 → `match=false`；一致夹具 → `match=true`，且该结果不绑定 ACK 语义。

### 5.5 配置契约

- 旧配置缺省反序列化不报错但保持未核验；显式未知 attestation 字段拒绝；身份变更不可热改（沿用 `robot_id` 口径）。

## 6. 兼容 / 迁移 / 配置默认

- 旧配置：无新字段时缺省 = 无配对、不核验，保守链不变；serde default 不得静默升级为 trusted。
- 迁移：显式配对须经 enrollment + §8.3 审批；不提供「声明即信任」的过渡开关。
- 新旧版本并存：缺省路径与旧配置兼容；信任锚/密钥不进仓库，不产生锁文件以外的新资产。

## 7. 风险与未决

### 7.1 `recovery_snapshot_matches` 分离核实（关键未决）

- 现状：`recovery_snapshot_matches`（execution.rs:1696-1707）为静态快照比对——注册表存在、`tool_resources` 与 `snapshot.physical_resource` 相等、`recovery_capabilities_for(arguments)` 与 `snapshot.capabilities` 整结构相等、`safety_action` 相等。它**不**核验 SafeState ACK，也**不**观测物理目标。
- 即便未来 completion 置真，`match=true` 仍可能不满足完成条件的情形：
  1. dispatch 后工具 profile/能力在注册表侧变化（`capabilities` 整结构不等，含 completion 字段）；
  2. `physical_resource` 重配；
  3. snapshot 捕获的 capabilities 与当前派生不一致；
  4. 工具从注册表消失。
- 实验确认方法：夹具分别注入上述四类漂移，断言 `match=false`；再用一致夹具断言 `match=true`，且断言该判定不引用 ACK 输出；恢复路径（graph.rs:2119-2128、:2649-2657）行为不回归。
- 分离结论：snapshot 匹配是「上下文一致性」证据，不是「副作用已完成」证据；完成证据链须独立来自核验后的后端应答 + 物理观测闭环。

### 7.2 传输层与物理观测限制

- 现 V2 为 TCP JSON 明文（`TcpDevice`）；challenge-response 在此通道暴露，存在 MITM/重放窗口；是否需要签名/TLS 通道另裁（R5）。
- SafeState ACK 不是物理测量（bridge:743）；`PhysicalTargetObserved` 证据需遥测/传感器闭环，另立专项。
- 信任锚机密归属、备份恢复、轮换策略未决（R2）。
- 若 B 在 beta 内不采纳：Known 完成回归保持不落地，保守链维持到真机/HIL 证据齐备。

## 8. Proposal fingerprint

### 8.1 指纹组成与口径

- **文档正文 SHA-256**：本文 §1–§7（指纹节及其后不计入正文哈希）。规范化：UTF-8、CRLF→LF、去除末尾换行后对字节求 SHA-256。
- **范围清单 manifest SHA-256**：§4 确定的后续实施批拟触达文件清单（sorted 相对路径，每行一个，UTF-8/LF 结尾）的 SHA-256。本 manifest 仅描述未来范围；本批 ATT-1 不修改其中任何文件。
- 复算口径与 `docs/proposals/2026-12-22-p0-evidence-binding.md` §8 一致；超出清单的改动须重新 §8.3 审批。

### 8.2 登记值

| 项 | SHA-256 |
|---|---|
| 文档正文 SHA-256（body，§1–§7） | `f80ac70509372b61b7bd412dcd902f48aff9720ca2807e2818916d82a487f381` |
| 范围清单 manifest SHA-256 | `f73e42ddbd39217209a9d4bd4e98f687cfeb07d5ee747cdcae7b0b89d16b9f57` |
| 最终文件 SHA-256（含本指纹节，仅证据报告登记） | 见 `.sisyphus/evidence/attestation-design/report.md` |

### 8.3 范围清单（manifest）

```
crates/claw-config/src/config.rs
crates/claw-device-bridge/src/robot.rs
crates/claw-runtime/src/robot.rs
crates/claw-tools/src/robot.rs
```

观察锚点（不在 manifest，语义不改）：`crates/claw-runtime/src/graph.rs`、`crates/claw-runtime/src/execution.rs`、`crates/claw-runtime/src/services.rs`、`crates/claw-runtime/src/checkpoint.rs`。

复算方法（可复现）：

- body：取本文件 `## 8.` 标题之前的全部字节，CRLF→LF，去除末尾换行，UTF-8 编码后 SHA-256。
- manifest：清单按 Unicode 序排序，每行以 LF 结尾，UTF-8 编码后 SHA-256。
- 复算脚本与日志：`.sisyphus/evidence/attestation-design/`。

## 9. 有效期

- 本审批 fingerprint 有效期至**下一次全量门收口完成**，或自审批日起 **30 天**（以先到者为准）。
- 有效期内若 §4 范围文件集、信任锚方案（R1/R2）或锁/pin 基线变更，本 fingerprint 自动失效，须重新出 proposal 审批。
- 过期后未实施部分回到待审批状态；已完成并通过契约测试的批次不追溯。

## 10. 回滚

1. 本批为 docs-only：回滚即删除本 proposal 文件，无源码/脚本/锁改动可还原。
2. 后续实施批按独立 commit 落地；回滚用 `git revert <实施 commit>`（不使用 `reset --hard` / `checkout --`），恢复旧保守链路径。
3. 回滚不得夹带用户 WIP 5 文件；回滚前后记录锁文件 SHA-256 与证据位置。

## 11. 分阶段

- **阶段 0 设计裁决（本批 ATT-1，docs-only）**：本 proposal 经 §8.3 人工审批方向（候选/推荐/范围/待裁决项 R1–R5）。不产生任何 prod 改动。
- **阶段 1 实施批（attestation 机制）**：trust store + 握手 challenge-response + 配置字段；须新 proposal（fingerprint + 精确范围 + 有效期 + 回滚）经 §8.3 审批；不翻既有 Uncertain 判定，不绕过内核边界。
- **阶段 2 回归批（Known 完成 + 分离核实）**：配对核验通过后的成功回归、重放拒绝、snapshot 分离核实测试；待阶段 1 落地 + 真机/HIL 证据。
- 每阶段独立 §8.3 审批；阶段之间保持现状保守链。
