//! Domain-specific sub-structs that decompose the App struct into cohesive groups.

use crate::commands::CommandManager;
use crate::context_menu::ContextMenu;
use crate::diff_viewer::DiffViewer;
use crate::error_recovery::ErrorRecoveryManager;
use crate::file_tree::FileTree;
use crate::help::HelpSystem;
use crate::layout::MultiPanelLayout;
use crate::overlay::OverlayState;
use crate::panels::ChatPanel;
use crate::progress::ProgressIndicator;
use crate::resource_monitor::ResourceMonitor;
use crate::startup::SetupWizard;
use crate::theme::TuiTheme;
use crate::toast::ToastManager;
use crate::welcome::WelcomeScreen;
use claw_api::EccCycleProjection;
use claw_api::memory::Memory;
use claw_api::provider::{Provider, ProviderCapabilities};
use claw_api::tool::Tool;
use claw_runtime::{Agent, ExecutionKernel, RuntimeController, SessionManager};
use claw_tools::ToolDescriptor;
use ratatui::widgets::ListState;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

// ChatState
pub struct ChatState {
    pub input: String,
    pub cursor_position: usize,
    pub messages: Vec<super::ChatMessage>,
    pub list_state: ListState,
    pub chat_panel: ChatPanel,
}

impl ChatState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            input: String::new(),
            cursor_position: 0,
            messages: Vec::new(),
            list_state: ListState::default(),
            chat_panel: ChatPanel::new(),
        }
    }
}

impl Default for ChatState {
    fn default() -> Self {
        Self::new()
    }
}

// LayoutState
pub struct LayoutState {
    pub inner: MultiPanelLayout,
    pub mode: super::AppMode,
    pub status: String,
    pub should_quit: bool,
    pub start_time: Instant,
}

impl LayoutState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: MultiPanelLayout::new(),
            mode: super::AppMode::Ready,
            status: String::new(),
            should_quit: false,
            start_time: Instant::now(),
        }
    }

    pub fn set_mode(&mut self, mode: super::AppMode) {
        self.status = match &mode {
            super::AppMode::Ready => "", // 默认状态不显示
            super::AppMode::Command => "CMD",
            super::AppMode::Confirm(_) => "CONFIRM",
            super::AppMode::CommandPalette => "PALETTE",
            super::AppMode::Clarify(_) => "CLARIFY",
            super::AppMode::Approval(_) => "APPROVE",
            super::AppMode::ModelPicker(_) => "MODEL",
            super::AppMode::Settings(_) => "SETTINGS",
        }
        .to_string();
        self.mode = mode;
    }
}

impl Default for LayoutState {
    fn default() -> Self {
        Self::new()
    }
}

// OverlayStack
pub struct OverlayStack {
    pub overlays: Vec<OverlayState>,
    pub active_overlay: Option<usize>,
    pub help: HelpSystem,
    pub context_menu: ContextMenu,
    pub diff_viewer: DiffViewer,
    pub diff_visible: bool,
    pub palette_query: String,
    pub palette_cursor: usize,
    pub palette_results: Vec<String>,
}

impl OverlayStack {
    #[must_use]
    pub fn new() -> Self {
        Self {
            overlays: Vec::new(),
            active_overlay: None,
            help: HelpSystem::new(),
            context_menu: ContextMenu::new("Actions"),
            diff_viewer: DiffViewer::new(),
            diff_visible: false,
            palette_query: String::new(),
            palette_cursor: 0,
            palette_results: Vec::new(),
        }
    }

    pub fn push(&mut self, overlay: OverlayState) {
        self.overlays.push(overlay);
        self.active_overlay = Some(self.overlays.len() - 1);
        if let Some(last) = self.overlays.last_mut() {
            last.open();
        }
    }

    pub fn pop(&mut self) {
        if let Some(idx) = self.active_overlay
            && idx < self.overlays.len()
        {
            self.overlays[idx].close();
            self.overlays.remove(idx);
        }
        if self.overlays.is_empty() {
            self.active_overlay = None;
        } else {
            self.active_overlay = Some(self.overlays.len() - 1);
        }
    }

    pub fn close_all(&mut self) {
        for overlay in &mut self.overlays {
            overlay.close();
        }
        self.overlays.clear();
        self.active_overlay = None;
    }

    #[must_use]
    pub fn has_active(&self) -> bool {
        self.active_overlay.is_some() && !self.overlays.is_empty()
    }

    #[must_use]
    pub fn active(&self) -> Option<&OverlayState> {
        self.active_overlay.and_then(|idx| self.overlays.get(idx))
    }

    pub fn active_mut(&mut self) -> Option<&mut OverlayState> {
        self.active_overlay
            .and_then(|idx| self.overlays.get_mut(idx))
    }
}

impl Default for OverlayStack {
    fn default() -> Self {
        Self::new()
    }
}

// UiState
pub struct UiState {
    pub theme: TuiTheme,
    pub welcome: WelcomeScreen,
    pub toasts: ToastManager,
    pub commands: CommandManager,
    pub progress: Option<ProgressIndicator>,
    pub resource_monitor: ResourceMonitor,
    pub resource_visible: bool,
    pub file_tree: FileTree,
    pub error_recovery: ErrorRecoveryManager,
    pub setup_wizard: Option<SetupWizard>,
    /// 显示配置（参考 hermes-agent 的 config.yaml 驱动）
    pub display_config: DisplayConfig,
}

/// 显示配置（参考 hermes-agent 的 config.yaml 驱动）
#[derive(Debug, Clone)]
pub struct DisplayConfig {
    /// 是否流式显示 token
    pub streaming: bool,
    /// 是否显示时间戳
    pub timestamps: bool,
    /// 工具调用显示级别：off/new/all/verbose
    pub tool_progress: ToolProgressLevel,
    /// 紧凑模式
    pub compact: bool,
    /// 完成时响铃
    pub bell_on_complete: bool,
    /// 显示 thinking/reasoning
    pub show_reasoning: bool,
}

/// 工具调用显示级别
#[derive(Debug, Clone, PartialEq)]
pub enum ToolProgressLevel {
    /// 不显示工具调用
    Off,
    /// 只显示新的工具调用
    New,
    /// 显示所有工具调用
    All,
    /// 详细显示（包含参数和结果）
    Verbose,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            streaming: true,
            timestamps: false,
            tool_progress: ToolProgressLevel::All,
            compact: false,
            bell_on_complete: false,
            show_reasoning: false,
        }
    }
}

impl UiState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            theme: TuiTheme::catppuccin_mocha(),
            welcome: WelcomeScreen::default(),
            toasts: ToastManager::new(),
            commands: CommandManager::new(),
            progress: None,
            resource_monitor: ResourceMonitor::new(),
            resource_visible: false,
            file_tree: FileTree::new(
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            ),
            error_recovery: ErrorRecoveryManager::new(
                crate::error_recovery::RecoveryConfig::default(),
            ),
            setup_wizard: None,
            display_config: DisplayConfig::default(),
        }
    }
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

/// 异步输入队列（参考 hermes-agent 的 _pending_input + _interrupt_queue）
#[derive(Debug, Clone)]
pub struct InputQueue {
    /// 空闲时的输入队列
    pub pending: VecDeque<String>,
    /// 运行时的中断队列
    pub interrupt: VecDeque<String>,
    /// 是否正在运行
    pub is_running: bool,
    /// 当前任务开始时间（用于超时检测）
    pub task_start: Option<Instant>,
    /// 任务超时时间（秒）
    pub task_timeout_secs: u64,
    /// 已处理的输入计数
    pub processed_count: u64,
    /// 取消请求标志
    pub cancel_requested: bool,
}

impl InputQueue {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            interrupt: VecDeque::new(),
            is_running: false,
            task_start: None,
            task_timeout_secs: 120, // 2 分钟默认超时
            processed_count: 0,
            cancel_requested: false,
        }
    }

    /// 添加输入到队列
    pub fn push(&mut self, input: String) {
        if self.is_running {
            self.interrupt.push_back(input);
        } else {
            self.pending.push_back(input);
        }
    }

    /// 获取下一个待处理输入
    pub fn pop(&mut self) -> Option<String> {
        if self.is_running {
            self.interrupt.pop_front()
        } else {
            self.pending.pop_front()
        }
    }

    /// 标记开始运行
    pub fn start_running(&mut self) {
        self.is_running = true;
        self.task_start = Some(Instant::now());
        self.cancel_requested = false;
    }

    /// 标记运行结束
    pub fn stop_running(&mut self) -> bool {
        if !self.is_running {
            self.task_start = None;
            self.cancel_requested = false;
            return false;
        }

        self.is_running = false;
        self.task_start = None;
        self.cancel_requested = false;
        while let Some(input) = self.interrupt.pop_back() {
            self.pending.push_front(input);
        }
        self.processed_count += 1;
        true
    }

    /// 丢弃当前运行态和所有排队输入，用于会话级重置。
    pub fn clear_all(&mut self) {
        let was_running = self.is_running;
        self.pending.clear();
        self.interrupt.clear();
        self.is_running = false;
        self.task_start = None;
        self.cancel_requested = false;
        if was_running {
            self.processed_count += 1;
        }
    }

    /// 请求取消当前任务
    pub fn request_cancel(&mut self) {
        self.cancel_requested = true;
    }

    /// 检查是否超时
    pub fn is_timed_out(&self) -> bool {
        if let Some(start) = self.task_start {
            start.elapsed().as_secs() > self.task_timeout_secs
        } else {
            false
        }
    }

    /// 获取任务运行时间（秒）
    pub fn elapsed_secs(&self) -> u64 {
        self.task_start.map_or(0, |start| start.elapsed().as_secs())
    }

    /// 是否有待处理输入
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.interrupt.is_empty()
    }

    /// 队列总长度
    pub fn total_pending(&self) -> usize {
        self.pending.len() + self.interrupt.len()
    }
}

impl Default for InputQueue {
    fn default() -> Self {
        Self::new()
    }
}

// SystemState
pub struct SystemState {
    /// Canonical agent loop shared with CLI/GUI. TUI state mirrors its bounded
    /// context for rendering and undo, but never dispatches AI tools itself.
    pub agent: Option<Arc<tokio::sync::Mutex<Agent>>>,
    /// Authoritative runtime boundary used to lease a fresh immutable
    /// snapshot for each request and continuation.
    pub runtime_controller: Option<Arc<RuntimeController>>,
    /// Shared request/lifecycle facade; presentation code must prefer this
    /// over the legacy compatibility fields below.
    pub runtime_facade: Option<Arc<claw_runtime::RuntimeFacade>>,
    pub session_manager: Option<Arc<SessionManager>>,
    pub active_agent_task: Option<tokio::task::AbortHandle>,
    pub active_run_id: Option<String>,
    pub active_request_id: Option<String>,
    /// Explicit agent override for the next request. The run ledger records
    /// the resolved value; changing this selector never mutates an active run.
    pub selected_agent_id: Option<String>,
    pub active_snapshot_fingerprint: Option<String>,
    /// Metadata-only ECC projection for the active durable run.
    pub ecc: Option<EccCycleProjection>,
    pub pending_agent_recovery_messages: Option<Vec<claw_api::Message>>,
    pub provider: Option<Arc<dyn Provider>>,
    pub memory: Option<Arc<dyn Memory>>,
    pub kernel: Option<Arc<ExecutionKernel>>,
    pub tool_catalog: Vec<ToolDescriptor>,
    pub tools: Vec<Arc<dyn Tool>>,
    pub current_provider: String,
    pub current_model: String,
    pub connection_status: String,
    /// Provider capabilities projected from RuntimeFacade. A disconnected
    /// TUI keeps this conservative value but does not claim it came from a
    /// provider until `provider_capabilities_loaded` is true.
    pub provider_capabilities: ProviderCapabilities,
    pub provider_capabilities_loaded: bool,
    /// 可用模型列表（用于 Model Picker）
    pub available_models: Vec<String>,
    /// Context window 使用率（0.0-1.0）
    pub context_usage: f32,
    /// 当前 token 数
    pub current_tokens: u32,
    /// 最大 token 数
    pub max_tokens: u32,
    pub context: claw_runtime::Context,
    pub snapshots: Vec<claw_runtime::ContextSnapshot>,
    pub active_task_baseline: Option<Vec<claw_api::Message>>,
}

impl SystemState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            agent: None,
            runtime_controller: None,
            runtime_facade: None,
            session_manager: None,
            active_agent_task: None,
            active_run_id: None,
            active_request_id: None,
            selected_agent_id: None,
            active_snapshot_fingerprint: None,
            ecc: None,
            pending_agent_recovery_messages: None,
            provider: None,
            memory: None,
            kernel: None,
            tool_catalog: Vec::new(),
            tools: Vec::new(),
            current_provider: String::new(),
            current_model: String::new(),
            connection_status: "Disconnected".to_string(),
            provider_capabilities: ProviderCapabilities::text_only(),
            provider_capabilities_loaded: false,
            available_models: Vec::new(),
            context_usage: 0.0,
            current_tokens: 0,
            max_tokens: 0,
            context: claw_runtime::Context::new(),
            snapshots: Vec::new(),
            active_task_baseline: None,
        }
    }

    pub fn begin_active_task(&mut self) {
        self.active_task_baseline = Some(self.context.messages());
    }

    pub fn clear_active_task(&mut self) {
        self.active_task_baseline = None;
    }

    pub fn matches_active_task_completion(&self, messages: &[claw_api::Message]) -> bool {
        let current_messages;
        let baseline = if let Some(baseline) = self.active_task_baseline.as_deref() {
            baseline
        } else {
            current_messages = self.context.messages();
            current_messages.as_slice()
        };

        messages.len() >= baseline.len()
            && baseline
                .iter()
                .zip(messages.iter())
                .all(|(left, right)| Self::messages_equivalent(left, right))
    }

    fn messages_equivalent(left: &claw_api::Message, right: &claw_api::Message) -> bool {
        left.role == right.role
            && left.content == right.content
            && left.name == right.name
            && left.tool_call_id == right.tool_call_id
            && Self::tool_calls_equivalent(&left.tool_calls, &right.tool_calls)
    }

    fn tool_calls_equivalent(
        left: &Option<Vec<claw_api::ToolCall>>,
        right: &Option<Vec<claw_api::ToolCall>>,
    ) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) if left.len() == right.len() => {
                left.iter().zip(right).all(|(left, right)| {
                    left.id == right.id
                        && left.function.name == right.function.name
                        && left.function.arguments == right.function.arguments
                })
            }
            _ => false,
        }
    }

    /// Compact, explicit capability text for status/projection surfaces.
    /// `unavailable` means the runtime projection has not been installed; it
    /// is intentionally different from a provider that advertises `false`.
    #[must_use]
    pub fn capability_summary(&self) -> String {
        if !self.provider_capabilities_loaded {
            return "unavailable (runtime not initialized)".to_string();
        }
        let caps = self.provider_capabilities;
        format!(
            "tools={}, streaming_tools={}, model_discovery={}, structured_output={}, multimodal={}",
            capability_state(caps.tools),
            capability_state(caps.streaming_tool_calls),
            capability_state(caps.model_discovery),
            capability_state(caps.structured_output),
            capability_state(caps.multimodal_input),
        )
    }
}

fn capability_state(available: bool) -> &'static str {
    if available {
        "available"
    } else {
        "unavailable"
    }
}

impl Default for SystemState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::InputQueue;

    #[test]
    fn input_queue_pending_is_fifo_when_idle() {
        let mut queue = InputQueue::new();

        queue.push("first".to_string());
        queue.push("second".to_string());
        queue.push("third".to_string());

        assert_eq!(queue.total_pending(), 3);
        assert_eq!(queue.pop().as_deref(), Some("first"));
        assert_eq!(queue.pop().as_deref(), Some("second"));
        assert_eq!(queue.pop().as_deref(), Some("third"));
        assert_eq!(queue.pop(), None);
        assert!(!queue.has_pending());
    }

    #[test]
    fn input_queue_interrupt_is_fifo_while_running() {
        let mut queue = InputQueue::new();
        queue.start_running();

        queue.push("cancel current".to_string());
        queue.push("follow up".to_string());

        assert_eq!(queue.total_pending(), 2);
        assert_eq!(queue.pop().as_deref(), Some("cancel current"));
        assert_eq!(queue.pop().as_deref(), Some("follow up"));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn input_queue_stop_returns_to_pending_lane() {
        let mut queue = InputQueue::new();

        queue.start_running();
        queue.push("interrupt".to_string());
        queue.stop_running();
        queue.push("next prompt".to_string());

        assert_eq!(queue.processed_count, 1);
        assert!(!queue.is_running);
        assert_eq!(queue.pop().as_deref(), Some("interrupt"));
        assert_eq!(queue.pop().as_deref(), Some("next prompt"));
    }

    #[test]
    fn input_queue_stop_is_noop_when_idle() {
        let mut queue = InputQueue::new();

        queue.push("pending".to_string());
        queue.stop_running();

        assert_eq!(queue.processed_count, 0);
        assert!(!queue.is_running);
        assert_eq!(queue.pop().as_deref(), Some("pending"));
        assert_eq!(queue.pop(), None);
    }
}
