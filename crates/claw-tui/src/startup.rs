#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! 首次运行设置向导模块
//!
//! 当用户首次启动 TUI（没有配置文件）时，显示交互式设置向导。
//! 引导用户完成 Provider 选择、API Key 输入、模型选择等配置。

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph};

use crate::theme::TuiTheme;
use crate::utils::centered_rect;

/// Spinner 动画帧
const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// 设置向导步骤
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SetupStep {
    /// 欢迎页
    Welcome,
    /// Provider 选择
    ProviderSelect,
    /// Custom provider name input
    CustomProviderName,
    /// Custom provider URL input
    CustomProviderUrl,
    /// Custom provider API format selection
    CustomProviderFormat,
    /// API Key 输入
    ApiKeyInput,
    /// 验证中
    Validating,
    /// 模型选择
    ModelSelect,
    /// Custom model name input
    CustomModelInput,
    /// 完成
    Done,
}

/// Provider 信息
#[derive(Debug, Clone)]
pub struct ProviderInfo {
    pub name: String,
    pub display_name: String,
    pub needs_api_key: bool,
    pub env_var: String,
    pub default_model: String,
    pub description: String,
    /// "openai" | "anthropic" | "google"
    pub api_format: String,
    /// Pre-defined models (empty = show default + custom input)
    pub models: Vec<&'static str>,
    /// Whether this is a custom provider entry
    pub is_custom: bool,
    /// Custom base_url (for custom providers)
    pub custom_url: String,
}

/// 验证状态
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationStatus {
    Idle,
    Validating,
    Success,
    Failed(String),
}

/// 首次运行设置向导
#[derive(Debug)]
pub struct SetupWizard {
    /// 是否显示向导
    pub show: bool,
    /// 当前步骤
    pub step: SetupStep,
    /// 是否为首次运行（配置文件不存在）
    pub is_first_run: bool,
    /// Provider 列表
    pub providers: Vec<ProviderInfo>,
    /// Provider 列表状态（用于 `ListState`）
    pub provider_list_state: ListState,
    /// API Key 输入缓冲区
    pub api_key_input: String,
    /// 光标位置
    pub cursor_position: usize,
    /// 验证状态
    pub validation_status: ValidationStatus,
    /// 模型列表
    pub models: Vec<String>,
    /// 模型列表状态
    pub model_list_state: ListState,
    /// 错误信息
    pub error: Option<String>,
    /// Spinner 帧索引
    pub spinner_frame: usize,
    /// Custom provider name input
    pub custom_name_input: String,
    /// Custom provider URL input
    pub custom_url_input: String,
    /// Custom provider API format selection
    pub custom_format_list_state: ListState,
    /// Custom model name input
    pub custom_model_input: String,
    /// Whether "custom model" is selected in model list
    pub custom_model_selected: bool,
}

impl Default for SetupWizard {
    fn default() -> Self {
        let providers = vec![
            ProviderInfo {
                name: "anthropic".to_string(),
                display_name: "Anthropic (Claude)".to_string(),
                needs_api_key: true,
                env_var: "ANTHROPIC_API_KEY".to_string(),
                default_model: "claude-sonnet-4-20250514".to_string(),
                description: "Claude models, best for coding & agents".to_string(),
                api_format: "anthropic".to_string(),
                models: vec![
                    "claude-sonnet-4-20250514",
                    "claude-3-5-sonnet-20241022",
                    "claude-3-5-haiku-20241022",
                    "claude-3-opus-20240229",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "openai".to_string(),
                display_name: "OpenAI (GPT)".to_string(),
                needs_api_key: true,
                env_var: "OPENAI_API_KEY".to_string(),
                default_model: "gpt-4o".to_string(),
                description: "GPT models, widely supported".to_string(),
                api_format: "openai".to_string(),
                models: vec![
                    "gpt-4o",
                    "gpt-4o-mini",
                    "gpt-4-turbo",
                    "gpt-4",
                    "gpt-3.5-turbo",
                    "o1-preview",
                    "o1-mini",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "google".to_string(),
                display_name: "Google (Gemini)".to_string(),
                needs_api_key: true,
                env_var: "GOOGLE_API_KEY".to_string(),
                default_model: "gemini-2.0-flash".to_string(),
                description: "Gemini models, fast & capable".to_string(),
                api_format: "google".to_string(),
                models: vec![
                    "gemini-2.0-flash",
                    "gemini-2.0-pro",
                    "gemini-1.5-pro",
                    "gemini-1.5-flash",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "deepseek".to_string(),
                display_name: "DeepSeek".to_string(),
                needs_api_key: true,
                env_var: "DEEPSEEK_API_KEY".to_string(),
                default_model: "deepseek-chat".to_string(),
                description: "DeepSeek V3/R1, excellent for coding".to_string(),
                api_format: "openai".to_string(),
                models: vec!["deepseek-chat", "deepseek-reasoner"],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "groq".to_string(),
                display_name: "Groq".to_string(),
                needs_api_key: true,
                env_var: "GROQ_API_KEY".to_string(),
                default_model: "llama-3.3-70b-versatile".to_string(),
                description: "Ultra-fast inference, free tier available".to_string(),
                api_format: "openai".to_string(),
                models: vec![
                    "llama-3.3-70b-versatile",
                    "llama-3.1-8b-instant",
                    "mixtral-8x7b-32768",
                    "gemma2-9b-it",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "together".to_string(),
                display_name: "Together AI".to_string(),
                needs_api_key: true,
                env_var: "TOGETHER_API_KEY".to_string(),
                default_model: "meta-llama/Meta-Llama-3.1-70B-Instruct-Turbo".to_string(),
                description: "Multi-model platform, competitive pricing".to_string(),
                api_format: "openai".to_string(),
                models: vec![
                    "meta-llama/Meta-Llama-3.1-70B-Instruct-Turbo",
                    "meta-llama/Meta-Llama-3.1-8B-Instruct-Turbo",
                    "mistralai/Mixtral-8x7B-Instruct-v0.1",
                    "Qwen/Qwen2.5-72B-Instruct-Turbo",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "fireworks".to_string(),
                display_name: "Fireworks AI".to_string(),
                needs_api_key: true,
                env_var: "FIREWORKS_API_KEY".to_string(),
                default_model: "accounts/fireworks/models/llama-v3p3-70b-instruct".to_string(),
                description: "Fast inference, function calling support".to_string(),
                api_format: "openai".to_string(),
                models: vec![
                    "accounts/fireworks/models/llama-v3p3-70b-instruct",
                    "accounts/fireworks/models/llama-v3p1-8b-instruct",
                    "accounts/fireworks/models/qwen2p5-72b-instruct",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "azure".to_string(),
                display_name: "Azure OpenAI".to_string(),
                needs_api_key: true,
                env_var: "AZURE_OPENAI_API_KEY".to_string(),
                default_model: "gpt-4o".to_string(),
                description: "Enterprise OpenAI, requires custom endpoint".to_string(),
                api_format: "openai".to_string(),
                models: vec!["gpt-4o", "gpt-4", "gpt-35-turbo"],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "ollama".to_string(),
                display_name: "Ollama (Local)".to_string(),
                needs_api_key: false,
                env_var: String::new(),
                default_model: "llama3.2".to_string(),
                description: "Run locally, no API key needed".to_string(),
                api_format: "openai".to_string(),
                models: vec![
                    "llama3.2",
                    "llama3.1",
                    "mistral",
                    "codellama",
                    "phi3",
                    "qwen2.5",
                    "deepseek-r1",
                ],
                is_custom: false,
                custom_url: String::new(),
            },
            ProviderInfo {
                name: "custom".to_string(),
                display_name: "+ Add Custom Provider".to_string(),
                needs_api_key: false,
                env_var: String::new(),
                default_model: String::new(),
                description: "Any OpenAI-compatible API (vLLM, LiteLLM, etc.)".to_string(),
                api_format: "openai".to_string(),
                models: vec![],
                is_custom: true,
                custom_url: String::new(),
            },
        ];

        let mut provider_list_state = ListState::default();
        provider_list_state.select(Some(0));

        let mut model_list_state = ListState::default();
        model_list_state.select(Some(0));

        let mut custom_format_list_state = ListState::default();
        custom_format_list_state.select(Some(0));

        Self {
            show: false,
            step: SetupStep::Welcome,
            is_first_run: false,
            providers,
            provider_list_state,
            api_key_input: String::new(),
            cursor_position: 0,
            validation_status: ValidationStatus::Idle,
            models: Vec::new(),
            model_list_state,
            error: None,
            spinner_frame: 0,
            custom_name_input: String::new(),
            custom_url_input: String::new(),
            custom_format_list_state,
            custom_model_input: String::new(),
            custom_model_selected: false,
        }
    }
}

impl SetupWizard {
    /// 创建设置向导（首次运行）
    #[must_use]
    pub fn first_run() -> Self {
        Self {
            show: true,
            is_first_run: true,
            ..Default::default()
        }
    }

    /// 获取当前选中的 Provider
    #[must_use]
    pub fn selected_provider(&self) -> Option<&ProviderInfo> {
        self.provider_list_state
            .selected()
            .and_then(|i| self.providers.get(i))
    }

    /// 获取当前选中的模型
    #[must_use]
    pub fn selected_model(&self) -> Option<&String> {
        self.model_list_state
            .selected()
            .and_then(|i| self.models.get(i))
    }

    /// 进入下一步
    pub fn next_step(&mut self) {
        self.step = match self.step {
            SetupStep::Welcome => SetupStep::ProviderSelect,
            SetupStep::ProviderSelect => {
                if let Some(provider) = self.selected_provider() {
                    if provider.is_custom {
                        self.custom_name_input.clear();
                        self.custom_url_input.clear();
                        self.custom_format_list_state.select(Some(0));
                        self.step = SetupStep::CustomProviderName;
                        return;
                    }
                    if provider.needs_api_key {
                        SetupStep::ApiKeyInput
                    } else {
                        self.load_models();
                        SetupStep::ModelSelect
                    }
                } else {
                    SetupStep::ApiKeyInput
                }
            }
            SetupStep::CustomProviderName => SetupStep::CustomProviderUrl,
            SetupStep::CustomProviderUrl => SetupStep::CustomProviderFormat,
            SetupStep::CustomProviderFormat => {
                // Finalize custom provider, skip API key if local
                if self.custom_url_input.contains("localhost")
                    || self.custom_url_input.contains("127.0.0.1")
                {
                    self.load_models();
                    SetupStep::ModelSelect
                } else {
                    SetupStep::ApiKeyInput
                }
            }
            SetupStep::ApiKeyInput => {
                self.validation_status = ValidationStatus::Validating;
                SetupStep::Validating
            }
            SetupStep::Validating => {
                if self.validation_status == ValidationStatus::Success {
                    self.load_models();
                    SetupStep::ModelSelect
                } else {
                    SetupStep::ApiKeyInput
                }
            }
            SetupStep::ModelSelect => {
                if self.custom_model_selected {
                    SetupStep::CustomModelInput
                } else {
                    SetupStep::Done
                }
            }
            SetupStep::CustomModelInput => SetupStep::Done,
            SetupStep::Done => SetupStep::Done,
        };
    }

    /// 返回上一步
    pub fn prev_step(&mut self) {
        self.step = match self.step {
            SetupStep::Welcome => SetupStep::Welcome,
            SetupStep::ProviderSelect => SetupStep::Welcome,
            SetupStep::CustomProviderName => SetupStep::ProviderSelect,
            SetupStep::CustomProviderUrl => SetupStep::CustomProviderName,
            SetupStep::CustomProviderFormat => SetupStep::CustomProviderUrl,
            SetupStep::ApiKeyInput => {
                if let Some(provider) = self.selected_provider() {
                    if provider.is_custom {
                        SetupStep::CustomProviderFormat
                    } else {
                        SetupStep::ProviderSelect
                    }
                } else {
                    SetupStep::ProviderSelect
                }
            }
            SetupStep::Validating => SetupStep::ApiKeyInput,
            SetupStep::ModelSelect => {
                if let Some(provider) = self.selected_provider() {
                    if provider.needs_api_key
                        || (!provider.is_custom && provider.api_format != "openai")
                    {
                        SetupStep::ApiKeyInput
                    } else if provider.is_custom {
                        SetupStep::CustomProviderFormat
                    } else {
                        SetupStep::ProviderSelect
                    }
                } else {
                    SetupStep::ApiKeyInput
                }
            }
            SetupStep::CustomModelInput => SetupStep::ModelSelect,
            SetupStep::Done => SetupStep::ModelSelect,
        };
    }

    /// 完成向导
    pub fn finish(&mut self) {
        self.show = false;
        self.step = SetupStep::Done;
    }

    /// 获取配置结果（供外部保存）
    #[must_use]
    pub fn get_config_result(&self) -> Option<SetupResult> {
        if self.step != SetupStep::Done {
            return None;
        }

        let provider = self.selected_provider()?;
        let model = self.selected_model()?;

        Some(SetupResult {
            provider_name: provider.name.clone(),
            api_key: if provider.needs_api_key {
                Some(self.api_key_input.clone())
            } else {
                None
            },
            model: model.clone(),
        })
    }

    /// 设置验证成功
    pub fn set_validation_success(&mut self) {
        self.validation_status = ValidationStatus::Success;
    }

    /// 设置验证失败
    pub fn set_validation_failed(&mut self, error: String) {
        self.validation_status = ValidationStatus::Failed(error.clone());
        self.error = Some(error);
    }

    /// 设置模型列表（从 Provider 获取）
    pub fn set_models(&mut self, models: Vec<String>) {
        self.models = models;
        self.model_list_state.select(Some(0));
    }

    /// 关闭向导（跳过）
    pub fn dismiss(&mut self) {
        self.show = false;
        self.step = SetupStep::Welcome;
    }

    /// 是否为最后一个步骤
    #[must_use]
    pub fn is_last_step(&self) -> bool {
        self.step == SetupStep::Done
    }

    /// 加载模型列表
    fn load_models(&mut self) {
        if let Some(provider) = self.selected_provider() {
            self.models = if provider.is_custom {
                // Custom provider: no predefined models, user types their own
                vec!["(enter custom model name)".to_string()]
            } else {
                let mut m: Vec<String> = provider.models.iter().map(|s| (*s).to_string()).collect();
                m.push("+ Custom model".to_string());
                m
            };
            self.model_list_state.select(Some(0));
            self.custom_model_selected = false;
        }
    }

    /// 处理退格键（公共方法）
    fn handle_backspace(&mut self) {
        if self.cursor_position > 0 {
            self.api_key_input.remove(self.cursor_position - 1);
            self.cursor_position -= 1;
        }
    }

    /// 处理键盘输入
    pub fn handle_key(&mut self, key: char) {
        match self.step {
            SetupStep::Welcome => {
                if key == '\r' {
                    self.next_step();
                }
            }
            SetupStep::ProviderSelect => {
                // ProviderSelect uses handle_special_key for {2191}{2193}/Tab
            }
            SetupStep::CustomProviderName => match key {
                '\x08' | '\x7f' => {
                    self.custom_name_input.pop();
                }
                '\r' if !self.custom_name_input.is_empty() => {
                    self.next_step();
                }
                c if c.is_ascii_graphic() || c == '-' || c == '_' || c == ' ' => {
                    self.custom_name_input.push(c);
                }
                _ => {}
            },
            SetupStep::CustomProviderUrl => match key {
                '\x08' | '\x7f' => {
                    self.custom_url_input.pop();
                }
                '\r' if !self.custom_url_input.is_empty() => {
                    self.next_step();
                }
                c if c.is_ascii_graphic()
                    || c == ':'
                    || c == '/'
                    || c == '.'
                    || c == '-'
                    || c == '_'
                    || c == '@'
                    || c == ' ' =>
                {
                    self.custom_url_input.push(c);
                }
                _ => {}
            },
            SetupStep::CustomProviderFormat => {
                // Uses handle_special_key for navigation
            }
            SetupStep::ApiKeyInput => match key {
                '\x08' | '\x7f' => {
                    self.handle_backspace();
                }
                '\r' if !self.api_key_input.is_empty() => {
                    self.next_step();
                }
                '\x1b' => {
                    self.prev_step();
                }
                c if c.is_ascii_graphic() || c == '-' || c == '_' => {
                    self.api_key_input.insert(self.cursor_position, c);
                    self.cursor_position += 1;
                }
                _ => {}
            },
            SetupStep::Validating => {}
            SetupStep::ModelSelect => {
                // Uses handle_special_key for navigation
            }
            SetupStep::CustomModelInput => match key {
                '\x08' | '\x7f' => {
                    self.custom_model_input.pop();
                }
                '\r' if !self.custom_model_input.is_empty() => {
                    self.next_step();
                }
                c if c.is_ascii_graphic()
                    || c == '-'
                    || c == '_'
                    || c == '/'
                    || c == '.'
                    || c == ':' =>
                {
                    self.custom_model_input.push(c);
                }
                _ => {}
            },
            SetupStep::Done => {
                if key == '\r' {
                    self.finish();
                }
            }
        }
    }

    /// 处理特殊键（Up/Down/Tab/BackTab/Left/Backspace）
    pub fn handle_special_key(&mut self, key: &str) {
        match self.step {
            SetupStep::Welcome => match key {
                "enter" | "right" | "tab" => {
                    self.next_step();
                }
                "esc" | "left" => {
                    self.dismiss();
                }
                _ => {}
            },
            SetupStep::ProviderSelect => match key {
                "up" | "backtab" => {
                    if let Some(i) = self.provider_list_state.selected() {
                        if i > 0 {
                            self.provider_list_state.select(Some(i - 1));
                        } else {
                            self.provider_list_state
                                .select(Some(self.providers.len().saturating_sub(1)));
                        }
                    }
                }
                "down" | "tab" => {
                    if let Some(i) = self.provider_list_state.selected() {
                        if i < self.providers.len() - 1 {
                            self.provider_list_state.select(Some(i + 1));
                        } else {
                            self.provider_list_state.select(Some(0));
                        }
                    }
                }
                "enter" | "right" => {
                    self.next_step();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                _ => {}
            },
            SetupStep::CustomProviderName | SetupStep::CustomProviderUrl => match key {
                "backspace" => {
                    if self.step == SetupStep::CustomProviderName {
                        self.custom_name_input.pop();
                    } else {
                        self.custom_url_input.pop();
                    }
                }
                "tab" | "enter" | "right" => {
                    self.next_step();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                _ => {}
            },
            SetupStep::CustomProviderFormat => match key {
                "up" | "backtab" => {
                    if let Some(i) = self.custom_format_list_state.selected() {
                        if i > 0 {
                            self.custom_format_list_state.select(Some(i - 1));
                        } else {
                            self.custom_format_list_state.select(Some(2));
                        }
                    }
                }
                "down" | "tab" => {
                    if let Some(i) = self.custom_format_list_state.selected() {
                        if i < 2 {
                            self.custom_format_list_state.select(Some(i + 1));
                        } else {
                            self.custom_format_list_state.select(Some(0));
                        }
                    }
                }
                "enter" | "right" => {
                    self.next_step();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                _ => {}
            },
            SetupStep::ApiKeyInput => match key {
                "backspace" => {
                    self.handle_backspace();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                "tab" if !self.api_key_input.is_empty() => {
                    self.next_step();
                }
                _ => {}
            },
            SetupStep::Validating => {}
            SetupStep::ModelSelect => match key {
                "up" | "backtab" => {
                    if let Some(i) = self.model_list_state.selected() {
                        if i > 0 {
                            self.model_list_state.select(Some(i - 1));
                        } else {
                            self.model_list_state
                                .select(Some(self.models.len().saturating_sub(1)));
                        }
                    }
                }
                "down" | "tab" => {
                    if let Some(i) = self.model_list_state.selected() {
                        if i < self.models.len().saturating_sub(1) {
                            self.model_list_state.select(Some(i + 1));
                        } else {
                            self.model_list_state.select(Some(0));
                        }
                    }
                }
                "enter" | "right" => {
                    // Check if "+ Custom model" is selected
                    if let Some(i) = self.model_list_state.selected() {
                        let is_last = i == self.models.len() - 1;
                        let is_custom_entry =
                            self.models.get(i).is_some_and(|m| m.starts_with('+'));
                        if is_last || is_custom_entry {
                            self.custom_model_selected = true;
                        }
                    }
                    self.next_step();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                _ => {}
            },
            SetupStep::CustomModelInput => match key {
                "backspace" => {
                    self.custom_model_input.pop();
                }
                "enter" | "right" => {
                    self.next_step();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                _ => {}
            },
            SetupStep::Done => match key {
                "enter" | "right" | "tab" => {
                    self.finish();
                }
                "esc" | "left" => {
                    self.prev_step();
                }
                _ => {}
            },
        }
    }

    /// 更新 spinner 动画
    pub fn tick(&mut self) {
        self.spinner_frame = (self.spinner_frame + 1) % SPINNER_FRAMES.len();
    }

    /// 获取 spinner 字符
    #[must_use]
    pub fn spinner_char(&self) -> char {
        SPINNER_FRAMES[self.spinner_frame]
    }

    /// 渲染设置向导
    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        if !self.show {
            return;
        }

        // 清除底层内容
        frame.render_widget(Clear, area);

        // 居中面板
        let popup_area = centered_rect(70, 70, area);

        let block = Block::default()
            .title(Span::styled(
                " Setup Wizard ",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::default().fg(theme.overlay_fg).bg(theme.overlay_bg))
            .border_style(Style::default().fg(theme.border_active_fg));

        let inner = block.inner(popup_area);
        frame.render_widget(block, popup_area);

        // 渲染步骤指示器
        self.render_step_indicator(frame, inner, theme);

        match self.step {
            SetupStep::Welcome => self.render_welcome_step(frame, inner, theme),
            SetupStep::ProviderSelect => self.render_provider_select_step(frame, inner, theme),
            SetupStep::CustomProviderName => self.render_custom_name_step(frame, inner, theme),
            SetupStep::CustomProviderUrl => self.render_custom_url_step(frame, inner, theme),
            SetupStep::CustomProviderFormat => self.render_custom_format_step(frame, inner, theme),
            SetupStep::ApiKeyInput => self.render_api_key_input_step(frame, inner, theme),
            SetupStep::Validating => self.render_validating_step(frame, inner, theme),
            SetupStep::ModelSelect => self.render_model_select_step(frame, inner, theme),
            SetupStep::CustomModelInput => self.render_custom_model_step(frame, inner, theme),
            SetupStep::Done => self.render_done_step(frame, inner, theme),
        }
    }

    /// 渲染步骤指示器
    fn render_step_indicator(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        // Logical steps: Welcome -> Provider -> Config -> Model -> Done
        let logical_steps = [
            ("Welcome", 0),
            ("Provider", 1),
            ("Config", 2),
            ("Model", 3),
            ("Done", 4),
        ];

        // Map current step to logical step index
        let current_logical: usize = match self.step {
            SetupStep::Welcome => 0,
            SetupStep::ProviderSelect
            | SetupStep::CustomProviderName
            | SetupStep::CustomProviderUrl
            | SetupStep::CustomProviderFormat => 1,
            SetupStep::ApiKeyInput | SetupStep::Validating => 2,
            SetupStep::ModelSelect | SetupStep::CustomModelInput => 3,
            SetupStep::Done => 4,
        };

        let mut spans: Vec<Span> = Vec::new();
        for (i, _) in logical_steps.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" ", Style::default()));
            }
            let (dot, dot_style) = if i < current_logical {
                ("\u{25cf}", Style::default().fg(theme.success_fg))
            } else if i == current_logical {
                (
                    "\u{25cf}",
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                ("\u{25cb}", Style::default().fg(theme.disabled_fg))
            };
            spans.push(Span::styled(dot, dot_style));
        }

        let step_paragraph = Paragraph::new(Line::from(spans));
        let step_area = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), 1);
        frame.render_widget(step_paragraph, step_area);

        if area.height > 3 {
            let label_line: Vec<Span> = logical_steps
                .iter()
                .enumerate()
                .map(|(i, (name, _))| {
                    let style = if i == current_logical {
                        Style::default()
                            .fg(theme.highlight_fg)
                            .add_modifier(Modifier::BOLD)
                    } else if i < current_logical {
                        Style::default().fg(theme.success_fg)
                    } else {
                        Style::default().fg(theme.disabled_fg)
                    };
                    Span::styled(format!("{name:>9} "), style)
                })
                .collect();
            let label_paragraph = Paragraph::new(Line::from(label_line));
            let label_area = Rect::new(area.x + 1, area.y + 2, area.width.saturating_sub(2), 1);
            frame.render_widget(label_paragraph, label_area);
        }
    }

    /// Welcome 步骤
    fn render_welcome_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Length(4),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        let welcome = Paragraph::new(vec![Line::from(Span::styled(
            "Welcome to Claw",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        ))])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(welcome, chunks[0]);

        let desc = Paragraph::new(vec![
            Line::from(Span::styled(
                "First-time setup will configure your AI provider.",
                Style::default().fg(theme.fg),
            )),
            Line::from(Span::raw("")),
            Line::from(Span::styled(
                "You will need one of the following:",
                Style::default().fg(theme.warning_fg),
            )),
        ]);
        frame.render_widget(desc, chunks[1]);

        let providers = Paragraph::new(vec![
            Line::from(vec![
                Span::styled("  \u{25b6} ", Style::default().fg(theme.success_fg)),
                Span::styled("Anthropic", Style::default().fg(theme.highlight_fg)),
                Span::styled(" API Key  (Claude models)", Style::default().fg(theme.fg)),
            ]),
            Line::from(vec![
                Span::styled("  \u{25b6} ", Style::default().fg(theme.success_fg)),
                Span::styled("OpenAI", Style::default().fg(theme.highlight_fg)),
                Span::styled(" API Key  (GPT models)", Style::default().fg(theme.fg)),
            ]),
            Line::from(vec![
                Span::styled("  \u{25b6} ", Style::default().fg(theme.success_fg)),
                Span::styled("Ollama", Style::default().fg(theme.highlight_fg)),
                Span::styled(
                    "  Local models, no key needed",
                    Style::default().fg(theme.fg),
                ),
            ]),
        ]);
        frame.render_widget(providers, chunks[2]);

        let hint = Paragraph::new(vec![Line::from(vec![
            Span::styled("Press ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                "Enter",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " to continue  \u{2502}  ",
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled(
                "Esc",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to skip", Style::default().fg(theme.fg_secondary)),
        ])])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(hint, chunks[3]);

        let config_hint = Paragraph::new(vec![Line::from(Span::styled(
            "Tip: All settings can be edited in ~/.claw/config.toml",
            Style::default().fg(theme.fg_secondary),
        ))])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(config_hint, chunks[4]);
    }

    /// Provider 选择步骤
    fn render_provider_select_step(&mut self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(8),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        let title = Paragraph::new(Line::from(Span::styled(
            "Select AI Provider",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(title, chunks[0]);

        // Provider 列表
        let items: Vec<ListItem> = self
            .providers
            .iter()
            .map(|p| {
                let style = if p.needs_api_key {
                    Style::default().fg(theme.warning_fg)
                } else {
                    Style::default().fg(theme.success_fg)
                };
                let key_hint = if p.needs_api_key {
                    " (API Key required)"
                } else {
                    " (No key needed)"
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("  {}", p.display_name), style),
                    Span::styled(key_hint, Style::default().fg(theme.fg_secondary)),
                    Span::raw(format!("\n    {}", p.description)),
                ]))
            })
            .collect();

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg)),
            )
            .highlight_style(theme.selected_item_style())
            .highlight_symbol(theme.selected_indicator());

        frame.render_stateful_widget(list, chunks[1], &mut self.provider_list_state);

        let hint = Paragraph::new(vec![Line::from(vec![
            Span::styled(
                "\u{2191}\u{2193}/{2191}{2193}/Tab ",
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled("navigate", Style::default().fg(theme.fg_secondary)),
            Span::styled("  \u{2502}  ", Style::default().fg(theme.separator_fg)),
            Span::styled(
                "Enter",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " select  \u{2502}  ",
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled(
                "Esc",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" back", Style::default().fg(theme.fg_secondary)),
        ])])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(hint, chunks[2]);

        // 显示选中 Provider 的详细信息
        if let Some(provider) = self.selected_provider() {
            let detail = Paragraph::new(vec![
                Line::from(Span::styled(
                    format!("  Selected: {}", provider.display_name),
                    Style::default()
                        .fg(theme.success_fg)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::raw(format!(
                    "  Default model: {}",
                    provider.default_model
                ))),
            ]);
            frame.render_widget(detail, chunks[3]);
        }
    }

    /// API Key 输入步骤
    fn render_api_key_input_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        let title = Paragraph::new(Line::from(Span::styled(
            "Enter API Key",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(title, chunks[0]);

        // Provider 信息
        if let Some(provider) = self.selected_provider() {
            let provider_info = Paragraph::new(vec![
                Line::from(Span::styled(
                    format!("  Provider: {}", provider.display_name),
                    Style::default().fg(theme.success_fg),
                )),
                Line::from(Span::raw(format!("  Env var: {}", provider.env_var))),
            ]);
            frame.render_widget(provider_info, chunks[1]);
        }

        // API Key 输入框
        let masked = "•".repeat(self.api_key_input.len());
        let input = Paragraph::new(Line::from(vec![
            Span::styled("  API Key: ", Style::default().fg(theme.warning_fg)),
            Span::styled(&masked, Style::default().fg(theme.input_fg)),
            Span::styled(
                "█",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::SLOW_BLINK),
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_fg)),
        );
        frame.render_widget(input, chunks[2]);

        // 提示
        let hint = Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    "Enter your API Key, then press ",
                    Style::default().fg(theme.fg_secondary),
                ),
                Span::styled(
                    "Enter",
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("Press ", Style::default().fg(theme.fg_secondary)),
                Span::styled(
                    "Esc",
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" to go back", Style::default().fg(theme.fg_secondary)),
            ]),
        ]);
        frame.render_widget(hint, chunks[3]);

        // 错误信息
        if let Some(ref error) = self.error {
            let error_msg = Paragraph::new(Line::from(Span::styled(
                format!("  Error: {error}"),
                Style::default().fg(theme.error_fg),
            )));
            frame.render_widget(error_msg, chunks[4]);
        }
    }

    /// 验证中步骤
    fn render_validating_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        let title = Paragraph::new(Line::from(Span::styled(
            "Validating API Key",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(title, chunks[0]);

        // Spinner 动画
        let spinner = Paragraph::new(Line::from(vec![
            Span::styled(
                format!("  {} ", self.spinner_char()),
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Validating API Key...",
                Style::default().fg(theme.warning_fg),
            ),
        ]))
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(spinner, chunks[1]);

        // 验证状态
        let status = match &self.validation_status {
            ValidationStatus::Idle => "Waiting...",
            ValidationStatus::Validating => "Connecting to server...",
            ValidationStatus::Success => "Validation successful!",
            ValidationStatus::Failed(e) => e.as_str(),
        };
        let status_color = match &self.validation_status {
            ValidationStatus::Success => theme.success_fg,
            ValidationStatus::Failed(_) => theme.error_fg,
            _ => theme.warning_fg,
        };
        let status_msg = Paragraph::new(Line::from(Span::styled(
            format!("  Status: {status}"),
            Style::default().fg(status_color),
        )));
        frame.render_widget(status_msg, chunks[2]);
    }

    /// Custom provider name input step
    fn render_custom_name_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Custom Provider — Name",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            )))
            .alignment(ratatui::layout::Alignment::Center),
            chunks[0],
        );

        let input = Paragraph::new(Line::from(vec![
            Span::styled("  Name: ", Style::default().fg(theme.warning_fg)),
            Span::styled(&self.custom_name_input, Style::default().fg(theme.input_fg)),
            Span::styled(
                "\u{2588}",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::SLOW_BLINK),
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_fg)),
        );
        frame.render_widget(input, chunks[1]);

        frame.render_widget(
            Paragraph::new(vec![Line::from(Span::styled(
                "  Enter a display name (e.g. \"My vLLM Server\")",
                Style::default().fg(theme.fg_secondary),
            ))]),
            chunks[2],
        );
    }

    /// Custom provider URL input step
    fn render_custom_url_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Custom Provider — API URL",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            )))
            .alignment(ratatui::layout::Alignment::Center),
            chunks[0],
        );

        let input = Paragraph::new(Line::from(vec![
            Span::styled("  URL: ", Style::default().fg(theme.warning_fg)),
            Span::styled(&self.custom_url_input, Style::default().fg(theme.input_fg)),
            Span::styled(
                "\u{2588}",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::SLOW_BLINK),
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_fg)),
        );
        frame.render_widget(input, chunks[1]);

        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "  e.g. http://localhost:8000/v1",
                    Style::default().fg(theme.fg_secondary),
                )),
                Line::from(Span::styled(
                    "  Local URLs skip API key step",
                    Style::default().fg(theme.fg_secondary),
                )),
            ]),
            chunks[2],
        );
    }

    /// Custom provider API format selection step
    fn render_custom_format_step(&mut self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let formats = ["OpenAI-compatible", "Anthropic API", "Google Gemini API"];

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(6),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Custom Provider — API Format",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            )))
            .alignment(ratatui::layout::Alignment::Center),
            chunks[0],
        );

        let items: Vec<ListItem> = formats
            .iter()
            .map(|f| {
                ListItem::new(Line::from(Span::styled(
                    format!("  {f}"),
                    Style::default().fg(theme.fg),
                )))
            })
            .collect();

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg)),
            )
            .highlight_style(theme.selected_item_style())
            .highlight_symbol(theme.selected_indicator());

        frame.render_stateful_widget(list, chunks[1], &mut self.custom_format_list_state);

        frame.render_widget(
            Paragraph::new(vec![Line::from(vec![
                Span::styled(
                    "\u{2191}\u{2193}/Tab ",
                    Style::default().fg(theme.fg_secondary),
                ),
                Span::styled("navigate", Style::default().fg(theme.fg_secondary)),
                Span::styled("  \u{2502}  ", Style::default().fg(theme.separator_fg)),
                Span::styled(
                    "Enter",
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" confirm", Style::default().fg(theme.fg_secondary)),
            ])])
            .alignment(ratatui::layout::Alignment::Center),
            chunks[2],
        );
    }

    /// Custom model name input step
    fn render_custom_model_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Length(2),
                Constraint::Min(1),
            ])
            .split(area);

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Enter Custom Model Name",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            )))
            .alignment(ratatui::layout::Alignment::Center),
            chunks[0],
        );

        let input = Paragraph::new(Line::from(vec![
            Span::styled("  Model: ", Style::default().fg(theme.warning_fg)),
            Span::styled(
                &self.custom_model_input,
                Style::default().fg(theme.input_fg),
            ),
            Span::styled(
                "\u{2588}",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::SLOW_BLINK),
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_fg)),
        );
        frame.render_widget(input, chunks[1]);

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "  Enter the exact model identifier",
                Style::default().fg(theme.fg_secondary),
            ))),
            chunks[2],
        );
    }

    /// 模型选择步骤
    fn render_model_select_step(&mut self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(8),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        let title = Paragraph::new(Line::from(Span::styled(
            "Select Default Model",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(title, chunks[0]);

        // 模型列表
        let items: Vec<ListItem> = self
            .models
            .iter()
            .map(|m| {
                ListItem::new(Line::from(Span::styled(
                    format!("  {m}"),
                    Style::default().fg(theme.fg),
                )))
            })
            .collect();

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg)),
            )
            .highlight_style(theme.selected_item_style())
            .highlight_symbol(theme.selected_indicator());

        frame.render_stateful_widget(list, chunks[1], &mut self.model_list_state);

        let hint = Paragraph::new(vec![Line::from(vec![
            Span::styled(
                "\u{2191}\u{2193}/{2191}{2193}/Tab ",
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled("navigate", Style::default().fg(theme.fg_secondary)),
            Span::styled("  \u{2502}  ", Style::default().fg(theme.separator_fg)),
            Span::styled(
                "Enter",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " select  \u{2502}  ",
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled(
                "Esc",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" back", Style::default().fg(theme.fg_secondary)),
        ])])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(hint, chunks[2]);

        // 显示选中的模型
        if let Some(model) = self.selected_model() {
            let detail = Paragraph::new(vec![Line::from(Span::styled(
                format!("  Selected: {model}"),
                Style::default()
                    .fg(theme.success_fg)
                    .add_modifier(Modifier::BOLD),
            ))]);
            frame.render_widget(detail, chunks[3]);
        }
    }

    /// 完成步骤
    fn render_done_step(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(6),
                Constraint::Length(5),
                Constraint::Min(1),
            ])
            .split(area);

        let done_msg = Paragraph::new(vec![Line::from(Span::styled(
            "Setup Complete!",
            Style::default()
                .fg(theme.success_fg)
                .add_modifier(Modifier::BOLD),
        ))])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(done_msg, chunks[0]);

        // Config summary
        let mut summary_lines = vec![Line::from(Span::styled(
            "Configuration:",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        ))];
        if let Some(provider) = self.selected_provider() {
            summary_lines.push(Line::from(vec![
                Span::styled("  Provider  ", Style::default().fg(theme.fg_secondary)),
                Span::styled(
                    &provider.display_name,
                    Style::default().fg(theme.success_fg),
                ),
            ]));
        }
        if let Some(model) = self.selected_model() {
            summary_lines.push(Line::from(vec![
                Span::styled("  Model     ", Style::default().fg(theme.fg_secondary)),
                Span::styled(model, Style::default().fg(theme.success_fg)),
            ]));
        }
        frame.render_widget(Paragraph::new(summary_lines), chunks[1]);

        // Quick-start tips
        let key_style = Style::default()
            .fg(theme.highlight_fg)
            .add_modifier(Modifier::BOLD);
        let desc_style = Style::default().fg(theme.fg);
        let tips = Paragraph::new(vec![
            Line::from(Span::styled(
                "Quick Start:",
                Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::raw("")),
            Line::from(vec![
                Span::styled("  \u{25b6} ", Style::default().fg(theme.success_fg)),
                Span::styled("i", key_style),
                Span::styled("  Enter insert mode to start chatting", desc_style),
            ]),
            Line::from(vec![
                Span::styled("  \u{25b6} ", Style::default().fg(theme.success_fg)),
                Span::styled("?", key_style),
                Span::styled("  Show all keyboard shortcuts", desc_style),
            ]),
        ]);
        frame.render_widget(tips, chunks[2]);

        let hint = Paragraph::new(vec![Line::from(vec![
            Span::styled("Press ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                "Enter",
                Style::default()
                    .fg(theme.success_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to get started", Style::default().fg(theme.fg_secondary)),
        ])])
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(hint, chunks[3]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_setup_wizard_default_not_shown() {
        let wizard = SetupWizard::default();
        assert!(!wizard.show);
        assert_eq!(wizard.step, SetupStep::Welcome);
        assert!(!wizard.is_first_run);
    }

    #[test]
    fn test_first_run_wizard_shown() {
        let wizard = SetupWizard::first_run();
        assert!(wizard.show);
        assert!(wizard.is_first_run);
        assert_eq!(wizard.step, SetupStep::Welcome);
    }

    #[test]
    fn test_provider_selection() {
        let mut wizard = SetupWizard::first_run();
        wizard.next_step(); // Welcome -> ProviderSelect

        // 默认选中第一个 (Anthropic)
        assert_eq!(wizard.provider_list_state.selected(), Some(0));
        assert_eq!(wizard.selected_provider().unwrap().name, "anthropic");

        // Down arrow 下移
        wizard.handle_special_key("down");
        assert_eq!(wizard.provider_list_state.selected(), Some(1));
        assert_eq!(wizard.selected_provider().unwrap().name, "openai");

        // Up arrow 上移
        wizard.handle_special_key("up");
        assert_eq!(wizard.provider_list_state.selected(), Some(0));
    }

    #[test]
    fn test_api_key_input() {
        let mut wizard = SetupWizard::first_run();
        wizard.next_step(); // Welcome -> ProviderSelect
        wizard.next_step(); // ProviderSelect -> ApiKeyInput

        assert_eq!(wizard.step, SetupStep::ApiKeyInput);

        // 输入 API Key
        wizard.handle_key('s');
        wizard.handle_key('k');
        wizard.handle_key('-');
        wizard.handle_key('a');
        wizard.handle_key('n');
        wizard.handle_key('t');

        assert_eq!(wizard.api_key_input, "sk-ant");
        assert_eq!(wizard.cursor_position, 6);

        // Backspace
        wizard.handle_special_key("backspace");
        assert_eq!(wizard.api_key_input, "sk-an");
        assert_eq!(wizard.cursor_position, 5);
    }

    #[test]
    fn test_model_selection() {
        let mut wizard = SetupWizard::first_run();
        wizard.next_step(); // Welcome -> ProviderSelect
        wizard.next_step(); // ProviderSelect -> ApiKeyInput (Anthropic)
        wizard.api_key_input = "sk-ant-test".to_string();
        wizard.next_step(); // ApiKeyInput -> Validating
        wizard.validation_status = ValidationStatus::Success;
        wizard.next_step(); // Validating -> ModelSelect

        assert_eq!(wizard.step, SetupStep::ModelSelect);
        assert!(!wizard.models.is_empty());
        assert_eq!(wizard.selected_model().unwrap(), "claude-sonnet-4-20250514");
    }

    #[test]
    fn test_ollama_skip_api_key() {
        let mut wizard = SetupWizard::first_run();
        wizard.next_step(); // Welcome -> ProviderSelect

        // 选择 Ollama (index 8: anthropic, openai, google, deepseek, groq, together, fireworks, azure, ollama)
        for _ in 0..8 {
            wizard.handle_special_key("down");
        }
        assert_eq!(wizard.selected_provider().unwrap().name, "ollama");

        // Ollama 不需要 API Key，应该跳过输入步骤
        wizard.next_step();
        assert_eq!(wizard.step, SetupStep::ModelSelect);
    }

    #[test]
    fn test_dismiss_wizard() {
        let mut wizard = SetupWizard::first_run();
        assert!(wizard.show);

        wizard.dismiss();
        assert!(!wizard.show);
        assert_eq!(wizard.step, SetupStep::Welcome);
    }

    #[test]
    fn test_finish_wizard() {
        let mut wizard = SetupWizard::first_run();
        wizard.next_step(); // Welcome -> ProviderSelect
        wizard.next_step(); // ProviderSelect -> ApiKeyInput
        wizard.api_key_input = "sk-ant-test".to_string();
        wizard.next_step(); // ApiKeyInput -> Validating
        wizard.validation_status = ValidationStatus::Success;
        wizard.next_step(); // Validating -> ModelSelect
        wizard.next_step(); // ModelSelect -> Done
        wizard.finish();

        assert!(!wizard.show);
        assert_eq!(wizard.step, SetupStep::Done);
    }

    #[test]
    fn test_spinner_animation() {
        let mut wizard = SetupWizard::first_run();
        assert_eq!(wizard.spinner_frame, 0);

        wizard.tick();
        assert_eq!(wizard.spinner_frame, 1);

        // 测试循环
        for _ in 0..10 {
            wizard.tick();
        }
        assert_eq!(wizard.spinner_frame, 1);
    }

    #[test]
    fn test_step_navigation() {
        let mut wizard = SetupWizard::first_run();

        // 前进
        wizard.next_step();
        assert_eq!(wizard.step, SetupStep::ProviderSelect);

        wizard.next_step();
        assert_eq!(wizard.step, SetupStep::ApiKeyInput);

        // 后退
        wizard.prev_step();
        assert_eq!(wizard.step, SetupStep::ProviderSelect);

        wizard.prev_step();
        assert_eq!(wizard.step, SetupStep::Welcome);

        // 不能再后退
        wizard.prev_step();
        assert_eq!(wizard.step, SetupStep::Welcome);
    }
}

/// 向导配置结果
#[derive(Debug, Clone)]
pub struct SetupResult {
    /// 选择的 Provider 名称
    pub provider_name: String,
    /// API Key（如果需要）
    pub api_key: Option<String>,
    /// 选择的模型
    pub model: String,
}
