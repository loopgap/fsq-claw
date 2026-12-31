# Current Status

当前发布资格为 **UNVERIFIED**。查看 [主线 CI](https://github.com/loopgap/fsq-claw/actions/workflows/quality.yml?query=branch%3Amain) 时，先核对目标提交。开发分支和 PR 的测试记录只覆盖各自的检出版本。发布候选还需绑定同一提交、锁文件和产物，步骤见[发布与产物](RELEASING.md)。

本文件只描述当前可核对的能力与限制。[运行时架构](CLAW_RUNTIME_ARCHITECTURE.md)定义共享执行路径，[主线任务看板](specs/2026-12-04-mainline-task-board.md)是唯一进度入口，[Microduck TODO](specs/2026-11-19-microduck-runtime-todo.md)保留需求和验收约束，[整合设计](specs/2026-11-22-microduck-integrated-design.md)规定剩余接口、故障验证和部署后升级。

## 证据使用规则

质量报告在 `.sisyphus/evidence/` 中保存；完整日志在 `.tmp/quality/`。先按 `runStartedUtc` 找到目标运行，再核对其 `stage`、`repository.commit`、dirty/clean-state、两份锁文件、实际执行命令和产物摘要。只有同一干净提交的全部 required 门实际通过，才能引用其 `VERIFIED` 结论；partial、跳过或不同构建输入的结果不能替代。

历史验收记录按提交和日期归档，见[验收账本](../.sisyphus/evidence/baseline-20261107/闭环验收账本.md)。测试数量、得分、占用和性能以相应运行的报告为准。

历史索引包括 `3d15e4e` 的 attest11、`39f957a` 的上下文诊断、`8ef03d0` 的 GUI 改动和 `f9b6ee6` 的取消与相机夹具校准。上下文诊断当时引用的验收 JSON 已缺失，核对当前实现需重新取得匹配证据。

本地软件门禁与 CI 产物、分发包、签名、SBOM、原生 GPUI 桌面界面、真实模型、设备 HIL 和长测各有独立要求，具体见[质量门禁](QUALITY_GATES.md)。

## 当前实现

| 范围 | 已接通的行为 | 验收边界 |
| --- | --- | --- |
| 统一运行时 | CLI、TUI、GUI、Linux 宿主及显式技能经 `RuntimeFacade`、原 controller lease、共享 Agent/GraphRunner/checkpoint；请求去重、确认、取消、ACK 和恢复沿原身份处理 | 不确定动作不自动重发；宿主不得自建第二执行循环 |
| Microduck | 健康工具默认只读；Linux opt-in 装配独立 agent socket 和受限运动。原 owner、连接、session、sequence、动作记录与有界续期已接通 | `robotd --fake` 的写入与后续观测不证明真机校准或物理停止；停止 ACK 仍非安全状态确认 |
| 预算与上下文 | 启动固定成本检查、截断结果拒绝、最新 User/pinned/工具组保护、条件压缩保存；原共享预算记录动态分项并持久化 | 数字是保守估算；按 run 目录选择、真实长回答及完整 wire/模型能力仍需验收 |
| 存储与媒体 | SQLite/WAL、尾预约及容量对账、受管 MediaRef、备份校验与恢复核对沿共享存储路径；恢复不以空库替代损坏状态 | 媒体 GC 明确暂缓；真实相机来源、保护/备份交叉崩溃窗口及真实数据迁移仍待验收 |
| 记忆 | 现有 SQLite/FTS5、MemoryRouter 和 ECC；字面查询、候选过滤、来源及预算修复已接通 | 不把词面召回当中文语义检索；事件摘要、时间/设备精确查询及跨会话效果仍开放 |
| GUI 与治理 | GUI 使用后端事件/快照投影，错误、附件、ACK、导航和诊断已有分项验证；核心和原生 GUI 已注册模型/profile 应用方法 | 前端只审批提案；实际应用至 `Applied` 持久化的失败窗口尚未收口，原生窗口证据未收齐 |
| Gateway 控制台 | TypeScript 源码生成 Rust 网关嵌入的静态资源；可按需读取存储与运行诊断，跟踪 SSE，并沿原身份找回、确认和签收请求 | 运行时不需要 Node.js；恢复状态、身份及序号检查仍由后端契约约束，页面结果不代表设备动作已完成 |

上下文诊断先读活跃预算，再读持久记录，查询过程中保留原 prompt 和时间信息。旧记录缺值保持未知。Rust 网关通过 `GET /v1/runs/{run_id}/diagnostics` 提供当前运行诊断；接口和控制台操作见 [Gateway 说明](../services/gateway-rust/README.md)。

统一 Linux 验证镜像由 [docker/verify.Dockerfile](../docker/verify.Dockerfile)构建，固定身份由[镜像门禁](../scripts/verification-image.py)核对。门禁、MuJoCo 和双架构部署 SDK 共用这一入口；检查容器退出即删除，缓存复用已登记的仓库外数据根。Docker 逻辑空间与 Windows VHDX 实际压缩分别验收。

**板端历史记录**

2026-12-11 在 Radxa ZERO 3W 上部署了 22d01d5 候选包：`claw`/`claw-gateway` 来自 `.tmp/deploy-candidate-22d01d5`，`robotd` 来自外部 agent 补丁构建 `d13be2c1…`（patch `5b57379a…`），不能声称整包由本仓库 HEAD 直接编译。canonical `/opt/fsq-claw` 的 `claw deploy verify` PASS，板端 cold boot、5 分钟混合负载（`hello` 返回 503 `unavailable`，因 diagnostic/offline profile 不接受该消息，agent 部分为 PARTIAL；第二次 health-only 复跑因 SSH `Connection reset`、随后 ping/22 不可达（原因未定）未完成）、30 次串行 ACK、参数矩阵和 health 探针已记录在 [deploy/radxa-zero3w/TEST-REPORT.md §19–§20](../deploy/radxa-zero3w/TEST-REPORT.md)。本轮实际使用的板端 `test_fake_socket.py` 与仓库 canonical `integrations/microduck/test_fake_socket.py` 存在 sha256 漂移，不能把该项当作当前仓库脚本的等价验证。该批仍为 **UNVERIFIED**：没有同提交完整门禁和干净树；且短时间多次启停会耗尽 restart permit（2 次/15 分钟、4 次/小时），部署时序必须按 §19.3 的约束执行。

## 剩余收口

各项按 [Microduck TODO](specs/2026-11-19-microduck-runtime-todo.md) 的依赖顺序推进，验收时同时核对原失败用例、静态检查和跨层回归。

1. 原 r42 急停负载的准备阶段与一秒断言、足够容量下的真实并发、普通 Unix model socket 的 FIFO/取消/过期/重放，以及真实饱和后的恢复。
2. 每 run 的工具目录选择、真实长回答和慢生成/断流、相机来源与新鲜观测进入图和模型、413 草稿处理及长线程保留。
3. 补充输入沿原位置/计划/预算续跑；有限任务判据与控制接管不以模型文字或 ACK 宣告成功。
4. 媒体与备份/迁移崩溃窗口、事件记忆及治理应用/重启对账；媒体 GC 继续暂缓，不借清理工作绕过。
5. [包体与性能长期优化](QUALITY_GATES.md#binary-size-budgets)。按相同构建配置和负载跟踪可执行文件大小、冷启动耗时、常驻内存（RSS）和请求延迟 p95。另行验收线程、payload、WAL 与媒体占用、发布包、升级回退及适用的原生证据。
6. 清理可再生产物前，逐项核对消费者、恢复方式和证据保留要求。

真机运动、移除 `--fake`、HIL、8/24 小时长测和真实数据切换继续独立验收。触发阈值首先按实际持有者、写入阶段与恢复能力判断；容量拒绝不能靠削弱功能、丢失证据或自动重发未知动作解决。
