# 主线任务看板入口

主线状态由 [唯一任务登记](../../.sisyphus/evidence/mainline-20261130-session/space-management-r3/board.json) 管理。[CURRENT](../../.sisyphus/evidence/mainline-20261130-session/CURRENT.md) 链接当前批次的自动生成看板和逐项 required 回执。

运行 `scripts/mainline-workflow.py status` 查看当前 HEAD、登记批次、源码快照与同步状态。新批次通过 `register` 创建，登记规格从冻结原门禁验证后复制；所有执行结果从 `NotRun` 开始。`run` 产生实际回执，`sync` 自动核验并同步登记、看板和 CURRENT。

每个批次的动态视图保存在该批次证据目录，源码目录只保留本入口。旧批次结果按其 HEAD 与输入快照保留为历史，不能计入新批次通过数。局部通过不代表完整验收；只有同一提交、稳定输入、干净工作树、全部 required 与适用原生及人工证据齐全时，才能标记 `VERIFIED`。

提交前先明确剩余源码、配置和测试的归属，并复用现有定向检查；板卡专属内容归入 `deploy/<board-id>/`，通用部署实现留在 `scripts/deploy/`，生成物和本地依赖遵循各目录的受管规则。

## 2验收要使用独立子代理
026-12-11 主线收口计划（历史记录）

本批次基线为 `f85e6d9800d63b2649ed31e129fe8e4697071964`。工作区中 `deploy/radxa-zero3w/` 与 `docs/STATUS.md` 的改动属于部署线，主线收口不得编辑、回滚或纳入提交。

现有登记仍绑定更早的 HEAD，且状态为 `needsSync=true`、`registrationRequired=true`；不能把旧批次的 `NotRun` 或局部回执归并到本批。主线代码收口后，必须用当前 HEAD、当前源码/锁文件哈希和保留部署线 dirty 快照重新 `register` 新批次，再执行 `sync`。

当前首个实现切片是 CI 证据汇总迁移：继续复用 `scripts/quality-ci.py`，把 `quality.yml` 中的审计证据完整性、作业结果归类、schema-3 `summary.json`/`summary.md`、Actions 输出和最终 `VERIFIED` 强制判断迁入同一 Python 入口。迁移必须保持 `release-candidate.yml` 与 `promote-release-candidate.py` 消费的字段、状态优先级、artifact 名称和 always-upload 行为；不得新增并列 verdict 框架或恢复 PowerShell 编排。

执行顺序固定为：

1. 先冻结当前 Bash/jq 输入到输出的字段映射，补有效、缺失/跳过、门禁失败、证据篡改和审计不可用的 Python 回归。
2. 由唯一写入者更新 `quality-ci.py`、`.github/workflows/quality.yml` 和 `tools/embodied/tests/test_quality_ci.py`；部署线文件保持只读边界。
3. 定向运行 Python unittest、`actionlint` 与 `git diff --check`，再审查 schema-3 下游兼容性。真实 GitHub Actions、完整 required 门禁、Windows 原生资格和 Radxa HIL 仍需各自证据，不能由本地回归代替。
4. 再收敛 workflow 里已有 Python 实现可承接的残留判定：Python 固定版本检查、Node pin 调用、npm audit 失败传播、cargo-audit 非通过退出。保留 setup、矩阵、构建、缓存和 artifact 上传等 Actions 编排。
5. 独立审查 binary-size jobs 尚存的 Bash 判定，按风险分批决定是否迁入 `quality-ci.py`；Rust/ELF/PE/feature-tree 现有约束保持原样，未迁移前不宣称 CI 完全由 Python 负责判定。
6. 每一切片执行定向测试、`actionlint` 和 diff 检查；之后基于当前 dirty 快照注册新主线批次并同步看板。只有主线文件完成审阅、证据目录登记了命令/退出码/哈希/残留风险，并再次确认提交范围后，才整理主线 commit；不自动提交部署线改动。

可证伪条件：同一输入下 Python 与冻结的原判定在任一状态、字段或退出码不一致；schema-3 消费者拒绝生成物；或 workflow 仍在 Python 入口之外执行业务 verdict。出现任一条件时保持 `UNVERIFIED`，回到对应根因处理，不用局部通过覆盖全局状态。

## 2026-12-11 主线登记补充（历史记录）

该日工作区 HEAD 为 `f85e6d9800d63b2649ed31e129fe8e4697071964`。当时的旧登记绑定其他 HEAD 与输入快照，不能直接 `sync`；在运行任何 required gate 前，必须先按当时输入重新 `register` 一个唯一的新证据批次。

本次主线允许收口的文件范围为 `.github/workflows/quality.yml`、`scripts/quality-ci.py`、`tools/embodied/tests/test_quality_ci.py` 和本看板文件。`deploy/radxa-zero3w/**` 与 `docs/STATUS.md` 的现有改动继续归属部署线，排除在本次主线收口与提交范围之外。

重新登记后按定向验证顺序推进：先验证 Python 回归、workflow 语法与本看板 diff，再核对 schema-3 下游兼容性，最后才进入 required gate。当前批次仍未形成可发布或 `VERIFIED` 结论；真实 Actions、完整 required 门禁、Windows 原生资格与 Radxa HIL 仍须各自产生同一候选的证据。

## 2026-12-12 主线收口核对

收口前主线基线为 `ab38ffaee4418d3083df7c19e11cf7e6d62bf63e`（`fix: remove retired mainline revision suffixes`）。本批仅做主线证据标签清理：现行 Windows 主机回执统一标为 `Windows host`；历史 `pwsh`/`.ps1` 字符串继续保留在冻结元数据回放与兼容校验中，不作为执行入口。

在本批登记前，旧生成登记曾绑定 `34f0545d1f74f66d10ae14e7b7eb17bd70fede63`，并因此保持 `0 Pass / 0 Fail / 79 NotRun` 和 `UNVERIFIED`。登记完成后的动态状态以 `mainline-workflow.py status` 及其生成的 `board.json`/`CURRENT.md` 为准；任何新的主线提交都会使当前批次重新进入 `registrationRequired`，必须再次登记后才能运行或同步。部署线 `deploy/radxa-zero3w/**` 及 `docs/STATUS.md` 的 dirty 改动继续属于部署工作，不纳入主线提交。不得手改生成的 `board.json` 或 `CURRENT.md`，也不得把旧批次结果迁移为当前 HEAD 的通过证据。

同日追加的 runner 修复：required workspace 容器原先只读挂载 `/repo`，但没有统一提供可写 `/repo/.tmp`；四个 Rust test target 因临时目录创建或证据截断得到 `EROFS`。`mainline-run.py` 现在为新基线自动添加已允许的 `.tmp` 输出挂载，并在显式规格已声明时保持单份。`tests.test_mainline_run`、`tests.test_mainline_required_progress`、`tests.test_mainline_workflow` 共 187 项通过，`py_compile` 和定向 `git diff --check` 通过。首次完整 workspace 运行因此只作为失败诊断：它仍是 exit 101，四个 target 因上述只读挂载失败；同时部署线在运行期间新增文件，导致源码快照不稳定。修复后的 workspace 门及 78 个其他 required 均未验收；待部署输入稳定后，重新登记当前 HEAD，再运行原门并依据收据判定。
