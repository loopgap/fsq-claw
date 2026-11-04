# Historical documentation archive

本目录保存已经过期但仍有审计、设计或迁移价值的文档。它们不能作为当前实现、当前质量分数或当前安全保证的依据。

归档材料的日期由所在子目录名给出（`2026-08-02/`、`2026-08-03/`、`2026-08-06/`）；本索引**不承诺**每个归档文件正文都带日期行或 `historical` 标记。实际上只有两个子目录带逐目录 README（`2026-08-06/agent-plans/README.md`、`2026-08-02/generated/README.md`），另有少数清单文件（`2026-08-03/CLEANUP_MANIFEST.md`、`2026-08-02/workspace-inventory.md`）在正文提到 historical；`2026-08-03/specs/` 下的日期规格文件既无标记也无逐目录索引。判断某份归档材料是否过期，依据是它所在的日期子目录和本索引，而不是文件内的标记。

归档文件的时态也不能当作事实来源：位于本目录的历史文件可能仍使用现在时描述能力边界（例如 `2026-08-02/FEATURE_MATRIX.md`），其技术内容是否仍准确必须逐项对照当前 `Cargo.toml` 或源码核实。

当前事实只允许来自：

- `../STATUS.md`
- `../DEV.md`
- `../CLAW_RUNTIME_ARCHITECTURE.md`
- `../QUALITY_GATES.md`
- `../../SECURITY.md`

`../UI_UX_SCORECARD.md` 是当前治理门禁要求的 GUI 评分规范，仍属于活动文档，不是本目录的 historical 材料；它本身也不能替代完整质量证据或发布资格判断。

2026-08-02 收口批次已将历史架构草案、审计、checkpoint、质量和评审报告移动到
`2026-08-02/` 子目录，原文保持不变：`ARCHITECTURE_REDESIGN.md`、
`code_review_report.md`、`documentation_validation_report.md`、`quality_report.md`、
`skill_check_report.md`，以及 `BASELINE_*`、`CHECKPOINT*`、`FEATURE_MATRIX.md`、
`PLATFORM_RISK.md`、`SECURITY_RISK.md`、`WORKSPACE_AUDIT.md`。其中所有指标和“完成”
结论均为 historical，不覆盖当前状态或当前门禁。

Tauri `gen/schemas/` 文件同样属于 historical/generated。当前构建配置和源码不消费
这些文件，且当前 Tauri CLI 没有可用的 schema 生成命令；它们被移入
`2026-08-02/generated/tauri-schemas/` 保存原始内容，活动树通过精确 ignore 规则避免
把不可再生的编辑器元数据误当作运行时契约。

2026-08-03 清理批次将根目录 `quality-report.md` 移入
`2026-08-03/quality-report.md`，并将日期命名的旧 inventory 规范化为
`2026-08-02/workspace-inventory.md`。清理基线、状态、锁文件 hash 和后续处置记录见
`2026-08-03/CLEANUP_MANIFEST.md` 与 `2026-08-03/cleanup-inventory.csv`。

同一批次将无活动引用、会直接修改源码且不属于统一门禁的
`scripts/fix_format.sh` 移入 `2026-08-03/legacy-scripts/`。跨平台 AST、复杂度、
压力测试和覆盖率工具仍保留在 `scripts/`，因为它们提供不同的手工检查能力；它们不
属于 required gate，除非被质量脚本显式调用。

同一批次还将未被当前代码、CI、测试或活动文档引用的日期规格移动到
`2026-08-03/specs/`，保留原文并标记为 historical；当前架构和 UI 规范以活动文档为准。

2026-08-06 清理批次将无活动消费者的 `.sisyphus/drafts/` 与
`.sisyphus/plans/` 迁入 `2026-08-06/agent-plans/`。该目录的
[`README.md`](2026-08-06/agent-plans/README.md) 是其唯一索引和 historical
分类说明；这些计划不能替代当前的架构、状态或质量门禁。
