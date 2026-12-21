# P0 证据绑定模型重设 Proposal（CL-5 / B8）

| 字段 | 内容 |
|---|---|
| 任务 ID | CL-5（实施批次归属 B8） |
| 基线 HEAD | `78c3a38718573298b1b1f77bddd90d72b25ae78f`（branch `codex/workspace-closure-20261127`） |
| 状态 | **待 §8.3 人工审批**；方向已于 §13.10 第 1 项批准，方向批准 ≠ 可改 scripts |
| 规范来源 | `docs/specs/2026-12-21-0.0.1-beta-final-spec.md` §13.4.1、§13.5 B8、§13.10 第 1 项；`.sisyphus/evidence/cleanup-20261222/contracts.md` CL-5 |
| 本提案性质 | docs-only 设计提案；本批次不修改 `scripts/` 源码，脚本只读 |
| 起草日期 | 2026-12-22 |

## 1. 背景与裁决状态

用户已批准 P0 重设方向（§13.10 第 1 项）：证据绑定"被门实际验证的源内容指纹"（gatedFingerprint）+ lockfile hash + 镜像/工具链 pin，取代 git 簿记断言（HEAD 相等、全树 dirty 计数）。§8.3 要求实施前先出具体 proposal——fingerprint、精确范围、有效期、回滚方式——经人工审批后才允许动门禁脚本。本提案即该前置交付物。

P0 是**重设**，不是 Q5 追加段的 carry-forward 垫片：垫片方案作废，不再实施；做减法直接删掉错误绑定，不在旁边加旁路。

## 2. 第一性原理与目标模型

证据应绑定"被门实际验证的源内容指纹"，而非 git 簿记。git HEAD 只是内容的间接标签；docs/releases 等未被任何 required 门消费的内容变化不应使证据失效。

目标模型：

1. **gated-input 集**：required 门各自实际消费的文件集合之并。证据绑定三元组：
   - `gatedFingerprint`：gated-input 集内容哈希（声明制派生，见 §3）；
   - `lockfileHash`：`Cargo.lock` 等锁文件哈希（现有 `cargoLockSha256` 语义保留）；
   - `imageToolchainPin`：镜像 IMAGE-ID-PIN、Rust 工具链、Python/uv 版本 pin（现有 uv 版本匹配断言语义保留）。
2. **sync/status 比较**：当前 `gatedFingerprint == bound`（且锁、pin 未变）即自然 carry-forward；gated 内容变了才要求重 gate。HEAD 仅作展示性 metadata 记录，不再参与相等断言。
3. **减法**：删 HEAD 相等断言；删 commit==head 与全树 dirty 计数断言；源集从全树缩到 gated inputs。旧全树 `source_snapshot` 保留仅供审计展示，不再作为绑定依据。
4. **保留真实 fail-closed**：gated 内容变 / 锁变 / pin 变 / gate 状态不稳 / gated 文件 dirty / 报告 SHA 与日志链校验，任一不满足仍拒绝携带（§6）。

## 3. gated-input 集定义与声明制

### 3.1 声明制 + 保守默认

- `scripts/quality-gates.json` 每个 step 增 `inputs` 声明：glob 集合（相对仓库根，路径分隔符 Posix）。
- **未声明的门按保守全集**处理（整个 workspace 源），防止漏报造成假携带。
- 契约测试校验实际读取 ⊆ 声明：在隔离副本中运行门并追踪其实际读取的 repo 文件（Python 侧 `open` 审计钩子；cargo 侧按 crate 依赖闭包 + `build.rs` 输入），实际读取 ⊄ 声明即测试失败。
- 声明派生顺序：门声明 inputs → 按依赖闭包展开 cargo 侧 crate 源 → 取并集为 gated-input 集 → 内容哈希为 gatedFingerprint。

### 3.2 指纹派生口径

- 文件内容按字节 SHA-256；集指纹为 sorted `path:sha256` 行集合的规范化 JSON 摘要（沿用现有 `source_snapshot_digest` 的 sort_keys + 紧凑分隔符口径）。
- **governance 文档相对链接目标**：目标存在性纳入指纹派生（断链是 governance 门的校验事实），目标内容不纳入（门不读取其内容）。
- 未被任何 required 门消费的 docs/specs、releases、`.sisyphus/`、`.tmp/`、构建产物不进内容集。

## 4. 初始 gated-input 集（按门归类，实施时以契约测试审计为准）

### 4.1 cargo 门（check / clippy / test / build 各包）

- 对应 crate 依赖闭包的 `src/**`、`Cargo.toml`、`build.rs`、`tests/**`；
- workspace 根 `Cargo.toml`、`Cargo.lock`、`.cargo/config.toml`、`rust-toolchain*`；
- audit 门另含 `deny.toml`。

### 4.2 Python 门（embodied / mainline / governance 等）

- `scripts/**` 中被该门加载的模块闭包；
- `tools/embodied/**` 对应测试集；
- `scripts/quality-gates.json`、`scripts/runtime-contracts.json` 等契约 JSON。

### 4.3 `governance-contract`（读 docs 的门，须纳入）

实读核实见附录 B。纳入内容集：

- `AGENTS.md`、`CLAUDE.md`、`.github/copilot-instructions.md`、`CONTRIBUTING.md`；
- `docs/DEV.md`、`docs/CLAW_RUNTIME_ARCHITECTURE.md`、`docs/QUALITY_GATES.md`、`docs/UI_UX_SCORECARD.md`、`docs/STATUS.md`；
- `README.md`、`SECURITY.md`、`LICENSE`、`about.toml`；
- `.github/workflows/release-candidate.yml`、`.gitignore`；
- 被门扫描的 governance 实现与边界源码：`crates/claw-api/src/governance.rs`、`crates/claw-runtime/src/governance.rs`、`crates/claw-gui/src/native/settings.rs`、`crates/claw-gui/src/native/agents.rs`，以及被 stub/边界扫描覆盖的 `crates/claw-{gui,runtime,api}/src/**` 生产源码闭包；
- 门脚本自身 `scripts/quality-native-gates.py`、`scripts/generate-release-compliance.py`；
- 上述 canonical 文档内相对链接目标的**存在性**（目标内容不纳入）。
- `docs/specs/**` 除被上述 canonical 文档链接者外，不进内容集。

### 4.4 `root-hygiene` / `verify-image-pin`

- 根目录清单规则输入：`.gitignore`、`scripts/quality-budgets.py`；
- `docker/verify.Dockerfile`、`scripts/verification-image.py`、`scripts/quality-container.py`（IMAGE_PROOF_SOURCE_FILES）。

### 4.5 GUI 门（`gui-release-build` / `gui-native-entrypoint`）

- `crates/claw-gui/**` + 其依赖闭包 + `scripts/gui-acceptance-preflight.py` 源集。

### 4.6 `runtime-formal-models`

- formal 模型目录 + `scripts/check-formal-models.py` + 镜像 pin（JRE 在镜像内）。

### 4.7 不入 required 绑定集

- advisory 门（如 `deploy-script-contracts` 当前 `required: false`，及 diff-whitespace、rustdoc/workspace-inventory、gui-* 辅助门等）不进入 required 绑定集；其结果不影响 required 证据有效性。
- 若某 advisory 门后续升为 required，必须同步补 `inputs` 声明并入绑定集。

## 5. 精确脚本变更范围（逐函数描述；本批次不改）

> 以下为实施批次 B8 的目标范围描述，不贴大段实现代码。行号核实记录见附录 A。

### 5.1 `scripts/quality-check.py`

- `source_snapshot(root)`（L73-88）：
  - 现状：`git ls-files --cached --others --exclude-standard -z` 收集全部 tracked + untracked 非 ignored 文件，逐文件哈希进 `sources`；返回 `head/status/indexEntriesSha256/sources`。
  - 变更：保留全树快照函数供审计展示；**新增** gated-input 快照派生（按 §3 声明集与 §4 分类），报告内新增 `gatedFingerprint` 与 gated 集清单引用；全树 `sources` 哈希不再写入绑定字段。
- `source_snapshot_digest(value)`（L91-93）：复用其规范化摘要口径派生 gatedFingerprint；函数签名/口径不破坏既有调用。
- 报告 `repository` 段：`commit/finalCommit`、`dirty/dirtyEntryCount`、`finalDirty*`、`sourceSnapshot*` 旧簿记字段降级为 metadata；新增 gated/lock/pin 绑定字段；探针稳定性字段（`commitStable/lockfilesStable/rootIdentityStable/gateStatesStable` 等）保留语义。

### 5.2 `scripts/mainline-required-progress.py`

- 报告绑定断言区（L628-648）：
  - **删除** L631 `repository.commit == baseline['head']`、L632 `repository.finalCommit == baseline['head']` 相等断言；
  - **删除** L641-648 基于 `initialGitStatus` 的 dirty 计数断言（`dirty/dirtyEntryCount/finalDirty/finalDirtyEntryCount`）；
  - 保留 L633-637 稳定性布尔断言与 L638-639 五探针 ExitCode=0 断言；
  - **改为**：比对报告 `gatedFingerprint/lockfileHash/imageToolchainPin` 与 baseline 绑定三元组一致。
- 全树快照绑定区（L649-665）：旧 `sourceSnapshot` 链路保留为审计引用；`snapshot.head == baseline['head']`（L654）与 `status == initial_status`（L656）断言从绑定路径移除；gated 集内文件 dirty 仍拒绝（§6）。
- baseline 登记结构（L219-227 一侧）：登记字段由 `initialGitStatus/sourceSnapshot/indexEntriesSha256` 簿记改为 gated 集清单 + gatedFingerprint + 锁/pin 引用；`seed/history` 绑定链与注册表提取断言不动。
- 锁文件比对区（L667 起）：`Cargo.lock` 哈希比对保留；pin 比对扩展到镜像/工具链。

### 5.3 `scripts/mainline-workflow.py`

- `head_state(root, board, config, require_match=False, current=None)`（L191-203）：
  - 现状：L193-194 board HEAD 与 baseline 不等即 raise；L196 `matches = current == baseline_head`；L200-201 `require_match` 不匹配 raise；L202-203 返回 `headMatches/canSync`。
  - 变更：HEAD 比较降级为 metadata 一致性提示；**改为** gatedFingerprint + 锁 + pin 比较产出 `canSync`；HEAD 前进但 gated 三元组未变时 `canSync=True`，记录携带收据（新旧 HEAD 与 diff 范围）。
- `sync(...)`（L468-477）：L477 `head_state(..., require_match=True)` 的硬拒改为新绑定三元组校验；携带路径校验旧报告对 gated 集仍有效后自然前进 bound metadata，生成显式 carry-forward 收据。
- 收据清单 `receipt_inventory(...)`（L206-214 一侧）：依赖项由全树快照改为 gated 集清单引用；baseline/锁/报告依赖保留。

### 5.4 `scripts/quality-gates.json`

- 每个 required step 增 `inputs` glob 声明（按 §4 分类桶）；未声明门保留保守全集语义；advisory 门显式标注 `required: false`，不入绑定集。

### 5.5 测试（新增/扩展）

- `tests/test_gated_inputs.py`（新增）：声明制契约审计、保守全集、gated 集派生与指纹一致性。
- `tests/test_mainline_workflow.py`：sync/status 携带与拒绝路径用例。
- `tests/test_mainline_required_progress.py`：新绑定三元组断言用例。

### 5.6 明确不修改

- 不改动 policy / ToolRegistry / capability / audit / 执行语义；不调整插件注册与安全边界；不自动升级依赖；不动用户 WIP 5 文件（根 `Cargo.toml`、`scripts/check-microduck-linux.sh`、`docs/CLAW_RUNTIME_ARCHITECTURE.md`、`docs/DEV.md`、`integrations/microduck/tests/test_build_cache.py`）。

## 6. 保留 fail-closed 清单

以下情形任一成立，仍拒绝携带 / 拒绝绑定，不得借新模型放宽：

1. **gated 内容变**：当前 gatedFingerprint ≠ bound（任一 gated 输入内容变化）。
2. **锁文件变**：`Cargo.lock` 哈希 ≠ bound；锁变更无依赖变更依据不得通过。
3. **pin 变**：镜像 IMAGE-ID-PIN、Rust 工具链、Python/uv 版本与 bound pin 不一致。
4. **gate 状态不稳**：`gateStatesStable` 等稳定性布尔为假，或探针 ExitCode 非 0。
5. **gated 文件 dirty**：被验证内容必须与提交内容一致；gated 集内文件工作树 dirty 仍拒绝（docs/无关 dirty 不影响）。
6. **报告自身完整性**：报告 SHA、日志链、bound 引用链校验不变；报告未完成 / stage 非 all / 状态非 VERIFIED/FAILED/UNVERIFIED 等既有拒绝条件不变。
7. **声明越界**：门实际读取 ⊄ 声明 inputs（契约测试失败）；未声明门按保守全集生效，不得按窄集携带。
8. **governance 断链**：canonical 文档相对链接目标被删（存在性纳入指纹派生）。

## 7. 契约测试清单

| # | 用例 | 预期 |
|---|---|---|
| T1 | docs-only 变更（非 governance 链接目标、非任何 gated 输入） | 携带成功，gatedFingerprint 不变，证据自然 carry-forward |
| T2 | 混源 diff：任一 gated 文件变 | 拒绝携带，要求重 gate |
| T3 | gated 集内文件工作树 dirty | 拒绝携带 |
| T4 | 锁文件 / 镜像或工具链 pin 变 | 拒绝携带 |
| T5 | 未声明 `inputs` 的门 | 保守全集生效，不得按窄集假携带 |
| T6 | governance 链接目标被删 | 拒绝（断链校验 + 指纹派生一致） |
| T7 | 门实际读取 ⊄ 声明 inputs | 契约测试失败（审计钩子捕获） |
| T8 | 报告 SHA / 引用链被篡改 | 拒绝（既有校验回归保留） |

## 8. Proposal fingerprint

### 8.1 指纹组成

- **文档正文 SHA-256**：本文件 §1–§7（指纹节及其后不计入正文哈希）规范化 UTF-8 字节 SHA-256，防止审批后提案被静默改写。
- **范围清单哈希**：§5.5/§5.1–5.4 确定变更文件清单（sorted 相对路径，每行一个，UTF-8/LF）的 SHA-256。实施时以此 fingerprint 绑定审批；超出清单的改动须重新走 §8.3 审批。

### 8.2 登记值

| 项 | SHA-256 |
|---|---|
| 文档正文 SHA-256（body，§1–§7） | `e46742f0cf3d4ddd9b0a03472bcea1487f2a39e5c022b81efa1dde5c45951813` |
| 范围清单 manifest SHA-256 | `c120f924fd3ab82c94d9e5437752595f9243c494c18d0fb7634777bbad0d9cb2` |
| 最终文件 SHA-256（含本指纹节，仅证据报告登记） | 见 `.sisyphus/evidence/cleanup-20261222/p0-proposal/report.md` |

### 8.3 确定变更范围清单（manifest）

```
scripts/quality-check.py
scripts/mainline-required-progress.py
scripts/mainline-workflow.py
scripts/quality-gates.json
tests/test_mainline_workflow.py
tests/test_mainline_required_progress.py
tests/test_gated_inputs.py
```

可能联动（不在本 manifest 内，实施时若需触碰须补充审批）：`tests/test_mainline_run.py`、`tools/embodied/tests/test_quality_check.py`、`scripts/runtime-contracts.json`、`scripts/quality-budgets.py`、`scripts/verification-image.py`、`scripts/quality-container.py`。

#### 8.3.1 修订 1（2026-12-22，B8 DECISION_REQUEST → Organizer 裁决 A；待 §8.3 人工补充审批生效）

- **理由**：实施按已批准 §5.1 在报告 repository 平铺新增 7 个绑定字段（gatedFingerprint/finalGatedFingerprint/gatedFingerprintStable/gatedInputs/gatedDirtyPaths/lockfileHash/imageToolchainPin）；联动测试 `tools/embodied/tests/test_quality_check.py` 的 schema2 用例锁定 repository 平铺键集合，1 FAIL（其余 36 过 1 跳过，日志 `.tmp/linked_qc.log`）。**裁决 A**：将该联动测试补入 manifest，仅在其 repository additions 集合登记上述 7 个已批准新键；批准设计不变（body fingerprint `e46742f0…51813` 不变）。选项 B（嵌套 gatedBinding 子对象）改变已批准报告形状、须重出 proposal，否决。
- **修订后 manifest（8 文件，§8.3 枚举序 + 新增行）**：

```
scripts/quality-check.py
scripts/mainline-required-progress.py
scripts/mainline-workflow.py
scripts/quality-gates.json
tests/test_mainline_workflow.py
tests/test_mainline_required_progress.py
tests/test_gated_inputs.py
tools/embodied/tests/test_quality_check.py
```

- **修订 manifest SHA-256**：`c53d4ffafaaa4216dbcf3ec7c0b12f3c9db87cd28329331ad9bd5d4e2afb5e39`。
- **指纹口径澄清（Organizer 独立复算）**：已批准值 `c120f924…d9cb2` 实际按「§8.3 枚举序 + 每行 LF 结尾 + UTF-8」复现一致；§8.1 的「sorted」措辞与实际计算不符（sorted+LF 口径 7 文件为 `6f134194dc9495946b6c3c8b150cbb98a1ea3183c9785e09074bd8eeb7817c07`）。本修订以可复现的枚举序口径为准；8 文件 sorted+LF 变体 `f7bee499ba47029df454d60c2dc9d540fec53893cab4b90d91c09d4b0cdfec02` 一并登记备查。复算脚本 `.tmp/b8-manifest-hash.py`。
- **约束**：新增文件仅允许改 schema2 repository additions 键集合登记；若需改 fixture `tests/fixtures/quality-report-schema2.json`（第 9 文件）→ 重新 DECISION_REQUEST。**补充批准生效前 B8 不得改动该联动文件**（可准备 patch + 只读核实 fixture requiredObjectKeys 为子集）；8 文件批次 commit 以补充批准为前置。原 7 文件批准继续有效，body/有效期/回滚不变。

## 9. 有效期

- 本审批 fingerprint 有效期至**下一次全量门收口完成**，或自审批日起 **30 天**（以先到者为准）。
- 有效期内若 §4 gated-input 分类桶、`scripts/quality-gates.json` 门清单或锁/pin 基线发生变更，本 fingerprint 自动失效，须重新出 proposal 审批。
- 过期后未实施的部分回到待审批状态；已完成并通过契约测试的批次不追溯。

## 10. 回滚方式

1. **单 commit 回滚**：B8 实施为独立批次 commit；回滚用 `git revert <B8 commit>`（不使用 `reset --hard` / `checkout --`），恢复旧断言代码路径。
2. **旧断言恢复路径**：revert 后 `quality-check.py` 全树快照、`mainline-required-progress.py` HEAD/dirty 计数断言、`mainline-workflow.py` `head_state` HEAD 匹配恢复为基线 `78c3a38` 行为；旧 baseline 登记结构随 revert 一并恢复。
3. **证据重绑步骤**：回滚后既有新模型绑定的证据失效，按旧模型重新 register baseline 并重跑全量门；旧报告引用链与快照按基线口径重新绑定。
4. **范围外保护**：回滚不得夹带用户 WIP 5 文件；回滚前后记录锁文件 SHA-256 与证据位置。

## 11. 风险与未解决项

- **声明漏报风险**：门实际读取面靠审计钩子机械派生，初期可能有门被低估；保守全集兜底，宁可窄集误判为全集，不可全集漏报。
- **cargo 闭包派生口径**：`build.rs`、proc-macro、codegen 输入是否完整纳入依赖闭包，需在 T7 审计中核实；不完整则相应 crate 暂按全集处理。
- **governance 源码扫描面**：stub/边界扫描跨三 crate 生产源码，纳入集较大；初始按扫描闭包纳入，后续可按审计结果收窄。
- **历史证据迁移**：旧 HEAD/dirty 簿记登记的存量 baseline 不能直接套新模型；落地后用新模型完成当前 HEAD 漂移的免重 gate 整理并重登记（B8 收尾动作）。
- **未决决策点**：gated 集清单是否在报告内联落盘 vs 引用独立快照文件；镜像/工具链 pin 的来源字段（现有 verification-image 链路）实施时对齐，不改变现有 pin 语义。
- **环境约束**：实施验证在 Linux/容器内按既有门禁口径执行；本提案起草于 Windows PowerShell 7 环境，scripts 全程只读。

## 12. 实施批次归属与验收对照

- 批次：**B8**（spec §13.5）；前置＝本 proposal 经 §8.3 人工审批。
- 验收对照：
  - 三病灶行号经实读核实（附录 A，无漂移）；
  - 方案含 gatedFingerprint + lockhash + pin 绑定，HEAD 仅 metadata；
  - 精确脚本范围逐函数描述（§5）；
  - 保留 fail-closed 清单（§6）与契约测试六要素（§7，T1–T8）；
  - governance docs 白名单纳入方案（§4.3、附录 B）；
  - 本批次零 scripts 改动；fingerprint / 有效期 / 回滚齐备（§8–§10）。

---

## 附录 A：三病灶实读核实记录（基线 HEAD `78c3a38`）

| 病灶 | 文件:行号 | 现状逻辑（实读） | 漂移 |
|---|---|---|---|
| ① | `scripts/quality-check.py:73-88` `source_snapshot(root)` | L77-82 `read_git` 助手；L83 `ls-files --cached --others --exclude-standard -z`；L84 全 tracked+untracked 非 ignored 文件逐文件哈希进 `sources`；L85-88 返回 `head/status/indexEntriesSha256/sources` | 无漂移，与 spec/contracts 一致 |
| ② | `scripts/mainline-required-progress.py:631-648` | L631 `repository.commit == baseline['head']`；L632 `repository.finalCommit == baseline['head']`；L633-637 稳定性布尔；L638-639 五探针 ExitCode=0；L641-648 按 `initialGitStatus` 行数断言 `dirty/dirtyEntryCount/finalDirty/finalDirtyEntryCount` | 无漂移；相邻相关簿记断言：L654 `snapshot.head == baseline['head']`、L656 `status == initial_status`、注册侧 L239-240，随 ① 绑定路径一并处理 |
| ③ | `scripts/mainline-workflow.py:191-203` `head_state(...)`；`:477` `sync(...)` | L193-194 board HEAD≠baseline 即 raise；L196 `matches = current == baseline_head`；L200-201 `require_match` 不匹配 raise；L202-203 返回 `headMatches/canSync`；L477 `sync` 调 `head_state(..., require_match=True)` 硬拒 | 无漂移 |

补充核实：`scripts/quality-gates.json` 中当前显式 `required: false` 仅 `deploy-script-contracts`（L531）；其余 advisory 门按 §4.7 不入 required 绑定集。

## 附录 B：governance 门实际读取面核实（`scripts/quality-native-gates.py:733-782`，函数体延续至约 L860）

- **必需文件存在性**（L741-745）：`AGENTS.md`、`CLAUDE.md`、`.github/copilot-instructions.md`、`CONTRIBUTING.md`、`docs/DEV.md`、`docs/CLAW_RUNTIME_ARCHITECTURE.md`、`docs/QUALITY_GATES.md`、`docs/UI_UX_SCORECARD.md`、`docs/STATUS.md`、`SECURITY.md`、`LICENSE`、`about.toml`、`.github/workflows/release-candidate.yml`、`scripts/quality-native-gates.py`、`scripts/generate-release-compliance.py`。
- **实现源码存在性**（L749-752）：`crates/claw-api/src/governance.rs`、`crates/claw-runtime/src/governance.rs`、`crates/claw-gui/src/native/settings.rs`、`crates/claw-gui/src/native/agents.rs`。
- **模式文本检查**（L753-762）：`crates/claw-runtime/src/session.rs`、`crates/claw-runtime/src/facade.rs`、`AGENTS.md`。
- **相对链接断链**（L763-774）：`README.md`、`docs/DEV.md`、`docs/CLAW_RUNTIME_ARCHITECTURE.md`、`docs/QUALITY_GATES.md`、`docs/STATUS.md`、`SECURITY.md`；链接目标存在性纳入指纹派生，内容不纳入。
- **adapter 指针**（L775-778）：`CLAUDE.md`、`.github/copilot-instructions.md`、`CONTRIBUTING.md` 须指向 `AGENTS.md`。
- **ignore 与守护态**（L779-784）：`.gitignore` 宽规则检查；`.codegraph/daemon.pid` 不得被跟踪。
- **stub / 边界扫描**（L787-813 及后续）：跨 `crates/claw-gui/src`、`crates/claw-runtime/src`、`crates/claw-api/src` 生产源码扫描 stub 模式与 GUI 入口旁路；扫描闭包纳入 governance gated-input 集。
