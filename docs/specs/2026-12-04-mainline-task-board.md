# 主线任务看板入口

主线状态由 [唯一任务登记](../../.sisyphus/evidence/mainline-20261130-session/space-management-r3/board.json) 管理。[CURRENT](../../.sisyphus/evidence/mainline-20261130-session/CURRENT.md) 链接当前批次的自动生成看板和逐项 required 回执。

运行 `scripts/mainline-workflow.py status` 查看当前 HEAD、登记批次、源码快照与同步状态。新批次通过 `register` 创建，登记规格从冻结原门禁验证后复制；所有执行结果从 `NotRun` 开始。`run` 产生实际回执，`sync` 自动核验并同步登记、看板和 CURRENT。

每个批次的动态视图保存在该批次证据目录，源码目录只保留本入口。旧批次结果按其 HEAD 与输入快照保留为历史，不能计入新批次通过数。局部通过不代表完整验收；只有同一提交、稳定输入、干净工作树、全部 required 与适用原生及人工证据齐全时，才能标记 `VERIFIED`。

提交前先明确剩余源码、配置和测试的归属，并复用现有定向检查；板卡专属内容归入 `deploy/<board-id>/`，通用部署实现留在 `scripts/deploy/`，生成物和本地依赖遵循各目录的受管规则。
