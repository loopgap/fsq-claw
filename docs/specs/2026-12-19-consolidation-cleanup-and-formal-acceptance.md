# 仓库收口、清理与形式化验收规范（2026-12-19）

**状态**：生效中。本文件是 2026-12-19 起主线收口、清理与验收的唯一依据；与更早的 dated spec 冲突时以本文件为准。
**基线**：`8a2888d`（`codex/workspace-closure-20261127`）之上的共享工作树；`deploy/radxa-zero3w` 与 gateway 由并行线持有，默认只读。
**关联**：`docs/specs/2026-12-17-runtime-architecture-and-formal-verification.md`（运行时评审与模型）、`docs/CLAW_RUNTIME_ARCHITECTURE.md`（当前架构唯一事实源）、`docs/STATUS.md`（当前状态）。

## 1. 为什么要这份规范

当前仓库已实现的内容质量高（facade/controller/kernel/graph 分层、5 个 TLA+ 模型、2,728 个 Rust 测试），但“收口、清理、验收”三件事没有闭环：

1. **账实分离**：HEAD 之后 190 个 tracked 文件改动（+17.4k/−3.3k，2026-12-19 01:15 统计）、74 个 untracked 文件、231 条 dirty；主线登记 revision 97 为 `0/81 NotRun`、`sourceMatches=false`；root-hygiene 自身上限全部超限（target 15.7 GiB/7 GiB，.tmp 4.1 GiB/1.5 GiB，evidence 392.5 MiB/256 MiB）。
2. **迁移未完成**：GPUI 仍是 opt-in，parity 与“切默认、退 Tauri/React/Node”没有排期；CI 判定迁往 `quality-ci.py --enforce-verified` 后旧入口与缓存兼容层仍在。
3. **冗余与臃肿**：81 个 required 门平铺；门禁配套 Python 约 29k 行；docs 58 个 md/约 16k 行，同一字段事实在 4 处各写一份并已漂移（`deploy/radxa-zero3w/specs/config-parameters.md` 仍写 `(restart-required)` 后缀）；`facade.rs` 生产 8.7k 行、`session.rs` 6.1k 行；4 套展示面并存。
4. **形式化边界未对齐**：5 模型 5/5 通过，但 `SnapshotActivation` 未覆盖 R2 的延迟补丁路径；模型→Rust 映射缺具体测试名；主文件替换后的目录同步窗口未做故障注入与建模。

## 2. 目标与验收定义

- **G1 收口**：R2/R3 运行时配置激活合同全部落地并通过定向验证（延迟补丁、write epoch 冲突检测、`changed_fields` 契约、文档回写、TLA 扩展）。
- **G2 清理**：每个“未完成迁移 / 冗余 / 臃肿”条目有唯一处置结论（保留 / 合并 / 删除 / 延后 + 依据）。删除必须通过 AGENTS §3 三问（精确路径、生成来源与恢复方式、是否仍被构建/CI/文档引用）并写入 evidence。
- **G3 验收**：本地可执行的 required 子集通过；`check-formal-models.py` 5/5 通过并带报告哈希；随后登记主线 revision 98。
- **G4 形式化**：核心模型（`SnapshotActivation`、`RequestLifecycle`、`ActionRecovery`、`AdmissionSafety`、`ActivationDiagnostics`）的 mapping 表补齐 Rust 边界 + 测试名 + 未覆盖项；`SnapshotActivation` 覆盖 Defer/Restart。

## 3. 原则

- **P1 不重写、不加抽象**：只做收口、删除、对齐、验证；不新增第二内核、通用插件接口或跨前端状态框架。
- **P2 单一事实源**：现状事实只写在 `CLAW_RUNTIME_ARCHITECTURE.md` 与 `STATUS.md`；dated spec 只记“快照+日期+状态行（snapshot / partly superseded / implemented）”。
- **P3 不触碰并行线**：`deploy/radxa-zero3w`、gateway 新功能仅只读引用；其清理项只登记，交给 owner 或用户裁决。
- **P4 删除可恢复**：删除前记录备份/恢复命令；可再生缓存与不可再生的证据分开处理。
- **P5 验证与证据同批**：命令、退出码、日志 SHA-256、TLC 报告哈希写入 `.sisyphus/evidence/<batch>/`；数字由脚本产生，不手写。

## 4. 工作包与批次

每个批次遵守“每个文件组只有一个写入者”。不可并行的批次串行执行；只读审计可与写入批次并行。

### C0 冻结与基线（已落地：本文件）
新规范生效；后续每个批次在 `.sisyphus/evidence/` 登记范围、命令、结果与残留风险。

### C1 R3 运行时配置激活合同收口（已实施）
范围（写文件）：`crates/claw-runtime/src/controller.rs`、`crates/claw-api/src/runtime.rs`、`crates/claw-runtime/tests/runtime_services.rs`、`docs/CLAW_RUNTIME_ARCHITECTURE.md`、`docs/specs/2026-12-17-runtime-architecture-and-formal-verification.md`、`formal/*`。

- `patch_requires_restart` 作为“需重启字段”的单一事实源（`agent.max_concurrent_runs`、`runtime.max_outstanding_runs`）。
- `RuntimeController` 增加 `write_epoch`：`prepare` 记录 `base_epoch`；`activate` 校验 generation 与 epoch；每次成功激活（含延迟保存）递增 epoch。修复“同 base 并发延迟补丁绕过冲突检测”。
- `changed_fields` 改为纯字段路径（去掉 `(restart-required)` 后缀）；整包相位由 `restart_required` / `active_for_new_requests` 表达，并写入 API 文档。
- 文档回写 `docs/specs/2026-12-17-...`（带日期的 supersede 说明）与 `CLAW_RUNTIME_ARCHITECTURE.md §2.1`（epoch、workspace 守卫、retention 说明）。
- 测试：新增 `deferred_activation_conflicts_with_candidate_prepared_before_it`；更新 `changed_fields_is_sparse_and_stable` 等断言。
- 验证：`cargo fmt --all -- --check`、`cargo test --locked -p claw-runtime --lib controller::tests`、`cargo test --locked -p claw-runtime --test runtime_services restart_required_limits_take_effect_after_runtime_reassembly -- --exact`。

### C2 形式化验收（与 C1 同批）
- `formal/SnapshotActivation.tla` / `.cfg`：新增 `deferredConfig`、`Defer(c)`、`Restart`、不变量 `DeferredConfigMatchesCandidate`；`TypeOK` 扩展。
- 运行 `python -B scripts/check-formal-models.py`，记录 5/5 结果、每模型 state 数与报告 SHA-256。
- `docs/specs/2026-12-17-...` mapping 表补 Rust 边界与测试名；`formal/README.md` 说明 Defer/Restart。
- 未覆盖并明示：write epoch 并发细化、主文件替换后的目录同步窗口（保留为 C4 的故障注入项）。

### C3 文档收敛（待执行）
- `docs/` 仅保留 4 份主文档（`CLAW_RUNTIME_ARCHITECTURE.md`、`STATUS.md`、`QUALITY_GATES.md`、`DEV.md`）；dated spec 顶行加状态行；`deploy/radxa-zero3w/specs/config-parameters.md` 等复制字段表改为引用主文档（需 deploy owner 或用户确认）。
- 候选删除清单须逐项给出引用检索结果。

### C4 门禁收敛与故障注入（待决策/执行）
- 81 个 required 门**不删检查项**，按契约族合并为约 12 个判定门（runtime-contracts、storage、gui、hygiene、python、workspace、…），子项保留 id 供追溯；本地 `quality-check.py --stage` 与 CI 同源。
- `Config::atomic_save_with_backup` 主文件替换后目录同步失败的故障注入与 disk/内存/重启三态契约（spec 2026-12-17 item 1 后半）；之后才扩模型。

### C5 迁移收口与盘账（待执行）
- GPUI：按 `docs/specs/2026-12-13-gpui-migration.md` 的 parity 清单给“余项 → 切默认 → 退 Tauri/React/Node”的退场条件表；未切默认前不改默认入口。
- CI：`quality-ci.py` 为唯一判定源；旧入口标 deprecated 并列出退场条件。
- 磁盘账（只审计不擅删）：`target/`（无可再生外的 owner marker）、`.tmp/`（>100 MiB 清单与分类）、`.sisyphus/evidence/`（392.5 MiB 中约 228 MiB 为部署线产物）。处置需用户/owner 确认。
- 之后登记主线 revision 98 并运行可本地执行的 required 子集。

## 5. 明确不做

- 不重写 runtime；不新增抽象层/第二内核/通用插件接口；不做行为不变的重命名。
- 不修改 deploy/radxa-zero3w 与 gateway 线的产物；不删除未核对的 checkpoint/SQLite/backup。
- 不把 TLC 结果当 refinement 证明；不扩大模型抽象状态而不对应真实竞态或崩溃窗口。

## 6. 用户裁决记录（2026-12-19）

用户在 2026-12-19 回复“授权，合并，全迁移gpui，可以阶段commit。还有尽量核心功能做原生，减少或者不要补丁”，逐项落为：

- **D1 已授权（清理白名单）**：`session.rs` 已隔离（见 evidence）；旧版脚本入口、evidence 中超预算的部署线产物、`target/` 缓存按白名单逐项清理，每项先记录引用检索与恢复方式。`deploy/radxa-zero3w` 与 gateway 产物仍由并行线持有，不在本批直删范围。
- **D2 已批准（门禁合并）**：81 个 required 门不删检查项，按契约族合并为约 12 个判定门；子项保留 id 供追溯；本地 `quality-check.py --stage` 与 CI 同源。
- **D3 已批准（GPUI 全迁移并切默认）**：按 `docs/specs/2026-12-13-gpui-migration.md` parity 清单逐切片移植，全部通过后切默认、退 Tauri/WebView/React/npm；未完成前不改默认入口。
- **D4 已授权（阶段 commit）**：每个已验证批次单独提交；提交前只按路径 stage，不混入并行线文件；提交说明不使用未满足门禁的 `VERIFIED` 表述。
- **实施约束（用户原话）**：核心功能做原生（Rust/GPUI，直连 `RuntimeFacade`/facade 投影），减少或不要补丁式变通；不新增第二事实源。

## 7. 批次进度（滚动更新）

| 批次 | 状态（2026-12-19） | 说明 |
| --- | --- | --- |
| C0 规范 | 已落地 | 本文件 |
| C1 R3 运行时合同 | 已实施，待提交 | 见 §4 C1；`cargo test --locked -p claw-runtime` 849 lib 通过（其余集成测试见日志） |
| C2 形式化 | 已通过 | TLC 5/5（`.tmp/formal-models/2026-12-19-r3/report.json`） |
| C3 文档收敛 | 待执行 | |
| C4 门禁合并与故障注入 | 已授权，待执行 | D2 |
| C5 GPUI 全迁移 | 进行中 | 第一切片：原生“清空历史记录 / 归档会话”（`Command::ClearHistory`、`Command::ArchiveThread`，二次确认面板） |
| C6 清理与纪念/登记 | 进行中 | 根 `session.rs` 已隔离；revision 98 尚未登记 |