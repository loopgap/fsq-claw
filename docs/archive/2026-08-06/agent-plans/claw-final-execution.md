# Claw Kernel System — 最终执行计划

## TL;DR

> **快速摘要**: 基于高精度审查结果，重新编排剩余工作。统一主计划和剩余功能计划已验证完成（430测试通过）。本计划聚焦于：Git基线建立、向量升级完成、TUI真实差距修复、质量验证闭环。
> 
> **交付物**:
> - Git 版本控制基线（首次提交）
> - fastembed 向量模型默认启用
> - 端到端向量测试链
> - TUI 流式响应 + Runtime 集成
> - 完整质量验证报告
> 
> **预估工作量**: Medium（3-5天）
> **并行执行**: YES - 3 waves
> **关键路径**: Task 1 (Git) → Task 2-3 (Vector) → Task 4-6 (TUI) → Task 7-9 (QA) → F1-F4 (验证)

---

## Context

### 高精度审查结果

**已完成（代码验证确认）**:
- unified-master-plan: 18/18 任务 ✅（95% 可信度）
- remaining-features: 17/17 任务 ✅（98% 可信度）
- 测试: 430 个通过，clippy 0 警告

**待完成（代码验证发现差距）**:
- tui-overhaul: TUI 组件已存在（MultiPanelLayout, MemoryBrowser, ToolCallVisualizer），但流式响应和 Runtime 集成未验证
- vector-upgrade: fastembed 依赖已声明，但默认使用哈希占位符，端到端测试缺失

**关键风险**:
- Git 0 提交，全部文件 untracked
- 测试覆盖率未知（早期报告称 ~5%，但 430 测试暗示显著提升）
- fastembed feature gate 默认关闭

### 决策记录

| 决策 | 选择 | 理由 |
|------|------|------|
| tui-overhaul 处理 | 重新扫描，聚焦真实差距 | 组件已大量存在，避免重复实现 |
| vector-upgrade 处理 | 更新 Task 1 为已完成，聚焦 Task 2-4 | 依赖已声明 |
| Git 策略 | 立即建立基线 | 无版本控制风险极高 |
| 验收标准 | 代码存在 + 测试通过 + 证据文件 | 平衡严谨与效率 |

---

## Work Objectives

### 核心目标
完成 Claw Kernel System 的剩余工作，建立版本控制基线，确保所有功能经过验证。

### 具体交付物
1. Git 首次提交（所有已验证代码）
2. fastembed 默认启用 + 端到端测试
3. TUI 流式响应功能验证
4. 完整质量验证报告 + 证据文件

### 完成定义
- [ ] `git log` 显示首次提交
- [ ] `cargo test --workspace` 全部通过（含 fastembed 测试）
- [ ] TUI 能发送消息并显示流式响应（或明确记录差距）
- [ ] `.sisyphus/evidence/` 包含验证报告

### Must Have
- Git 版本控制基线
- 向量系统真实嵌入（非占位符）
- 端到端测试链
- 质量验证证据

### Must NOT Have（护栏）
- 不能修改 claw-api trait 定义
- 不能引入新的重量级依赖（除非必要）
- 不能删除现有测试
- 不能跳过验证步骤

---

## Verification Strategy

> **零人工干预** — 所有验证由代理执行。

### 测试决策
- **基础设施存在**: YES（430 测试通过）
- **自动化测试**: Tests-after（验证现有 + 补充缺失）
- **框架**: cargo test + wiremock + criterion

### QA 策略
每个任务必须包含代理可执行的 QA 场景。
证据保存到 `.sisyphus/evidence/task-{N}-{scenario-slug}.{ext}`。

- **CLI**: 使用 Bash 执行命令，验证输出
- **库/模块**: 使用 cargo test 验证
- **集成**: 使用 cargo test --workspace 验证

---

## Execution Strategy

### 并行执行波次

```
Wave 1 (立即开始 - 基础设施):
├── Task 1: Git 基线建立 [quick]
├── Task 2: fastembed 默认启用 [unspecified-high]
└── Task 3: 端到端向量测试链 [unspecified-high]

Wave 2 (Wave 1 后 - TUI 差距修复):
├── Task 4: TUI 流式响应验证 [deep]
├── Task 5: TUI Runtime 集成验证 [deep]
└── Task 6: TUI 错误处理验证 [unspecified-high]

Wave 3 (Wave 2 后 - 质量闭环):
├── Task 7: 测试覆盖率报告 [quick]
├── Task 8: 硬编码问题扫描 [quick]
└── Task 9: 质量验证报告生成 [unspecified-high]

Wave FINAL (所有任务后 - 4 项并行验证):
├── Task F1: 计划合规审计 (oracle)
├── Task F2: 代码质量审查 (unspecified-high)
├── Task F3: 真实 QA 执行 (unspecified-high)
└── Task F4: 范围保真检查 (deep)
-> 展示结果 -> 获取用户确认

关键路径: Task 1 → Task 2-3 → Task 4-6 → Task 7-9 → F1-F4 → 用户确认
并行加速: ~60% 快于顺序执行
最大并发: 3 (Wave 1-3)
```

### 依赖矩阵

| 任务 | 依赖 | 被依赖 | Wave |
|------|------|--------|------|
| 1 | 无 | 2-9 | 1 |
| 2 | 1 | 3, 7 | 1 |
| 3 | 2 | 7, 9 | 1 |
| 4 | 1 | 6, 9 | 2 |
| 5 | 1 | 6, 9 | 2 |
| 6 | 4, 5 | 9 | 2 |
| 7 | 3 | 9 | 3 |
| 8 | 1 | 9 | 3 |
| 9 | 3, 6, 7, 8 | F1-F4 | 3 |

### 代理调度摘要

- **Wave 1**: 3 任务 - T1 → `quick`, T2-T3 → `unspecified-high`
- **Wave 2**: 3 任务 - T4-T5 → `deep`, T6 → `unspecified-high`
- **Wave 3**: 3 任务 - T7-T8 → `quick`, T9 → `unspecified-high`
- **FINAL**: 4 任务 - F1 → `oracle`, F2-F3 → `unspecified-high`, F4 → `deep`

---

## TODOs

- [x] 1. Git 基线建立

  **What to do**:
  - 初始化 Git 仓库（如尚未初始化）
  - 创建 `.gitignore` 文件（排除 target/、.sisyphus/evidence/、*.tmp）
  - 添加所有已验证的源代码文件
  - 创建首次提交，包含所有 10 个 crate 的代码
  - 验证 `git log` 显示提交历史

  **Must NOT do**:
  - 不能提交 `.env` 或包含 API key 的文件
  - 不能提交 `target/` 编译产物
  - 不能修改任何源代码

  **Recommended Agent Profile**:
  - **Category**: `quick`
    - Reason: 简单的 git 操作，无需复杂逻辑
  - **Skills**: [`git-master`]
    - `git-master`: Git 操作专家，处理提交、分支、忽略文件

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 1 (首先执行)
  - **Blocks**: Tasks 2-9
  - **Blocked By**: 无

  **References**:

  **Pattern References**:
  - `.gitignore` - 标准 Rust 项目忽略文件模板

  **API/Type References**:
  - `Cargo.toml` - Workspace 配置，确认 crate 路径

  **WHY Each Reference Matters**:
  - `.gitignore`: 确保不提交编译产物和敏感文件
  - `Cargo.toml`: 确认所有 crate 路径正确

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: Git 提交成功
    Tool: Bash
    Preconditions: 项目目录存在
    Steps:
      1. 运行 `git status`，确认所有文件已暂存
      2. 运行 `git log --oneline -1`，确认有提交记录
      3. 运行 `git show --stat HEAD`，确认包含 10 个 crate
    Expected Result: 提交存在，包含所有 crate
    Failure Indicators: git log 无输出，或缺少 crate
    Evidence: .sisyphus/evidence/task-1-git-commit.txt

  Scenario: .gitignore 正确配置
    Tool: Bash
    Preconditions: Git 仓库已初始化
    Steps:
      1. 运行 `git status`，确认 target/ 未被跟踪
      2. 创建 `target/test.txt`，运行 `git status`，确认未显示
    Expected Result: target/ 目录被忽略
    Failure Indicators: target/ 出现在 git status 输出中
    Evidence: .sisyphus/evidence/task-1-gitignore.txt
  ```

  **Commit**: YES
  - Message: `chore: initial commit with verified codebase`
  - Files: 所有源代码文件
  - Pre-commit: `cargo test --workspace`

- [x] 2. fastembed 默认启用

  **What to do**:
  - 修改 `crates/claw-memory/Cargo.toml`，将 fastembed 设为默认 feature
  - 更新 `vector.rs`，移除 `#[cfg(not(feature = "fastembed"))]` 占位符实现
  - 保留 `#[cfg(feature = "fastembed")]` 作为唯一实现路径
  - 运行 `cargo test -p claw-memory` 验证

  **Must NOT do**:
  - 不能删除 fastembed 的 feature gate（保留灵活性）
  - 不能修改 VectorIndex 的公共 API
  - 不能删除现有测试

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要理解 Rust feature gate 和条件编译
  - **Skills**: [`rust-quality-assurance`]
    - `rust-quality-assurance`: 确保代码质量，检查硬编码

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (与 Task 3 并行)
  - **Blocks**: Tasks 3, 7
  - **Blocked By**: Task 1

  **References**:

  **Pattern References**:
  - `crates/claw-memory/Cargo.toml:8` - fastembed feature 定义
  - `crates/claw-memory/Cargo.toml:23-24` - fastembed 依赖声明

  **API/Type References**:
  - `crates/claw-memory/src/vector.rs:13-16` - EmbeddingModel 结构体（fastembed）
  - `crates/claw-memory/src/vector.rs:169-171` - fastembed 实现路径
  - `crates/claw-memory/src/vector.rs:176-178` - 占位符实现路径（需移除）

  **WHY Each Reference Matters**:
  - `Cargo.toml`: 确认 feature 和依赖配置
  - `vector.rs:169-171`: 确认 fastembed 实现逻辑
  - `vector.rs:176-178`: 确认占位符实现范围

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: fastembed 默认启用
    Tool: Bash
    Preconditions: Task 1 完成
    Steps:
      1. 运行 `cargo test -p claw-memory`
      2. 检查输出包含 fastembed 相关测试
      3. 运行 `cargo test -p claw-memory --no-default-features`
      4. 确认无编译错误（或明确的 feature gate 错误）
    Expected Result: 默认启用 fastembed，测试通过
    Failure Indicators: 测试失败，或 fastembed 未被调用
    Evidence: .sisyphus/evidence/task-2-fastembed-default.txt

  Scenario: 占位符实现已移除
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `grep -n "cfg(not(feature.*fastembed" crates/claw-memory/src/vector.rs`
      2. 确认无匹配结果
    Expected Result: 占位符实现路径不存在
    Failure Indicators: grep 返回匹配行
    Evidence: .sisyphus/evidence/task-2-placeholder-removed.txt
  ```

  **Commit**: YES (与 Task 3 合并)
  - Message: `feat(memory): enable fastembed by default`
  - Files: `crates/claw-memory/Cargo.toml`, `crates/claw-memory/src/vector.rs`
  - Pre-commit: `cargo test -p claw-memory`

- [x] 3. 端到端向量测试链

  **What to do**:
  - 创建 `tests/vector_chain.rs` 文件
  - 实现端到端测试：文本 → 嵌入 → 索引 → 搜索 → 验证结果
  - 测试覆盖：单文档索引、多文档搜索、相似度排序
  - 运行 `cargo test --test vector_chain` 验证

  **Must NOT do**:
  - 不能修改 `claw-memory` 的公共 API
  - 不能使用网络请求（纯本地测试）
  - 不能使用硬编码测试数据（使用动态生成）

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要理解向量搜索和测试模式
  - **Skills**: [`rust-test-driven`]
    - `rust-test-driven`: 测试驱动开发，确保测试质量

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (与 Task 2 并行)
  - **Blocks**: Tasks 7, 9
  - **Blocked By**: Task 2

  **References**:

  **Pattern References**:
  - `crates/claw-memory/src/vector.rs:227-234` - 现有单元测试示例
  - `crates/claw-memory/src/semantic.rs` - 语义搜索实现

  **API/Type References**:
  - `crates/claw-memory/src/vector.rs:VectorIndex` - 向量索引 API
  - `crates/claw-memory/src/vector.rs:generate_embedding` - 嵌入生成函数

  **WHY Each Reference Matters**:
  - `vector.rs:227-234`: 学习现有测试模式
  - `semantic.rs`: 理解搜索接口
  - `VectorIndex`: 测试目标 API

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 端到端测试通过
    Tool: Bash
    Preconditions: Task 2 完成
    Steps:
      1. 运行 `cargo test --test vector_chain`
      2. 确认所有测试通过
      3. 检查测试覆盖：索引、搜索、相似度
    Expected Result: 测试通过，覆盖核心流程
    Failure Indicators: 测试失败或编译错误
    Evidence: .sisyphus/evidence/task-3-vector-chain.txt

  Scenario: 测试数据动态生成
    Tool: Bash
    Preconditions: 测试文件存在
    Steps:
      1. 运行 `grep -n "hardcoded\|TODO" tests/vector_chain.rs`
      2. 确认无匹配结果
    Expected Result: 无硬编码数据
    Failure Indicators: grep 返回匹配行
    Evidence: .sisyphus/evidence/task-3-no-hardcode.txt
  ```

  **Commit**: YES (与 Task 2 合并)
  - Message: `test(memory): add vector end-to-end test chain`
  - Files: `tests/vector_chain.rs`
  - Pre-commit: `cargo test --test vector_chain`

- [x] 4. TUI 流式响应验证

  **What to do**:
  - 检查 `crates/claw-tui/src/app.rs` 的消息发送逻辑
  - 验证是否支持 SSE 流式响应显示
  - 如果缺失，实现流式消息接收和显示
  - 运行 `cargo test -p claw-tui` 验证

  **Must NOT do**:
  - 不能修改 claw-api 的 Provider trait
  - 不能引入新的 TUI 框架（保持 ratatui）
  - 不能删除现有 TUI 组件

  **Recommended Agent Profile**:
  - **Category**: `deep`
    - Reason: 需要深入理解 TUI 架构和流式处理
  - **Skills**: [`frontend-ui-ux`]
    - `frontend-ui-ux`: UI/UX 专家，确保用户体验

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (与 Task 5, 6 并行)
  - **Blocks**: Tasks 6, 9
  - **Blocked By**: Task 1

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/app.rs` - App 主结构和消息处理
  - `crates/claw-tui/src/ui.rs` - 渲染逻辑
  - `src/main.rs:197-220` - CLI 流式响应示例

  **API/Type References**:
  - `crates/claw-api/src/types.rs:ChatRequest` - 请求类型
  - `crates/claw-api/src/types.rs:Response` - 响应类型

  **WHY Each Reference Matters**:
  - `app.rs`: 理解当前 TUI 架构
  - `main.rs:197-220`: 学习流式响应处理模式
  - `ChatRequest/Response`: 理解数据流

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: TUI 流式响应支持
    Tool: Bash
    Preconditions: Task 1 完成
    Steps:
      1. 运行 `grep -n "stream\|Stream\|SSE" crates/claw-tui/src/app.rs`
      2. 确认有流式处理逻辑
      3. 运行 `cargo test -p claw-tui`
    Expected Result: 流式处理逻辑存在，测试通过
    Failure Indicators: 无流式处理，或测试失败
    Evidence: .sisyphus/evidence/task-4-tui-streaming.txt

  Scenario: TUI 消息显示
    Tool: Bash
    Preconditions: TUI 代码存在
    Steps:
      1. 运行 `grep -n "Message\|message" crates/claw-tui/src/ui.rs`
      2. 确认有消息渲染逻辑
    Expected Result: 消息渲染存在
    Failure Indicators: 无消息渲染代码
    Evidence: .sisyphus/evidence/task-4-tui-message.txt
  ```

  **Commit**: YES (与 Task 5, 6 合并)
  - Message: `fix(tui): verify and fix streaming response`
  - Files: `crates/claw-tui/src/*`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 5. TUI Runtime 集成验证

  **What to do**:
  - 检查 `crates/claw-tui/src/app.rs` 是否调用 `claw-runtime` 的 Agent
  - 验证 TUI 能实际发送消息给 LLM 并接收响应
  - 如果缺失，实现 Agent 调用集成
  - 运行 `cargo test -p claw-tui` 验证

  **Must NOT do**:
  - 不能引入 claw-runtime 作为直接依赖（通过 trait 接口）
  - 不能修改 claw-api 的 Provider trait
  - 不能硬编码 API key

  **Recommended Agent Profile**:
  - **Category**: `deep`
    - Reason: 需要理解 Runtime 和 TUI 的集成点
  - **Skills**: [`rust-quality-assurance`]
    - `rust-quality-assurance`: 确保集成质量

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (与 Task 4, 6 并行)
  - **Blocks**: Tasks 6, 9
  - **Blocked By**: Task 1

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/app.rs` - App 结构
  - `src/main.rs:128-166` - CLI Provider 创建逻辑
  - `crates/claw-runtime/src/agent.rs:Agent` - Agent 结构

  **API/Type References**:
  - `crates/claw-api/src/traits.rs:Provider` - Provider trait
  - `crates/claw-api/src/traits.rs:Memory` - Memory trait

  **WHY Each Reference Matters**:
  - `main.rs:128-166`: 学习 Provider 创建模式
  - `agent.rs:Agent`: 理解 Agent 接口
  - `Provider/Memory`: 理解 trait 接口

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: TUI Runtime 集成
    Tool: Bash
    Preconditions: Task 1 完成
    Steps:
      1. 运行 `grep -n "Provider\|Agent\|Runtime" crates/claw-tui/src/app.rs`
      2. 确认有 Provider/Agent 调用
      3. 运行 `cargo test -p claw-tui`
    Expected Result: Runtime 集成存在，测试通过
    Failure Indicators: 无集成代码，或测试失败
    Evidence: .sisyphus/evidence/task-5-tui-runtime.txt

  Scenario: TUI 配置加载
    Tool: Bash
    Preconditions: TUI 代码存在
    Steps:
      1. 运行 `grep -n "Config\|config" crates/claw-tui/src/app.rs`
      2. 确认有配置加载逻辑
    Expected Result: 配置加载存在
    Failure Indicators: 无配置加载代码
    Evidence: .sisyphus/evidence/task-5-tui-config.txt
  ```

  **Commit**: YES (与 Task 4, 6 合并)
  - Message: `fix(tui): verify runtime integration`
  - Files: `crates/claw-tui/src/*`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 6. TUI 错误处理验证

  **What to do**:
  - 检查 `crates/claw-tui/src/error.rs` 的错误类型定义
  - 验证错误处理是否覆盖：网络错误、API 错误、解析错误
  - 如果缺失，补充错误处理逻辑
  - 运行 `cargo test -p claw-tui` 验证

  **Must NOT do**:
  - 不能删除现有错误类型
  - 不能使用 `unwrap()` 在生产代码中
  - 不能忽略错误（必须处理或传播）

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 错误处理验证，相对直接
  - **Skills**: [`rust-quality-assurance`]
    - `rust-quality-assurance`: 检查错误处理质量

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (与 Task 4, 5 并行)
  - **Blocks**: Task 9
  - **Blocked By**: Tasks 4, 5

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/error.rs` - 错误类型定义
  - `crates/claw-providers/src/error.rs` - Provider 错误处理示例

  **API/Type References**:
  - `crates/claw-tui/src/error.rs:TuiError` - TUI 错误类型

  **WHY Each Reference Matters**:
  - `error.rs`: 理解当前错误类型
  - `providers/error.rs`: 学习错误处理模式

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: TUI 错误处理完整
    Tool: Bash
    Preconditions: TUI 代码存在
    Steps:
      1. 运行 `grep -n "unwrap()" crates/claw-tui/src/*.rs | grep -v test`
      2. 确认无 unwrap() 在生产代码中
      3. 运行 `cargo test -p claw-tui`
    Expected Result: 无 unwrap()，测试通过
    Failure Indicators: 有 unwrap() 或测试失败
    Evidence: .sisyphus/evidence/task-6-tui-error.txt

  Scenario: 错误类型覆盖
    Tool: Bash
    Preconditions: error.rs 存在
    Steps:
      1. 运行 `grep -n "enum\|struct" crates/claw-tui/src/error.rs`
      2. 确认有错误类型定义
    Expected Result: 错误类型存在
    Failure Indicators: 无错误类型
    Evidence: .sisyphus/evidence/task-6-tui-error-types.txt
  ```

  **Commit**: YES (与 Task 4, 5 合并)
  - Message: `fix(tui): improve error handling`
  - Files: `crates/claw-tui/src/*`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 7. 测试覆盖率报告

  **What to do**:
  - 运行 `cargo test --workspace` 收集所有测试结果
  - 统计每个 crate 的测试数量
  - 生成测试覆盖率报告（如果 tarpaulin 可用）
  - 保存报告到 `.sisyphus/evidence/test-coverage.md`

  **Must NOT do**:
  - 不能修改任何源代码
  - 不能删除任何测试

  **Recommended Agent Profile**:
  - **Category**: `quick`
    - Reason: 简单的测试运行和报告生成
  - **Skills**: [`rust-test-driven`]
    - `rust-test-driven`: 测试覆盖率分析

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (与 Task 8, 9 并行)
  - **Blocks**: Task 9
  - **Blocked By**: Task 3

  **References**:

  **Pattern References**:
  - `scripts/test-coverage.ps1` - 现有覆盖率脚本

  **WHY Each Reference Matters**:
  - `test-coverage.ps1`: 学习现有覆盖率工具

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 测试覆盖率报告生成
    Tool: Bash
    Preconditions: 所有测试通过
    Steps:
      1. 运行 `cargo test --workspace 2>&1`
      2. 统计测试数量
      3. 生成报告文件
    Expected Result: 报告存在，包含测试统计
    Failure Indicators: 报告缺失或测试失败
    Evidence: .sisyphus/evidence/test-coverage.md
  ```

  **Commit**: NO

- [x] 8. 硬编码问题扫描

  **What to do**:
  - 扫描所有 crate 中的硬编码问题
  - 检查：TODO、hardcoded、magic number、unwrap()
  - 生成问题清单到 `.sisyphus/evidence/hardcode-scan.md`
  - 标记严重程度

  **Must NOT do**:
  - 不能修改任何源代码
  - 不能删除任何 TODO

  **Recommended Agent Profile**:
  - **Category**: `quick`
    - Reason: 简单的代码扫描
  - **Skills**: [`rust-quality-assurance`]
    - `rust-quality-assurance`: 硬编码检测

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (与 Task 7, 9 并行)
  - **Blocks**: Task 9
  - **Blocked By**: Task 1

  **References**:

  **Pattern References**:
  - `.sisyphus/evidence/quality-analysis.md` - 早期质量报告

  **WHY Each Reference Matters**:
  - `quality-analysis.md`: 对比早期问题清单

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 硬编码扫描完成
    Tool: Bash
    Preconditions: 代码库存在
    Steps:
      1. 运行 `grep -rn "TODO\|hardcoded\|magic" crates/`
      2. 统计问题数量
      3. 生成报告
    Expected Result: 报告存在，包含问题清单
    Failure Indicators: 报告缺失
    Evidence: .sisyphus/evidence/hardcode-scan.md
  ```

  **Commit**: NO

- [x] 9. 质量验证报告生成

  **What to do**:
  - 汇总 Task 7 和 Task 8 的结果
  - 运行 `cargo clippy --workspace` 检查代码质量
  - 生成综合质量验证报告
  - 保存到 `.sisyphus/evidence/quality-verification.md`

  **Must NOT do**:
  - 不能修改任何源代码
  - 不能跳过任何检查

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要汇总和分析多个数据源
  - **Skills**: [`rust-quality-assurance`]
    - `rust-quality-assurance`: 质量报告生成

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 3 (最后执行)
  - **Blocks**: F1-F4
  - **Blocked By**: Tasks 7, 8

  **References**:

  **Pattern References**:
  - `.sisyphus/evidence/quality-analysis.md` - 早期质量报告
  - `.sisyphus/evidence/quality-summary.md` - 早期质量总结

  **WHY Each Reference Matters**:
  - 早期报告: 对比改进情况

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 质量验证报告生成
    Tool: Bash
    Preconditions: Task 7, 8 完成
    Steps:
      1. 运行 `cargo clippy --workspace 2>&1`
      2. 汇总测试覆盖率和硬编码扫描结果
      3. 生成综合报告
    Expected Result: 报告存在，包含质量指标
    Failure Indicators: 报告缺失或 clippy 有警告
    Evidence: .sisyphus/evidence/quality-verification.md
  ```

  **Commit**: YES
  - Message: `docs: add quality verification evidence`
  - Files: `.sisyphus/evidence/*`
  - Pre-commit: 无

---

## Final Verification Wave

> 4 个审查代理并行运行。全部必须通过。展示结果给用户获取确认。

- [x] F1. **计划合规审计** — `oracle`
  阅读计划。对每个 "Must Have"：验证实现存在。对每个 "Must NOT Have"：搜索禁止模式。检查证据文件。
  输出: `Must Have [N/N] | Must NOT Have [N/N] | Tasks [N/N] | VERDICT: APPROVE/REJECT`

- [x] F2. **代码质量审查** — `unspecified-high`
  运行 `cargo test --workspace` + `cargo clippy`。审查所有变更文件：检查 `as any`、空 catch、console.log、注释代码、未使用导入。
  输出: `Build [PASS/FAIL] | Tests [N pass/N fail] | VERDICT`

- [x] F3. **真实 QA 执行** — `unspecified-high`
  从干净状态开始。执行每个 QA 场景。测试跨任务集成。保存到 `.sisyphus/evidence/final-qa/`。
  输出: `Scenarios [N/N pass] | Integration [N/N] | VERDICT`

- [x] F4. **范围保真检查** — `deep`
  对每个任务：读 "What to do"，读实际 diff。验证 1:1。检查 "Must NOT do" 合规。
  输出: `Tasks [N/N compliant] | VERDICT`

---

## Commit Strategy

| 任务 | 提交信息 | 文件 | 预提交检查 |
|------|----------|------|------------|
| 1 | `chore: initial commit with verified codebase` | 所有文件 | `cargo test --workspace` |
| 2 | `feat(memory): enable fastembed by default` | Cargo.toml, vector.rs | `cargo test -p claw-memory` |
| 3 | `test(memory): add vector end-to-end test chain` | tests/vector_chain.rs | `cargo test --test vector_chain` |
| 4-6 | `fix(tui): verify and fix streaming/runtime` | claw-tui/src/* | `cargo test -p claw-tui` |
| 7-9 | `docs: add quality verification evidence` | .sisyphus/evidence/* | 无 |

---

## Success Criteria

### 验证命令
```bash
git log --oneline -5                    # 期望: 有提交历史
cargo test --workspace 2>&1            # 期望: 430+ tests passed
cargo clippy --workspace 2>&1          # 期望: 0 warnings
cargo test -p claw-memory --features fastembed  # 期望: fastembed 测试通过
ls .sisyphus/evidence/                  # 期望: 验证报告存在
```

### 最终清单
- [x] Git 基线建立
- [x] fastembed 默认启用
- [x] 端到端向量测试通过
- [x] TUI 功能验证完成
- [x] 质量验证报告生成
- [x] 所有 "Must Have" 存在
- [x] 所有 "Must NOT Have" 不存在
