//! App state structure, rendering management, and main TUI routing

mod messages;
mod sub_structs;

mod commands;

use crate::overlay::OverlayState;
use claw_api::EccCycleProjection;
use claw_runtime::{ExecutionKernel, RuntimeFacade};
use ratatui::layout::Rect;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Notify, mpsc};

pub use sub_structs::{
    ChatState, DisplayConfig, InputQueue, LayoutState, OverlayStack, SystemState,
    ToolProgressLevel, UiState,
};

/// Bitflags representing regions of the UI that can be marked dirty.
///
/// Under 2026 performance model, we short-circuit `terminal.draw()` entirely
/// if `dirty.any_dirty()` is false, achieving ~0% CPU in idle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderRegions(u8);

impl RenderRegions {
    pub const HEADER: u8 = 1 << 0;
    pub const SIDEBAR: u8 = 1 << 1;
    pub const MAIN: u8 = 1 << 2;
    pub const SECONDARY: u8 = 1 << 3;
    pub const STATUS: u8 = 1 << 4;
    pub const OVERLAY: u8 = 1 << 5;

    /// All regions dirty (used for initial frame and overlay transitions).
    pub const ALL_DIRTY: u8 =
        Self::HEADER | Self::SIDEBAR | Self::MAIN | Self::SECONDARY | Self::STATUS | Self::OVERLAY;

    /// Mark a specific region as needing re-render.
    #[inline]
    pub fn mark(&mut self, region: u8) {
        self.0 |= region;
    }

    /// Mark all regions as needing re-render.
    #[inline]
    pub fn mark_all(&mut self) {
        self.0 = Self::ALL_DIRTY;
    }

    /// Clear all dirty flags (called after a successful render).
    #[inline]
    pub fn clear(&mut self) {
        self.0 = 0;
    }

    /// Check whether a specific region is dirty.
    #[inline]
    #[must_use]
    pub fn is_dirty(&self, region: u8) -> bool {
        self.0 & region != 0
    }

    /// Returns true if *any* region is dirty.
    #[inline]
    #[must_use]
    pub fn any_dirty(&self) -> bool {
        self.0 != 0
    }
}

impl Default for RenderRegions {
    /// Default = all dirty, so the very first frame renders everything.
    fn default() -> Self {
        Self(Self::ALL_DIRTY)
    }
}

/// Host-delivery handshake for a terminal Agent response.
#[derive(Debug)]
pub struct DeliveryReceipt {
    accepted: AtomicBool,
    released: Notify,
}

impl DeliveryReceipt {
    pub(crate) fn new() -> Self {
        Self {
            accepted: AtomicBool::new(false),
            released: Notify::new(),
        }
    }

    pub(crate) fn release(&self, accepted: bool) {
        self.accepted.store(accepted, Ordering::Release);
        self.released.notify_one();
    }

    pub(crate) async fn wait(&self) -> bool {
        self.released.notified().await;
        self.accepted.load(Ordering::Acquire)
    }
}

/// TUI 事件枚举
///
/// 用于异步任务和 TUI 事件循环之间的通信。
#[derive(Debug, Clone)]
pub enum TuiEvent {
    /// 键盘输入事件
    Input(crossterm::event::KeyEvent),
    /// 鼠标事件
    Mouse(crossterm::event::MouseEvent),
    /// 定时刷新事件（用于超时检测和进度更新）
    Tick,
    /// Durable request accepted by the shared runtime facade.
    RuntimeRunAccepted {
        run_id: String,
        request_id: String,
        snapshot_fingerprint: String,
    },
    /// Durable cancellation was persisted for the original run.
    RuntimeRunCancelled {
        run_id: String,
        request_id: String,
        reason: String,
    },
    /// A durable runtime failure adapted for presentation. The TUI does not
    /// reinterpret the core error; it only renders its structured fields.
    RuntimeFailed {
        run_id: String,
        request_id: String,
        error: claw_api::RuntimeErrorInfo,
    },
    /// Durable ECC metadata projected from the original run.
    EccUpdated { cycle: EccCycleProjection },
    /// A provider capability is unavailable according to RuntimeFacade.
    CapabilityUnavailable { feature: String, reason: String },
    /// Configuration activation completed through RuntimeFacade.
    ConfigUpdated { model: String, provider: String },
    /// A requested configuration change was recorded as a durable governance
    /// proposal and still requires a separate human decision. The TUI must not
    /// update its runtime projection until that decision has been applied.
    GovernanceApprovalRequired { proposal_id: String, target: String },
    /// 聊天响应更新（streaming token）
    ChatUpdate(String),
    /// 聊天响应完成，携带最新消息和可选的终态交付回执。
    ChatComplete {
        messages: Vec<claw_api::Message>,
        delivery_receipt: Option<Arc<DeliveryReceipt>>,
    },
    /// 工具调用开始
    ToolCallStart {
        id: String,
        name: String,
        arguments: String,
    },
    /// 工具调用完成
    ToolCallComplete {
        id: String,
        result: String,
        is_error: bool,
    },
    /// A policy-gated tool call proposed by the AI and awaiting user approval.
    ToolConfirmationRequired {
        name: String,
        arguments: String,
        reason: String,
    },
    /// A durable agent graph is paused before a risky tool. The continuation
    /// fields are opaque UI data used to resume or cancel exactly that run.
    AgentConfirmationRequired {
        request_id: String,
        snapshot_fingerprint: String,
        trace_id: String,
        run_id: String,
        user_message: String,
        tool_name: String,
        reason: String,
    },
    /// A crash may have happened after a non-idempotent side effect began.
    /// Automatic retry remains blocked until the user reconciles external state.
    AgentRecoveryRequired {
        request_id: String,
        snapshot_fingerprint: String,
        trace_id: String,
        run_id: String,
        user_message: String,
        tool_name: String,
        action_id: String,
        messages: Vec<claw_api::Message>,
    },
    /// 错误事件
    ///
    /// 只承载真错误。异步任务的普通结果必须走 [`TuiEvent::Notice`]，
    /// 不得借用本变体——否则接收端只能靠文案猜测分类。
    Error(String),
    /// 异步任务的普通结果。不是错误，永不计入错误统计。
    Notice(String),
    /// 任务取消请求
    CancelRequested,
    /// 任务超时通知
    TaskTimeout { elapsed_secs: u64 },
    /// 进度更新（慢任务）
    ProgressUpdate {
        message: String,
        percent: Option<u8>,
    },
}

pub struct App {
    pub chat: ChatState,
    pub layout_state: LayoutState,
    pub overlays: OverlayStack,
    pub system: SystemState,
    pub ui: UiState,
    pub event_tx: mpsc::Sender<TuiEvent>,
    pub dirty: RenderRegions,
    /// 异步输入队列（参考 hermes-agent 的 _pending_input + _interrupt_queue）
    pub input_queue: super::state::sub_structs::InputQueue,
}

/// Chat message
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
    pub timestamp: std::time::Instant,
}

/// Message role
#[derive(Debug, Clone, PartialEq)]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Tool,
}

/// Application mode
#[derive(Debug, Clone, PartialEq)]
pub enum ConfirmChoice {
    Yes,
    No,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfirmAction {
    ExecuteTool {
        tool_name: String,
        args: String,
    },
    ResumeAgentTool {
        request_id: String,
        snapshot_fingerprint: String,
        trace_id: String,
        run_id: String,
        user_message: String,
    },
    ResolveAgentRecovery {
        request_id: String,
        snapshot_fingerprint: String,
        trace_id: String,
        run_id: String,
        user_message: String,
    },
    ReviewEcc {
        cycle_id: String,
        run_id: String,
        request_id: String,
        snapshot_fingerprint: String,
    },
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmDialog {
    pub message: String,
    pub details: Option<String>,
    pub action: ConfirmAction,
    pub selected: ConfirmChoice,
}

/// Clarify 模式状态（参考 hermes-agent 的 clarify 状态机）
#[derive(Debug, Clone, PartialEq)]
pub struct ClarifyState {
    /// Agent 提出的问题
    pub question: String,
    /// 预设选项
    pub choices: Vec<String>,
    /// 当前选中索引
    pub selected: usize,
    /// 是否在自由输入模式
    pub freetext: bool,
    /// 自由输入缓冲区
    pub freetext_input: String,
}

/// Approval 模式状态（参考 hermes-agent 的 approval 状态机）
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalState {
    /// 要执行的命令
    pub command: String,
    /// 命令描述
    pub description: String,
    /// 选项：approve/deny/edit
    pub choices: Vec<String>,
    /// 当前选中索引
    pub selected: usize,
}

/// Model Picker 模式状态（参考 opencode 的 DialogModel）
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPickerState {
    /// 所有可用模型
    pub models: Vec<String>,
    /// 过滤后的模型索引
    pub filtered_indices: Vec<usize>,
    /// 搜索查询
    pub search_query: String,
    /// 当前选中索引
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AppMode {
    /// 默认就绪状态：始终可输入，无 vi 模式切换
    Ready,
    Command,
    Confirm(ConfirmDialog),
    CommandPalette,
    /// Clarify 模式：agent 提问，用户选择或输入答案
    Clarify(ClarifyState),
    /// Approval 模式：危险操作确认
    Approval(ApprovalState),
    /// Model Picker 模式：选择 AI 模型
    ModelPicker(ModelPickerState),
    /// Settings 模式：TUI 设置面板（无需手动编辑 JSON）
    Settings(SettingsState),
}

/// Settings 面板状态
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsState {
    /// 当前选中的设置项索引
    pub selected: usize,
    /// 设置项列表
    pub items: Vec<SettingItem>,
}

/// 单个设置项
#[derive(Debug, Clone, PartialEq)]
pub struct SettingItem {
    /// 设置名称
    pub name: String,
    /// 设置描述
    pub description: String,
    /// 当前值
    pub value: SettingValue,
    /// 是否可编辑
    pub editable: bool,
}

/// 设置值类型
#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    /// 布尔值
    Bool(bool),
    /// 字符串
    String(String),
    /// 数值
    Number(u16),
    /// 枚举选项
    Enum(Vec<String>, usize),
}

impl App {
    #[must_use]
    pub fn new() -> Self {
        let (event_tx, _event_rx) = mpsc::channel(256);
        Self::with_sender(event_tx)
    }

    #[must_use]
    pub fn with_sender(event_tx: mpsc::Sender<TuiEvent>) -> Self {
        Self {
            chat: ChatState::new(),
            layout_state: LayoutState::new(),
            overlays: OverlayStack::new(),
            system: SystemState::new(),
            ui: UiState::new(),
            event_tx,
            dirty: RenderRegions::default(),
            input_queue: super::state::sub_structs::InputQueue::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_tui_settings(
        &mut self,
        theme_name: &str,
        sidebar_visible: bool,
        sidebar_width: u16,
        split_mode: &str,
        active_panel: &str,
        show_welcome: bool,
    ) {
        self.ui.theme = match theme_name {
            "dark" => crate::theme::TuiTheme::dark(),
            "light" => crate::theme::TuiTheme::light(),
            "high_contrast" => crate::theme::TuiTheme::high_contrast(),
            "tokyo_night" => crate::theme::TuiTheme::tokyo_night(),
            "dracula" => crate::theme::TuiTheme::dracula(),
            "catppuccin_mocha" => crate::theme::TuiTheme::catppuccin_mocha(),
            _ => crate::theme::TuiTheme::catppuccin_mocha(),
        };
        self.layout_state.inner.config.sidebar_visible = sidebar_visible;
        self.layout_state.inner.config.sidebar_width = sidebar_width.clamp(10, 40);
        self.layout_state.inner.config.split_mode = match split_mode {
            "vertical" => crate::layout::SplitMode::Vertical,
            "horizontal" => crate::layout::SplitMode::Horizontal,
            "grid" => crate::layout::SplitMode::Grid,
            _ => crate::layout::SplitMode::Single,
        };
        self.layout_state.inner.active_panel = match active_panel {
            "tools" => crate::layout::Panel::Tools,
            "memory" => crate::layout::Panel::Memory,
            "logs" => crate::layout::Panel::Logs,
            "files" => crate::layout::Panel::Files,
            _ => crate::layout::Panel::Chat,
        };
        self.ui.welcome.show = show_welcome;
    }

    /// 应用 DisplayConfig（参考 hermes-agent 的配置驱动显示）
    pub fn apply_display_config(
        &mut self,
        streaming: bool,
        timestamps: bool,
        compact: bool,
        bell_on_complete: bool,
    ) {
        self.ui.display_config.streaming = streaming;
        self.ui.display_config.timestamps = timestamps;
        self.ui.display_config.compact = compact;
        self.ui.display_config.bell_on_complete = bell_on_complete;
    }

    #[must_use]
    pub fn with_channel(
        event_tx: mpsc::Sender<TuiEvent>,
        _event_rx: mpsc::Receiver<TuiEvent>,
    ) -> Self {
        Self::with_sender(event_tx)
    }

    #[must_use]
    #[cfg(test)]
    pub fn with_kernel(mut self, kernel: Arc<ExecutionKernel>) -> Self {
        self.system.tool_catalog = kernel.tool_catalog();
        self.system.kernel = Some(kernel);
        self.ui.welcome.check_api_key(true);
        self
    }

    /// Install the single runtime authority used by production TUI requests.
    #[must_use]
    pub fn with_controller(mut self, controller: Arc<claw_runtime::RuntimeController>) -> Self {
        self.system.runtime_controller = Some(controller);
        self
    }

    /// Install the shared durable facade used by the TUI request adapter.
    #[must_use]
    pub fn with_facade(mut self, facade: Arc<RuntimeFacade>) -> Self {
        self.system.current_provider = facade.current_provider_name();
        self.system.current_model = facade.current_model();
        self.system.connection_status = "Connected".to_string();
        self.system.provider_capabilities = facade.current_provider_capabilities();
        self.system.provider_capabilities_loaded = true;
        self.system.active_snapshot_fingerprint =
            Some(facade.current_snapshot().fingerprint.clone());
        self.system.tool_catalog = facade.tool_catalog();
        self.ui.welcome.check_api_key(true);
        self.system.runtime_facade = Some(facade);
        self
    }

    /// Install the durable request/session store shared by the runtime.
    #[must_use]
    pub fn with_session_manager(mut self, sessions: Arc<claw_runtime::SessionManager>) -> Self {
        self.system.session_manager = Some(sessions);
        self
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.layout_state.inner.resize(width, height);
    }

    pub fn set_mode(&mut self, mode: AppMode) {
        self.layout_state.set_mode(mode);
    }

    pub fn next_panel(&mut self) {
        self.layout_state.inner.switch_panel();
        self.layout_state.status =
            format!("Panel: {}", self.layout_state.inner.active_panel.name());
    }

    pub fn prev_panel(&mut self) {
        self.layout_state.inner.switch_panel_prev();
        self.layout_state.status =
            format!("Panel: {}", self.layout_state.inner.active_panel.name());
    }

    pub fn toggle_sidebar(&mut self) {
        self.layout_state.inner.toggle_sidebar();
        self.layout_state.status = if self.layout_state.inner.config.sidebar_visible {
            "Sidebar: ON".to_string()
        } else {
            "Sidebar: OFF".to_string()
        };
    }

    pub fn push_overlay(&mut self, overlay: OverlayState) {
        self.overlays.push(overlay);
    }

    pub fn pop_overlay(&mut self) {
        self.overlays.pop();
    }

    pub fn close_all_overlays(&mut self) {
        self.overlays.close_all();
    }

    #[must_use]
    pub fn has_active_overlay(&self) -> bool {
        self.overlays.has_active()
    }

    #[must_use]
    pub fn active_overlay(&self) -> Option<&OverlayState> {
        self.overlays.active()
    }

    pub fn active_overlay_mut(&mut self) -> Option<&mut OverlayState> {
        self.overlays.active_mut()
    }

    // ── Public accessors for external crate usage (main.rs) ──

    /// Whether the app should quit.
    #[must_use]
    pub fn should_quit(&self) -> bool {
        self.layout_state.should_quit
    }

    /// Mutable access to the layout state.
    pub fn layout_state_mut(&mut self) -> &mut LayoutState {
        &mut self.layout_state
    }

    /// Mutable access to the UI state.
    pub fn ui_mut(&mut self) -> &mut UiState {
        &mut self.ui
    }

    /// Mutable access to the overlay stack.
    pub fn overlays_mut(&mut self) -> &mut OverlayStack {
        &mut self.overlays
    }

    /// Mutable access to the system state.
    pub fn system_mut(&mut self) -> &mut SystemState {
        &mut self.system
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}
