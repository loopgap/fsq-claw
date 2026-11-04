# TUI 全面改进计划

## TL;DR

> **Quick Summary**: 重构 Claw TUI 架构，从"空壳"升级为完整的现代 TUI 界面。统一 App 结构，集成已有的 MultiPanelLayout/MemoryBrowser/ToolCallVisualizer，注入 Runtime 依赖，实现异步事件循环、引导系统、帮助系统、安全审查和异常处理。
> 
> **Deliverables**:
> - 统一的 App 状态结构（集成所有组件）
> - 现代 TUI 交互（Lazygit 风格面板导航 + 快捷键）
> - Runtime 集成（Provider/Memory/Tools 注入）
> - 异步 streaming 响应渲染
> - 引导系统（欢迎屏幕、上下文帮助）
> - 完善的错误处理和安全确认机制
> - 全面的测试覆盖
> 
> **Estimated Effort**: Large
> **Parallel Execution**: YES - 3 waves
> **Critical Path**: Task 1 → Task 2 → Task 3 → Task 4 → Task 9 → F1-F4

---

## Context

### Original Request
用户反馈："当前体验较差，整个用户交互与引导不足，ui/ux极度缺乏，tui几乎完全没实习。深入探索各类极轻量化与丰富的tui进行完整的完善与设计完整的交互逻辑与引导逻辑还有全面的安全审查与纠错，异常处理"

### Interview Summary
**Key Discussions**:
- **依赖策略**: 可适度添加轻量依赖（tui-textarea, unicode-width）
- **测试策略**: 为新增 UI 组件编写测试（ratatui TestBackend）
- **Runtime 集成**: TUI 需要能实际发送消息给 LLM、执行工具、查询记忆
- **交互模式**: 现代 TUI 风格（如 Lazygit 的面板切换 + 快捷键）

**Research Findings**:
- **架构断层**: ui.rs 和 layout.rs 是平行宇宙，组件未连接到 Runtime
- **已有基础设施**: MultiPanelLayout（16 tests）、MemoryBrowser（24 tests）、ToolCallVisualizer（21 tests）均已实现但未集成
- **Agent 使用 Arc<dyn Provider>` + `Vec<Arc<dyn Tool>>` 模式
- **Provider::stream_chat() 返回 `Box<dyn Stream<Item = Result<StreamChunk>>>`**

### Metis Review
**Identified Gaps** (addressed):
- TUI 与 Agent 的交互模式 → 通过 Agent::process() 调用，tool_calls 实时显示
- 现有 64 个测试的处理 → 重构后更新测试，保持兼容
- 错误处理策略 → Toast 通知 + 状态栏 + 确认对话框
- Streaming 渲染策略 → Token-by-token 渲染，自动滚动
- Terminal 兼容性 → 最小 80x24，Unicode 支持

---

## Work Objectives

### Core Objective
将 Claw TUI 从"空壳"升级为完整的现代 TUI 界面，集成 Runtime，提供优秀的用户体验。

### Concrete Deliverables
- 重构后的 `app.rs`（集成所有组件和 Runtime 依赖）
- 统一的渲染系统（`ui.rs` 使用 `layout.rs` 的 MultiPanelLayout）
- 异步事件循环（处理 streaming 响应和后台任务）
- 现代交互系统（面板导航、快捷键、帮助）
- 引导系统（欢迎屏幕、上下文帮助）
- 完善的错误处理（TuiError 扩展、Toast 通知）
- 安全确认机制（危险工具执行前确认）
- 测试覆盖（新增组件的 TestBackend 测试）

### Definition of Done
- [ ] `cargo test -p claw-tui` — 所有测试通过
- [ ] `cargo clippy -p claw-tui` — 无 warning
- [ ] `cargo check --all-targets` — 编译通过
- [ ] TUI 能实际发送消息给 LLM 并显示 streaming 响应
- [ ] 面板切换快捷键（Tab/Shift-Tab）工作正常
- [ ] 帮助系统（`?`）显示所有快捷键
- [ ] 错误消息在状态栏中显示（不是 panic）

### Must Have
- 统一的 App 结构（集成 MultiPanelLayout/MemoryBrowser/ToolCallVisualizer）
- Runtime 依赖注入（Provider/Memory/Tools）
- 异步事件循环（tokio + crossterm）
- 现代 TUI 交互（Lazygit 风格）
- 引导系统和帮助系统
- 错误处理和安全确认
- 测试覆盖

### Must NOT Have (Guardrails)
- **不能修改 `claw-api` 的 trait 定义** — TUI 是消费者
- **不能引入 `claw-runtime` 作为直接依赖** — 通过 trait 对象注入
- **不能引入重量级依赖**（数据库驱动、HTTP 客户端）
- **不能实现完整的 Markdown 渲染** — 只需基本代码块高亮
- **不能实现主题系统** — 先用固定配色
- **不能实现插件系统** — V2 的事
- **不能实现完整的日志面板** — 只需基本状态信息

---

## Verification Strategy

> **ZERO HUMAN INTERVENTION** — ALL verification is agent-executed. No exceptions.

### Test Decision
- **Infrastructure exists**: YES (ratatui TestBackend)
- **Automated tests**: YES (Tests-after)
- **Framework**: ratatui TestBackend + tokio::test
- **Test Pattern**: 每个组件的渲染和逻辑测试

### QA Policy
Every task MUST include agent-executed QA scenarios.
Evidence saved to `.sisyphus/evidence/task-{N}-{scenario-slug}.{ext}`.

- **TUI 渲染**: 使用 ratatui TestBackend 验证渲染输出
- **交互逻辑**: 使用 crossterm 事件模拟
- **异步逻辑**: 使用 tokio::test 测试异步行为
- **集成测试**: 使用 mock Provider/Tool/Memory 测试完整流程

---

## Execution Strategy

### Parallel Execution Waves

```
Wave 1 (Foundation - 基础架构):
├── Task 1: 基础准备（错误类型 + 依赖 + Mock）[quick]
├── Task 2: 架构重构（App结构 + 渲染系统）[deep]

Wave 2 (Core - 核心功能):
├── Task 3: 异步事件循环 [deep]
├── Task 4: Chat 面板（消息 + 输入 + streaming）[deep]
├── Task 5: 侧边栏面板（Memory + Tools）[unspecified-high]

Wave 3 (UX - 交互体验):
├── Task 6: 面板导航 + 帮助系统 [quick]
├── Task 7: UX 系统（引导 + Toast + 命令）[unspecified-high]
├── Task 8: 安全与健壮性 [unspecified-high]
├── Task 9: Runtime 集成 [deep]

Wave FINAL (After ALL tasks — 4 parallel reviews, then user okay):
├── Task F1: Plan compliance audit (oracle)
├── Task F2: Code quality review (unspecified-high)
├── Task F3: Real manual QA (unspecified-high)
├── Task F4: Scope fidelity check (deep)
-> Present results -> Get explicit user okay

Critical Path: Task 1 → Task 2 → Task 3 → Task 4 → Task 9 → F1-F4 → user okay
Parallel Speedup: ~50% faster than sequential
Max Concurrent: 4 (Wave 2)
```

### Dependency Matrix

| Task | Depends On | Blocks |
|------|------------|--------|
| 1 | - | 2, 3, 4, 5 |
| 2 | 1 | 3, 4, 5, 6 |
| 3 | 1, 2 | 4, 5, 6, 7, 8, 9 |
| 4 | 1, 2, 3 | 6, 7, 8, 9 |
| 5 | 1, 2 | 6, 7, 8, 9 |
| 6 | 2, 4, 5 | 7, 8 |
| 7 | 6 | 8, 9 |
| 8 | 7 | 9 |
| 9 | 3, 8 | F1-F4 |
| F1-F4 | 9 | - |

### Agent Dispatch Summary

- **Wave 1**: 2 tasks — T1→`quick`, T2→`deep`
- **Wave 2**: 3 tasks — T3→`deep`, T4→`deep`, T5→`unspecified-high`
- **Wave 3**: 4 tasks — T6→`quick`, T7→`unspecified-high`, T8→`unspecified-high`, T9→`deep`
- **FINAL**: 4 tasks — F1→`oracle`, F2→`unspecified-high`, F3→`unspecified-high`, F4→`deep`

---

## TODOs

- [x] 1. 基础准备（错误类型 + 依赖 + Mock）

  **What to do**:
  - 扩展 `crates/claw-tui/src/error.rs`，添加 Config/Provider/Tool/Memory/Timeout/Cancelled/Channel 等错误变体
  - 更新 `crates/claw-tui/Cargo.toml`，添加 tui-textarea、unicode-width、tokio sync/macros、futures 依赖
  - 创建 `crates/claw-tui/src/mock.rs`，实现 MockProvider、MockTool、MockMemory
  - 更新 `crates/claw-tui/src/lib.rs` 导出 mock 模块
  - 为所有新增代码编写测试

  **Must NOT do**:
  - 不能修改 `claw-api` 的 trait 定义
  - 不能引入重量级依赖

  **Recommended Agent Profile**:
  - **Category**: `quick`
    - Reason: 简单的类型扩展、依赖添加和 Mock 实现
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Task 2)
  - **Blocks**: Tasks 2, 3, 4, 5
  - **Blocked By**: None

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/error.rs:1-13` — 当前错误类型，只有 Io 和 Render 两个变体
  - `crates/claw-tui/Cargo.toml` — 当前依赖配置
  - `crates/claw-api/src/provider.rs:38-71` — MockProvider 示例实现
  - `crates/claw-api/src/tool.rs:39-58` — MockTool 示例实现

  **API/Type References**:
  - `crates/claw-api/src/error.rs:ClawError` — 需要为每种 ClawError 变体实现 From 转换
  - `crates/claw-api/src/memory.rs:Memory` — Memory trait 定义

  **WHY Each Reference Matters**:
  - `error.rs` 是当前需要扩展的文件
  - `Cargo.toml` 是当前需要添加依赖的文件
  - `provider.rs` 和 `tool.rs` 已经有 Mock 示例，可以直接参考

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 基础准备编译通过
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `cargo check -p claw-tui`
      2. 检查输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-1-compile-check.txt

  Scenario: 测试通过
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 运行 `cargo test -p claw-tui`
      2. 检查所有测试通过
    Expected Result: 所有测试通过
    Evidence: .sisyphus/evidence/task-1-test-results.txt
  ```

  **Commit**: YES
  - Message: `refactor(tui): 基础准备（错误类型 + 依赖 + Mock）`
  - Files: `crates/claw-tui/src/error.rs`, `crates/claw-tui/Cargo.toml`, `crates/claw-tui/src/mock.rs`, `crates/claw-tui/src/lib.rs`
  - Pre-commit: `cargo check -p claw-tui`

- [x] 2. 架构重构（App结构 + 渲染系统）

  **What to do**:
  - 扩展 `crates/claw-tui/src/app.rs` 的 App 结构体，集成 MultiPanelLayout、MemoryBrowser、ToolCallVisualizer
  - 添加 Runtime 依赖字段（provider、memory、tools）
  - 添加异步通道（event_tx、event_rx）和 TuiEvent 枚举
  - 重构 `crates/claw-tui/src/ui.rs`，使用 App 中的 MultiPanelLayout
  - 实现面板切换渲染和焦点指示器
  - 更新状态栏显示当前面板和快捷键提示
  - 保持现有测试兼容

  **Must NOT do**:
  - 不能删除现有的公共方法
  - 不能修改 `claw-api` 的 trait

  **Recommended Agent Profile**:
  - **Category**: `deep`
    - Reason: 复杂的架构重构，需要理解多个组件的集成
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Task 1)
  - **Blocks**: Tasks 3, 4, 5, 6
  - **Blocked By**: Task 1

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/app.rs:7-24` — 当前 App 结构体
  - `crates/claw-tui/src/layout.rs:84-94` — MultiPanelLayout 结构体
  - `crates/claw-tui/src/layout.rs:176-192` — MultiPanelLayout::render() 方法
  - `crates/claw-tui/src/memory_browser.rs:7-22` — MemoryBrowser 结构体
  - `crates/claw-tui/src/tool_viz.rs:102-107` — ToolCallVisualizer 结构体
  - `crates/claw-runtime/src/agent.rs:30-37` — Agent 使用 Arc 模式

  **API/Type References**:
  - `crates/claw-api/src/provider.rs:Provider` — Provider trait
  - `crates/claw-api/src/memory.rs:Memory` — Memory trait
  - `crates/claw-api/src/tool.rs:Tool` — Tool trait

  **WHY Each Reference Matters**:
  - `app.rs` 是需要扩展的核心文件
  - `layout.rs`, `memory_browser.rs`, `tool_viz.rs` 是需要集成的组件
  - `agent.rs` 展示了如何使用 Arc 包装 trait 对象

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 架构重构编译通过
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `cargo check -p claw-tui`
      2. 检查输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-2-compile-check.txt

  Scenario: 现有测试仍然通过
    Tool: Bash
    Preconditions: 测试已更新
    Steps:
      1. 运行 `cargo test -p claw-tui`
      2. 检查所有测试通过
    Expected Result: 所有测试通过
    Evidence: .sisyphus/evidence/task-2-test-results.txt

  Scenario: 面板渲染正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 使用 TestBackend 创建终端
      2. 创建 App 实例
      3. 调用 render() 函数
      4. 验证渲染输出包含面板标题
    Expected Result: 渲染输出正确显示面板
    Evidence: .sisyphus/evidence/task-2-render-test.txt
  ```

  **Commit**: YES
  - Message: `refactor(tui): 架构重构（App结构 + 渲染系统）`
  - Files: `crates/claw-tui/src/app.rs`, `crates/claw-tui/src/ui.rs`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 3. 异步事件循环

  **What to do**:
  - 重构 `src/main.rs` 的 `run_tui()` 函数
  - 使用 tokio::spawn 处理异步任务（streaming 响应、工具执行）
  - 使用 mpsc channel 在异步任务和 TUI 事件循环之间通信
  - 实现 TuiEvent 事件处理
  - 处理 crossterm 事件和 TuiEvent 的合并
  - 实现优雅的关闭机制
  - 实现终端 resize 处理
  - 实现 Ctrl+C 中断处理

  **Must NOT do**:
  - 不能引入死锁风险
  - 不能阻塞 TUI 事件循环

  **Recommended Agent Profile**:
  - **Category**: `deep`
    - Reason: 复杂的异步编程，需要理解 tokio 和 crossterm 的交互
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (with Tasks 4, 5)
  - **Blocks**: Tasks 4, 5, 6, 7, 8, 9
  - **Blocked By**: Tasks 1, 2

  **References**:

  **Pattern References**:
  - `src/main.rs:443-460` — 当前 run_tui() 函数，同步事件循环
  - `crates/claw-tui/src/app.rs:TuiEvent` — TuiEvent 枚举（Task 2 添加）
  - `crates/claw-tui/src/layout.rs:128-131` — MultiPanelLayout::resize() 方法

  **External References**:
  - tokio::sync::mpsc — 异步通道
  - crossterm::event::EventStream — 事件流

  **WHY Each Reference Matters**:
  - `run_tui()` 是需要重构的核心函数
  - 需要理解 tokio 和 crossterm 的集成方式

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 异步事件循环编译通过
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `cargo check --all-targets`
      2. 检查输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-3-compile-check.txt

  Scenario: 事件循环能处理输入
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 编写测试模拟用户输入
      2. 验证事件循环能正确处理
    Expected Result: 事件循环正确处理输入
    Evidence: .sisyphus/evidence/task-3-event-test.txt
  ```

  **Commit**: YES
  - Message: `refactor(tui): 实现异步事件循环`
  - Files: `src/main.rs`, `crates/claw-tui/src/app.rs`
  - Pre-commit: `cargo check --all-targets`

- [x] 4. Chat 面板（消息 + 输入 + streaming）

  **What to do**:
  - 创建 `crates/claw-tui/src/panels/chat.rs`
  - 实现 ChatPanel 结构体
  - 实现消息显示（支持不同角色的颜色）
  - 实现输入区域（使用 tui-textarea 支持多行输入）
  - 实现消息发送逻辑（通过 Provider::stream_chat）
  - 实现 streaming 响应的逐 token 渲染
  - 实现自动滚动（用户滚动时暂停）
  - 实现面板导航（Tab/Shift-Tab）
  - 更新 ui.rs 使用 ChatPanel

  **Must NOT do**:
  - 不能实现完整的 Markdown 渲染
  - 不能阻塞 TUI 事件循环

  **Recommended Agent Profile**:
  - **Category**: `deep`
    - Reason: 复杂的面板实现，需要集成 Provider 和异步渲染
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (with Tasks 3, 5)
  - **Blocks**: Tasks 6, 7, 8, 9
  - **Blocked By**: Tasks 1, 2, 3

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/ui.rs:49-78` — 当前 render_messages() 函数
  - `crates/claw-tui/src/app.rs:107-138` — 当前 handle_insert_mode() 函数
  - `crates/claw-api/src/provider.rs:20-23` — Provider::stream_chat() 返回类型

  **External References**:
  - `tui-textarea` crate — 多行文本输入
  - `futures::StreamExt` — Stream 处理

  **WHY Each Reference Matters**:
  - `render_messages()` 展示了当前的消息渲染逻辑
  - `handle_insert_mode()` 展示了输入处理逻辑
  - `Provider::stream_chat()` 是发送消息的核心 API

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: Chat 面板编译通过
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `cargo check -p claw-tui`
      2. 检查输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-4-compile-check.txt

  Scenario: 消息显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 使用 TestBackend 创建终端
      2. 添加测试消息
      3. 渲染 ChatPanel
      4. 验证消息显示
    Expected Result: 消息正确显示
    Evidence: .sisyphus/evidence/task-4-message-render.txt

  Scenario: 输入处理正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 模拟用户输入
      2. 验证输入正确处理
    Expected Result: 输入正确处理
    Evidence: .sisyphus/evidence/task-4-input-test.txt
  ```

  **Commit**: YES
  - Message: `feat(tui): 实现 Chat 面板`
  - Files: `crates/claw-tui/src/panels/chat.rs`, `crates/claw-tui/src/ui.rs`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 5. 侧边栏面板（Memory + Tools）

  **What to do**:
  - 创建 `crates/claw-tui/src/panels/memory.rs`
  - 创建 `crates/claw-tui/src/panels/tools.rs`
  - 实现 MemoryPanel，集成 MemoryBrowser 的数据层
  - 实现 ToolsPanel，集成 ToolCallVisualizer 的数据层
  - 实现记忆列表显示（使用 Table widget）
  - 实现工具调用历史显示和状态指示器
  - 实现搜索和过滤界面
  - 更新 ui.rs 使用这两个面板

  **Must NOT do**:
  - 不能实现完整的记忆编辑功能
  - 不能引入新的依赖

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要集成两个组件并实现复杂的 UI
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (with Tasks 3, 4)
  - **Blocks**: Tasks 6, 7, 8, 9
  - **Blocked By**: Tasks 1, 2

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/memory_browser.rs:7-22` — MemoryBrowser 结构体
  - `crates/claw-tui/src/memory_browser.rs:51-301` — MemoryBrowser 的所有方法
  - `crates/claw-tui/src/tool_viz.rs:102-107` — ToolCallVisualizer 结构体
  - `crates/claw-tui/src/tool_viz.rs:109-303` — ToolCallVisualizer 的所有方法

  **API/Type References**:
  - `crates/claw-api/src/memory.rs:MemoryEntry` — 记忆条目类型
  - `crates/claw-api/src/tool.rs:Tool` — Tool trait

  **WHY Each Reference Matters**:
  - `memory_browser.rs` 和 `tool_viz.rs` 是需要集成的核心组件
  - 需要理解数据结构以正确显示

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 侧边栏面板编译通过
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `cargo check -p claw-tui`
      2. 检查输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-5-compile-check.txt

  Scenario: 记忆列表显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 使用 TestBackend 创建终端
      2. 添加测试记忆
      3. 渲染 MemoryPanel
      4. 验证记忆列表显示
    Expected Result: 记忆列表正确显示
    Evidence: .sisyphus/evidence/task-5-memory-list.txt

  Scenario: 工具调用显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 使用 TestBackend 创建终端
      2. 添加测试工具调用
      3. 渲染 ToolsPanel
      4. 验证工具调用显示
    Expected Result: 工具调用正确显示
    Evidence: .sisyphus/evidence/task-5-tools-list.txt
  ```

  **Commit**: YES
  - Message: `feat(tui): 实现侧边栏面板（Memory + Tools）`
  - Files: `crates/claw-tui/src/panels/memory.rs`, `crates/claw-tui/src/panels/tools.rs`, `crates/claw-tui/src/ui.rs`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 6. 面板导航 + 帮助系统

  **What to do**:
  - 创建 `crates/claw-tui/src/navigation.rs`
  - 创建 `crates/claw-tui/src/help.rs`
  - 实现面板切换逻辑（Tab 下一个，Shift-Tab 上一个）
  - 实现面板快捷键（1-4 直接跳转）
  - 实现侧边栏切换（B 键）
  - 实现帮助界面显示（模态对话框）
  - 实现上下文敏感帮助（根据当前面板显示相关帮助）
  - 更新 App 的键盘处理（? 键触发帮助）

  **Must NOT do**:
  - 不能修改现有的面板定义
  - 不能引入新的依赖

  **Recommended Agent Profile**:
  - **Category**: `quick`
    - Reason: 简单的导航和帮助逻辑
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (with Tasks 7, 8, 9)
  - **Blocks**: Tasks 7, 8
  - **Blocked By**: Tasks 2, 4, 5

  **References**:

  **Pattern References**:
  - `crates/claw-tui/src/layout.rs:39-56` — Panel::next() 和 Panel::prev() 方法
  - `crates/claw-tui/src/layout.rs:107-125` — MultiPanelLayout 的面板切换方法
  - `crates/claw-tui/src/app.rs:76-104` — 当前 handle_normal_mode() 函数

  **WHY Each Reference Matters**:
  - `layout.rs` 已经实现了面板切换逻辑，需要在 App 中使用
  - `handle_normal_mode()` 需要添加面板切换快捷键

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 面板切换工作正常
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 创建 App 实例
      2. 模拟 Tab 键
      3. 验证面板切换到下一个
      4. 模拟 Shift-Tab 键
      5. 验证面板切换到上一个
    Expected Result: 面板切换正确
    Evidence: .sisyphus/evidence/task-6-panel-switch.txt

  Scenario: 帮助界面显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 创建 App 实例
      2. 模拟按 ? 键
      3. 验证帮助界面显示
      4. 验证包含所有快捷键
    Expected Result: 帮助界面正确显示
    Evidence: .sisyphus/evidence/task-6-help-display.txt
  ```

  **Commit**: YES
  - Message: `feat(tui): 实现面板导航和帮助系统`
  - Files: `crates/claw-tui/src/navigation.rs`, `crates/claw-tui/src/help.rs`, `crates/claw-tui/src/app.rs`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 7. UX 系统（引导 + Toast + 命令）

  **What to do**:
  - 创建 `crates/claw-tui/src/welcome.rs`
  - 创建 `crates/claw-tui/src/toast.rs`
  - 创建 `crates/claw-tui/src/commands.rs`
  - 实现欢迎屏幕（显示 Logo、版本、快速入门）
  - 实现首次启动检测（检查配置文件是否存在）
  - 实现 Toast 通知系统（Info、Success、Warning、Error）
  - 实现命令系统扩展（:model、:memory、:tool）
  - 实现命令历史（上下箭头）
  - 实现命令自动补全（Tab 键）
  - 更新 App 集成这些系统

  **Must NOT do**:
  - 不能实现完整的配置向导
  - 不能修改配置文件格式

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要实现多个 UX 系统
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (with Tasks 6, 8, 9)
  - **Blocks**: Tasks 8, 9
  - **Blocked By**: Task 6

  **References**:

  **Pattern References**:
  - `crates/claw-config/src/config.rs` — 配置文件结构
  - `crates/claw-tui/src/app.rs:164-188` — 当前 execute_command() 函数
  - `crates/claw-tui/src/ui.rs` — 渲染系统

  **WHY Each Reference Matters**:
  - 需要理解配置文件结构以检测首次启动
  - 需要扩展现有的命令处理逻辑

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 欢迎屏幕显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 创建 App 实例（无配置文件）
      2. 渲染欢迎屏幕
      3. 验证显示 Logo 和快速入门
    Expected Result: 欢迎屏幕正确显示
    Evidence: .sisyphus/evidence/task-7-welcome-screen.txt

  Scenario: Toast 显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 创建 ToastManager 实例
      2. 添加 Toast
      3. 渲染 Toast
      4. 验证 Toast 显示
    Expected Result: Toast 正确显示
    Evidence: .sisyphus/evidence/task-7-toast-display.txt

  Scenario: 命令解析正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 解析 ":model claude-3" 命令
      2. 验证解析结果
    Expected Result: 命令解析正确
    Evidence: .sisyphus/evidence/task-7-command-parse.txt
  ```

  **Commit**: YES
  - Message: `feat(tui): 实现 UX 系统（引导 + Toast + 命令）`
  - Files: `crates/claw-tui/src/welcome.rs`, `crates/claw-tui/src/toast.rs`, `crates/claw-tui/src/commands.rs`, `crates/claw-tui/src/app.rs`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 8. 安全与健壮性

  **What to do**:
  - 创建 `crates/claw-tui/src/safety.rs`
  - 实现 ConfirmationDialog 结构体
  - 实现确认对话框显示（模态）
  - 实现危险操作检测（bash 命令、文件删除等）
  - 实现确认/取消逻辑
  - 实现配置缺失降级策略
  - 实现 Provider 不可用错误处理
  - 更新 Tool 执行前检查 requires_confirmation()

  **Must NOT do**:
  - 不能实现完整的权限系统
  - 不能引入新的依赖

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要实现复杂的确认逻辑和错误处理
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (with Tasks 6, 7, 9)
  - **Blocks**: Task 9
  - **Blocked By**: Task 7

  **References**:

  **Pattern References**:
  - `crates/claw-api/src/tool.rs:23-25` — Tool::requires_confirmation() 方法
  - `crates/claw-api/src/provider.rs:14` — Provider::is_available() 方法
  - `src/main.rs:130-135` — 当前配置加载逻辑

  **WHY Each Reference Matters**:
  - `requires_confirmation()` 是判断是否需要确认的核心方法
  - `is_available()` 是检测 Provider 可用性的核心方法

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: 确认对话框显示正确
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 触发需要确认的操作
      2. 验证确认对话框显示
      3. 模拟确认
      4. 验证操作执行
    Expected Result: 确认对话框正确工作
    Evidence: .sisyphus/evidence/task-8-confirm-dialog.txt

  Scenario: 配置缺失时使用默认配置
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 删除配置文件
      2. 启动 TUI
      3. 验证使用默认配置
      4. 验证显示警告
    Expected Result: 配置缺失时正确降级
    Evidence: .sisyphus/evidence/task-8-config-missing.txt

  Scenario: Provider 不可用时显示错误
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. Mock Provider 返回不可用
      2. 启动 TUI
      3. 验证显示错误 Toast
      4. 验证提供重试选项
    Expected Result: Provider 不可用时正确处理
    Evidence: .sisyphus/evidence/task-8-provider-unavailable.txt
  ```

  **Commit**: YES
  - Message: `feat(tui): 实现安全与健壮性`
  - Files: `crates/claw-tui/src/safety.rs`, `crates/claw-tui/src/app.rs`, `src/main.rs`
  - Pre-commit: `cargo test -p claw-tui`

- [x] 9. Runtime 集成

  **What to do**:
  - 更新 `src/main.rs` 的 TUI 启动逻辑
  - 创建 Provider 实例（根据配置）
  - 创建 Memory 实例（SQLite）
  - 创建 Tools 实例（Bash, File, Glob, Grep, Fetch）
  - 注入到 App 结构体
  - 测试完整的消息发送流程
  - 运行完整测试套件

  **Must NOT do**:
  - 不能修改 claw-api 的 trait
  - 不能引入 claw-runtime 作为直接依赖

  **Recommended Agent Profile**:
  - **Category**: `deep`
    - Reason: 复杂的集成工作，需要理解多个 crate 的交互
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 3 (sequential, after Tasks 6, 7, 8)
  - **Blocks**: F1-F4
  - **Blocked By**: Tasks 3, 8

  **References**:

  **Pattern References**:
  - `src/main.rs:129-166` — 当前 Provider 创建逻辑
  - `src/main.rs:317-323` — 当前 Tools 创建逻辑
  - `src/main.rs:366-374` — 当前 Memory 创建逻辑
  - `crates/claw-runtime/src/agent.rs:40-54` — Agent::new() 示例

  **API/Type References**:
  - `crates/claw-api/src/provider.rs:Provider` — Provider trait
  - `crates/claw-api/src/memory.rs:Memory` — Memory trait
  - `crates/claw-api/src/tool.rs:Tool` — Tool trait

  **WHY Each Reference Matters**:
  - 需要理解如何创建 Provider/Memory/Tools 实例
  - 需要理解 Agent 如何使用这些依赖

  **Acceptance Criteria**:

  **QA Scenarios (MANDATORY):**

  ```
  Scenario: Runtime 集成编译通过
    Tool: Bash
    Preconditions: 代码已修改
    Steps:
      1. 运行 `cargo check --all-targets`
      2. 检查输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-9-compile-check.txt

  Scenario: 消息发送流程工作正常
    Tool: Bash
    Preconditions: 测试已编写
    Steps:
      1. 使用 Mock Provider
      2. 发送测试消息
      3. 验证收到响应
    Expected Result: 消息发送流程正确
    Evidence: .sisyphus/evidence/task-9-message-flow.txt

  Scenario: 完整测试套件通过
    Tool: Bash
    Preconditions: 所有测试已更新
    Steps:
      1. 运行 `cargo test -p claw-tui`
      2. 检查所有测试通过
    Expected Result: 所有测试通过
    Evidence: .sisyphus/evidence/task-9-test-results.txt
  ```

  **Commit**: YES
  - Message: `feat(tui): 集成 Runtime`
  - Files: `src/main.rs`, `crates/claw-tui/src/app.rs`
  - Pre-commit: `cargo test -p claw-tui`

---

## Final Verification Wave

> 4 review agents run in PARALLEL. ALL must APPROVE. Present consolidated results to user and get explicit "okay" before completing.

- [x] F1. **Plan Compliance Audit** — `oracle`
  Read the plan end-to-end. For each "Must Have": verify implementation exists (read file, curl endpoint, run command). For each "Must NOT Have": search codebase for forbidden patterns — reject with file:line if found. Check evidence files exist in .sisyphus/evidence/. Compare deliverables against plan.
  Output: `Must Have [N/N] | Must NOT Have [N/N] | Tasks [N/N] | VERDICT: APPROVE/REJECT`

- [x] F2. **Code Quality Review** — `unspecified-high`
  Run `cargo clippy -p claw-tui` + `cargo test -p claw-tui`. Review all changed files for: `unwrap()` in production code, empty catches, unused imports, dead code. Check AI slop: excessive comments, over-abstraction, generic names.
  Output: `Build [PASS/FAIL] | Clippy [PASS/FAIL] | Tests [N pass/N fail] | Files [N clean/N issues] | VERDICT`

- [x] F3. **Real Manual QA** — `unspecified-high`
  Start from clean state. Execute EVERY QA scenario from EVERY task — follow exact steps, capture evidence. Test cross-task integration. Test edge cases: empty state, invalid input, rapid actions. Save to `.sisyphus/evidence/final-qa/`.
  Output: `Scenarios [N/N pass] | Integration [N/N] | Edge Cases [N tested] | VERDICT`

- [x] F4. **Scope Fidelity Check** — `deep`
  For each task: read "What to do", read actual diff (git log/diff). Verify 1:1 — everything in spec was built (no missing), nothing beyond spec was built (no creep). Check "Must NOT do" compliance. Detect cross-task contamination. Flag unaccounted changes.
  Output: `Tasks [N/N compliant] | Contamination [CLEAN/N issues] | Unaccounted [CLEAN/N files] | VERDICT`

---

## Commit Strategy

- **Wave 1**: `refactor(tui): 基础准备和架构重构` — error.rs, app.rs, ui.rs, Cargo.toml
- **Wave 2**: `feat(tui): 实现核心面板和异步事件循环` — panels/, app.rs, main.rs
- **Wave 3**: `feat(tui): 实现交互体验和安全机制` — navigation.rs, help.rs, welcome.rs, toast.rs, commands.rs, safety.rs
- **Final**: `test(tui): 添加全面测试覆盖` — tests/

---

## Success Criteria

### Verification Commands
```bash
cargo test -p claw-tui          # Expected: all tests pass
cargo clippy -p claw-tui        # Expected: no warnings
cargo check --all-targets       # Expected: compilation success
```

### Final Checklist
- [x] All "Must Have" present
- [x] All "Must NOT Have" absent
- [x] All tests pass
- [x] TUI 能实际发送消息给 LLM
- [x] 面板切换工作正常
- [x] 帮助系统显示所有快捷键
- [x] 错误消息优雅显示
