# Claw Kernel System — 统一主计划（整合版）

## TL;DR

> **Quick Summary**: 整合四个计划（complete-interfaces、comprehensive-tests、comprehensive-test-plan、claw-kernel-system）的去重统一版本
>
> **Deliverables**:
> - 所有 10 个 crate 的完整测试覆盖（目标 250+ 测试）
> - Provider tool_calls 解析（Anthropic/OpenAI/Ollama）
> - CLI `memory` 和 `tool` 子命令
> - Compression/Scheduler 与 Agent 集成
> - E2E 集成测试 + 异常处理测试
>
> **Estimated Effort**: X-Large（22 个任务 + 3 个验证任务）
> **Parallel Execution**: YES - 6 waves
> **Critical Path**: Cleanup → Tests → Provider → CLI → Integration → Verification

---

## 计划来源与去重说明

### 原始计划
| 计划 | 任务数 | 主要内容 |
|------|--------|----------|
| complete-interfaces | 17 | 测试补全 + Provider tool_calls + CLI 命令 + 集成 |
| comprehensive-tests | 12 | 全 crate 测试 + E2E + 异常处理 |
| comprehensive-test-plan | 13 | 单元测试 + E2E + 异常 + 联动测试 |
| claw-kernel-system | 42 | 完整系统构建（大部分已完成） |

### 去重合并
- **claw-tools 测试**: 3 个计划重复 → 合并为 1 个任务
- **claw-runtime 测试**: 3 个计划重复 → 合并为 1 个任务
- **claw-providers 测试**: 3 个计划重复 → 合并为 1 个任务
- **claw-channels 测试**: 2 个计划重复 → 合并为 1 个任务
- **claw-telegram 测试**: 2 个计划重复 → 合并为 1 个任务
- **claw-tui 测试**: 2 个计划重复 → 合并为 1 个任务
- **Provider tool_calls**: 2 个计划重复 → 合并为 1 个任务
- **E2E 集成测试**: 3 个计划重复 → 合并为 1 个任务
- **异常处理测试**: 2 个计划重复 → 合并为 1 个任务
- **claw-kernel-system**: 大部分已完成（项目已存在），仅保留未完成的集成任务

---

## Context

### Architecture (CodeGraph 分析)
- **10 crates**, 47 files, 688 nodes, 1445 edges
- **Entry point**: `src/main.rs:52` — CLI dispatch → Provider selection → Agent loop
- **Core traits**: Provider, Tool, Channel, Memory (all in claw-api)
- **Provider implementations**: AnthropicProvider, OpenAIProvider, OllamaProvider
- **Tool implementations**: BashTool, FileTool, FetchTool, GlobTool, GrepTool
- **Channel implementations**: CliChannel, TelegramBot
- **Memory implementations**: SqliteMemory, VectorIndex, Compressor

### Current State
- **115 tests** passing across 8 crates
- **2 crates with 0 tests**: claw-tools, claw-runtime（部分有测试但未被计数）
- **cargo check**: 0 errors
- **Duplicate test modules**: cli.rs, bot.rs 有重复的 `#[cfg(test)]` 块

### Identified Gaps
1. **claw-tools**: 5 个工具实现完整但无测试
2. **Provider tool_calls**: 3 个 Provider 都未解析响应中的 tool_calls
3. **CLI 命令**: 缺少 `memory` 和 `tool` 子命令
4. **集成缺失**: Compression/Scheduler 未与 Agent 集成
5. **重复代码**: cli.rs 和 bot.rs 有重复测试模块

---

## Work Objectives

### Core Objective
完善 Claw Kernel System 的所有接口实现，添加缺失测试，实现核心功能集成

### Definition of Done
- [ ] `cargo test` — 所有测试通过（目标 250+）
- [ ] `cargo check` — 0 errors, 0 warnings
- [ ] `cargo clippy` — 0 warnings
- [ ] 所有 Provider 正确解析 tool_calls
- [ ] CLI 支持 chat/status/config/memory/tool 命令

### Must Have
- 所有 tool 实现必须有测试覆盖
- Provider 必须解析 tool_calls 响应
- CLI 必须支持 memory 和 tool 命令

### Must NOT Have (Guardrails)
- 不修改现有通过的测试
- 不引入新的外部依赖（除非必要）
- 不改变现有 API 签名

---

## Execution Strategy

### Parallel Execution Waves

```
Wave 1 (立即开始 - 基础清理 + 测试):
├── Task 1: 清理重复测试模块 [quick]
├── Task 2: claw-tools 单元测试 (5 个 Tool) [unspecified-high]
├── Task 3: claw-runtime 单元测试 (Scheduler/Context/Agent) [unspecified-high]
├── Task 4: claw-channels 单元测试 (CliChannel) [quick]
├── Task 5: claw-telegram 单元测试 (TelegramBot) [quick]
└── Task 6: claw-tui 单元测试 (App) [quick]

Wave 2 (Wave 1 后 - Provider 功能):
├── Task 7: Provider tool_calls 解析 (Anthropic/OpenAI/Ollama) [deep]
├── Task 8: claw-providers 统一测试 [unspecified-high]
└── Task 9: claw-sandbox 测试补全 [quick]

Wave 3 (Wave 2 后 - CLI 命令):
├── Task 10: CLI memory 子命令 [unspecified-high]
├── Task 11: CLI tool 子命令 [unspecified-high]
└── Task 12: CLI 集成测试 [unspecified-high]

Wave 4 (Wave 3 后 - 运行时集成):
├── Task 13: Compression + Agent 集成 [deep]
├── Task 14: Scheduler + Agent 集成 [deep]
└── Task 15: E2E 集成测试 (Chat/Config/ToolChain) [unspecified-high]

Wave 5 (Wave 4 后 - 异常处理):
├── Task 16: Provider 异常处理测试 [unspecified-high]
├── Task 17: Tool 异常处理测试 [unspecified-high]
└── Task 18: Runtime 异常处理测试 [unspecified-high]

Wave FINAL (所有任务后 - 验证):
├── Task F1: 全量测试验证 [quick]
├── Task F2: 代码质量审查 [unspecified-high]
└── Task F3: 功能完整性检查 [deep]
```

### Dependency Matrix

| Task | Depends On | Blocks | Wave |
|------|-----------|--------|------|
| 1 (清理) | None | 2-6 | 1 |
| 2 (claw-tools 测试) | None | 7-9 | 1 |
| 3 (claw-runtime 测试) | None | 7-9 | 1 |
| 4 (claw-channels 测试) | None | 7-9 | 1 |
| 5 (claw-telegram 测试) | None | 7-9 | 1 |
| 6 (claw-tui 测试) | None | 7-9 | 1 |
| 7 (Provider tool_calls) | 1-6 | 10-12 | 2 |
| 8 (Provider 测试) | 1-6 | 10-12 | 2 |
| 9 (Sandbox 测试) | 1-6 | 10-12 | 2 |
| 10 (CLI memory) | 7-9 | 13-15 | 3 |
| 11 (CLI tool) | 7-9 | 13-15 | 3 |
| 12 (CLI 集成测试) | 7-9 | 13-15 | 3 |
| 13 (Compression 集成) | 10-12 | 16-18 | 4 |
| 14 (Scheduler 集成) | 10-12 | 16-18 | 4 |
| 15 (E2E 测试) | 10-12 | 16-18 | 4 |
| 16 (Provider 异常) | 13-15 | F1-F3 | 5 |
| 17 (Tool 异常) | 13-15 | F1-F3 | 5 |
| 18 (Runtime 异常) | 13-15 | F1-F3 | 5 |
| F1 (测试验证) | 16-18 | - | FINAL |
| F2 (代码质量) | 16-18 | - | FINAL |
| F3 (功能完整性) | 16-18 | - | FINAL |

### Agent Dispatch Summary
- **Wave 1**: 6 tasks — T1 `quick`, T2-T3 `unspecified-high`, T4-T6 `quick`
- **Wave 2**: 3 tasks — T7 `deep`, T8 `unspecified-high`, T9 `quick`
- **Wave 3**: 3 tasks — T10-T12 `unspecified-high`
- **Wave 4**: 3 tasks — T13-T14 `deep`, T15 `unspecified-high`
- **Wave 5**: 3 tasks — T16-T18 `unspecified-high`
- **FINAL**: 3 tasks — F1 `quick`, F2 `unspecified-high`, F3 `deep`

---

## TODOs

---

### Wave 1: 基础清理 + 测试

---

- [x] 1. 清理重复测试模块

  **What to do**:
  - 删除 `crates/claw-channels/src/cli.rs` 中重复的 `#[cfg(test)]` 块（第 94-132 行）
  - 删除 `crates/claw-telegram/src/bot.rs` 中重复的 `#[cfg(test)]` 块（第 126-164 行）
  - 验证剩余测试仍然通过

  **Must NOT do**:
  - 不删除有效的测试代码
  - 不修改非测试代码

  **Recommended Agent Profile**:
  - **Category**: `quick`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Tasks 2-6)
  - **Blocks**: Tasks 2-6
  - **Blocked By**: None

  **References**:
  - `crates/claw-channels/src/cli.rs:94-132` — 重复的测试模块
  - `crates/claw-telegram/src/bot.rs:126-164` — 重复的测试模块

  **Acceptance Criteria**:
  - [ ] 无重复的 `#[cfg(test)]` 块
  - [ ] `cargo test -p claw-channels -p claw-telegram` — 通过

  **QA Scenarios**:

  ```
  Scenario: 重复测试模块已清理
    Tool: Bash (grep + cargo test)
    Steps:
      1. grep -c "#[cfg(test)]" crates/claw-channels/src/cli.rs → 输出 1
      2. cargo test -p claw-channels -p claw-telegram → PASS
    Expected Result: 每个文件只有 1 个 test 模块
    Evidence: .sisyphus/evidence/task-1-cleanup.txt
  ```

  **Commit**: YES
  - Message: `refactor: remove duplicate test modules in cli.rs and bot.rs`
  - Files: `crates/claw-channels/src/cli.rs`, `crates/claw-telegram/src/bot.rs`
  - Pre-commit: `cargo test -p claw-channels -p claw-telegram`

---

- [x] 2. claw-tools 单元测试

  **What to do**:
  为 5 个工具添加完整的单元测试，每个工具至少 5 个测试用例。

  **测试文件**: `crates/claw-tools/src/*.rs`（每个文件添加 `#[cfg(test)] mod tests`）

  **BashTool 测试**（`bash.rs`）:
  - test_name: name() 返回 "bash"
  - test_description: description() 返回正确描述
  - test_parameters: parameters() 返回正确 JSON schema
  - test_requires_confirmation: requires_confirmation() 返回 true
  - test_category: category() 返回 "system"
  - test_execute_echo: 执行 echo 命令成功
  - test_execute_missing_command: 缺少 command 参数报错
  - test_block_rm_rf: 阻断 "rm -rf /"
  - test_block_mkfs: 阻断 "mkfs"
  - test_block_dd: 阻断 "dd if=/dev/zero"

  **FileTool 测试**（`file.rs`）:
  - test_name: name() 返回 "file"
  - test_category: category() 返回 "filesystem"
  - test_read_nonexistent: 读取不存在的文件报错
  - test_write_and_read: 写入后读取验证
  - test_unknown_action: 未知 action 报错
  - test_missing_action: 缺少 action 参数报错
  - test_missing_path: 缺少 path 参数报错

  **FetchTool 测试**（`fetch.rs`）:
  - test_name: name() 返回 "fetch"
  - test_category: category() 返回 "network"
  - test_missing_url: 缺少 url 参数报错
  - test_unsupported_method: 不支持的 HTTP 方法报错
  - test_default_method: 默认使用 GET

  **GlobTool 测试**（`glob.rs`）:
  - test_name: name() 返回 "glob"
  - test_missing_pattern: 缺少 pattern 参数报错
  - test_find_rs_files: 搜索 *.rs 文件
  - test_no_match: 无匹配结果

  **GrepTool 测试**（`grep.rs`）:
  - test_name: name() 返回 "grep"
  - test_missing_pattern: 缺少 pattern 参数报错
  - test_invalid_regex: 无效正则报错
  - test_find_pattern: 搜索文件内容

  **ToolError 测试**（`error.rs`）:
  - test_execution_error_display
  - test_permission_denied_display
  - test_not_found_display
  - test_timeout_display

  **Must NOT do**:
  - 不修改现有工具实现
  - 不添加需要网络的测试

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Tasks 1, 3-6)
  - **Blocks**: Tasks 7-9
  - **Blocked By**: None

  **References**:
  - `crates/claw-tools/src/bash.rs` — BashTool 实现
  - `crates/claw-tools/src/file.rs` — FileTool 实现
  - `crates/claw-tools/src/fetch.rs` — FetchTool 实现
  - `crates/claw-tools/src/glob.rs` — GlobTool 实现
  - `crates/claw-tools/src/grep.rs` — GrepTool 实现
  - `crates/claw-tools/src/error.rs` — ToolError
  - `crates/claw-api/src/tool.rs` — Tool trait 和 MockTool 测试模式

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-tools` — 至少 25 个测试通过
  - [ ] 每个工具至少 5 个测试用例

  **QA Scenarios**:

  ```
  Scenario: claw-tools 测试通过
    Tool: Bash (cargo test)
    Steps:
      1. cargo test -p claw-tools
      2. 检查测试计数 ≥ 25
      3. 验证所有测试 PASS
    Expected Result: 至少 25 个测试，0 failures
    Evidence: .sisyphus/evidence/task-2-tools-tests.txt
  ```

  **Commit**: YES
  - Message: `test(claw-tools): add comprehensive unit tests for all 5 tools`
  - Files: `crates/claw-tools/src/*.rs`
  - Pre-commit: `cargo test -p claw-tools`

---

- [x] 3. claw-runtime 单元测试

  **What to do**:
  补充 claw-runtime 的测试覆盖。

  **现有测试**（已存在）:
  - agent.rs: 6 个测试
  - scheduler.rs: 6 个测试
  - context.rs: 6 个测试
  - error.rs: 6 个测试

  **需要补充的测试**:

  **Agent 补充**（`agent.rs`）:
  - test_process_max_iterations_reached: MockProvider 总是返回 tool_calls → 达到 max_iterations
  - test_process_provider_error: MockProvider 返回错误 → RuntimeError::Agent
  - test_process_with_tool_calls: MockProvider 返回 tool_calls → 工具执行 → 结果回传
  - test_agent_config_custom: 自定义 AgentConfig 验证

  **Scheduler 补充**（`scheduler.rs`）:
  - test_dequeue_empty: 空队列 dequeue 返回 None
  - test_multiple_task_types: Chat/Tool/Memory 三种任务类型
  - test_scheduler_clone: Arc<Mutex> 共享验证

  **Context 补充**（`context.rs`）:
  - test_context_with_tool_messages: 工具消息（带 name/tool_call_id）
  - test_max_messages_boundary: 恰好 100 条消息边界

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Tasks 1, 2, 4-6)
  - **Blocks**: Tasks 7-9
  - **Blocked By**: None

  **References**:
  - `crates/claw-runtime/src/agent.rs:147-322` — 现有测试
  - `crates/claw-runtime/src/scheduler.rs:60-128` — 现有测试
  - `crates/claw-runtime/src/context.rs:57-147` — 现有测试
  - `crates/claw-runtime/src/error.rs:24-65` — 现有测试

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-runtime` — 至少 25 个测试通过

  **QA Scenarios**:

  ```
  Scenario: claw-runtime 测试通过
    Tool: Bash (cargo test)
    Steps:
      1. cargo test -p claw-runtime
      2. 检查测试计数 ≥ 25
    Expected Result: 至少 25 个测试，0 failures
    Evidence: .sisyphus/evidence/task-3-runtime-tests.txt
  ```

  **Commit**: YES
  - Message: `test(claw-runtime): supplement test coverage for agent/scheduler/context`
  - Files: `crates/claw-runtime/src/*.rs`
  - Pre-commit: `cargo test -p claw-runtime`

---

- [x] 4. claw-channels 单元测试

  **What to do**:
  确认 CliChannel 测试完整（清理重复后）。

  **测试用例**（已存在于 cli.rs）:
  - test_cli_channel_name
  - test_cli_channel_initial_not_active
  - test_cli_channel_start_sets_active
  - test_cli_channel_stop_sets_inactive
  - test_cli_channel_send_writes_stdout

  **Recommended Agent Profile**:
  - **Category**: `quick`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Tasks 1-3, 5-6)
  - **Blocks**: Tasks 7-9
  - **Blocked By**: None

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-channels` — 5 个测试通过

  **Commit**: YES
  - Message: `test(claw-channels): verify CliChannel tests after cleanup`
  - Pre-commit: `cargo test -p claw-channels`

---

- [x] 5. claw-telegram 单元测试

  **What to do**:
  确认 TelegramBot 测试完整（清理重复后）。

  **测试用例**（已存在于 bot.rs）:
  - test_telegram_bot_name
  - test_telegram_bot_initial_not_active
  - test_telegram_bot_api_url
  - test_telegram_bot_start_stop
  - test_telegram_bot_send_no_token

  **Recommended Agent Profile**:
  - **Category**: `quick`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Tasks 1-4, 6)
  - **Blocks**: Tasks 7-9
  - **Blocked By**: None

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-telegram` — 5 个测试通过

  **Commit**: YES
  - Message: `test(claw-telegram): verify TelegramBot tests after cleanup`
  - Pre-commit: `cargo test -p claw-telegram`

---

- [x] 6. claw-tui 单元测试

  **What to do**:
  为 App 添加单元测试。

  **测试用例**（`crates/claw-tui/src/app.rs`）:
  - test_app_new_defaults: mode=Normal, should_quit=false, status="Ready"
  - test_app_add_message: 添加消息验证
  - test_app_scroll_down_empty: 空消息不 panic
  - test_app_scroll_up_at_top: 顶部 scroll_up 不变
  - test_app_execute_command_quit: ":q" → should_quit=true
  - test_app_execute_command_clear: ":clear" → messages 清空
  - test_app_execute_command_help: ":help" → 包含帮助文本
  - test_app_execute_command_unknown: ":foo" → "Unknown command"
  - test_app_uptime_format: HH:MM:SS 格式

  **Recommended Agent Profile**:
  - **Category**: `quick`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 1 (with Tasks 1-5)
  - **Blocks**: Tasks 7-9
  - **Blocked By**: None

  **References**:
  - `crates/claw-tui/src/app.rs` — App 实现

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-tui` — 至少 9 个测试通过

  **Commit**: YES
  - Message: `test(claw-tui): add unit tests for App`
  - Files: `crates/claw-tui/src/app.rs`
  - Pre-commit: `cargo test -p claw-tui`

---

### Wave 2: Provider 功能

---

- [x] 7. Provider tool_calls 解析

  **What to do**:
  修改所有 Provider 的 chat() 方法解析响应中的 tool_calls。

  **AnthropicProvider**（`crates/claw-providers/src/anthropic.rs`）:
  - 扩展 AnthropicContent 结构添加 tool_use 字段
  - 添加 AnthropicToolUse 子结构
  - 修改 chat() 解析 tool_calls

  **OpenAIProvider**（`crates/claw-providers/src/openai.rs`）:
  - 扩展 OpenAIMessage 结构添加 tool_calls 字段
  - 添加 OpenAIToolCall/OpenAIFunctionCall 子结构
  - 修改 chat() 解析 tool_calls

  **OllamaProvider**（`crates/claw-providers/src/ollama.rs`）:
  - 查阅 Ollama API 文档确定 tool_calls 格式
  - 修改 chat() 解析 tool_calls

  **Must NOT do**:
  - 不改变现有 text 响应处理
  - 不添加新的外部依赖

  **Recommended Agent Profile**:
  - **Category**: `deep`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (with Tasks 8-9)
  - **Blocks**: Tasks 10-12
  - **Blocked By**: Tasks 1-6

  **References**:
  - `crates/claw-providers/src/anthropic.rs:27-49` — AnthropicResponse 结构
  - `crates/claw-providers/src/openai.rs` — OpenAI 响应结构
  - `crates/claw-providers/src/ollama.rs` — Ollama 响应结构
  - `crates/claw-api/src/types.rs:27-39` — ToolCall, FunctionCall 结构

  **Acceptance Criteria**:
  - [ ] 所有 Provider 的 chat() 返回正确的 tool_calls
  - [ ] 新增至少 9 个 tool_calls 相关测试（每个 Provider 3 个）
  - [ ] 现有 text 响应测试仍然通过

  **QA Scenarios**:

  ```
  Scenario: Provider tool_calls 解析
    Tool: Bash (cargo test)
    Steps:
      1. cargo test -p claw-providers -- test_tool
      2. 验证 tool_calls 相关测试通过
    Expected Result: PASS
    Evidence: .sisyphus/evidence/task-7-provider-toolcalls.txt
  ```

  **Commit**: YES
  - Message: `feat(providers): parse tool_calls from all Provider responses`
  - Files: `crates/claw-providers/src/*.rs`
  - Pre-commit: `cargo test -p claw-providers`

---

- [x] 8. claw-providers 统一测试

  **What to do**:
  为所有 Provider 添加统一的测试套件。

  **测试场景**:
  - convert_messages 所有 Role 映射
  - name() 返回正确名称
  - is_available() 逻辑
  - 构造器 new/with_base_url
  - 单 tool_call 响应
  - 多 tool_calls 响应
  - 无 tool_calls 响应

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (with Tasks 7, 9)
  - **Blocks**: Tasks 10-12
  - **Blocked By**: Tasks 1-6

  **References**:
  - `crates/claw-providers/src/anthropic.rs:251-338` — 现有测试
  - `crates/claw-api/src/provider.rs:32-155` — MockProvider 测试模式

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-providers` — 至少 20 个测试通过

  **Commit**: YES
  - Message: `test(providers): add unified test suite`
  - Files: `crates/claw-providers/src/*.rs`
  - Pre-commit: `cargo test -p claw-providers`

---

- [x] 9. claw-sandbox 测试补全

  **What to do**:
  检查并补充 sandbox 测试。

  **Recommended Agent Profile**:
  - **Category**: `quick`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 2 (with Tasks 7-8)
  - **Blocks**: Tasks 10-12
  - **Blocked By**: Tasks 1-6

  **References**:
  - `crates/claw-sandbox/src/sandbox.rs` — SandboxExecutor
  - `crates/claw-sandbox/src/error.rs` — SandboxError

  **Acceptance Criteria**:
  - [ ] `cargo test -p claw-sandbox` — 至少 15 个测试通过

  **Commit**: YES
  - Message: `test(claw-sandbox): supplement sandbox tests`
  - Pre-commit: `cargo test -p claw-sandbox`

---

### Wave 3: CLI 命令

---

- [x] 10. CLI memory 子命令

  **What to do**:
  在 `src/main.rs` 添加 `Commands::Memory` 子命令。

  **需要添加**:
  ```rust
  #[derive(Subcommand)]
  enum Commands {
      // ... 现有命令 ...
      Memory { action: MemoryAction },
  }

  #[derive(Subcommand)]
  enum MemoryAction {
      Store { content: String, tags: Option<String> },
      Search { query: String, limit: usize },
      List,
      Clear,
  }
  ```

  **Must NOT do**:
  - 不修改现有 CLI 命令

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (with Tasks 11-12)
  - **Blocks**: Tasks 13-15
  - **Blocked By**: Tasks 7-9

  **References**:
  - `src/main.rs:28-48` — 现有 CLI 结构
  - `crates/claw-memory/src/sqlite.rs` — SqliteMemory
  - `crates/claw-api/src/memory.rs` — Memory trait

  **Acceptance Criteria**:
  - [ ] `cargo run -- memory store "test"` — 成功
  - [ ] `cargo run -- memory search "test"` — 返回结果
  - [ ] `cargo run -- memory list` — 列出记忆
  - [ ] `cargo run -- memory clear` — 清空

  **QA Scenarios**:

  ```
  Scenario: memory 命令
    Tool: Bash
    Steps:
      1. cargo run -- memory store "test memory"
      2. cargo run -- memory search "test"
    Expected Result: 存储和搜索成功
    Evidence: .sisyphus/evidence/task-10-memory.txt
  ```

  **Commit**: YES
  - Message: `feat(cli): add memory subcommand`
  - Files: `src/main.rs`
  - Pre-commit: `cargo check`

---

- [x] 11. CLI tool 子命令

  **What to do**:
  在 `src/main.rs` 添加 `Commands::Tool` 子命令。

  **需要添加**:
  ```rust
  #[derive(Subcommand)]
  enum Commands {
      // ... 现有命令 ...
      Tool { action: ToolAction },
  }

  #[derive(Subcommand)]
  enum ToolAction {
      List,
      Info { name: String },
      Test { name: String, args: String },
  }
  ```

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (with Tasks 10, 12)
  - **Blocks**: Tasks 13-15
  - **Blocked By**: Tasks 7-9

  **References**:
  - `src/main.rs` — CLI 结构
  - `crates/claw-tools/src/*.rs` — 5 个工具

  **Acceptance Criteria**:
  - [ ] `cargo run -- tool list` — 列出 5 个工具
  - [ ] `cargo run -- tool info bash` — 显示详情
  - [ ] `cargo run -- tool test bash '{"command":"echo hello"}'` — 测试执行

  **Commit**: YES
  - Message: `feat(cli): add tool subcommand`
  - Files: `src/main.rs`
  - Pre-commit: `cargo check`

---

- [x] 12. CLI 集成测试

  **What to do**:
  为所有 CLI 命令添加集成测试。

  **测试文件**: `tests/cli_integration.rs`

  **测试用例**:
  - test_claw_help: --help 输出正确
  - test_claw_status: status 命令成功
  - test_claw_config_show: config show 成功
  - test_tool_list: tool list 包含所有工具
  - test_memory_crud: memory store/search/list/clear 完整流程

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 3 (with Tasks 10-11)
  - **Blocks**: Tasks 13-15
  - **Blocked By**: Tasks 7-9

  **Acceptance Criteria**:
  - [ ] `cargo test --test cli_integration` — 通过

  **Commit**: YES
  - Message: `test(cli): add integration tests`
  - Files: `tests/cli_integration.rs`
  - Pre-commit: `cargo test`

---

### Wave 4: 运行时集成

---

- [x] 13. Compression + Agent 集成

  **What to do**:
  在 Agent 中集成 Compressor，实现自动上下文压缩。

  **修改**（`crates/claw-runtime/src/agent.rs`）:
  - 添加 compressor 字段
  - 添加 maybe_compress() 方法
  - 在 process() 中调用压缩

  **Recommended Agent Profile**:
  - **Category**: `deep`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 4 (with Tasks 14-15)
  - **Blocks**: Tasks 16-18
  - **Blocked By**: Tasks 10-12

  **References**:
  - `crates/claw-memory/src/compression.rs` — Compressor
  - `crates/claw-runtime/src/agent.rs` — Agent

  **Acceptance Criteria**:
  - [ ] Agent 在消息过多时自动压缩
  - [ ] 新增至少 3 个压缩测试

  **Commit**: YES
  - Message: `feat(runtime): integrate Compressor with Agent`
  - Files: `crates/claw-runtime/src/agent.rs`
  - Pre-commit: `cargo test -p claw-runtime`

---

- [x] 14. Scheduler + Agent 集成

  **What to do**:
  在 Agent 中集成 Scheduler，支持异步任务队列。

  **Recommended Agent Profile**:
  - **Category**: `deep`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 4 (with Tasks 13, 15)
  - **Blocks**: Tasks 16-18
  - **Blocked By**: Tasks 10-12

  **References**:
  - `crates/claw-runtime/src/scheduler.rs` — Scheduler
  - `crates/claw-runtime/src/agent.rs` — Agent

  **Acceptance Criteria**:
  - [ ] Agent 使用 Scheduler 管理任务
  - [ ] 新增至少 3 个调度测试

  **Commit**: YES
  - Message: `feat(runtime): integrate Scheduler with Agent`
  - Files: `crates/claw-runtime/src/agent.rs`, `crates/claw-runtime/src/scheduler.rs`
  - Pre-commit: `cargo test -p claw-runtime`

---

- [x] 15. E2E 集成测试

  **What to do**:
  创建端到端测试模拟完整流程。

  **测试文件**: `tests/e2e.rs`

  **测试场景**:
  - E2E Chat Flow: 用户输入 → Agent → Provider → 响应
  - E2E Config Flow: 默认 → 修改 → 保存 → 加载
  - E2E Tool Chain: Agent → Tool → Result → Response
  - E2E Memory: 存储 → 搜索 → 获取
  - E2E Compression: 大量消息 → 压缩 → 继续对话

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 4 (with Tasks 13-14)
  - **Blocks**: Tasks 16-18
  - **Blocked By**: Tasks 10-12

  **Acceptance Criteria**:
  - [ ] `cargo test --test e2e` — 通过

  **Commit**: YES
  - Message: `test(e2e): add end-to-end integration tests`
  - Files: `tests/e2e.rs`
  - Pre-commit: `cargo test`

---

### Wave 5: 异常处理

---

- [x] 16. Provider 异常处理测试

  **What to do**:
  测试所有 Provider 的错误路径。

  **测试用例**:
  - test_provider_network_timeout
  - test_provider_401_unauthorized
  - test_provider_429_rate_limit
  - test_provider_500_server_error
  - test_provider_malformed_json
  - test_provider_empty_choices

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 5 (with Tasks 17-18)
  - **Blocks**: F1-F3
  - **Blocked By**: Tasks 13-15

  **Acceptance Criteria**:
  - [ ] 所有 Provider 错误路径有测试覆盖

  **Commit**: YES
  - Message: `test(providers): add error handling tests`
  - Pre-commit: `cargo test -p claw-providers`

---

- [x] 17. Tool 异常处理测试

  **What to do**:
  测试所有 Tool 的边界条件和错误路径。

  **测试用例**:
  - test_bash_empty_command
  - test_file_write_to_readonly_path
  - test_fetch_invalid_url
  - test_glob_pattern_with_special_chars
  - test_grep_binary_file_handling

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 5 (with Tasks 16, 18)
  - **Blocks**: F1-F3
  - **Blocked By**: Tasks 13-15

  **Acceptance Criteria**:
  - [ ] 所有 Tool 错误路径有测试覆盖

  **Commit**: YES
  - Message: `test(tools): add error handling tests`
  - Pre-commit: `cargo test -p claw-tools`

---

- [x] 18. Runtime 异常处理测试

  **What to do**:
  测试 Runtime 的错误路径。

  **测试用例**:
  - test_scheduler_concurrent_access
  - test_agent_max_iterations_exceeded
  - test_context_overflow_handling
  - test_compression_edge_cases

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: YES
  - **Parallel Group**: Wave 5 (with Tasks 16-17)
  - **Blocks**: F1-F3
  - **Blocked By**: Tasks 13-15

  **Acceptance Criteria**:
  - [ ] 所有 Runtime 错误路径有测试覆盖

  **Commit**: YES
  - Message: `test(runtime): add error handling tests`
  - Pre-commit: `cargo test -p claw-runtime`

---

## Final Verification Wave

- [x] F1. **全量测试验证** — `quick`
  运行 `cargo test` 验证所有测试通过，目标 250+ 测试

- [x] F2. **代码质量审查** — `unspecified-high`
  运行 `cargo clippy` 和 `cargo check`，修复所有警告

- [x] F3. **功能完整性检查** — `deep`
  验证所有 TODO 项完成，所有接口实现完整

---

## Commit Strategy

- **Wave 1**: 每个任务独立提交
- **Wave 2**: Provider 相关可以合并提交
- **Wave 3**: CLI 相关可以合并提交
- **Wave 4**: 集成相关可以合并提交
- **Wave 5**: 异常测试可以合并提交

---

## Success Criteria

### Verification Commands
```bash
cargo test          # Expected: 250+ tests passing
cargo check         # Expected: 0 errors
cargo clippy        # Expected: 0 warnings
```

### Final Checklist
- [ ] claw-tools: 25+ tests
- [ ] claw-runtime: 25+ tests
- [ ] claw-providers: 20+ tests
- [ ] claw-channels: 5+ tests
- [ ] claw-telegram: 5+ tests
- [ ] claw-tui: 9+ tests
- [ ] claw-sandbox: 15+ tests
- [ ] 所有 Provider 正确解析 tool_calls
- [ ] CLI 支持 memory/tool 命令
- [ ] Compression 与 Agent 集成
- [ ] Scheduler 与 Agent 集成
- [ ] 无重复测试模块
- [ ] E2E 测试通过
- [ ] 异常处理测试覆盖
