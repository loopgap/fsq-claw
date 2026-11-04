# fsq-claw TUI 架构重设计方案

## 参考项目深度分析

### 1. opencode (TypeScript/SolidJS)
**核心架构模式：**
- 声明式命令系统：每个命令是 `{title, value, category, slash, run, enabled, hidden}` 对象
- 命令面板统一入口：所有交互通过 `DialogSelect` 组件
- 分层 keymap：`useBindings()` hook 注册命令，支持 `mode`、`enabled`、`priority`
- Slash 命令：每个命令可以有 `slash.name` 和 `slash.aliases`
- Session 命令：share/rename/timeline/fork/compact/undo/redo/copy/export
- Theme 实时预览：选择主题时实时预览，取消时自动恢复

### 2. hermes-agent (Python/prompt_toolkit)
**核心架构模式：**
- 固定输入区 TUI：prompt_toolkit 的 `Application` + `Layout` + `HSplit`
- 多模态输入状态机：clarify/approval/sudo/model_picker 各有独立状态机
- 异步队列：`_pending_input` + `_interrupt_queue` 分离空闲/运行时输入
- 配置驱动：config.yaml 控制 streaming/timestamps/tool_progress/compact
- 皮肤系统：skin_engine 控制颜色和品牌
- 多行输入：支持 Shift+Enter 换行，Ctrl+Enter 提交

### 3. zeroclaw (Rust/ratatui)
**核心架构模式：**
- 分层输入处理：Overlay → Global → Panel 三层
- Dirty region：只重绘变化区域
- Agent 主题覆盖：每个 agent 可以有独立主题
- Help 树：层级化帮助系统
- 命令面板：fuzzy search + category 分组 + keybinding 显示

## fsq-claw 缺失的关键能力

### 1. 多模态输入状态机 (hermes-agent)
**当前状态：** 只有 Normal/Insert/Command/Confirm/CommandPalette 五种模式
**目标状态：** 
- Clarify 模式：agent 提问时，用户可以选择预设答案或输入自定义答案
- Approval 模式：危险操作确认，支持 approve/deny/edit
- Model Picker 模式：实时搜索和选择模型
- Sudo 模式：密码输入（隐藏字符）

### 2. 配置驱动显示 (hermes-agent)
**当前状态：** 硬编码的显示逻辑
**目标状态：**
- streaming: true/false - 是否流式显示 token
- timestamps: true/false - 是否显示时间戳
- tool_progress: off/new/all/verbose - 工具调用显示级别
- compact: true/false - 紧凑模式
- bell_on_complete: true/false - 完成时响铃

### 3. 异步输入队列 (hermes-agent)
**当前状态：** agent 运行时无法输入
**目标状态：**
- `_pending_input`：空闲时的输入队列
- `_interrupt_queue`：运行时的中断队列
- 支持 Ctrl+C 中断当前操作
- 支持输入排队，agent 完成后自动处理

### 4. 声明式命令系统 (opencode)
**当前状态：** 命令注册在 `register_defaults()` 中
**目标状态：**
- 每个命令是完整的声明式对象
- 支持 `run` 闭包（动态执行）
- 支持 `enabled` 动态控制
- 支持 `hidden` 隐藏命令
- 支持 `slash` 命令别名

### 5. Theme 实时预览 (opencode)
**当前状态：** 主题切换需要重启
**目标状态：**
- 选择主题时实时预览
- 取消时自动恢复原主题
- 支持 per-agent 主题覆盖

## 实施计划

### Phase 1: 多模态输入状态机
1. 添加 `InputMode` enum：Normal/Insert/Command/Confirm/Clarify/Approval/ModelPicker
2. 实现 Clarify 状态机：question/choices/selected/response_queue
3. 实现 Approval 状态机：command/description/choices/selected/response_queue
4. 实现 Model Picker 状态机：models/filtered/selected/search_query

### Phase 2: 配置驱动显示
1. 添加 `DisplayConfig` struct：streaming/timestamps/tool_progress/compact/bell
2. 从 config.yaml 加载配置
3. 在渲染逻辑中使用配置
4. 支持运行时切换配置

### Phase 3: 异步输入队列
1. 添加 `_pending_input` 和 `_interrupt_queue`
2. 实现输入路由逻辑
3. 支持 Ctrl+C 中断
4. 支持输入排队

### Phase 4: 声明式命令系统
1. 重构 `CommandDef` 为完整的声明式对象
2. 添加 `run` 闭包支持
3. 实现命令面板的动态过滤
4. 支持 slash 命令解析

### Phase 5: Theme 实时预览
1. 添加 `ThemePreview` 状态
2. 实现预览/恢复逻辑
3. 支持 per-agent 主题覆盖
